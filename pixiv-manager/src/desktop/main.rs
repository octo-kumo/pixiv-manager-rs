// Release GUI builds must not attach a console window on Windows; debug builds
// keep it for `RUST_LOG`, and the CLI is a separate console binary.
#![cfg_attr(
    all(target_os = "windows", not(debug_assertions)),
    windows_subsystem = "windows"
)]

//! GPUI desktop library. Filesystem discovery and ranking run on background workers.
mod artist;
mod chrome;
mod editor;
mod feeds;
mod gallery;
mod manage;
mod motion;
mod navigation;
mod options;
mod pixiv;
mod preferences;
#[cfg(test)]
mod tests;
mod transforms;
mod update;
mod viewer;
use gpui_kit::{
    assets::IconName,
    component::{
        button::*,
        input::{InlineToken, Input, InputEvent, InputState, InputToken},
        ActiveTheme, Icon, Selectable, Sizable, Theme, ThemeMode,
    },
    prelude::FluentBuilder as _,
    *,
};
use pixiv_manager::{
    app::{services::online::Feed, state::ThemePreference},
    core,
    intelligence::{self, library::QuerySession, PageKey},
    io::{self, paths::AppPaths},
    library::Library,
    media,
    search::{self, Mode, Scope, SearchHit, SearchPlan, SearchSpec},
};
use std::{
    collections::{BTreeMap, HashSet},
    sync::{
        atomic::{AtomicBool, AtomicU64, Ordering},
        Arc, Mutex,
    },
};

