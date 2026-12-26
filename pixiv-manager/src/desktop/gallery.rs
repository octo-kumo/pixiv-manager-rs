//! Prioritize the visible range. There is no unbounded work queue — a
//! changed viewport replaces the prefetch range before any more dispatch.
use super::*;
use pixiv_manager::{
    app::services::{online::Session, thumbnail_source_url},
    image::cache::ImageCache,
};
use std::{collections::HashMap, ops::Range, path::PathBuf};

#[derive(Clone)]
pub(super) struct Tile {
    pub image: Arc<RenderImage>,
    pub dimensions: (u32, u32),
    pub blurred: Option<Arc<RenderImage>>,
    pub average: [u8; 3],
}
type Key = (PageKey, u32, bool);
pub(super) struct Gallery {
    ready: lru::LruCache<Key, Option<Tile>>,
    pending: HashSet<Key>,
    generation: u64,
    pub(super) network: Arc<tokio::sync::Mutex<Session>>,
    last: usize,
    direction: bool,
    pub cols: usize,
    pub visible: Vec<Range<usize>>,
    pub cursor: Option<usize>,
    pub keyboard_cursor: bool,
    pub selection: HashSet<u64>,
    /// Selected works still downloading before one clipboard copy.
    pub copy: Option<Vec<u64>>,
    pub copy_status: String,
    pub menu: Option<(usize, Point<Pixels>)>,
    pub hits: u64,
    pub misses: u64,
    pub bytes: u64,
    pub clock: FrameClock,
}
impl Default for Gallery {
    fn default() -> Self {
        Self {
            ready: lru::LruCache::unbounded(),
            pending: Default::default(),
            generation: 0,
            network: Default::default(),
            last: 0,
            direction: true,
            cols: 1,
            visible: Vec::new(),
            cursor: None,
            keyboard_cursor: false,
            selection: Default::default(),
            copy: None,
            copy_status: String::new(),
            menu: None,
            hits: 0,
            misses: 0,
            bytes: 0,
            clock: Default::default(),
        }
    }
}

impl Gallery {
    pub fn invalidate(&mut self, cx: &mut Context<Desktop>) {
        while let Some((_, tile)) = self.ready.pop_lru() {
            if let Some(tile) = tile {
                cx.drop_image(tile.image, None);
                if let Some(blurred) = tile.blurred {
                    cx.drop_image(blurred, None);
                }
            }
        }
    }

    pub fn retry_missing(&mut self) {
        self.generation += 1;
        let absent: Vec<_> = self
            .ready
            .iter()
            .filter_map(|(&k, t)| t.is_none().then_some(k))
            .collect();
        for key in absent {
            self.ready.pop(&key);
        }
    }
}

pub(super) fn texture(mut rgba: ::image::RgbaImage) -> Arc<RenderImage> {
    for p in rgba.pixels_mut() {
        p.0.swap(0, 2)
    }
    Arc::new(RenderImage::new(vec![::image::Frame::new(rgba)]))
}

