use pixivj_rs::model::Illustration;
pub(crate) mod bilibili;
pub(crate) mod jobs;
pub(crate) mod onboarding;
pub mod online;
pub(crate) mod twitter;
pub use onboarding::sign_in;
/// The largest usable thumbnail dimension: Pixiv's `medium` image is a
/// 540×540 crop, so there's no point generating sharper than that.
const THUMB_SOURCE_MAX: u32 = 540;
/// The source URL to fetch for a thumbnail at `target` px: the lightweight
/// 540px `medium` when that's enough, the 1200px `large` when the tile is
/// big enough to need it (intelligent source selection). The high-res option
/// always prefers `large`.
pub fn thumbnail_source_url(illust: &Illustration, target: u32, high_res: bool) -> Option<String> {
    let urls = illust.image_urls.as_ref()?;
    if high_res || target > THUMB_SOURCE_MAX {
        urls.large.clone().or_else(|| urls.medium.clone())
    } else {
        urls.medium.clone().or_else(|| urls.large.clone())
    }
}

/// Build the connection-pooled image-CDN client (with keep-alive), applying
/// the configured proxy. Called once at boot; stored in [`ImageState`].
pub(crate) fn build_image_http_client(proxy: Option<&str>) -> reqwest::Client {
    let mut builder = reqwest::Client::builder()
        .timeout(std::time::Duration::from_secs(60))
        // Reuse keep-alive connections instead of re-handshaking per file.
        .pool_idle_timeout(std::time::Duration::from_secs(90))
        .pool_max_idle_per_host(16);
    if let Some(proxy) = proxy {
        if let Ok(proxy) = reqwest::Proxy::all(proxy) {
            builder = builder.proxy(proxy);
        }
    }
    builder.build().expect("failed to build shared HTTP client")
}

/// Build the image-CDN GET for a provider. The headers come from the
/// provider itself ([`crate::media::Provider::image_headers`]): Pixiv's CDN
/// requires the app's Referer/User-Agent, twimg rejects some non-browser
/// agents (and must not receive a foreign Referer).
pub(crate) fn image_request(
    fetcher: &crate::app::state::ImageFetcher,
    url: &str,
    provider: crate::media::Provider,
) -> reqwest::RequestBuilder {
    provider.image_request(&fetcher.http, url)
}