struct Desktop {
    library: Arc<Library>,
    incoming: Option<Arc<Library>>,
    input: Entity<InputState>,
    correction: Entity<InputState>,
    chart_date: Entity<InputState>,
    session: Arc<Mutex<QuerySession>>,
    serial: Arc<AtomicU64>,
    hits: Arc<Vec<SearchHit>>,
    spec: SearchSpec,
    suggestions: Vec<(String, usize)>,
    last_text: SharedString,
    selected: usize,
    notice: String,
    migration: String,
    grid: u32,
    preferences: Arc<pixiv_manager::app::state::Settings>,
    changes: preferences::Changes,
    collapsed: bool,
    viewer: Option<(usize, usize)>,
    zoom: f32,
    pan: Point<Pixels>,
    drag: Option<navigation::Drag>,
    image_size: Option<(f32, f32)>,
    history: navigation::History,
    pages: Entity<RetainAllImageCache>,
    preloaded: Vec<std::path::PathBuf>,
    transform: transforms::State,
    focus: FocusHandle,
    inspector: bool,
    intelligence_open: bool,
    shortcuts: bool,
    comments: Option<(u64, Vec<pixivj_rs::model::Comment>)>,
    jump: Entity<InputState>,
    completion: std::ops::Range<usize>,
    motion: motion::Motion,
    glide: Option<motion::Glide>,
    scroll: UniformListScrollHandle,
    manager: manage::Management,
    options: options::Options,
    browser: feeds::Browser,
    gallery: gallery::Gallery,
    editor: editor::Editor,
    pixiv: pixiv::Form,
    updates: update::Updates,
}
impl Desktop {
    fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        Self::watch_memory(cx);
        cx.on_release(|d, cx| {
            d.browser.set_viewer_image(None, cx);
            if let Err(e) = d.changes.flush() {
                log::error!("Could not save settings on exit: {e}");
            }
        })
        .detach();
        let input = cx
            .new(|cx| InputState::new(window, cx).placeholder("Search artwork, artists or tags…"));
        cx.subscribe_in(&input, window, |this, input, event: &InputEvent, w, cx| {
            if matches!(event, InputEvent::Change) {
                if input.read(cx).is_composing() {
                    this.suggestions.clear();
                    return;
                }
                // Clipboard actions can be handled by the platform before
                // capture_key_down. Attach tokens to complete pasted tags
                // using the changed text, leaving typed fragments editable.
                let text = input.read(cx).value();
                let old = std::mem::replace(&mut this.last_text, text.clone());
                let prefix = old
                    .bytes()
                    .zip(text.bytes())
                    .take_while(|(a, b)| a == b)
                    .count();
                let suffix = old.as_bytes()[prefix..]
                    .iter()
                    .rev()
                    .zip(text.as_bytes()[prefix..].iter().rev())
                    .take_while(|(a, b)| a == b)
                    .count();
                let inserted = prefix..text.len() - suffix;
                if inserted.len() > 1 && text.as_bytes()[inserted.clone()].contains(&b'#') {
                    this.restore_pasted_tags(inserted, cx);
                }
                let state = input.read(cx);
                (this.completion, this.suggestions) = if !state.focus_handle(cx).is_focused(w)
                    || state
                        .tokens()
                        .iter()
                        .any(|t| t.range().end == state.cursor())
                {
                    (0..0, vec![])
                } else {
                    this.editor.panel = None;
                    this.library
                        .catalog
                        .completions(&state.value(), state.cursor())
                };
                this.selected = 0;
                if state.focus_handle(cx).is_focused(w) {
                    this.glide = None;
                    this.scroll
                        .0
                        .borrow()
                        .base_handle
                        .set_offset(Default::default());
                }
                this.refresh(cx);
            }
        })
        .detach();
        let focus = cx.focus_handle();
        focus.focus(window, cx);
        let (updates, mut stages) = tokio::sync::mpsc::unbounded_channel();
        cx.background_executor()
            .spawn(async move {
                let result = Library::open_desktop(|data| {
                    let searches =
                        io::searches::Searches::load(&AppPaths::discover()).unwrap_or_default();
                    let _ = updates.send(Ok((data, Some(searches))));
                });
                let _ = updates.send(result.map(|data| (data, None)));
            })
            .detach();
        cx.spawn_in(window, async move |this, cx| {
            while let Some(data) = stages.recv().await {
                let _ = this.update_in(cx, |this, window, cx| match data {
                    Ok((library, searches)) => {
                        let Some(searches) = searches else {
                            this.migration = library.migration.clone();
                            // A newer reload (e.g. after changing folders) can finish first.
                            if !this.local_inventory().inventoried {
                                this.publish_local(Arc::new(library), cx);
                            }
                            this.repair_bookmark_order(cx);
                            return;
                        };
                        this.editor.searches = searches;
                        this.grid = library.settings.grid_size.clamp(100, 480);
                        this.preferences = Arc::new(library.settings.clone());
                        this.sync_options(window, cx);
                        this.apply_theme(window, cx);
                        this.watch_updates(cx);
                        if this.browser.feed.is_some() {
                            this.publish_local(Arc::new(library), cx);
                        } else {
                            this.replace_library(Arc::new(library));
                            if this.browser.untouched() {
                                this.browse(Feed::Twitter(Default::default()), false, cx)
                            } else {
                                this.refresh(cx)
                            }
                        }
                    }
                    Err(e) => {
                        this.notice = e;
                        cx.notify()
                    }
                });
            }
        })
        .detach();
        Self {
            focus,
            library: Default::default(),
            incoming: None,
            input,
            chart_date: cx
                .new(|cx| InputState::new(window, cx).placeholder("Ranking date (YYYY-MM-DD)")),
            correction: cx
                .new(|cx| InputState::new(window, cx).placeholder("Tag or character name")),
            session: Default::default(),
            serial: Default::default(),
            hits: Default::default(),
            spec: Default::default(),
            suggestions: vec![],
            last_text: Default::default(),
            selected: 0,
            notice: "Opening library…".into(),
            migration: String::new(),
            grid: 200,
            preferences: Default::default(),
            changes: Default::default(),
            collapsed: false,
            viewer: None,
            zoom: 1.,
            pan: Default::default(),
            drag: None,
            image_size: None,
            history: Default::default(),
            pages: RetainAllImageCache::new(cx),
            preloaded: vec![],
            transform: Default::default(),
            inspector: true,
            intelligence_open: false,
            shortcuts: false,
            jump: cx.new(|cx| {
                InputState::new(window, cx)
                    .validate(|text, _| text.bytes().all(|b| b.is_ascii_digit()))
            }),
            comments: None,
            completion: 0..0,
            motion: Default::default(),
            glide: None,
            scroll: UniformListScrollHandle::new(),
            manager: Default::default(),
            options: options::Options::new(window, cx),
            browser: Default::default(),
            gallery: Default::default(),
            editor: Default::default(),
            pixiv: pixiv::Form::new(window, cx),
            updates: Default::default(),
        }
    }
    fn local_inventory(&self) -> &Arc<Library> {
        self.browser
            .local
            .as_ref()
            .or(self.incoming.as_ref())
            .unwrap_or(&self.library)
    }
    /// Re-read provider bookmark lists once so libraries saved by earlier
    /// versions sort by bookmark order. Silent; failures retry next launch.
    fn repair_bookmark_order(&mut self, cx: &mut Context<Self>) {
        let settings = (*self.preferences).clone();
        let client = self.browser.client.clone();
        cx.spawn(async move |this, cx| {
            let result = cx
                .background_executor()
                .spawn(async move {
                    let changed = feeds::runtime().block_on(async {
                        let mut worker = client.lock().await.worker(&settings, false).await?;
                        worker
                            .repair_bookmark_order(&settings, &AtomicBool::new(false))
                            .await
                    })?;
                    changed.then(Library::reload).transpose()
                })
                .await;
            match result {
                Ok(Some(data)) => {
                    let _ = this.update(cx, |this, cx| this.publish_local(Arc::new(data), cx));
                }
                Ok(None) => {}
                Err(e) => log::warn!("Bookmark order repair failed: {e}"),
            }
        })
        .detach();
    }
    fn publish_local(&mut self, data: Arc<Library>, cx: &mut Context<Self>) {
        self.discard_feeds();
        if self.browser.feed.is_some() {
            self.browser.reconcile_downloads(&data);
            self.browser.local = Some(data);
            cx.notify();
        } else {
            self.incoming = Some(data);
            self.refresh(cx);
        }
    }
    fn replace_library(&mut self, data: Arc<Library>) {
        self.incoming = None;
        self.browser.reset_page();
        self.browser.filtering = false;
        // Hit rows are offsets into one specific catalog.
        self.viewer = None;
        self.history = Default::default();
        self.hits = Default::default();
        self.gallery.cursor = None;
        self.gallery.selection.clear();
        self.gallery.menu = None;
        self.gallery.retry_missing();
        self.library = data;
        self.serial.fetch_add(1, Ordering::Relaxed);
    }
    fn refresh(&mut self, cx: &mut Context<Self>) {
        self.browser.filtering = true;
        self.browser.page_plan = None;
        let serial = self.serial.clone();
        let ticket = serial.fetch_add(1, Ordering::Relaxed) + 1;
        let text = self.input.read(cx).value();
        let query_backend = self.preferences.local_ai.query_backend();
        let spec = self.spec.clone();
        let bookmark_order =
            spec.scope == Scope::Bookmarks && text.trim().is_empty() && !self.editor.relevance;
        let session = self.session.clone();
        cx.spawn(async move |this, cx| {
            // Programmatic edits can also emit InputEvent::Change in the
            // same turn. Discard superseded work before dispatching it.
            if ticket != serial.load(Ordering::Relaxed) {
                return;
            }
            let Ok(data) =
                this.read_with(cx, |d, _| d.incoming.as_ref().unwrap_or(&d.library).clone())
            else {
                return;
            };
            let result = cx
                .background_executor()
                .spawn(async move {
                    let cancelled = || ticket != serial.load(Ordering::Relaxed);
                    if cancelled() {
                        return Err(String::new());
                    }
                    let mut plan = SearchPlan::compile(&text, spec)?;
                    if bookmark_order {
                        plan = plan.recently_bookmarked();
                    }
                    let mut note = data.warning.clone().unwrap_or_default();
                    let ranking = if plan.intelligence.is_empty() {
                        Default::default()
                    } else {
                        let mut session =
                            session.lock().map_err(|_| "Restart the query session")?;
                        if cancelled() {
                            return Err(String::new());
                        }
                        let (ranked, msg) = session.run(
                            &AppPaths::discover(),
                            query_backend,
                            &data.index,
                            &plan.intelligence,
                        )?;
                        if let Some(msg) = msg {
                            note = msg
                        }
                        ranked
                    };
                    Ok((
                        plan.execute(&data.catalog, &data.index, &ranking, cancelled),
                        note,
                        plan.can_append_page().then(|| Arc::new(plan)),
                    ))
                })
                .await;
            let _ = this.update(cx, |this, cx| {
                this.try_append_page(cx);
                if ticket != this.serial.load(Ordering::Relaxed) {
                    return;
                }
                this.browser.filtering = false;
                if this.browser.pending && this.library.catalog.documents.is_empty() {
                    return;
                }
                match result {
                    Ok((hits, note, plan)) => {
                        if !matches!(this.browser.feed, Some(Feed::BilibiliUsers)) {
                            this.browser.page_plan = plan;
                        }
                        this.gallery.menu = None;
                        // Publish the catalog and matching rows together. A background
                        // scan or a page append must never close an open work.
                        let locate = |i: usize| {
                            let id = this.hits.get(i)?.key.id;
                            hits.iter().position(|h| h.key.id == id)
                        };
                        this.viewer = this.viewer.and_then(|(i, page)| Some((locate(i)?, page)));
                        this.gallery.cursor = this.gallery.cursor.and_then(locate);
                        let appended = std::mem::take(&mut this.browser.publishing)
                            || (this.browser.feed.is_some() && this.incoming.is_some());
                        let added_results = hits.len() > this.hits.len();
                        if let Some(data) = this.incoming.take() {
                            if !appended {
                                this.browser.reconcile_downloads(&data);
                            }
                            this.gallery.retry_missing();
                            this.library = data;
                        } else if !appended {
                            this.gallery.selection.clear();
                        }
                        this.hits = Arc::new(hits);
                        this.notice = note;
                        if appended {
                            this.page_published(added_results);
                        }
                        if this.hits.is_empty() || this.browser.load_all {
                            this.check_pagination(0, cx);
                        }
                    }
                    Err(e) => {
                        this.browser.load_all = false;
                        this.notice = e;
                    }
                }
                cx.notify()
            });
        })
        .detach();
        cx.notify()
    }
    fn complete(&mut self, i: usize, window: &mut Window, cx: &mut Context<Self>) {
        let Some((token, _)) = self.suggestions.get(i).cloned() else {
            return;
        };
        self.input.update(cx, |input, cx| {
            let range = self.completion.clone();
            if let Some((_, tag)) = token.split_once('#') {
                let label = format!(
                    "{}{}  ×",
                    if token.starts_with('+') { "+" } else { "" },
                    tag.replace('_', " ")
                );
                let pill = InlineToken::new(token.clone(), token).with_label(label);
                let _ = input.replace_range_with_token(range, pill, window, cx);
            } else {
                input.set_selected_range(range, cx);
                input.replace(token, window, cx)
            }
            input.focus(window, cx)
        });
        self.suggestions.clear();
        self.refresh(cx)
    }
    fn edit(&mut self, name: &str, value: &str, window: &mut Window, cx: &mut Context<Self>) {
        self.input.update(cx, |input, cx| {
            let (span, text) = search::expression_edit(&input.value(), name, value);
            let cursor = input.cursor();
            let next = if cursor <= span.start {
                cursor
            } else {
                cursor.max(span.end) - span.len() + text.len()
            };
            input.set_selected_range(span, cx);
            input.replace(text, window, cx);
            input.set_selected_range(next..next, cx);
        });
        self.refresh(cx)
    }
    fn view_at(&mut self, i: usize, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(hit) = self.hits.get(i) {
            let id = hit.key.id;
            let page = self
                .files(id)
                .and_then(|pages| {
                    if pages.contains_key(&hit.key.page) {
                        Some(hit.key.page)
                    } else {
                        pages.keys().next().copied()
                    }
                })
                .unwrap_or(hit.key.page);
            if let Some((old, p)) = self.viewer {
                if old == i {
                    return;
                }
                self.history.back.push(PageKey {
                    id: self.hits[old].key.id,
                    page: p,
                });
            }
            self.history.forward.clear();
            self.open_page(i, page, window, cx);
        }
    }
    fn open_page(&mut self, i: usize, page: usize, window: &mut Window, cx: &mut Context<Self>) {
        let id = self.hits[i].key.id;
        self.gallery.cursor = Some(i);
        self.gallery.keyboard_cursor = false;
        self.change_page(i, page, cx);
        if self
            .comments
            .as_ref()
            .map_or(true, |(loaded, _)| *loaded != id)
        {
            self.browser.comment_cursor = None;
        }
        self.intelligence_open = false;
        self.browser.comments_message.clear();
        self.load_comments(id, cx);
        self.focus.focus(window, cx);
    }
    fn load_comments(&mut self, id: u64, cx: &mut Context<Self>) {
        if self
            .comments
            .as_ref()
            .is_some_and(|(loaded, _)| *loaded == id)
        {
            return;
        }
        self.comments = None;
        cx.spawn(async move |this, cx| {
            let messages = cx
                .background_executor()
                .spawn(async move { io::meta_cache::load_comments(id) })
                .await;
            let _ = this.update(cx, |this, cx| {
                if this.viewer.is_some_and(|(i, _)| this.hits[i].key.id == id) {
                    let fetch = messages.is_none() && this.browser.feed.is_some();
                    this.comments = Some((id, messages.unwrap_or_default()));
                    if let Some((i, _)) = this.viewer {
                        if fetch {
                            this.fetch_comments(i, cx);
                        }
                        this.viewer_assets(i, cx);
                    }
                    cx.notify()
                }
            });
        })
        .detach()
    }
    fn restore_pasted_tags(&mut self, inserted: std::ops::Range<usize>, cx: &mut Context<Self>) {
        self.input.update(cx, |input, cx| {
            let mut content = input.content();
            let text = input.value();
            let mut offset = 0;
            for raw in pixiv_manager::app::query::split_tokens(&text) {
                let Some(start) = text[offset..].find(&raw).map(|i| offset + i) else {
                    break;
                };
                offset = start + raw.len();
                if start < inserted.start || offset > inserted.end {
                    continue;
                }
                let Some(tag) = raw
                    .trim_start_matches(['-', '~', '+'])
                    .strip_prefix('#')
                    .filter(|t| !t.is_empty())
                else {
                    continue;
                };
                if content
                    .tokens()
                    .iter()
                    .any(|span| span.range().contains(&start))
                {
                    continue;
                }
                let label = format!(
                    "{}{}  ×",
                    if raw.starts_with('+') { "+" } else { "" },
                    tag.replace('_', " ")
                );
                let pill = InlineToken::new(raw.clone(), raw).with_label(label);
                let Ok(next) = content.with_token(start..offset, pill) else {
                    return;
                };
                content = next;
            }
            let _ = input.set_tokens(content, cx);
        });
        self.suggestions.clear();
        cx.notify();
    }

    fn key(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        intelligence::runtime::interacting();
        #[cfg(feature = "profiling")]
        let _span = pixiv_manager::profiling::Span::start("key");
        let key = event.keystroke.key.as_str();
        if self.input.read(cx).is_composing() || self.correction.read(cx).is_composing() {
            return;
        }
        if self.shortcuts || (key == "f1" && !self.manager.open) {
            if key == "f1" || key == "escape" {
                self.shortcuts = !self.shortcuts;
                cx.notify();
            }
            cx.stop_propagation();
            window.prevent_default();
            return;
        }
        if self.editor.panel == Some(editor::Panel::Pixiv) && key != "f3" {
            self.pixiv_key(key, window, cx);
            return;
        }
        if !self.manager.open && self.viewer.is_none() {
            let modifiers = event.keystroke.modifiers;

            let primary =
                pixiv_manager::platform::primary_key(modifiers.control, modifiers.platform);
            if primary && matches!(key, "+" | "=" | "-" | "0") {
                let step = match key {
                    "-" => -25,
                    "0" => 200 - self.grid as i32,
                    _ => 25,
                };
                self.resize_grid(step, cx);
                cx.stop_propagation();
                window.prevent_default();
                return;
            }
            if primary && key == "f" {
                self.editor.panel = None;
                self.input.update(cx, |input, cx| input.focus(window, cx));
                cx.stop_propagation();
                window.prevent_default();
                return;
            }
        }
        if key == "f3" {
            self.gallery.clock.show = !self.gallery.clock.show;
            cx.notify();
            return;
        }
        if self.manager.open {
            // Some native pickers take focus asynchronously. Escape belongs
            // to the dialog even while the window manager is opening it.
            let picking = self.options.picking.is_some()
                || matches!(
                    self.manager.running,
                    Some(manage::Action::ImportCharacters | manage::Action::ExportCharacters)
                );
            if key == "escape" && !picking {
                self.manager.open = false;
                cx.notify()
            }
            return;
        }
        if key == "escape" && self.editor.panel.is_some() {
            self.close_search(window, cx);
            cx.stop_propagation();
            window.prevent_default();
            return;
        }
        if self.chart_date.read(cx).focus_handle(cx).is_focused(window) {
            return;
        }
        if let Some((i, page)) = self.viewer {
            if self.correction.read(cx).focus_handle(cx).is_focused(window) && key != "escape" {
                return;
            }
            if self.jump.read(cx).focus_handle(cx).is_focused(window) {
                if key == "enter" || key == "escape" {
                    if key == "enter" {
                        if let Some(page) = self
                            .jump
                            .read(cx)
                            .value()
                            .trim()
                            .parse::<usize>()
                            .ok()
                            .and_then(|n| n.checked_sub(1))
                            .and_then(|n| self.page_list(i).get(n).copied())
                        {
                            self.change_page(i, page, cx);
                        }
                    }
                    self.jump.update(cx, |j, cx| j.set_value("", window, cx));
                    self.focus.focus(window, cx);
                    cx.stop_propagation();
                    window.prevent_default();
                    cx.notify();
                }
                return;
            }
            let mods = event.keystroke.modifiers;
            let primary = pixiv_manager::platform::primary_key(mods.control, mods.platform);
            match key {
                "escape" => self.viewer = None,
                "i" => self.inspector = !self.inspector,
                "home" | "end" => {
                    let pages = self.page_list(i);
                    let next = if key == "home" {
                        pages.first()
                    } else {
                        pages.last()
                    };
                    if let Some(p) = next {
                        self.change_page(i, *p, cx);
                    }
                }
                "left" | "right" if mods.alt => self.follow_history(key == "left", window, cx),
                "left" if primary => self.view_at(i.saturating_sub(1), window, cx),
                "right" if primary => self.view_at(i + 1, window, cx),
                "left" | "right" | "pageup" | "pagedown" => {
                    let pages = self.page_list(i);
                    if let Some(pos) = pages.iter().position(|p| *p == page) {
                        let next = if matches!(key, "pageup" | "left") {
                            pos.saturating_sub(1)
                        } else {
                            pos + 1
                        };
                        if let Some(p) = pages.get(next) {
                            self.change_page(i, *p, cx);
                        }
                    }
                }
                "+" | "=" => self.zoom_by(1.25, None, window),
                "-" => self.zoom_by(0.8, None, window),
                "0" => self.zoom_by(0., None, window),
                "f" => window.toggle_fullscreen(),
                _ => return,
            }
        } else if !self.suggestions.is_empty()
            && self.input.read(cx).focus_handle(cx).is_focused(window)
        {
            match key {
                "up" => self.move_suggestion(true, cx),
                "down" => self.move_suggestion(false, cx),
                "tab" | "enter" => self.complete(self.selected, window, cx),
                "escape" => self.suggestions.clear(),
                _ => return,
            }
        } else if self.input.read(cx).focus_handle(cx).is_focused(window) {
            match key {
                "enter" => {
                    self.remember(false, cx);
                    self.refresh(cx);
                    self.focus.focus(window, cx)
                }
                "escape" => self.focus.focus(window, cx),
                _ => return,
            }
        } else if !self.hits.is_empty() {
            let i = self.gallery.cursor.unwrap_or(0);
            let cols = self.gallery.cols;
            let destination = match key {
                "up" => i.saturating_sub(cols),
                "down" => i + cols,
                "pageup" | "pagedown" => {
                    let height = f32::from(self.scroll.0.borrow().base_handle.bounds().size.height);
                    let width = f32::from(self.scroll.0.borrow().base_handle.bounds().size.width);
                    let rows = (height * cols as f32 / width.max(1.)).floor().max(1.) as usize;
                    if key == "pageup" {
                        i.saturating_sub(rows * cols)
                    } else {
                        i + rows * cols
                    }
                }
                "left" => i.saturating_sub(1),
                "right" => i + 1,
                "home" => 0,
                "end" => self.hits.len() - 1,
                "escape" => {
                    self.gallery.selection.clear();
                    self.gallery.menu = None;
                    i
                }
                "enter" | "space" => {
                    self.view_at(i, window, cx);
                    i
                }
                "c" if pixiv_manager::platform::primary_key(
                    event.keystroke.modifiers.control,
                    event.keystroke.modifiers.platform,
                ) && !self.gallery.selection.is_empty() =>
                {
                    self.copy_selected(cx);
                    i
                }
                "a" if pixiv_manager::platform::primary_key(
                    event.keystroke.modifiers.control,
                    event.keystroke.modifiers.platform,
                ) =>
                {
                    self.gallery
                        .selection
                        .extend(self.hits.iter().map(|h| h.key.id));
                    i
                }
                _ => return,
            }
            .min(self.hits.len() - 1);
            self.gallery.keyboard_cursor = matches!(
                key,
                "up" | "down" | "left" | "right" | "home" | "end" | "pageup" | "pagedown"
            );
            self.gallery.cursor = Some(destination);
            self.glide = None;
            self.scroll
                .scroll_to_item(destination / cols, ScrollStrategy::Nearest);
        } else {
            return;
        }
        cx.stop_propagation();
        window.prevent_default();
        cx.notify()
    }

    fn page_list(&self, i: usize) -> Vec<usize> {
        let hit = &self.hits[i];
        let work = &self.library.catalog.documents[hit.row].work;
        let mut pages = self
            .files(work.id)
            .map(|f| f.keys().copied().collect::<Vec<_>>())
            .unwrap_or_default();
        if pages.is_empty() || !work.meta_pages.is_empty() {
            pages.extend(0..work.page_count().max(work.meta_pages.len()).clamp(1, 10000));
            pages.sort_unstable();
            pages.dedup();
        }
        pages
    }
    fn change_page(&mut self, i: usize, page: usize, cx: &mut Context<Self>) {
        if self.viewer == Some((i, page)) {
            return;
        }
        self.viewer = Some((i, page));
        self.image_size = None;
        self.zoom = 1.;
        self.pan = Default::default();
        self.drag = None;
        self.remote_image(i, page, cx);
        self.apply_transform(None, cx);
        cx.notify()
    }
    fn preload(
        &mut self,
        current: Option<(usize, usize)>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let mut keep = vec![];
        if let Some((i, page)) = current {
            let id = self.hits[i].key.id;
            if let Some(files) = self.files(id) {
                keep.extend(
                    files
                        .range(page..)
                        .take(1 + self.preferences.auto_preload.min(8) as usize)
                        .map(|(_, path)| path.clone()),
                );
            }
            if self.preferences.auto_preload > 0 {
                if let Some((_, path)) = self.files(id).and_then(|f| f.range(..page).next_back()) {
                    keep.push(path.clone());
                }
            }
        }
        // Preserve recent local originals as well as the forward window.
        if current.is_some() {
            for old in &self.preloaded {
                if keep.len() >= (self.preferences.auto_preload.min(8) as usize + 2) {
                    break;
                }
                if !keep.contains(old) {
                    keep.push(old.clone());
                }
            }
        }
        if keep == self.preloaded {
            return;
        }
        self.pages.update(cx, |cache, cx| {
            for old in &self.preloaded {
                if !keep.contains(old) {
                    cache.remove(&old.clone().into(), window, cx);
                }
            }
            for path in &keep {
                let _ = cache.load(&path.clone().into(), window, cx);
            }
        });
        self.preloaded = keep;
    }
}