fn decode(
    path: PathBuf,
    side: u32,
    blur: bool,
    cache: Option<&pixiv_manager::image::segments::Previews>,
) -> Option<(Tile, u64)> {
    if let Some(bytes) =
        cache.and_then(|cache| intelligence::indexer::packed_preview(cache, &path, side > 480))
    {
        if let Ok(image) = ::image::load_from_memory_with_format(&bytes, ::image::ImageFormat::WebP)
        {
            return Some(tile(image, bytes.len() as u64, side, blur));
        }
    }
    let size = path.metadata().ok()?.len();
    let mut reader = ::image::ImageReader::open(path)
        .ok()?
        .with_guessed_format()
        .ok()?;
    let mut limit = ::image::Limits::default();
    limit.max_alloc = Some(384 << 20);
    reader.limits(limit);
    let source = reader.decode().ok()?;
    Some(tile(source, size, side, blur))
}
fn tile(source: ::image::DynamicImage, size: u64, side: u32, blur: bool) -> (Tile, u64) {
    let thumb = if source.width().max(source.height()) <= side {
        source
    } else {
        source.thumbnail(side, side)
    };
    let small = thumb.thumbnail(24, 24).to_rgba8();
    let mut average = [0u32; 3];
    for p in small.pixels() {
        for (a, v) in average.iter_mut().zip(p.0) {
            *a += v as u32
        }
    }
    let average = average.map(|v| (v / (small.width() * small.height()).max(1)) as u8);
    let blurred = blur.then(|| {
        // Blur the square cover crop. Opaque pixels prevent transparent PNG
        // areas from exposing the underlying, unblurred artwork.
        let mut cover = thumb
            .resize_to_fill(24, 24, ::image::imageops::FilterType::Triangle)
            .to_rgba8();
        for pixel in cover.pixels_mut() {
            let [r, g, b, a] = pixel.0;
            let [r, g, b] =
                [r, g, b].map(|v| ((v as u16 * a as u16 + 40 * (255 - a as u16)) / 255) as u8);
            pixel.0 = [r, g, b, 255];
        }
        texture(::image::imageops::blur(&cover, 2.2))
    });
    (
        Tile {
            dimensions: (thumb.width(), thumb.height()),
            image: texture(thumb.into_rgba8()),
            blurred,
            average,
        },
        size,
    )
}
impl Desktop {
    pub(super) fn prepare_tiles(
        &mut self,
        range: Range<usize>,
        cols: usize,
        cx: &mut Context<Self>,
    ) -> Vec<Option<Tile>> {
        // Trigger from the visible range, including keyboard navigation and
        // pages too short to scroll. Pending requests and cursors are guarded
        // in browse. Never start another request on the old rows during a swap.
        self.check_pagination(self.hits.len().div_ceil(cols).saturating_sub(range.end), cx);
        let settings = self.preferences.clone();
        let state = &mut self.gallery;
        let high = settings.high_res_thumbnails;
        // Small tiles on a large monitor can outnumber the normal LRU.
        // Scale their texture budget down and never evict the visible rows.
        let side = match (self.grid, high) {
            (..=160, false) => 240,
            (..=160, true) => 400,
            (_, false) => 480,
            (_, true) => 800,
        };
        let budget = if high { 64 } else { 128 } * settings.memory_preset.cache_budget_multiplier();
        let limit = (budget * if self.grid <= 160 { 4 } else { 1 }).max(range.len() * cols);
        let distance = range.start.abs_diff(state.last);
        if distance > 0 {
            state.direction = range.start > state.last;
        }
        state.last = range.start;
        let start = range.start * cols;
        let end = (range.end * cols).min(self.hits.len());
        // Keep disjoint layout requests separate. A keyboard jump can
        // measure a row far away from the new viewport.
        if start < end {
            state.visible.push(start..end);
        }
        let mut visible = vec![None; end.saturating_sub(start)];
        let ahead = if distance > 3 { 1 } else { 3 };
        let before = start.saturating_sub(cols * if state.direction { 1 } else { ahead });
        let after = (end + cols * if state.direction { ahead } else { 1 }).min(self.hits.len());
        let mut missing = Vec::new();
        for i in (start..end)
            .chain(end..after)
            .chain((before..start.min(self.hits.len())).rev())
            .take(limit)
        {
            let hit = &self.hits[i];
            let work = &self.library.catalog.documents[hit.row].work;
            let key = (hit.key, side, settings.blur_r18 && work.is_r18());
            if let Some(tile) = state.ready.get(&key) {
                if let Some(tile) = tile {
                    if i >= start && i < end {
                        visible[i - start] = Some(tile.clone());
                        state.hits += 1;
                    }
                }
                continue;
            }
            if state.pending.len() >= 8 || !state.pending.insert(key) {
                continue;
            }
            state.misses += 1;
            let path = self.library.image(hit.key, false).or_else(|| {
                // Saved since the library was last scanned.
                let pages = self.browser.downloads.get(&hit.key.id)?;
                pages
                    .get(&hit.key.page)
                    .or_else(|| pages.values().next())
                    .cloned()
            });
            let url = if path.is_none() && self.browser.feed.is_some() {
                thumbnail_source_url(work, 400, high)
            } else {
                None
            };
            missing.push((key, path, url));
        }
        if missing.is_empty() {
            return visible;
        }
        // Decoding must not hold the active feed open across a page append.
        let generation = state.generation;
        let packed = self.library.packed.clone();
        let network = state.network.clone();
        let local = self.local_inventory().clone();
        cx.spawn(async move |this, cx| {
            let loaded = cx
                .background_executor()
                .spawn(async move {
                    use rayon::prelude::*;
                    let mut requests = Vec::new();
                    for ((key, _, _), _, url) in &missing {
                        if let Some(url) = url {
                            requests.push((key.id, url.clone()))
                        }
                    }
                    let mut remote = if requests.is_empty() {
                        HashMap::new()
                    } else {
                        // Only walk the bookmark library when the session
                        // initializes its shared cache, not for every batch.
                        let retained = || {
                            local
                                .catalog
                                .documents
                                .iter()
                                .filter(|d| d.bookmarked)
                                .filter_map(|d| thumbnail_source_url(&d.work, 400, high))
                                .map(|url| ImageCache::cache_key(&url))
                                .collect()
                        };
                        feeds::runtime().block_on(async {
                            let mut worker = network.lock().await.image_worker(&settings);
                            worker.previews(&settings, requests, retained).await
                        })
                    };
                    let jobs: Vec<_> = missing
                        .into_iter()
                        .map(|(key, path, _)| (key, path.or_else(|| remote.remove(&key.0.id))))
                        .collect();
                    jobs.into_par_iter()
                        .map(|(key, path)| {
                            (
                                key,
                                path.and_then(|path| decode(path, key.1, key.2, packed.as_deref())),
                            )
                        })
                        .collect::<Vec<_>>()
                })
                .await;
            let _ = this.update(cx, |this, cx| {
                let state = &mut this.gallery;
                for (key, tile) in loaded {
                    state.pending.remove(&key);
                    if state.generation == generation {
                        let tile = tile.map(|(tile, size)| {
                            state.bytes += size;
                            tile
                        });
                        state.ready.put(key, tile);
                    }
                }
                while state.ready.len() > limit {
                    if let Some((_, Some(tile))) = state.ready.pop_lru() {
                        cx.drop_image(tile.image, None);
                        if let Some(blurred) = tile.blurred {
                            cx.drop_image(blurred, None);
                        }
                    }
                }
                cx.notify()
            });
        })
        .detach();
        visible
    }
    pub(super) fn select_tile(
        &mut self,
        i: usize,
        mods: Modifiers,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if i >= self.hits.len() {
            return;
        }
        self.gallery.menu = None;
        self.gallery.keyboard_cursor = false;
        let id = self.hits[i].key.id;
        let primary = pixiv_manager::platform::primary_key(mods.control, mods.platform);
        if mods.shift && !primary {
            let hit = &self.hits[i];
            let marked = self
                .browser
                .marks
                .get(&id)
                .copied()
                .unwrap_or_else(|| self.library.catalog.documents[hit.row].bookmarked);
            if !marked {
                self.action(i, hit.key.page, feeds::Action::Bookmark(true), cx);
            } else if !self.downloaded(id) {
                self.action(i, hit.key.page, feeds::Action::Download, cx);
            }
            return;
        }
        self.gallery.copy_status.clear();
        if mods.shift {
            let anchor = self.gallery.cursor.unwrap_or(i).min(self.hits.len() - 1);
            for hit in &self.hits[anchor.min(i)..=anchor.max(i)] {
                self.gallery.selection.insert(hit.key.id);
            }
        } else if primary {
            if !self.gallery.selection.remove(&id) {
                self.gallery.selection.insert(id);
            }
        } else {
            self.gallery.cursor = Some(i);
            self.view_at(i, w, cx);
            return;
        }
        self.gallery.cursor = Some(i);
        self.focus.focus(w, cx);
        cx.notify();
    }
    /// Copy every page of the selected works as files. Works that are not
    /// on disk yet are downloaded first; the copy happens once all settle.
    pub(super) fn copy_selected(&mut self, cx: &mut Context<Self>) {
        if self.gallery.copy.is_some() || self.gallery.selection.is_empty() {
            return;
        }
        let mut ids = vec![];
        for (i, hit) in self.hits.iter().enumerate() {
            if self.gallery.selection.contains(&hit.key.id) {
                ids.push((i, hit.key.id));
            }
        }
        for &(i, _) in &ids {
            self.download_quietly(i, cx);
        }
        self.gallery.copy = Some(ids.into_iter().map(|(_, id)| id).collect());
        self.finish_copy();
        cx.notify()
    }

