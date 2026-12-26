use super::*;
use chrome::{accent, caption, row};
use gpui_kit::component::{
    input::NumberInput,
    menu::{DropdownMenu, PopupMenuItem},
    switch::Switch,
    Disableable,
};
use manage::Action;
use pixiv_manager::app::state::ParallaxMode;
use pixiv_manager::app::state::{BookmarkedDisplay, MemoryPreset, Settings};

// Build membership once per edit attempt, preserving gallery order and
// skipping permanent failures even when a concurrent writer forces a retry.
pub(super) fn queue_works(q: &mut io::library::DownloadQueue, ids: impl Iterator<Item = u64>) {
    let mut known: HashSet<_> = q.remaining.iter().chain(&q.failed).copied().collect();
    for id in ids {
        if known.insert(id) {
            q.remaining.push(id);
            q.total += 1;
        }
    }
}

pub(super) const SECTIONS: &[(&str,IconName,&str)] = &[
    ("Gallery", IconName::LayoutGrid,"appearance theme density parallax mouse scroll animations motion font typography text blur tiles badges thumbnails high resolution r18 artist date counts frame rate fps"),
    ("Viewer",IconName::Eye,"preload pages navigation transformations rotate twitter tools"),
    ("Accounts",IconName::Users,"pixiv twitter bilibili cookies login sign in sync likes query ids"),
    ("Downloads",IconName::Download,"queue priority directory concurrency artwork folder failed resume"),
    ("Indexing",IconName::Sparkles,"quality backend device cuda gpu cpu siglip haruka ccip pixai ensemble automatic keywords search palettes color references characters import export"),
    ("Models",IconName::Cpu,"installation packs haruka siglip onnx pixai ccip e5 runtime cuda device"),
    ("Storage",IconName::HardDrive,"cache memory budget recovery verify previews optimize"),
    ("Network",IconName::Globe,"proxy"),
    ("Advanced",IconName::Settings2,"updates version release github diagnostics profiling reset"),
];

pub(super) fn heading(text: &'static str, cx: &App) -> Div {
    div()
        .mt_4()
        .mb_1()
        .text_sm()
        .font_weight(FontWeight::SEMIBOLD)
        .text_color(accent(cx))
        .child(text)
}
pub(super) fn field(name: &'static str, help: &str, cx: &App) -> Div {
    row()
        .min_h(px(42.))
        .gap_2()
        .py_1()
        .border_b_1()
        .border_color(cx.theme().border.opacity(0.65))
        .child(
            div()
                .flex_1()
                .min_w_0()
                .child(name)
                .when(!help.is_empty(), |d| d.child(caption(help.to_owned(), cx))),
        )
}

use pixiv_manager::{
    app::state::GalleryTextStyle,
    intelligence::{Backend, Pack, Quality},
    io::library::DownloadQueue,
};

#[derive(Clone, Copy)]
pub(super) enum Numeric {
    Concurrent,
    Preload,
    Font,
    Cache,
}
impl Numeric {
    fn bounds(self) -> (u64, u64) {
        match self {
            Self::Concurrent => (1, 12),
            Self::Preload => (0, 8),
            Self::Font => (10, 22),
            Self::Cache => (0, 1_048_576),
        }
    }
    fn get(self, s: &Settings) -> u64 {
        match self {
            Self::Concurrent => s.download_concurrency as u64,
            Self::Preload => s.auto_preload as u64,
            Self::Font => s.gallery_font_size as u64,
            Self::Cache => s.image_cache_mib,
        }
    }
    fn set(self, s: &mut Settings, value: u64) {
        match self {
            Self::Concurrent => s.download_concurrency = value as usize,
            Self::Preload => s.auto_preload = value as u32,
            Self::Font => s.gallery_font_size = value as u32,
            Self::Cache => s.image_cache_mib = value,
        }
    }
    fn input(self, w: &mut Window, cx: &mut Context<Desktop>) -> Entity<InputState> {
        let (min, max) = self.bounds();
        let input = cx.new(|cx| {
            InputState::new(w, cx)
                .min(min as f64)
                .max(max as f64)
                .step(1.)
                .validate(|text, _| text.bytes().all(|b| b.is_ascii_digit()))
        });
        cx.subscribe_in(&input, w, move |d, input, event: &InputEvent, w, cx| {
            if !matches!(
                event,
                InputEvent::Change | InputEvent::Blur | InputEvent::PressEnter { .. }
            ) {
                return;
            }
            let value = input.read(cx).value().parse::<u64>().ok();
            let current = self.get(&d.preferences);
            if let Some(value) = value.filter(|v| (min..=max).contains(v)) {
                if value != current {
                    d.change("number", move |s| self.set(s, value), cx);
                }
            } else if !matches!(event, InputEvent::Change) {
                input.update(cx, |s, cx| s.set_value(current.to_string(), w, cx));
            }
        })
        .detach();
        input
    }
}

