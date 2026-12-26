use super::*;
use gpui_kit::component::{
    menu::{DropdownMenu, PopupMenuItem},
    Disableable,
};
use intelligence::{models, Pack, Progress};
use pixiv_manager::app::{services::online::PIXIV_SIGN_IN_REQUIRED, state::Settings};
use std::sync::atomic::AtomicBool;

#[derive(Default)]
pub(super) struct Management {
    pub open: bool,
    pub running: Option<Action>,
    session: Arc<Mutex<intelligence::indexer::IndexSession>>,
    loaded: Option<(Pack, intelligence::Backend)>,
    started: Option<std::time::Instant>,
    usage: Vec<(&'static str, u64)>,
    installed: HashSet<Pack>,
    pub(super) status: String,
    pub(super) sync: BookmarkSync,
    pub(super) cancel: Option<Arc<AtomicBool>>,
    progress: Arc<Mutex<Option<Progress>>>,
    confirm: Option<Pack>,
    clear_confirm: bool,
}
/// The sync started from the Bookmarks view. It spans two jobs: the import,
/// then the download queue. Its state is shown there instead of in Settings.
#[derive(Default)]
pub(super) struct BookmarkSync {
    pub running: bool,
    pub note: String,
}
#[derive(Clone, Copy, PartialEq, Debug)]
pub(super) enum Action {
    Inspect,
    Reload,
    Optimize,
    Recover,
    Resume,
    Queries,
    CheckBilibili,
    /// Read the complete Pixiv (false) or Twitter (true) list.
    SyncAll(bool),
    /// Import new works from one of them.
    SyncNew(bool),
    /// Import new works from both, then download.
    SyncLatest,
    Reindex(u64),
    SignIn,
    Verify,
    Fetch,
    ClearPreviews,
    Palettes,
    ImportCharacters,
    ExportCharacters,
    Index,
    Warm(Pack),
    Unload,
    Install(Pack),
    Remove(Pack),
}
impl Management {
    fn cancelling(&self) -> bool {
        self.cancel
            .as_ref()
            .is_some_and(|cancel| cancel.load(Ordering::Relaxed))
    }
}
impl BookmarkSync {
    /// Record how the sync ended, unless the job was started from Settings.
    fn finish(&mut self, result: &str) {
        if std::mem::take(&mut self.running) {
            if !self.note.is_empty() {
                self.note.push_str(" · ");
            }
            self.note.push_str(result);
        }
    }
}

/// Bookmarks to download after a sync. A request that needs a signed-out
/// provider would pause the queue for every other artwork, so leave it out.
fn missing_downloads(library: &Library, [pixiv, twitter]: [bool; 2]) -> Vec<u64> {
    library
        .missing_bookmarks()
        .filter(|work| {
            if media::is_pixiv(work.id) {
                pixiv
            } else {
                (twitter && media::is_twitter(work.id))
                    || !core::collect_download_urls(work).is_empty()
            }
        })
        .map(|work| work.id)
        .collect()
}

/// Files of works that left the queue since `before`.
fn finished_downloads(
    before: &[u64],
    queue: &io::library::DownloadQueue,
    gallery: &std::path::Path,
) -> Vec<(u64, BTreeMap<usize, std::path::PathBuf>)> {
    let open: HashSet<_> = queue.remaining.iter().chain(&queue.failed).collect();
    before
        .iter()
        .filter(|id| !open.contains(id))
        .filter_map(|&id| {
            let dir = core::migrate_download_dir(gallery, id)?;
            let pages = core::download_pages(&dir, id).ok()?;
            (!pages.is_empty()).then_some((id, pages))
        })
        .collect()
}

impl Desktop {
    pub(super) fn watch_memory(cx: &mut Context<Self>) {
        cx.spawn(async move |this, cx| loop {
            cx.background_executor()
                .timer(std::time::Duration::from_secs(20))
                .await;
            let Ok((index, queries)) =
                this.update(cx, |d, _| (d.manager.session.clone(), d.session.clone()))
            else {
                break;
            };
            let freed = cx
                .background_executor()
                .spawn(async move {
                    // Reclaim already-free pages before deciding whether we
                    // also need to evict live models and gallery textures.
                    pixiv_manager::platform::memory::release_unused_memory();
                    let memory = pixiv_manager::platform::memory_stats();
                    if !memory.available_mb.is_some_and(|free| {
                        free < (memory.system_total_mb.unwrap_or_default() * 0.08).max(1024.)
                    }) {
                        return false;
                    }
                    // Never wait for a busy model. Drop sessions on this worker,
                    // leaving checkpoints and the in-memory search index intact.
                    if let Ok(mut query) = queries.try_lock() {
                        *query = Default::default();
                    }
                    if let Ok(mut engine) = index.try_lock() {
                        *engine = Default::default();
                        return true;
                    }
                    false
                })
                .await;
            if freed {
                let _ = this.update(cx, |d, cx| {
                    d.manager.loaded = None;
                    d.gallery.invalidate(cx);
                    cx.notify();
                });
            }
        })
        .detach()
    }

