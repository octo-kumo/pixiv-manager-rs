use super::*;
use chrome::{accent, caption, choice, row};
use gpui_kit::component::switch::Switch;
use pixiv_manager::app::query;
use pixivj_rs::model::FilterMode;
use std::ops::Range;

gpui_kit::actions!(
    artwork_search,
    [AcceptTag, NextTag, PreviousTag, DismissTags]
);

pub(super) fn bind_keys(cx: &mut App) {
    pixiv::bind_keys(cx);
    let context = Some("TagSuggestions");
    cx.bind_keys([
        KeyBinding::new("tab", AcceptTag, context),
        KeyBinding::new("enter", AcceptTag, context),
        KeyBinding::new("down", NextTag, context),
        KeyBinding::new("up", PreviousTag, context),
        KeyBinding::new("escape", DismissTags, context),
    ]);
}
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum Panel {
    History,
    Sort,
    Filters,
    Match,
    Pixiv,
    Ranking,
    Grid,
    Pagination,
}

#[derive(Default)]
pub(super) struct Editor {
    pub searches: io::searches::Searches,
    pub panel: Option<Panel>,
    pub chart: Option<Feed>,
    pub relevance: bool,
}
#[derive(Clone)]
struct Drag(usize, String);
impl Render for Drag {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        div()
            .px_3()
            .py_1()
            .rounded_md()
            .bg(cx.theme().muted)
            .child(self.1.clone())
    }
}
fn spans(text: &str) -> Vec<(Range<usize>, u32)> {
    let mut result = Vec::new();
    let mut offset = 0;
    for raw in query::split_tokens(text) {
        let Some(start) = text[offset..].find(&raw).map(|p| p + offset) else {
            continue;
        };
        offset = start + raw.len();
        let Some((name, value)) = raw.split_once(':') else {
            continue;
        };
        let key = name.trim_start_matches(['-', '~']);
        let known = query::METATAGS.contains(&key)
            || matches!(
                key,
                "semantic"
                    | "similar"
                    | "identity"
                    | "character"
                    | "auto"
                    | "provider"
                    | "translation"
                    | "correction"
                    | "color"
                    | "colour"
            );
        if !known {
            continue;
        }
        if value.is_empty() || search::SearchPlan::compile(&raw, Default::default()).is_err() {
            result.push((start..offset, 0xe15061));
            continue;
        }
        let split = start + name.len() + 1;
        let op = split
            + value
                .bytes()
                .take_while(|c| matches!(*c, b'>' | b'<' | b'=' | b'!'))
                .count();
        result.push((
            start..split,
            if key == "order" { 0xaf73eb } else { 0x478aff },
        ));
        if split < op {
            result.push((split..op, 0xe49e33))
        }
        if op < offset {
            result.push((op..offset, 0x1ab796))
        }
    }
    result
}
pub(super) fn highlight(input: Entity<InputState>, text: &str) -> impl IntoElement {
    let marks = spans(text);
    canvas(
        |_, _, _| (),
        move |bounds, _, window, cx| {
            let state = input.read(cx);
            for (range, color) in marks {
                if let Some(rect) = state.range_to_bounds(&range) {
                    let left = rect.left().max(bounds.left());
                    let right = rect.right().min(bounds.right());
                    if right <= left {
                        continue;
                    }
                    let bar = Bounds::new(
                        point(left, rect.bottom() - px(1.)),
                        size(right - left, px(2.)),
                    );
                    window.paint_quad(fill(bar, rgb(color)));
                }
            }
        },
    )
    .absolute()
    .inset_0()
}
impl Desktop {
    pub(super) fn remember(&mut self, save: bool, cx: &mut Context<Self>) {
        let value = self.input.read(cx).value().to_string();
        if value.trim().is_empty() {
            return;
        }
        cx.spawn(async move |this, cx| {
            let result =
                cx.background_executor()
                    .spawn(async move {
                        io::searches::Searches::record(&AppPaths::discover(), value, save)
                    })
                    .await;
            let _ = this.update(cx, |this, cx| {
                match result {
                    Ok(data) => this.editor.searches = data,
                    Err(e) => this.notice = e,
                }
                cx.notify()
            });
        })
        .detach()
    }
    pub(super) fn restore_query(&mut self, text: String, w: &mut Window, cx: &mut Context<Self>) {
        let len = text.len();
        self.input
            .update(cx, |input, cx| input.set_value(text, w, cx));
        self.restore_pasted_tags(0..len, cx);
        self.editor.panel = None;
        self.focus.focus(w, cx);
        self.suggestions.clear();
        self.refresh(cx)
    }
    pub(super) fn move_suggestion(&mut self, previous: bool, cx: &mut Context<Self>) {
        let n = self.suggestions.len();
        if n > 0 {
            self.selected = (self.selected + if previous { n - 1 } else { 1 }) % n;
            cx.notify()
        }
    }
    pub(super) fn close_search(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        self.suggestions.clear();
        self.pixiv.request = None;
        self.editor.panel = None;
        self.focus.focus(w, cx);
        cx.notify();
    }

