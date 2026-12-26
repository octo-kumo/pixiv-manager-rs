//! Offline library shared by the desktop and command line. Open on a worker.
use crate::{
    app::state::Settings,
    core,
    image::cache::ImageCache,
    intelligence::{self, Index, PageKey},
    io::{self, library::BookmarkLibrary, paths::AppPaths},
    search::Catalog,
};
use std::{
    collections::{HashMap, HashSet},
    path::PathBuf,
};

#[derive(Default)]
pub struct Library {
    /// Only a complete local scan can serve library-wide operations.
    pub inventoried: bool,
    pub catalog: Catalog,
    pub files: core::DownloadFiles,
    pub previews: HashMap<u64, PathBuf>,
    pub packed: Option<std::sync::Arc<crate::image::segments::Previews>>,
    pub index: Index,
    pub settings: Settings,
    pub warning: Option<String>,
    pub migration: String,
}
impl Library {
    /// Build just one provider batch on a worker, borrowing the local index
    /// for tag extraction before copying evidence for the visible works.
    pub fn feed_page(
        &self,
        works: Vec<pixivj_rs::model::Illustration>,
        marked: &HashSet<u64>,
        chronological: bool,
    ) -> Self {
        let mut data = Self {
            packed: self.packed.clone(),
            ..Default::default()
        };
        data.index.vision = self.index.vision;
        data.index.ensemble = self.index.ensemble;
        data.catalog = Catalog::new(vec![], works, &self.index);
        data.catalog.downloaded.clear();
        if chronological {
            data.catalog.order_feed_by_date();
        }
        for doc in &mut data.catalog.documents {
            let id = doc.work.id;
            let pages = self.index.post(id);
            if !pages.is_empty() {
                let start = data.index.pages.len();
                data.index.pages.extend_from_slice(pages);
                data.index
                    .feed_ranges
                    .insert(id, start..start + pages.len());
                for page in pages {
                    if let Some(edits) = self.index.edits.get(&page.key) {
                        data.index.edits.insert(page.key, edits.clone());
                    }
                }
            }
            if let Some(preview) = self.previews.get(&id) {
                data.previews.insert(id, preview.clone());
            }
            if let Some(colors) = self.catalog.palettes.get(&id) {
                data.catalog.palettes.insert(id, colors.clone());
            }
            doc.bookmarked = marked.contains(&id);
            doc.work.is_bookmarked = Some(doc.bookmarked);
            if let Some(pages) = self.files.get(&id) {
                data.files.insert(id, pages.clone());
                data.catalog.downloaded.insert(id);
            }
        }
        data
    }

    /// Append a prepared, non-overlapping page to an online library. Each
    /// work's indexed pages stay contiguous and sorted within the work.
    pub fn append_feed(&mut self, page: Self) {
        self.settings = page.settings;
        self.warning = page.warning;
        self.packed = page.packed;
        self.files.extend(page.files);
        self.previews.extend(page.previews);
        self.index.vision = page.index.vision;
        self.index.ensemble = page.index.ensemble;
        self.index.edits.extend(page.index.edits);
        let offset = self.index.pages.len();
        for (id, rows) in page.index.feed_ranges {
            self.index
                .feed_ranges
                .insert(id, offset + rows.start..offset + rows.end);
        }
        self.index.pages.extend(page.index.pages);
        self.catalog.append_feed(page.catalog);
    }

    pub fn open() -> Result<Self, String> {
        let paths = AppPaths::discover();
        let report = io::migrate::migrate(&paths, |_| {});
        let mut library = Self::load(&paths)?;
        library.migration = report.summary();
        Ok(library)
    }

    /// Publish the first screen before walking every download directory,
    /// reading metadata or opening the inference index. Only a verified
    /// existing store can bypass the one-time legacy migration.
    pub fn open_desktop(ready: impl FnOnce(Self)) -> Result<Self, String> {
        let paths = AppPaths::discover();
        let file = paths.bookmarks_file();
        let report = (!file.with_extension("store").join("current").is_file())
            .then(|| io::migrate::migrate(&paths, |_| {}));
        io::config::fix_config_permissions();
        let settings = io::config::try_load_config()?.unwrap_or_default();
        let bookmarks = BookmarkLibrary::try_load(&file)?;
        ready(Self::first_screen(&paths, &settings, &bookmarks));
        let report = report.unwrap_or_else(|| io::migrate::migrate(&paths, |_| {}));
        let mut library = Self::inventory(&paths, settings, bookmarks)?;
        library.migration = report.summary();
        Ok(library)
    }