    fn apply_pixiv_sign_in(&mut self, saved: Settings, cx: &mut Context<Self>) {
        // Other preferences may have changed while the browser was open.
        Arc::make_mut(&mut self.preferences).refresh_token = saved.refresh_token;
        self.browser.client = Default::default();
        self.discard_feeds();
        if self.notice == PIXIV_SIGN_IN_REQUIRED {
            self.notice.clear();
            if !self.browser.pending && self.library.catalog.documents.is_empty() {
                if let Some(feed) = self.browser.feed.clone() {
                    self.browse(feed, false, cx);
                }
            }
        }
    }

    pub(super) fn manage(&mut self, action: Action, cx: &mut Context<Self>) {
        if !matches!(action, Action::Reindex(_)) {
            self.manager.open = true;
        }
        self.start(action, cx)
    }

    /// Import new Pixiv bookmarks and Twitter likes, then download every
    /// bookmark that has no local copy.
    pub(super) fn sync_bookmarks(&mut self, cx: &mut Context<Self>) {
        if self.manager.cancel.is_none() {
            self.manager.sync = BookmarkSync {
                running: true,
                note: String::new(),
            };
            self.start(Action::SyncLatest, cx)
        }
    }

    /// Run a job without opening Settings.
    fn start(&mut self, action: Action, cx: &mut Context<Self>) {
        cx.notify();
        if self.manager.cancel.is_some() {
            return;
        }
        let cancel = Arc::new(AtomicBool::new(false));
        self.manager.cancel = Some(cancel.clone());
        let stopped = cancel.clone();
        self.manager.running = Some(action);
        self.manager.confirm = None;
        self.manager.progress = Default::default();
        self.manager.clear_confirm = false;
        let changes = self.changes.clone();
        let library = self.local_inventory().clone();
        let updates = self.manager.progress.clone();
        self.manager.started = Some(std::time::Instant::now());
        let session = self.manager.session.clone();
        let queries = self.session.clone();
        let settings = (*self.preferences).clone();
        let client = self.browser.client.clone();
        let transfers = self.browser.transfers.clone();

        self.manager.status = match action {
            Action::Inspect | Action::Reload => "Measuring storage…",
            Action::Optimize => "Optimizing verified collections…",
            Action::Recover => "Restoring verified generations…",
            Action::Resume => "Resuming downloads…",
            Action::SyncAll(_) | Action::SyncNew(_) | Action::SyncLatest => {
                "Synchronizing bookmarks…"
            }
            Action::CheckBilibili => "Checking Bilibili session…",
            Action::Queries => "Refreshing Twitter query IDs…",
            Action::Reindex(_) => "Reindexing artwork…",
            Action::SignIn => "Complete Pixiv sign-in in your browser",
            Action::Verify => "Verifying library…",
            Action::Fetch => "Fetching missing previews…",
            Action::Palettes => "Extracting palettes…",
            Action::ImportCharacters => "Choose a CCIP character file",
            Action::ExportCharacters => "Export character references",
            Action::ClearPreviews => "Clearing generated previews…",
            Action::Warm(_) => "Loading model…",
            Action::Unload => "Releasing sessions…",
            Action::Index => "Preparing index…",
            Action::Install(_) => "Checking files…",
            Action::Remove(_) => "Removing model…",
        }
        .into();
        cx.spawn(async move |this, cx| {
            let result = cx
                .background_executor()
                .spawn(async move {
                    let paths = AppPaths::discover();
                    let repaired=matches!(action,Action::Recover)&&io::config::recover_malformed(&paths)?;
                    changes.flush()?;
                    let mut summary = String::from("Ready");
                    let mut signed_in = None;
                    // Pixiv, Twitter
                    let mut synced = [false; 2];
                    let gallery = settings
                        .gallery_path
                        .clone()
                        .unwrap_or_else(core::default_gallery_dir);
                    let progress = {let updates=updates.clone();move |p| *updates.lock().unwrap() = Some(p)};
                    let mut indexer = session.lock().map_err(|_| "Index session unavailable")?;
                    if matches!(
                        action,
                        Action::Remove(_) | Action::Install(_) | Action::Unload
                    ) {
                        *indexer = Default::default();
                        *queries.lock().map_err(|_| "Query session unavailable")? =
                            Default::default();
                    }
                    match action {
                        Action::Warm(pack) => {
                            indexer.warm(&paths, settings.local_ai.backend, pack)?
                        }
                        Action::Unload => pixiv_manager::platform::memory::release_unused_memory(),
                        Action::Inspect | Action::Reload => (),
                        Action::Optimize | Action::Recover => {
                            let saved =
                                io::report::maintain(&paths, matches!(action, Action::Recover))?;
                            let count = io::report::verify(&paths)?;
                            summary =
                                format!("Verified {count} generations · removed {saved} bytes of obsolete blocks");
                            if repaired {summary.push_str(" · Reset malformed settings. Private backup saved beside config.toml.")}
                        }
                        Action::SyncNew(likes) => {
                            let (count, problem) = feeds::runtime().block_on(async {
                                let mut worker =
                                    client.lock().await.worker(&settings, !likes).await?;
                                worker.sync_latest(&settings, likes, &cancel, progress).await
                            })?;
                            summary = format!("Imported {count} bookmarks");
                            if let Some(problem) = problem {
                                summary.push_str(" · ");
                                summary.push_str(&problem);
                            }
                        }
                        Action::SyncAll(likes) => {
                            let count = feeds::runtime().block_on(async {
                                let mut worker=client.lock().await.worker(&settings,!likes).await?;
                                worker.sync(&settings, likes, &cancel, progress)
                                    .await
                            })?;
                            summary = format!("Imported {count} bookmarks")
                        }
                        Action::SyncLatest => {
                            // One provider being signed out or offline must not
                            // stop the other.
                            let mut count = 0;
                            let mut problems = vec![];
                            for likes in [false, true] {
                                if cancel.load(Ordering::Relaxed) {
                                    break;
                                }
                                let result = feeds::runtime().block_on(async {
                                    let mut worker = client.lock().await.worker(&settings, !likes).await?;
                                    worker.sync_latest(&settings, likes, &cancel, &progress).await
                                });
                                match result {
                                    Ok((n, problem)) => {
                                        count += n;
                                        problems.extend(problem);
                                        synced[likes as usize] = true;
                                    }
                                    Err(e) => problems.push(e),
                                }
                            }
                            summary = match count {
                                _ if cancel.load(Ordering::Relaxed) => "Sync cancelled".into(),
                                0 if synced == [false; 2] => "Sync failed".into(),
                                0 => "No new bookmarks".into(),
                                1 => "1 new bookmark".into(),
                                n => format!("{n} new bookmarks"),
                            };
                            // A request cut off by Cancel is not a problem.
                            problems.retain(|_| !cancel.load(Ordering::Relaxed));
                            for problem in problems {
                                summary.push_str(" · ");
                                summary.push_str(&problem);
                            }
                        }
                        Action::CheckBilibili => {
                            let due = feeds::runtime().block_on(async {
                                client.lock().await.check_bilibili(&settings).await
                            })?;
                            summary = if due {
                                "Bilibili requests renewal. Open Bilibili in your browser, then export cookies again."
                            } else {
                                "Bilibili session valid. No renewal requested."
                            }.into();
                        }
                        Action::Queries => feeds::runtime().block_on(async {
                            client.lock().await.update_queries(&settings).await
                        })?,
                        Action::Resume => {
                            let monitor=updates.clone();
                            let result=feeds::runtime().block_on(async {
                                let mut worker=client.lock().await.worker(&settings,false).await?;
                                worker.run_queue(&settings, None, &cancel, transfers, progress)
                                    .await
                            });
                            if let Err(e)=result {
                                summary=e;
                            } else if settings.local_ai.automatic && !cancel.load(Ordering::Relaxed) {
                                indexer.run(&paths,&gallery,&settings.local_ai,false,&cancel,move|p|*monitor.lock().unwrap()=Some(p))?;
                                summary="Queue and indexing complete".into();
                            } else {
                            summary = if cancel.load(Ordering::Relaxed) {
                                "Queue paused"
                            } else {
                                "Queue complete"
                            }
                            .into()
                            }
                        }
                        Action::Reindex(id) => {
                            indexer.reindex(
                                id,
                                &paths,
                                &gallery,
                                &settings.local_ai,
                                &cancel,
                                progress,
                            )?;
                        }
                        Action::SignIn => {
                            signed_in = Some(super::feeds::runtime().block_on(
                                pixiv_manager::app::services::sign_in(cancel.clone(), |url| {
                                    open::that(url).is_ok()
                                }),
                            )?);
                            summary = "Pixiv sign-in complete".into();
                        }
                        Action::Verify => {
                            let n = io::report::verify(&paths)?;
                            summary = format!("Verified {n} collection generations");
                        }
                        Action::Palettes => {
                            let count=library.extract_palettes(&cancel,progress)?;
                            summary=format!("Extracted {count} palettes")
                        }
                        Action::ImportCharacters|Action::ExportCharacters => {
                            let dialog=rfd::FileDialog::new().add_filter("Character references", &["json"]);
                            if matches!(action,Action::ImportCharacters) {
                                if let Some(file)=dialog.pick_file() {
                                    intelligence::indexer::collection::import(&paths,&gallery,Some(&file))?;
                                    summary="Imported character references".into();
                                }
                            } else if let Some(file)=dialog.set_file_name("characters.json").save_file(){
                                intelligence::indexer::collection::export(&library.index,&file)?;
                                summary="Exported character references".into();
                            }
                        }
                        Action::ClearPreviews => {
                            pixiv_manager::image::segments::Previews::clear(&paths.preview_dir())?;
                            pixiv_manager::image::cache::ImageCache::new(paths.preview_dir(), 0)
                                .clear();
                            summary = "Cleared generated previews".into();
                        }
                        Action::Fetch => {
                            use pixiv_manager::{
                                app::services::online::Session,
                                image::cache::ImageCache,
                            };
                            let mut missing = 0;
                            let mut session = Session::default();
                            let mut detail_error = None;
                            let mut retained = HashSet::new();
                            let mut requests = vec![];
                            for doc in library.catalog.documents.iter().filter(|d| d.bookmarked) {
                                let work = &doc.work;
                                if cancel.load(Ordering::Relaxed) { break; }
                                let files=library.files.get(&work.id);
                                let detail = if (work.image_urls.is_none() || work.meta_pages.len()<work.page_count() && work.page_count()>1)
                                        && files.map_or(0,|f|f.len()) < work.page_count().max(1) {
                                    match super::feeds::runtime().block_on(session.detail(&settings,work.id)) {
                                        Ok(detail)=>Some(detail),
                                        Err(e)=>{detail_error=Some(e);None}
                                    }
                                }else{None};
                                let work=detail.as_ref().unwrap_or(work);
                                for page in 0..work.meta_pages.len().max(1){
                                    let urls=work.meta_pages.get(page).map(|m|(&m.image_urls.large,&m.image_urls.medium))
                                        .or_else(||work.image_urls.as_ref().map(|u|(&u.large,&u.medium)));
                                    let Some((large,medium))=urls else {missing+=1;continue};
                                    let mut cached = files.is_some_and(|p| p.contains_key(&page));
                                    for url in [large,medium].into_iter().flatten() {
                                        let key=ImageCache::cache_key(url);
                                        cached |= paths.image_cache_dir().join(&key).is_file();
                                        retained.insert(key);
                                    }
                                    if !cached {
                                        missing+=1;
                                        if let Some(url)=large.as_ref().or(medium.as_ref()){
                                            requests.push((work.id,url.clone()));
                                        }
                                    }
                                }
                            }
                            let mut saved = 0;
                            let mut unique=HashSet::new();
                            requests.retain(|(_,url)|unique.insert(url.clone()));
                            for (i, chunk) in requests.chunks(12).enumerate() {
                                if cancel.load(Ordering::Relaxed) {
                                    break;
                                }
                                let _ = super::feeds::runtime().block_on(session.previews(
                                    &settings,
                                    chunk.to_vec(),
                                    || std::mem::take(&mut retained),
                                ));
                                saved += chunk.iter().filter(|(_,url)|paths.image_cache_dir().join(ImageCache::cache_key(url)).is_file()).count();
                                progress(Progress {
                                    stage: "Fetching previews".into(),
                                    done: (i * 12 + chunk.len()) as u64,
                                    total: requests.len() as u64,
                                });
                            }
                            summary = format!("Fetched {saved} of {missing} missing previews");
                            if let Some(e) = detail_error {
                                summary.push_str(&format!(". {e}"))
                            }
                        }
                        Action::Index => {
                            indexer.run(
                                &paths,
                                &gallery,
                                &settings.local_ai,
                                false,
                                &cancel,
                                progress,
                            )?;
                        }
                        Action::Install(pack) => {
                            let runtime = tokio::runtime::Builder::new_current_thread()
                                .enable_all()
                                .build()
                                .map_err(|e| e.to_string())?;
                            runtime.block_on(async {
                                let client = intelligence::library::download_client(
                                    settings.proxy.as_deref(),
                                )?;
                                models::install(&paths, pack, &client, &cancel, progress).await
                            })?;
                        }
                        Action::Remove(pack) => models::uninstall(&paths, pack)?,
                    }
                    let usage=if matches!(action,Action::Inspect|Action::Optimize|Action::Recover|Action::Reload|Action::ClearPreviews) {
                        Some(io::report::inventory(&paths,&gallery).map_err(|e|e.to_string())?)
                    } else {None};
                    let installed = models::packs()
                        .into_iter()
                        .filter(|p| models::installed(&paths, *p))
                        .collect();
                    let updated = matches!(
                        action,
                        Action::Index
                            | Action::Palettes
                            | Action::ImportCharacters
                            | Action::Fetch
                            | Action::ClearPreviews
                            | Action::Reindex(_)
                            | Action::SyncAll(_)
                            | Action::SyncNew(_)
                            | Action::SyncLatest
                            | Action::Resume
                            | Action::Recover
                            | Action::Reload
                    )
                    .then(Library::reload)
                    .transpose()?;
                    if let Some(data) = updated.as_ref().filter(|_| {
                        action == Action::SyncLatest && !cancel.load(Ordering::Relaxed)
                    }) {
                        let missing = missing_downloads(data, synced);
                        if !missing.is_empty() {
                            io::library::edit_queue(|q| {
                                options::queue_works(q, missing.iter().copied())
                            })?;
                        }
                    }
                    let queue = io::library::DownloadQueue::open(&paths.download_queue_file());
                    let memory = pixiv_manager::platform::memory_stats();
                    let diagnostics = format!(
                        "{} · {} · {:.0} MiB process memory · {} indexed pages",
                        pixiv_manager::platform::os_name(),
                        pixiv_manager::platform::arch(),
                        memory.process_used_mb.unwrap_or_default(),
                        library.index.pages.len()
                    );
                    Ok::<_, String>((usage, installed, updated, signed_in, summary, queue, diagnostics))
                })
                .await;
            let _ = this.update(cx, |this, cx| {
                this.manager.cancel = None;
                this.manager.running=None;
                this.manager.loaded = this
                    .manager
                    .session
                    .try_lock()
                    .ok()
                    .and_then(|s| s.loaded());
                let mut download = false;
                match result {
                    Err(e) => {
                        this.manager.sync.finish(&e);
                        this.manager.status = e
                    }
                    Ok((usage, installed, updated, signed_in, summary, queue, diagnostics)) => {
                        if let Some(saved) = signed_in {
                            this.apply_pixiv_sign_in(saved, cx);
                        }
                        if let Some(usage)=usage {this.manager.usage=usage;}
                        this.manager.installed = installed;
                        download = action == Action::SyncLatest
                            && !stopped.load(Ordering::Relaxed)
                            && queue.as_ref().is_ok_and(|q| !q.remaining.is_empty());
                        if download {
                            this.manager.sync.note = summary.clone();
                        } else {
                            this.manager.sync.finish(&summary);
                        }
                        this.manager.status = summary;
                        let hits = this.gallery.hits;
                        let total = hits + this.gallery.misses;
                        this.options.diagnostics = format!("{diagnostics} · {:.1}% thumbnail hits · {:.1} MiB image reads · {:.1} MiB staged writes",
                              100. * hits as f64 / total.max(1) as f64, this.gallery.bytes as f64 / 1048576., io::atomic::bytes_staged() as f64 / 1048576.);
                        match queue {
                            Ok(q) => this.options.queue = q,
                            Err(e) => this.manager.status = e,
                        }
                        if let Some(data) = updated {
                            if matches!(action, Action::Reload) {
                                this.browser.downloads.clear();
                            }
                            if matches!(action,Action::Recover){
                                this.grid=data.settings.grid_size;
                                this.preferences=Arc::new(data.settings.clone());
                                this.browser.set_viewer_image(None, cx);
                                this.browser=Default::default();
                            }
                            this.discard_feeds();
                            this.gallery.invalidate(cx);
                            this.publish_local(Arc::new(data),cx);
                        }
                    }
                }
                if download {
                    this.start(Action::Resume, cx);
                }
                cx.notify()
            });
        })
        .detach();
        let job = self.manager.cancel.clone().unwrap();
        let transfers = self.browser.transfers.clone();
        cx.spawn(async move |this, cx| loop {
            cx.background_executor()
                .timer(std::time::Duration::from_millis(200))
                .await;
            let queue = if matches!(action, Action::Resume) && transfers.take_queue_change() {
                let Ok((before, gallery)) = this.read_with(cx, |this, _| {
                    (
                        this.options.queue.remaining.clone(),
                        this.preferences.gallery_path.clone(),
                    )
                }) else {
                    break;
                };
                cx.background_executor()
                    .spawn(async move {
                        let queue = io::library::DownloadQueue::open(
                            &AppPaths::discover().download_queue_file(),
                        )
                        .ok()?;
                        let gallery = gallery.unwrap_or_else(core::default_gallery_dir);
                        let saved = finished_downloads(&before, &queue, &gallery);
                        Some((queue, saved))
                    })
                    .await
            } else {
                None
            };
            if !this
                .update(cx, |this, cx| {
                    if !this
                        .manager
                        .cancel
                        .as_ref()
                        .is_some_and(|active| Arc::ptr_eq(active, &job))
                    {
                        return false;
                    }
                    if let Some((queue, saved)) = queue {
                        this.options.queue = queue;
                        if !saved.is_empty() {
                            this.browser.downloads.extend(saved);
                            this.gallery.retry_missing();
                            cx.notify();
                        }
                    }
                    if this.manager.open || this.manager.sync.running {
                        cx.notify();
                    }
                    true
                })
                .unwrap_or(false)
            {
                break;
            }
        })
        .detach();
    }

