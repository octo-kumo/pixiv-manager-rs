use super::*;
use pixiv_manager::app::{
    services::online::{Feed, Session},
    state::{BookmarkedDisplay, Settings},
};
use pixivj_rs::model::Illustration;
use std::{collections::HashMap, sync::OnceLock};

#[derive(Default)]
struct PageProgress {
    cursors: HashSet<String>,
    works: Arc<HashSet<u64>>,
    revision: u64,
    filtered: usize,
}

impl PageProgress {
    fn advance(&mut self, ids: Vec<u64>, next: Option<String>) -> Option<String> {
        // Measure provider progress before hiding bookmarks or applying a
        // local query. A changing cursor alone does not guarantee new work.
        let before = self.works.len();
        Arc::make_mut(&mut self.works).extend(ids);
        next.filter(|s| {
            self.works.len() > before && !s.trim().is_empty() && self.cursors.insert(s.clone())
        })
    }
}

struct PageBuilder {
    prior: Option<Arc<Library>>,
    seen: Arc<HashSet<u64>>,
    marks: Arc<HashMap<u64, bool>>,
    plan: Option<Arc<SearchPlan>>,
    revision: u64,
    append: bool,
}

impl PageBuilder {
    fn new(desktop: &Desktop, more: bool) -> Self {
        let browser = &desktop.browser;
        // Reconcile earlier rows once after a library or policy change.
        // During continuous loading only the membership set is shared.
        let rebuild = more && browser.progress.revision != browser.revision;
        Self {
            prior: rebuild.then(|| desktop.library.clone()),
            seen: browser.progress.works.clone(),
            marks: browser.marks.clone(),
            plan: if more && !rebuild {
                browser.page_plan.clone()
            } else {
                None
            },
            revision: browser.revision,
            append: more && !rebuild,
        }
    }

    fn prepare(
        self,
        request: &Feed,
        local: &Library,
        preferences: Settings,
        warning: Option<String>,
        mut works: Vec<Illustration>,
        next: Option<String>,
    ) -> FeedPage {
        let ids = works.iter().map(|w| w.id).collect();
        let bookmarks = local.catalog.bookmark_ids();
        if let Some(prior) = &self.prior {
            let mut all: Vec<_> = prior
                .catalog
                .documents
                .iter()
                .map(|d| d.work.clone())
                .collect();
            all.append(&mut works);
            works = all;
        } else {
            works.retain(|work| !self.seen.contains(&work.id));
        }
        let marked: HashSet<_> = works
            .iter()
            .filter(|w| {
                self.marks.get(&w.id).copied().unwrap_or_else(|| {
                    w.bookmarked()
                        || bookmarks.contains(&w.id)
                        || matches!(request, Feed::Likes | Feed::PixivBookmarks)
                })
            })
            .map(|w| w.id)
            .collect();
        if warning.is_none()
            && preferences.bookmarked_display == BookmarkedDisplay::Hide
            && !matches!(
                request,
                Feed::Artwork(_) | Feed::Likes | Feed::PixivBookmarks
            )
        {
            works.retain(|w| !marked.contains(&w.id));
        }
        let mut data = local.feed_page(works, &marked, matches!(request, Feed::BilibiliUsers));
        data.settings = preferences;
        data.warning = warning;
        if let Some(prior) = self.prior {
            for (&id, path) in &prior.previews {
                data.previews.entry(id).or_insert_with(|| path.clone());
            }
        }
        let matches = self.plan.map(|plan| {
            let hits = plan.execute(&data.catalog, &data.index, &Default::default(), || false);
            (plan, hits)
        });
        FeedPage {
            data,
            ids,
            next,
            revision: self.revision,
            matches,
        }
    }
}

struct FeedPage {
    data: Library,
    ids: Vec<u64>,
    next: Option<String>,
    revision: u64,
    matches: Option<(Arc<SearchPlan>, Vec<SearchHit>)>,
}

struct SavedFeed {
    profile: Option<artist::Artist>,
    feed: Feed,
    library: Arc<Library>,
    scroll: UniformListScrollHandle,
    next: Option<String>,
    progress: PageProgress,
    auto: bool,
}

#[derive(Default)]
pub(super) struct Browser {
    pub profile: Option<artist::Artist>,
    pub feed: Option<Feed>,
    saved: std::collections::VecDeque<SavedFeed>,
    local_scroll: Option<(UniformListScrollHandle, Scope)>,
    pub marks: Arc<HashMap<u64, bool>>,
    pub page_plan: Option<Arc<SearchPlan>>,
    pub publishing: bool,
    staged: Option<FeedPage>,
    revision: u64,
    pub follows: std::collections::HashMap<u64, bool>,
    pub downloads: core::DownloadFiles,
    pub transfers: pixiv_manager::app::services::online::Transfers,
    pub active: HashSet<u64>,
    pub displayed_progress: std::collections::HashMap<u64, f32>,
    progress_task: Option<Task<()>>,
    pub mutations: HashSet<u64>,
    dirty: bool,
    index_pending: bool,
    refreshing: bool,
    pending_downloads: std::collections::VecDeque<SaveRequest>,
    pending_mutations: std::collections::VecDeque<SaveRequest>,
    queued: std::collections::HashMap<u64, usize>,
    pub next: Option<String>,
    pub local: Option<Arc<Library>>,
    pub client: Arc<tokio::sync::Mutex<Session>>,
    sequence: u64,
    pub pending: bool,
    pub filtering: bool,
    pub auto: bool,
    pub load_all: bool,
    continuation: Option<Task<()>>,
    progress: PageProgress,
    pub image: Option<Arc<Image>>,
    pub originals: std::collections::VecDeque<(PageKey, Arc<Image>)>,
    fetching: std::collections::HashMap<PageKey, Arc<std::sync::atomic::AtomicU32>>,
    ahead: std::collections::VecDeque<PageKey>,
    pub loading: Option<Arc<std::sync::atomic::AtomicU32>>,
    pub message: String,
    pub comment_cursor: Option<String>,
    pub comments_message: String,
    pub assets: std::collections::HashMap<String, std::path::PathBuf>,
}

