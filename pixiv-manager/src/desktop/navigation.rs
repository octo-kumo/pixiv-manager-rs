//! Image-space geometry for both the full-size canvas and the zoom map.
use super::*;

#[derive(Default)]
pub(super) struct History {
    pub back: Vec<PageKey>,
    pub forward: Vec<PageKey>,
}

#[derive(Clone, Copy)]
pub(super) enum Drag {
    Canvas(Point<Pixels>),
    Map(Point<Pixels>),
}

#[derive(Clone, Copy)]
struct Map {
    origin: Point<Pixels>,
    size: Size<Pixels>,
    visible: Bounds<Pixels>,
    scale: f32,
}

impl Desktop {
    pub(super) fn follow_history(&mut self, back: bool, w: &mut Window, cx: &mut Context<Self>) {
        let Some((i, page)) = self.viewer else { return };
        let (from, to) = if back {
            (&mut self.history.back, &mut self.history.forward)
        } else {
            (&mut self.history.forward, &mut self.history.back)
        };
        while let Some(key) = from.pop() {
            if let Some(next) = self.hits.iter().position(|h| h.key.id == key.id) {
                to.push(PageKey {
                    id: self.hits[i].key.id,
                    page,
                });
                let pages = self.page_list(next);
                let p = if pages.contains(&key.page) {
                    key.page
                } else {
                    pages[0]
                };
                self.open_page(next, p, w, cx);
                break;
            }
        }
    }

    pub(super) fn viewport(&self, window: &Window) -> (f32, f32, f32) {
        let size = window.viewport_size();
        let width = f32::from(size.width);
        let sidebar = if self.inspector {
            (width * 0.28).clamp(272., 354.).min(width * 0.5)
        } else {
            0.
        };
        (
            (width - sidebar).max(1.),
            f32::from(size.height).max(1.),
            sidebar,
        )
    }

    pub(super) fn zoom_by(&mut self, factor: f32, pointer: Option<Point<Pixels>>, window: &Window) {
        let (w, h, _) = self.viewport(window);
        let new = (self.zoom * factor).clamp(1., 20.);
        let center = point(px(w * 0.5), px(h * 0.5));
        let delta = pointer.unwrap_or(center) - center;
        let scale = new / self.zoom;
        self.pan = point(
            delta.x + (self.pan.x - delta.x) * scale,
            delta.y + (self.pan.y - delta.y) * scale,
        );
        self.zoom = new;
        self.bound_pan(window);
    }

    fn image_extent(&self, w: f32, h: f32) -> (f32, f32) {
        let (iw, ih) = self.image_size.unwrap_or((w, h));
        let fit = (w / iw).min(h / ih) * self.zoom;
        (iw * fit, ih * fit)
    }
    pub(super) fn bound_pan(&mut self, window: &Window) {
        let (w, h, _) = self.viewport(window);
        let (iw, ih) = self.image_extent(w, h);
        let x = px(((iw - w) * 0.5).max(0.));
        let y = px(((ih - h) * 0.5).max(0.));
        self.pan.x = self.pan.x.clamp(-x, x);
        self.pan.y = self.pan.y.clamp(-y, y);
    }

