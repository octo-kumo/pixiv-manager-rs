//! Only apply changed fields to the latest config. In particular, a delayed
//! gallery edit must leave refreshed account credentials intact.
use super::*;
use gpui_kit::component::menu::{DropdownMenu, PopupMenuItem};
use pixiv_manager::app::state::Settings;

type Edit = Box<dyn Fn(&mut Settings) + Send>;
#[derive(Default, Clone)]
pub(super) struct Changes {
    edits: Arc<Mutex<Vec<Edit>>>,
    generation: Arc<AtomicU64>,
}

impl Changes {
    pub fn flush(&self) -> Result<(), String> {
        let mut queue = self
            .edits
            .lock()
            .map_err(|_| "Settings writer unavailable")?;
        if queue.is_empty() {
            return Ok(());
        }
        io::config::update_config(|latest| {
            for edit in queue.iter() {
                edit(latest)
            }
        })?;
        queue.clear();
        Ok(())
    }
}

impl Desktop {
    pub(super) fn change(
        &mut self,
        _key: &'static str,
        edit: impl Fn(&mut Settings) + Send + 'static,
        cx: &mut Context<Self>,
    ) {
        let old_limit = self.preferences.image_cache_mib;
        let proxy = self.preferences.proxy.clone();
        edit(Arc::make_mut(&mut self.preferences));
        if old_limit != self.preferences.image_cache_mib || proxy != self.preferences.proxy {
            self.gallery.network = Default::default();
        }
        self.discard_feeds();
        let changes = self.changes.clone();
        changes.edits.lock().unwrap().push(Box::new(edit));
        let generation = changes.generation.fetch_add(1, Ordering::Relaxed) + 1;
        cx.notify();
        cx.spawn(async move |this, cx| {
            cx.background_executor()
                .timer(std::time::Duration::from_millis(250))
                .await;
            if changes.generation.load(Ordering::Relaxed) != generation {
                return;
            }
            let result = cx
                .background_executor()
                .spawn(async move { changes.flush() })
                .await;
            if let Err(error) = result {
                let _ = this.update(cx, |this, cx| {
                    this.notice = error.clone();
                    this.manager.status = error;
                    cx.notify();
                });
            }
        })
        .detach();
    }

    pub(super) fn reset_controls(&self, cx: &Context<Self>) -> Div {
        use pixiv_manager::app::state::SettingsKey::*;
        let changed: Vec<_> = [
            (Theme, "Theme"),
            (GridSize, "Grid size"),
            (GalleryFontSize, "Font"),
            (GalleryTextStyle, "Tile text"),
            (AutoPreload, "Preload"),
            (DownloadConcurrency, "Concurrency"),
            (GalleryPath, "Artwork path"),
            (Proxy, "Proxy"),
            (Parallax, "Parallax"),
            (ParallaxMouse, "Mouse"),
            (ParallaxScroll, "Scroll"),
            (TileRows, "Rows"),
            (BookmarkedDisplay, "Bookmarks"),
            (BlurR18, "R-18"),
            (MemoryPreset, "Memory"),
            (FpsLimit, "Frame rate"),
            (ThumbnailHighRes, "High resolution"),
            (TwitterViewerTools, "Twitter tools"),
            (TwitterCookies, "Twitter file"),
            (BilibiliCookies, "Bilibili file"),
            (BilibiliUsers, "Bilibili users"),
        ]
        .into_iter()
        .filter(|(key, _)| !self.preferences.is_default(*key))
        .collect();
        let view = cx.weak_entity();
        let mut rows = div();
        if !changed.is_empty() {
            rows = rows.child(
                options::field(
                    "Individual setting",
                    "Select a changed preference to restore.",
                    cx,
                )
                .child(
                    Button::new("reset-one")
                        .small()
                        .ghost()
                        .label("Choose setting")
                        .dropdown_caret(true)
                        .dropdown_menu_with_anchor(Anchor::TopRight, move |mut menu, _, _| {
                            for &(key, name) in &changed {
                                let view = view.clone();
                                menu = menu.item(PopupMenuItem::new(name).on_click(
                                    move |_, w, cx| {
                                        let _ = view.update(cx, |d, cx| d.reset(Some(key), w, cx));
                                    },
                                ));
                            }
                            menu
                        }),
                ),
            );
        }
        rows.child(
            options::field("All preferences", "Keeps the Pixiv sign-in token.", cx).child(
                Button::new("reset-all")
                    .small()
                    .ghost()
                    .icon(IconName::RotateCcw)
                    .label(if self.options.reset_confirm {
                        "Confirm reset"
                    } else {
                        "Reset all"
                    })
                    .on_click(cx.listener(|d, _, w, cx| {
                        if d.options.reset_confirm {
                            d.reset(None, w, cx);
                        }
                        d.options.reset_confirm = !d.options.reset_confirm;
                        cx.notify();
                    })),
            ),
        )
    }

    fn reset(
        &mut self,
        key: Option<pixiv_manager::app::state::SettingsKey>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.change(
            "reset",
            move |s| match key {
                Some(k) => s.reset(k),
                None => s.reset_all(),
            },
            cx,
        );
        self.grid = self.preferences.grid_size;
        self.sync_options(window, cx);
        self.browser.client = Default::default();
        if self.preferences.theme == ThemePreference::System {
            Theme::sync_system_appearance(Some(window), cx)
        }
        if self.preferences.bilibili_user_ids.is_empty() {
            self.options
                .users
                .update(cx, |s, cx| s.set_value("", window, cx));
        }
        if key.is_none() || key == Some(pixiv_manager::app::state::SettingsKey::GalleryPath) {
            self.manage(manage::Action::Reload, cx);
        }
    }
}