pub(super) fn runtime() -> &'static tokio::runtime::Runtime {
    static RUNTIME: OnceLock<tokio::runtime::Runtime> = OnceLock::new();
    RUNTIME.get_or_init(|| {
        tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .expect("network runtime")
    })
}

impl Browser {
    fn advance_page(&mut self, page: &mut FeedPage, more: bool) -> bool {
        let progress = &mut self.progress;
        let previous = progress.works.len();
        self.next = progress.advance(std::mem::take(&mut page.ids), page.next.take());
        if self.next.is_none() {
            self.load_all = false;
        }
        if more && progress.works.len() == previous {
            return false;
        }
        progress.revision = page.revision;
        true
    }

    pub fn reset_page(&mut self) {
        self.staged = None;
        self.page_plan = None;
        self.publishing = false;
    }

    pub fn untouched(&self) -> bool {
        self.sequence == 0
    }

    // Only the displayed original needs GPUI's decoded pixels. The recent
    // pages queue holds compressed bytes for navigation and transforms.
    pub(super) fn set_viewer_image(&mut self, image: Option<Arc<Image>>, cx: &mut App) {
        if let Some(new) = &image {
            new.claim_asset(cx);
        }
        if let Some(old) = std::mem::replace(&mut self.image, image) {
            old.release_asset(cx);
        }
    }
}

impl Desktop {
    pub(super) fn set_auto(&mut self, on: bool, cx: &mut Context<Self>) {
        self.browser.auto = on;
        self.browser.progress.filtered = 0;
        if on && self.hits.is_empty() {
            self.check_pagination(0, cx);
        }
        cx.notify();
    }

    pub(super) fn toggle_load_all(&mut self, cx: &mut Context<Self>) {
        if self.browser.load_all {
            self.browser.load_all = false;
            self.browser.continuation = None;
            // A short gallery must not immediately restart a stopped load.
            self.set_auto(false, cx);
        } else if self.browser.next.is_some() || self.browser.pending {
            self.browser.load_all = true;
            if !self.browser.filtering {
                if let Some(feed) = self.browser.feed.clone() {
                    self.browse(feed, true, cx);
                }
            }
        }
        cx.notify();
    }

    pub(super) fn check_pagination(&mut self, remaining_rows: usize, cx: &mut Context<Self>) {
        if self.browser.pending
            || self.browser.filtering
            || self.incoming.is_some()
            || self.browser.next.is_none()
            || !(self.browser.load_all || (self.browser.auto && remaining_rows <= 2))
        {
            return;
        }
        let Some(feed) = self.browser.feed.clone() else {
            return;
        };
        if !self.browser.load_all {
            self.browse(feed, true, cx);
        } else if self.browser.continuation.is_none() {
            // Pace continuous loading. Navigation and Stop drop this timer.
            self.browser.continuation = Some(cx.spawn(async move |this, cx| {
                cx.background_executor()
                    .timer(std::time::Duration::from_millis(400))
                    .await;
                let _ = this.update(cx, |d, cx| {
                    d.browser.continuation = None;
                    if d.browser.load_all
                        && !d.browser.filtering
                        && d.browser.feed.as_ref() == Some(&feed)
                    {
                        d.browse(feed, true, cx);
                    }
                });
            }));
        }
    }

    pub(super) fn page_published(&mut self, added_results: bool) {
        let browser = &mut self.browser;
        if added_results {
            browser.progress.filtered = 0;
        } else if browser.auto && !browser.load_all && browser.next.is_some() {
            browser.progress.filtered += 1;
            if browser.progress.filtered >= 3 {
                browser.auto = false;
                self.notice = "No new matches in three pages. Use Feed loading to continue.".into();
            }
        }
    }