pub(super) struct Options {
    pub picking: Option<&'static str>,
    pub numbers: [Entity<InputState>; 4],
    pub editing_queue: Option<QueueEdit>,
    pub section: &'static str,
    pub find: Entity<InputState>,
    pub proxy: Entity<InputState>,
    pub users: Entity<InputState>,
    pub queue: DownloadQueue,
    pub offset: usize,
    pub confirm: bool,
    pub reset_confirm: bool,
    pub clear_queue: bool,
    pub diagnostics: String,
}
impl Options {
    pub fn new(window: &mut Window, cx: &mut Context<Desktop>) -> Self {
        let find = cx.new(|cx| InputState::new(window, cx).placeholder("Find a setting…"));
        cx.subscribe(&find, |_, _, _: &InputEvent, cx| cx.notify())
            .detach();
        Self {
            section: "Gallery",
            picking: None,
            editing_queue: None,
            numbers: [
                Numeric::Concurrent,
                Numeric::Preload,
                Numeric::Font,
                Numeric::Cache,
            ]
            .map(|field| field.input(window, cx)),
            find,
            proxy: cx
                .new(|cx| InputState::new(window, cx).placeholder("Proxy URL or empty to disable")),
            users: cx.new(|cx| {
                InputState::new(window, cx).placeholder("Bilibili UIDs separated by commas")
            }),
            queue: Default::default(),
            offset: 0,
            confirm: false,
            reset_confirm: false,
            clear_queue: false,
            diagnostics: String::new(),
        }
    }
}

