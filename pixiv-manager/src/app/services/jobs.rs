use pixivj_rs::api::PixivApiClient;
use pixivj_rs::error::PixivError;
use pixivj_rs::model::*;
pub enum Transfer {
    DownloadProgress(u64, f32, f64),
    DownloadCompleted(u64, Result<(), PixivError>),
}

/// Where a download resolves its media metadata and page bytes from.
///
/// Each variant owns its provider's behavior (which client resolves the item,
/// how a page is fetched), so the downloader itself has no provider branches.
pub(crate) enum DownloadOrigin {
    /// Resolved and downloaded through the Pixiv API client.
    Pixiv(Option<PixivApiClient>),
    /// Direct-CDN providers: the item may already be in memory (`seed`, e.g.
    /// the gallery/library copy) or is resolved through the provider client.
    Twitter {
        client: Option<crate::twitter::TwitterApiClient>,
        seed: Option<Illustration>,
    },
    Bilibili {
        client: Option<crate::bilibili::BilibiliApiClient>,
        seed: Option<Illustration>,
    },
}

impl DownloadOrigin {
    fn provider(&self) -> crate::media::Provider {
        match self {
            Self::Pixiv(_) => crate::media::Provider::Pixiv,
            Self::Twitter { .. } => crate::media::Provider::Twitter,
            Self::Bilibili { .. } => crate::media::Provider::Bilibili,
        }
    }

    /// Whether pages come straight from the CDN (no Pixiv API client).
    fn is_direct(&self) -> bool {
        !matches!(self, Self::Pixiv(_))
    }

    /// Resolve the media item to download (consumes any in-memory seed).
    async fn resolve(&mut self, id: u64) -> Result<Illustration, PixivError> {
        match self {
            Self::Pixiv(client) => {
                let client = client.as_ref().ok_or_else(|| {
                    PixivError::Internal("Pixiv client unavailable for download".into())
                })?;
                Ok(client.get_illust_detail(id).await?.illust)
            }
            Self::Twitter { client, seed } => {
                if let Some(illust) = seed.take() {
                    return Ok(illust);
                }
                let client = client.as_ref().ok_or_else(|| {
                    PixivError::Internal("Twitter client unavailable for download".into())
                })?;
                client
                    .tweet(crate::media::native_id(id))
                    .await
                    .map_err(|e| PixivError::Internal(e.to_string()))
            }
            Self::Bilibili { client, seed } => {
                if let Some(illust) = seed.take() {
                    return Ok(illust);
                }
                let client = client.as_ref().ok_or_else(|| {
                    PixivError::Internal("Bilibili client unavailable for download".into())
                })?;
                client
                    .dynamic(crate::media::native_id(id))
                    .await
                    .map_err(|e| PixivError::Internal(e.to_string()))
            }
        }
    }

    /// Fetch one page's bytes. Pixiv pages go through the API client (which
    /// applies its own rate-limit gate); direct-CDN pages use the shared image
    /// client + limiter and the provider's headers.
    async fn fetch_page(
        &self,
        fetcher: &crate::app::state::ImageFetcher,
        url: &str,
    ) -> Result<reqwest::Response, PixivError> {
        match self {
            Self::Pixiv(client) => {
                let client = client.as_ref().ok_or_else(|| {
                    PixivError::Internal("Pixiv client unavailable for download".into())
                })?;
                client.download(url).await
            }
            Self::Twitter { .. } | Self::Bilibili { .. } => {
                let _gate = fetcher.limiter.wait_if_limited().await;
                let resp = super::image_request(fetcher, url, self.provider())
                    .send()
                    .await
                    .map_err(|e| PixivError::Internal(e.to_string()))?;
                fetcher.limiter.on_request_done(
                    resp.status().as_u16() == 429,
                    pixivj_rs::rate_limit::retry_after_header(&resp),
                );
                if !resp.status().is_success() {
                    return Err(PixivError::HttpStatus(
                        resp.status().as_u16(),
                        "media fetch failed".into(),
                    ));
                }
                Ok(resp)
            }
        }
    }
}