    fn remember_feed(&mut self) {
        let Some(feed) = self.browser.feed.clone() else {
            return;
        };
        if self.library.catalog.documents.is_empty() || self.library.warning.is_some() {
            return;
        }
        self.browser.saved.retain(|entry| entry.feed != feed);
        self.browser.saved.push_front(SavedFeed {
            profile: self.browser.profile.clone(),
            feed,
            library: self.incoming.as_ref().unwrap_or(&self.library).clone(),
            scroll: self.scroll.clone(),
            next: self.browser.next.clone(),
            progress: std::mem::take(&mut self.browser.progress),
            auto: self.browser.auto,
        });
        self.browser.saved.truncate(6);
    }
    pub(super) fn discard_feeds(&mut self) {
        self.browser.revision += 1;
        self.browser.saved.clear();
    }
    pub(super) fn offline(&mut self) {
        self.remember_feed();
        self.glide = None;
        if let Some((scroll, scope)) = self.browser.local_scroll.take() {
            self.spec.scope = scope;
            self.scroll = scroll;
        }
        self.browser.sequence += 1;
        self.browser.pending = false;
        self.browser.continuation = None;
        self.browser.load_all = false;
        self.browser.auto = false;
        self.browser.progress = PageProgress::default();
        self.browser.feed = None;
        self.browser.profile = None;
        self.browser.next = None;
        if let Some(library) = self.browser.local.take() {
            self.replace_library(library)
        }
    }
    pub(super) fn browse(&mut self, feed: Feed, more: bool, cx: &mut Context<Self>) {
        if !more {
            self.glide = None;
            self.browser.continuation = None;
            self.browser.load_all = false;
            if self.browser.feed.as_ref() != Some(&feed) {
                if self.browser.feed.is_none() {
                    self.browser.local_scroll = Some((self.scroll.clone(), self.spec.scope));
                }
                self.remember_feed();
                if let Some(index) = self.browser.saved.iter().position(|e| e.feed == feed) {
                    let page = self.browser.saved.remove(index).unwrap();
                    self.browser.sequence += 1;
                    self.browser.pending = false;
                    self.browser
                        .local
                        .get_or_insert_with(|| self.library.clone());
                    self.browser.feed = Some(feed);
                    self.browser.auto = page.auto;
                    self.browser.next = page.next;
                    self.browser.profile = page.profile;
                    self.viewer = None;
                    self.browser.progress = page.progress;
                    self.scroll = page.scroll;
                    self.spec.scope = Scope::Combined;
                    self.replace_library(page.library);
                    self.refresh(cx);
                    return;
                }
            }
            self.browser.auto = true;
            self.browser.progress = PageProgress::default();
        } else if self.browser.pending
            || self.browser.publishing
            || self.browser.next.is_none()
            || self.incoming.is_some()
        {
            return;
        }
        let local = self
            .browser
            .local
            .as_ref()
            .or(self.incoming.as_ref())
            .unwrap_or(&self.library)
            .clone();
        let previous_local = local.clone();
        let preferences = (*self.preferences).clone();
        let builder = PageBuilder::new(self, more);
        let append = builder.append;
        let cursor = if more {
            self.browser.next.clone()
        } else {
            None
        };
        self.browser.sequence += 1;
        let sequence = self.browser.sequence;
        self.browser.pending = true;
        self.notice.clear();
        let client = self.browser.client.clone();
        let request = feed.clone();
        if !more {
            self.scroll = UniformListScrollHandle::new();
            // Commit navigation before awaiting the provider. A late response
            // can never replace a newer destination (sequence guard below).
            self.browser.local = Some(local.clone());
            self.browser.feed = Some(feed.clone());
            self.browser.profile = None;
            self.browser.next = None;
            self.spec.scope = Scope::Combined;
            self.replace_library(Default::default());
        }
        cx.notify();
        cx.spawn(async move |this, cx| {
            let result = cx
                .background_executor()
                .spawn(async move {
                    let page = runtime().block_on(async {
                        let mut client = client
                            .lock()
                            .await
                            .feed_worker(&preferences, &request)
                            .await?;
                        client.page(&preferences, &request, cursor.as_deref()).await
                    });
                    let mut warning = None;
                    let (works, next) = match page {
                        Ok(page) => page,
                        Err(error) => {
                            let Feed::Artist(id) = request else {
                                return Err(error);
                            };
                            if more {
                                return Err(error);
                            }
                            let saved: Vec<_> = local
                                .catalog
                                .documents
                                .iter()
                                .filter(|d| d.work.user.as_ref().is_some_and(|u| u.id == id))
                                .map(|d| d.work.clone())
                                .collect();
                            if saved.is_empty() {
                                return Err(error);
                            }
                            warning = Some(format!("{error}. Showing artwork from your library."));
                            (saved, None)
                        }
                    };
                    let local = if warning.is_none()
                        && matches!(
                            request,
                            Feed::Bilibili | Feed::BilibiliUsers | Feed::Artist(_)
                        )
                        && works
                            .iter()
                            .any(|w| media::is_bilibili(w.id) && w.bookmarked())
                    {
                        let path = AppPaths::discover().bookmarks_file();
                        let mut library = io::library::BookmarkLibrary::try_load(&path)?;
                        let liked = works
                            .iter()
                            .filter(|w| media::is_bilibili(w.id) && w.bookmarked())
                            .cloned()
                            .collect();
                        if library.prepend(liked) > 0 {
                            library.save_atomic(&path)?;
                            Arc::new(Library::reload()?)
                        } else {
                            local
                        }
                    } else {
                        local
                    };
                    let page = builder.prepare(&request, &local, preferences, warning, works, next);
                    Ok::<_, String>((local, page))
                })
                .await;
            let _ = this.update(cx, |this, cx| {
                if sequence != this.browser.sequence {
                    // A restored feed may have been waiting on this snapshot.
                    this.try_append_page(cx);
                    return;
                }
                this.browser.pending = false;
                match result {
                    Ok((local, mut page)) => {
                        if this
                            .browser
                            .local
                            .as_ref()
                            .is_some_and(|l| Arc::ptr_eq(l, &previous_local))
                        {
                            this.browser.local = Some(local);
                        }
                        this.browser.feed = Some(feed);
                        if append {
                            this.browser.pending = true;
                            this.browser.staged = Some(page);
                            this.try_append_page(cx);
                            return;
                        }
                        if !this.browser.advance_page(&mut page, more) {
                            cx.notify();
                            return;
                        }
                        if more {
                            this.incoming = Some(Arc::new(page.data));
                        } else {
                            this.replace_library(Arc::new(page.data));
                            if let Some(Feed::Artist(id)) = this.browser.feed {
                                this.load_artist(id, cx);
                            }
                        }
                        this.refresh(cx)
                    }
                    Err(e) => {
                        this.browser.load_all = false;
                        this.browser.auto = false;
                        this.serial.fetch_add(1, Ordering::Relaxed);
                        this.browser.filtering = false;
                        this.notice = e;
                        this.browser.client = Default::default();
                    }
                }
                cx.notify()
            });
        })
        .detach();
    }

    // An overlapping search can still hold the active feed. Its completion
    // retries the staged page even when a newer query cancelled the search.
    pub(super) fn try_append_page(&mut self, cx: &mut Context<Self>) {
        let Some(data) = Arc::get_mut(&mut self.library) else {
            return;
        };
        let Some(mut page) = self.browser.staged.take() else {
            return;
        };
        self.browser.pending = false;
        if !self.browser.advance_page(&mut page, true) {
            cx.notify();
            return;
        }
        let offset = data.catalog.documents.len();
        data.append_feed(page.data);
        if let Some((_, mut hits)) = page.matches.filter(|(plan, _)| {
            self.browser
                .page_plan
                .as_ref()
                .is_some_and(|p| Arc::ptr_eq(p, plan))
        }) {
            for hit in &mut hits {
                hit.row += offset;
            }
            let added = !hits.is_empty();
            Arc::make_mut(&mut self.hits).extend(hits);
            self.page_published(added);
            if self.hits.is_empty() || self.browser.load_all {
                self.check_pagination(0, cx);
            }
            cx.notify();
        } else {
            // Old hits still address the same rows until the global sort or
            // a newer query publishes a replacement result set.
            self.browser.publishing = true;
            self.refresh(cx);
        }
    }

