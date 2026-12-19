//! One-time startup migrations between on-disk layouts.
//!
//! Persistent state (library, queue, colours, metadata, viewer transforms) is
//! moved with copy-verify-delete semantics: a file disappears from the old
//! location only after verifying the copy byte for byte. Anything that cannot
//! be moved stays where it is and is logged, so a failed migration can never
//! lose bookmarks. The image cache is disposable and migrated best effort.

use std::path::Path;

use crate::io::paths::AppPaths;

/// Age above which a temp file is treated as a crash leftover.
const STALE_TEMP_AGE: std::time::Duration = std::time::Duration::from_secs(3600);

#[derive(Default)]
pub struct Migration {
    pub records: usize,
    pub original: u64,
    pub stored: u64,
    pub issues: Vec<String>,
}
impl Migration {
    pub fn summary(&self) -> String {
        let mut notes = self.issues.clone();
        if self.original > 0 {
            notes.push(format!(
                "Migrated {} records · {} bytes of retained originals · {} bytes in new stores",
                self.records, self.original, self.stored
            ));
        }
        notes.join(" · ")
    }
}

/// Run every startup migration and cleanup, in order.
///
/// Must run before anything reads the library or the cache, and after the
/// paths are known.
pub fn run_startup_migrations(paths: &AppPaths) {
    let report = migrate(paths, |_| {});
    if report.original > 0 {
        log::info!("{}", report.summary());
    }
}