    fn map(&self, window: &Window) -> Map {
        let (w, h, _) = self.viewport(window);
        let (iw, ih) = self.image_extent(w, h);
        let scale = (w.min(h) * 0.21).min(152.) / iw.max(ih);
        let origin = point(px(14.), px(h - ih * scale - 14.));
        let x = ((iw - w) * 0.5 - f32::from(self.pan.x)).max(0.);
        let y = ((ih - h) * 0.5 - f32::from(self.pan.y)).max(0.);
        Map {
            origin,
            scale,
            size: size(px(iw * scale), px(ih * scale)),
            visible: Bounds::new(
                point(px(x * scale), px(y * scale)),
                size(px(w.min(iw) * scale), px(h.min(ih) * scale)),
            ),
        }
    }
    fn move_map(&mut self, at: Point<Pixels>, offset: Point<Pixels>, w: &Window) {
        let map = self.map(w);
        let delta = map.origin + point(map.size.width * 0.5, map.size.height * 0.5) - at + offset;
        self.pan = point(delta.x / map.scale, delta.y / map.scale);
        self.bound_pan(w);
    }
    pub(super) fn drag_image(&mut self, e: &MouseMoveEvent, w: &Window, cx: &mut Context<Self>) {
        if e.pressed_button != Some(MouseButton::Left) {
            self.drag = None;
            return;
        }
        match self.drag {
            Some(Drag::Canvas(last)) => {
                self.drag = Some(Drag::Canvas(e.position));
                self.pan += e.position - last;
                self.bound_pan(w);
            }
            Some(Drag::Map(offset)) => self.move_map(e.position, offset, w),
            None => return,
        }
        cx.notify();
    }
    pub(super) fn minimap(
        &self,
        source: ImageSource,
        w: &Window,
        cx: &Context<Self>,
    ) -> impl IntoElement {
        let map = self.map(w);
        let visible = map.visible;
        div()
            .id("zoom-map")
            .absolute()
            .left(map.origin.x)
            .top(map.origin.y)
            .w(map.size.width)
            .h(map.size.height)
            .bg(rgb(0x111317))
            .shadow_lg()
            .cursor_pointer()
            .child(
                img(source)
                    .image_cache(&self.pages)
                    .absolute()
                    .size_full()
                    .object_fit(ObjectFit::Contain),
            )
            .child(
                div()
                    .absolute()
                    .inset_0()
                    .border_1()
                    .border_color(rgba(0xffffff99)),
            )
            .child(
                div()
                    .absolute()
                    .left(visible.origin.x)
                    .top(visible.origin.y)
                    .w(visible.size.width)
                    .h(visible.size.height)
                    .border_2()
                    .border_color(rgb(0xffffff))
                    .bg(rgba(0x4bafff44))
                    .shadow_md(),
            )
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |d, e: &MouseDownEvent, w, cx| {
                    let local = e.position - map.origin;
                    let offset = if visible.contains(&local) {
                        local - visible.center()
                    } else {
                        Point::default()
                    };
                    d.drag = Some(Drag::Map(offset));
                    d.move_map(e.position, offset, w);
                    cx.stop_propagation();
                    cx.notify()
                }),
            )
    }
}

impl Desktop {
    pub(super) fn shortcut_list(&self, cx: &Context<Self>) -> impl IntoElement {
        use gpui_kit::component::kbd::Kbd;
        use pixiv_manager::platform::primary_shortcut;
        let mut panel = div()
            .w(px(376.))
            .max_h(relative(0.92))
            .id("keys")
            .overflow_y_scroll()
            .rounded_lg()
            .bg(cx.theme().background)
            .shadow_lg()
            .p_4()
            .text_sm();
        for (title, keys) in [
            (
                "Viewer",
                vec![
                    ("←  →".into(), "Previous or next page"),
                    (primary_shortcut("← / →"), "Previous or next artwork"),
                    ("Alt+← / →".into(), "Back or forward in history"),
                    ("Home / End".into(), "First or last page"),
                    ("+ / − / 0".into(), "Zoom in, out or fit"),
                    ("I".into(), "Toggle details"),
                    ("F".into(), "Toggle fullscreen"),
                ],
            ),
            (
                "Gallery",
                vec![
                    (primary_shortcut("F"), "Focus search"),
                    (primary_shortcut("+ / − / 0"), "Resize or reset tiles"),
                    (primary_shortcut("click"), "Select a tile"),
                    (primary_shortcut("Shift+click"), "Select a range"),
                    ("Shift+click".into(), "Bookmark and download"),
                    ("F3".into(), "Rendering diagnostics"),
                ],
            ),
        ] {
            panel = panel.child(div().mb_2().font_weight(FontWeight::SEMIBOLD).child(title));
            for (key, action) in keys {
                panel = panel.child(
                    chrome::row()
                        .mb_1()
                        .justify_between()
                        .child(action)
                        .child(Kbd::label(key)),
                );
            }
        }
        div()
            .id("shortcuts")
            .absolute()
            .inset_0()
            .occlude()
            .bg(rgba(0x00000070))
            .flex()
            .justify_center()
            .items_center()
            .child(panel.child(chrome::caption("F1 or Esc to close", cx).mt_2()))
            .on_click(cx.listener(|d, _, _, cx| {
                d.shortcuts = false;
                cx.notify()
            }))
    }
}
