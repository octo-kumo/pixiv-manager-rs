use super::{storage::Stamp, Job, Pack, PageKey};
use crate::core;
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeMap,
    fs,
    io::ErrorKind,
    path::{Path, PathBuf},
    time::UNIX_EPOCH,
};

// Stable buckets bound a checkpoint and keep later insertions from moving
// existing records. Mix high bits too: provider ids can have structured tails.
const SHARDS: usize = 256;

#[derive(Default)]
pub(super) struct Batch {
    pub sources: BTreeMap<PageKey, Source>,
    pub pending: Vec<Pack>,
}

#[derive(Clone)]
pub(super) struct Source {
    pub preview: bool,
    pub path: PathBuf,
    pub stamp: Stamp,
}

fn modified_ns(metadata: &fs::Metadata) -> std::io::Result<i128> {
    Ok(match metadata.modified()?.duration_since(UNIX_EPOCH) {
        Ok(d) => d.as_nanos() as i128,
        Err(e) => -(e.duration().as_nanos() as i128),
    })
}

pub(super) fn stamp(path: &Path) -> std::io::Result<Stamp> {
    let metadata = path.symlink_metadata()?;
    Ok(Stamp {
        path_digest: Sha256::digest(path.as_os_str().as_encoded_bytes()).into(),
        bytes: metadata.len(),
        modified_ns: modified_ns(&metadata)?,
    })
}

impl Source {
    /// Never use a path read from the cache. Recheck the post and file when
    /// opening: another download may have replaced either since discovery.
    pub fn reader(&self) -> Result<image::ImageReader<std::io::BufReader<fs::File>>, String> {
        let path = &self.path;
        if !path
            .parent()
            .is_some_and(|dir| dir.symlink_metadata().is_ok_and(|m| m.is_dir()))
            || !path.symlink_metadata().is_ok_and(|m| {
                m.is_file()
                    && m.len() == self.stamp.bytes
                    && modified_ns(&m).ok() == Some(self.stamp.modified_ns)
            })
        {
            return Err("Download moved or is no longer a regular file".into());
        }
        image::ImageReader::open(path)
            .and_then(|r| r.with_guessed_format())
            .map_err(|e| e.to_string())
    }
}

pub(super) fn scan(gallery: &Path, job: Option<&Job<'_>>) -> Result<Vec<Batch>, String> {
    let mut batches = (0..SHARDS).map(|_| Batch::default()).collect::<Vec<_>>();
    let mut count = 0usize;
    if let Some(job) = job {
        job.report("Scanning downloads", 0, 0)?;
    }
    let message = |e| format!("Cannot scan gallery: {e}");
    let entries = match fs::read_dir(gallery) {
        Ok(entries) => entries,
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(batches),
        Err(e) => return Err(message(e)),
    };
    for entry in entries {
        if let Some(job) = job {
            job.check()?;
        }
        let entry = entry.map_err(message)?;
        if !entry.file_type().map_err(message)?.is_dir() {
            continue;
        }
        let Some(id) = core::download_id(&entry.file_name().to_string_lossy()) else {
            continue;
        };
        let pages = match core::download_pages(&entry.path(), id) {
            Ok(pages) => pages,
            Err(e) if e.kind() == ErrorKind::NotFound => continue,
            Err(e) => return Err(message(e)),
        };
        for (page, path) in pages {
            let key = PageKey { id, page };
            let hash = (id ^ (page as u64).rotate_left(32)).wrapping_mul(0x9e37_79b9_7f4a_7c15);
            let sources = &mut batches[(hash >> 56) as usize].sources;
            // A modern directory sorts before its legacy title variant.
            if sources.get(&key).is_some_and(|source| source.path <= path) {
                continue;
            }
            let metadata = match path.symlink_metadata() {
                Ok(m) if m.is_file() => m,
                Ok(_) => continue,
                Err(e) if e.kind() == ErrorKind::NotFound => continue,
                Err(e) => return Err(message(e)),
            };
            let modified_ns = modified_ns(&metadata).map_err(message)?;
            let stamp = Stamp {
                path_digest: Sha256::digest(path.as_os_str().as_encoded_bytes()).into(),
                bytes: metadata.len(),
                modified_ns,
            };
            if sources
                .insert(
                    key,
                    Source {
                        path,
                        stamp,
                        preview: false,
                    },
                )
                .is_none()
            {
                count += 1;
                if let Some(job) = job {
                    if count % 256 == 0 {
                        job.report("Scanning downloads", count, 0)?;
                    }
                }
            }
        }
    }
    if let Some(job) = job {
        job.report("Scanning downloads", count, count)?;
    }
    Ok(batches)
}

// Use only already cached, uncropped provider previews. An absent preview
// never causes a network request or takes priority over an original.
pub(super) fn include_previews(
    paths: &crate::io::paths::AppPaths,
    batches: &mut [Batch],
) -> Result<(), String> {
    use crate::{image::cache::ImageCache, io::library::BookmarkLibrary};
    if !paths.image_cache_dir().is_dir() {
        return Ok(());
    }
    let library = BookmarkLibrary::try_load(&paths.bookmarks_file())?;
    for work in library.illusts {
        let id = work.id;
        let detail =
            if work.image_urls.is_none() && *paths == crate::io::paths::AppPaths::discover() {
                crate::io::meta_cache::load_detail(id)
            } else {
                None
            };
        let work = detail.as_ref().unwrap_or(&work);
        for page in 0..work.meta_pages.len().max(1) {
            let urls = work
                .meta_pages
                .get(page)
                .map(|p| (&p.image_urls.large, &p.image_urls.medium))
                .or_else(|| work.image_urls.as_ref().map(|u| (&u.large, &u.medium)));
            let Some((large, medium)) = urls else {
                continue;
            };
            let key = PageKey { id, page };
            let hash = (id ^ (page as u64).rotate_left(32)).wrapping_mul(0x9e37_79b9_7f4a_7c15);
            let sources = &mut batches[(hash >> 56) as usize].sources;
            if sources.contains_key(&key) {
                continue;
            }
            for url in [large, medium].into_iter().flatten() {
                let path = paths.image_cache_dir().join(ImageCache::cache_key(url));
                if let Ok(stamp) = stamp(&path) {
                    sources.insert(
                        key,
                        Source {
                            path,
                            stamp,
                            preview: true,
                        },
                    );
                    break;
                }
            }
        }
    }
    Ok(())
}
