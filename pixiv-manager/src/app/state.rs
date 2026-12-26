use serde::{Deserialize, Serialize};
use std::{path::PathBuf, sync::Arc};
// ── Settings ──────────────────────────────────────────────────────────

/// How the app chooses its dark/light theme.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum ThemePreference {
    /// Follow the OS preference (dark/light).
    #[default]
    System,
    /// Always use the light theme.
    Light,
    /// Always use the dark theme.
    Dark,
}

/// How bookmarked items are shown outside the Bookmarks tab.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum BookmarkedDisplay {
    /// Show normally (no treatment).
    #[serde(rename = "off")]
    Off,
    /// Dim the tiles of bookmarked items (the default).
    #[default]
    #[serde(rename = "dim")]
    Dim,
    /// Hide bookmarked items via the per-tab filter ("Bookmarked ✗").
    #[serde(rename = "hide")]
    Hide,
}

impl BookmarkedDisplay {
    /// Cycle for the settings screen button: Off → Dim → Hide → Off.
    pub fn next(self) -> Self {
        match self {
            BookmarkedDisplay::Off => BookmarkedDisplay::Dim,
            BookmarkedDisplay::Dim => BookmarkedDisplay::Hide,
            BookmarkedDisplay::Hide => BookmarkedDisplay::Off,
        }
    }
}

/// Which rows of a gallery tile's info overlay are visible. Every row can be
/// toggled independently in Settings. (Derived `Default` would give all
/// `false`; the manual impl keeps every row on by default, matching the
/// serde field defaults.)
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct TileRows {
    #[serde(default = "default_true")]
    pub title: bool,
    /// The author line (clickable artist name).
    #[serde(default = "default_true")]
    pub author: bool,
    /// The ★bookmarks / 👁views counts line.
    #[serde(default = "default_true")]
    pub counts: bool,
    /// The id · dimensions · date line.
    #[serde(default = "default_true")]
    pub meta: bool,
    /// The R-18 / AI / sanity / page-count badges row.
    #[serde(default = "default_true")]
    pub badges: bool,
}

impl Default for TileRows {
    fn default() -> Self {
        Self {
            title: true,
            author: true,
            counts: true,
            meta: true,
            badges: true,
        }
    }
}

/// One of the toggles inside [`TileRows`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum TileRowKey {
    Title,
    Author,
    Counts,
    Meta,
    Badges,
}

impl TileRows {
    /// Whether any row is hidden (drives the settings reset button).
    pub fn is_default_value(&self) -> bool {
        *self == TileRows::default()
    }
}

/// The memory/quality preset: how aggressively the app caches things in RAM.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum MemoryPreset {
    /// Keep as little as possible in RAM (thumbnails/caches trimmed hard).
    #[default]
    #[serde(rename = "low")]
    Low,
    /// Keep more in memory for responsiveness: larger image caches and
    /// unbounded viewer pages, at the cost of RAM.
    #[serde(rename = "high")]
    High,
}

impl MemoryPreset {
    /// Multiplier applied to the image caches' RAM budgets.
    pub fn cache_budget_multiplier(self) -> usize {
        match self {
            MemoryPreset::Low => 1,
            MemoryPreset::High => 4,
        }
    }

    /// Whether the viewer keeps every loaded page of the open illust in RAM
    /// (instead of trimming to a window around the current page).
    pub fn keep_all_viewer_pages(self) -> bool {
        self == MemoryPreset::High
    }

    /// Cycle for the settings screen button: Low → High → Low.
    pub fn next(self) -> Self {
        match self {
            MemoryPreset::Low => MemoryPreset::High,
            MemoryPreset::High => MemoryPreset::Low,
        }
    }
}