#[derive(Clone, Copy, PartialEq)]
pub(super) enum QueueEdit {
    All,
    Up(u64),
    Down(u64),
    Cancel(u64),
    Retry,
    Clear,
    First(u64),
}
impl Desktop {
    pub(super) fn sync_options(&self, w: &mut Window, cx: &mut Context<Self>) {
        let s = &self.preferences;
        for field in [
            Numeric::Concurrent,
            Numeric::Preload,
            Numeric::Font,
            Numeric::Cache,
        ] {
            self.options.numbers[field as usize].update(cx, |input, cx| {
                input.set_value(field.get(s).to_string(), w, cx)
            });
        }
        let ids = s
            .bilibili_user_ids
            .iter()
            .map(u64::to_string)
            .collect::<Vec<_>>()
            .join(", ");
        self.options
            .users
            .update(cx, |input, cx| input.set_value(ids, w, cx));
    }
    pub(super) fn queue_edit(&mut self, edit: QueueEdit, cx: &mut Context<Self>) {
        if self.options.editing_queue.is_some() {
            return;
        }
        self.options.editing_queue = Some(edit);
        cx.notify();
        let data = self.local_inventory().clone();
        cx.spawn(async move |this, cx| {
            let result = cx
                .background_executor()
                .spawn(async move {
                    io::library::edit_queue(|q| match edit {
                        QueueEdit::All => {
                            queue_works(q, data.missing_bookmarks().map(|work| work.id))
                        }
                        QueueEdit::Up(id) => {
                            q.move_up(id);
                        }
                        QueueEdit::Down(id) => {
                            q.move_down(id);
                        }
                        QueueEdit::Cancel(id) => {
                            if q.remaining.contains(&id) {
                                q.mark_done(id);
                                q.total = q.total.saturating_sub(1);
                            }
                        }
                        QueueEdit::Clear => {
                            q.total = q.total.saturating_sub(q.remaining.len());
                            q.remaining.clear();
                        }
                        QueueEdit::First(id) => {
                            if let Some(index) = q.remaining.iter().position(|&i| i == id) {
                                q.remaining[..=index].rotate_right(1);
                            }
                        }
                        QueueEdit::Retry => {
                            q.remaining.append(&mut q.failed);
                        }
                    })
                })
                .await;
            let _ = this.update(cx, |this, cx| {
                this.options.editing_queue = None;
                match result {
                    Ok(q) => this.options.queue = q,
                    Err(e) => this.manager.status = e,
                }
                cx.notify()
            });
        })
        .detach()
    }
    fn choose(&mut self, key: &'static str, cx: &mut Context<Self>) {
        if self.options.picking.is_some() {
            return;
        }
        self.options.picking = Some(key);
        cx.notify();
        let changes = self.changes.clone();
        cx.spawn(async move |this, cx| {
            let result = cx
                .background_executor()
                .spawn(async move {
                    if let Err(e) = changes.flush() {
                        return Some(Err(e));
                    }
                    let picker = rfd::FileDialog::new();
                    let path = if key == "Gallery" {
                        picker.pick_folder()
                    } else {
                        picker.pick_file()
                    }?;
                    Some(io::config::update_config(move |s| match key {
                        "Gallery" => s.gallery_path = Some(path),
                        "Twitter" => {
                            s.twitter_cookie_path = Some(path.to_string_lossy().into_owned())
                        }
                        _ => s.bilibili_cookie_path = Some(path.to_string_lossy().into_owned()),
                    }))
                })
                .await;
            let _ = this.update(cx, |d, cx| {
                d.options.picking = None;
                match result {
                    Some(Ok(settings)) => {
                        // Picking credentials only invalidates account clients.
                        // It never needs to rescan the artwork directory.
                        let prefs = Arc::make_mut(&mut d.preferences);
                        match key {
                            "Gallery" => {
                                prefs.gallery_path = settings.gallery_path;
                                d.manage(Action::Reload, cx);
                            }
                            "Twitter" => prefs.twitter_cookie_path = settings.twitter_cookie_path,
                            _ => prefs.bilibili_cookie_path = settings.bilibili_cookie_path,
                        }
                        d.browser.client = Default::default();
                        d.discard_feeds();
                    }
                    Some(Err(e)) => d.manager.status = e,
                    None => {}
                }
                cx.notify();
            });
        })
        .detach()
    }
    fn job_button(&self, label: &'static str, action: Action, cx: &Context<Self>) -> Button {
        Button::new(label)
            .loading(self.manager.running == Some(action))
            .disabled(
                (self.manager.running.is_some() && self.manager.running != Some(action))
                    || (matches!(action, Action::Palettes | Action::ExportCharacters)
                        && !self.local_inventory().inventoried),
            )
            .small()
            .label(label)
            .on_click(cx.listener(move |d, _, _, cx| d.manage(action, cx)))
    }
    fn number_field(
        &self,
        label: &'static str,
        help: &str,
        field: Numeric,
        cx: &Context<Self>,
    ) -> Div {
        self::field(label, help, cx).child(
            div().w(px(116.)).child(
                NumberInput::new(&self.options.numbers[field as usize])
                    .small()
                    .accessibility_label(label),
            ),
        )
    }
    fn preference_menu<T: Copy + PartialEq + Send + 'static, const N: usize>(
        &self,
        button: Button,
        selected: T,
        choices: [(T, &'static str); N],
        set: fn(&mut Settings, T),
        cx: &Context<Self>,
    ) -> impl IntoElement {
        let title = choices
            .iter()
            .find(|(value, _)| *value == selected)
            .map_or("Custom", |(_, text)| *text);
        let view = cx.weak_entity();
        button
            .label(title)
            .dropdown_menu_with_anchor(Anchor::TopRight, move |mut menu, _, _| {
                for (value, label) in choices {
                    let view = view.clone();
                    menu = menu.item(
                        PopupMenuItem::new(label)
                            .checked(selected == value)
                            .on_click(move |_, w, cx| {
                                let _ = view.update(cx, |d, cx| {
                                    let theme = d.preferences.theme;
                                    d.change(label, move |s| set(s, value), cx);
                                    if theme != d.preferences.theme {
                                        d.apply_theme(w, cx);
                                    }
                                });
                            }),
                    );
                }
                menu
            })
    }
    pub(super) fn options_panel(&self, section: &str, cx: &Context<Self>) -> Div {
        let s = &self.preferences;
        let mut body = div().flex().flex_col().flex_shrink_0().text_sm();
        let group = |name| heading(name, cx);
        let line = |label, help: &str| field(label, help, cx);
        let actions = || row().flex_wrap().gap_2().py_1();
        let number = |label, help: &str, field| self.number_field(label, help, field, cx);
        macro_rules! choose {
            ($label:literal, $key:ident $(.$sub:ident)*, $choices:expr) => {
                line($label,"").child(self.preference_menu(
                    Button::new($label).small().ghost().dropdown_caret(true).accessibility_label($label),
                    s.$key$(.$sub)*, $choices, |s,value|s.$key$(.$sub)* = value,cx
                ))
            };
        }
        macro_rules! toggle {
            ($label:literal, $key:ident $(.$sub:ident)*, $help:literal) => {{
                line($label,$help).child(Switch::new($label).small().accessibility_label($label)
                    .color(accent(cx)).checked(s.$key$(.$sub)*)
                    .on_click(cx.listener(move|d,on:&bool,_,cx|{
                        let value=*on;
                        d.change($label,move|s|s.$key$(.$sub)* = value,cx)
                    })))
            }}
        }
        let job = |label, action| self.job_button(label, action, cx);
        match section {
            "Gallery" => {
                use GalleryTextStyle::*;
                body = body
                    .child(choose!(
                        "Theme",
                        theme,
                        [
                            (ThemePreference::System, "System"),
                            (ThemePreference::Light, "Light"),
                            (ThemePreference::Dark, "Dark")
                        ]
                    ))
                    .child(number("Tile font size", "10–22 px", Numeric::Font))
                    .child(choose!(
                        "Text contrast",
                        gallery_text_style,
                        [
                            (Default, "Adaptive"),
                            (Invert, "Inverted"),
                            (Background, "Dark strip")
                        ]
                    ))
                    .child(choose!(
                        "Bookmarks in feeds",
                        bookmarked_display,
                        [
                            (BookmarkedDisplay::Off, "Show"),
                            (BookmarkedDisplay::Dim, "Dim"),
                            (BookmarkedDisplay::Hide, "Hide")
                        ]
                    ))
                    .child(toggle!(
                        "High resolution thumbnails",
                        high_res_thumbnails,
                        ""
                    ))
                    .child(toggle!(
                        "Blur R-18 artwork",
                        blur_r18,
                        "Hover over a tile to reveal the image."
                    ))
                    .child(group("Motion"))
                    .child(toggle!("Parallax", parallax, ""))
                    .child(toggle!("Follow the pointer", parallax_mouse, ""))
                    .child(toggle!("Follow scrolling", parallax_scroll, ""))
                    .child(choose!(
                        "Scroll curve",
                        parallax_mode,
                        [
                            (ParallaxMode::Centered, "Centered"),
                            (ParallaxMode::Linear, "Linear")
                        ]
                    ))
                    .child(choose!(
                        "Frame rate",
                        fps_limit,
                        [
                            (0, "Uncapped"),
                            (30, "30 fps"),
                            (60, "60 fps"),
                            (120, "120 fps")
                        ]
                    ))
                    .child(group("Tile details"))
                    .child(toggle!("Title", tile_rows.title, ""))
                    .child(toggle!("Artist", tile_rows.author, ""))
                    .child(toggle!("Bookmarks and views", tile_rows.counts, ""))
                    .child(toggle!("Date, ID and dimensions", tile_rows.meta, ""))
                    .child(toggle!(
                        "Source, status and page badges",
                        tile_rows.badges,
                        ""
                    ));
            }
            "Viewer" => {
                body = body
                    .child(number("Preload pages", "0–8 pages ahead", Numeric::Preload))
                    .child(toggle!(
                        "Twitter image tools",
                        twitter_viewer_tools,
                        "Combine and rotate images in the viewer."
                    ));
            }
            "Accounts" => return self.accounts_settings(cx),
            "Downloads" => return self.downloads_settings(cx),
            "Indexing" => {
                body = body
                    .child(
                        line(
                            "Local index",
                            "Analyze downloaded pages for offline search.",
                        )
                        .child(job("Index library", Action::Index)),
                    )
                    .child(choose!(
                        "Index quality",
                        local_ai.quality,
                        [
                            (Quality::Fast, "Fast"),
                            (Quality::Balanced, "Balanced"),
                            (Quality::Original, "Original")
                        ]
                    ))
                    .child(choose!(
                        "Execution device",
                        local_ai.backend,
                        [
                            (Backend::Auto, "Automatic"),
                            (Backend::Cpu, "CPU"),
                            (Backend::Cuda, "CUDA"),
                            (Backend::DirectMl, "DirectML"),
                            (Backend::OpenVino, "OpenVINO"),
                            (Backend::MigraphX, "MIGraphX"),
                            (Backend::CoreMl, "Core ML")
                        ]
                    ))
                    .child(choose!(
                        "SigLIP image model",
                        local_ai.vision,
                        [
                            (None, "Off"),
                            (Some(Pack::Compact), "Compact"),
                            (Some(Pack::Base), "Base"),
                            (Some(Pack::Large), "Large")
                        ]
                    ))
                    .child(toggle!("Index after download", local_ai.automatic, ""))
                    .child(group("Search features"))
                    .child(toggle!("Run queries on CPU", local_ai.cpu_queries, ""))
                    .child(toggle!("Haruka tags", local_ai.tagging, ""))
                    .child(toggle!(
                        "PixAI ensemble",
                        local_ai.ensemble,
                        "Requires Haruka tags."
                    ))
                    .child(toggle!("CCIP character matching", local_ai.characters, ""))
                    .child(toggle!("Keyword vectors", local_ai.keywords, ""))
                    .child(group("Artwork data"))
                    .child(
                        line("Color palettes", "")
                            .child(job("Extract missing palettes", Action::Palettes)),
                    )
                    .child(
                        line("Character references", "").child(
                            actions()
                                .child(job("Replace from file…", Action::ImportCharacters))
                                .child(job("Export…", Action::ExportCharacters)),
                        ),
                    );
            }
            "Storage" => {
                body = body
                    .when(!self.migration.is_empty(), |d| {
                        d.child(caption(self.migration.clone(), cx))
                    })
                    .child(choose!(
                        "Memory usage",
                        memory_preset,
                        [(MemoryPreset::Low, "Low"), (MemoryPreset::High, "High")]
                    ))
                    .child(number("Image cache", "Disk budget in MiB", Numeric::Cache))
                    .child(
                        line("Library", "Check files or compact the saved library.").child(
                            actions()
                                .child(job("Verify", Action::Verify))
                                .child(job("Optimize", Action::Optimize)),
                        ),
                    )
                    .child(
                        line(
                            "Recovery",
                            "Restore verified copies and back up and reset malformed settings.",
                        )
                        .child(
                            Button::new("repair")
                                .loading(self.manager.running == Some(Action::Recover))
                                .small()
                                .label(if self.options.confirm {
                                    "Confirm recovery"
                                } else {
                                    "Recover…"
                                })
                                .on_click(cx.listener(|d, _, _, cx| {
                                    if d.options.confirm {
                                        d.manage(Action::Recover, cx)
                                    }
                                    d.options.confirm = !d.options.confirm;
                                    cx.notify()
                                })),
                        ),
                    );
            }
            "Network" => {
                body = body
                    .child(group("Proxy server"))
                    .child(caption(
                        "Enter a proxy URL or leave it blank to disable the proxy.",
                        cx,
                    ))
                    .child(
                        actions()
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .child(Input::new(&self.options.proxy)),
                            )
                            .child(
                                Button::new("proxy-apply")
                                    .small()
                                    .label(if s.proxy.is_some() {
                                        "Replace proxy"
                                    } else {
                                        "Apply proxy"
                                    })
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        let raw =
                                            this.options.proxy.read(cx).value().trim().to_owned();
                                        if !raw.is_empty() && reqwest::Proxy::all(&raw).is_err() {
                                            this.manager.status = "Invalid proxy URL".into();
                                            cx.notify();
                                            return;
                                        }
                                        let value = (!raw.is_empty()).then_some(raw);
                                        this.change("proxy", move |s| s.proxy = value.clone(), cx);
                                        this.browser.client = Default::default();
                                    })),
                            ),
                    );
            }
            "Advanced" => return self.advanced_settings(cx),
            _ => {}
        }
        body
    }

    fn accounts_settings(&self, cx: &Context<Self>) -> Div {
        let group = |name| heading(name, cx);
        let line = |label, help: &str| field(label, help, cx);
        let job = |label, action| self.job_button(label, action, cx);
        let s = &self.preferences;
        const READ_ALL: &str =
            "Sync imports new works. Read all checks the whole list, which can take a long time.";
        let actions = || row().flex_wrap().gap_2().py_1();
        let mut body = div().flex().flex_col().flex_shrink_0().text_sm();
        let cookie = |key: &'static str| {
            Button::new(key)
                .loading(self.options.picking == Some(key))
                .small()
                .label("Choose cookie file…")
                .on_click(cx.listener(move |d, _, _, cx| d.choose(key, cx)))
        };
        body =
            body.child(group("Pixiv"))
                .child(
                    line(
                        "Account",
                        if s.refresh_token.is_some() {
                            "Sign-in saved"
                        } else {
                            "Sign in to access online feeds."
                        },
                    )
                    .child(job("Sign in", Action::SignIn)),
                )
                .child(
                    line("Bookmarks", READ_ALL)
                        .child(job("Sync bookmarks", Action::SyncNew(false)))
                        .child(job("Read all bookmarks", Action::SyncAll(false))),
                )
                .child(group("Twitter / X"))
                .child(
                    line(
                        "Exported cookies",
                        if s.twitter_cookie_path.is_some() {
                            "File selected"
                        } else {
                            "Choose an exported cookie file to connect."
                        },
                    )
                    .child(cookie("Twitter")),
                )
                .child(
                    line("Likes", READ_ALL)
                        .child(job("Sync likes", Action::SyncNew(true)))
                        .child(job("Read all likes", Action::SyncAll(true))),
                )
                .child(
                    line("Query IDs", "Refresh if Twitter feeds stop loading.")
                        .child(job("Update query IDs", Action::Queries)),
                )
                .child(group("Bilibili"))
                .child(
                    line(
                        "Exported cookies",
                        if s.bilibili_cookie_path.is_some() {
                            "File selected"
                        } else {
                            "Choose an exported cookie file to connect."
                        },
                    )
                    .child(cookie("Bilibili")),
                )
                .child(line("Connection", "").child(job("Check session", Action::CheckBilibili)))
                .child(group("Bilibili users"))
                .child(
                    actions()
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .child(Input::new(&self.options.users)),
                        )
                        .child(Button::new("save-users").small().label("Apply").on_click(
                            cx.listener(|this, _, _, cx| {
                                let value = this.options.users.read(cx).value();
                                let ids = value
                                    .split(|c: char| c == ',' || c.is_whitespace())
                                    .filter(|t| !t.is_empty())
                                    .map(str::parse::<u64>)
                                    .collect::<Result<Vec<_>, _>>();
                                match ids {
                                    Ok(ids)
                                        if ids
                                            .iter()
                                            .all(|&id| id > 0 && media::native_id(id) == id) =>
                                    {
                                        this.change(
                                            "users",
                                            move |s| s.bilibili_user_ids = ids.clone(),
                                            cx,
                                        )
                                    }
                                    _ => {
                                        this.manager.status = "Enter numeric Bilibili UIDs".into();
                                        cx.notify()
                                    }
                                }
                            }),
                        )),
                );
        for (i, &id) in s.bilibili_user_ids.iter().enumerate() {
            body = body.child(
                chrome::choice(("uid", i), false, cx)
                    .child(Icon::new(IconName::User).size(px(15.)))
                    .child(format!("UID {id}"))
                    .child(div().flex_1())
                    .child(Icon::new(IconName::ChevronRight).size(px(15.)))
                    .on_click(cx.listener(move |d, _, w, cx| {
                        d.manager.open = false;
                        d.open_feed(Feed::Artist(media::bilibili_key(id)), w, cx)
                    })),
            );
        }

        body
    }

    fn downloads_settings(&self, cx: &Context<Self>) -> Div {
        let group = |name| heading(name, cx);
        let line = |label, help: &str| field(label, help, cx);
        let job = |label, action| self.job_button(label, action, cx);
        let s = &self.preferences;
        let actions = || row().flex_wrap().gap_2().py_1();
        let number = |label, help: &str, field| self.number_field(label, help, field, cx);
        let mut body = div().flex().flex_col().flex_shrink_0().text_sm();
        let q = &self.options.queue;
        let offset = self
            .options
            .offset
            .min(q.remaining.len().saturating_sub(1) / 10 * 10);
        body = body
            .child(
                line(
                    "Artwork folder",
                    &s.gallery_path.as_ref().map_or_else(
                        || "Default artwork folder".to_owned(),
                        |p| p.display().to_string(),
                    ),
                )
                .child(
                    Button::new("directory")
                        .loading(
                            self.options.picking == Some("Gallery")
                                || self.manager.running == Some(Action::Reload),
                        )
                        .small()
                        .label("Choose folder…")
                        .on_click(cx.listener(|d, _, _, cx| d.choose("Gallery", cx))),
                ),
            )
            .child(number(
                "Concurrent downloads",
                "1–12 simultaneous transfers",
                Numeric::Concurrent,
            ))
            .child(group("Queue"))
            .child(caption(
                format!(
                    "{} pending · {} completed · {} failed",
                    q.remaining.len(),
                    q.done().saturating_sub(q.failed.len()),
                    q.failed.len()
                ),
                cx,
            ));
        let mut controls = actions().child(
            Button::new("all")
                .small()
                .label("Queue missing bookmarks")
                .disabled(!self.local_inventory().inventoried)
                .loading(self.options.editing_queue == Some(QueueEdit::All))
                .on_click(cx.listener(|d, _, _, cx| d.queue_edit(QueueEdit::All, cx))),
        );
        if !q.remaining.is_empty() || self.manager.running == Some(Action::Resume) {
            controls = controls.child(job("Resume", Action::Resume).primary());
        }
        if !q.failed.is_empty() {
            controls = controls.child(
                Button::new("retry")
                    .small()
                    .ghost()
                    .label("Retry failed")
                    .loading(self.options.editing_queue == Some(QueueEdit::Retry))
                    .on_click(cx.listener(|d, _, _, cx| d.queue_edit(QueueEdit::Retry, cx))),
            );
        }
        if !q.remaining.is_empty() {
            controls = controls.child(div().flex_1()).child(
                Button::new("clear-queue")
                    .small()
                    .ghost()
                    .icon(IconName::Trash)
                    .tooltip("Cancel all pending downloads")
                    .loading(self.options.editing_queue == Some(QueueEdit::Clear))
                    .when(self.options.clear_queue, |b| {
                        b.label("Confirm cancel pending")
                    })
                    .on_click(cx.listener(|d, _, _, cx| {
                        if d.options.clear_queue {
                            d.queue_edit(QueueEdit::Clear, cx);
                        }
                        d.options.clear_queue = !d.options.clear_queue;
                        cx.notify()
                    })),
            );
        }
        body = body.child(controls);
        let progress = self.browser.transfers.snapshot();
        for (i, &id) in q.remaining.iter().enumerate().skip(offset).take(10) {
            let view = cx.weak_entity();
            let last = i + 1 == q.remaining.len();
            let menu = Button::new(("queue-actions", i))
                .small()
                .ghost()
                .icon(IconName::Ellipsis)
                .tooltip("Priority and removal")
                .dropdown_menu_with_anchor(Anchor::TopRight, move |mut menu, _, _| {
                    for (label, edit, disabled) in [
                        ("Move to front", QueueEdit::First(id), i == 0),
                        ("Move up", QueueEdit::Up(id), i == 0),
                        ("Move down", QueueEdit::Down(id), last),
                        ("Remove", QueueEdit::Cancel(id), false),
                    ] {
                        let view = view.clone();
                        menu = menu.item(PopupMenuItem::new(label).disabled(disabled).on_click(
                            move |_, _, cx| {
                                let _ = view.update(cx, |d, cx| d.queue_edit(edit, cx));
                            },
                        ));
                    }
                    menu
                });
            body = body.child(
                row()
                    .gap_2()
                    .h(px(36.))
                    .border_b_1()
                    .border_color(cx.theme().border)
                    .child(caption((i + 1).to_string(), cx).w(px(30.)))
                    .child(
                        Icon::default()
                            .data(media::provider_of(id).gallery_icon())
                            .size(px(15.)),
                    )
                    .child(format!(
                        "{}  #{}",
                        media::provider_of(id).label(),
                        media::native_id(id)
                    ))
                    .child(div().flex_1())
                    .when_some(progress.get(&id), |d, f| {
                        d.child(caption(format!("{:.0}%", f * 100.), cx))
                    })
                    .child(menu),
            );
        }
        if q.remaining.len() > 10 {
            let mut pages = row().gap_2().justify_end().child(caption(
                format!(
                    "{}–{} of {}",
                    offset + 1,
                    (offset + 10).min(q.remaining.len()),
                    q.remaining.len()
                ),
                cx,
            ));
            for (label, icon, start) in [
                ("Previous", IconName::ChevronLeft, offset.saturating_sub(10)),
                ("Next", IconName::ChevronRight, offset + 10),
            ] {
                pages = pages.child(
                    Button::new(label)
                        .ghost()
                        .small()
                        .icon(icon)
                        .tooltip(label)
                        .disabled(start == offset || start >= q.remaining.len())
                        .on_click(cx.listener(move |d, _, _, cx| {
                            d.options.offset = start;
                            cx.notify()
                        })),
                );
            }
            body = body.child(pages);
        }

        body
    }

    fn advanced_settings(&self, cx: &Context<Self>) -> Div {
        let group = |name| heading(name, cx);
        let line = |label, help: &str| field(label, help, cx);
        let job = |label, action| self.job_button(label, action, cx);

        let body = div().flex().flex_col().flex_shrink_0().text_sm();
        body.child(group("Updates"))
            .child(self.update_settings(cx))
            .child(group("Diagnostics"))
            .child(
                row()
                    .gap_2()
                    .child(div().flex_1().min_w_0().child(caption(
                        self.options.diagnostics.replace(" · ", "   ·   "),
                        cx,
                    )))
                    .child(
                        job("Refresh", Action::Inspect)
                            .ghost()
                            .icon(IconName::RefreshCw),
                    ),
            )
            .child(group("Restore defaults"))
            .child(self.reset_controls(cx))
            .child(
                line("Gallery", "Layout, motion and appearance").child(
                    Button::new("reset-gallery")
                        .small()
                        .ghost()
                        .icon(IconName::RotateCcw)
                        .label("Reset")
                        .on_click(cx.listener(|this, _, w, cx| {
                            this.grid = 200;
                            this.change(
                                "gallery-reset",
                                |s| {
                                    use pixiv_manager::app::state::SettingsKey::*;
                                    for k in [
                                        GridSize,
                                        GalleryFontSize,
                                        GalleryTextStyle,
                                        TileRows,
                                        Parallax,
                                        ParallaxMouse,
                                        ParallaxScroll,
                                        BookmarkedDisplay,
                                        BlurR18,
                                        ThumbnailHighRes,
                                        FpsLimit,
                                    ] {
                                        s.reset(k);
                                    }
                                },
                                cx,
                            );
                            this.sync_options(w, cx);
                        })),
                ),
            )
    }
}
