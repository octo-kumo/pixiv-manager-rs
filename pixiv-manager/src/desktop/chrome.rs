use super::*;
use gpui_kit::component::tooltip::Tooltip;

pub(super) fn accent(cx: &App) -> Hsla {
    rgb(if cx.theme().is_dark() {
        0x86baff
    } else {
        0x155dc6
    })
    .into()
}

pub(super) fn row() -> Div {
    div().flex().items_center()
}

pub(super) fn caption(name: impl Into<SharedString>, cx: &App) -> Div {
    div()
        .text_xs()
        .font_weight(FontWeight::MEDIUM)
        .text_color(cx.theme().muted_foreground)
        .child(name.into())
}

pub(super) fn choice(id: impl Into<ElementId>, active: bool, cx: &App) -> Stateful<Div> {
    let blue = accent(cx);
    row()
        .id(id)
        .cursor_pointer()
        .rounded_md()
        .flex_shrink_0()
        .gap_2()
        .px_2()
        .h(px(32.))
        .text_sm()
        .when(active, |d| {
            d.bg(blue.opacity(0.14))
                .text_color(blue)
                .font_weight(FontWeight::SEMIBOLD)
        })
        .hover(move |d| {
            d.bg(blue.opacity(if active { 0.21 } else { 0.09 }))
                .text_color(blue)
        })
}

pub(super) fn nav(
    name: &'static str,
    icon: impl Into<Icon>,
    active: bool,
    compact: bool,
    cx: &App,
) -> Stateful<Div> {
    choice(name, active, cx)
        .h(px(36.))
        .gap_3()
        .px(px(11.))
        .when(compact, |d| {
            d.justify_center()
                .px_0()
                .tooltip(move |w, cx| Tooltip::new(name).build(w, cx))
        })
        .child(icon.into().size(px(17.)))
        .when(!compact, |d| d.child(name))
}

impl Desktop {
    pub(super) fn sidebar(
        &self,
        width: f32,
        compact: bool,
        cx: &Context<Self>,
    ) -> impl IntoElement {
        let mut rail = div()
            .id("rail")
            .overflow_y_scroll()
            .w(px(width))
            .flex_shrink_0()
            .h_full()
            .px_2()
            .py_2()
            .flex()
            .flex_col()
            .gap(px(3.))
            .bg(if cx.theme().is_dark() {
                rgb(0x191d26)
            } else {
                rgb(0xf6f8fc)
            })
            .border_r_1()
            .border_color(cx.theme().border)
            .child(
                nav(
                    "Pixiv Manager",
                    Icon::new(IconName::PanelLeft),
                    false,
                    compact,
                    cx,
                )
                .h(px(42.))
                .mb_2()
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(accent(cx))
                .on_click(cx.listener(|d, _, _, cx| {
                    d.collapsed = !d.collapsed;
                    cx.notify()
                })),
            );
        let heading = |name| {
            if compact {
                div()
                    .h(px(1.))
                    .flex_shrink_0()
                    .mx_2()
                    .my_1()
                    .bg(cx.theme().border)
            } else {
                caption(name, cx).ml(px(11.)).mt_2().mb_1()
            }
        };
        rail = rail.child(heading("Library"));
        for (scope, name, icon) in [
            (Scope::Bookmarks, "Bookmarks", Icon::new(IconName::Bookmark)),
            (Scope::Extra, "Extra", Icon::new(IconName::Folder)),
        ] {
            rail = rail.child(
                nav(
                    name,
                    icon,
                    self.browser.feed.is_none() && self.spec.scope == scope,
                    compact,
                    cx,
                )
                .on_click(cx.listener(move |d, _, w, cx| {
                    d.offline();
                    let changed = d.spec.scope != scope;
                    if changed {
                        d.hits = Default::default();
                        d.gallery.cursor = None;
                        d.gallery.selection.clear();
                        d.scroll = UniformListScrollHandle::new();
                    }
                    d.spec.scope = scope;
                    d.close_search(w, cx);
                    d.refresh(cx)
                })),
            );
        }
        for (section, feed, icon) in [
            (
                "Pixiv",
                Feed::Recommended,
                Icon::default().data(media::Provider::Pixiv.gallery_icon()),
            ),
            ("", Feed::Following, Icon::new(IconName::Users)),
            (
                "",
                self.editor.chart.clone().unwrap_or(Feed::Ranking),
                Icon::new(IconName::TrendingUp),
            ),
            (
                "",
                Feed::Search(Default::default()),
                Icon::new(IconName::Search),
            ),
            (
                "Twitter / X",
                Feed::Twitter(Default::default()),
                Icon::default().data(media::Provider::Twitter.gallery_icon()),
            ),
            (
                "",
                Feed::Twitter(pixiv_manager::twitter::TwitterFeedMode::Following),
                Icon::new(IconName::List),
            ),
            (
                "Bilibili",
                Feed::Bilibili,
                Icon::default().data(media::Provider::Bilibili.gallery_icon()),
            ),
            ("", Feed::BilibiliUsers, Icon::new(IconName::Users)),
        ] {
            if matches!(feed, Feed::BilibiliUsers) && self.preferences.bilibili_user_ids.is_empty()
            {
                continue;
            }
            if !section.is_empty() {
                rail = rail.child(heading(section));
            }
            let name = feed.title();
            rail = rail.child(
                nav(
                    name,
                    icon,
                    self.browser
                        .feed
                        .as_ref()
                        .is_some_and(|f| f.title() == name),
                    compact,
                    cx,
                )
                .on_click(cx.listener(move |d, _, w, cx| {
                    if matches!(feed, Feed::Search(_)) {
                        d.open_pixiv(w, cx);
                        return;
                    }
                    d.open_feed(feed.clone(), w, cx)
                })),
            );
        }
        rail.child(div().flex_1().min_h(px(12.)))
            .child(
                nav(
                    "Settings",
                    Icon::new(IconName::Settings),
                    false,
                    compact,
                    cx,
                )
                .on_click(cx.listener(|d, _, w, cx| {
                    d.close_search(w, cx);
                    d.manage(manage::Action::Inspect, cx)
                })),
            )
            .child(
                nav(
                    "Appearance",
                    Icon::new(IconName::SunMoon),
                    false,
                    compact,
                    cx,
                )
                .on_click(cx.listener(|d, _, _, cx| {
                    d.options.section = "Gallery";
                    d.manage(manage::Action::Inspect, cx)
                })),
            )
    }

    pub(super) fn apply_theme(&self, window: &mut Window, cx: &mut Context<Self>) {
        match self.preferences.theme {
            ThemePreference::System => Theme::sync_system_appearance(Some(window), cx),
            ThemePreference::Light => Theme::change(ThemeMode::Light, Some(window), cx),
            ThemePreference::Dark => Theme::change(ThemeMode::Dark, Some(window), cx),
        }
    }

    pub(super) fn open_feed(&mut self, feed: Feed, w: &mut Window, cx: &mut Context<Self>) {
        self.input.update(cx, |s, cx| s.set_value("", w, cx));
        self.close_search(w, cx);
        self.browse(feed, false, cx)
    }
}
