//! Display-only edits. Local pages and cached originals can be mixed in one post.
use super::*;
use gpui_kit::component::Disableable;
use pixiv_manager::viewer_tools::{self, MergeAxis, ViewTransform, MERGED_SLOT};

#[derive(Default)]
pub(super) struct State {
    pub rendered: Option<Arc<RenderImage>>,
    generation: u64,
    busy: bool,
    waiting: bool,
    current: ViewTransform,
    hint: Option<MergeAxis>,
    // A negative result is worth caching too. Changing pages should never
    // require decoding every piece just to rediscover the same seam.
    checked: Option<(u64, usize, Option<MergeAxis>)>,
    pub message: String,
}

impl State {
    pub(super) fn close(&mut self, cx: &mut App) {
        if self.busy || self.waiting || self.rendered.is_some() {
            self.reset(cx);
        }
    }

    fn reset(&mut self, cx: &mut App) {
        if let Some(image) = self.rendered.take() {
            cx.drop_image(image, None);
        }
        // Invalidate any merge or rotation still running in the background.
        *self = Self {
            generation: self.generation + 1,
            checked: self.checked,
            ..Default::default()
        };
    }
}

#[derive(Clone, Copy)]
pub(super) enum Edit {
    Turn(i8),
    Merge(MergeAxis),
    Reset,
}

enum Source {
    Local(std::path::PathBuf),
    Cached(Arc<Image>),
}

impl Source {
    fn decode(&self) -> Result<::image::RgbaImage, String> {
        match self {
            Self::Local(path) => ::image::open(path)
                .map(|im| im.into_rgba8())
                .map_err(|e| e.to_string()),
            Self::Cached(image) => viewer_tools::decode(&image.bytes),
        }
    }
}

impl Desktop {
    /// Whether every page of the open post can feed a transform already.
    pub(super) fn pieces_available(&self, i: usize) -> bool {
        let id = self.hits[i].key.id;
        self.page_list(i)
            .iter()
            .all(|&p| self.transform_source(id, p).is_some())
    }

    fn transform_source(&self, id: u64, page: usize) -> Option<Source> {
        if let Some(file) = self.files(id).and_then(|f| f.get(&page)) {
            return Some(Source::Local(file.clone()));
        }
        self.browser
            .originals
            .iter()
            .find(|(key, _)| key.id == id && key.page == page)
            .map(|(_, im)| Source::Cached(im.clone()))
    }

    // A preloaded page may complete before or after the transform preferences.
    // Run seam detection only once all pieces are present. An explicit merge
    // also requests missing pieces when automatic preload is disabled.
    pub(super) fn pieces_ready(&mut self, id: u64, failed: bool, cx: &mut Context<Self>) {
        let Some((i, _)) = self.viewer else { return };
        if self.hits[i].key.id != id || !self.transform.waiting {
            return;
        }
        if failed && self.transform.current.merge.is_some() {
            self.transform.message = "Could not load all pages".into();
            self.transform.waiting = false;
        } else if self
            .page_list(i)
            .iter()
            .all(|&p| self.transform_source(id, p).is_some())
        {
            self.apply_transform(None, cx);
        }
        cx.notify();
    }