/// The individual settings shown in the settings screen. Used for per-item
/// reset buttons ("reset this one setting to its default").
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum SettingsKey {
    Theme,
    GridSize,
    AutoPreload,
    DownloadConcurrency,
    GalleryPath,
    Proxy,
    /// Master parallax on/off.
    Parallax,
    /// Cursor-following parallax on hover.
    ParallaxMouse,
    /// Scroll-position parallax.
    ParallaxScroll,
    /// Base font size of the gallery tile info text.
    GalleryFontSize,
    /// How the gallery tile info text is drawn.
    GalleryTextStyle,
    /// Which info rows show on gallery tiles.
    TileRows,
    /// How bookmarked items are treated outside the Bookmarks tab.
    BookmarkedDisplay,
    /// Blur R-18 tiles until hovered.
    BlurR18,
    /// The memory/quality preset (cache budgets).
    MemoryPreset,
    /// The animation frame-rate limit (0 = uncapped).
    FpsLimit,
    /// High-resolution thumbnails (uses the 1200px source).
    ThumbnailHighRes,
    /// The Twitter viewer's combine/rotate toolbar.
    TwitterViewerTools,
    /// Path to the Twitter cookies file.
    TwitterCookies,
    /// Path to the Bilibili cookies file.
    BilibiliCookies,
    /// The fixed Bilibili user list.
    BilibiliUsers,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Settings {
    #[serde(default)]
    pub local_ai: crate::intelligence::Options,
    pub refresh_token: Option<String>,
    pub gallery_path: Option<PathBuf>,
    pub grid_size: u32,
    #[serde(default = "crate::image::cache::default_disk_mib")]
    pub image_cache_mib: u64,
    pub proxy: Option<String>,
    /// Dark/light preference. Defaults to [`ThemePreference::System`] for
    /// older configs that predate the field.
    #[serde(default)]
    pub theme: ThemePreference,
    /// How many pages ahead of the current one to preload in the viewer.
    #[serde(default = "default_auto_preload")]
    pub auto_preload: u32,
    /// Parallel artwork transfers for gallery downloads and queue processing.
    #[serde(default = "default_download_concurrency")]
    pub download_concurrency: usize,
    /// Master switch for the gallery parallax effect (both kinds).
    #[serde(default = "default_true")]
    pub parallax: bool,
    /// Cursor-following (mouse) parallax on hover.
    #[serde(default = "default_true")]
    pub parallax_mouse: bool,
    /// Scroll-position parallax: each tile's image shifts with the tile's
    /// position in the viewport as you scroll (a port of the original app's
    /// `setRestParallax`).
    #[serde(default = "default_true")]
    pub parallax_scroll: bool,
    /// Scroll-parallax curve: centered (zero at screen center, the old
    /// behavior) or linear (a monotonic ramp across the viewport).
    #[serde(default)]
    pub parallax_mode: ParallaxMode,
    /// Base font size (px) for the gallery tile info text. Secondary lines
    /// and badges derive from it.
    #[serde(default = "default_gallery_font_size")]
    pub gallery_font_size: u32,
    /// How the gallery tile info text is drawn over the thumbnail.
    #[serde(default)]
    pub gallery_text_style: GalleryTextStyle,
    /// Which info rows show on gallery tiles (author/counts/meta/badges).
    #[serde(default)]
    pub tile_rows: TileRows,
    /// How bookmarked items are treated outside the Bookmarks tab.
    #[serde(default)]
    pub bookmarked_display: BookmarkedDisplay,
    /// Blur R-18 tiles until the cursor hovers them.
    #[serde(default)]
    pub blur_r18: bool,
    /// The memory/quality preset: cache budgets and retention behavior.
    #[serde(default)]
    pub memory_preset: MemoryPreset,
    /// The animation frame-rate limit in fps (0 = uncapped). Caps the
    /// continuous animation redraws (parallax, gallery glide, blur
    /// transitions); event-driven redraws are never throttled.
    #[serde(default)]
    pub fps_limit: u32,
    /// Generate thumbnails at a higher resolution (uses the 1200px `large`
    /// source and a larger target), so tiles stay sharp at bigger grids and
    /// hi-DPI displays at the cost of more memory/bandwidth.
    #[serde(default)]
    pub high_res_thumbnails: bool,
    /// Show the combine/rotate toolbar in the viewer for Twitter items.
    #[serde(default = "default_true")]
    pub twitter_viewer_tools: bool,
    /// Path to a browser-exported Netscape `cookies.txt` for Twitter/X.
    /// `None` means Twitter is disabled (unless a default path exists).
    #[serde(default)]
    pub twitter_cookie_path: Option<String>,
    /// Path to a browser-exported Netscape `cookies.txt` for Bilibili.
    #[serde(default)]
    pub bilibili_cookie_path: Option<String>,
    /// Fixed list of Bilibili uids whose dynamics the tab shows in `Users`
    /// mode.
    #[serde(default)]
    pub bilibili_user_ids: Vec<u64>,
    /// Ask GitHub for a newer release at startup and twice a day.
    #[serde(default = "default_true")]
    pub check_updates: bool,
    /// The release the user chose not to be asked about again.
    #[serde(default)]
    pub skipped_update: Option<String>,
}

fn default_auto_preload() -> u32 {
    3
}

fn default_download_concurrency() -> usize {
    2
}

fn default_gallery_font_size() -> u32 {
    13
}

fn default_true() -> bool {
    true
}

impl Settings {
    /// Reset a single setting (per the settings screen's per-item reset
    /// buttons). Never touches `refresh_token`.
    pub fn reset(&mut self, key: SettingsKey) {
        match key {
            SettingsKey::Theme => self.theme = ThemePreference::default(),
            SettingsKey::GridSize => self.grid_size = 200,
            SettingsKey::AutoPreload => self.auto_preload = default_auto_preload(),
            SettingsKey::DownloadConcurrency => {
                self.download_concurrency = default_download_concurrency();
            }
            SettingsKey::GalleryPath => self.gallery_path = None,
            SettingsKey::Proxy => self.proxy = None,
            SettingsKey::Parallax => self.parallax = default_true(),
            SettingsKey::ParallaxMouse => self.parallax_mouse = default_true(),
            SettingsKey::ParallaxScroll => self.parallax_scroll = default_true(),
            SettingsKey::GalleryFontSize => {
                self.gallery_font_size = default_gallery_font_size();
            }
            SettingsKey::GalleryTextStyle => {
                self.gallery_text_style = GalleryTextStyle::default();
            }
            SettingsKey::TileRows => self.tile_rows = TileRows::default(),
            SettingsKey::BookmarkedDisplay => {
                self.bookmarked_display = BookmarkedDisplay::default();
            }
            SettingsKey::BlurR18 => self.blur_r18 = false,
            SettingsKey::MemoryPreset => self.memory_preset = MemoryPreset::default(),
            SettingsKey::FpsLimit => self.fps_limit = 0,
            SettingsKey::ThumbnailHighRes => self.high_res_thumbnails = false,
            SettingsKey::TwitterViewerTools => self.twitter_viewer_tools = default_true(),
            SettingsKey::TwitterCookies => self.twitter_cookie_path = None,
            SettingsKey::BilibiliCookies => self.bilibili_cookie_path = None,
            SettingsKey::BilibiliUsers => self.bilibili_user_ids.clear(),
        }
    }

    /// Reset every setting to its default, preserving the refresh token.
    pub fn reset_all(&mut self) {
        let token = self.refresh_token.clone();
        *self = Self::default();
        self.refresh_token = token;
    }

    /// Whether `key` currently holds its default value (for the UI).
    pub fn is_default(&self, key: SettingsKey) -> bool {
        let mut probe = Self::default();
        probe.reset(key);
        match key {
            SettingsKey::Theme => self.theme == probe.theme,
            SettingsKey::GridSize => self.grid_size == probe.grid_size,
            SettingsKey::AutoPreload => self.auto_preload == probe.auto_preload,
            SettingsKey::DownloadConcurrency => {
                self.download_concurrency == probe.download_concurrency
            }
            SettingsKey::GalleryPath => self.gallery_path == probe.gallery_path,
            SettingsKey::Proxy => self.proxy == probe.proxy,
            SettingsKey::Parallax => self.parallax == probe.parallax,
            SettingsKey::ParallaxMouse => self.parallax_mouse == probe.parallax_mouse,
            SettingsKey::ParallaxScroll => self.parallax_scroll == probe.parallax_scroll,
            SettingsKey::GalleryFontSize => self.gallery_font_size == probe.gallery_font_size,
            SettingsKey::GalleryTextStyle => self.gallery_text_style == probe.gallery_text_style,
            SettingsKey::TileRows => self.tile_rows == probe.tile_rows,
            SettingsKey::BookmarkedDisplay => self.bookmarked_display == probe.bookmarked_display,
            SettingsKey::BlurR18 => self.blur_r18 == probe.blur_r18,
            SettingsKey::MemoryPreset => self.memory_preset == probe.memory_preset,
            SettingsKey::FpsLimit => self.fps_limit == probe.fps_limit,
            SettingsKey::ThumbnailHighRes => self.high_res_thumbnails == probe.high_res_thumbnails,
            SettingsKey::TwitterViewerTools => {
                self.twitter_viewer_tools == probe.twitter_viewer_tools
            }
            SettingsKey::TwitterCookies => self.twitter_cookie_path == probe.twitter_cookie_path,
            SettingsKey::BilibiliCookies => self.bilibili_cookie_path == probe.bilibili_cookie_path,
            SettingsKey::BilibiliUsers => self.bilibili_user_ids == probe.bilibili_user_ids,
        }
    }
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            local_ai: Default::default(),
            refresh_token: None,
            gallery_path: None,
            grid_size: 200,
            image_cache_mib: crate::image::cache::default_disk_mib(),
            proxy: None,
            theme: ThemePreference::System,
            auto_preload: default_auto_preload(),
            download_concurrency: default_download_concurrency(),
            parallax: default_true(),
            parallax_mouse: default_true(),
            parallax_scroll: default_true(),
            parallax_mode: ParallaxMode::default(),
            gallery_font_size: default_gallery_font_size(),
            gallery_text_style: GalleryTextStyle::default(),
            tile_rows: TileRows::default(),
            bookmarked_display: BookmarkedDisplay::default(),
            blur_r18: false,
            memory_preset: MemoryPreset::default(),
            fps_limit: 0,
            high_res_thumbnails: false,
            twitter_viewer_tools: default_true(),
            twitter_cookie_path: None,
            bilibili_cookie_path: None,
            bilibili_user_ids: Vec::new(),
            check_updates: default_true(),
            skipped_update: None,
        }
    }
}