pub fn migrate(paths: &AppPaths, mut progress: impl FnMut(&'static str)) -> Migration {
    let mut report = Migration::default();
    let _guard = match super::blocks::lock(&paths.data_dir.join("migrations")) {
        Ok(lock) => lock,
        Err(e) => {
            log::error!("[migrate] {e}");
            report.issues.push(e);
            return report;
        }
    };
    for legacy in paths.legacy_data_roots() {
        migrate_legacy_data(&legacy, &paths.data_dir);
    }
    fn import<T: super::blocks::Collection>(
        name: &'static str,
        file: std::path::PathBuf,
        source: Option<std::path::PathBuf>,
        report: &mut Migration,
        progress: &mut impl FnMut(&'static str),
    ) {
        let legacy = source.as_ref().unwrap_or(&file);
        let dir = file.with_extension("store");
        if !legacy.is_file() || dir.join("current").exists() {
            return;
        }
        progress(name);
        match super::blocks::load_from::<T>(&file, legacy) {
            Ok(Some(value)) if dir.join("current").is_file() => {
                report.records += value.rows().count();
                report.original += legacy.metadata().map_or(0, |m| m.len());
                match super::report::usage(&dir) {
                    Ok(bytes) => report.stored += bytes,
                    Err(e) => report.issues.push(format!("{name} inventory failed · {e}")),
                }
            }
            Ok(_) => report.issues.push(format!("Recover {name} before editing")),
            Err(e) => {
                log::error!("[migrate] {name}: {e}");
                report.issues.push(format!("Cannot migrate {name} · {e}"));
            }
        }
    }
    let bookmarks = paths.bookmarks_file();
    let source = (!bookmarks.exists()).then(|| paths.legacy_bookmarks_file());
    import::<super::library::BookmarkLibrary>(
        "bookmarks",
        bookmarks,
        source,
        &mut report,
        &mut progress,
    );
    import::<super::library::DownloadQueue>(
        "download queue",
        paths.download_queue_file(),
        None,
        &mut report,
        &mut progress,
    );
    import::<std::collections::HashMap<u64, Vec<[u8; 3]>>>(
        "palettes",
        paths.colors_file(),
        None,
        &mut report,
        &mut progress,
    );
    import::<std::collections::HashMap<u64, crate::viewer_tools::ViewTransform>>(
        "viewer settings",
        paths.viewer_transforms_file(),
        None,
        &mut report,
        &mut progress,
    );
    if let Ok(entries) = std::fs::read_dir(paths.intelligence_dir().join("galleries")) {
        for item in entries
            .flatten()
            .filter(|e| e.file_type().is_ok_and(|t| t.is_dir()))
        {
            import::<
                std::collections::BTreeMap<
                    crate::intelligence::PageKey,
                    crate::intelligence::Edits,
                >,
            >(
                "corrections",
                item.path().join("edits.bin"),
                None,
                &mut report,
                &mut progress,
            );
        }
    }
    if let Some(legacy_cache) = crate::io::paths::legacy_image_cache_dir() {
        if legacy_cache != paths.image_cache_dir() {
            crate::image::cache::migrate_legacy_cache(&legacy_cache, &paths.image_cache_dir());
        }
    }
    for dir in [
        paths.config_dir.clone(),
        paths.library_dir(),
        paths.meta_dir(),
        paths.image_cache_dir(),
        paths.image_cache_dir().join("thumb"),
    ] {
        crate::io::cleanup_stale_atomic_temps(&dir, STALE_TEMP_AGE);
    }
    report
}

/// Move `legacy_root/library` into `data_dir/library` when the destination is
/// missing.
///
/// Returns the number of files moved.
pub fn migrate_legacy_data(legacy_root: &Path, data_dir: &Path) -> usize {
    let from = legacy_root.join("library");
    let to = data_dir.join("library");
    if !from.is_dir() || from.is_symlink() || to.is_symlink() || from == to {
        return 0;
    }
    if std::fs::create_dir_all(data_dir).is_err() {
        log::warn!("[migrate] cannot create {}", data_dir.display());
        return 0;
    }
    if to.exists() {
        return copy_tree(&from, &to);
    }
    match std::fs::rename(&from, &to) {
        Ok(()) => {
            log::info!("[migrate] moved {} to {}", from.display(), to.display());
            count_files(&to)
        }
        Err(rename_err) => {
            log::info!(
                "[migrate] rename failed ({rename_err}); copying {} to {}",
                from.display(),
                to.display()
            );
            copy_tree(&from, &to)
        }
    }
}

/// Copy every file, verifying its content, and only then remove the source.
fn copy_tree(from: &Path, to: &Path) -> usize {
    let mut moved = 0;
    let mut stack = vec![from.to_path_buf()];
    while let Some(dir) = stack.pop() {
        let Ok(entries) = std::fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let src = entry.path();
            let Ok(rel) = src.strip_prefix(from) else {
                continue;
            };
            let dst = to.join(rel);
            let Ok(kind) = entry.file_type() else {
                continue;
            };
            if kind.is_symlink() || dst.is_symlink() {
                continue;
            }
            if kind.is_dir() {
                let _ = std::fs::create_dir_all(&dst);
                stack.push(src);
                continue;
            }
            if dst.exists() {
                continue;
            }
            if let Some(parent) = dst.parent() {
                let _ = std::fs::create_dir_all(parent);
            }
            if !kind.is_file() {
                continue;
            }
            let Ok(bytes) = std::fs::read(&src) else {
                continue;
            };
            match super::write_atomic_private(&dst, &bytes) {
                Ok(()) => {
                    let same_len = std::fs::read(&dst)
                        .map(|actual| actual == bytes)
                        .unwrap_or(false);
                    if same_len {
                        let _ = std::fs::remove_file(&src);
                        moved += 1;
                    } else {
                        log::warn!("[migrate] short copy for {}", src.display());
                    }
                }
                Err(e) => log::warn!("[migrate] cannot copy {}: {e}", src.display()),
            }
        }
    }
    moved
}

fn count_files(root: &Path) -> usize {
    let mut count = 0;
    let mut stack = vec![root.to_path_buf()];
    while let Some(dir) = stack.pop() {
        let Ok(entries) = std::fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.flatten() {
            if entry.file_type().is_ok_and(|kind| kind.is_dir()) {
                stack.push(entry.path());
            } else {
                count += 1;
            }
        }
    }
    count
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn standalone_bookmark_array_is_imported_once() {
        let root = tempfile::tempdir().unwrap();
        let paths = super::AppPaths::rooted(root.path().to_owned());
        let source = paths.legacy_bookmarks_file();
        let works = [
            crate::test_util::mock_illust(42),
            crate::test_util::mock_illust(crate::media::twitter_key(42)),
        ];
        let original = serde_json::to_vec(&works).unwrap();
        std::fs::write(&source, &original).unwrap();
        let mut labels = Vec::new();
        let report = super::migrate(&paths, |category| labels.push(category));
        assert_eq!(labels, ["bookmarks"]);
        assert_eq!(report.records, 2);
        assert_eq!(report.original, original.len() as u64);
        assert!(report.stored > 0 && report.issues.is_empty());
        let target = paths.bookmarks_file();
        let mut loaded = super::super::library::BookmarkLibrary::try_load(&target).unwrap();
        assert_eq!(serde_json::to_vec(&loaded.illusts).unwrap(), original);
        assert!(loaded.remove(42));
        loaded.save_atomic(&target).unwrap();
        super::run_startup_migrations(&paths);
        assert_eq!(
            super::super::library::BookmarkLibrary::try_load(&target)
                .unwrap()
                .illusts
                .len(),
            1
        );
        assert_eq!(std::fs::read(source).unwrap(), original);
    }

    #[test]
    fn moves_a_legacy_library_directory() {
        let dir = tempfile::tempdir().unwrap();
        let legacy = dir.path().join("pixiv-manager");
        std::fs::create_dir_all(legacy.join("library/meta")).unwrap();
        std::fs::write(legacy.join("library/bookmarks.json"), b"{}").unwrap();
        std::fs::write(legacy.join("library/meta/1.json"), b"{}").unwrap();

        let data = legacy.join("data");
        assert_eq!(migrate_legacy_data(&legacy, &data), 2);
        assert!(data.join("library/bookmarks.json").is_file());
        assert!(data.join("library/meta/1.json").is_file());
        assert!(!legacy.join("library").exists());
    }

    #[test]
    fn does_not_overwrite_an_existing_library() {
        let dir = tempfile::tempdir().unwrap();
        let legacy = dir.path().join("pixiv-manager");
        std::fs::create_dir_all(legacy.join("library")).unwrap();
        std::fs::write(legacy.join("library/bookmarks.json"), b"old").unwrap();
        let data = legacy.join("data");
        std::fs::create_dir_all(data.join("library")).unwrap();
        std::fs::write(data.join("library/bookmarks.json"), b"new").unwrap();

        assert_eq!(migrate_legacy_data(&legacy, &data), 0);
        assert_eq!(
            std::fs::read(data.join("library/bookmarks.json")).unwrap(),
            b"new"
        );
        assert_eq!(
            std::fs::read(legacy.join("library/bookmarks.json")).unwrap(),
            b"old"
        );
    }

    #[test]
    fn resumes_partial_tree_without_changing_existing_files() {
        let root = tempfile::tempdir().unwrap();
        let old = root.path().join("old");
        let new = root.path().join("new");
        std::fs::create_dir_all(old.join("library/meta")).unwrap();
        std::fs::create_dir_all(new.join("library")).unwrap();
        std::fs::write(old.join("library/meta/1.json"), b"detail").unwrap();
        std::fs::write(old.join("library/bookmarks.json"), b"obsolete").unwrap();
        std::fs::write(new.join("library/bookmarks.json"), b"current").unwrap();
        assert_eq!(migrate_legacy_data(&old, &new), 1);
        assert_eq!(migrate_legacy_data(&old, &new), 0);
        assert_eq!(
            std::fs::read(new.join("library/meta/1.json")).unwrap(),
            b"detail"
        );
        assert_eq!(
            std::fs::read(new.join("library/bookmarks.json")).unwrap(),
            b"current"
        );
    }

    #[test]
    fn copy_fallback_keeps_source_until_verified() {
        let dir = tempfile::tempdir().unwrap();
        let from = dir.path().join("from");
        let to = dir.path().join("to");
        std::fs::create_dir_all(from.join("nested")).unwrap();
        std::fs::write(from.join("a.json"), b"aaaa").unwrap();
        std::fs::write(from.join("nested/b.json"), b"bbbb").unwrap();

        assert_eq!(copy_tree(&from, &to), 2);
        assert_eq!(std::fs::read(to.join("a.json")).unwrap(), b"aaaa");
        assert_eq!(std::fs::read(to.join("nested/b.json")).unwrap(), b"bbbb");
        assert!(!from.join("a.json").exists());
    }
}
