//! The artwork owns a fixed viewport. Only the two sidebar panes scroll.
use super::*;
use chrome::{accent, caption, row};
use gpui_kit::component::{
    avatar::Avatar,
    input::NumberInput,
    menu::{DropdownMenu, PopupMenuItem},
    tooltip::Tooltip,
    Disableable,
};
use pixivj_rs::model::Author;

// The bundled Lucide set has no filled heart. Same outline, filled.
const HEART_FILL: &[u8] = br#"<svg xmlns="http://www.w3.org/2000/svg" width="24" height="24" viewBox="0 0 24 24" fill="black" stroke="black" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><path d="M2 9.5a5.5 5.5 0 0 1 9.591-3.676.56.56 0 0 0 .818 0A5.49 5.49 0 0 1 22 9.5c0 2.290-1.5 4-3 5.5l-5.492 5.313a2 2 0 0 1-3 .019L5 15c-1.5-1.5-3-3.2-3-5.5"/></svg>"#;

pub(super) fn glass(cx: &App) -> Div {
    row()
        .gap(px(2.))
        .p(px(3.))
        .rounded_lg()
        .shadow_md()
        .bg(cx.theme().background.opacity(0.88))
        .text_color(cx.theme().foreground)
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
}

fn tool(id: &'static str, icon: IconName, label: &'static str) -> Button {
    Button::new(id)
        .small()
        .ghost()
        .icon(icon)
        .tooltip(label)
        .accessibility_label(label)
}

pub(super) fn plain_caption(raw: &str) -> String {
    let mut inside = false;
    raw.replace("<br />", "\n")
        .replace("<br/>", "\n")
        .replace("<br>", "\n")
        .chars()
        .filter(|c| match c {
            '<' => {
                inside = true;
                false
            }
            '>' => {
                inside = false;
                false
            }
            _ => !inside,
        })
        .collect::<String>()
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&#39;", "'")
        .replace("&amp;", "&")
}

fn portrait(user: &Author) -> Option<&String> {
    user.profile_image_urls.as_ref()?.medium.as_ref()
}

#[derive(Clone, Copy)]
pub(super) enum TagTarget {
    Here,
    Library(Scope),
    Pixiv,
    Copy,
}

impl Desktop {
    pub(super) fn search_tag(
        &mut self,
        tag: pixivj_rs::model::Tag,
        target: TagTarget,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match target {
            TagTarget::Copy => return cx.write_to_clipboard(ClipboardItem::new_string(tag.name)),
            TagTarget::Pixiv => return self.pixiv_tag(tag, w, cx),
            TagTarget::Library(scope) => {
                self.offline();
                self.spec.scope = scope;
            }
            TagTarget::Here => {}
        }
        self.viewer = None;
        self.glide = None;
        self.scroll = UniformListScrollHandle::new();
        self.restore_query(format!("#{}", tag.name.replace(' ', "_")), w, cx);
    }