/// The shared image-CDN HTTP client + its rate limiter. Lives in state (not
/// global statics) so tests can substitute both, and so the configured proxy
/// can be applied at boot.
#[derive(Clone)]
pub struct ImageFetcher {
    pub http: Arc<reqwest::Client>,
    pub limiter: Arc<pixivj_rs::rate_limit::RateLimiter>,
    /// A dedicated limiter for thumbnail fetches, so a full-image download or
    /// pfp fetch backing off on a 429 never stalls the thumbnail pool (and
    /// vice versa). Pixiv's image CDN rate limit is per-host and lenient; the
    /// thumbnail pool bounds concurrency separately.
    pub thumbnail_limiter: Arc<pixivj_rs::rate_limit::RateLimiter>,
    /// Dedicated limiter for the viewer's CURRENT page. A preload or pfp
    /// burst that trips a 429 backoff window must never delay the page the
    /// user is actively looking at (that was the "detail view loads slower
    /// than downloads" bug).
    pub page_limiter: Arc<pixivj_rs::rate_limit::RateLimiter>,
    /// Dedicated limiter for viewer PRELOADS (background pages around the
    /// current one). Kept separate so a preload-induced backoff can't stall
    /// the current page, and so navigating (which aborts preloads) doesn't
    /// inherit their backoff windows.
    pub preload_limiter: Arc<pixivj_rs::rate_limit::RateLimiter>,
    /// Total thumbnail fetch attempts (incremented on every network miss).
    /// Surfaced in the debug overlay so repeated downloads are observable in
    /// normal usage.
    pub thumbnail_attempts: Arc<std::sync::atomic::AtomicU64>,
    /// Thumbnail cache hits (RAM + disk), also surfaced in the debug overlay.
    pub thumbnail_cache_hits: Arc<std::sync::atomic::AtomicU64>,
    /// Average RGB per illust id, computed as thumbnails are processed.
    /// Powers the gallery's "invert" tile-text style (tiles without an entry
    /// fall back to the plain theme color).
    pub thumbnail_avg: Arc<std::sync::Mutex<std::collections::HashMap<u64, [u8; 3]>>>,
}

