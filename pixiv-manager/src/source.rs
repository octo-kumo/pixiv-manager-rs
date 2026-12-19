//! Per-source behavior: the small provider-specific decisions (image headers,
//! public web URLs, badges, download-directory prefixes) that used to be
//! re-derived as scattered `match Provider` blocks across the app.
//!
//! All of it hangs off [`crate::media::Provider`] as methods, so generic code
//! asks the provider instead of branching on it. Network clients stay in the
//! provider modules ([`crate::twitter`], [`crate::bilibili`]); only their
//! externally-required constants surface here.

use crate::media::{native_id, Provider};
use pixivj_rs::model::Illustration;

/// The browser User-Agent Twitter's GraphQL and Bilibili's risk control
/// require (both reject library-shaped clients outright).
pub const BROWSER_USER_AGENT: &str = "Mozilla/5.0 (X11; Linux x86_64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/131.0.0.0 Safari/537.36";

/// User-Agent impersonating the Pixiv Android app (required by the API/CDN).
pub const PIXIV_APP_USER_AGENT: &str = "PixivAndroidApp/5.0.234 (Android 9.0; Pixel 3)";

/// Referer Pixiv's image CDN requires (i.pximg.net 403s without it).
pub const PIXIV_CDN_REFERER: &str = "https://app-api.pixiv.net/";

/// Referer Bilibili's image CDN expects.
pub const BILIBILI_REFERER: &str = "https://www.bilibili.com/";

impl Provider {
    /// Monochrome marks for the compact gallery overlay.
    pub fn gallery_icon(self) -> &'static [u8] {
        match self {
            Provider::Pixiv => br#"<svg xmlns="http://www.w3.org/2000/svg" width="24" height="24" viewBox="0 0 24 24"><path fill-rule="evenodd" d="M2 8C6 3 11 1 16 2C26 4 24 19 10 17V22H6V9L10 7V14C20 16 22 4 14 5C10 5 7 7 4 10Z"/></svg>"#,
            Provider::Twitter => br#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" width="24" height="24"><path d="M23 4.8Q21.8 5.4 20.4 5.5Q21.9 4.5 22.4 3Q21.1 3.8 19.5 4.1C16.3 0.9 10.7 3.9 11.8 8.5Q6.1 8.2 2.4 3.8Q0.4 7.3 3.8 9.8Q2.7 9.8 1.8 9.3Q1.9 13 5.5 13.8Q4.4 14.1 3.4 13.9Q4.6 17 7.7 17.1Q4.7 19.5 1 19Q4.2 21 8 21C16.6 21 21.1 13.8 21 7.1Q22.3 6 23 4.8Z"/></svg>"#,
            Provider::Bilibili => br#"<svg xmlns="http://www.w3.org/2000/svg" width="24" height="24" viewBox="0 0 24 24" stroke="black" fill="none" stroke-width="2.4" stroke-linecap="round"><rect x="2" y="6" width="20" height="15" rx="4"/><path d="M7 2L11 6M17 2L13 6M8 12V15M16 12V15"/></svg>"#,
        }
    }

    /// Short badge shown on gallery tiles for non-Pixiv items.
    pub fn badge(self) -> Option<&'static str> {
        match self {
            Provider::Pixiv => None,
            Provider::Twitter => Some("𝕏"),
            Provider::Bilibili => Some("B"),
        }
    }

    /// Download-directory name prefix (`""` for Pixiv, `"tw_"`, `"bl_"`).
    pub fn dir_prefix(self) -> &'static str {
        match self {
            Provider::Pixiv => "",
            Provider::Twitter => "tw_",
            Provider::Bilibili => "bl_",
        }
    }

    /// `(User-Agent, Referer)` for image-CDN requests. Pixiv requires both;
    /// Twitter's CDN must not receive a foreign Referer.
    pub fn image_headers(self) -> (&'static str, Option<&'static str>) {
        match self {
            Provider::Pixiv => (PIXIV_APP_USER_AGENT, Some(PIXIV_CDN_REFERER)),
            Provider::Twitter => (BROWSER_USER_AGENT, None),
            Provider::Bilibili => (BROWSER_USER_AGENT, Some(BILIBILI_REFERER)),
        }
    }

    pub(crate) fn image_request(
        self,
        http: &reqwest::Client,
        url: &str,
    ) -> reqwest::RequestBuilder {
        let (user_agent, referer) = self.image_headers();
        let req = http.get(url).header("User-Agent", user_agent);
        match referer {
            Some(referer) => req.header("Referer", referer),
            None => req,
        }
    }

    /// Tooltip for the "copy URL" action.
    pub fn copy_url_tip(self) -> &'static str {
        match self {
            Provider::Pixiv => "Copy pixiv URL",
            Provider::Twitter => "Copy tweet URL",
            Provider::Bilibili => "Copy post URL",
        }
    }

    /// The public web URL of an item. `illust` (when it is the item being
    /// linked) lets Twitter use the real handle-qualified URL.
    pub fn web_url(self, illust: Option<&Illustration>, native: u64) -> String {
        match self {
            Provider::Pixiv => format!("https://www.pixiv.net/en/artworks/{native}"),
            Provider::Twitter => illust
                .and_then(crate::twitter::convert::tweet_web_url)
                .unwrap_or_else(|| format!("https://x.com/i/status/{native}")),
            Provider::Bilibili => format!("https://t.bilibili.com/{native}"),
        }
    }

    /// The public profile for a namespaced author id.
    pub fn artist_url(self, id: u64) -> String {
        let native = native_id(id);
        match self {
            Provider::Pixiv => format!("https://www.pixiv.net/en/users/{native}"),
            Provider::Twitter => format!("https://x.com/i/user/{native}"),
            Provider::Bilibili => format!("https://space.bilibili.com/{native}"),
        }
    }

    /// The public web URL of a media item by namespaced id.
    pub fn web_url_of(self, illust: Option<&Illustration>, id: u64) -> String {
        self.web_url(illust.filter(|i| i.id == id), native_id(id))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dir_prefixes_match_core_layout() {
        assert_eq!(Provider::Pixiv.dir_prefix(), "");
        assert_eq!(Provider::Twitter.dir_prefix(), "tw_");
        assert_eq!(Provider::Bilibili.dir_prefix(), "bl_");
    }

    #[test]
    fn only_pixiv_has_no_badge() {
        assert_eq!(Provider::Pixiv.badge(), None);
        assert_eq!(Provider::Twitter.badge(), Some("𝕏"));
        assert_eq!(Provider::Bilibili.badge(), Some("B"));
    }

    #[test]
    fn web_urls_are_provider_specific() {
        assert_eq!(
            Provider::Pixiv.web_url(None, 123),
            "https://www.pixiv.net/en/artworks/123"
        );
        assert_eq!(
            Provider::Twitter.web_url(None, 456),
            "https://x.com/i/status/456"
        );
        assert_eq!(
            Provider::Bilibili.web_url(None, 789),
            "https://t.bilibili.com/789"
        );
    }
}