    /// Progress of a bookmark sync, or its result until dismissed.
    pub(super) fn sync_status(&self, cx: &Context<Self>) -> Option<Div> {
        let sync = &self.manager.sync;
        if !sync.running && sync.note.is_empty() {
            return None;
        }
        let mut text = sync.note.clone();
        if sync.running {
            if !text.is_empty() {
                text.push_str(" · ");
            }
            text.push_str(&self.job_status());
        }
        let button = if sync.running {
            Button::new("cancel-sync")
                .label("Cancel")
                .disabled(self.manager.cancelling())
                .on_click(cx.listener(|d, _, _, cx| {
                    if let Some(cancel) = &d.manager.cancel {
                        cancel.store(true, Ordering::Relaxed);
                        cx.notify()
                    }
                }))
        } else {
            Button::new("dismiss-sync")
                .label("Dismiss")
                .on_click(cx.listener(|d, _, _, cx| {
                    d.manager.sync.note.clear();
                    cx.notify()
                }))
        };
        Some(
            chrome::row()
                .flex_shrink_0()
                .px_3()
                .pb_1()
                .gap_2()
                .child(chrome::caption(text, cx).flex_1().min_w_0())
                .child(button.small().ghost()),
        )
    }

    pub(super) fn job_status(&self) -> String {
        let busy = self.manager.cancel.is_some();
        if self.manager.cancelling() {
            return "Cancelling…".into();
        }
        let mut status = self.manager.status.clone();
        if busy {
            if let Some(p) = &*self.manager.progress.lock().unwrap() {
                status = if p.total == 0 {
                    format!("{}    {}", p.stage, p.done)
                } else {
                    format!("{}    {} / {}", p.stage, p.done, p.total)
                };
                if let Some(started) = self.manager.started {
                    let seconds = started.elapsed().as_secs_f64();
                    if seconds > 0.5 && p.done > 0 && p.total > 0 {
                        let rate = p.done as f64 / seconds;
                        status.push_str(&format!(
                            "   {:.1}/s   ~{:.0}s left",
                            rate,
                            p.total.saturating_sub(p.done) as f64 / rate
                        ));
                    }
                }
            }
        }
        status
    }