    pub(super) fn finish_copy(&mut self) {
        let Some(ids) = &self.gallery.copy else {
            return;
        };
        let waiting = ids.iter().filter(|&&id| self.browser.busy(id)).count();
        if waiting > 0 {
            self.gallery.copy_status = format!(
                "Downloading {waiting} artwork{} to copy…",
                if waiting == 1 { "" } else { "s" }
            );
            return;
        }
        let ids = self.gallery.copy.take().unwrap_or_default();
        let paths: Vec<_> = ids
            .iter()
            .filter_map(|&id| self.files(id))
            .flat_map(|files| files.values())
            .filter(|path| path.is_file())
            .cloned()
            .collect();
        let missing = ids.iter().filter(|&&id| !self.downloaded(id)).count();
        let status = match pixiv_manager::platform::clipboard::copy_files(&paths) {
            Ok(()) => {
                let mut status = format!(
                    "Copied {} image{}",
                    paths.len(),
                    if paths.len() == 1 { "" } else { "s" }
                );
                if missing > 0 {
                    status += &format!(" · {missing} could not be downloaded");
                }
                status
            }
            Err(_) if paths.is_empty() => "Could not download the selected artwork".into(),
            Err(e) => e,
        };
        // The header that shows the status disappears with the selection.
        if self.gallery.selection.is_empty() {
            self.notice = status;
        } else {
            self.gallery.copy_status = status;
        }
    }

