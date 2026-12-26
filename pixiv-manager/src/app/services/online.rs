//! Provider operations shared by gallery and viewer workers. Network access
//! starts with the Twitter home timeline. Never send account cookies to a CDN.
use crate::{
    app::state::Settings,
    bilibili::{self, BilibiliApiClient},
    core,
    image::cache::ImageCache,
    io::{self, paths::AppPaths},
    media,
    twitter::{self, TwitterApiClient, TwitterFeedMode},
};
use pixivj_rs::{api::PixivApiClient, model::*};
use std::{
    collections::{HashMap, HashSet},
    path::PathBuf,
    sync::Arc,
};

pub const PIXIV_SIGN_IN_REQUIRED: &str = "Sign in to Pixiv first";

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Feed {
    Recommended,
    Following,
    Ranking,
    Chart(FilterMode),
    DatedChart(FilterMode, String),
    Search(SearchedIllustsFilter),
    Artwork(u64),
    PixivBookmarks,
    Twitter(TwitterFeedMode),
    Likes,
    Bilibili,
    BilibiliUsers,
    Artist(u64),
}
impl Feed {
    pub fn title(&self) -> &'static str {
        match self {
            Self::Recommended => "Recommended",
            Self::Following => "Following",
            Self::Chart(_) | Self::DatedChart(..) => "Ranking",
            Self::Ranking => "Daily ranking",
            Self::Search(_) | Self::Artwork(_) => "Pixiv search",
            Self::PixivBookmarks => "Pixiv bookmarks",
            Self::Twitter(TwitterFeedMode::Following) => "Twitter following",
            Self::Twitter(_) => "Twitter",
            Self::Likes => "Twitter likes",
            Self::Bilibili => "Bilibili",
            Self::BilibiliUsers => "Bilibili users",
            Self::Artist(_) => "Artist",
        }
    }
}

#[derive(Clone, Default)]
pub struct Session {
    pixiv: Option<PixivApiClient>,
    twitter: Option<TwitterApiClient>,
    bilibili: Option<BilibiliApiClient>,
    http: Option<reqwest::Client>,
    cache: Arc<std::sync::OnceLock<Arc<ImageCache>>>,
}

/// Shared with the gallery. Sample the latest fraction instead of enqueueing
/// one UI event for each network chunk.
#[derive(Default, Clone)]
pub struct Transfers(Arc<std::sync::Mutex<TransferState>>);

#[derive(Default)]
struct TransferState {
    progress: HashMap<u64, f32>,
    queue_changed: bool,
}

impl Transfers {
    pub fn snapshot(&self) -> HashMap<u64, f32> {
        self.0.lock().unwrap().progress.clone()
    }

    /// The queue panel only needs a new disk snapshot after a committed edit.
    pub fn take_queue_change(&self) -> bool {
        std::mem::take(&mut self.0.lock().unwrap().queue_changed)
    }

    fn start(&self, id: u64) -> Option<ActiveTransfer> {
        if let std::collections::hash_map::Entry::Vacant(slot) =
            self.0.lock().unwrap().progress.entry(id)
        {
            slot.insert(0.);
            Some(ActiveTransfer {
                transfers: self.clone(),
                id,
            })
        } else {
            None
        }
    }
}
struct ActiveTransfer {
    transfers: Transfers,
    id: u64,
}
impl ActiveTransfer {
    fn update(&self, fraction: f32) {
        self.transfers
            .0
            .lock()
            .unwrap()
            .progress
            .insert(self.id, fraction.clamp(0., 1.));
    }
}
impl Drop for ActiveTransfer {
    fn drop(&mut self) {
        self.transfers.0.lock().unwrap().progress.remove(&self.id);
    }
}

type BookmarkPage = (Vec<Illustration>, Option<String>);

/// Where a bookmark walk starts and stops. Between walks, every bookmark from
/// the recorded head down to the saved cursor is in the library.
enum Walk {
    /// From the newest bookmark to the oldest.
    Full,
    /// From the saved cursor to the oldest.
    Resume,
    /// From the newest bookmark to the head of an earlier walk. Leaves the
    /// saved cursor alone, so an interruption cannot hide a gap.
    Until(HashSet<u64>),
}

/// Re-bookmarking moves a work to the top, so one familiar work is not proof
/// that the walk has reached the earlier head.
const HEAD_MATCHES: usize = 3;
const HEAD_SIZE: usize = 20;

/// Pause between pages. Both sites lock out clients that page through a long
/// list at full speed. Twitter allows about 500 pages of likes in 15 minutes.
fn page_interval(likes: bool) -> std::time::Duration {
    std::time::Duration::from_millis(match likes {
        _ if cfg!(test) => 0,
        true => 2000,
        false => 1000,
    })
}