/// Incremental illust downloader (multi-page). Drives itself one message at a
/// time so the UI thread never blocks on I/O. All provider-specific behavior
/// lives in [`DownloadOrigin`].
pub(crate) struct IllustDownloader {
    origin: DownloadOrigin,
    fetcher: crate::app::state::ImageFetcher,
    id: u64,
    gallery_dir: std::path::PathBuf,
    urls: Vec<String>,
    /// Lower-quality alternatives used when an original URL 404s.
    fallback_urls: Vec<String>,
    index: usize,
    phase: Option<DownloadPagePhase>,
    done: bool,
    /// When the current page's download started (for speed).
    page_start: std::time::Instant,
    /// Bytes received on the current page (for speed).
    page_bytes: u64,
    /// Originals the viewer already fetched. A hit saves the page without
    /// another CDN transfer.
    cache: Option<std::sync::Arc<crate::image::cache::ImageCache>>,
}

enum DownloadPagePhase {
    Fetch {
        response: reqwest::Response,
        received: u64,
        total: Option<u64>,
        buffer: Vec<u8>,
    },
}

impl IllustDownloader {
    pub(crate) fn new(
        origin: DownloadOrigin,
        fetcher: crate::app::state::ImageFetcher,
        id: u64,
        gallery_path: std::path::PathBuf,
    ) -> Self {
        Self {
            origin,
            fetcher,
            id,
            gallery_dir: gallery_path,
            urls: Vec::new(),
            fallback_urls: Vec::new(),
            index: 0,
            phase: None,
            done: false,
            page_start: std::time::Instant::now(),
            page_bytes: 0,
            cache: None,
        }
    }

    pub(crate) fn with_cache(
        mut self,
        cache: std::sync::Arc<crate::image::cache::ImageCache>,
    ) -> Self {
        self.cache = Some(cache);
        self
    }

    /// Write one finished page atomically so a crash can never leave a
    /// truncated image that the "already downloaded" check would accept.
    async fn save_page(&mut self, bytes: Vec<u8>, total_pages: f32) -> Transfer {
        let ext = self
            .urls
            .get(self.index)
            .map(|u| crate::core::file_extension(u))
            .unwrap_or("jpg");
        let filename = crate::core::image_filename(self.id, self.index, self.urls.len(), ext);
        let path = self.gallery_dir.join(&filename);
        let path_for_fs = path.clone();
        match tokio::task::spawn_blocking(move || crate::io::write_atomic(&path_for_fs, &bytes))
            .await
        {
            Ok(Ok(())) => {
                log::info!("[download] Saved {:?}", path);
                self.index += 1;
                let overall = self.index as f32 / total_pages;
                let elapsed = self.page_start.elapsed().as_secs_f64().max(0.001);
                let speed = self.page_bytes as f64 / elapsed;
                Transfer::DownloadProgress(self.id, overall, speed)
            }
            Ok(Err(e)) => {
                self.done = true;
                Transfer::DownloadCompleted(
                    self.id,
                    Err(PixivError::HttpStatus(
                        0,
                        format!("write {:?}: {}", path, e),
                    )),
                )
            }
            Err(e) => {
                self.done = true;
                Transfer::DownloadCompleted(
                    self.id,
                    Err(PixivError::HttpStatus(0, format!("write join: {}", e))),
                )
            }
        }
    }