    pub(super) fn queue_selected(&mut self, cx: &mut Context<Self>) {
        let hits = self.hits.clone();
        let selected = self.gallery.selection.clone();
        cx.spawn(async move |this, cx| {
            let result = cx
                .background_executor()
                .spawn(async move {
                    let ids: Vec<_> = hits
                        .iter()
                        .map(|h| h.key.id)
                        .filter(|id| selected.contains(id))
                        .collect();
                    io::library::edit_queue(|q| options::queue_works(q, ids.iter().copied()))
                })
                .await;
            let _ = this.update(cx, |this, cx| {
                match result {
                    Ok(q) => {
                        this.options.queue = q;
                        this.gallery.selection.clear();
                        this.options.section = "Downloads";
                        this.manage(manage::Action::Inspect, cx)
                    }
                    Err(e) => this.notice = e,
                }
                cx.notify()
            });
        })
        .detach()
    }
}

#[derive(Default)]
pub(super) struct FrameClock {
    last: Option<std::time::Instant>,
    samples: std::collections::VecDeque<f32>,
    pub fps: f32,
    frames: usize,
    pub show: bool,
    memory: pixiv_manager::platform::MemoryStats,
    sampled: Option<std::time::Instant>,
}
impl FrameClock {
    pub fn frame(&mut self) {
        let now = std::time::Instant::now();
        if let Some(last) = self.last.replace(now) {
            let elapsed = now.duration_since(last).as_secs_f32();
            if elapsed > 0.25 {
                self.samples.clear();
                self.frames = 0;
                self.fps = 0.;
                return;
            }
            self.samples.push_back(elapsed);
            if self.samples.len() > 120 {
                self.samples.pop_front();
            }
            self.fps = self.samples.len() as f32 / self.samples.iter().sum::<f32>().max(0.001);
            self.frames += 1;
            if self.show && self.frames >= 120 {
                log::info!("Gallery frame sample: {:.1} FPS", self.fps);
                self.frames = 0;
            }
        }
    }
}

pub(super) struct Overlay<'a> {
    pub work: &'a pixivj_rs::model::Illustration,
    pub side: f32,
    pub mixed: bool,
    pub average: [u8; 3],
    pub pages: usize,
    pub marked: bool,
    pub downloaded: bool,
    pub busy: bool,
}