    pub(super) fn apply_transform(&mut self, edit: Option<Edit>, cx: &mut Context<Self>) {
        let Some((i, page)) = self.viewer else { return };
        let id = self.hits[i].key.id;
        let twitter = media::is_twitter(id);
        if edit.is_none() {
            self.transform.reset(cx);
        } else {
            self.transform.generation += 1;
        }
        let generation = self.transform.generation;
        if twitter && !self.preferences.twitter_viewer_tools {
            return;
        }
        let Some(source) = self.transform_source(id, page) else {
            return;
        };
        let pages = self.page_list(i);
        let split = twitter && (2..=8).contains(&pages.len());
        let parts = if split {
            pages
                .iter()
                .map(|&p| self.transform_source(id, p))
                .collect::<Option<Vec<_>>>()
        } else {
            None
        };
        let missing = split && parts.is_none();
        let checked = self
            .transform
            .checked
            .filter(|(work, count, _)| *work == id && *count == pages.len());
        self.transform.busy = true;
        self.transform.waiting = false;
        self.transform.message.clear();
        cx.notify();
        cx.spawn(async move |this, cx| {
            let result = cx
                .background_executor()
                .spawn(async move {
                    let state = if let Some(change) = edit {
                        viewer_tools::edit(id, |state| match change {
                            Edit::Turn(turn) => state.rotate(
                                if state.merge.is_some() {
                                    MERGED_SLOT
                                } else {
                                    page
                                },
                                turn,
                            ),
                            Edit::Merge(axis) => state.toggle_merge(axis),
                            Edit::Reset => *state = ViewTransform::default(),
                        })?
                    } else {
                        viewer_tools::load().remove(&id).unwrap_or_default()
                    };
                    let slot = if state.merge.is_some() {
                        MERGED_SLOT
                    } else {
                        page
                    };
                    let rotation = state.rotation(slot);
                    let mut hint = checked.and_then(|(_, _, hint)| hint);
                    let pixels = if let Some(parts) =
                        parts.filter(|_| state.merge.is_some() || checked.is_none())
                    {
                        let images = parts
                            .iter()
                            .map(Source::decode)
                            .collect::<Result<Vec<_>, _>>()?;
                        if let Some(axis) = state.merge {
                            Some(viewer_tools::combine(&images, axis))
                        } else {
                            hint = viewer_tools::detect_split(&images);
                            if rotation != 0 {
                                Some(source.decode()?)
                            } else {
                                None
                            }
                        }
                    } else if rotation != 0 && state.merge.is_none() {
                        Some(source.decode()?)
                    } else {
                        None
                    };
                    let image = pixels
                        .map(|pixels| gallery::texture(viewer_tools::rotate(pixels, rotation)));
                    Ok::<_, String>((state, image, hint))
                })
                .await;
            let _ = this.update(cx, |this, cx| {
                if this.transform.generation != generation {
                    return;
                }
                this.transform.busy = false;
                match result {
                    Ok((state, image, hint)) => {
                        if let Some(old) = this.transform.rendered.take() {
                            cx.drop_image(old, None);
                        }
                        let merge = state.merge.is_some();
                        this.transform.current = state;
                        this.transform.rendered = image;
                        if split && !missing && !merge {
                            this.transform.checked = Some((id, pages.len(), hint));
                        }
                        this.transform.hint = if merge { None } else { hint };
                        if missing && this.viewer.is_some_and(|(n, _)| this.hits[n].key.id == id) {
                            this.transform.waiting = true;
                            if merge {
                                let (n, _) = this.viewer.unwrap();
                                for p in pages {
                                    if this.transform_source(id, p).is_none() {
                                        this.request_original(n, PageKey { id, page: p }, cx);
                                    }
                                }
                            }
                            this.pieces_ready(id, false, cx);
                        }
                    }
                    Err(e) => this.transform.message = e,
                }
                cx.notify()
            });
        })
        .detach();
    }

    pub(super) fn transform_controls(
        &self,
        key: PageKey,
        count: usize,
        cx: &mut Context<Self>,
    ) -> Div {
        let twitter = media::is_twitter(key.id);
        let mut controls = if twitter {
            viewer::glass(cx)
        } else {
            chrome::row()
        };
        let state = &self.transform;
        let pending = state.waiting && state.current.merge.is_some();
        let button = |label: &'static str, icon, action| {
            Button::new(label)
                .small()
                .ghost()
                .icon(icon)
                .accessibility_label(label)
                .tooltip(label)
                .disabled(state.busy)
                .on_click(cx.listener(move |d, _, _, cx| d.apply_transform(Some(action), cx)))
        };
        if twitter && (2..=8).contains(&count) {
            for (label, icon, axis) in [
                (
                    "Combine side by side",
                    IconName::Columns2,
                    MergeAxis::Horizontal,
                ),
                ("Combine vertically", IconName::Rows2, MergeAxis::Vertical),
            ] {
                let active = state.current.merge == Some(axis);
                controls = controls.child(
                    button(label, icon, Edit::Merge(axis))
                        .selected(active)
                        .loading(pending && active)
                        .when(active, |b| b.tooltip("Undo combine"))
                        .when(state.hint == Some(axis), |b| {
                            b.outline()
                                .label("Combine")
                                .tooltip("Detected split image · click to combine")
                        }),
                );
            }
            controls = controls.child(div().h(px(14.)).w(px(1.)).bg(cx.theme().border));
        }
        controls = controls
            .child(button(
                "Rotate left 90°",
                IconName::RotateCcw,
                Edit::Turn(-1),
            ))
            .child(button(
                "Rotate right 90°",
                IconName::RotateCw,
                Edit::Turn(1),
            ));
        if !state.current.is_identity() {
            controls = controls.child(button("Reset all edits", IconName::RefreshCw, Edit::Reset));
        }
        if !twitter {
            return controls;
        }
        div()
            .flex()
            .flex_col()
            .items_end()
            .gap_1()
            .when(!state.message.is_empty(), |d| {
                d.child(viewer::glass(cx).text_xs().child(state.message.clone()))
            })
            .child(controls)
    }
}