    // One timer per window, independent of the animation frame rate. Stalled
    // transfers and downloads behind a different viewer don't need redraws.
    pub(super) fn watch_transfers(&mut self, cx: &mut Context<Self>) {
        let browser = &mut self.browser;
        if self.manager.open
            || (browser.active.is_empty()
                && browser.loading.is_none()
                && self.manager.running != Some(manage::Action::Resume))
        {
            browser.progress_task = None;
            browser.displayed_progress.clear();
            return;
        }
        self.sample_transfers();
        if self.browser.progress_task.is_some() {
            return;
        }
        self.browser.progress_task = Some(cx.spawn(async move |this, cx| loop {
            cx.background_executor()
                .timer(std::time::Duration::from_millis(100))
                .await;
            if this
                .update(cx, |d, cx| {
                    if d.sample_transfers() {
                        cx.notify();
                    }
                })
                .is_err()
            {
                break;
            }
        }));
    }

    pub(super) fn sample_transfers(&mut self) -> bool {
        let browser = &mut self.browser;
        let mut progress = browser.transfers.snapshot();
        if let Some((i, _)) = self.viewer {
            let id = self.hits[i].key.id;
            progress.retain(|&key, _| key == id);
            if let Some(loading) = &browser.loading {
                progress.insert(id, f32::from_bits(loading.load(Ordering::Relaxed)));
            }
        }
        if progress == browser.displayed_progress {
            return false;
        }
        let visible_change = self.viewer.is_some()
            || self.gallery.visible.iter().any(|range| {
                self.hits
                    .get(range.clone())
                    .unwrap_or_default()
                    .iter()
                    .any(|h| progress.get(&h.key.id) != browser.displayed_progress.get(&h.key.id))
            });
        browser.displayed_progress = progress;
        visible_change
    }

    pub(super) fn remote_image(&mut self, i: usize, page: usize, cx: &mut Context<Self>) {
        self.browser.set_viewer_image(None, cx);
        self.browser.loading = None;
        self.browser.message.clear();
        let id = self.hits[i].key.id;
        let key = PageKey { id, page };
        self.browser.ahead = self
            .page_list(i)
            .into_iter()
            .filter(|&p| p > page)
            .take(self.preferences.auto_preload.min(8) as usize)
            .map(|page| PageKey { id, page })
            .collect();
        if !self.files(id).is_some_and(|p| p.contains_key(&page)) {
            if let Some(pos) = self.browser.originals.iter().position(|(k, _)| *k == key) {
                let entry = self.browser.originals.remove(pos).unwrap();
                self.browser.set_viewer_image(Some(entry.1.clone()), cx);
                self.browser.originals.push_front(entry);
            } else {
                // Switching back during a transfer reattaches its progress.
                self.request_original(i, key, cx);
                self.browser.loading = self.browser.fetching.get(&key).cloned();
                self.browser.message = "Loading original…".into();
                return;
            }
        }
        self.preload_originals(cx);
    }

    fn preload_originals(&mut self, cx: &mut Context<Self>) {
        let Some((i, _)) = self.viewer else { return };
        if self.browser.loading.is_some() {
            return;
        }
        while self.browser.fetching.len() < 2 {
            let Some(key) = self.browser.ahead.pop_front() else {
                break;
            };
            let work = &self.library.catalog.documents[self.hits[i].row].work;
            if key.id == work.id
                && core::original_url(work, key.page).is_some()
                && !self
                    .files(key.id)
                    .is_some_and(|f| f.contains_key(&key.page))
                && !self.browser.originals.iter().any(|(k, _)| *k == key)
            {
                self.request_original(i, key, cx);
            }
        }
    }

    pub(super) fn request_original(&mut self, i: usize, key: PageKey, cx: &mut Context<Self>) {
        if self.browser.fetching.contains_key(&key) {
            return;
        }
        let work = self.library.catalog.documents[self.hits[i].row]
            .work
            .clone();
        let settings = self.preferences.clone();
        let client = self.gallery.network.clone();
        let progress = Arc::new(std::sync::atomic::AtomicU32::new(0));
        self.browser.fetching.insert(key, progress.clone());
        cx.spawn(async move |this, cx| {
            let result = cx
                .background_executor()
                .spawn(async move {
                    runtime().block_on(async {
                        let mut worker = client.lock().await.image_worker(&settings);
                        let bytes = worker
                            .original(&settings, &work, key.page, |f| {
                                progress.store(f.to_bits(), Ordering::Relaxed)
                            })
                            .await?;
                        let format = match ::image::guess_format(&bytes) {
                            Ok(::image::ImageFormat::Png) => ImageFormat::Png,
                            Ok(::image::ImageFormat::Jpeg) => ImageFormat::Jpeg,
                            Ok(::image::ImageFormat::WebP) => ImageFormat::Webp,
                            Ok(::image::ImageFormat::Gif) => ImageFormat::Gif,
                            _ => return Err("Unsupported image".to_owned()),
                        };
                        Ok(Arc::new(Image::from_bytes(format, bytes)))
                    })
                })
                .await;
            let _ = this.update(cx, |this, cx| {
                this.browser.fetching.remove(&key);
                let failed = result.is_err();
                let current = this
                    .viewer
                    .is_some_and(|(i, p)| p == key.page && this.hits[i].key.id == key.id);
                if let Ok(image) = &result {
                    // Retain completed pages even if the user already moved on.
                    let recent = &mut this.browser.originals;
                    recent.push_front((key, image.clone()));
                    let mut bytes = recent.iter().map(|(_, im)| im.bytes.len()).sum::<usize>();
                    let budget = this.preferences.memory_preset.cache_budget_multiplier();
                    while recent.len() > 10 * budget
                        || (recent.len() > 1 && bytes > (96 << 20) * budget)
                    {
                        let (_, old) = recent.pop_back().unwrap();
                        bytes -= old.bytes.len();
                    }
                }
                if current {
                    this.browser.loading = None;
                    match result {
                        Ok(image) => {
                            this.browser.set_viewer_image(Some(image), cx);
                            this.browser.message.clear();
                            this.apply_transform(None, cx);
                        }
                        Err(e) => this.browser.message = e,
                    }
                    cx.notify();
                }
                if !current {
                    this.pieces_ready(key.id, failed, cx);
                }
                this.preload_originals(cx);
            });
        })
        .detach();
    }