fn compact_count(n: u64) -> String {
    match n {
        0..=999 => n.to_string(),
        1000..=999999 => format!("{:.1}k", n as f32 / 1000.),
        _ => format!("{:.1}m", n as f32 / 1000000.),
    }
}

impl Overlay<'_> {
    pub fn render(
        &self,
        settings: &pixiv_manager::app::state::Settings,
        view: WeakEntity<Desktop>,
    ) -> Div {
        use chrome::row;
        use pixiv_manager::app::state::GalleryTextStyle;
        let work = self.work;
        let rows = &settings.tile_rows;
        let small = self.side < 164.;
        let font = (settings.gallery_font_size.clamp(10, 22) as f32).min(self.side / 9.);
        let white = rgb(0xffffff);
        let icon = |name| Icon::new(name).size(px(13.));
        let chip = || {
            row()
                .gap_1()
                .bg(rgba(0x080e20aa))
                .h(px(21.))
                .px(px(5.))
                .rounded_md()
                .text_xs()
        };
        let mut overlay = div().absolute().inset_0().text_color(white);
        if rows.badges {
            let mut top = row()
                .absolute()
                .top(px(6.))
                .left(px(6.))
                .right(px(6.))
                .gap_1();
            if self.mixed {
                let provider = media::provider_of(work.id);
                top = top.child(
                    chip()
                        .w(px(21.))
                        .px_0()
                        .justify_center()
                        .child(Icon::default().data(provider.gallery_icon()).size(px(15.))),
                );
            }
            if self.marked || self.downloaded || self.busy {
                top = top.child(
                    chip()
                        .when(self.marked, |d| {
                            d.child(icon(IconName::BookmarkCheck).text_color(rgb(0xffbdd0)))
                        })
                        .when(self.downloaded, |d| {
                            d.child(icon(IconName::Download).text_color(rgb(0x87efd7)))
                        })
                        .when(self.busy, |d| d.child(icon(IconName::Hourglass))),
                );
            }
            top = top.child(div().flex_1());
            if work.is_r18() && !small {
                top = top.child(chip().bg(rgba(0xab2646e6)).child("R-18"));
            }
            if work.is_ai() && !small {
                top = top.child(chip().child("AI"));
            }
            if self.pages > 1 && (self.side >= 125. || !(self.marked && self.downloaded)) {
                top = top.child(
                    chip()
                        .child(icon(IconName::Layers))
                        .child(self.pages.to_string()),
                );
            }
            overlay = overlay.child(top);
        }
        let tint = rgb(u32::from_be_bytes([
            0,
            self.average[0] / 6,
            self.average[1] / 6,
            self.average[2] / 6,
        ]));
        let strip = |d: Div| match settings.gallery_text_style {
            GalleryTextStyle::Default => d,
            GalleryTextStyle::Background => d.bg(rgba(0x0b1022bc)),
            GalleryTextStyle::Invert => {
                let [r, g, b] = self.average.map(|v| 255 - v);
                d.text_color(rgb(u32::from_be_bytes([0, r, g, b])))
            }
        };
        let line = font + 9.;
        let mut base = row()
            .absolute()
            .bottom_0()
            .left_0()
            .right_0()
            .h(px(line))
            .px_2()
            .gap_1()
            .text_size(px(font));
        let author = work.user.as_ref().filter(|_| rows.author);
        let counts = rows.counts && (work.total_bookmarks.is_some() || work.total_view.is_some());
        let show_base = author.is_some() || counts;
        let title = work
            .title
            .as_deref()
            .map(str::trim)
            .filter(|t| rows.title && !t.is_empty());
        let base_height = if show_base { line } else { 0. };
        let caption_height = base_height + if title.is_some() { line } else { 0. };
        if caption_height > 0. && settings.gallery_text_style == GalleryTextStyle::Default {
            overlay = overlay.child(
                div()
                    .absolute()
                    .bottom_0()
                    .w_full()
                    .h(px(caption_height + line))
                    .bg(linear_gradient(
                        180.,
                        linear_color_stop(tint.opacity(0.), 0.),
                        linear_color_stop(tint.opacity(0.88), 1.),
                    )),
            );
        }
        if let Some(title) = title {
            overlay = overlay.child(strip(
                div()
                    .absolute()
                    .left_0()
                    .right_0()
                    .bottom(px(base_height))
                    .px_2()
                    .h(px(line))
                    .line_height(px(line))
                    .text_size(px(font))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_ellipsis()
                    .child(title.lines().next().unwrap_or_default().to_owned()),
            ));
        }
        if show_base {
            base = base.child(
                div()
                    .min_w_0()
                    .flex_1()
                    .flex()
                    .when_some(author, |d, author| {
                        let artist = author.id;
                        d.child(
                            div()
                                .id("tile-author")
                                .min_w_0()
                                .text_ellipsis()
                                .font_weight(FontWeight::SEMIBOLD)
                                .hover(|s| s.underline())
                                .child(author.name.clone())
                                .on_click(move |e, w, cx| {
                                    let mods = e.modifiers();
                                    if mods.shift
                                        || pixiv_manager::platform::primary_key(
                                            mods.control,
                                            mods.platform,
                                        )
                                    {
                                        return;
                                    }
                                    cx.stop_propagation();
                                    let _ = view.update(cx, |d, cx| {
                                        d.open_feed(Feed::Artist(artist), w, cx)
                                    });
                                }),
                        )
                    }),
            );
            if counts {
                if let Some(n) = work.total_bookmarks {
                    base = base
                        .child(icon(if media::is_pixiv(work.id) {
                            IconName::Star
                        } else {
                            IconName::Heart
                        }))
                        .child(compact_count(n));
                }
                if let Some(n) = work
                    .total_view
                    .filter(|_| !small || work.total_bookmarks.is_none())
                {
                    base = base
                        .child(icon(IconName::Eye).ml_1())
                        .child(compact_count(n));
                }
            }
            overlay = overlay.child(strip(base));
        }
        if !rows.meta {
            return overlay;
        }
        // Shadow just the glyphs so hover never covers the artwork with a panel.
        let mut lines = Vec::new();
        if !small {
            if let (Some(w), Some(h)) = (work.width, work.height) {
                lines.push(format!("{w} × {h}"));
            }
            if let Some(date) = work.create_date {
                lines.push(date.format("%Y-%m-%d").to_string());
            }
        }
        let mut details = div()
            .absolute()
            .left(px(8.))
            .right(px(8.))
            .bottom(px(caption_height + 3.))
            .text_size(px(12.))
            .line_height(px(16.))
            .font_weight(FontWeight::MEDIUM)
            .opacity(0.)
            .group_hover("tile", |s| s.opacity(1.));
        for text in [
            lines.join("  ·  "),
            format!("#{}", media::native_id(work.id)),
        ] {
            if !text.is_empty() {
                details = details.child(
                    div()
                        .relative()
                        .h(px(16.))
                        .child(
                            div()
                                .absolute()
                                .top(px(1.))
                                .left(px(1.))
                                .text_color(rgba(0x000000da))
                                .child(text.clone()),
                        )
                        .child(div().relative().child(text)),
                );
            }
        }
        overlay.child(details)
    }
}

