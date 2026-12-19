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
            let token = settings.refresh_token.ok_or("Sign in to Pixiv first")?;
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
            .map_err(|_| "Twitter request failed. Check the cookie file and GraphQL query IDs")?;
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
        let error = |_| "Pixiv request failed. Check your connection and sign-in".to_string();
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
    /// interrupted refresh never discards the existing local collection.
    pub async fn sync(
        &mut self,
        settings: &Settings,
        likes: bool,
        cancel: &std::sync::atomic::AtomicBool,
        progress: impl Fn(crate::intelligence::Progress),
    ) -> Result<usize, String> {
        use io::library::BookmarkLibrary;
        let path = AppPaths::discover().bookmarks_file();
        let mut library = BookmarkLibrary::try_load(&path)?;
        let feed = if likes {
            Feed::Likes
        } else {
            Feed::PixivBookmarks
        };
        let mut cursor = if likes {
            library.twitter_cursor.clone()
        } else {
            library.cursor.clone()
        };
        let mut seen = HashSet::new();
        let mut count = 0;
        while !cancel.load(std::sync::atomic::Ordering::Relaxed) {
            if !seen.insert(cursor.clone()) {
                return Err("Pagination loop. Sync paused".into());
            }
            let (mut page, next) = self.page(settings, &feed, cursor.as_deref()).await?;
            for item in &mut page {
                item.is_bookmarked = Some(true);
            }
            count += library.merge(page).len();
            if likes {
                library.twitter_cursor = next.clone()
            } else {
                library.cursor = next.clone()
            }
            if next.is_none() {
                library.last_full_sync = Some(chrono::Utc::now());
            }
            library.save_atomic(&path)?;
            progress(crate::intelligence::Progress {
                stage: feed.title().into(),
                done: count as u64,
                total: 0,
            });
            if next.is_none() {
                break;
            }
            cursor = next;
        }
        Ok(count)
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
        Ok(IllustDownloader::new(
            origin,
            ImageFetcher {
                http: Arc::new(http),
                ..Default::default()
            },
            id,
            gallery,
        ))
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
                let done = queue.done() as u64;
                let total = queue.total as u64;
                tasks.spawn(async move {
                    while let Some(event) = task.next().await {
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
            while let Some(result) = tasks.join_next().await {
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
                library.merge(vec![work]);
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
}