    pub(super) fn settings_panel(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let busy = self.manager.cancel.is_some();
        let status = self.job_status();
        use chrome::{caption, nav, row};
        let filter = self.options.find.read(cx).value().trim().to_lowercase();
        let mut rail = div()
            .id("settings-nav")
            .w(px(184.))
            .flex_shrink_0()
            .h_full()
            .overflow_y_scroll()
            .flex()
            .flex_col()
            .gap_1()
            .px_2()
            .py_3()
            .border_r_1()
            .border_color(cx.theme().border)
            .bg(if cx.theme().is_dark() {
                rgb(0x191d26)
            } else {
                rgb(0xf6f8fc)
            })
            .child(
                nav("Settings", IconName::ArrowLeft, false, false, cx)
                    .font_weight(FontWeight::SEMIBOLD)
                    .mb_2()
                    .on_click(cx.listener(|d, _, _, cx| {
                        d.manager.open = false;
                        cx.notify()
                    })),
            )
            .child(
                div()
                    .mb_3()
                    .child(Input::new(&self.options.find).cleanable(true)),
            );
        let mut body = div()
            .w_full()
            .max_w(px(820.))
            .flex()
            .flex_col()
            .gap_1()
            .px_5()
            .pb_5()
            .text_sm();
        let mut found = false;
        for &(name, icon, keys) in options::SECTIONS {
            let visible = if filter.is_empty() {
                self.options.section == name
            } else {
                name.to_lowercase().contains(&filter) || keys.contains(&filter)
            };
            rail = rail.child(nav(name, icon, visible, false, cx).on_click(cx.listener(
                move |d, _, w, cx| {
                    d.options.section = name;
                    d.options.find.update(cx, |s, cx| s.set_value("", w, cx));
                    d.focus.focus(w, cx);
                    cx.notify()
                },
            )));
            if !visible {
                continue;
            }
            found = true;
            body = body.child(
                div()
                    .mt_4()
                    .mb_2()
                    .text_xl()
                    .font_weight(FontWeight::SEMIBOLD)
                    .child(name),
            );
            body = body.child(self.options_panel(name, cx));
            if name == "Storage" {
                let clear_label = if self.manager.clear_confirm {
                    "Confirm clearing previews"
                } else {
                    "Clear generated previews"
                };
                body = body.child(options::heading("Previews", cx)).child(
                    row()
                        .flex_wrap()
                        .gap_2()
                        .child(
                            Button::new("fetch")
                                .loading(self.manager.running == Some(Action::Fetch))
                                .disabled(busy || !self.local_inventory().inventoried)
                                .small()
                                .label("Fetch missing bookmark previews")
                                .on_click(
                                    cx.listener(|this, _, _, cx| this.manage(Action::Fetch, cx)),
                                ),
                        )
                        .child(
                            Button::new("clear")
                                .loading(self.manager.running == Some(Action::ClearPreviews))
                                .disabled(busy)
                                .small()
                                .label(clear_label)
                                .on_click(cx.listener(|this, _, _, cx| {
                                    if this.manager.clear_confirm {
                                        this.manage(Action::ClearPreviews, cx)
                                    } else {
                                        this.manager.clear_confirm = true;
                                        cx.notify()
                                    }
                                })),
                        ),
                );
            }
            if name == "Storage" {
                body = body.child(options::heading("Disk usage", cx));
                for &(label, bytes) in &self.manager.usage {
                    body = body.child(
                        div()
                            .flex()
                            .justify_between()
                            .child(label)
                            .child(format!("{:.2} MiB", bytes as f64 / 1048576.)),
                    );
                }
            }
            if name != "Models" {
                continue;
            }
            body = body.child(caption(
                format!("Execution device · {:?}", self.preferences.local_ai.backend),
                cx,
            ));
            body = body.child(caption("For semantic search, start with Compact and the CPU runtime. Other models are optional.", cx));
            for (i, pack) in models::packs().into_iter().enumerate() {
                let installed = self.manager.installed.contains(&pack);
                let size = models::size(pack) as f64 / 1048576.;
                let mut row = row()
                    .gap_2()
                    .py_2()
                    .flex_wrap()
                    .border_b_1()
                    .border_color(cx.theme().border)
                    .child(
                        div()
                            .flex_1()
                            .min_w(px(180.))
                            .child(models::title(pack))
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(cx.theme().muted_foreground)
                                    .child(format!(
                                        "{}   ·   {size:.1} MiB",
                                        models::revision(pack)
                                    )),
                            ),
                    );
                let loaded = self.manager.loaded.filter(|(p, _)| *p == pack);
                let primary = if !installed {
                    Some(("Install".to_owned(), Action::Install(pack)))
                } else if let Some((_, device)) = loaded {
                    Some((format!("Unload ({device:?})"), Action::Unload))
                } else if matches!(
                    pack,
                    Pack::Haruka
                        | Pack::Pixai
                        | Pack::Compact
                        | Pack::Base
                        | Pack::Large
                        | Pack::Ccip
                ) {
                    Some(("Load".to_owned(), Action::Warm(pack)))
                } else {
                    None
                };
                if let Some((label, action)) = primary {
                    row = row.child(
                        Button::new(("model", i))
                            .small()
                            .label(label)
                            .loading(self.manager.running == Some(action))
                            .disabled(busy)
                            .on_click(cx.listener(move |d, _, _, cx| d.manage(action, cx))),
                    );
                }
                if installed {
                    let view = cx.weak_entity();
                    let confirm = self.manager.confirm == Some(pack);
                    if confirm {
                        row = row.child(
                            Button::new(("remove", i))
                                .small()
                                .label("Confirm removal")
                                .on_click(cx.listener(move |d, _, _, cx| {
                                    d.manage(Action::Remove(pack), cx)
                                })),
                        );
                    }
                    let working = matches!(self.manager.running,Some(Action::Install(p)|Action::Remove(p)) if p==pack);
                    row = row.child(
                        Button::new(("model-menu", i))
                            .small()
                            .ghost()
                            .icon(IconName::Ellipsis)
                            .tooltip("Model maintenance")
                            .loading(working)
                            .disabled(busy)
                            .dropdown_menu_with_anchor(Anchor::TopRight, move |menu, _, _| {
                                let repair = view.clone();
                                let remove = view.clone();
                                menu.item(PopupMenuItem::new("Verify and repair").on_click(
                                    move |_, _, cx| {
                                        let _ = repair.update(cx, |d, cx| {
                                            d.manage(Action::Install(pack), cx)
                                        });
                                    },
                                ))
                                .item(
                                    PopupMenuItem::new(if confirm {
                                        "Keep installed"
                                    } else {
                                        "Remove…"
                                    })
                                    .on_click(
                                        move |_, _, cx| {
                                            let _ = remove.update(cx, |d, cx| {
                                                d.manager.confirm = (!confirm).then_some(pack);
                                                cx.notify()
                                            });
                                        },
                                    ),
                                )
                            }),
                    );
                }
                body = body.child(row);
            }
        }
        if !found {
            body = body.child(div().mt_5().child("No settings match your search."));
        }
        let page = div()
            .flex_1()
            .min_w_0()
            .flex()
            .flex_col()
            .child(
                div()
                    .id(if filter.is_empty() {
                        self.options.section
                    } else {
                        "settings-search"
                    })
                    .flex_1()
                    .overflow_y_scroll()
                    .child(div().flex().justify_center().child(body)),
            )
            .child(
                row()
                    .h(px(40.))
                    .px_4()
                    .gap_2()
                    .border_t_1()
                    .border_color(cx.theme().border)
                    .child(
                        caption(
                            if status == "Ready" {
                                String::new()
                            } else {
                                status
                            },
                            cx,
                        )
                        .flex_1()
                        .min_w_0()
                        .text_ellipsis(),
                    )
                    .when_some(
                        self.manager.cancel.clone().filter(|_| {
                            !matches!(self.manager.running, Some(Action::Inspect | Action::Reload))
                        }),
                        |d, cancel| {
                            d.child(
                                Button::new("stop")
                                    .small()
                                    .ghost()
                                    .label("Cancel")
                                    .on_click(move |_, _, _| cancel.store(true, Ordering::Relaxed)),
                            )
                        },
                    ),
            );
        div().size_full().flex().child(rail).child(page)
    }
}