pub(super) fn progress_bar(fraction: f32, cx: &App) -> Div {
    div()
        .absolute()
        .top_0()
        .left_0()
        .w_full()
        .h(px(4.))
        .bg(rgba(0x00000099))
        .child(
            div()
                .h_full()
                .w(relative(fraction.clamp(0., 1.)))
                .bg(chrome::accent(cx)),
        )
}

impl Desktop {
    pub(super) fn diagnostics(&mut self, w: &Window, cx: &mut Context<Self>) -> Div {
        use pixiv_manager::{frame, platform};
        let gallery = &mut self.gallery;
        let clock = &mut gallery.clock;
        if clock.sampled.map_or(true, |t| t.elapsed().as_secs() >= 1) {
            clock.sampled = Some(std::time::Instant::now());
            cx.spawn(async move |this, cx| {
                let memory = cx
                    .background_executor()
                    .spawn(async { platform::memory_stats() })
                    .await;
                let _ = this.update(cx, |d, _| d.gallery.clock.memory = memory);
            })
            .detach();
        }
        let mib =
            |value: Option<f64>| value.map_or_else(|| "N/A".into(), |n| format!("{n:.1} MiB"));
        let gib = |value: Option<f64>| {
            value.map_or_else(|| "N/A".into(), |n| format!("{:.1} GiB", n / 1024.))
        };
        let memory = clock.memory;
        let size = w.viewport_size();
        let mut chart = chrome::row().items_end().h(px(26.)).gap(px(1.));
        let mut times: Vec<_> = clock
            .samples
            .iter()
            .map(|seconds| seconds * 1000.)
            .collect();
        let limit = frame::limit_fps();
        let budget = 1000. / if limit == 0 { 60. } else { limit as f32 };
        for &ms in &times[times.len().saturating_sub(60)..] {
            chart = chart.child(
                div()
                    .w(px(3.))
                    .h(px((ms / budget * 12.).clamp(1., 26.)))
                    .bg(rgb(if ms > budget * 1.5 {
                        0xffb575
                    } else {
                        0x70e4ce
                    })),
            );
        }
        times.sort_unstable_by(f32::total_cmp);
        let percentile = |p| times.get(times.len() * p / 100).copied().unwrap_or(0.);
        let mut panel = div()
            .absolute()
            .bottom(px(16.))
            .right(px(16.))
            .w(px(268.))
            .rounded_lg()
            .bg(rgba(0x050a1380))
            .text_color(rgb(0xffffff))
            .text_size(px(12.))
            .line_height(px(18.))
            .p_3()
            .child(
                chrome::row()
                    .justify_between()
                    .font_weight(FontWeight::SEMIBOLD)
                    .child(format!("{:.1} FPS", clock.fps))
                    .child(format!(
                        "p50 {:.1}   p95 {:.1} ms",
                        percentile(50),
                        percentile(95)
                    )),
            )
            .child(chart);
        for (label, value) in [
            (
                "System",
                format!(
                    "{} · {} · v{}",
                    platform::os_name(),
                    platform::arch(),
                    env!("CARGO_PKG_VERSION")
                ),
            ),
            (
                "Window",
                format!(
                    "{:.0} × {:.0}  ·  {}×",
                    f32::from(size.width),
                    f32::from(size.height),
                    w.scale_factor()
                ),
            ),
            ("Process", mib(memory.process_used_mb)),
            (
                "RAM free / total",
                format!(
                    "{} / {}",
                    gib(memory.available_mb),
                    gib(memory.system_total_mb)
                ),
            ),
            (
                "Results",
                format!(
                    "{} / {} works",
                    self.hits.len(),
                    self.library.catalog.documents.len()
                ),
            ),
            (
                if self.viewer.is_some() {
                    "Viewer"
                } else {
                    "Grid"
                },
                if let Some((_, page)) = self.viewer {
                    format!("page {} · {:.0}% zoom", page + 1, self.zoom * 100.)
                } else {
                    format!("{} columns · {} px target", gallery.cols, self.grid)
                },
            ),
            (
                "Thumbnails",
                format!(
                    "{} cached · {} pending",
                    gallery.ready.iter().filter(|(_, t)| t.is_some()).count(),
                    gallery.pending.len()
                ),
            ),
            (
                "Hits / loads",
                format!("{} / {}", gallery.hits, gallery.misses),
            ),
            ("Data read", mib(Some(gallery.bytes as f64 / 1048576.))),
            (
                "Downloads",
                format!(
                    "{} active · {} queued",
                    self.browser.active.len(),
                    self.browser.queued_count()
                ),
            ),
            (
                "Local index",
                format!("{} pages", self.local_inventory().index.pages.len()),
            ),
        ] {
            panel = panel.child(
                chrome::row()
                    .justify_between()
                    .child(div().text_color(rgb(0xcde3ff)).child(label))
                    .child(value),
            );
        }
        panel
    }
}