    pub(super) fn fetch_comments(&mut self, i: usize, cx: &mut Context<Self>) {
        let work = self.library.catalog.documents[self.hits[i].row]
            .work
            .clone();
        let settings = (*self.preferences).clone();
        let client = self.browser.client.clone();
        let cursor = self.browser.comment_cursor.clone();
        let append = cursor.is_some();
        self.browser.comments_message = "Loading comments…".into();
        cx.notify();
        cx.spawn(async move |this, cx| {
            let id = work.id;
            let result = cx
                .background_executor()
                .spawn(async move {
                    let mut page = runtime().block_on(async {
                        let mut worker = client
                            .lock()
                            .await
                            .worker(&settings, media::is_pixiv(id))
                            .await?;
                        worker.comments(&settings, &work, cursor.as_deref()).await
                    })?;
                    if append {
                        let mut all = io::meta_cache::load_comments(id).unwrap_or_default();
                        all.append(&mut page.comments);
                        page.comments = all;
                    }
                    io::meta_cache::save_comments(id, &page.comments);
                    Ok::<_, String>(page)
                })
                .await;
            let _ = this.update(cx, |this, cx| {
                if !this.viewer.is_some_and(|(i, _)| this.hits[i].key.id == id) {
                    return;
                }
                match result {
                    Ok(page) => {
                        this.browser.comment_cursor = page.next_url;
                        this.browser.comments_message.clear();
                        this.comments = Some((id, page.comments));
                        if let Some((i, _)) = this.viewer {
                            this.viewer_assets(i, cx)
                        }
                    }
                    Err(e) => this.browser.comments_message = e,
                }
                cx.notify()
            });
        })
        .detach();
    }
}

pub(super) enum Action {
    Download,
    Bookmark(bool),
    Follow(u64, bool),
    Correct(Box<(intelligence::Edits, intelligence::Edits)>),
}

struct SaveRequest {
    // A slow request can outlive several feed appends and catalog reloads.
    // Keep just this work and the edits needed for its conflict check.
    work: Arc<pixivj_rs::model::Illustration>,
    page: usize,
    action: Action,
}
impl SaveRequest {
    fn id(&self) -> u64 {
        self.work.id
    }
}

impl Browser {
    // Keep downloads that finished during the scan. Once the inventory
    // contains the same files, it owns the only copy of those page paths.
    pub(super) fn reconcile_downloads(&mut self, inventory: &Library) {
        self.downloads
            .retain(|id, pages| inventory.files.get(id) != Some(pages));
    }

    pub(super) fn busy(&self, id: u64) -> bool {
        self.active.contains(&id) || self.queued.contains_key(&id)
    }

    pub(super) fn queued_count(&self) -> usize {
        self.queued.len()
    }

    fn enqueue(&mut self, request: SaveRequest) {
        // One Shift-click can enqueue both a bookmark and a download.
        *self.queued.entry(request.id()).or_default() += 1;
        if matches!(request.action, Action::Download) {
            self.pending_downloads.push_back(request);
        } else {
            self.pending_mutations.push_back(request);
        }
    }

    fn dequeue(&mut self, limit: usize) -> Option<SaveRequest> {
        let request = if self.active.len() < limit && !self.pending_downloads.is_empty() {
            self.pending_downloads.pop_front()?
        } else if self.mutations.len() < limit {
            self.pending_mutations.pop_front()?
        } else {
            return None;
        };
        let id = request.id();
        let remaining = self.queued.get_mut(&id).unwrap();
        *remaining -= 1;
        if *remaining == 0 {
            self.queued.remove(&id);
        }
        Some(request)
    }
}

impl Desktop {
    pub(super) fn action(&mut self, i: usize, page: usize, action: Action, cx: &mut Context<Self>) {
        let Some(hit) = self.hits.get(i) else { return };
        let id = hit.key.id;
        if self.browser.mutations.contains(&id)
            || self.browser.busy(id)
            || self.browser.transfers.snapshot().contains_key(&id)
        {
            return;
        }
        let work = Arc::new(self.library.catalog.documents[hit.row].work.clone());
        let request = |action| SaveRequest {
            work: work.clone(),
            page,
            action,
        };
        // The CDN transfer is independent of the account mutation. A slow
        // like response or bookmark store must not hold a download slot.
        if matches!(action, Action::Bookmark(true)) && !self.downloaded(id) {
            self.browser.enqueue(request(Action::Download));
        }
        self.browser.enqueue(request(action));
        self.save_next(cx);
        cx.notify()
    }