    fn first_screen(paths: &AppPaths, settings: &Settings, bookmarks: &BookmarkLibrary) -> Self {
        let mut data = Self {
            settings: settings.clone(),
            ..Self::default()
        };
        let gallery = settings
            .gallery_path
            .clone()
            .unwrap_or_else(core::default_gallery_dir);
        // The library is stored most recently bookmarked first.
        let works = bookmarks.illusts.iter().take(96).cloned().collect();
        data.catalog = Catalog::new(works, vec![], &data.index);
        let cache = paths.image_cache_dir();
        for doc in &data.catalog.documents {
            let work = &doc.work;
            let dir = core::download_dir(&gallery, work.id, work.title());
            if let Ok(pages) = core::download_pages(&dir, work.id) {
                if !pages.is_empty() {
                    data.files.insert(work.id, pages);
                    data.catalog.downloaded.insert(work.id);
                    continue;
                }
            }
            if let Some(path) = cached_image(&cache, work) {
                data.previews.insert(work.id, path);
            }
        }
        data
    }

    /// Refresh after edits without repeating startup migrations and cleanup.
    pub fn reload() -> Result<Self, String> {
        Self::load(&AppPaths::discover())
    }

    pub(crate) fn load(paths: &AppPaths) -> Result<Self, String> {
        io::config::fix_config_permissions();
        let settings = io::config::try_load_config()?.unwrap_or_default();
        let bookmarks = BookmarkLibrary::try_load(&paths.bookmarks_file())?;
        Self::inventory(paths, settings, bookmarks)
    }

    fn inventory(
        paths: &AppPaths,
        settings: Settings,
        mut bookmarks: BookmarkLibrary,
    ) -> Result<Self, String> {
        let gallery = settings
            .gallery_path
            .clone()
            .unwrap_or_else(core::default_gallery_dir);
        let (mut downloads, files) = core::download_inventory(&gallery)
            .map_err(|e| format!("Cannot scan downloads: {e}"))?;
        let has_details = paths.meta_dir().is_dir();
        if has_details {
            for work in &mut bookmarks.illusts {
                if work.image_urls.is_none() {
                    if let Some(detail) = io::meta_cache::load_detail(work.id) {
                        *work = detail;
                    }
                }
            }
        }
        for work in &mut downloads {
            if has_details && !bookmarks.contains(work.id) {
                if let Some(detail) = io::meta_cache::load_detail(work.id) {
                    *work = detail;
                }
            }
        }
        let (index, warning) =
            match intelligence::indexer::load(paths, &gallery, &settings.local_ai) {
                Ok(i) => (i, None),
                Err(e) => (Index::default(), Some(e)),
            };
        let cache = paths.image_cache_dir();
        let mut previews = HashMap::new();
        for work in &bookmarks.illusts {
            if let Some(path) = cached_image(&cache, work) {
                previews.insert(work.id, path);
            }
        }
        if paths.preview_dir().is_dir() {
            for (&id, pages) in &files {
                if previews.contains_key(&id) {
                    continue;
                }
                if let Some(path) = pages
                    .get(&0)
                    .and_then(|p| intelligence::indexer::cached_preview(paths, p))
                {
                    previews.insert(id, path);
                }
            }
        }
        let mut catalog = Catalog::new(bookmarks.illusts, downloads, &index);
        catalog.palettes = io::colors::load_colors();
        Ok(Self {
            inventoried: true,
            catalog,
            index,
            settings,
            files,
            packed: paths.preview_dir().is_dir().then(|| {
                std::sync::Arc::new(crate::image::segments::Previews::open(paths.preview_dir()))
            }),
            previews,
            warning,
            migration: String::new(),
        })
    }
    /// Bookmarks with at least one original absent from the artwork folder,
    /// most recently bookmarked first.
    pub fn missing_bookmarks(&self) -> impl Iterator<Item = &pixivj_rs::model::Illustration> {
        self.catalog
            .documents
            .iter()
            .filter(|doc| doc.bookmarked)
            .map(|doc| &doc.work)
            .filter(|work| {
                let saved = self.files.get(&work.id).map_or(0, |pages| pages.len());
                saved == 0 || saved < core::collect_download_urls(work).len()
            })
    }

