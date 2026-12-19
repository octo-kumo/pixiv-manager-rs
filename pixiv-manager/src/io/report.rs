//! On-demand storage inventory. Never follow links out of the application trees.
use super::paths::AppPaths;
use std::{io, path::Path};

pub(super) fn usage(dir: &Path) -> io::Result<u64> {
    let mut total = 0;
    let mut stack = vec![dir.to_owned()];
    while let Some(path) = stack.pop() {
        let metadata = match path.symlink_metadata() {
            Ok(metadata) => metadata,
            Err(e) if e.kind() == io::ErrorKind::NotFound => continue,
            Err(e) => return Err(e),
        };
        if metadata.is_file() {
            total += metadata.len()
        }
        if metadata.is_dir() {
            for entry in std::fs::read_dir(path)? {
                stack.push(entry?.path())
            }
        }
    }
    Ok(total)
}

pub fn inventory(paths: &AppPaths, gallery: &Path) -> io::Result<Vec<(&'static str, u64)>> {
    let mut entries = vec![("Downloaded artwork", usage(gallery)?)];
    for (name, path) in [
        ("Bookmarks", paths.bookmarks_file().with_extension("store")),
        (
            "Download queue",
            paths.download_queue_file().with_extension("store"),
        ),
        (
            "Viewer settings",
            paths.viewer_transforms_file().with_extension("store"),
        ),
        ("Palettes", paths.colors_file().with_extension("store")),
        ("Metadata and comments", paths.meta_dir()),
        ("Intelligence", paths.intelligence_dir()),
        ("Models", paths.models_dir()),
        ("Generated previews", paths.preview_dir()),
        ("Cached images", paths.image_cache_dir()),
    ] {
        entries.push((name, usage(&path)?))
    }
    let mut legacy = 0;
    for path in [
        paths.legacy_bookmarks_file(),
        paths.bookmarks_file(),
        paths.download_queue_file(),
        paths.viewer_transforms_file(),
        paths.colors_file(),
    ] {
        legacy += usage(&path)?;
    }
    entries.push(("Legacy collections", legacy));
    Ok(entries)
}

type Corrections =
    std::collections::BTreeMap<crate::intelligence::PageKey, crate::intelligence::Edits>;
fn corrections(
    paths: &AppPaths,
    action: impl Fn(&Path) -> Result<u64, String>,
) -> Result<u64, String> {
    let galleries = paths.intelligence_dir().join("galleries");
    if !galleries.try_exists().map_err(|e| e.to_string())? {
        return Ok(0);
    }
    let mut count = 0;
    for entry in std::fs::read_dir(galleries).map_err(|e| e.to_string())? {
        let entry = entry.map_err(|e| e.to_string())?;
        if entry.file_type().map_err(|e| e.to_string())?.is_dir() {
            count += action(&entry.path().join("edits.bin"))?;
        }
    }
    Ok(count)
}

/// Check both current and recovery generations of durable collections.
pub fn verify(paths: &AppPaths) -> Result<usize, String> {
    use super::{
        blocks::verify,
        library::{BookmarkLibrary, DownloadQueue},
    };
    use std::collections::HashMap;
    let bookmarks = verify::<BookmarkLibrary>(&paths.bookmarks_file())?;
    if bookmarks == 0
        && paths
            .legacy_bookmarks_file()
            .try_exists()
            .map_err(|e| e.to_string())?
    {
        return Err("Legacy bookmark import is incomplete".into());
    }
    Ok(bookmarks
        + corrections(paths, |p| verify::<Corrections>(p).map(|n| n as u64))? as usize
        + verify::<DownloadQueue>(&paths.download_queue_file())?
        + verify::<HashMap<u64, crate::viewer_tools::ViewTransform>>(
            &paths.viewer_transforms_file(),
        )?
        + verify::<HashMap<u64, Vec<[u8; 3]>>>(&paths.colors_file())?)
}

pub fn maintain(paths: &AppPaths, repair: bool) -> Result<u64, String> {
    use super::{
        blocks::maintain,
        library::{BookmarkLibrary, DownloadQueue},
    };
    use std::collections::HashMap;
    let _lock = super::blocks::lock(&paths.data_dir.join("migrations"))?;
    Ok(corrections(paths, |p| maintain::<Corrections>(p, repair))?
        + maintain::<BookmarkLibrary>(&paths.bookmarks_file(), repair)?
        + maintain::<DownloadQueue>(&paths.download_queue_file(), repair)?
        + maintain::<HashMap<u64, crate::viewer_tools::ViewTransform>>(
            &paths.viewer_transforms_file(),
            repair,
        )?
        + maintain::<HashMap<u64, Vec<[u8; 3]>>>(&paths.colors_file(), repair)?)
}