    /// Download one hit for another feature (e.g. copying). Unlike
    /// [`Self::action`], an in-flight like or bookmark does not block it.
    pub(super) fn download_quietly(&mut self, i: usize, cx: &mut Context<Self>) {
        let Some(hit) = self.hits.get(i) else { return };
        let id = hit.key.id;
        if self.downloaded(id) || self.browser.busy(id) {
            return;
        }
        let work = Arc::new(self.library.catalog.documents[hit.row].work.clone());
        self.browser.enqueue(SaveRequest {
            work,
            page: hit.key.page,
            action: Action::Download,
        });
        self.save_next(cx);
    }

    pub(super) fn files(&self, id: u64) -> Option<&BTreeMap<usize, std::path::PathBuf>> {
        self.browser
            .downloads
            .get(&id)
            .or_else(|| self.browser.local.as_ref()?.files.get(&id))
            .or_else(|| self.library.files.get(&id))
    }
    pub(super) fn downloaded(&self, id: u64) -> bool {
        self.files(id).is_some_and(|p| !p.is_empty())
    }

    fn save_next(&mut self, cx: &mut Context<Self>) {
        let limit = self.preferences.download_concurrency.clamp(1, 12);
        while let Some(request) = self.browser.dequeue(limit) {
            let id = request.id();
            if matches!(request.action, Action::Download) {
                self.browser.active.insert(id);
            } else {
                self.browser.mutations.insert(id);
            }
            self.save_one(request, cx);
        }
        if self.browser.active.is_empty()
            && self.browser.mutations.is_empty()
            && self.browser.dirty
            && !self.browser.refreshing
        {
            self.refresh_after_saves(cx);
        }
    }

    fn save_one(&mut self, request: SaveRequest, cx: &mut Context<Self>) {
        let SaveRequest { work, page, action } = request;
        let settings = self.preferences.clone();
        let client = self.browser.client.clone();
        let transfers = self.browser.transfers.clone();
        let id = work.id;
        let key = PageKey { id, page };
        let download = matches!(action, Action::Download);
        cx.spawn(async move |this, cx| {
            // This worker also performs synchronous queue and filesystem writes.
            // Keep the UI executor free for thumbnail decoding on small machines.
            let result = runtime()
                .spawn_blocking(move || {
                    let gallery = settings
                        .gallery_path
                        .clone()
                        .unwrap_or_else(core::default_gallery_dir);
                    if let Action::Correct(change) = &action {
                        let (before, edits) = change.as_ref();
                        intelligence::indexer::edit_checked(
                            &AppPaths::discover(),
                            &gallery,
                            key,
                            before,
                            edits,
                        )?;
                    } else {
                        runtime().block_on(async {
                            let mut worker = client
                                .lock()
                                .await
                                .worker(&settings, media::is_pixiv(id))
                                .await?;
                            let work = Arc::try_unwrap(work).unwrap_or_else(|work| (*work).clone());
                            match action {
                                Action::Download => {
                                    worker.download(&settings, work, transfers).await
                                }
                                Action::Bookmark(add) => {
                                    worker.bookmark(&settings, work, add).await
                                }
                                Action::Follow(user, add) => worker.follow(user, add).await,
                                _ => unreachable!(),
                            }
                        })?;
                    }
                    let pages = if download {
                        let dir = core::migrate_download_dir(&gallery, id)
                            .ok_or("Download directory missing")?;
                        core::download_pages(&dir, id).map_err(|e| e.to_string())?
                    } else {
                        Default::default()
                    };
                    Ok::<_, String>((action, pages))
                })
                .await
                .unwrap_or_else(|_| Err("Artwork worker stopped".into()));
            let _ = this.update(cx, |this, cx| {
                if download {
                    this.browser.active.remove(&id);
                } else {
                    this.browser.mutations.remove(&id);
                }
                match result {
                    Ok((action, pages)) => {
                        if !matches!(action, Action::Follow(..)) {
                            this.browser.dirty = true;
                        }
                        match action {
                            Action::Download => {
                                // Rerun transforms only if this download supplied a
                                // missing piece. Resetting a finished rotation or
                                // merge would flash the untransformed page.
                                let missing = this.viewer.is_some_and(|(i, _)| {
                                    this.hits[i].key.id == id && !this.pieces_available(i)
                                });
                                this.browser.downloads.insert(id, pages);
                                this.browser.index_pending = true;
                                this.gallery.retry_missing();
                                if missing {
                                    this.apply_transform(None, cx);
                                }
                            }
                            Action::Bookmark(add) => {
                                Arc::make_mut(&mut this.browser.marks).insert(id, add);
                                this.browser.revision += 1;
                            }
                            Action::Follow(user, add) => {
                                this.browser.follows.insert(user, add);
                            }
                            Action::Correct(..) => {}
                        }
                    }
                    Err(e) => {
                        if this.viewer.is_some_and(|(i, _)| this.hits[i].key.id == id) {
                            this.browser.message = e;
                        } else {
                            this.notice = e;
                        }
                    }
                }
                if download {
                    this.finish_copy();
                }
                this.save_next(cx);
                cx.notify()
            });
        })
        .detach()
    }