/// Resolves soon after `cancel` is set.
async fn cancelled(cancel: &std::sync::atomic::AtomicBool) {
    while !cancel.load(std::sync::atomic::Ordering::Relaxed) {
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
}

fn pixiv_error(e: pixivj_rs::error::PixivError) -> String {
    use pixivj_rs::error::PixivError;
    log::warn!("Pixiv request failed: {e}");
    match e {
        e if pixivj_rs::rate_limit::is_rate_limit(&e) => {
            "Pixiv is limiting requests. Wait a few minutes, then try again".into()
        }
        PixivError::Auth(_) => "Pixiv rejected the saved sign-in. Sign in again".into(),
        PixivError::Http(_) => "Could not reach Pixiv. Check your connection".into(),
        PixivError::HttpStatus(status, _) => format!("Pixiv request failed (HTTP {status})"),
        _ => "Pixiv request failed".into(),
    }
}

fn twitter_error(e: twitter::TwitterError) -> String {
    use twitter::TwitterError;
    log::warn!("Twitter request failed: {e}");
    match e {
        TwitterError::RateLimited(_) => {
            "Twitter is limiting requests. Wait 15 minutes, then try again"
        }
        TwitterError::Auth(_) => {
            "Twitter refused the session. Check your account in a browser, then export fresh cookies"
        }
        _ => "Twitter request failed. Check the cookie file and GraphQL query IDs",
    }
    .into()
}

fn bookmark_feed(likes: bool) -> Feed {
    if likes {
        Feed::Likes
    } else {
        Feed::PixivBookmarks
    }
}

fn bookmark_head(paths: &AppPaths, likes: bool) -> PathBuf {
    paths.bookmark_head_file(if likes { "twitter" } else { "pixiv" })
}

fn saved_cursor(path: &std::path::Path, likes: bool) -> Result<Option<String>, String> {
    let library = io::library::BookmarkLibrary::try_load(path)?;
    Ok(if likes {
        library.twitter_cursor
    } else {
        library.cursor
    })
}

async fn latest_bookmarks(
    paths: &AppPaths,
    likes: bool,
    cancel: &std::sync::atomic::AtomicBool,
    progress: impl Fn(crate::intelligence::Progress),
    mut fetch: impl AsyncFnMut(Option<String>) -> Result<BookmarkPage, String>,
) -> Result<(usize, Option<String>), String> {
    let path = paths.bookmarks_file();
    // A missing or damaged head only costs a full walk.
    let mut head: HashSet<u64> = std::fs::read(bookmark_head(paths, likes))
        .ok()
        .and_then(|bytes| serde_json::from_slice(&bytes).ok())
        .unwrap_or_default();
    if !head.is_empty() {
        // The library may have been reset or restored since.
        let library = io::library::BookmarkLibrary::try_load(&path)?;
        head.retain(|&id| library.contains(id));
    }
    // Libraries from earlier versions have no head. Do not read their whole
    // history again to create one.
    let skim = head.is_empty();
    if skim && saved_cursor(&path, likes)?.is_none() {
        return walk_pages(paths, likes, Walk::Full, true, cancel, progress, fetch)
            .await
            .map(|(count, _)| (count, None));
    }
    let (count, finished) = walk_pages(
        paths,
        likes,
        Walk::Until(head),
        skim,
        cancel,
        &progress,
        &mut fetch,
    )
    .await?;
    if !finished || saved_cursor(&path, likes)?.is_none() {
        return Ok((count, None));
    }
    // The new bookmarks above are saved even if this part fails.
    Ok(
        match walk_pages(paths, likes, Walk::Resume, true, cancel, progress, fetch).await {
            Ok((older, _)) => (count + older, None),
            Err(e) => (count, Some(e)),
        },
    )
}

/// Returns the number of new works and whether the walk reached its end. With
/// `skim`, a page of works that are all in the library also ends it.
async fn walk_pages(
    paths: &AppPaths,
    likes: bool,
    mode: Walk,
    skim: bool,
    cancel: &std::sync::atomic::AtomicBool,
    progress: impl Fn(crate::intelligence::Progress),
    mut fetch: impl AsyncFnMut(Option<String>) -> Result<BookmarkPage, String>,
) -> Result<(usize, bool), String> {
    use io::library::BookmarkLibrary;
    let path = paths.bookmarks_file();
    let mut library = BookmarkLibrary::try_load(&path)?;
    let mut cursor = match &mode {
        Walk::Resume if likes => library.twitter_cursor.clone(),
        Walk::Resume => library.cursor.clone(),
        Walk::Full | Walk::Until(_) => None,
    };
    let save_head = |walk: &io::library::SyncWalk| {
        let ids = serde_json::to_vec(walk.newest(HEAD_SIZE)).map_err(|e| e.to_string())?;
        io::write_atomic(&bookmark_head(paths, likes), &ids).map_err(|e| e.to_string())
    };
    let mut seen = HashSet::new();
    let mut walk = io::library::SyncWalk::new(cursor.is_none());
    let mut count = 0;
    let mut empty = 0;
    let mut matches = 0;
    let mut checked = 0;
    while !cancel.load(std::sync::atomic::Ordering::Relaxed) {
        if !seen.insert(cursor.clone()) {
            return Err("Pagination loop. Sync paused".into());
        }
        if seen.len() > 1 {
            tokio::select! {
                _ = tokio::time::sleep(page_interval(likes)) => {}
                _ = cancelled(cancel) => break,
            }
        }
        let (mut page, next) = match fetch(cursor.clone()).await {
            Err(_) if cancel.load(std::sync::atomic::Ordering::Relaxed) => break,
            page => page?,
        };
        // Twitter keeps offering a bottom cursor past the last like. Pages
        // of text-only likes are empty too, so allow a short run of them.
        empty = if page.is_empty() { empty + 1 } else { 0 };
        let next = next.filter(|n| empty == 0 || (empty < 5 && Some(n) != cursor.as_ref()));
        for item in &mut page {
            item.is_bookmarked = Some(true);
        }
        let known_head = walk.newest(HEAD_SIZE).len();
        let page = walk.observe(page);
        let mut caught_up = false;
        if let Walk::Until(head) = &mode {
            matches += page.iter().filter(|work| head.contains(&work.id)).count();
            caught_up = !head.is_empty() && matches >= HEAD_MATCHES.min(head.len());
        }
        checked += page.len();
        let familiar = skim && library.all_known(&page);
        caught_up |= familiar;
        // A full walk that ends early leaves nothing to resume. An unfinished
        // import keeps its place, in case older works are still missing.
        let resume = next
            .clone()
            .filter(|_| !(familiar && matches!(mode, Walk::Full)));
        let apply = |library: &mut BookmarkLibrary| {
            let added = library.reconcile(&walk, page.clone());
            if next.is_none() || !matches!(mode, Walk::Until(_)) {
                if likes {
                    library.twitter_cursor = resume.clone()
                } else {
                    library.cursor = resume.clone()
                }
            }
            if next.is_none() {
                library.last_full_sync = Some(chrono::Utc::now());
            }
            added
        };
        let mut added = apply(&mut library);
        if let Err(e) = library.save_atomic(&path) {
            // Bookmarking in the app while a sync runs saves in between.
            log::info!("Reloading bookmarks during sync: {e}");
            library = BookmarkLibrary::try_load(&path)?;
            added = apply(&mut library);
            library.save_atomic(&path)?;
        }
        count += added;
        let finished = caught_up || next.is_none();
        match mode {
            // The cursor saved above covers everything below this head.
            Walk::Full if known_head < walk.newest(HEAD_SIZE).len() => save_head(&walk)?,
            Walk::Until(_) if finished => save_head(&walk)?,
            _ => {}
        }
        progress(crate::intelligence::Progress {
            stage: format!("{} · {count} new · checked", bookmark_feed(likes).title()),
            done: checked as u64,
            total: 0,
        });
        if finished {
            return Ok((count, true));
        }
        cursor = next;
    }
    Ok((count, false))
}

impl Session {
    /// Clone the connection pool and any initialized provider clients. Only
    /// initialization needs exclusive access, never the image transfer.
    pub async fn worker(&mut self, settings: &Settings, pixiv: bool) -> Result<Self, String> {
        if pixiv {
            self.pixiv().await?;
        }
        Ok(self.image_worker(settings))
    }

    pub async fn feed_worker(&mut self, settings: &Settings, feed: &Feed) -> Result<Self, String> {
        match feed {
            Feed::Twitter(_) | Feed::Likes => {
                self.twitter(settings)?;
            }
            Feed::Bilibili | Feed::BilibiliUsers => {
                self.bilibili(settings)?;
            }
            Feed::Artist(id) if media::is_twitter(*id) => {
                self.twitter(settings)?;
            }
            Feed::Artist(id) if media::is_bilibili(*id) => {
                self.bilibili(settings)?;
            }
            _ => {
                self.pixiv().await?;
            }
        }
        Ok(self.clone())
    }

    async fn pixiv(&mut self) -> Result<&PixivApiClient, String> {
        if self.pixiv.is_none() {
            let settings = io::config::try_load_config()?.unwrap_or_default();
            let token = settings.refresh_token.ok_or(PIXIV_SIGN_IN_REQUIRED)?;
            let client = core::build_client(
                token,
                settings.proxy,
                |token| {
                    if let Err(e) = io::config::rotate_token(token) {
                        log::error!("Cannot save renewed credentials: {e}");
                    }
                },
                false,
            )
            .await
            .map_err(|_| "Cannot initialize the Pixiv client")?;
            self.pixiv = Some(client);
        }
        Ok(self.pixiv.as_ref().unwrap())
    }
    fn twitter(&mut self, settings: &Settings) -> Result<&TwitterApiClient, String> {
        if self.twitter.is_none() {
            let path = settings
                .twitter_cookie_path
                .as_deref()
                .filter(|s| !s.trim().is_empty())
                .map(PathBuf::from)
                .unwrap_or_else(|| AppPaths::discover().twitter_cookie_file());
            let credentials = twitter::cookies::load_cookies_file(&path)
                .map_err(|_| "Supply an exported Twitter cookie file in Settings")?;
            self.twitter = Some(
                TwitterApiClient::with_config(
                    credentials,
                    settings.proxy.clone(),
                    super::twitter::load_graphql_config(),
                )
                .map_err(|_| "Cannot initialize Twitter")?,
            );
        }
        Ok(self.twitter.as_ref().unwrap())
    }
    fn bilibili(&mut self, settings: &Settings) -> Result<&BilibiliApiClient, String> {
        if self.bilibili.is_none() {
            let path = settings
                .bilibili_cookie_path
                .as_deref()
                .filter(|s| !s.trim().is_empty())
                .map(PathBuf::from)
                .unwrap_or_else(|| AppPaths::discover().bilibili_cookie_file());
            let credentials = bilibili::cookies::load_cookies_file(&path)
                .map_err(|_| "Supply an exported Bilibili cookie file in Settings")?;
            self.bilibili = Some(
                BilibiliApiClient::new(credentials, settings.proxy.clone())
                    .map_err(|_| "Cannot initialize Bilibili")?,
            );
        }
        Ok(self.bilibili.as_ref().unwrap())
    }
    /// Reload the user-selected export even when its filename stayed the same.
    pub async fn check_bilibili(&mut self, settings: &Settings) -> Result<bool, String> {
        self.bilibili = None;
        let client = self.bilibili(settings)?;
        let explain = |e| match e {
            bilibili::BilibiliError::Auth(_) => {
                "Bilibili session expired. Sign in in your browser and export fresh cookies."
            }
            _ => "Could not check Bilibili session. Try again later.",
        };
        client.nav().await.map_err(explain)?;
        client
            .needs_refresh()
            .await
            .map_err(explain)
            .map_err(str::to_string)
    }

    pub async fn pixiv_tags(&mut self, word: String) -> Result<Vec<Tag>, String> {
        let filter = SearchedIllustsFilter {
            word,
            merge_plain_keyword_results: Some(true),
            ..Default::default()
        };
        self.pixiv()
            .await?
            .autocomplete(&filter)
            .await
            .map(|result| result.tags)
            .map_err(|_| "Couldn't load Pixiv tags. You can still submit the query.".into())
    }

    pub async fn pixiv_authors(
        &mut self,
        word: &str,
        next: Option<&str>,
    ) -> Result<SearchedUsers, String> {
        let api = self.pixiv().await?;
        match next {
            Some(url) => api.fetch_by_next_url(url).await,
            None => api.search_users(word).await,
        }
        .map_err(|_| "Couldn't load authors. Check your Pixiv sign-in.".into())
    }

    /// The profile is optional. Failure here must not hide the artist's works.
    pub async fn artist_profile(&mut self, id: u64) -> Option<UserDetail> {
        if !media::is_pixiv(id) {
            return None;
        }
        self.pixiv().await.ok()?.get_user_details(id).await.ok()
    }

    pub async fn page(
        &mut self,
        settings: &Settings,
        feed: &Feed,
        cursor: Option<&str>,
    ) -> Result<(Vec<Illustration>, Option<String>), String> {
        let artist = match feed {
            Feed::Artist(id) => Some(*id),
            _ => None,
        };
        if matches!(feed, Feed::Twitter(_) | Feed::Likes) || artist.is_some_and(media::is_twitter) {
            let client = self.twitter(settings)?;
            let page = match feed {
                Feed::Twitter(mode) => client.home_timeline(*mode, cursor).await,
                Feed::Artist(id) => client.user_tweets(media::native_id(*id), cursor).await,
                _ => client.likes(cursor).await,
            }
            .map_err(twitter_error)?;
            return Ok((page.items, page.next_cursor));
        }
        if matches!(feed, Feed::BilibiliUsers) {
            use std::collections::BTreeMap;
            let client = self.bilibili(settings)?;
            let cursors: BTreeMap<u64, String> = if let Some(s) = cursor {
                serde_json::from_str(s).map_err(|_| "Invalid Bilibili page")?
            } else {
                settings
                    .bilibili_user_ids
                    .iter()
                    .map(|&id| (id, String::new()))
                    .collect()
            };
            let mut next = BTreeMap::new();
            let mut seen = HashSet::new();
            let mut works = vec![];
            for (id, offset) in cursors {
                let page = client
                    .space_feed(id, (!offset.is_empty()).then_some(offset.as_str()))
                    .await
                    .map_err(|_| {
                        "Could not load Bilibili user feed. Check the session and user IDs."
                    })?;
                works.extend(page.items.into_iter().filter(|work| seen.insert(work.id)));
                if let Some(cursor) = page.next_cursor.filter(|c| !c.is_empty() && *c != offset) {
                    next.insert(id, cursor);
                }
            }
            works.sort_by_key(|w| std::cmp::Reverse(w.create_date));
            return Ok((
                works,
                (!next.is_empty()).then(|| serde_json::to_string(&next).unwrap()),
            ));
        }
        if matches!(feed, Feed::Bilibili) || artist.is_some_and(media::is_bilibili) {
            let client = self.bilibili(settings)?;
            let page = if let Some(id) = artist {
                client.space_feed(media::native_id(id), cursor).await
            } else {
                client
                    .following_feed(cursor.and_then(|s| s.parse().ok()).unwrap_or(1))
                    .await
            }
            .map_err(|e| match e {
                bilibili::BilibiliError::Auth(_) => {
                    "Bilibili login expired. Replace the exported cookie file and reconnect"
                }
                bilibili::BilibiliError::RateLimited(_) => {
                    "Bilibili rate limit reached. Try again later"
                }
                _ => "Bilibili request failed",
            })?;
            return Ok((page.items, page.next_cursor));
        }
        let api = self.pixiv().await?;
        let error = pixiv_error;
        let page = if let Some(url) = cursor {
            api.fetch_by_next_url::<SearchedIllusts>(url)
                .await
                .map_err(error)?
        } else {
            match feed {
                Feed::Recommended => {
                    let page = api
                        .get_recommended_illusts(&Default::default())
                        .await
                        .map_err(error)?;
                    return Ok((page.illusts, page.next_url));
                }
                Feed::Following => api
                    .get_follow_feed(&Default::default())
                    .await
                    .map_err(error)?,
                Feed::Ranking | Feed::Chart(_) | Feed::DatedChart(..) => {
                    let page = api
                        .get_ranked_illusts(&RankedIllustsFilter {
                            date: if let Feed::DatedChart(_, date) = feed {
                                Some(date.clone())
                            } else {
                                None
                            },
                            mode: Some(
                                if let Feed::Chart(mode) | Feed::DatedChart(mode, _) = feed {
                                    *mode
                                } else {
                                    FilterMode::Day
                                },
                            ),
                            ..Default::default()
                        })
                        .await
                        .map_err(error)?;
                    return Ok((page.illusts, page.next_url));
                }
                Feed::Search(filter) => api.search_illusts(filter).await.map_err(error)?,
                Feed::Artwork(id) => {
                    let detail = api.get_illust_detail(*id).await.map_err(|_| {
                        "Cannot open this Pixiv artwork. Check the ID and access permissions"
                    })?;
                    return Ok((vec![detail.illust], None));
                }
                Feed::Artist(id) => {
                    let page = api
                        .get_user_illusts(&UserIllustQuery {
                            user_id: *id,
                            illust_type: None,
                            filter: None,
                            offset: None,
                        })
                        .await
                        .map_err(error)?;
                    return Ok((page.illusts, page.next_url));
                }
                Feed::PixivBookmarks => {
                    let user_id = Some(api.user_id_ensured().await.map_err(error)?);
                    api.get_bookmarks(&V2Filter {
                        user_id,
                        ..Default::default()
                    })
                    .await
                    .map_err(error)?
                }
                _ => return Err("Unsupported Pixiv feed".into()),
            }
        };
        Ok((page.illusts, page.next_url))
    }

    pub async fn update_queries(&mut self, settings: &Settings) -> Result<(), String> {
        let config = self
            .twitter(settings)?
            .refresh_query_ids()
            .await
            .map_err(|_| "Could not refresh Twitter query IDs")?;
        let path = super::twitter::graphql_write_path().ok_or("No query ID file location")?;
        config.save_queries(&path).map_err(|e| e.to_string())?;
        self.twitter = None;
        Ok(())
    }

    /// Checkpoint the provider cursor with the corresponding page. An
    /// interrupted refresh never discards the existing local collection. Reads
    /// the complete list, which can take many minutes.
    pub async fn sync(
        &mut self,
        settings: &Settings,
        likes: bool,
        cancel: &std::sync::atomic::AtomicBool,
        progress: impl Fn(crate::intelligence::Progress),
    ) -> Result<usize, String> {
        let mode = if saved_cursor(&AppPaths::discover().bookmarks_file(), likes)?.is_some() {
            Walk::Resume
        } else {
            Walk::Full
        };
        self.walk_bookmarks(settings, likes, mode, cancel, progress)
            .await
            .map(|(count, _)| count)
    }

    /// Import what was bookmarked since the last sync, then continue an
    /// interrupted import if there is one. Unlike [`Self::sync`], this does
    /// not re-read a complete collection. Returns the number of new works and
    /// why the interrupted import could not continue.
    pub async fn sync_latest(
        &mut self,
        settings: &Settings,
        likes: bool,
        cancel: &std::sync::atomic::AtomicBool,
        progress: impl Fn(crate::intelligence::Progress),
    ) -> Result<(usize, Option<String>), String> {
        let paths = AppPaths::discover();
        let session = self.feed_worker(settings, &bookmark_feed(likes)).await?;
        latest_bookmarks(&paths, likes, cancel, progress, async |cursor| {
            session.bookmark_page(settings, likes, cursor, cancel).await
        })
        .await
    }

    /// One page of bookmarks, or an error soon after `cancel` is set. An
    /// abandoned request still finishes on its own: dropping it during a token
    /// refresh would lose the rotated token and sign the user out.
    async fn bookmark_page(
        &self,
        settings: &Settings,
        likes: bool,
        cursor: Option<String>,
        cancel: &std::sync::atomic::AtomicBool,
    ) -> Result<BookmarkPage, String> {
        let (mut session, settings) = (self.clone(), settings.clone());
        let request = tokio::spawn(async move {
            session
                .page(&settings, &bookmark_feed(likes), cursor.as_deref())
                .await
        });
        tokio::select! {
            page = request => page.map_err(|e| e.to_string())?,
            _ = cancelled(cancel) => Err("Sync cancelled".into()),
        }
    }

    async fn walk_bookmarks(
        &mut self,
        settings: &Settings,
        likes: bool,
        mode: Walk,
        cancel: &std::sync::atomic::AtomicBool,
        progress: impl Fn(crate::intelligence::Progress),
    ) -> Result<(usize, bool), String> {
        let session = self.feed_worker(settings, &bookmark_feed(likes)).await?;
        walk_pages(
            &AppPaths::discover(),
            likes,
            mode,
            false,
            cancel,
            progress,
            async |cursor| session.bookmark_page(settings, likes, cursor, cancel).await,
        )
        .await
    }

    async fn transfer(
        &mut self,
        settings: &Settings,
        id: u64,
        seed: Option<Illustration>,
    ) -> Result<super::jobs::IllustDownloader, String> {
        use super::jobs::{DownloadOrigin, IllustDownloader};
        use crate::app::state::ImageFetcher;
        let seed = seed.filter(|w| !core::collect_download_urls(w).is_empty());
        let origin = if media::is_twitter(id) {
            DownloadOrigin::Twitter {
                client: if seed.is_none() {
                    Some(self.twitter(settings)?.clone())
                } else {
                    None
                },
                seed,
            }
        } else if media::is_bilibili(id) {
            DownloadOrigin::Bilibili {
                client: if seed.is_none() {
                    Some(self.bilibili(settings)?.clone())
                } else {
                    None
                },
                seed,
            }
        } else {
            DownloadOrigin::Pixiv(Some(self.pixiv().await?.clone()))
        };
        let gallery = settings
            .gallery_path
            .clone()
            .unwrap_or_else(core::default_gallery_dir);
        let http = self
            .http
            .get_or_insert_with(|| super::build_image_http_client(settings.proxy.as_deref()))
            .clone();
        // Pages already opened in the viewer are copied from the original cache.
        Ok(IllustDownloader::new(
            origin,
            ImageFetcher {
                http: Arc::new(http),
                ..Default::default()
            },
            id,
            gallery,
        )
        .with_cache(self.image_cache(settings, HashSet::new)))
    }

    pub async fn download(
        &mut self,
        settings: &Settings,
        work: Illustration,
        transfers: Transfers,
    ) -> Result<(), String> {
        let id = work.id;
        io::library::edit_queue(|q| {
            q.enqueue(id);
        })?;
        transfers.0.lock().unwrap().queue_changed = true;
        self.run_queue(settings, Some(work), &Default::default(), transfers, |_| {})
            .await
    }

    /// Re-read priorities between batches and persist completions together.
    /// A temporary network failure keeps its request pending for resume.
    pub async fn run_queue(
        &mut self,
        settings: &Settings,
        single: Option<Illustration>,
        cancel: &std::sync::atomic::AtomicBool,
        transfers: Transfers,
        progress: impl Fn(crate::intelligence::Progress) + Send + Sync + 'static,
    ) -> Result<(), String> {
        use super::jobs::Transfer;
        use crate::io::library::{edit_queue, BookmarkLibrary, DownloadQueue};
        use std::sync::atomic::Ordering;
        let paths = AppPaths::discover();
        let progress = Arc::new(progress);
        let stop = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let mut seeds: HashMap<_, _> = if single.is_some() {
            HashMap::new()
        } else {
            BookmarkLibrary::try_load(&paths.bookmarks_file())?
                .illusts
                .into_iter()
                .map(|w| (w.id, w))
                .collect()
        };
        let one = single.as_ref().map(|w| w.id);
        if let Some(work) = single {
            seeds.insert(work.id, work);
        }
        loop {
            if cancel.load(Ordering::Relaxed) {
                return Ok(());
            }
            let queue = DownloadQueue::open(&paths.download_queue_file())?;
            let mut tasks = tokio::task::JoinSet::new();
            let mut issue = None;
            for &id in queue
                .remaining
                .iter()
                .filter(|&&id| one.map_or(true, |x| x == id))
                .take(settings.download_concurrency.clamp(1, 12))
            {
                let Some(active) = transfers.start(id) else {
                    if one.is_some() {
                        return Err("Already downloading".into());
                    }
                    continue;
                };
                let mut task = match self.transfer(settings, id, seeds.remove(&id)).await {
                    Ok(task) => task,
                    Err(e) => {
                        issue = Some(e);
                        break;
                    }
                };
                let report = progress.clone();
                let stop = stop.clone();
                let done = queue.done() as u64;
                let total = queue.total as u64;
                tasks.spawn(async move {
                    // Resolving may rotate the Pixiv token, so let it finish.
                    // After that, a transfer can stop at any point.
                    let mut resolved = false;
                    loop {
                        let event = tokio::select! {
                            event = task.next() => event,
                            _ = cancelled(&stop), if resolved => None,
                        };
                        let Some(event) = event else { break };
                        resolved = true;
                        match event {
                            Transfer::DownloadProgress(id, fraction, speed) => {
                                active.update(fraction);
                                report(crate::intelligence::Progress {
                                    stage: format!(
                                        "{} · {:.0}% · {:.1} MiB/s",
                                        media::native_id(id),
                                        fraction * 100.,
                                        speed / 1048576.
                                    ),
                                    done,
                                    total,
                                })
                            }
                            Transfer::DownloadCompleted(id, result) => return (id, result),
                        }
                    }
                    (
                        id,
                        Err(pixivj_rs::error::PixivError::Internal("Interrupted".into())),
                    )
                });
            }
            if tasks.is_empty() {
                if one.is_some_and(|id| queue.is_failed(id)) {
                    return Err("Permanently failed. Retry in the queue".into());
                }
                return issue.map_or(Ok(()), Err);
            }
            let mut completed = vec![];
            loop {
                let result = tokio::select! {
                    result = tasks.join_next() => result,
                    // Unfinished transfers stay queued. Finished ones count.
                    _ = cancelled(cancel), if !stop.load(Ordering::Relaxed) => {
                        stop.store(true, Ordering::Relaxed);
                        continue;
                    }
                };
                let Some(result) = result else { break };
                let (id, result) = result.map_err(|_| "Download worker stopped")?;
                match result {
                    Ok(()) => completed.push((id, true)),
                    Err(pixivj_rs::error::PixivError::HttpStatus(404 | 410, _)) => {
                        completed.push((id, false));
                        if one.is_some() {
                            issue = Some("Artwork is no longer available".into());
                        }
                    }
                    Err(_) => {
                        issue =
                            Some("Download paused after a request failed. Resume to retry".into())
                    }
                }
            }
            if !completed.is_empty() {
                edit_queue(|q| {
                    for &(id, ok) in &completed {
                        if ok {
                            q.mark_done(id)
                        } else {
                            q.mark_failed(id)
                        }
                    }
                })?;
                transfers.0.lock().unwrap().queue_changed = true;
            }
            if stop.load(Ordering::Relaxed) {
                return Ok(());
            }
            if let Some(e) = issue {
                return Err(e);
            }
            if one.is_some() {
                return Ok(());
            }
        }
    }

    pub async fn bookmark(
        &mut self,
        settings: &Settings,
        mut work: Illustration,
        add: bool,
    ) -> Result<(), String> {
        let id = work.id;
        let path = AppPaths::discover().bookmarks_file();
        if media::is_twitter(id) {
            self.twitter(settings)?
                .set_like(media::native_id(id), add)
                .await
                .map_err(|_| "Cannot update Twitter like")?;
        } else if media::is_pixiv(id) {
            let api = self.pixiv().await?;
            if add {
                api.add_bookmark(&AddBookmark::new(id))
                    .await
                    .map_err(|_| "Cannot add Pixiv bookmark")?;
            } else {
                api.remove_bookmark(id)
                    .await
                    .map_err(|_| "Cannot remove Pixiv bookmark")?;
            }
        }
        // Network requests overlap. Serialize only the local read/modify/write
        // so simultaneous likes cannot publish competing revisions.
        tokio::task::spawn_blocking(move || {
            static WRITE: std::sync::Mutex<()> = std::sync::Mutex::new(());
            let _guard = WRITE.lock().map_err(|_| "Bookmark writer stopped")?;
            let mut library = io::library::BookmarkLibrary::try_load(&path)?;
            if add {
                work.is_bookmarked = Some(true);
                library.prepend(vec![work]);
            } else {
                library.remove(id);
            }
            library.save_atomic(&path)
        })
        .await
        .map_err(|_| "Bookmark writer stopped")??;
        if media::is_bilibili(id) {
            if let Ok(client) = self.bilibili(settings) {
                let _ = super::bilibili::set_like(client.clone(), id, add).await;
            }
        }
        Ok(())
    }

    pub async fn follow(&mut self, user: u64, add: bool) -> Result<(), String> {
        if !media::is_pixiv(user) {
            return Err("Only Pixiv supports following here".into());
        }
        let api = self.pixiv().await?;
        let request = FollowUserRequest::new(user);
        if add {
            api.follow_user(&request).await
        } else {
            api.unfollow_user(&request).await
        }
        .map_err(|_| "Could not update Pixiv follow status".into())
    }

    pub async fn comments(
        &mut self,
        settings: &Settings,
        work: &Illustration,
        cursor: Option<&str>,
    ) -> Result<Comments, String> {
        let id = work.id;
        if media::is_twitter(id) {
            let (comments, next_url) = self
                .twitter(settings)?
                .replies(media::native_id(id), cursor)
                .await
                .map_err(|_| "Cannot load Twitter replies")?;
            return Ok(Comments { comments, next_url });
        }
        if media::is_bilibili(id) {
            let oid = work
                .provider_data
                .as_ref()
                .and_then(|p| p.comment_oid.clone());
            return super::bilibili::fetch_comments(
                self.bilibili(settings)?.clone(),
                id,
                oid,
                cursor.and_then(|n| n.parse().ok()).unwrap_or(0),
            )
            .await
            .map_err(|_| "Cannot load Bilibili comments. Check the exported cookie file".into());
        }
        let api = self.pixiv().await?;
        if let Some(cursor) = cursor {
            api.fetch_by_next_url(cursor).await
        } else {
            api.get_illust_comments(&IllustCommentsFilter {
                illust_id: id,
                last_comment_id: None,
            })
            .await
        }
        .map_err(|_| "Cannot load Pixiv comments".into())
    }

    /// Keep the same HTTP pool and disk inventory for thumbnails, avatars
    /// and originals, even if workers are cloned before the first cache hit.
    pub fn image_worker(&mut self, settings: &Settings) -> Self {
        self.http
            .get_or_insert_with(|| super::build_image_http_client(settings.proxy.as_deref()));
        self.clone()
    }

    fn image_cache(
        &self,
        settings: &Settings,
        retained: impl FnOnce() -> HashSet<String>,
    ) -> Arc<ImageCache> {
        self.cache
            .get_or_init(|| {
                Arc::new(ImageCache::with_limit(
                    AppPaths::discover().image_cache_dir(),
                    64 << 20,
                    settings.image_cache_mib.saturating_mul(1 << 20),
                    retained(),
                ))
            })
            .clone()
    }

    /// Bounded concurrent requests. Existing cache files are shared with the
    /// gallery. The default offline library never invokes this method.
    pub async fn previews(
        &mut self,
        settings: &Settings,
        requests: Vec<(u64, String)>,
        retained: impl FnOnce() -> HashSet<String>,
    ) -> HashMap<u64, PathBuf> {
        let cache = self.image_cache(settings, retained);
        let http = self
            .http
            .get_or_insert_with(|| super::build_image_http_client(settings.proxy.as_deref()))
            .clone();
        let mut jobs = tokio::task::JoinSet::new();
        let mut paths = HashMap::new();
        for (id, url) in requests {
            if !url.starts_with("https://") {
                continue;
            }
            let (path, cached) = cache.preview_path(&url);
            paths.insert(id, path);
            if cached {
                continue;
            }
            if jobs.len() >= 6 {
                jobs.join_next().await;
            }
            let cache = cache.clone();
            let request = media::provider_of(id).image_request(&http, &url);
            jobs.spawn(async move {
                if let Ok(bytes) = receive(request, 16 << 20, |_| {}).await {
                    cache.insert_async(&url, bytes).await;
                }
            });
        }
        while jobs.join_next().await.is_some() {}
        paths.retain(|_, p| p.is_file());
        paths
    }

    /// Early bookmark exports may contain counts and titles but no image URLs.
    /// Resolve these only from explicit viewer or preview-fetch actions.
    pub async fn detail(&mut self, settings: &Settings, id: u64) -> Result<Illustration, String> {
        let work = if media::is_twitter(id) {
            self.twitter(settings)?
                .tweet(media::native_id(id))
                .await
                .map_err(|_| "Cannot open Twitter details")?
        } else if media::is_bilibili(id) {
            self.bilibili(settings)?
                .dynamic(media::native_id(id))
                .await
                .map_err(|_| "Cannot open Bilibili details. Check the exported cookie file")?
        } else {
            self.pixiv()
                .await?
                .get_illust_detail(id)
                .await
                .map_err(|_| "Cannot open Pixiv details")?
                .illust
        };
        if work.id != id {
            return Err("Provider returned the wrong artwork".into());
        }
        io::meta_cache::save_detail(id, &work);
        Ok(work)
    }

    pub async fn original(
        &mut self,
        settings: &Settings,
        work: &Illustration,
        page: usize,
        progress: impl Fn(f32),
    ) -> Result<Vec<u8>, String> {
        // Filtering missing URLs out of an array shifts the remaining pages.
        let detail;
        let url = if let Some(url) = core::original_url(work, page) {
            url
        } else {
            detail = match io::meta_cache::load_detail(work.id)
                .filter(|d| core::original_url(d, page).is_some())
            {
                Some(cached) => cached,
                None => self.detail(settings, work.id).await?,
            };
            core::original_url(&detail, page).ok_or("No original image URL")?
        };
        if !url.starts_with("https://") {
            return Err("Invalid original image URL".into());
        }
        let cache = self.image_cache(settings, HashSet::new);
        let http = self
            .http
            .get_or_insert_with(|| super::build_image_http_client(settings.proxy.as_deref()));
        cached_original(
            &cache,
            url,
            media::provider_of(work.id).image_request(http, url),
            progress,
        )
        .await
    }
}

async fn cached_original(
    cache: &ImageCache,
    url: &str,
    request: reqwest::RequestBuilder,
    progress: impl Fn(f32),
) -> Result<Vec<u8>, String> {
    const LIMIT: usize = 128 << 20;
    if let Some(bytes) = cache.get_bounded(url, LIMIT) {
        return Ok(bytes.to_vec());
    }
    let bytes = receive(request, LIMIT, progress).await?;
    cache.insert_async(url, bytes.clone()).await;
    Ok(bytes)
}

async fn receive(
    request: reqwest::RequestBuilder,
    limit: usize,
    progress: impl Fn(f32),
) -> Result<Vec<u8>, String> {
    let mut response = request
        .timeout(std::time::Duration::from_secs(45))
        .send()
        .await
        .and_then(|r| r.error_for_status())
        .map_err(|_| "Image request failed")?;
    let length = response.content_length().filter(|n| *n > 0);
    let mut bytes = Vec::new();
    while let Some(chunk) = response
        .chunk()
        .await
        .map_err(|_| "Image transfer interrupted")?
    {
        if bytes.len() + chunk.len() > limit {
            return Err("Image exceeds the size budget".into());
        }
        bytes.extend_from_slice(&chunk);
        if let Some(total) = length {
            progress((bytes.len() as f32 / total as f32).min(1.));
        }
    }
    image::guess_format(&bytes).map_err(|_| "Unsupported image format")?;
    Ok(bytes)
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    #[tokio::test]
    async fn originals_are_reused_in_memory_and_after_reopening() {
        let dir = tempfile::tempdir().unwrap();
        let mut png = std::io::Cursor::new(Vec::new());
        image::RgbaImage::new(3, 5)
            .write_to(&mut png, image::ImageFormat::Png)
            .unwrap();
        let bytes = png.into_inner();
        let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0))
            .await
            .unwrap();
        let addr = listener.local_addr().unwrap();
        let client = reqwest::Client::builder().no_proxy().build().unwrap();
        let data = bytes.clone();
        let serve = tokio::spawn(async move {
            // Close the listener after exactly one request per page. A repeated
            // fetch fails even if it would have returned identical bytes.
            for page in [0, 1] {
                let (mut stream, _) = listener.accept().await.unwrap();
                let mut buf = [0; 2048];
                let len = stream.read(&mut buf).await.unwrap();
                assert!(buf[..len].starts_with(format!("GET /{page} ").as_bytes()));
                let headers = format!(
                    "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    data.len()
                );
                stream.write_all(headers.as_bytes()).await.unwrap();
                stream.write_all(&data).await.unwrap();
            }
        });
        for _ in 0..2 {
            let cache = ImageCache::new(dir.path().to_owned(), 1024);
            for page in [0, 1, 0, 1] {
                let url = format!("http://{addr}/{page}");
                assert_eq!(
                    cached_original(&cache, &url, client.get(&url), |_| {})
                        .await
                        .unwrap(),
                    bytes
                );
            }
        }
        serve.await.unwrap();
    }

    /// A provider list served newest first, ten works per page.
    struct Provider {
        works: Vec<u64>,
        requests: std::cell::Cell<usize>,
    }
    impl Provider {
        fn page(&self, cursor: Option<String>) -> Result<BookmarkPage, String> {
            self.requests.set(self.requests.get() + 1);
            // Like the real cursors, this stays put when newer works arrive.
            let start = cursor.map_or(0, |c| {
                let last: u64 = c.parse().unwrap();
                self.works.iter().position(|&id| id == last).unwrap() + 1
            });
            let page = self.works[start.min(self.works.len())..]
                .iter()
                .take(10)
                .copied()
                .map(crate::test_util::mock_illust)
                .collect();
            let next = (start + 10 < self.works.len()).then(|| self.works[start + 9].to_string());
            Ok((page, next))
        }
    }

    #[tokio::test]
    async fn latest_sync_stops_at_the_previous_head_and_fills_gaps() {
        use std::sync::atomic::{AtomicBool, Ordering};
        let dir = tempfile::tempdir().unwrap();
        let paths = AppPaths::rooted(dir.path().to_owned());
        let library = || io::library::BookmarkLibrary::try_load(&paths.bookmarks_file()).unwrap();
        let ids = || library().illusts.iter().map(|w| w.id).collect::<Vec<_>>();
        let cancel = AtomicBool::new(false);
        let mut provider = Provider {
            works: (1..=100).rev().collect(),
            requests: Default::default(),
        };

        // The first import stops after three pages.
        let count = latest_bookmarks(
            &paths,
            false,
            &cancel,
            |_| {},
            async |c| {
                if provider.requests.get() == 2 {
                    cancel.store(true, Ordering::Relaxed);
                }
                provider.page(c)
            },
        )
        .await;
        assert_eq!(count, Ok((30, None)));
        assert_eq!(library().cursor.as_deref(), Some("71"));

        // New bookmarks appear on the site, and one familiar work moves up.
        // The next sync imports them and continues with the older works.
        cancel.store(false, Ordering::Relaxed);
        provider.works.retain(|&id| id != 95);
        provider
            .works
            .splice(0..0, [95].into_iter().chain((101..=112).rev()));
        let sync = async || {
            latest_bookmarks(&paths, false, &cancel, |_| {}, async |c| provider.page(c)).await
        };
        assert_eq!(sync().await, Ok((82, None)));
        assert!(library().cursor.is_none());
        assert_eq!(ids(), provider.works);

        // With nothing new, one page is enough.
        provider.requests.set(0);
        let sync = async || {
            latest_bookmarks(&paths, false, &cancel, |_| {}, async |c| provider.page(c)).await
        };
        assert_eq!(sync().await, Ok((0, None)));
        assert_eq!(provider.requests.get(), 1);

        // Works bookmarked in the app do not hide older ones from the site.
        let mut local = library();
        local.prepend(
            (201..=215)
                .rev()
                .map(crate::test_util::mock_illust)
                .collect(),
        );
        local.save_atomic(&paths.bookmarks_file()).unwrap();
        provider.works.splice(0..0, (201..=215).rev().chain([150]));
        let sync = async || {
            latest_bookmarks(&paths, false, &cancel, |_| {}, async |c| provider.page(c)).await
        };
        assert_eq!(sync().await, Ok((1, None)));
        assert_eq!(ids(), provider.works);

        // A reset library is imported again in full.
        std::fs::remove_dir_all(paths.bookmarks_file().with_extension("store")).unwrap();
        let _ = std::fs::remove_file(paths.bookmarks_file());
        assert_eq!(sync().await, Ok((provider.works.len(), None)));
        assert_eq!(ids(), provider.works);
    }

    #[tokio::test]
    async fn an_interrupted_catch_up_leaves_no_gap() {
        use std::sync::atomic::{AtomicBool, Ordering};
        let dir = tempfile::tempdir().unwrap();
        let paths = AppPaths::rooted(dir.path().to_owned());
        let cancel = AtomicBool::new(false);
        let mut provider = Provider {
            works: (1..=20).rev().collect(),
            requests: Default::default(),
        };
        latest_bookmarks(&paths, true, &cancel, |_| {}, async |c| provider.page(c))
            .await
            .unwrap();
        provider.works.splice(0..0, (21..=60).rev());
        let first = latest_bookmarks(
            &paths,
            true,
            &cancel,
            |_| {},
            async |c| {
                cancel.store(true, Ordering::Relaxed);
                provider.page(c)
            },
        )
        .await;
        assert_eq!(first, Ok((10, None)));
        cancel.store(false, Ordering::Relaxed);
        let rest =
            latest_bookmarks(&paths, true, &cancel, |_| {}, async |c| provider.page(c)).await;
        assert_eq!(rest, Ok((30, None)));
        let library = io::library::BookmarkLibrary::try_load(&paths.bookmarks_file()).unwrap();
        let ids: Vec<_> = library.illusts.iter().map(|w| w.id).collect();
        assert_eq!(ids, provider.works);
    }

    /// A library from before heads were recorded, and its provider list.
    fn legacy(paths: &AppPaths, cursor: Option<&str>) -> Provider {
        let works: Vec<u64> = (1..=2000).rev().collect();
        let mut library = io::library::BookmarkLibrary::try_load(&paths.bookmarks_file()).unwrap();
        library.merge(
            works[5..]
                .iter()
                .copied()
                .map(crate::test_util::mock_illust)
                .collect(),
        );
        library.cursor = cursor.map(str::to_owned);
        library.save_atomic(&paths.bookmarks_file()).unwrap();
        Provider {
            works,
            requests: Default::default(),
        }
    }

    #[tokio::test]
    async fn sync_does_not_read_a_known_history_again() {
        for cursor in [None, Some("400")] {
            let dir = tempfile::tempdir().unwrap();
            let paths = AppPaths::rooted(dir.path().to_owned());
            let provider = legacy(&paths, cursor);
            let cancel = Default::default();
            let sync = async || {
                provider.requests.set(0);
                let result =
                    latest_bookmarks(&paths, false, &cancel, |_| {}, async |c| provider.page(c))
                        .await;
                (result, provider.requests.get())
            };
            // One page with new works, then one without. A leftover cursor
            // costs one more page each time.
            let (result, requests) = sync().await;
            assert_eq!(result, Ok((5, None)));
            assert_eq!(requests, if cursor.is_some() { 3 } else { 2 });
            let library = io::library::BookmarkLibrary::try_load(&paths.bookmarks_file()).unwrap();
            assert_eq!(library.cursor.as_deref(), cursor.map(|_| "390"));
            let ids: Vec<_> = library.illusts.iter().map(|w| w.id).collect();
            assert_eq!(ids, provider.works);
            let (result, requests) = sync().await;
            assert_eq!(result, Ok((0, None)));
            assert_eq!(requests, if cursor.is_some() { 2 } else { 1 });
        }
    }

    #[tokio::test]
    async fn a_failed_older_import_keeps_the_new_bookmarks() {
        let dir = tempfile::tempdir().unwrap();
        let paths = AppPaths::rooted(dir.path().to_owned());
        let provider = legacy(&paths, Some("400"));
        let result = latest_bookmarks(
            &paths,
            false,
            &Default::default(),
            |_| {},
            async |c| match c.as_deref() {
                Some("400") => Err("limited".into()),
                _ => provider.page(c),
            },
        )
        .await;
        assert_eq!(result, Ok((5, Some("limited".into()))));
    }

    #[tokio::test]
    async fn cancel_interrupts_a_stalled_page() {
        use std::sync::atomic::{AtomicBool, Ordering};
        let dir = tempfile::tempdir().unwrap();
        let paths = AppPaths::rooted(dir.path().to_owned());
        let cancel = AtomicBool::new(false);
        let sync = latest_bookmarks(
            &paths,
            true,
            &cancel,
            |_| {},
            async |_| {
                tokio::select! {
                    page = std::future::pending() => page,
                    _ = cancelled(&cancel) => Err("Sync cancelled".into()),
                }
            },
        );
        let stop = async {
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
            cancel.store(true, Ordering::Relaxed);
        };
        let limit = std::time::Duration::from_secs(1);
        let (result, ()) = tokio::time::timeout(limit, async { tokio::join!(sync, stop) })
            .await
            .unwrap();
        assert_eq!(result, Ok((0, None)));
    }
}