    pub(crate) async fn next(&mut self) -> Option<Transfer> {
        if self.done {
            return None;
        }

        // Step 0: resolve the media item (Pixiv detail / tweet / dynamic) →
        // collect download URLs, create the target dir.
        if self.urls.is_empty() && self.phase.is_none() {
            let illust: Illustration = match self.origin.resolve(self.id).await {
                Ok(illust) => illust,
                Err(e) => {
                    self.done = true;
                    return Some(Transfer::DownloadCompleted(self.id, Err(e)));
                }
            };
            let title = illust.title().to_string();
            let urls: Vec<String> = crate::core::collect_download_urls(&illust);
            if urls.is_empty() {
                self.done = true;
                return Some(Transfer::DownloadCompleted(
                    self.id,
                    Err(PixivError::NoImageUrl),
                ));
            }
            self.fallback_urls = illust
                .meta_pages
                .iter()
                .map(|p| p.image_urls.large.clone().unwrap_or_default())
                .collect();
            // Migrate an old `{id}_{title}` dir to the new `{id}` layout if
            // present, then create the (possibly migrated) download dir.
            let dir = crate::core::migrate_download_dir(&self.gallery_dir, self.id)
                .unwrap_or_else(|| crate::core::download_dir(&self.gallery_dir, self.id, &title));
            let dir_for_fs = dir.clone();
            match tokio::task::spawn_blocking(move || std::fs::create_dir_all(&dir_for_fs)).await {
                Ok(Ok(())) => {}
                Ok(Err(e)) => {
                    self.done = true;
                    return Some(Transfer::DownloadCompleted(
                        self.id,
                        Err(PixivError::Io(std::sync::Arc::new(e))),
                    ));
                }
                Err(e) => {
                    self.done = true;
                    return Some(Transfer::DownloadCompleted(
                        self.id,
                        Err(PixivError::Internal(format!("create dir join: {e}"))),
                    ));
                }
            }
            self.urls = urls;
            self.gallery_dir = dir;
            return Some(Transfer::DownloadProgress(self.id, 0.0, 0.0));
        }

        let total_pages = self.urls.len().max(1) as f32;

        // Start the next page's download if we're between pages.
        if self.phase.is_none() {
            if self.index >= self.urls.len() {
                self.done = true;
                return Some(Transfer::DownloadCompleted(self.id, Ok(())));
            }
            let url = self.urls[self.index].clone();
            self.page_start = std::time::Instant::now();
            self.page_bytes = 0;
            if let Some(cache) = self.cache.clone() {
                let key = url.clone();
                let hit = tokio::task::spawn_blocking(move || cache.get_shared(&key))
                    .await
                    .ok()
                    .flatten();
                if let Some(bytes) = hit {
                    log::info!(
                        "[download] {} p{} reused cached original",
                        self.id,
                        self.index
                    );
                    return Some(self.save_page(bytes.to_vec(), total_pages).await);
                }
            }
            let mut resp = match self.origin.fetch_page(&self.fetcher, &url).await {
                Ok(r) => r,
                Err(e) => {
                    // Direct-CDN originals occasionally 404: fall back to the
                    // `large` variant before giving up on the page.
                    if self.origin.is_direct() {
                        let fallback = self
                            .fallback_urls
                            .get(self.index)
                            .filter(|u| !u.is_empty() && **u != url)
                            .cloned();
                        match fallback {
                            Some(alt) => match self.origin.fetch_page(&self.fetcher, &alt).await {
                                Ok(r) => r,
                                Err(e) => {
                                    self.done = true;
                                    return Some(Transfer::DownloadCompleted(self.id, Err(e)));
                                }
                            },
                            None => {
                                self.done = true;
                                return Some(Transfer::DownloadCompleted(self.id, Err(e)));
                            }
                        }
                    } else {
                        self.done = true;
                        return Some(Transfer::DownloadCompleted(self.id, Err(e)));
                    }
                }
            };
            if !resp.status().is_success() {
                if let Some(alt) = self
                    .fallback_urls
                    .get(self.index)
                    .filter(|u| !u.is_empty() && **u != url)
                {
                    if let Ok(fallback_resp) = self.origin.fetch_page(&self.fetcher, alt).await {
                        if fallback_resp.status().is_success() {
                            resp = fallback_resp;
                        }
                    }
                }
            }
            let total = resp.content_length();

            // Content-size accuracy check: if this page already exists on
            // disk with exactly the remote file's size, keep the local copy
            // and skip the transfer. Re-downloading an owned illust (e.g.
            // via bookmarking or Download-all) then costs one header
            // round-trip per page instead of full transfers.
            if let Some(remote_len) = total.filter(|t| *t > 0) {
                let dir = self.gallery_dir.clone();
                let id = self.id;
                let page = self.index;
                let local_len = tokio::task::spawn_blocking(move || {
                    crate::core::find_page_file(&dir, id, page)
                        .and_then(|p| p.metadata().ok().map(|m| m.len()))
                })
                .await
                .ok()
                .flatten();
                if local_len == Some(remote_len) {
                    log::info!(
                        "[download] {} p{} already on disk at remote size ({} B) — skipped",
                        id,
                        page,
                        remote_len
                    );
                    self.index += 1;
                    let overall = self.index as f32 / total_pages;
                    return Some(Transfer::DownloadProgress(self.id, overall, 0.0));
                }
            }

            self.page_start = std::time::Instant::now();
            self.page_bytes = 0;
            self.phase = Some(DownloadPagePhase::Fetch {
                response: resp,
                received: 0,
                total,
                buffer: Vec::new(),
            });
        }

        // Consume chunks from the current page, reporting progress.
        loop {
            let outcome = {
                let DownloadPagePhase::Fetch {
                    response,
                    received,
                    total,
                    buffer,
                } = self.phase.as_mut()?;
                match response.chunk().await {
                    Ok(Some(chunk)) => {
                        *received += chunk.len() as u64;
                        buffer.extend_from_slice(&chunk);
                        self.page_bytes += chunk.len() as u64;
                        match total {
                            Some(total) if *total > 0 => {
                                let page_frac = (*received as f64 / *total as f64) as f32;
                                let overall =
                                    (self.index as f32 + page_frac.min(1.0)) / total_pages;
                                Outcome::Progress(overall)
                            }
                            _ => Outcome::Continue,
                        }
                    }
                    Ok(None) => {
                        let bytes = std::mem::take(buffer);
                        Outcome::Finished(Ok(bytes))
                    }
                    Err(e) => {
                        let err = PixivError::Internal(e.to_string());
                        Outcome::Finished(Err(err))
                    }
                }
            };
            match outcome {
                Outcome::Progress(frac) => {
                    let elapsed = self.page_start.elapsed().as_secs_f64().max(0.001);
                    let speed = self.page_bytes as f64 / elapsed;
                    return Some(Transfer::DownloadProgress(self.id, frac, speed));
                }
                Outcome::Continue => {}
                Outcome::Finished(result) => {
                    self.phase = None;
                    match result {
                        Ok(bytes) => return Some(self.save_page(bytes, total_pages).await),
                        Err(e) => {
                            self.done = true;
                            return Some(Transfer::DownloadCompleted(self.id, Err(e)));
                        }
                    }
                }
            }
        }
    }
}
pub(crate) enum Outcome<T> {
    Progress(f32),
    Continue,
    Finished(Result<T, PixivError>),
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn download_reuses_an_original_the_viewer_already_cached() {
        let gallery = tempfile::tempdir().unwrap();
        let mut png = std::io::Cursor::new(Vec::new());
        image::RgbaImage::new(3, 5)
            .write_to(&mut png, image::ImageFormat::Png)
            .unwrap();
        let bytes = png.into_inner();
        // An unroutable host: any network fetch fails the download.
        let url = "https://cached-original.invalid/img/1_p0.png";
        let mut work = crate::test_util::mock_illust(1);
        work.meta_pages.clear();
        work.meta_single_page = Some(MetaSinglePage {
            original_image_url: Some(url.into()),
        });
        let cache = std::sync::Arc::new(crate::image::cache::ImageCache::default());
        cache.insert(url, bytes.clone());
        let mut task = IllustDownloader::new(
            DownloadOrigin::Twitter {
                client: None,
                seed: Some(work),
            },
            Default::default(),
            1,
            gallery.path().to_owned(),
        )
        .with_cache(cache);
        let result = loop {
            match task.next().await.expect("download ends with a result") {
                Transfer::DownloadCompleted(_, result) => break result,
                Transfer::DownloadProgress(..) => {}
            }
        };
        result.unwrap();
        let dir = crate::core::migrate_download_dir(gallery.path(), 1).unwrap();
        let pages = crate::core::download_pages(&dir, 1).unwrap();
        assert_eq!(std::fs::read(&pages[&0]).unwrap(), bytes);
    }
}