    // Coalesce a burst of edits into one inventory refresh. New transfers
    // can start immediately, including while automatic indexing is running.
    fn refresh_after_saves(&mut self, cx: &mut Context<Self>) {
        self.browser.refreshing = true;
        self.browser.dirty = false;
        let settings = self.preferences.clone();
        let index = std::mem::take(&mut self.browser.index_pending) && settings.local_ai.automatic;
        cx.spawn(async move |this, cx| {
            cx.background_executor()
                .timer(std::time::Duration::from_millis(350))
                .await;
            let idle = this
                .update(cx, |d, _| {
                    d.browser.active.is_empty()
                        && d.browser.mutations.is_empty()
                        && !d.browser.dirty
                })
                .unwrap_or(false);
            let result = if idle {
                Some(
                    cx.background_executor()
                        .spawn(async move {
                            let warning = if index {
                                let gallery = settings
                                    .gallery_path
                                    .clone()
                                    .unwrap_or_else(core::default_gallery_dir);
                                let warning = intelligence::indexer::run(
                                    &AppPaths::discover(),
                                    &gallery,
                                    &settings.local_ai,
                                    false,
                                    &Default::default(),
                                    |_| {},
                                )
                                .err();
                                // The one-shot model session and temporary index
                                // are gone. Release their pages before reloading.
                                pixiv_manager::platform::memory::release_unused_memory();
                                warning
                            } else {
                                None
                            };
                            Library::reload().map(|mut data| {
                                if warning.is_some() {
                                    data.warning = warning;
                                }
                                Arc::new(data)
                            })
                        })
                        .await,
                )
            } else {
                None
            };
            let _ = this.update(cx, |d, cx| {
                d.browser.refreshing = false;
                match result {
                    Some(Ok(data)) => d.publish_local(data, cx),
                    Some(Err(e)) => d.notice = e,
                    None => {
                        d.browser.dirty = true;
                        d.browser.index_pending |= index;
                    }
                }
                d.save_next(cx);
                cx.notify()
            });
        })
        .detach();
    }
}

#[cfg(test)]
mod tests {
    use super::{
        intelligence, media, Arc, BTreeMap, BookmarkedDisplay, Desktop, Feed, FeedPage, HashSet,
        Library, PageBuilder, PageKey, PageProgress, Scope, SearchPlan, SearchSpec,
    };
    use gpui_kit::TestAppContext;
    use pixiv_manager::test_util::mock_illust;

    fn plan(text: &str) -> Arc<SearchPlan> {
        let spec = SearchSpec {
            scope: Scope::Combined,
            ..Default::default()
        };
        Arc::new(SearchPlan::compile(text, spec).unwrap())
    }

    fn start_feed(d: &mut Desktop, feed: Feed, local: Library) {
        d.offline();
        d.browser.local = Some(Arc::new(local));
        d.browser.feed = Some(feed);
        d.spec.scope = Scope::Combined;
        let mut first = PageBuilder::new(d, false).prepare(
            d.browser.feed.as_ref().unwrap(),
            d.browser.local.as_ref().unwrap(),
            (*d.preferences).clone(),
            None,
            vec![],
            None,
        );
        assert!(d.browser.advance_page(&mut first, false));
        d.replace_library(Arc::new(first.data));
    }

    fn batch(d: &Desktop, ids: impl IntoIterator<Item = u64>) -> FeedPage {
        let builder = PageBuilder::new(d, true);
        assert!(builder.append && builder.prior.is_none());
        let works = ids
            .into_iter()
            .map(|id| {
                let mut work = mock_illust(id);
                work.image_urls = None;
                work
            })
            .collect();
        builder.prepare(
            d.browser.feed.as_ref().unwrap(),
            d.browser.local.as_ref().unwrap(),
            (*d.preferences).clone(),
            None,
            works,
            None,
        )
    }

    #[gpui_kit::test]
    fn incremental_pages_preserve_rows_evidence_and_live_queries(cx: &mut TestAppContext) {
        let (view, cx) = crate::tests::window(cx);
        cx.run_until_parked();
        cx.update(|w, cx| {
            view.update(cx, |d, cx| {
                let mut local = Library::default();
                for id in [1, 9] {
                    for page in [2, 5] {
                        let key = PageKey { id, page };
                        local.index.pages.push(intelligence::Page {
                            key,
                            path: Default::default(),
                            width: 10,
                            height: 10,
                            embedding: vec![0.5],
                            identity: vec![],
                            tags: vec![],
                        });
                        if page == 5 {
                            local
                                .index
                                .edits
                                .entry(key)
                                .or_default()
                                .add
                                .insert("bird".into(), false);
                        }
                    }
                    local
                        .files
                        .insert(id, BTreeMap::from([(2, "2.jpg".into())]));
                    local.previews.insert(id, "preview.jpg".into());
                    local.catalog.palettes.insert(id, vec![[1, 2, 3]]);
                }
                start_feed(d, Feed::Following, local);
                d.browser.page_plan = Some(plan("correction:bird is:downloaded"));
                let first = batch(d, [9, 8]);
                d.browser.staged = Some(first);
                d.try_append_page(cx);
                assert_eq!(d.hits[0].key, PageKey { id: 9, page: 5 });
                let title = d.library.catalog.documents[0].work.title().as_ptr();
                assert_eq!(d.library.catalog.bookmark_ids(), &HashSet::from([8]));
                d.gallery.cursor = Some(0);
                d.gallery.selection.insert(9);
                let second = batch(d, [8, 1, 1, 2]);
                assert_eq!(second.data.catalog.documents.len(), 2);
                d.browser.staged = Some(second);
                d.try_append_page(cx);
                assert!(!d.browser.filtering);
                assert_eq!(d.library.catalog.documents[0].work.title().as_ptr(), title);
                assert_eq!(d.library.catalog.bookmark_ids(), &HashSet::from([2, 8]));
                assert_eq!(
                    d.library.catalog.suggestions("#cat", 4),
                    [("#cat".into(), 4)]
                );
                assert_eq!(
                    d.hits
                        .iter()
                        .map(|h| (h.row, h.key.id, h.key.page))
                        .collect::<Vec<_>>(),
                    [(0, 9, 5), (2, 1, 5)]
                );
                assert_eq!(d.library.index.pages.len(), 4);
                for hit in d.hits.iter() {
                    assert_eq!(d.library.index.page(hit.key).unwrap().embedding, [0.5]);
                    assert!(d.library.index.edits.contains_key(&hit.key));
                    assert!(d.library.previews.contains_key(&hit.key.id));
                    assert_eq!(d.library.catalog.palettes[&hit.key.id], [[1, 2, 3]]);
                }
                // A search still owns the old data. Its completion must publish
                // the new query over all rows, ignoring the page's cached hits.
                let reader = d.library.clone();
                d.browser.staged = Some(batch(d, [3, 4]));
                d.browser.pending = true;
                d.restore_query("views:>150 order:views".into(), w, cx);
                d.try_append_page(cx);
                assert!(d.browser.pending);
                assert_eq!(d.library.catalog.documents.len(), 4);
                drop(reader);
            })
        });
        cx.run_until_parked();
        cx.update(|_, cx| {
            let d = view.read(cx);
            assert!(!d.browser.pending && !d.browser.filtering);
            assert_eq!(
                d.hits.iter().map(|h| h.key.id).collect::<Vec<_>>(),
                [9, 8, 4, 3, 2]
            );
            assert_eq!(d.gallery.cursor, Some(0));
            assert!(d.gallery.selection.contains(&9));
        });
    }