impl Render for Desktop {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        #[cfg(feature = "profiling")]
        let _span = pixiv_manager::profiling::Span::start("view");
        pixiv_manager::frame::set_limit(self.preferences.fps_limit);
        pixiv_manager::frame::record_frame();
        let root = div()
            .size_full()
            .flex()
            .bg(cx.theme().background)
            .text_color(cx.theme().foreground)
            .track_focus(&self.focus)
            .capture_key_down(cx.listener(Self::key));
        self.gallery.clock.frame();
        if self.gallery.clock.show {
            self.motion.request(window);
        }
        if self.viewer.is_none() {
            self.browser.set_viewer_image(None, cx);
            self.browser.loading = None;
            self.transform.close(cx);
            self.preload(None, window, cx);
        }
        self.watch_transfers(cx);
        if self.manager.open {
            return root
                .child(self.settings_panel(cx))
                .when(self.gallery.clock.show, |d| {
                    d.child(self.diagnostics(window, cx))
                });
        }
        let root = if let Some((i, page)) = self.viewer {
            self.preload(self.viewer, window, cx);
            root.child(self.viewer(i, page, window, cx))
        } else {
            self.gallery_panel(root, window, cx)
        };
        root.when(self.shortcuts, |d| d.child(self.shortcut_list(cx)))
            .when(self.gallery.clock.show, |d| {
                d.child(self.diagnostics(window, cx))
            })
    }
}