    pub fn extract_palettes(
        &self,
        cancel: &std::sync::atomic::AtomicBool,
        progress: impl Fn(intelligence::Progress),
    ) -> Result<usize, String> {
        use rayon::prelude::*;
        let work: Vec<_> = self
            .catalog
            .documents
            .iter()
            .filter(|doc| !self.catalog.palettes.contains_key(&doc.work.id))
            .filter_map(|doc| {
                let id = doc.work.id;
                self.image(PageKey { id, page: 0 }, false)
                    .map(|path| (id, path))
            })
            .collect();
        let mut saved = 0;
        for (i, chunk) in work.chunks(128).enumerate() {
            if cancel.load(std::sync::atomic::Ordering::Relaxed) {
                break;
            }
            let colors: Vec<_> = chunk
                .par_iter()
                .filter_map(|(id, path)| {
                    let mut reader = image::ImageReader::open(path)
                        .ok()?
                        .with_guessed_format()
                        .ok()?;
                    let mut limits = image::Limits::default();
                    limits.max_alloc = Some(128 << 20);
                    reader.limits(limits);
                    let img = reader.decode().ok()?.thumbnail(192, 192).to_rgba8();
                    let palette: Vec<_> =
                        crate::image::mmcq::quantize(&img, img.width(), img.height())
                            .into_iter()
                            .map(|(r, g, b)| [r, g, b])
                            .collect();
                    (!palette.is_empty()).then_some((*id, palette))
                })
                .collect();
            saved += colors.len();
            io::colors::merge(colors)?;
            progress(intelligence::Progress {
                stage: "Extracting palettes".into(),
                done: (i * 128 + chunk.len()) as u64,
                total: work.len() as u64,
            });
        }
        Ok(saved)
    }

    pub fn image(&self, key: PageKey, full: bool) -> Option<PathBuf> {
        let local = self.files.get(&key.id).and_then(|pages| {
            pages
                .get(&key.page)
                .or_else(|| (!full).then(|| pages.values().next()).flatten())
        });
        let preview = self.previews.get(&key.id).filter(|_| key.page == 0);
        if full { local } else { preview.or(local) }.cloned()
    }
}

fn cached_image(cache: &std::path::Path, work: &pixivj_rs::model::Illustration) -> Option<PathBuf> {
    let urls = work.image_urls.as_ref()?;
    [urls.medium.as_ref(), urls.large.as_ref()]
        .into_iter()
        .flatten()
        .map(|url| cache.join(ImageCache::cache_key(url)))
        .find(|p| p.is_file())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn first_screen_selects_recent_bookmarks_and_only_their_files() {
        let root = tempfile::tempdir().unwrap();
        let paths = AppPaths::rooted(root.path().to_owned());
        let settings = Settings {
            gallery_path: Some(root.path().to_owned()),
            ..Default::default()
        };
        let mut bookmarks = BookmarkLibrary::default();
        bookmarks.merge((1..=120).rev().map(crate::test_util::mock_illust).collect());
        let dir = core::download_dir(root.path(), 120, "");
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join(core::image_filename(120, 0, 1, "png"));
        io::write_atomic(&path, b"placeholder").unwrap();
        let mut first = Library::first_screen(&paths, &settings, &bookmarks);
        assert_eq!(first.catalog.documents.len(), 96);
        assert_eq!(first.catalog.documents[0].work.id, 120);
        assert_eq!(first.files[&120][&0], path);
        first.previews.insert(119, path);
        let key = PageKey { id: 119, page: 0 };
        assert!(first.image(key, false).is_some());
        assert!(first.image(key, true).is_none());
    }
}