#[cfg(test)]
mod tests {
    use super::{
        core, finished_downloads, io, media, missing_downloads, search, Action, BookmarkSync, Feed,
        Library, Settings, PIXIV_SIGN_IN_REQUIRED,
    };
    use gpui_kit::TestAppContext;
    use pixiv_manager::test_util::mock_illust;
    use std::sync::Arc;

    #[test]
    fn a_sync_downloads_missing_pages_from_reachable_providers() {
        let (pixiv, tweet) = (10, media::twitter_key(10));
        let page = |n| (n, std::path::PathBuf::from(format!("{n}.png")));
        let mut works: Vec<_> = [pixiv, 11, 12, tweet].map(mock_illust).into();
        // Three originals. One work has them all, one lacks two.
        for work in &mut works[1..3] {
            work.meta_pages = serde_json::from_value(serde_json::json!(vec![
                serde_json::json!({"image_urls": {"original": "https://i.pximg.net/1.png"}});
                3
            ]))
            .unwrap();
        }
        let mut library = Library::default();
        library.files.insert(11, [page(0), page(1), page(2)].into());
        library.files.insert(12, [page(0)].into());
        library.catalog = search::Catalog::new(works, vec![mock_illust(99)], &library.index);

        assert_eq!(missing_downloads(&library, [true; 2]), [pixiv, 12, tweet]);
        // Tweets carry their image addresses, so they need no sign-in.
        assert_eq!(missing_downloads(&library, [false; 2]), [tweet]);
    }