impl Desktop {
    fn gallery_panel(&mut self, root: Div, window: &mut Window, cx: &mut Context<Self>) -> Div {
        let width = f32::from(window.viewport_size().width);
        let compact = self.collapsed || width < 800.;
        let sidebar = if compact { 56. } else { 184. };
        let rail = self.sidebar(sidebar, compact, cx);
        let title = self.browser.feed.as_ref().map(Feed::title).unwrap_or(
            if self.spec.scope == Scope::Extra {
                "Extra"
            } else {
                "Bookmarks"
            },
        );
        self.advance_scroll(window);
        let preferences = self.preferences.clone();
        let count = self.hits.len();
        let available = (width - sidebar).max(1.);
        let cols = (available / self.grid as f32).floor().max(1.) as usize;
        let side = available / cols as f32;
        let view = cx.weak_entity();
        let grid = motion::Grid {
            scroll: self.scroll.0.borrow().base_handle.clone(),
            cols,
            side,
            motion: self.motion.clone(),
        };
        self.gallery.cols = cols;
        let mixed = self.browser.feed.is_none();
        let dim_marked = self.browser.feed.is_some()
            && !matches!(self.browser.feed, Some(Feed::Likes | Feed::PixivBookmarks))
            && preferences.bookmarked_display == pixiv_manager::app::state::BookmarkedDisplay::Dim;
        let cursor = self.gallery.cursor.filter(|_| self.gallery.keyboard_cursor);
        let glow = self.motion.edge_glow(window);
        self.gallery.visible.clear();
        let gallery = uniform_list("works", count.div_ceil(cols), move |range, window, cx| {
            let Some(entity) = view.upgrade() else {
                return vec![];
            };
            let first = range.start * cols;
            let tiles = entity.update(cx, |this, cx| this.prepare_tiles(range.clone(), cols, cx));
            // Look up just the visible IDs. Copying the session's downloads,
            // marks and selection here makes every animation scale with them.
            let desktop = entity.read(cx);
            let browser = &desktop.browser;
            let hits = &desktop.hits;
            range
                .map(|row| {
                    let scrolling = view.clone();
                    let mut line = div()
                        .h(px(side))
                        .w_full()
                        .flex()
                        .on_scroll(move |e, _, cx| {
                            let _ = scrolling.update(cx, |d, cx| d.wheel(e, side, cx));
                        });
                    for i in row * cols..((row + 1) * cols).min(hits.len()) {
                        let hit = &hits[i];
                        let work = &desktop.library.catalog.documents[hit.row].work;
                        let view = view.clone();
                        let marked = browser
                            .marks
                            .get(&work.id)
                            .copied()
                            .unwrap_or_else(|| work.bookmarked());
                        let files = desktop.files(work.id);
                        let preview = tiles[i - first].as_ref();
                        let context = view.clone();
                        let active =
                            cursor == Some(i) || desktop.gallery.selection.contains(&work.id);
                        let mut tile = div()
                            .relative()
                            .size(px(side))
                            .overflow_hidden()
                            .bg(rgb(0x222838))
                            .flex()
                            .items_center()
                            .justify_center()
                            .when_some(preview, |d, p| {
                                let (width, height, x, y) =
                                    grid.crop(i, work.id, &preferences, p.dimensions, window);
                                d.child(
                                    img(p.image.clone())
                                        .absolute()
                                        .left(px(x))
                                        .top(px(y))
                                        .w(px(width))
                                        .h(px(height))
                                        .object_fit(ObjectFit::Cover),
                                )
                            })
                            .when(preview.is_none(), |d| {
                                d.child(
                                    div()
                                        .text_sm()
                                        .text_color(cx.theme().muted_foreground)
                                        .child(Icon::new(IconName::ImageOff).size(px(22.))),
                                )
                            });
                        if preferences.blur_r18 && work.is_r18() {
                            tile = tile.child(
                                div()
                                    .absolute()
                                    .inset_0()
                                    .bg(rgb(0x282730))
                                    .text_color(rgb(0xffffff))
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .when_some(
                                        preview.and_then(|t| t.blurred.clone()),
                                        |d, image| {
                                            d.child(
                                                // Clip one texel on every edge so bilinear
                                                // filtering never samples a neighboring sprite.
                                                img(image)
                                                    .absolute()
                                                    .left(px(-side / 22.))
                                                    .top(px(-side / 22.))
                                                    .size(px(side * 24. / 22.)),
                                            )
                                        },
                                    )
                                    .child(div().relative().child("R-18"))
                                    .group_hover("tile", |s| s.opacity(0.)),
                            );
                        }
                        if dim_marked && marked {
                            tile = tile.child(
                                div()
                                    .absolute()
                                    .inset_0()
                                    .bg(rgba(0x00000088))
                                    .group_hover("tile", |s| s.opacity(0.)),
                            );
                        }
                        let info = gallery::Overlay {
                            work,
                            mixed,
                            side,
                            marked,
                            downloaded: files.is_some(),
                            busy: browser.busy(work.id),
                            pages: work.page_count().max(files.map_or(0, BTreeMap::len)),
                            average: preview.map(|t| t.average).unwrap_or([30, 37, 49]),
                        };
                        tile = tile.child(info.render(&preferences, view.clone()));
                        if glow > 0. {
                            let top = row as f32 * side + f32::from(grid.scroll.offset().y);
                            if top <= 0. && top + side > 0. {
                                let [r, g, b] = info.average.map(|v| 105 + v / 2);
                                let light = rgb(u32::from_be_bytes([0, r, g, b]));
                                tile = tile.child(
                                    div()
                                        .absolute()
                                        .top(px(-top))
                                        .left_0()
                                        .w_full()
                                        .h(px(12.))
                                        .bg(linear_gradient(
                                            180.,
                                            linear_color_stop(light.opacity(glow * 0.8), 0.),
                                            linear_color_stop(light.opacity(0.), 1.),
                                        )),
                                );
                            }
                        }
                        if active {
                            tile = tile.child(
                                div()
                                    .absolute()
                                    .inset_0()
                                    .border_2()
                                    .border_color(rgb(0x72baff)),
                            );
                        }
                        if let Some(&fraction) = browser.displayed_progress.get(&work.id) {
                            tile = tile.child(gallery::progress_bar(fraction, cx));
                        }
                        line = line.child(
                            div()
                                .id(("tile", i))
                                .group("tile")
                                .size(px(side))
                                .flex_shrink_0()
                                .cursor_pointer()
                                .child(tile)
                                .on_mouse_down(MouseButton::Right, move |e, _, cx| {
                                    let _ = context.update(cx, |this, cx| {
                                        this.gallery.menu = Some((i, e.position));
                                        cx.notify()
                                    });
                                })
                                .on_click(move |e, window, cx| {
                                    let _ = view.update(cx, |this, cx| {
                                        this.select_tile(i, e.modifiers(), window, cx)
                                    });
                                }),
                        );
                    }
                    line
                })
                .collect()
        })
        // GPUI also measures one row before laying out the visible range.
        // Measure near the actual viewport to avoid fetching the first row
        // on every frame while browsing far down the feed.
        .with_width_from_item(Some(
            (-f32::from(self.scroll.0.borrow().base_handle.offset().y) / side).floor() as usize,
        ))
        .track_scroll(&self.scroll)
        .on_mouse_move({
            let track_pointer = self.preferences.parallax && self.preferences.parallax_mouse;
            move |_, window, _| {
                intelligence::runtime::interacting();
                if track_pointer {
                    window.refresh()
                }
            }
        })
        .flex_1()
        .w_full();
        let mut header = chrome::row().gap_2().px_3().pb_1().text_sm().flex_wrap();
        if !self.gallery.selection.is_empty() {
            let n = self.gallery.selection.len();
            header = header
                .child(
                    Button::new("selected")
                        .label(format!("Queue {n} selected"))
                        .on_click(cx.listener(|this, _, _, cx| this.queue_selected(cx))),
                )
                .child(
                    Button::new("copy-selected")
                        .icon(IconName::Copy)
                        .label(format!("Copy {n} selected"))
                        .tooltip("Copy original images, downloading any missing ones")
                        .loading(self.gallery.copy.is_some())
                        .on_click(cx.listener(|this, _, _, cx| this.copy_selected(cx))),
                );
            if !self.gallery.copy_status.is_empty() {
                header = header.child(chrome::caption(self.gallery.copy_status.clone(), cx));
            }
        }
        let mut main = div()
            .relative()
            .flex()
            .flex_col()
            .min_w_0()
            .flex_1()
            .child(self.search_bar(title, count, available, window, cx));
        if !self.gallery.selection.is_empty() {
            main = main.child(header);
        }
        if self.browser.feed.is_none() && self.spec.scope == Scope::Bookmarks {
            if let Some(status) = self.sync_status(cx) {
                main = main.child(status);
            }
        }
        if !self.notice.is_empty() {
            main = main.child(div().px_3().pb_2().text_sm().child(self.notice.clone()));
        }
        if let Some(profile) = &self.browser.profile {
            main = main.child(self.artist_header(profile, available, cx));
        }
        if count == 0 && self.browser.pending {
            main = main.child(chrome::caption("Loading artwork…", cx).px_3());
        }
        if count == 0 && !self.browser.pending && self.notice.is_empty() {
            let searching = !self.input.read(cx).value().trim().is_empty();
            let (title, hint) = if searching {
                (
                    "No matching artwork",
                    "Try a different tag or remove a filter.",
                )
            } else if self.browser.feed.is_some() {
                ("No artwork in this feed", "Try refreshing the feed.")
            } else if self.spec.scope == Scope::Extra {
                (
                    "No extra artwork",
                    "Local artwork without a bookmark appears here.",
                )
            } else {
                (
                    "No bookmarks yet",
                    "Choose Sync above to import them from Pixiv and Twitter.",
                )
            };
            main =
                main.child(
                    div()
                        .flex_1()
                        .flex()
                        .flex_col()
                        .items_center()
                        .justify_center()
                        .gap_2()
                        .child(
                            Icon::new(if searching {
                                IconName::Search
                            } else {
                                IconName::Folder
                            })
                            .size(px(28.))
                            .text_color(chrome::accent(cx)),
                        )
                        .child(div().font_weight(FontWeight::SEMIBOLD).child(title))
                        .child(chrome::caption(hint, cx))
                        .when(searching, |d| {
                            d.child(
                                Button::new("reset-query")
                                    .ghost()
                                    .small()
                                    .text_color(chrome::accent(cx))
                                    .label("Clear search")
                                    .on_click(cx.listener(|d, _, w, cx| {
                                        d.restore_query(String::new(), w, cx)
                                    })),
                            )
                        }),
                );
        } else {
            main = main.child(gallery);
        }

        if let Some(menu) = self.search_menu(available, window, cx) {
            main = main.child(menu);
        }
        if let Some((i, point)) = self.gallery.menu.filter(|(i, _)| *i < self.hits.len()) {
            let hit = &self.hits[i];
            let work = &self.library.catalog.documents[hit.row].work;
            let url = media::provider_of(work.id).web_url_of(Some(work), work.id);
            let page = hit.key.page;
            let mut menu = div()
                .absolute()
                .left(
                    (point.x - px(sidebar))
                        .max(px(0.))
                        .min(px(available - 160.)),
                )
                .top(
                    point
                        .y
                        .min(window.viewport_size().height - px(225.))
                        .max(px(0.)),
                )
                .p_2()
                .rounded_lg()
                .shadow_lg()
                .flex()
                .flex_col()
                .bg(cx.theme().background)
                .child(
                    Button::new("open-work")
                        .label("Open viewer")
                        .on_click(cx.listener(move |this, _, w, cx| {
                            this.gallery.menu = None;
                            this.view_at(i, w, cx)
                        })),
                )
                .child(
                    Button::new("open-post")
                        .label("Open post")
                        .on_click(move |_, _, cx| cx.open_url(&url)),
                );
            if let Some(user) = &work.user {
                let artist = user.id;
                menu = menu.child(Button::new("open-artist").label("View artist").on_click(
                    cx.listener(move |d, _, w, cx| d.open_feed(Feed::Artist(artist), w, cx)),
                ));
            }
            if let Some(path) = self
                .files(hit.key.id)
                .and_then(|files| files.get(&page))
                .cloned()
            {
                menu = menu.child(
                    Button::new("reveal-file")
                        .label("Show in folder")
                        .on_click(move |_, _, cx| cx.reveal_path(&path)),
                );
            } else {
                menu = menu.child(
                    Button::new("get-file")
                        .label("Download")
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.gallery.menu = None;
                            this.action(i, page, feeds::Action::Download, cx)
                        })),
                );
            }
            main = main
                .child(div().absolute().inset_0().on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|this, _, _, cx| {
                        this.gallery.menu = None;
                        cx.notify()
                    }),
                ))
                .child(menu);
        }
        if let Some(prompt) = self.update_prompt(cx) {
            main = main.child(prompt);
        }
        root.child(rail)
            .child(main)
            .when(self.editor.panel == Some(editor::Panel::Pixiv), |d| {
                d.child(self.pixiv_form(cx))
            })
    }
}
fn main() {
    env_logger::init();
    #[cfg(feature = "profiling")]
    {
        // Profiling builds expose an HTTP control server so an AI agent can
        // start/stop CPU captures and pull flamegraphs/reports with curl.
        if let Ok(port) =
            std::env::var("PIXIV_MANAGER_PROFILE_PORT").map(|p| p.parse().unwrap_or(0))
        {
            let out = std::path::PathBuf::from(
                std::env::var("PIXIV_MANAGER_PROFILE_DIR")
                    .unwrap_or_else(|_| "profiles/live".into()),
            );
            pixiv_manager::profiling::http::init(out);
            match pixiv_manager::profiling::http::spawn(port) {
                Ok(bound) => log::info!(
                    "profiling control server on http://127.0.0.1:{bound} \
                     (/profile/start /profile/stop /profile/flamegraph /metrics /report)"
                ),
                Err(e) => log::warn!("profiling control server failed to bind: {e}"),
            }
        }
    }

    gpui_kit::application()
        .with_assets(gpui_kit::assets::AllAssets)
        .run(|cx| {
            gpui_kit::init(cx);
            editor::bind_keys(cx);
            cx.on_window_closed(|cx, _| {
                if cx.windows().is_empty() {
                    cx.quit()
                }
            })
            .detach();
            gpui_kit::open_window(
                WindowOptions {
                    titlebar: Some(TitlebarOptions {
                        title: Some("Pixiv Manager".into()),
                        ..Default::default()
                    }),
                    ..Default::default()
                },
                cx,
                |window, cx| cx.new(|cx| Desktop::new(window, cx)),
            )
            .detach_and_log_err(cx);
        })
}