    pub(super) fn viewer_assets(&mut self, i: usize, cx: &mut Context<Self>) {
        let work = &self.library.catalog.documents[self.hits[i].row].work;
        let id = work.id;
        let mut urls = HashSet::new();
        urls.extend(work.user.as_ref().and_then(portrait).cloned());
        if let Some((_, comments)) = &self.comments {
            for c in comments {
                urls.extend(c.user.as_ref().and_then(portrait).cloned());
                urls.extend(c.stamp.as_ref().and_then(|s| s.stamp_url.clone()));
            }
        }
        if urls.is_empty() {
            return;
        }
        let online = self.browser.feed.is_some();
        let settings = self.preferences.clone();
        let client = self.gallery.network.clone();
        cx.spawn(async move |this, cx| {
            let assets = cx
                .background_executor()
                .spawn(async move {
                    let root = AppPaths::discover().image_cache_dir();
                    if online {
                        let requests = urls.iter().map(|url| (id, url.clone())).collect();
                        feeds::runtime().block_on(async {
                            let mut worker = client.lock().await.image_worker(&settings);
                            worker.previews(&settings, requests, HashSet::new).await;
                        });
                    }
                    urls.into_iter()
                        .filter_map(|url| {
                            let path =
                                root.join(pixiv_manager::image::cache::ImageCache::cache_key(&url));
                            path.is_file().then_some((url, path))
                        })
                        .collect()
                })
                .await;
            let _ = this.update(cx, |d, cx| {
                if d.viewer.is_some_and(|(i, _)| d.hits[i].key.id == id) {
                    d.browser.assets = assets;
                    cx.notify();
                }
            });
        })
        .detach()
    }
    fn avatar(&self, user: &Author) -> Avatar {
        Avatar::new()
            .name(user.name.clone())
            .with_size(px(22.))
            .when_some(
                portrait(user).and_then(|u| self.browser.assets.get(u)),
                |a, p| a.src(p.clone()),
            )
    }
    fn selector(
        &self,
        i: usize,
        pages: &[usize],
        page: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Div {
        let pos = pages.iter().position(|p| *p == page).unwrap_or_default();
        let current = (pos + 1).to_string();
        if !self.jump.read(cx).focus_handle(cx).is_focused(window)
            && self.jump.read(cx).value() != current
        {
            self.jump
                .update(cx, |input, cx| input.set_value(current.clone(), window, cx));
        }
        let arrow = |id, icon, tip, target: Option<usize>| {
            tool(id, icon, tip)
                .disabled(target.is_none())
                .on_click(cx.listener(move |d, _, w, cx| {
                    if let Some(p) = target {
                        d.change_page(i, p, cx);
                    }
                    d.focus.focus(w, cx);
                }))
        };
        row()
            .absolute()
            .top(px(8.))
            .left_0()
            .right_0()
            .justify_center()
            .child(
                glass(cx)
                    .gap_1()
                    .text_xs()
                    .child(arrow(
                        "previous-page",
                        IconName::ChevronLeft,
                        "Previous page (←)",
                        pos.checked_sub(1).map(|n| pages[n]),
                    ))
                    .child(
                        div()
                            .w(px(24. + 8. * pages.len().to_string().len().max(2) as f32))
                            .child(
                                NumberInput::new(&self.jump)
                                    .small()
                                    .stepper(false)
                                    .placeholder(current)
                                    .accessibility_label("Jump to page"),
                            ),
                    )
                    .child(format!("/ {}", pages.len()))
                    .child(arrow(
                        "next-page",
                        IconName::ChevronRight,
                        "Next page (→)",
                        pages.get(pos + 1).copied(),
                    )),
            )
    }

    pub(super) fn viewer(
        &mut self,
        i: usize,
        page: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Div {
        let (width, height, side) = self.viewport(window);
        let hit = &self.hits[i];
        let key = PageKey {
            id: hit.key.id,
            page,
        };
        let pages = self.page_list(i);
        let local = self
            .files(key.id)
            .and_then(|files| files.get(&page))
            .cloned();
        let source = self
            .transform
            .rendered
            .clone()
            .map(ImageSource::from)
            // A page downloaded while open (e.g. by liking it) keeps showing
            // the decoded original instead of reloading the new file.
            .or_else(|| self.browser.image.clone().map(ImageSource::from))
            .or_else(|| local.map(ImageSource::from));
        let decoded = match source.as_ref() {
            Some(ImageSource::Resource(resource)) => self
                .pages
                .update(cx, |cache, cx| cache.load(resource, window, cx))
                .and_then(Result::ok),
            Some(ImageSource::Render(image)) => Some(image.clone()),
            Some(ImageSource::Image(image)) => image.clone().use_render_image(window, cx),
            _ => None,
        };
        self.image_size = decoded.map(|img| {
            let size = img.size(0);
            (size.width.0.max(1) as f32, size.height.0.max(1) as f32)
        });
        self.bound_pan(window);
        let mut canvas = div()
            .id("art")
            .relative()
            .overflow_hidden()
            .w(px(width))
            .h(px(height))
            .flex_shrink_0()
            .flex()
            .items_center()
            .justify_center()
            .text_color(rgb(0xffffff))
            .on_scroll(cx.listener(|d, e: &ScrollEvent, w, cx| {
                let dy = f32::from(e.delta.pixel_delta(px(32.)).y);
                d.zoom_by((dy * 0.0024).clamp(-0.55, 0.55).exp(), Some(e.position), w);
                cx.stop_propagation();
                cx.notify()
            }))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|d, e: &MouseDownEvent, w, cx| {
                    if e.click_count == 2 {
                        d.zoom_by(if d.zoom > 1. { 0. } else { 2. }, Some(e.position), w);
                        cx.notify()
                    } else if d.zoom > 1. {
                        d.drag = Some(navigation::Drag::Canvas(e.position));
                    }
                }),
            )
            .on_mouse_up(MouseButton::Left, cx.listener(|d, _, _, _| d.drag = None))
            .on_mouse_up_out(MouseButton::Left, cx.listener(|d, _, _, _| d.drag = None))
            .on_mouse_move(cx.listener(|d, e, w, cx| d.drag_image(e, w, cx)));
        if let Some(source) = source {
            // Give the image definite bounds on both axes. Intrinsic image
            // dimensions must never participate in flex sizing of the window.
            canvas = canvas.child(
                img(source.clone())
                    .image_cache(&self.pages)
                    .absolute()
                    .left(px(width * (1. - self.zoom) / 2.) + self.pan.x)
                    .top(px(height * (1. - self.zoom) / 2.) + self.pan.y)
                    .w(px(width * self.zoom))
                    .h(px(height * self.zoom))
                    .object_fit(ObjectFit::Contain)
                    .with_fallback(|| {
                        div()
                            .child("Could not decode this image")
                            .into_any_element()
                    }),
            );
            if self.zoom > 1. && self.image_size.is_some() {
                canvas = canvas.child(self.minimap(source, window, cx));
            }
            if media::is_twitter(key.id) && self.preferences.twitter_viewer_tools {
                canvas = canvas.child(
                    self.transform_controls(key, pages.len(), cx)
                        .absolute()
                        .right(px(10.))
                        .bottom(px(34.)),
                );
            }
        } else {
            canvas = canvas.child(div().p_3().text_sm().child(self.browser.message.clone()));
        }
        if pages.len() > 1 {
            canvas = canvas.child(self.selector(i, &pages, page, window, cx));
        }
        if !self.inspector {
            canvas = canvas.child(
                glass(cx)
                    .absolute()
                    .right_2()
                    .top_2()
                    .child(Self::inspector_toggle(cx))
                    .child(Self::close_button(cx)),
            );
        }
        if let Some(colors) = self.library.catalog.palettes.get(&key.id) {
            let mut swatches = row()
                .gap(px(2.))
                .rounded_md()
                .p(px(3.))
                .bg(rgba(0x111317aa))
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation());
            for (n, &[r, g, b]) in colors.iter().take(5).enumerate() {
                let value = u32::from_be_bytes([0, r, g, b]);
                swatches = swatches.child(
                    div()
                        .id(("color", n))
                        .size(px(16.))
                        .rounded_sm()
                        .cursor_pointer()
                        .bg(rgb(value))
                        .tooltip(move |w, cx| {
                            Tooltip::new(format!("Copy #{value:06X}")).build(w, cx)
                        })
                        .on_click(move |_, _, cx| {
                            cx.write_to_clipboard(ClipboardItem::new_string(format!(
                                "#{value:06X}"
                            )))
                        }),
                );
            }
            if self.zoom == 1. || width > 460. {
                canvas = canvas.child(
                    row()
                        .absolute()
                        .bottom_2()
                        .left_0()
                        .right_0()
                        .justify_center()
                        .child(swatches),
                );
            }
        }
        if let Some(&fraction) = self.browser.displayed_progress.get(&key.id) {
            canvas = canvas.child(gallery::progress_bar(fraction, cx));
        }
        div()
            .size_full()
            .flex()
            .child(canvas.bg(rgb(0x0d0f13)))
            .when(self.inspector, |d| {
                d.child(self.details(i, key, side, height, cx))
            })
    }

    fn close_button(cx: &Context<Self>) -> Button {
        tool("close", IconName::X, "Close (Esc)").on_click(cx.listener(|d, _, _, cx| {
            d.viewer = None;
            cx.notify()
        }))
    }
    fn inspector_toggle(cx: &Context<Self>) -> Button {
        tool("inspector", IconName::PanelRight, "Toggle details (I)").on_click(cx.listener(
            |d, _, _, cx| {
                d.inspector = !d.inspector;
                cx.notify()
            },
        ))
    }

    fn details(
        &self,
        i: usize,
        key: PageKey,
        side: f32,
        height: f32,
        cx: &mut Context<Self>,
    ) -> Div {
        let hit = &self.hits[i];
        let work = &self.library.catalog.documents[hit.row].work;
        let id = key.id;
        let provider = media::provider_of(id);
        let pixiv = media::is_pixiv(id);
        let url = provider.web_url_of(Some(work), id);
        let copy = url.clone();
        let files = self.files(id);
        let path = files.and_then(|f| f.get(&key.page)).cloned();
        let path_available = path.is_some();
        let marked = self
            .browser
            .marks
            .get(&id)
            .copied()
            .unwrap_or(work.bookmarked());
        let busy = self.browser.mutations.contains(&id);
        let mut info = div()
            .id(("details", i))
            .overflow_y_scroll()
            .max_h(px(height * 0.57))
            .flex_shrink_0()
            .p_3()
            .text_sm();
        if let Some(title) = work.title.as_ref().filter(|t| !t.is_empty()) {
            info = info.child(
                div()
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_base()
                    .mb_1()
                    .child(title.clone()),
            );
        }
        if let Some(user) = &work.user {
            let artist = user.id;
            let mut author = row().gap_1().child(self.avatar(user)).child(
                div()
                    .id("artist")
                    .flex_1()
                    .min_w_0()
                    .text_color(accent(cx))
                    .cursor_pointer()
                    .child(div().text_ellipsis().child(user.name.clone()))
                    .when_some(user.account.as_ref().filter(|a| !a.is_empty()), |d, a| {
                        d.child(caption(format!("@{a}"), cx).text_ellipsis())
                    })
                    .on_click(
                        cx.listener(move |d, _, w, cx| d.open_feed(Feed::Artist(artist), w, cx)),
                    ),
            );
            if pixiv {
                let following = self
                    .browser
                    .follows
                    .get(&artist)
                    .copied()
                    .unwrap_or(user.followed());
                author = author.child(
                    Button::new("follow")
                        .small()
                        .outline()
                        .selected(following)
                        .disabled(busy)
                        .label(if following { "Following" } else { "Follow" })
                        .tooltip(if following {
                            "Unfollow artist"
                        } else {
                            "Follow artist"
                        })
                        .on_click(cx.listener(move |d, _, _, cx| {
                            d.action(i, key.page, feeds::Action::Follow(artist, !following), cx)
                        })),
                );
            }
            info = info.child(author);
        }
        info = info.child(
            row()
                .gap_2()
                .mt_1()
                .text_xs()
                .child(
                    div()
                        .id("web")
                        .cursor_pointer()
                        .text_color(accent(cx))
                        .child(format!("#{}", media::native_id(id)))
                        .on_click(move |_, _, cx| cx.open_url(&url)),
                )
                .when_some(work.create_date, |d, date| {
                    d.child(caption(date.format("%Y-%m-%d %H:%M UTC").to_string(), cx))
                }),
        );
        let downloading = self.browser.busy(id);
        let mut actions = row()
            .flex_wrap()
            .gap_1()
            .my_2()
            .child(
                Button::new("bookmark")
                    .small()
                    .selected(marked)
                    .disabled(busy || downloading)
                    .icon(match (pixiv, marked) {
                        (true, true) => IconName::StarFill.into(),
                        (true, false) => Icon::new(IconName::Star),
                        (false, true) => Icon::default().data(HEART_FILL),
                        (false, false) => Icon::new(IconName::Heart),
                    })
                    .label(
                        work.total_bookmarks
                            .map(|n| n.to_string())
                            .unwrap_or_else(|| if pixiv { "Save" } else { "Like" }.into()),
                    )
                    .tooltip(match (pixiv, marked) {
                        (true, false) => "Bookmark and download",
                        (true, true) => "Remove bookmark",
                        (false, false) => "Like and download",
                        (false, true) => "Unlike",
                    })
                    .on_click(cx.listener(move |d, _, _, cx| {
                        d.action(i, key.page, feeds::Action::Bookmark(!marked), cx)
                    })),
            )
            .child(
                tool(
                    "download",
                    if path.is_some() {
                        IconName::Check
                    } else {
                        IconName::Download
                    },
                    if path.is_some() {
                        "Downloaded"
                    } else {
                        "Download artwork"
                    },
                )
                .disabled(path.is_some() || busy)
                .loading(downloading)
                .on_click(cx.listener(move |d, _, _, cx| {
                    d.action(i, key.page, feeds::Action::Download, cx)
                })),
            )
            .child(
                tool("copy", IconName::Copy, provider.copy_url_tip()).on_click(move |_, _, cx| {
                    cx.write_to_clipboard(ClipboardItem::new_string(copy.clone()))
                }),
            )
            .child(
                tool("folder", IconName::FolderOpen, "Show in folder")
                    .disabled(path.is_none())
                    .on_click(move |_, _, cx| {
                        if let Some(path) = &path {
                            cx.reveal_path(path)
                        }
                    }),
            )
            .child(div().flex_1());
        actions = actions.child(
            tool(
                "intelligence",
                IconName::Sparkles,
                "Intelligence and corrections",
            )
            .selected(self.intelligence_open)
            .on_click(cx.listener(|d, _, _, cx| {
                d.intelligence_open = !d.intelligence_open;
                cx.notify()
            })),
        );
        if !media::is_twitter(id) && (path_available || self.browser.image.is_some()) {
            actions = actions.child(self.transform_controls(key, 1, cx));
        }
        info = info.child(actions);
        let mut meta = vec![];
        if let Some((w, h)) = self.image_size {
            meta.push(format!("{w:.0} × {h:.0} px"));
        } else if let (Some(w), Some(h)) = (work.width, work.height) {
            meta.push(format!("{w} × {h} px"));
        }
        if let Some(n) = work.total_view {
            meta.push(format!("{n} views"));
        }
        if work.is_r18() {
            meta.push("R-18".into());
        }
        if work.is_ai() {
            meta.push("AI".into());
        }
        if !meta.is_empty() {
            info = info.child(caption(meta.join("  ·  "), cx));
        }
        if let Some(series) = work.series.as_ref().and_then(|s| s.title.clone()) {
            info = info.child(caption(series, cx));
        }
        if let Some(text) = work
            .caption
            .as_ref()
            .filter(|t| !t.is_empty() && work.title.as_ref() != Some(t))
        {
            let text = if pixiv {
                plain_caption(text)
            } else {
                text.clone()
            };
            if !text.trim().is_empty() {
                info = info.child(div().mt_1().text_xs().child(text));
            }
        }
        if !work.tags.is_empty() {
            let mut tags = div().mt_2().flex().flex_wrap().gap_1();
            for (n, t) in work.tags.iter().enumerate() {
                let tag = t.clone();
                let view = cx.weak_entity();
                let tip = tag
                    .translated_name
                    .clone()
                    .unwrap_or_else(|| "Choose where to search".into());
                tags = tags.child(
                    Button::new(("tag", n))
                        .small()
                        .outline()
                        .rounded_full()
                        .label(tag.name.clone())
                        .tooltip(tip)
                        .dropdown_menu_with_anchor(Anchor::TopRight, move |mut menu, w, cx| {
                            for (label, target) in [
                                ("Search here", TagTarget::Here),
                                ("Bookmarks", TagTarget::Library(Scope::Bookmarks)),
                                ("Extra", TagTarget::Library(Scope::Extra)),
                                ("Pixiv search…", TagTarget::Pixiv),
                                ("Copy tag", TagTarget::Copy),
                            ] {
                                let tag = tag.clone();
                                let view = view.clone();
                                menu = menu.item(PopupMenuItem::new(label).on_click(
                                    move |_, w, cx| {
                                        let _ = view.update(cx, |d, cx| {
                                            d.search_tag(tag.clone(), target, w, cx)
                                        });
                                    },
                                ));
                            }
                            let tag = tag.clone();
                            let view = view.clone();
                            menu.submenu("Filter another feed", w, cx, move |mut menu, _, _| {
                                for feed in [
                                    Feed::Recommended,
                                    Feed::Following,
                                    Feed::Ranking,
                                    Feed::Twitter(Default::default()),
                                    Feed::Twitter(
                                        pixiv_manager::twitter::TwitterFeedMode::Following,
                                    ),
                                    Feed::Bilibili,
                                ] {
                                    let view = view.clone();
                                    let tag = tag.clone();
                                    menu = menu.item(PopupMenuItem::new(feed.title()).on_click(
                                        move |_, w, cx| {
                                            let _ = view.update(cx, |d, cx| {
                                                d.open_feed(feed.clone(), w, cx);
                                                d.search_tag(tag.clone(), TagTarget::Here, w, cx);
                                            });
                                        },
                                    ));
                                }
                                menu
                            })
                        }),
                );
            }
            info = info.child(tags);
        }
        if !work.tools.is_empty() {
            info = info.child(caption(work.tools.join("  ·  "), cx).mt_1());
        }
        if !media::is_twitter(id) && !self.transform.message.is_empty() {
            info = info.child(caption(self.transform.message.clone(), cx));
        }
        if !hit.reasons.is_empty() {
            info = info.child(caption(format!("Matched {}", hit.reasons.join(", ")), cx));
        }
        if !self.browser.message.is_empty() && (self.browser.image.is_some() || self.downloaded(id))
        {
            info = info.child(caption(self.browser.message.clone(), cx));
        }
        let zoom = row()
            .child(
                tool("out", IconName::ZoomOut, "Zoom out (−)").on_click(cx.listener(
                    |d, _, w, cx| {
                        d.zoom_by(0.8, None, w);
                        cx.notify()
                    },
                )),
            )
            .child(
                Button::new("fit")
                    .small()
                    .ghost()
                    .label(if self.zoom == 1. {
                        "Fit".into()
                    } else {
                        format!("{:.0}%", self.zoom * 100.)
                    })
                    .tooltip("Fit image (0)")
                    .on_click(cx.listener(|d, _, w, cx| {
                        d.zoom_by(0., None, w);
                        cx.notify()
                    })),
            )
            .child(
                tool("in", IconName::ZoomIn, "Zoom in (+)").on_click(cx.listener(|d, _, w, cx| {
                    d.zoom_by(1.25, None, w);
                    cx.notify()
                })),
            );
        let nav = row()
            .px_1()
            .py_1()
            .flex_shrink_0()
            .border_t_1()
            .border_color(cx.theme().border)
            .child(
                tool("prev", IconName::ChevronLeft, "Previous artwork")
                    .tooltip(format!(
                        "Previous artwork ({})",
                        pixiv_manager::platform::primary_shortcut("←")
                    ))
                    .disabled(i == 0)
                    .on_click(
                        cx.listener(move |d, _, w, cx| d.view_at(i.saturating_sub(1), w, cx)),
                    ),
            )
            .when(side >= 300. || self.hits.len() < 100, |d| {
                d.child(caption(format!("{} / {}", i + 1, self.hits.len()), cx).text_ellipsis())
            })
            .child(
                tool("next", IconName::ChevronRight, "Next artwork")
                    .tooltip(format!(
                        "Next artwork ({})",
                        pixiv_manager::platform::primary_shortcut("→")
                    ))
                    .disabled(i + 1 >= self.hits.len())
                    .on_click(cx.listener(move |d, _, w, cx| d.view_at(i + 1, w, cx))),
            )
            .child(div().flex_1())
            .child(zoom)
            .child(div().flex_1())
            .child(
                tool("full", IconName::Maximize, "Fullscreen (F)")
                    .on_click(|_, w, _| w.toggle_fullscreen()),
            )
            .child(Self::inspector_toggle(cx))
            .child(Self::close_button(cx));
        let bottom = if self.intelligence_open {
            self.intelligence(i, key, cx)
        } else {
            self.comments_panel(i, cx)
        };
        div()
            .flex()
            .flex_col()
            .w(px(side))
            .flex_shrink_0()
            .h_full()
            .overflow_hidden()
            .child(info)
            .child(bottom)
            .child(nav)
    }

    fn comments_panel(&self, i: usize, cx: &Context<Self>) -> Div {
        let comments = self
            .comments
            .as_ref()
            .map(|(_, v)| v.as_slice())
            .unwrap_or_default();
        let loading = self.browser.comments_message == "Loading comments…";
        let mut list = div()
            .id(("comments", i))
            .flex_1()
            .min_h_0()
            .overflow_y_scroll()
            .text_xs();
        for (n, c) in comments.iter().enumerate() {
            let mut item = div()
                .px_3()
                .py_2()
                .when(n % 2 == 0, |d| d.bg(cx.theme().muted.opacity(0.55)));
            if let Some(user) = &c.user {
                item = item.child(
                    row()
                        .gap_2()
                        .mb_1()
                        .child(self.avatar(user))
                        .child(
                            div()
                                .min_w_0()
                                .flex_1()
                                .text_ellipsis()
                                .font_weight(FontWeight::MEDIUM)
                                .child(user.name.clone()),
                        )
                        .when_some(c.date, |d, date| {
                            d.child(caption(date.format("%Y-%m-%d").to_string(), cx))
                        }),
                );
            }
            if !c.comment.is_empty() {
                item = item.child(c.comment.clone());
            }
            if let Some(stamp) = &c.stamp {
                if let Some(path) = stamp
                    .stamp_url
                    .as_ref()
                    .and_then(|u| self.browser.assets.get(u))
                {
                    item = item.child(img(path.clone()).size(px(52.)));
                } else {
                    item = item.child(caption("Stamp", cx));
                }
            }
            list = list.child(item);
        }
        if !loading && !self.browser.comments_message.is_empty() {
            list = list.child(caption(self.browser.comments_message.clone(), cx).px_3());
        }
        if self.browser.comment_cursor.is_some() {
            list = list.child(
                Button::new("more-comments")
                    .small()
                    .ghost()
                    .label("More comments")
                    .loading(loading)
                    .on_click(cx.listener(move |d, _, _, cx| d.fetch_comments(i, cx))),
            );
        }
        div()
            .flex_1()
            .min_h_0()
            .flex()
            .flex_col()
            .border_t_1()
            .border_color(cx.theme().border)
            .child(
                row()
                    .px_3()
                    .py_1()
                    .gap_2()
                    .child(Icon::new(IconName::MessageCircle).size(px(14.)))
                    .child(caption(
                        if comments.is_empty() {
                            "Comments".into()
                        } else {
                            format!("Comments  {}", comments.len())
                        },
                        cx,
                    ))
                    .child(div().flex_1())
                    .child(
                        Button::new("comments-refresh")
                            .ghost()
                            .small()
                            .loading(loading)
                            .icon(IconName::RefreshCw)
                            .when(comments.is_empty(), |b| b.label("Load comments"))
                            .tooltip("Refresh comments")
                            .on_click(cx.listener(move |d, _, _, cx| {
                                d.browser.comment_cursor = None;
                                d.fetch_comments(i, cx)
                            })),
                    ),
            )
            .child(list)
    }
    fn intelligence(&self, i: usize, key: PageKey, cx: &mut Context<Self>) -> Div {
        let page = key.page;
        let mut details = div().flex().flex_col().gap_2().text_sm().child(
            row()
                .justify_between()
                .child(caption("Intelligence", cx))
                .child(
                    tool("reindex", IconName::RefreshCw, "Reindex artwork")
                        .loading(self.manager.running == Some(manage::Action::Reindex(key.id)))
                        .on_click(cx.listener(move |d, _, _, cx| {
                            d.manage(manage::Action::Reindex(key.id), cx)
                        })),
                ),
        );
        if let Some(p) = self.library.index.page(key) {
            for (label, operator, available) in [
                ("Similar artwork", "similar", !p.embedding.is_empty()),
                ("Match character", "identity", !p.identity.is_empty()),
            ] {
                if available {
                    details =
                        details.child(chrome::choice(operator, false, cx).child(label).on_click(
                            cx.listener(move |this, _, window, cx| {
                                this.input.update(cx, |input, cx| {
                                    input.set_value(
                                        format!("{operator}:{}:{}", key.id, key.page),
                                        window,
                                        cx,
                                    )
                                });
                                this.viewer = None;
                                this.refresh(cx)
                            }),
                        ))
                }
            }
            use intelligence::library::Correction;
            let view = cx.weak_entity();
            let edit = Button::new("correct")
                .small()
                .label("Edit")
                .dropdown_caret(true)
                .dropdown_menu_with_anchor(Anchor::TopRight, move |mut menu, _, _| {
                    for (name, op) in [
                        ("Add tag", Correction::Add),
                        ("Remove tag", Correction::Remove),
                        ("Set character", Correction::Character),
                        ("Add reference", Correction::Reference),
                        ("Reset corrections", Correction::Reset),
                    ] {
                        let view = view.clone();
                        menu = menu.item(PopupMenuItem::new(name).on_click(move |_, _, cx| {
                            let _ = view.update(cx, |d, cx| {
                                let text = d.correction.read(cx).value();
                                let index = &d.library.index;
                                match index.correction(key, op, &text) {
                                    Ok(edits) => {
                                        let before =
                                            index.edits.get(&key).cloned().unwrap_or_default();
                                        d.action(
                                            i,
                                            page,
                                            feeds::Action::Correct(Box::new((before, edits))),
                                            cx,
                                        )
                                    }
                                    Err(e) => {
                                        d.browser.message = e;
                                        cx.notify();
                                    }
                                }
                            });
                        }));
                    }
                    menu
                });
            details = details.child(
                row()
                    .gap_1()
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .child(Input::new(&self.correction).small()),
                    )
                    .child(edit),
            );
            for t in intelligence::search::effective_tags(&self.library.index, p) {
                details = details.child(
                    div()
                        .flex()
                        .justify_between()
                        .child(t.name.replace('_', " "))
                        .child(format!("{:.0}%", t.score * 100.)),
                )
            }
        } else {
            details = details.child("This page has not been indexed.")
        }
        div().flex_1().min_h_0().child(
            div()
                .id("ai-info")
                .h_full()
                .overflow_y_scroll()
                .px_3()
                .child(details),
        )
    }
}