    #[test]
    fn finished_queue_entries_reach_the_gallery() {
        let gallery = tempfile::tempdir().unwrap();
        for id in [1, 2, 3] {
            let dir = core::download_dir(gallery.path(), id, "");
            std::fs::create_dir_all(&dir).unwrap();
            std::fs::write(dir.join("0.png"), "image").unwrap();
        }
        let queue = io::library::DownloadQueue {
            remaining: vec![2],
            failed: vec![3],
            ..Default::default()
        };
        // 4 was removed from the queue without being downloaded.
        let saved = finished_downloads(&[1, 2, 3, 4], &queue, gallery.path());
        assert_eq!(saved.iter().map(|(id, _)| *id).collect::<Vec<_>>(), [1]);
    }

    #[test]
    fn a_sync_reports_both_of_its_jobs() {
        let mut sync = BookmarkSync {
            running: true,
            note: "3 new bookmarks".into(),
        };
        sync.finish("Queue complete");
        assert!(!sync.running);
        // A job started later from Settings leaves the result alone.
        sync.finish("Verified");
        assert_eq!(sync.note, "3 new bookmarks · Queue complete");
    }

    #[gpui_kit::test]
    fn syncing_from_bookmarks_stays_in_the_gallery(cx: &mut TestAppContext) {
        let (view, cx) = crate::tests::window(cx);
        cx.run_until_parked();
        cx.update(|_, cx| {
            view.update(cx, |desktop, cx| {
                desktop.sync_bookmarks(cx);
                assert!(desktop.manager.sync.running && !desktop.manager.open);
                assert_eq!(desktop.manager.running, Some(Action::SyncLatest));
                assert!(desktop.sync_status(cx).is_some());
            })
        });
    }

    #[gpui_kit::test]
    fn pixiv_sign_in_updates_account_without_reverting_preferences(cx: &mut TestAppContext) {
        let (view, cx) = crate::tests::window(cx);
        cx.run_until_parked();
        cx.update(|_, cx| {
            view.update(cx, |desktop, cx| {
                let client = desktop.browser.client.clone();
                let prefs = Arc::make_mut(&mut desktop.preferences);
                prefs.refresh_token = None;
                prefs.grid_size = 321;
                desktop.browser.feed = Some(Feed::Recommended);
                desktop.notice = PIXIV_SIGN_IN_REQUIRED.into();

                desktop.apply_pixiv_sign_in(
                    Settings {
                        refresh_token: Some("fixture".into()),
                        ..Default::default()
                    },
                    cx,
                );

                assert!(desktop.preferences.refresh_token.is_some());
                assert_eq!(desktop.preferences.grid_size, 321);
                assert!(!Arc::ptr_eq(&client, &desktop.browser.client));
                assert!(desktop.notice.is_empty());
                assert!(desktop.browser.pending);
            })
        });
    }
}