    #[gpui_kit::test]
    fn hidden_and_interleaved_pages_keep_provider_progress(cx: &mut TestAppContext) {
        let (view, cx) = crate::tests::window(cx);
        cx.run_until_parked();
        cx.update(|_, cx| {
            view.update(cx, |d, _| {
                start_feed(d, Feed::BilibiliUsers, Library::default());
                Arc::make_mut(&mut d.preferences).bookmarked_display = BookmarkedDisplay::Hide;
                Arc::make_mut(&mut d.browser.marks).insert(media::bilibili_key(2), false);
                let key = media::bilibili_key;
                for ids in [[key(7), key(1), key(2)], [key(5), key(1), key(8)]] {
                    let mut page = batch(d, ids);
                    assert!(d.browser.advance_page(&mut page, true));
                    Arc::get_mut(&mut d.library).unwrap().append_feed(page.data);
                }
                assert_eq!(d.browser.progress.works.len(), 5);
                let run = |text| {
                    plan(text)
                        .execute(
                            &d.library.catalog,
                            &d.library.index,
                            &Default::default(),
                            || false,
                        )
                        .into_iter()
                        .map(|h| (h.row, media::native_id(h.key.id)))
                        .collect::<Vec<_>>()
                };
                assert_eq!(run(""), [(0, 7), (3, 5), (2, 2), (1, 1)]);
                assert_eq!(run("+#cat order:id_asc"), [(1, 1), (2, 2), (3, 5), (0, 7)]);
                for text in ["age:<7d", "order:date", "cat", "similar:7"] {
                    assert!(!plan(text).can_append_page());
                }
                d.discard_feeds();
                let builder = PageBuilder::new(d, true);
                assert!(!builder.append && builder.prior.is_some());
            })
        });
    }

    #[gpui_kit::test]
    #[ignore = "synthetic continuous feed pagination timings"]
    fn desktop_pagination(cx: &mut TestAppContext) {
        let (view, cx) = crate::tests::window(cx);
        cx.run_until_parked();
        cx.update(|_, cx| {
            view.update(cx, |d, cx| {
                start_feed(d, Feed::Following, Library::default());
                d.browser.page_plan = Some(plan(""));
                let mut times = vec![];
                for page in 0..2000 {
                    let start = std::time::Instant::now();
                    d.browser.staged = Some(batch(d, (page * 50 + 1)..=(page * 50 + 50)));
                    d.try_append_page(cx);
                    times.push(start.elapsed());
                    if matches!(page, 19 | 199 | 1999) {
                        let mut last = times[times.len() - 20..].to_vec();
                        last.sort_unstable();
                        println!(
                            "{} works, median of last 20 pages {:?}",
                            d.hits.len(),
                            last[10]
                        );
                    }
                }
                assert_eq!(d.hits.len(), 100_000);
                assert_eq!(d.hits.last().unwrap().row, 99_999);
            })
        });
    }

    #[test]
    fn paired_saves_keep_membership_until_both_leave_the_queue() {
        use super::*;
        let mut browser = Browser::default();
        let work = Arc::new(pixiv_manager::test_util::mock_illust(4));
        for action in [Action::Download, Action::Bookmark(true)] {
            browser.enqueue(SaveRequest {
                work: work.clone(),
                page: 0,
                action,
            });
        }
        browser.active.insert(12);
        assert!(matches!(
            browser.dequeue(1).unwrap().action,
            Action::Bookmark(true)
        ));
        assert!(browser.busy(4));
        assert!(browser.dequeue(1).is_none());
        browser.active.clear();
        assert!(matches!(
            browser.dequeue(1).unwrap().action,
            Action::Download
        ));
        assert!(!browser.busy(4));
    }

    #[test]
    fn inventory_only_absorbs_confirmed_downloads() {
        use super::*;
        let mut browser = Browser::default();
        let mut inventory = Library::default();
        let pages = BTreeMap::from([(0, std::path::PathBuf::from("0.jpg"))]);
        inventory.files.insert(1, pages.clone());
        inventory.files.insert(2, pages.clone());
        for id in 1..=3 {
            browser.downloads.insert(id, pages.clone());
        }
        browser
            .downloads
            .get_mut(&2)
            .unwrap()
            .insert(1, "1.jpg".into());
        browser.reconcile_downloads(&inventory);
        assert!(!browser.downloads.contains_key(&1));
        assert_eq!(browser.downloads[&2].len(), 2);
        assert_eq!(browser.downloads[&3], pages);
    }

    #[test]
    fn pagination_requires_fresh_ids_and_fresh_cursors() {
        let mut p = PageProgress::default();
        assert_eq!(
            p.advance(vec![1, 2], Some("a".into())).as_deref(),
            Some("a")
        );
        assert!(p.advance(vec![2, 3], Some("b".into())).is_some());
        assert!(p.advance(vec![4], Some("a".into())).is_none());
        assert!(p.advance(vec![2, 1], Some("c".into())).is_none());
        assert!(p.advance(vec![], Some("d".into())).is_none());
        assert!(p.advance(vec![5], None).is_none());
    }
}