impl Default for ImageFetcher {
    fn default() -> Self {
        Self {
            http: Arc::new(reqwest::Client::new()),
            limiter: Arc::new(pixivj_rs::rate_limit::RateLimiter::new()),
            thumbnail_limiter: Arc::new(pixivj_rs::rate_limit::RateLimiter::new()),
            page_limiter: Arc::new(pixivj_rs::rate_limit::RateLimiter::new()),
            preload_limiter: Arc::new(pixivj_rs::rate_limit::RateLimiter::new()),
            thumbnail_attempts: Arc::new(std::sync::atomic::AtomicU64::new(0)),
            thumbnail_cache_hits: Arc::new(std::sync::atomic::AtomicU64::new(0)),
            thumbnail_avg: Arc::new(std::sync::Mutex::new(std::collections::HashMap::new())),
        }
    }
}

/// The scroll-parallax curve.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, serde::Serialize, serde::Deserialize)]
pub enum ParallaxMode {
    /// **Centered**: the original Java `setRestParallax` behavior —
    /// `2·(viewportCenter − tileCenter)/viewportSize`, clamped to ±1. A tile
    /// above the viewport center reveals its upper part, at the center it
    /// shows the middle, below it shows the lower part.
    #[default]
    #[serde(rename = "centered")]
    Centered,
    /// **Linear**: true scroll parallax. The crop interpolates linearly
    /// across the image's full margin as the tile traverses the viewport:
    /// at ENTRY (tile top touching the viewport's bottom edge) the crop
    /// shows the image's BOTTOM; at EXIT (tile bottom at the viewport's top
    /// edge) it shows the image's TOP. The image lags the scroll — classic
    /// parallax — and the offset never exceeds the cover margin, so the
    /// cell is always fully covered.
    #[serde(rename = "linear")]
    Linear,
}
/// How the gallery tile's info text is drawn over the thumbnail.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, serde::Serialize, serde::Deserialize)]
pub enum GalleryTextStyle {
    /// White text over a subtle fade tinted with the thumbnail’s average color.
    #[default]
    #[serde(rename = "default")]
    Default,
    /// Inverted (XOR-style) text: each glyph takes the complement of the
    /// thumbnail's average color, with no scrim at all.
    #[serde(rename = "invert")]
    Invert,
    /// Text over a solid half-transparent dark strip.
    #[serde(rename = "background")]
    Background,
}
