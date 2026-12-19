//! The online form owns its own draft. Local queries (including saved
//! searches and model tags) must never trigger provider autocomplete.
use super::*;
use chrome::{caption, choice, row};
use pixivj_rs::model::{Author, FilterType, SearchTarget, SearchedIllustsFilter, SortOption, Tag};

gpui_kit::actions!(pixiv_search, [SelectTag, Down, Up, Submit, Dismiss]);

pub(super) fn bind_keys(cx: &mut App) {
    let tags = Some("PixivSuggestions");
    cx.bind_keys([
        KeyBinding::new("tab", SelectTag, tags),
        KeyBinding::new("down", Down, tags),
        KeyBinding::new("up", Up, tags),
        KeyBinding::new("enter", Submit, Some("PixivForm")),
        KeyBinding::new("escape", Dismiss, Some("PixivForm")),
    ]);
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Mode {
    Works,
    Artwork,
    Author,
}

pub(super) struct Form {
    mode: Mode,
    query: Entity<InputState>,
    lookup: Entity<InputState>,
    start: Entity<InputState>,
    end: Entity<InputState>,
    tags: Vec<(Tag, bool)>,
    any: bool,
    target: SearchTarget,
    sort: SortOption,
    translated: bool,
    merge: bool,
    hide_ai: bool,
    continuous: bool,
    aspect: &'static str,
    bookmarks: &'static str,
    resolution: &'static str,
    suggestions: Vec<Tag>,
    selected: usize,
    authors: Vec<Author>,
    next: Option<String>,
    message: String,
    pub request: Option<Task<()>>,
}

fn parse_id(text: &str, segment: &str) -> Option<u64> {
    let text = text.trim();
    let id = if let Ok(url) = reqwest::Url::parse(text) {
        if !matches!(url.host_str(), Some("www.pixiv.net" | "pixiv.net")) {
            return None;
        }
        let mut parts = url.path_segments()?;
        parts.find(|s| *s == segment)?;
        parts.next()?.parse().ok()?
    } else {
        text.parse().ok()?
    };
    (id > 0 && media::is_pixiv(id)).then_some(id)
}

fn expression(tags: &[(Tag, bool)], any: bool, text: &str) -> String {
    let positive: Vec<_> = tags
        .iter()
        .filter(|(_, exclude)| !exclude)
        .map(|(tag, _)| tag.name.as_str())
        .collect();
    let mut parts = Vec::new();
    if any && positive.len() > 1 {
        parts.push(format!("({})", positive.join(" OR ")));
    } else if !positive.is_empty() {
        parts.push(positive.join(" "));
    }
    if !text.trim().is_empty() {
        parts.push(text.trim().to_owned());
    }
    parts.extend(
        tags.iter()
            .filter(|(_, exclude)| *exclude)
            .map(|(tag, _)| format!("-{}", tag.name)),
    );
    parts.join(" ")
}

impl Form {
    pub fn new(w: &mut Window, cx: &mut Context<Desktop>) -> Self {
        let query =
            cx.new(|cx| InputState::new(w, cx).placeholder("Find a Pixiv tag or enter keywords"));
        cx.subscribe(&query, |d, input, e: &InputEvent, cx| {
            if matches!(e, InputEvent::Change) && d.editor.panel == Some(editor::Panel::Pixiv) {
                d.pixiv.clear_results();
                if !input.read(cx).is_composing() {
                    d.complete_pixiv(cx);
                }
                cx.notify();
            }
        })
        .detach();
        let lookup = cx.new(|cx| InputState::new(w, cx).placeholder("Name, ID or Pixiv URL"));
        cx.subscribe(&lookup, |d, _, e: &InputEvent, cx| {
            if matches!(e, InputEvent::Change) {
                d.pixiv.clear_results();
                cx.notify();
            }
        })
        .detach();
        Self {
            mode: Mode::Works,
            query,
            lookup,
            start: cx.new(|cx| InputState::new(w, cx).placeholder("From  YYYY-MM-DD")),
            end: cx.new(|cx| InputState::new(w, cx).placeholder("To  YYYY-MM-DD")),
            tags: vec![],
            any: false,
            target: SearchTarget::PartialMatchForTags,
            sort: SortOption::DateDesc,
            translated: true,
            merge: true,
            hide_ai: false,
            continuous: false,
            aspect: "",
            bookmarks: "",
            resolution: "",
            suggestions: vec![],
            selected: 0,
            authors: vec![],
            next: None,
            message: String::new(),
            request: None,
        }
    }

    fn clear_results(&mut self) {
        // Dropping the task also cancels the debounce or discards a late response.
        self.request = None;
        self.suggestions.clear();
        self.authors.clear();
        self.next = None;
        self.selected = 0;
        self.message.clear();
    }

    fn field(&self) -> &Entity<InputState> {
        if self.mode == Mode::Works {
            &self.query
        } else {
            &self.lookup
        }
    }

    fn filter(&self, cx: &App) -> Result<SearchedIllustsFilter, String> {
        let word = expression(&self.tags, self.any, &self.query.read(cx).value());
        if word.is_empty() || word.split_whitespace().all(|s| s.starts_with('-')) {
            return Err("Enter a keyword or include a tag.".into());
        }
        let date = |field: &Entity<InputState>| {
            let text = field.read(cx).value();
            let value = text.trim();
            (!value.is_empty())
                .then(|| value.parse::<chrono::NaiveDate>())
                .transpose()
                .map_err(|_| "Use a valid date in YYYY-MM-DD format.")
        };
        let (start_date, end_date) = (date(&self.start)?, date(&self.end)?);
        if matches!((start_date,end_date),(Some(a),Some(b)) if a > b) {
            return Err("The start date must be on or before the end date.".into());
        }
        Ok(SearchedIllustsFilter {
            word,
            start_date,
            end_date,
            search_ai_type: self.hide_ai.then_some(0),
            filter: Some(FilterType::ForAndroid),
            sort: Some(self.sort),
            search_target: Some(self.target),
            include_translated_tag_results: Some(self.translated),
            merge_plain_keyword_results: Some(self.merge),
            offset: None,
        })
    }
}

impl Desktop {
    pub(super) fn pixiv_tag(&mut self, tag: Tag, w: &mut Window, cx: &mut Context<Self>) {
        self.viewer = None;
        self.pixiv.mode = Mode::Works;
        self.pixiv.clear_results();
        self.pixiv.tags = vec![(tag, false)];
        self.pixiv.query.update(cx, |s, cx| s.set_value("", w, cx));
        self.open_pixiv(w, cx);
    }

    pub(super) fn open_pixiv(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        self.close_search(w, cx);
        self.gallery.menu = None;
        self.editor.panel = Some(editor::Panel::Pixiv);
        self.pixiv.field().update(cx, |s, cx| s.focus(w, cx));
        self.complete_pixiv(cx);
        cx.notify();
    }

    fn complete_pixiv(&mut self, cx: &mut Context<Self>) {
        let word = self.pixiv.query.read(cx).value().trim().to_owned();
        if self.pixiv.mode != Mode::Works
            || word.is_empty()
            || self.pixiv.target == SearchTarget::TitleAndCaption
        {
            return;
        }
        let session = self.browser.client.clone();
        let prefs = self.preferences.clone();
        self.pixiv.request = Some(cx.spawn(async move |this, cx| {
            cx.background_executor()
                .timer(std::time::Duration::from_millis(280))
                .await;
            let result = cx
                .background_executor()
                .spawn(async move {
                    feeds::runtime().block_on(async {
                        let mut client = session.lock().await.worker(&prefs, true).await?;
                        client.pixiv_tags(word).await
                    })
                })
                .await;
            let _ = this.update(cx, |d, cx| {
                match result {
                    Ok(tags) => {
                        d.pixiv.suggestions = tags
                            .into_iter()
                            .filter(|t| !t.name.is_empty())
                            .take(6)
                            .collect()
                    }
                    Err(e) => d.pixiv.message = e,
                }
                cx.notify();
            });
        }));
    }

    fn choose_tag(&mut self, i: usize, exclude: bool, w: &mut Window, cx: &mut Context<Self>) {
        let form = &mut self.pixiv;
        let Some(tag) = form.suggestions.get(i).cloned() else {
            return;
        };
        form.tags.retain(|(old, _)| old.name != tag.name);
        form.tags.push((tag, exclude));
        form.clear_results();
        form.query.update(cx, |s, cx| {
            s.set_value("", w, cx);
            s.focus(w, cx);
        });
        cx.notify();
    }

    fn authors(&mut self, word: String, next: Option<String>, cx: &mut Context<Self>) {
        let session = self.browser.client.clone();
        let prefs = self.preferences.clone();
        self.pixiv.message = "Searching Pixiv…".into();
        let cursor = next.clone();
        self.pixiv.request = Some(cx.spawn(async move |this, cx| {
            let result = cx
                .background_executor()
                .spawn(async move {
                    feeds::runtime().block_on(async {
                        let mut client = session.lock().await.worker(&prefs, true).await?;
                        client.pixiv_authors(&word, cursor.as_deref()).await
                    })
                })
                .await;
            let _ = this.update(cx, |d, cx| {
                let form = &mut d.pixiv;
                match result {
                    Ok(page) => {
                        form.authors.extend(
                            page.user_previews
                                .into_iter()
                                .map(|p| p.user)
                                .filter(|user| user.id != 0 && media::is_pixiv(user.id)),
                        );
                        form.next = page.next_url.filter(|url| Some(url) != next.as_ref());
                        form.message = if form.authors.is_empty() {
                            "No matching authors.".into()
                        } else {
                            String::new()
                        };
                    }
                    Err(e) => form.message = e,
                }
                cx.notify();
            });
        }));
        cx.notify();
    }

    fn submit_pixiv(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        self.pixiv.clear_results();
        let value = self.pixiv.field().read(cx).value();
        let text = value.trim();
        let feed = match self.pixiv.mode {
            Mode::Works => self.pixiv.filter(cx).map(Feed::Search),
            Mode::Artwork => parse_id(text, "artworks")
                .map(Feed::Artwork)
                .ok_or_else(|| "Enter a Pixiv artwork ID or artwork URL.".into()),
            Mode::Author => {
                if let Some(id) = parse_id(text, "users") {
                    Ok(Feed::Artist(id))
                } else if text.is_empty()
                    || text.chars().all(|c| c.is_ascii_digit())
                    || text.contains("://")
                {
                    Err("Enter a name, Pixiv author ID or profile URL.".into())
                } else {
                    self.authors(text.into(), None, cx);
                    return;
                }
            }
        };
        match feed {
            Ok(feed) => {
                // Filters absent from the app API stay editable in the
                // local bar and apply to each subsequent page as it arrives.
                let local = if matches!(feed, Feed::Search(_)) {
                    [
                        self.pixiv.aspect,
                        self.pixiv.bookmarks,
                        self.pixiv.resolution,
                    ]
                    .into_iter()
                    .filter(|s| !s.is_empty())
                    .collect::<Vec<_>>()
                    .join(" ")
                } else {
                    String::new()
                };
                let continuous =
                    matches!(feed, Feed::Search(_)) && std::mem::take(&mut self.pixiv.continuous);
                self.open_feed(feed, w, cx);
                if continuous {
                    self.toggle_load_all(cx);
                }
                if !local.is_empty() {
                    self.restore_query(local, w, cx);
                }
            }
            Err(e) => {
                self.pixiv.message = e;
                cx.notify();
            }
        }
    }

    pub(super) fn pixiv_key(&mut self, key: &str, w: &mut Window, cx: &mut Context<Self>) {
        let field = self.pixiv.field().read(cx);
        if field.is_composing() {
            return;
        }
        let n = self.pixiv.suggestions.len();
        let selecting = n > 0 && field.focus_handle(cx).is_focused(w);
        match key {
            "escape" => self.close_search(w, cx),
            "tab" if selecting => self.choose_tag(self.pixiv.selected, false, w, cx),
            "down" | "up" if selecting => {
                self.pixiv.selected =
                    (self.pixiv.selected + if key == "down" { 1 } else { n - 1 }) % n;
                cx.notify();
            }
            "enter" => self.submit_pixiv(w, cx),
            _ => return,
        }
        w.prevent_default();
        cx.stop_propagation();
    }

    pub(super) fn pixiv_form(&self, cx: &Context<Self>) -> Div {
        let f = &self.pixiv;
        let mut modes = row().gap_1().flex_wrap();
        for (mode, label) in [
            (Mode::Works, "Tags & keywords"),
            (Mode::Artwork, "Artwork ID"),
            (Mode::Author, "Author"),
        ] {
            modes = modes.child(choice(label, f.mode == mode, cx).child(label).on_click(
                cx.listener(move |d, _, w, cx| {
                    if d.pixiv.mode == mode {
                        return;
                    }
                    d.pixiv.mode = mode;
                    d.pixiv.clear_results();
                    d.pixiv.lookup.update(cx, |s, cx| s.set_value("", w, cx));
                    d.pixiv.field().update(cx, |s, cx| s.focus(w, cx));
                    d.complete_pixiv(cx);
                    cx.notify();
                }),
            ));
        }
        let mut body = div()
            .id("pixiv-form")
            .key_context("PixivForm")
            .on_action(cx.listener(|d, _: &Submit, w, cx| d.pixiv_key("enter", w, cx)))
            .on_action(cx.listener(|d, _: &Dismiss, w, cx| d.pixiv_key("escape", w, cx)))
            .occlude()
            .w(px(546.))
            .max_w(relative(0.94))
            .max_h(relative(0.92))
            .overflow_y_scroll()
            .rounded_xl()
            .shadow_lg()
            .bg(cx.theme().background)
            .p_5()
            .text_sm()
            .flex()
            .flex_col()
            .gap_3()
            .child(
                row()
                    .gap_2()
                    .child(
                        Icon::default()
                            .data(media::Provider::Pixiv.gallery_icon())
                            .size(px(21.))
                            .text_color(chrome::accent(cx)),
                    )
                    .child(
                        div()
                            .flex_1()
                            .text_lg()
                            .font_weight(FontWeight::SEMIBOLD)
                            .child("Pixiv search"),
                    )
                    .child(
                        Button::new("close-pixiv")
                            .ghost()
                            .icon(IconName::X)
                            .on_click(cx.listener(|d, _, w, cx| d.close_search(w, cx))),
                    ),
            )
            .child(modes)
            .child(
                row()
                    .gap_2()
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .when(!f.suggestions.is_empty(), |d| {
                                d.key_context("PixivSuggestions")
                                    .on_action(cx.listener(|d, _: &SelectTag, w, cx| {
                                        d.pixiv_key("tab", w, cx)
                                    }))
                                    .on_action(
                                        cx.listener(|d, _: &Up, w, cx| d.pixiv_key("up", w, cx)),
                                    )
                                    .on_action(
                                        cx.listener(|d, _: &Down, w, cx| {
                                            d.pixiv_key("down", w, cx)
                                        }),
                                    )
                            })
                            .child(Input::new(f.field()).cleanable(true)),
                    )
                    .child(
                        Button::new("submit-pixiv")
                            .primary()
                            .label(match f.mode {
                                Mode::Works => "Search",
                                Mode::Artwork => "Open artwork",
                                Mode::Author => "Find author",
                            })
                            .on_click(cx.listener(|d, _, w, cx| d.submit_pixiv(w, cx))),
                    ),
            );
        if !f.message.is_empty() {
            body = body.child(caption(f.message.clone(), cx));
        }
        if f.mode == Mode::Works {
            body = self.pixiv_filters(body, cx);
        } else if f.mode == Mode::Author {
            body = body.child(caption(
                "Search by name or open an author by ID or profile URL.",
                cx,
            ));
            for (i, author) in f.authors.iter().enumerate() {
                let id = author.id;
                let account = author.account.as_deref().unwrap_or_default();
                body = body.child(
                    choice(("pixiv-user", i), false, cx)
                        .child(
                            div()
                                .min_w_0()
                                .flex_1()
                                .text_ellipsis()
                                .child(format!("{}   @{account}", author.name)),
                        )
                        .child(caption(format!("#{id}"), cx))
                        .on_click(
                            cx.listener(move |d, _, w, cx| d.open_feed(Feed::Artist(id), w, cx)),
                        ),
                );
            }
            if f.next.is_some() {
                body = body.child(Button::new("more-authors").label("More authors").on_click(
                    cx.listener(|d, _, _, cx| {
                        let word = d.pixiv.lookup.read(cx).value().trim().to_string();
                        let next = d.pixiv.next.take();
                        d.authors(word, next, cx);
                    }),
                ));
            }
        } else {
            body = body.child(caption(
                "Paste an artwork ID or a pixiv.net/artworks/… link.",
                cx,
            ));
        }
        div()
            .absolute()
            .inset_0()
            .flex()
            .items_center()
            .justify_center()
            .child(
                div()
                    .id("pixiv-backdrop")
                    .absolute()
                    .inset_0()
                    .occlude()
                    .bg(rgba(0x03081866))
                    .on_click(cx.listener(|d, _, w, cx| d.close_search(w, cx))),
            )
            .child(body)
    }

    fn pixiv_filters(&self, mut body: Stateful<Div>, cx: &Context<Self>) -> Stateful<Div> {
        let f = &self.pixiv;
        let tag_label = |tag: &Tag| match tag
            .translated_name
            .as_deref()
            .filter(|s| !s.is_empty() && *s != tag.name)
        {
            Some(name) => format!("{}  ·  {name}", tag.name),
            None => tag.name.clone(),
        };
        if !f.suggestions.is_empty() {
            let mut list = div()
                .flex()
                .flex_col()
                .gap_1()
                .child(caption("Pixiv tags    ↑ ↓ to choose   ·   Tab to add", cx));
            for (i, tag) in f.suggestions.iter().enumerate() {
                list = list.child(
                    row()
                        .gap_1()
                        .child(
                            choice(("include", i), f.selected == i, cx)
                                .flex_1()
                                .min_w_0()
                                .child(div().text_ellipsis().child(tag_label(tag)))
                                .on_click(
                                    cx.listener(move |d, _, w, cx| d.choose_tag(i, false, w, cx)),
                                ),
                        )
                        .child(
                            choice(("exclude", i), false, cx)
                                .child("− Exclude")
                                .on_click(
                                    cx.listener(move |d, _, w, cx| d.choose_tag(i, true, w, cx)),
                                ),
                        ),
                );
            }
            body = body.child(list);
        }
        if !f.tags.is_empty() {
            let mut tags = row().flex_wrap().gap_1();
            for (i, (tag, exclude)) in f.tags.iter().enumerate() {
                tags = tags.child(
                    choice(("remove", i), true, cx)
                        .max_w_full()
                        .when(*exclude, |d| {
                            d.text_color(rgb(0xde586a)).bg(rgba(0xde586a20))
                        })
                        .child(div().text_ellipsis().child(format!(
                            "{}{}   ×",
                            if *exclude { "− " } else { "" },
                            tag_label(tag)
                        )))
                        .on_click(cx.listener(move |d, _, _, cx| {
                            d.pixiv.tags.remove(i);
                            cx.notify();
                        })),
                );
            }
            body = body.child(tags);
        }
        macro_rules! options {
            ($label:literal,$field:ident,[$(($value:expr,$name:literal)),+]) => {{
                let mut controls = row().gap_1().flex_wrap().child(caption($label,cx).w(px(76.)));
                $(
                    controls = controls.child(choice($name,f.$field==$value,cx).child($name)
                        .on_click(cx.listener(|d,_,_,cx| {
                            let old_target = d.pixiv.target;
                            d.pixiv.$field = $value;
                            if d.pixiv.target != old_target {
                                d.pixiv.clear_results();
                                d.complete_pixiv(cx);
                            }
                            cx.notify();
                        })));
                )+
                controls
            }}
        }
        use SearchTarget::*;
        use SortOption::*;
        body = body
            .child(caption(
                "Selected tags use their original names. You can also type A OR B or A -B.",
                cx,
            ))
            .child(div().h(px(1.)).bg(cx.theme().border))
            .child(options!("Tags", any, [(false, "All"), (true, "Any")]))
            .child(options!(
                "Match",
                target,
                [
                    (PartialMatchForTags, "Partial tags"),
                    (ExactMatchForTags, "Exact tags"),
                    (TitleAndCaption, "Title & caption")
                ]
            ))
            .child(options!(
                "Sort",
                sort,
                [
                    (DateDesc, "Newest"),
                    (DateAsc, "Oldest"),
                    (PopularDesc, "Popular · Premium")
                ]
            ))
            .child(
                row()
                    .gap_2()
                    .child(caption("Posted", cx).w(px(72.)))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .child(Input::new(&f.start).cleanable(true)),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .child(Input::new(&f.end).cleanable(true)),
                    ),
            );
        macro_rules! toggle {
            ($label:literal,$field:ident) => {
                row().justify_between().child($label).child(
                    gpui_kit::component::switch::Switch::new($label)
                        .small()
                        .color(chrome::accent(cx))
                        .checked(f.$field)
                        .on_click(cx.listener(|d, on: &bool, _, cx| {
                            d.pixiv.$field = *on;
                            cx.notify();
                        })),
                )
            };
        }
        body.child(toggle!("Include translated tags", translated))
            .child(toggle!("Include plain keyword results", merge))
            .child(toggle!("Hide AI-generated works", hide_ai))
            .child(toggle!("Continuously load all pages", continuous))
            .child(div().h(px(1.)).bg(cx.theme().border))
            .child(caption("Filter loaded results locally", cx))
            .child(options!(
                "Shape",
                aspect,
                [
                    ("", "All shapes"),
                    ("is:portrait", "Portrait"),
                    ("is:landscape", "Landscape"),
                    ("ratio:1", "Square")
                ]
            ))
            .child(options!(
                "Bookmarks",
                bookmarks,
                [
                    ("", "Any count"),
                    ("bookmarks:>=100", "100+"),
                    ("bookmarks:>=1000", "1k+"),
                    ("bookmarks:>=10000", "10k+")
                ]
            ))
            .child(options!(
                "Resolution",
                resolution,
                [
                    ("", "All sizes"),
                    ("pixels:>=1000000", "1 MP+"),
                    ("pixels:>=4000000", "4 MP+"),
                    ("pixels:>=8000000", "8 MP+")
                ]
            ))
    }
}

