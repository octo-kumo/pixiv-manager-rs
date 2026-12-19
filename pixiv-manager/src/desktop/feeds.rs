use super::*;
use pixiv_manager::{
    app::services::online::{Feed, Session},
    search::Catalog,
};
use std::sync::OnceLock;

#[derive(Default)]
struct PageProgress {
    cursors: HashSet<String>,
    works: HashSet<u64>,
    filtered: usize,
}

impl PageProgress {
    fn advance(&mut self, ids: Vec<u64>, next: Option<String>) -> Option<String> {
        // Measure provider progress before hiding bookmarks or applying a
        // local query. A changing cursor alone does not guarantee new work.
        let before = self.works.len();
        self.works.extend(ids);
        next.filter(|s| {
            self.works.len() > before && !s.trim().is_empty() && self.cursors.insert(s.clone())
        })
    }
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
    pub marks: std::collections::HashMap<u64, bool>,
    pub follows: std::collections::HashMap<u64, bool>,
    pub downloads: core::DownloadFiles,
    pub transfers: pixiv_manager::app::services::online::Transfers,
    pub active: HashSet<u64>,
    pub mutations: HashSet<u64>,
    dirty: bool,
    index_pending: bool,
    refreshing: bool,
    queue: std::collections::VecDeque<SaveRequest>,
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
    pub fn untouched(&self) -> bool {
        self.sequence == 0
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
        } else if self.browser.pending || self.browser.next.is_none() || self.incoming.is_some() {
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
        let marks = self.browser.marks.clone();
        let prior = more.then(|| self.library.clone());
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
                    let (mut works, next) = match page {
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
                    let ids = works.iter().map(|w| w.id).collect();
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
                        if !library.merge(liked).is_empty() {
                            library.save_atomic(&path)?;
                            Arc::new(Library::reload()?)
                        } else {
                            local
                        }
                    } else {
                        local
                    };
                    let mut data = Library {
                        warning,
                        packed: local.packed.clone(),
                        settings: preferences.clone(),
                        ..Default::default()
                    };
                    let bookmarks = local.catalog.bookmark_ids();
                    if let Some(prior) = prior {
                        let mut all: Vec<_> = prior
                            .catalog
                            .documents
                            .iter()
                            .map(|d| d.work.clone())
                            .collect();
                        all.append(&mut works);
                        works = all;
                        data.previews.extend(prior.previews.clone());
                    }
                    if matches!(request, Feed::BilibiliUsers) {
                        works.sort_by_key(|w| std::cmp::Reverse(w.create_date));
                    }
                    let marked: HashSet<_> = works
                        .iter()
                        .filter(|w| {
                            marks.get(&w.id).copied().unwrap_or_else(|| {
                                w.bookmarked()
                                    || bookmarks.contains(&w.id)
                                    || matches!(request, Feed::Likes | Feed::PixivBookmarks)
                            })
                        })
                        .map(|w| w.id)
                        .collect();
                    if data.warning.is_none()
                        && preferences.bookmarked_display
                            == pixiv_manager::app::state::BookmarkedDisplay::Hide
                        && !matches!(
                            request,
                            Feed::Artwork(_) | Feed::Likes | Feed::PixivBookmarks
                        )
                    {
                        works.retain(|w| !marked.contains(&w.id));
                    }
                    // Carry local evidence into the combined page before running
                    // the same SearchPlan as a manual filter or sort change.
                    data.index.vision = local.index.vision;
                    data.index.ensemble = local.index.ensemble;
                    for work in &works {
                        for page in local.index.post(work.id) {
                            data.index.pages.push(page.clone());
                            if let Some(edits) = local.index.edits.get(&page.key) {
                                data.index.edits.insert(page.key, edits.clone());
                            }
                        }
                    }
                    data.index.pages.sort_unstable_by_key(|p| p.key);
                    data.index.pages.dedup_by_key(|p| p.key);
                    data.catalog = Catalog::new(vec![], works, &data.index);
                    data.catalog.downloaded.clear();
                    for doc in &mut data.catalog.documents {
                        let id = doc.work.id;
                        if let Some(preview) = local.previews.get(&id) {
                            data.previews.insert(id, preview.clone());
                        }
                        if let Some(colors) = local.catalog.palettes.get(&id) {
                            data.catalog.palettes.insert(id, colors.clone());
                        }
                        doc.bookmarked = marked.contains(&id);
                        doc.work.is_bookmarked = Some(doc.bookmarked);
                        if let Some(pages) = local.files.get(&id) {
                            data.files.insert(id, pages.clone());
                            data.catalog.downloaded.insert(id);
                        }
                    }
                    Ok::<_, String>((local, data, next, ids))
                })
                .await;
            let _ = this.update(cx, |this, cx| {
                if sequence != this.browser.sequence {
                    return;
                }
                this.browser.pending = false;
                match result {
                    Ok((local, data, next, ids)) => {
                        if this
                            .browser
                            .local
                            .as_ref()
                            .is_some_and(|l| Arc::ptr_eq(l, &previous_local))
                        {
                            this.browser.local = Some(local);
                        }
                        this.browser.feed = Some(feed);
                        let previous = this.browser.progress.works.len();
                        this.browser.next = this.browser.progress.advance(ids, next);
                        if this.browser.next.is_none() {
                            this.browser.load_all = false;
                        }
                        if more && this.browser.progress.works.len() == previous {
                            cx.notify();
                            return;
                        }
                        if more {
                            this.incoming = Some(Arc::new(data));
                        } else {
                            this.replace_library(Arc::new(data));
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

    pub(super) fn remote_image(&mut self, i: usize, page: usize, cx: &mut Context<Self>) {
        self.browser.image = None;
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
                self.browser.image = Some(entry.1.clone());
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
                    // Bound both raw bytes and the number of decoded assets.
                    image.claim_asset(cx);
                    let recent = &mut this.browser.originals;
                    recent.push_front((key, image.clone()));
                    let mut bytes = recent.iter().map(|(_, im)| im.bytes.len()).sum::<usize>();
                    let budget = this.preferences.memory_preset.cache_budget_multiplier();
                    while recent.len() > 10 * budget
                        || (recent.len() > 1 && bytes > (96 << 20) * budget)
                    {
                        let (_, old) = recent.pop_back().unwrap();
                        bytes -= old.bytes.len();
                        old.release_asset(cx);
                    }
                }
                if current {
                    this.browser.loading = None;
                    match result {
                        Ok(image) => {
                            this.browser.image = Some(image);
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
    Correct(intelligence::library::Correction, String),
}

struct SaveRequest {
    data: Arc<Library>,
    row: usize,
    page: usize,
    action: Action,
}
impl SaveRequest {
    fn id(&self) -> u64 {
        self.data.catalog.documents[self.row].work.id
    }
}

impl Browser {
    pub(super) fn queued_ids(&self) -> HashSet<u64> {
        self.queue.iter().map(SaveRequest::id).collect()
    }
}

impl Desktop {
    pub(super) fn action(&mut self, i: usize, page: usize, action: Action, cx: &mut Context<Self>) {
        let Some(hit) = self.hits.get(i) else { return };
        let id = hit.key.id;
        if self.browser.mutations.contains(&id)
            || self.browser.active.contains(&id)
            || self.browser.transfers.snapshot().contains_key(&id)
            || self.browser.queue.iter().any(|item| item.id() == id)
        {
            return;
        }
        let request = |action| SaveRequest {
            data: self.library.clone(),
            row: hit.row,
            page,
            action,
        };
        // The CDN transfer is independent of the account mutation. A slow
        // like response or bookmark store must not hold a download slot.
        if matches!(action, Action::Bookmark(true)) && !self.downloaded(id) {
            self.browser.queue.push_back(request(Action::Download));
        }
        self.browser.queue.push_back(request(action));
        self.save_next(cx);
        cx.notify()
    }

    pub(super) fn files(&self, id: u64) -> Option<&BTreeMap<usize, std::path::PathBuf>> {
        self.browser
            .downloads
            .get(&id)
            .or_else(|| self.library.files.get(&id))
            .or_else(|| self.browser.local.as_ref()?.files.get(&id))
    }
    pub(super) fn downloaded(&self, id: u64) -> bool {
        self.files(id).is_some_and(|p| !p.is_empty())
    }

    fn save_next(&mut self, cx: &mut Context<Self>) {
        let limit = self.preferences.download_concurrency.clamp(1, 12);
        while let Some(pos) = self
            .browser
            .queue
            .iter()
            .position(|item| match item.action {
                Action::Download => self.browser.active.len() < limit,
                _ => self.browser.mutations.len() < limit,
            })
        {
            let request = self.browser.queue.remove(pos).unwrap();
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
        let SaveRequest {
            data,
            row,
            page,
            action,
        } = request;
        let settings = self.preferences.clone();
        let client = self.browser.client.clone();
        let transfers = self.browser.transfers.clone();
        let work = data.catalog.documents[row].work.clone();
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
                    if let Action::Correct(operation, text) = &action {
                        let edits = data.index.correction(key, *operation, text)?;
                        intelligence::indexer::edit_checked(
                            &AppPaths::discover(),
                            &gallery,
                            key,
                            data.index.edits.get(&key).unwrap_or(&Default::default()),
                            &edits,
                        )?;
                    } else {
                        runtime().block_on(async {
                            let mut worker = client
                                .lock()
                                .await
                                .worker(&settings, media::is_pixiv(id))
                                .await?;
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
                                this.browser.downloads.insert(id, pages);
                                this.browser.index_pending = true;
                                this.gallery.retry_missing();
                                if this.viewer.is_some_and(|(i, _)| this.hits[i].key.id == id) {
                                    this.apply_transform(None, cx);
                                }
                            }
                            Action::Bookmark(add) => {
                                this.browser.marks.insert(id, add);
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
                                intelligence::indexer::run(
                                    &AppPaths::discover(),
                                    &gallery,
                                    &settings.local_ai,
                                    false,
                                    &Default::default(),
                                    |_| {},
                                )
                                .err()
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
                    Some(Ok(data)) => {
                        d.discard_feeds();
                        d.publish_local(data, cx);
                    }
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
    use super::PageProgress;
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