    pub(super) fn search_bar(
        &self,
        title: &'static str,
        count: usize,
        width: f32,
        w: &Window,
        cx: &mut Context<Self>,
    ) -> Div {
        let input = self.input.clone();
        let editor = Input::new(&input)
            .appearance(false)
            .cleanable(true)
            .token(|ctx, _, _| {
                let color = match ctx.token().text().as_bytes()[0] {
                    b'-' => 0xe56767,
                    b'~' => 0xd49532,
                    _ => 0x518cdf,
                };
                InputToken::new(ctx)
                    .bg(rgb(color).opacity(0.2))
                    .border_color(rgb(color))
            })
            .on_token_click(move |event, w, cx| {
                let remove = event.click().position().x >= event.bounds().right() - px(21.);
                if remove || event.click().click_count() > 1 {
                    input.update(cx, |input, cx| {
                        input.set_selected_range(event.range(), cx);
                        input.replace(
                            if remove {
                                ""
                            } else {
                                event.token().text().as_str()
                            },
                            w,
                            cx,
                        )
                    });
                }
            });
        let value = self.input.read(cx).value();
        let focused = self.input.read(cx).focus_handle(cx).is_focused(w);
        let tokens = query::split_tokens(&value);
        let order = tokens.iter().find_map(|t| t.strip_prefix("order:"));
        let sort = order.map(sort_name).unwrap_or_else(|| {
            if self.spec.scope == Scope::Bookmarks
                && value.trim().is_empty()
                && !self.editor.relevance
            {
                "Recently bookmarked"
            } else if self.browser.feed.is_some() && value.is_empty() {
                "Feed order"
            } else {
                "Relevance"
            }
        });
        let blue = accent(cx);
        let muted = cx.theme().muted_foreground;
        let panel = self.editor.panel;
        let open = |page| {
            cx.listener(move |d, _, w, cx| {
                let show = d.editor.panel != Some(page);
                d.close_search(w, cx);
                d.editor.panel = show.then_some(page);
            })
        };
        let saved = self
            .editor
            .searches
            .saved
            .iter()
            .any(|q| q == value.as_str());
        let refined = self.spec.mode != Mode::Smart
            || !(self.spec.provider
                && self.spec.translations
                && self.spec.automatic
                && self.spec.corrections)
            || tokens
                .iter()
                .any(|t| t.contains(':') && !t.starts_with("order:"));
        let tool = |name, icon, active| {
            Button::new(name)
                .small()
                .ghost()
                .icon(icon)
                .tooltip(name)
                .when(active, |b| b.text_color(blue).bg(blue.opacity(0.12)))
        };
        let search =
            row()
                .flex_1()
                .min_w_0()
                .gap_1()
                .pl_3()
                .pr_1()
                .h(px(38.))
                .rounded_lg()
                .border_1()
                .border_color(if focused { blue } else { cx.theme().border })
                .bg(if focused {
                    cx.theme().background
                } else {
                    cx.theme().muted.opacity(0.6)
                })
                .child(
                    Icon::new(IconName::Search)
                        .size(px(17.))
                        .text_color(if focused { blue } else { muted }),
                )
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .relative()
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(|d, _, _, cx| {
                                if d.editor.panel.take().is_some() {
                                    cx.notify()
                                }
                            }),
                        )
                        .when(focused && !self.suggestions.is_empty(), |d| {
                            d.key_context("TagSuggestions")
                                .on_action(cx.listener(|d, _: &AcceptTag, w, cx| {
                                    d.complete(d.selected, w, cx)
                                }))
                                .on_action(
                                    cx.listener(|d, _: &NextTag, _, cx| {
                                        d.move_suggestion(false, cx)
                                    }),
                                )
                                .on_action(cx.listener(|d, _: &PreviousTag, _, cx| {
                                    d.move_suggestion(true, cx)
                                }))
                                .on_action(cx.listener(|d, _: &DismissTags, _, cx| {
                                    d.suggestions.clear();
                                    cx.notify()
                                }))
                        })
                        .child(editor)
                        .child(highlight(self.input.clone(), &value)),
                )
                .when(!value.is_empty(), |s| {
                    s.child(
                        tool("Save search", IconName::Star, saved)
                            .on_click(cx.listener(|d, _, _, cx| d.remember(true, cx))),
                    )
                })
                .child(
                    tool(
                        "Saved and recent searches",
                        IconName::Clock,
                        panel == Some(Panel::History),
                    )
                    .on_click(open(Panel::History)),
                )
                .child(div().w(px(1.)).h(px(18.)).bg(cx.theme().border))
                .child(
                    tool(
                        "Filters and search options",
                        IconName::SlidersHorizontal,
                        refined
                            || matches!(
                                panel,
                                Some(Panel::Filters | Panel::Match | Panel::Pixiv | Panel::Ranking)
                            ),
                    )
                    .on_click(open(Panel::Filters)),
                );
        row()
            .h(px(60.))
            .flex_shrink_0()
            .gap_2()
            .px_3()
            .when(width >= 720., |d| {
                d.child(
                    div()
                        .w(px(134.))
                        .flex_shrink_0()
                        .child(
                            div()
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_ellipsis()
                                .child(title),
                        )
                        .child(caption(
                            if count == 1 {
                                "1 work".into()
                            } else {
                                format!("{count} works")
                            },
                            cx,
                        )),
                )
            })
            .child(search)
            .when((500. ..720.).contains(&width), |d| {
                d.child(caption(count.to_string(), cx))
            })
            .child(
                choice("sort", panel == Some(Panel::Sort), cx)
                    .child(Icon::new(IconName::ArrowDownWideNarrow).size(px(16.)))
                    .when(width >= 560., |s| {
                        s.child(sort)
                            .child(Icon::new(IconName::ChevronDown).size(px(12.)))
                    })
                    .on_click(open(Panel::Sort)),
            )
            .when(
                self.browser.feed.is_none() && self.spec.scope == Scope::Bookmarks,
                |d| {
                    use gpui_kit::component::Disableable;
                    d.child(
                        Button::new("sync-bookmarks")
                            .small()
                            .ghost()
                            .icon(IconName::RefreshCw)
                            .when(width >= 640., |b| b.label("Sync"))
                            .loading(self.manager.sync.running)
                            .disabled(self.manager.cancel.is_some())
                            .tooltip(
                                "Sync Pixiv and Twitter bookmarks, then download missing images",
                            )
                            .on_click(cx.listener(|d, _, _, cx| d.sync_bookmarks(cx))),
                    )
                },
            )
            .when(
                self.browser.load_all
                    || matches!(
                        self.browser.feed,
                        Some(
                            Feed::Search(_)
                                | Feed::Recommended
                                | Feed::Following
                                | Feed::Ranking
                                | Feed::Chart(_)
                                | Feed::DatedChart(..)
                        )
                    ),
                |d| {
                    use gpui_kit::component::Disableable;
                    let running = self.browser.load_all;
                    let finished = self.browser.next.is_none() && !self.browser.pending;
                    let loaded = self.library.catalog.documents.len();
                    d.child(
                        Button::new("load-all")
                            .small()
                            .ghost()
                            .icon(if running {
                                IconName::Pause
                            } else {
                                IconName::Play
                            })
                            .when(width >= 640., |b| {
                                b.label(if running {
                                    format!("Stop · {loaded}")
                                } else if finished {
                                    "End".into()
                                } else {
                                    "Load all".into()
                                })
                            })
                            .disabled(finished)
                            .tooltip(if running {
                                "Stop after this page"
                            } else if finished {
                                "No more pages"
                            } else {
                                "Continuously load all pages"
                            })
                            .on_click(cx.listener(|d, _, _, cx| d.toggle_load_all(cx))),
                    )
                },
            )
            .when(
                !self.browser.load_all
                    && (self.browser.next.is_some()
                        || self.browser.pending
                        || matches!(self.browser.feed, Some(Feed::Search(_)))),
                |d| {
                    d.child(
                        tool(
                            "Feed loading",
                            if self.browser.pending {
                                IconName::LoaderCircle
                            } else {
                                IconName::ChevronsDown
                            },
                            panel == Some(Panel::Pagination),
                        )
                        .on_click(open(Panel::Pagination)),
                    )
                },
            )
            .child(
                tool(
                    "Tile size",
                    IconName::LayoutGrid,
                    panel == Some(Panel::Grid),
                )
                .on_click(open(Panel::Grid)),
            )
    }

    pub(super) fn search_menu(
        &self,
        width: f32,
        w: &Window,
        cx: &mut Context<Self>,
    ) -> Option<impl IntoElement> {
        let focused = self.input.read(cx).focus_handle(cx).is_focused(w);
        let suggesting = focused && !self.suggestions.is_empty();
        let panel = self.editor.panel;
        if panel == Some(Panel::Pixiv) || (!suggesting && panel.is_none()) {
            return None;
        }
        let blue = accent(cx);
        let muted = cx.theme().muted_foreground;
        let mut body = div().flex().flex_col().gap_1().text_sm();
        let value = self.input.read(cx).value();
        let tokens = query::split_tokens(&value);
        let menu_width = match panel {
            Some(Panel::Grid) => 210.,
            Some(Panel::Pagination) => 245.,
            Some(Panel::Sort) => 288.,
            _ => 384.,
        };
        if suggesting {
            body = body.child(
                row()
                    .px_2()
                    .py_1()
                    .justify_between()
                    .child(caption("Suggestions", cx))
                    .child(caption("↑ ↓  Choose     Tab  Insert", cx)),
            );
            for (i, (name, n)) in self.suggestions.iter().enumerate() {
                let tag = name.contains('#');
                let label = if tag {
                    let (sign, key) = name.split_once('#').unwrap();
                    format!("{sign}{}", intelligence::search::display(key))
                } else {
                    name.clone()
                };
                body = body.child(
                    choice(("suggestion", i), self.selected == i, cx)
                        .child(
                            Icon::new(if tag {
                                IconName::Hash
                            } else {
                                IconName::ListFilter
                            })
                            .size(px(15.))
                            .text_color(blue),
                        )
                        .child(div().flex_1().text_ellipsis().child(label))
                        .when(*n > 0, |d| d.child(caption(n.to_string(), cx)))
                        .when(*n == 0 && tag, |d| d.child(caption("Dictionary", cx)))
                        .when(i == self.selected, |d| {
                            d.child(Icon::new(IconName::CornerDownLeft).size(px(13.)))
                        })
                        .on_click(cx.listener(move |d, _, w, cx| d.complete(i, w, cx))),
                );
            }
        } else if panel == Some(Panel::History) {
            for (label, icon, items) in [
                ("Saved", IconName::Star, &self.editor.searches.saved),
                ("Recent", IconName::Clock, &self.editor.searches.recent),
            ] {
                body = body.child(caption(label, cx).px_2().py_1());
                if items.is_empty() {
                    body = body.child(div().text_sm().px_2().py_1().text_color(muted).child(
                        if label == "Saved" {
                            "Use the star to save a search."
                        } else {
                            "Press Enter to keep a search here."
                        },
                    ));
                }
                for (i, q) in items.iter().enumerate().take(8) {
                    let q = q.clone();
                    body = body.child(
                        choice((label, i), false, cx)
                            .child(Icon::new(icon).size(px(15.)).text_color(muted))
                            .child(div().flex_1().text_ellipsis().child(q.clone()))
                            .on_click(
                                cx.listener(move |d, _, w, cx| d.restore_query(q.clone(), w, cx)),
                            ),
                    );
                }
            }
        } else if panel == Some(Panel::Pagination) {
            body = body.child(caption("Feed loading", cx).px_2()).child(
                choice("auto-page", self.browser.auto, cx)
                    .child(
                        Icon::new(if self.browser.auto {
                            IconName::Check
                        } else {
                            IconName::Circle
                        })
                        .size(px(15.)),
                    )
                    .child("Load near the end")
                    .on_click(cx.listener(|d, _, w, cx| {
                        d.set_auto(!d.browser.auto, cx);
                        d.close_search(w, cx);
                        cx.notify()
                    })),
            );
            if self.browser.pending {
                body = body.child(caption("Loading artwork…", cx).px_2());
            } else if self.browser.next.is_some() {
                for (all, label) in [
                    (false, "Load next page"),
                    (true, "Load all remaining pages"),
                ] {
                    body = body.child(choice(label, false, cx).child(label).on_click(cx.listener(
                        move |d, _, w, cx| {
                            d.close_search(w, cx);
                            if all {
                                d.toggle_load_all(cx);
                            } else if let Some(feed) = d.browser.feed.clone() {
                                d.browse(feed, true, cx);
                            }
                        },
                    )));
                }
            } else {
                body = body.child(caption("End of feed", cx).px_2());
            }
        } else if panel == Some(Panel::Grid) {
            body = body
                .child(caption("Tile size", cx).px_2())
                .child(
                    row()
                        .justify_between()
                        .child(
                            Button::new("smaller")
                                .ghost()
                                .icon(IconName::Minus)
                                .on_click(cx.listener(|d, _, _, cx| d.resize_grid(-25, cx))),
                        )
                        .child(format!("{} px", self.grid))
                        .child(
                            Button::new("larger")
                                .ghost()
                                .icon(IconName::Plus)
                                .on_click(cx.listener(|d, _, _, cx| d.resize_grid(25, cx))),
                        ),
                )
                .child(
                    caption(
                        format!("{} pages indexed", self.library.index.pages.len()),
                        cx,
                    )
                    .px_2(),
                );
        } else if panel == Some(Panel::Sort) {
            body = self.sort_menu(&tokens, cx);
        } else {
            let mut tabs = row()
                .gap_1()
                .pb_2()
                .border_b_1()
                .border_color(cx.theme().border)
                .justify_between();
            for (tab, label) in [
                (Panel::Filters, "Filters"),
                (Panel::Match, "Matching"),
                (Panel::Pixiv, "Pixiv"),
                (Panel::Ranking, "Ranking"),
            ] {
                tabs = tabs.child(choice(label, Some(tab) == panel, cx).child(label).on_click(
                    cx.listener(move |d, _, w, cx| {
                        if tab == Panel::Pixiv {
                            d.open_pixiv(w, cx);
                            return;
                        }
                        d.editor.panel = Some(tab);
                        cx.notify()
                    }),
                ));
            }
            body = body.child(tabs);
            body = match panel {
                Some(Panel::Filters) => self.filters_menu(body, &tokens, cx),
                Some(Panel::Match) => self.match_menu(body, cx),
                Some(Panel::Ranking) => self.ranking_menu(body, cx),
                _ => body,
            };
        }
        let left = if suggesting {
            if width >= 720. {
                154.
            } else {
                12.
            }
        } else if panel == Some(Panel::Grid) {
            width - menu_width - 12.
        } else if matches!(panel, Some(Panel::Sort | Panel::Pagination)) {
            width - menu_width - 48.
        } else {
            width - menu_width - 178.
        };
        Some(
            div()
                .id(SharedString::from(format!("search-{panel:?}")))
                .absolute()
                .occlude()
                .top(px(54.))
                .left(px(left.max(6.).min((width - menu_width - 6.).max(6.))))
                .w(px(menu_width.min(width - 12.)))
                .max_h((w.viewport_size().height - px(66.)).max(px(60.)))
                .overflow_y_scroll()
                .rounded_lg()
                .bg(cx.theme().background)
                .border_1()
                .border_color(cx.theme().border)
                .shadow_lg()
                .p_2()
                .on_mouse_down_out(cx.listener(|d, e: &MouseDownEvent, w, cx| {
                    if e.position.y >= px(54.) {
                        d.close_search(w, cx)
                    }
                }))
                .child(body),
        )
    }

    fn filters_menu(&self, mut body: Div, tokens: &[String], cx: &Context<Self>) -> Div {
        body = body.child(
            caption("Click to include, exclude or clear", cx)
                .px_2()
                .py_1(),
        );
        for (key, name) in [
            ("downloaded", "Downloaded"),
            ("bookmarked", "Bookmarked"),
            ("multi", "Multiple pages"),
            ("portrait", "Portrait"),
            ("landscape", "Landscape"),
            ("ai", "AI-generated"),
            ("r18", "R-18"),
            ("visible", "Visible"),
            ("restricted", "Restricted"),
        ] {
            let key = format!("is:{key}");
            let excluded = format!("-{key}");
            let include = tokens.contains(&key);
            let exclude = tokens.contains(&excluded);
            body = body.child(
                choice(name, include, cx)
                    .justify_between()
                    .child(name)
                    .when(exclude, |d| {
                        d.bg(rgb(0xe44865).opacity(0.12)).text_color(rgb(0xe44865))
                    })
                    .child(
                        Icon::new(if include {
                            IconName::Check
                        } else if exclude {
                            IconName::Minus
                        } else {
                            IconName::Plus
                        })
                        .size(px(15.)),
                    )
                    .on_click(cx.listener(move |d, _, w, cx| {
                        if include {
                            d.edit(&key, &excluded, w, cx)
                        } else if exclude {
                            d.edit(&excluded, "", w, cx)
                        } else {
                            d.edit(&key, &key, w, cx)
                        }
                    })),
            );
        }
        let views = tokens.iter().find_map(|t| t.strip_prefix("views:"));
        let mut min = row().px_2().gap_1().child(div().flex_1().child("Views"));
        for (label, term) in [
            ("Any", ""),
            ("1k+", ">1000"),
            ("5k+", ">5000"),
            ("10k+", ">10000"),
        ] {
            min = min.child(
                choice(label, views.unwrap_or_default() == term, cx)
                    .child(label)
                    .on_click(cx.listener(move |d, _, w, cx| {
                        let replacement = if term.is_empty() {
                            String::new()
                        } else {
                            format!("views:{term}")
                        };
                        d.edit("views:", &replacement, w, cx)
                    })),
            );
        }
        body = body.child(min);
        body
    }

    fn match_menu(&self, mut body: Div, cx: &Context<Self>) -> Div {
        body = body.child(caption("Search mode", cx).px_2().mt_2());
        for (mode, label, help) in [
            (Mode::Smart, "Smart", "Text, tags and local similarity"),
            (Mode::Strict, "Strict", "Exact tags"),
            (Mode::Substring, "Partial", "Match inside words"),
        ] {
            body = body.child(
                choice(label, self.spec.mode == mode, cx)
                    .justify_between()
                    .child(label)
                    .child(caption(help, cx))
                    .on_click(cx.listener(move |d, _, _, cx| {
                        d.spec.mode = mode;
                        d.refresh(cx)
                    })),
            );
        }
        if self.spec.scope == Scope::Bookmarks && self.spec.mode == Mode::Smart {
            body = body.child(caption("Exact tags first, then related works. Use +#tag to require a tag or -#tag to exclude it.",cx).px_2());
        }
        body = body.child(caption("Tag sources", cx).px_2().mt_2());
        for (label, on) in [
            ("Provider tags", self.spec.provider),
            ("Translations", self.spec.translations),
            ("Automatic tags", self.spec.automatic),
            ("Corrections", self.spec.corrections),
        ] {
            body = body.child(
                row()
                    .justify_between()
                    .px_2()
                    .h(px(34.))
                    .child(label)
                    .child(
                        Switch::new(label)
                            .checked(on)
                            .small()
                            .color(accent(cx))
                            .on_click(cx.listener(move |d, _, _, cx| {
                                match label {
                                    "Provider tags" => d.spec.provider = !on,
                                    "Translations" => d.spec.translations = !on,
                                    "Automatic tags" => d.spec.automatic = !on,
                                    _ => d.spec.corrections = !on,
                                }
                                d.refresh(cx)
                            })),
                    ),
            );
        }
        body
    }

    fn ranking_menu(&self, mut body: Div, cx: &Context<Self>) -> Div {
        body = body.child(
            div()
                .py_2()
                .child(Input::new(&self.chart_date).cleanable(true)),
        );
        use FilterMode::*;
        for (mode, label) in [
            (Day, "Daily"),
            (Week, "Weekly"),
            (Month, "Monthly"),
            (WeekOriginal, "Originals · week"),
            (WeekRookie, "Rookies · week"),
            (MonthRookie, "Rookies · month"),
            (DayMale, "Popular with men"),
            (DayFemale, "Popular with women"),
            (DayManga, "Manga"),
            (DayR18, "R-18 · day"),
            (WeekR18, "R-18 · week"),
            (WeekR18g, "R-18G · week"),
            (DayMaleR18, "R-18 · men"),
            (DayFemaleR18, "R-18 · women"),
        ] {
            body = body.child(choice(label, false, cx).child(label).on_click(cx.listener(
                move |d, _, w, cx| {
                    let date = d.chart_date.read(cx).value().trim().to_owned();
                    let chart = if date.is_empty() {
                        Feed::Chart(mode)
                    } else if chrono::NaiveDate::parse_from_str(&date, "%Y-%m-%d").is_ok() {
                        Feed::DatedChart(mode, date)
                    } else {
                        d.notice = "Use a valid ranking date in YYYY-MM-DD format".into();
                        cx.notify();
                        return;
                    };
                    d.editor.chart = Some(chart.clone());
                    d.open_feed(chart, w, cx)
                },
            )));
        }
        body
    }

    pub(super) fn resize_grid(&mut self, delta: i32, cx: &mut Context<Self>) {
        self.grid = (self.grid as i32 + delta).clamp(100, 480) as u32;
        let grid = self.grid;
        self.change("grid", move |s| s.grid_size = grid, cx)
    }

    fn sort_menu(&self, tokens: &[String], cx: &Context<Self>) -> Div {
        let orders: Vec<_> = tokens
            .iter()
            .filter_map(|s| s.strip_prefix("order:"))
            .collect();
        let mut active = div().flex().flex_col().gap_1().text_sm().child(
            caption(
                if orders.is_empty() {
                    "Sort by"
                } else {
                    "Drag to change priority"
                },
                cx,
            )
            .px_2()
            .py_1(),
        );
        for (i, order) in orders.iter().enumerate() {
            let sort = order.to_string();
            let base = sort.trim_end_matches("_asc").trim_end_matches("_desc");
            let flip = format!(
                "order:{base}{}",
                if sort.ends_with("_asc") { "" } else { "_asc" }
            );
            let key = format!("order:{sort}");
            let delete = key.clone();
            active = active.child(
                choice(("order", i), true, cx)
                    .child(Icon::new(IconName::GripVertical).size(px(14.)))
                    .child(div().flex_1().child(sort_name(order)))
                    .child(
                        Button::new(("direction", i))
                            .ghost()
                            .small()
                            .icon(if sort.ends_with("_asc") {
                                IconName::ArrowUp
                            } else {
                                IconName::ArrowDown
                            })
                            .tooltip("Reverse direction")
                            .on_click(cx.listener(move |d, _, w, cx| d.edit(&key, &flip, w, cx))),
                    )
                    .child(
                        Button::new(("remove-order", i))
                            .ghost()
                            .small()
                            .icon(IconName::X)
                            .tooltip("Remove sort")
                            .on_click(cx.listener(move |d, _, w, cx| d.edit(&delete, "", w, cx))),
                    )
                    .on_drag(Drag(i, sort), |drag, _, _, cx| cx.new(|_| drag.clone()))
                    .on_drop(cx.listener(move |this, drag: &Drag, w, cx| {
                        let original = this.input.read(cx).value();
                        let mut order: Vec<_> = query::split_tokens(&original)
                            .into_iter()
                            .filter(|t| t.starts_with("order:"))
                            .collect();
                        if i >= order.len() || drag.0 >= order.len() || drag.0 == i {
                            return;
                        }
                        let moved = order.remove(drag.0);
                        order.insert(i, moved);
                        let mut offset = 0;
                        let mut changes = Vec::new();
                        for (raw, new) in query::split_tokens(&original)
                            .iter()
                            .filter(|t| t.starts_with("order:"))
                            .zip(order)
                        {
                            let Some(start) = original[offset..].find(raw).map(|p| offset + p)
                            else {
                                return;
                            };
                            offset = start + raw.len();
                            if *raw != new {
                                changes.push((start..offset, new));
                            }
                        }
                        this.input.update(cx, |input, cx| {
                            let cursor = input.cursor();
                            for (range, value) in changes.into_iter().rev() {
                                input.set_selected_range(range, cx);
                                input.replace(value, w, cx)
                            }
                            input.set_selected_range(cursor..cursor, cx);
                        })
                    })),
            );
        }
        if !orders.is_empty() {
            active = active.child(caption("Add another sort", cx).px_2().mt_2());
        }
        if self.spec.scope == Scope::Bookmarks && orders.is_empty() {
            active = active.child(
                choice("Relevance", self.editor.relevance || !tokens.is_empty(), cx)
                    .child("Relevance")
                    .on_click(cx.listener(|d, _, w, cx| {
                        d.editor.relevance = true;
                        d.close_search(w, cx);
                        d.refresh(cx)
                    })),
            );
        }
        for name in [
            "date",
            "added",
            "bookmarks",
            "views",
            "bpv",
            "pages",
            "pixels",
            "sanity",
            "id",
            "hue",
            "color",
        ] {
            if orders.iter().any(|v| v.split('_').next() == Some(name))
                || (name == "added" && self.spec.scope != Scope::Bookmarks)
            {
                continue;
            }
            let selected = name == "added"
                && self.spec.scope == Scope::Bookmarks
                && tokens.is_empty()
                && !self.editor.relevance;
            let term = format!("order:{name}");
            active = active.child(
                choice(name, selected, cx)
                    .justify_between()
                    .child(sort_name(name))
                    .when(selected, |d| {
                        d.child(Icon::new(IconName::Check).size(px(15.)))
                    })
                    .on_click(cx.listener(move |d, _, w, cx| {
                        d.editor.relevance = false;
                        d.edit(&term, &term, w, cx);
                    })),
            );
        }
        active
    }
}

fn sort_name(term: &str) -> &'static str {
    if term == "date_asc" {
        return "Oldest";
    }
    if term == "added_asc" {
        return "First bookmarked";
    }
    match term.split('_').next().unwrap_or_default() {
        "date" => "Newest",
        "added" => "Recently bookmarked",
        "bookmarks" => "Bookmarks",
        "views" => "Views",
        "bpv" => "Saves per view",
        "pages" => "Page count",
        "pixels" => "Resolution",
        "sanity" => "Sanity level",
        "id" => "Artwork ID",
        "hue" => "Hue",
        "color" => "Color",
        _ => "Custom",
    }
}
#[cfg(test)]
mod tests {
    use super::spans;
    #[test]
    fn underline_ranges_use_utf8_bytes() {
        let text = "猫 #青 views:>=120 order:id is:nonsense";
        assert_eq!(
            spans(text)
                .into_iter()
                .map(|(r, _)| &text[r])
                .collect::<Vec<_>>(),
            ["views:", ">=", "120", "order:", "id", "is:nonsense"]
        );
    }
}