#[cfg(test)]
mod tests {
    use super::{parse_id, Feed, SearchTarget, SortOption, Tag};
    use gpui_kit::{Focusable, TestAppContext};

    #[test]
    fn parses_only_native_ids_and_matching_pixiv_links() {
        assert_eq!(parse_id(" 45 ", "artworks"), Some(45));
        assert_eq!(
            parse_id("https://www.pixiv.net/en/artworks/123?x=y", "artworks"),
            Some(123)
        );
        assert_eq!(parse_id("https://pixiv.net/users/51", "users"), Some(51));
        for invalid in [
            "0",
            "https://other.test/users/52",
            "https://pixiv.net/artworks/50",
            "9223372036854775808",
        ] {
            assert_eq!(parse_id(invalid, "users"), None);
        }
    }

    #[gpui_kit::test]
    fn remote_form_is_independent_and_submits_original_names(cx: &mut TestAppContext) {
        let (view, cx) = super::super::tests::window(cx);
        cx.run_until_parked();
        cx.update(|w, cx| {
            view.update(cx, |d, cx| {
                assert_eq!(
                    d.browser.feed,
                    Some(Feed::Twitter(
                        pixiv_manager::twitter::TwitterFeedMode::ForYou
                    ))
                );
                d.restore_query("#local views:>1".into(), w, cx);
                d.open_pixiv(w, cx);
                assert!(d.pixiv.query.read(cx).value().is_empty());
                assert!(d.pixiv.request.is_none());
                d.pixiv.suggestions.push(Tag {
                    name: "猫".into(),
                    translated_name: Some("cat".into()),
                });
            })
        });
        cx.run_until_parked();
        cx.update(|w, cx| {
            let d = view.read(cx);
            assert!(d.pixiv.query.read(cx).focus_handle(cx).is_focused(w));
            assert_eq!(d.pixiv.suggestions.len(), 1);
        });
        cx.simulate_keystrokes("tab");
        cx.update(|w, cx| {
            view.update(cx, |d, cx| {
                assert_eq!(d.input.read(cx).value(), "#local views:>1");
                assert_eq!(d.pixiv.tags.len(), 1);
                for (name, excluded) in [("犬", false), ("鳥", true)] {
                    d.pixiv.suggestions.push(Tag {
                        name: name.into(),
                        translated_name: None,
                    });
                    d.choose_tag(0, excluded, w, cx);
                }
                assert_eq!(d.pixiv.filter(cx).unwrap().word, "猫 犬 -鳥");
                d.pixiv.any = true;
                d.pixiv
                    .start
                    .update(cx, |s, cx| s.set_value("2025-02-29", w, cx));
                assert!(d.pixiv.filter(cx).is_err());
                d.pixiv
                    .start
                    .update(cx, |s, cx| s.set_value("2024-01-01", w, cx));
                d.pixiv
                    .end
                    .update(cx, |s, cx| s.set_value("2023-12-31", w, cx));
                assert!(d.pixiv.filter(cx).is_err());
                d.pixiv.end.update(cx, |s, cx| s.set_value("", w, cx));
                d.pixiv.sort = SortOption::PopularDesc;
                d.pixiv.target = SearchTarget::ExactMatchForTags;
                d.pixiv.hide_ai = true;
                d.pixiv.aspect = "is:portrait";
                d.pixiv.bookmarks = "bookmarks:>=100";
            })
        });
        cx.simulate_keystrokes("enter");
        cx.update(|_, cx| {
            view.update(cx, |d, cx| {
                let Some(Feed::Search(ref filter)) = d.browser.feed else {
                    panic!("missing search request")
                };
                assert_eq!(filter.word, "(猫 OR 犬) -鳥");
                assert_eq!(filter.search_ai_type, Some(0));
                assert_eq!(filter.sort, Some(SortOption::PopularDesc));
                assert_eq!(filter.search_target, Some(SearchTarget::ExactMatchForTags));
                assert_eq!(d.input.read(cx).value(), "is:portrait bookmarks:>=100");
                assert!(d.editor.panel.is_none());
            })
        });
    }
}
