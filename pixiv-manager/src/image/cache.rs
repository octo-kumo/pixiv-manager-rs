use lru::LruCache;
use sha2::{Digest, Sha256};
use std::collections::HashSet;
use std::ffi::OsStr;
use std::path::{Path, PathBuf};

pub fn default_disk_mib() -> u64 {
    8192
}

fn payload(name: &OsStr) -> bool {
    name.to_str()
        .is_some_and(|s| s.len() == 64 && s.bytes().all(|c| c.is_ascii_hexdigit()))
}

/// Accesses update the in-process order only. File modification time seeds it
/// once per launch. Prefer keeping bookmarked previews under disk pressure.
struct Inventory {
    sizes: LruCache<String, u64>,
    bookmarks: HashSet<String>,
    bytes: u64,
    limit: u64,
}
impl Inventory {
    fn scan(dir: &Path, limit: u64, bookmarks: HashSet<String>) -> Self {
        let mut files: Vec<_> = std::fs::read_dir(dir)
            .into_iter()
            .flatten()
            .flatten()
            .filter_map(|entry| {
                let name = entry.file_name();
                if !payload(&name) {
                    return None;
                }
                let metadata = entry.metadata().ok()?;
                metadata.is_file().then(|| {
                    (
                        metadata.modified().ok(),
                        name.to_string_lossy().into_owned(),
                        metadata.len(),
                    )
                })
            })
            .collect();
        files.sort_unstable();
        let mut inventory = Self {
            sizes: LruCache::unbounded(),
            bytes: 0,
            bookmarks,
            limit,
        };
        for (_, name, bytes) in files {
            inventory.bytes += bytes;
            inventory.sizes.put(name, bytes);
        }
        inventory.trim(dir);
        inventory
    }
    fn trim(&mut self, dir: &Path) {
        if self.bytes <= self.limit {
            return;
        }
        let mut skipped = Vec::new();
        for bookmarked in [false, true] {
            while self.bytes > self.limit {
                let Some((key, len)) = self.sizes.pop_lru() else {
                    break;
                };
                if !bookmarked && self.bookmarks.contains(&key) {
                    skipped.push((key, len));
                    continue;
                }
                match std::fs::remove_file(dir.join(&key)) {
                    Ok(()) => self.bytes -= len,
                    Err(e) if e.kind() == std::io::ErrorKind::NotFound => self.bytes -= len,
                    Err(e) => {
                        log::warn!("Cache eviction failed: {e}");
                        skipped.push((key, len))
                    }
                }
            }
            for (key, len) in skipped.drain(..).rev() {
                self.sizes.push(key, len);
            }
        }
    }
}

use std::sync::{Arc, Mutex};

/// Only temp files older than this are removed: a younger one may belong to a
/// concurrent writer in another process.
const STALE_TEMP_AGE: std::time::Duration = std::time::Duration::from_secs(3600);

/// Default in-memory budget for cached image bytes (96 MB).
pub const DEFAULT_MEMORY_BUDGET: usize = 96 * 1024 * 1024;

/// Two-layer image cache: an LRU of raw bytes in RAM plus files keyed by
/// `sha256(url)` on disk. Corrupt disk entries are deleted and treated as a
/// miss. The app shares one instance behind an `Arc`.
pub struct ImageCache {
    disk_dir: PathBuf,
    inventory: Arc<Mutex<Option<Inventory>>>,
    memory: Mutex<LruCache<String, Arc<[u8]>>>,
    memory_bytes: Mutex<usize>,
    max_memory_bytes: usize,
}

impl Default for ImageCache {
    /// An in-memory-only cache (no disk layer). Useful for defaults/tests.
    fn default() -> Self {
        Self {
            disk_dir: PathBuf::new(),
            inventory: Default::default(),
            memory: Mutex::new(LruCache::unbounded()),
            memory_bytes: Mutex::new(0),
            max_memory_bytes: DEFAULT_MEMORY_BUDGET,
        }
    }
}

impl ImageCache {
    /// Create a cache backed by `disk_dir` with the given RAM byte budget.
    pub fn new(disk_dir: PathBuf, max_memory_bytes: usize) -> Self {
        Self::with_limit(
            disk_dir,
            max_memory_bytes,
            default_disk_mib() << 20,
            HashSet::new(),
        )
    }
    pub fn with_limit(
        disk_dir: PathBuf,
        max_memory_bytes: usize,
        disk_limit: u64,
        bookmarks: HashSet<String>,
    ) -> Self {
        if disk_dir.as_os_str().is_empty() {
            return Self {
                max_memory_bytes,
                ..Self::default()
            };
        }
        let _ = std::fs::create_dir_all(&disk_dir);
        // Only crash leftovers: an age guard keeps a live writer's temp file
        // safe when two processes share the cache.
        crate::io::cleanup_stale_atomic_temps(&disk_dir, STALE_TEMP_AGE);
        Self {
            inventory: Arc::new(Mutex::new(Some(Inventory::scan(
                &disk_dir, disk_limit, bookmarks,
            )))),
            disk_dir,
            memory: Mutex::new(LruCache::unbounded()),
            memory_bytes: Mutex::new(0),
            max_memory_bytes,
        }
    }

    pub fn cache_key(url: &str) -> String {
        const HEX: &[u8; 16] = b"0123456789abcdef";
        let mut key = String::with_capacity(64);
        for byte in Sha256::digest(url.as_bytes()) {
            key.push(HEX[(byte >> 4) as usize] as char);
            key.push(HEX[(byte & 15) as usize] as char);
        }
        key
    }

    /// Preview consumers open the file themselves. Check only the header
    /// here so scrolling doesn't read every hit twice or fill the RAM LRU.
    pub(crate) fn preview_path(&self, url: &str) -> (PathBuf, bool) {
        use std::io::Read;
        let key = Self::cache_key(url);
        let path = self.disk_dir.join(&key);
        if self.disk_dir.as_os_str().is_empty() {
            return (path, false);
        }
        let mut header = [0; 12];
        let valid = match std::fs::File::open(&path).and_then(|mut f| f.read_exact(&mut header)) {
            Ok(()) => looks_like_image(&header),
            Err(e) if e.kind() == std::io::ErrorKind::UnexpectedEof => false,
            Err(_) => return (path, false),
        };
        if valid {
            if let Some(inventory) = self.inventory.lock().unwrap().as_mut() {
                inventory.sizes.get(&key);
            }
        } else {
            let _ = std::fs::remove_file(&path);
        }
        (path, valid)
    }

    #[cfg(test)]
    fn disk_path(&self, url: &str) -> PathBuf {
        self.disk_dir.join(Self::cache_key(url))
    }

    /// Look up cached bytes for `url`: RAM layer, then disk layer. A disk hit
    /// is validated (image magic bytes) and promoted into the RAM layer.
    /// Corrupt disk entries are deleted and treated as a miss.
    pub fn get(&self, url: &str) -> Option<Vec<u8>> {
        self.get_shared(url).map(|bytes| bytes.to_vec())
    }

    pub fn get_shared(&self, url: &str) -> Option<Arc<[u8]>> {
        self.get_bounded(url, usize::MAX)
    }

    pub(crate) fn get_bounded(&self, url: &str, limit: usize) -> Option<Arc<[u8]>> {
        let key = Self::cache_key(url);
        if let Some(inventory) = self.inventory.lock().unwrap().as_mut() {
            inventory.sizes.get(&key);
        }
        {
            let mut memory = self.memory.lock().unwrap();
            if let Some(data) = memory.get(&key) {
                return (data.len() <= limit).then(|| data.clone());
            }
        }

        if self.disk_dir.as_os_str().is_empty() {
            return None;
        }
        let path = self.disk_dir.join(&key);
        if path.metadata().is_ok_and(|m| m.len() <= limit as u64) {
            #[cfg(feature = "profiling")]
            let start = std::time::Instant::now();
            if let Ok(data) = std::fs::read(&path) {
                #[cfg(feature = "profiling")]
                crate::profiling::tracing::record_file(
                    crate::profiling::tracing::FileOp::Read,
                    path.display().to_string(),
                    data.len(),
                    start.elapsed(),
                );
                if looks_like_image(&data) {
                    let data: Arc<[u8]> = data.into();
                    self.insert_memory(key, data.clone());
                    return Some(data);
                }
                log::warn!("[image_cache] corrupt entry, deleting {:?}", path);
                let _ = std::fs::remove_file(&path);
            }
        }
        None
    }

    /// Insert bytes into the RAM layer (respecting the byte budget) and write
    /// them to disk atomically. No-op for the RAM-only default cache.
    pub fn insert(&self, url: &str, bytes: Vec<u8>) {
        let key = Self::cache_key(url);
        let bytes: Arc<[u8]> = bytes.into();
        self.insert_memory(key.clone(), bytes.clone());
        if self.disk_dir.as_os_str().is_empty() {
            return;
        }
        write_atomic(&self.disk_dir, &key, &bytes, &self.inventory);
    }

    /// Like [`ImageCache::insert`] but performs the disk write on a blocking
    /// thread so a large image doesn't stall the UI thread. The RAM layer is
    /// updated synchronously.
    pub async fn insert_async(&self, url: &str, bytes: Vec<u8>) {
        self.insert_shared(url, bytes.into()).await
    }
    pub async fn insert_shared(&self, url: &str, bytes: Arc<[u8]>) {
        let key = Self::cache_key(url);
        self.insert_memory(key.clone(), bytes.clone());
        if self.disk_dir.as_os_str().is_empty() {
            return;
        }
        let dir = self.disk_dir.clone();
        let inventory = self.inventory.clone();
        tokio::task::spawn_blocking(move || write_atomic(&dir, &key, &bytes, &inventory))
            .await
            .ok();
    }

    fn insert_memory(&self, key: String, bytes: Arc<[u8]>) {
        let mut memory = self.memory.lock().unwrap();
        let mut bytes_total = self.memory_bytes.lock().unwrap();
        if let Some(old) = memory.pop(&key) {
            *bytes_total = bytes_total.saturating_sub(old.len());
        }
        // A single oversized original would evict the entire cache and
        // then immediately evict itself. Keep the other useful entries.
        if bytes.len() > self.max_memory_bytes {
            return;
        }
        *bytes_total += bytes.len();
        memory.put(key, bytes);
        // Evict least-recently-used entries until within the byte budget.
        while *bytes_total > self.max_memory_bytes {
            if let Some((_, evicted)) = memory.pop_lru() {
                *bytes_total = bytes_total.saturating_sub(evicted.len());
            } else {
                break;
            }
        }
    }

    /// Current in-memory cache size in bytes (for the debug overlay).
    pub fn memory_bytes(&self) -> usize {
        *self.memory_bytes.lock().unwrap()
    }

    /// Drop every cached entry (RAM + disk). Used to invalidate the
    /// *processed* thumbnail cache when the grid size or quality option
    /// changes — the raw URL→bytes cache is a separate instance and survives.
    pub fn clear(&self) {
        let mut memory = self.memory.lock().unwrap();
        memory.clear();
        *self.memory_bytes.lock().unwrap() = 0;
        let mut inventory = self.inventory.lock().unwrap();
        if let Some(disk) = inventory.as_mut() {
            disk.sizes.clear();
            disk.bytes = 0;
        }
        if let Ok(entries) = std::fs::read_dir(&self.disk_dir) {
            for entry in entries.flatten() {
                let path = entry.path();
                let name = entry.file_name();
                if payload(&name) {
                    let _ = std::fs::remove_file(path);
                }
            }
        }
    }
}

/// Write `bytes` to `dir/key` through the shared atomic writer.
fn write_atomic(dir: &Path, key: &str, bytes: &[u8], inventory: &Mutex<Option<Inventory>>) {
    if inventory
        .lock()
        .unwrap()
        .as_ref()
        .is_some_and(|i| bytes.len() as u64 > i.limit)
    {
        return;
    }
    let final_path = dir.join(key);
    if let Err(e) = crate::io::write_atomic(&final_path, bytes) {
        log::warn!("[image_cache] disk write failed: {e}");
    } else if let Some(disk) = inventory.lock().unwrap().as_mut() {
        let len = bytes.len() as u64;
        let old = disk.sizes.put(key.to_string(), len).unwrap_or_default();
        disk.bytes = disk.bytes.saturating_sub(old) + len;
        disk.trim(dir);
    }
}

/// Best-effort move of a legacy cache tree into the current cache directory.
///
/// Recursive because the cache has namespaces (thumbnails live in `thumb/`).
/// The cache is disposable: failures are logged and the legacy tree is left
/// in place rather than risking partial deletion of anything else.
pub fn migrate_legacy_cache(legacy: &std::path::Path, current: &std::path::Path) {
    if !legacy.is_dir()
        || legacy == current
        || legacy.is_symlink()
        || current.is_symlink()
        || current.starts_with(legacy)
    {
        return;
    }
    let moved = migrate_tree(legacy, current);
    log::info!(
        "[image_cache] migrated {moved} cached file(s) from {} to {}",
        legacy.display(),
        current.display()
    );
}

fn migrate_tree(from_root: &std::path::Path, to_root: &std::path::Path) -> usize {
    let mut moved = 0;
    let mut dirs = vec![std::path::PathBuf::new()];
    while let Some(rel) = dirs.pop() {
        let from_dir = from_root.join(&rel);
        let Ok(entries) = std::fs::read_dir(&from_dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let rel_child = rel.join(entry.file_name());
            let from = from_root.join(&rel_child);
            let to = to_root.join(&rel_child);
            if from.is_symlink() || to.is_symlink() {
                continue;
            }
            if from.is_dir() {
                if std::fs::create_dir_all(&to).is_ok() {
                    dirs.push(rel_child);
                }
                continue;
            }
            if !from.is_file() || to.exists() {
                continue;
            }
            if let Some(parent) = to.parent() {
                let _ = std::fs::create_dir_all(parent);
            }
            let ok = std::fs::rename(&from, &to).is_ok()
                || std::fs::read(&from).is_ok_and(|bytes| {
                    crate::io::write_atomic(&to, &bytes).is_ok()
                        && std::fs::read(&to).is_ok_and(|actual| actual == bytes)
                        && std::fs::remove_file(&from).is_ok()
                });
            if ok {
                moved += 1;
            }
        }
    }
    moved
}

/// Cheap magic-byte check for the image formats Pixiv serves (JPEG/PNG/GIF/WebP).
fn looks_like_image(bytes: &[u8]) -> bool {
    if bytes.len() < 12 {
        return false;
    }
    matches!(
        bytes,
        [0xFF, 0xD8, 0xFF, ..]                       // JPEG
            | [0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A, ..] // PNG
            | [b'G', b'I', b'F', b'8', ..]           // GIF
            | [b'R', b'I', b'F', b'F', _, _, _, _, b'W', b'E', b'B', b'P', ..] // WebP
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cache_key_is_deterministic() {
        let k1 = ImageCache::cache_key("https://example.com/1.jpg");
        let k2 = ImageCache::cache_key("https://example.com/1.jpg");
        assert_eq!(k1, k2);
        assert_eq!(
            ImageCache::cache_key("abc"),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
    }

    #[test]
    fn oversized_original_preserves_other_entries() {
        let cache = ImageCache::new(PathBuf::new(), 10);
        cache.insert("first", vec![1; 4]);
        cache.insert("second", vec![2; 5]);
        cache.insert("first", vec![3; 11]);
        assert_eq!(cache.memory_bytes(), 5);
        assert!(cache.get("first").is_none());
        assert_eq!(cache.get("second").unwrap(), vec![2; 5]);
    }

    #[test]
    fn preview_lookup_checks_disk_without_promoting_bytes() {
        let dir = tempfile::tempdir().unwrap();
        let cache = ImageCache::new(dir.path().to_owned(), 1024);
        let (path, hit) = cache.preview_path("preview");
        assert!(!hit);
        std::fs::write(&path, b"invalid file").unwrap();
        assert!(!cache.preview_path("preview").1);
        assert!(!path.exists());
        std::fs::write(&path, b"GIF89a123456").unwrap();
        assert!(cache.preview_path("preview").1);
        assert_eq!(cache.memory_bytes(), 0);
    }

    #[test]
    fn cache_key_differs_for_different_urls() {
        let k1 = ImageCache::cache_key("https://example.com/1.jpg");
        let k2 = ImageCache::cache_key("https://example.com/2.jpg");
        assert_ne!(k1, k2);
    }

    #[test]
    fn memory_get_insert_roundtrip() {
        let cache = ImageCache::default();
        assert!(cache.get("url1").is_none());
        cache.insert("url1", vec![1, 2, 3]);
        assert_eq!(cache.get("url1"), Some(vec![1, 2, 3]));
    }

    #[test]
    fn disk_budget_favors_bookmarks_and_clear_is_scoped() {
        let root = tempfile::tempdir().unwrap();
        let dir = root.path();
        let unrelated = dir.join("unrelated");
        std::fs::write(&unrelated, b"keep").unwrap();
        let cache = ImageCache::with_limit(
            dir.to_owned(),
            64,
            32,
            HashSet::from([ImageCache::cache_key("bookmark")]),
        );
        for url in ["bookmark", "old", "new"] {
            cache.insert(url, vec![1; 16])
        }
        assert!(cache.disk_path("bookmark").exists());
        assert!(cache.disk_path("new").exists());
        assert!(!cache.disk_path("old").exists());
        let bytes = cache.get_shared("bookmark").unwrap();
        assert!(Arc::ptr_eq(&bytes, &cache.get_shared("bookmark").unwrap()));
        cache.clear();
        assert!(unrelated.exists());
        assert_eq!(cache.memory_bytes(), 0);
    }

    #[test]
    fn memory_lru_eviction() {
        let cache = ImageCache::new(PathBuf::new(), 10);
        cache.insert("k1", vec![0; 6]);
        cache.insert("k2", vec![0; 6]); // budget 10 → evicts k1
        assert!(cache.get("k1").is_none());
        assert!(cache.get("k2").is_some());
    }

    #[test]
    fn disk_persists_and_is_read_back() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().to_path_buf();
        let cache = ImageCache::new(dir.clone(), 1000);
        cache.insert(
            "https://example.com/x.jpg",
            vec![0xFF, 0xD8, 0xFF, 0xE0, 0, 0, 0, 0, 0, 0, 0, 0, 1, 2, 3],
        );

        // A fresh instance (empty RAM) must find it on disk.
        let reloaded = ImageCache::new(dir, 1000);
        assert_eq!(
            reloaded.get("https://example.com/x.jpg"),
            Some(vec![
                0xFF, 0xD8, 0xFF, 0xE0, 0, 0, 0, 0, 0, 0, 0, 0, 1, 2, 3
            ])
        );
    }

    #[test]
    fn corrupt_disk_entry_is_deleted_and_treated_as_miss() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().to_path_buf();
        let cache = ImageCache::new(dir.clone(), 1000);
        cache.insert(
            "https://example.com/bad.jpg",
            vec![0xFF, 0xD8, 0xFF, 0xE0, 0, 0, 0, 0, 0, 0, 0, 0, 9, 9, 9],
        );

        // Corrupt the stored file, then read through a fresh instance so the
        // RAM layer doesn't shadow the disk.
        let path = dir.join(ImageCache::cache_key("https://example.com/bad.jpg"));
        std::fs::write(&path, b"not an image").unwrap();
        let reloaded = ImageCache::new(dir, 1000);

        assert!(reloaded.get("https://example.com/bad.jpg").is_none());
        assert!(!path.exists(), "corrupt entry should be deleted");
    }

    #[test]
    fn non_image_bytes_rejected() {
        assert!(!looks_like_image(b"this is definitely not an image"));
        assert!(!looks_like_image(b""));
        assert!(!looks_like_image(&[0xFF]));
        assert!(looks_like_image(&[
            0xFF, 0xD8, 0xFF, 0xE0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0
        ]));
        assert!(looks_like_image(&[
            0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A, 0, 0, 0, 0, 0, 0, 0, 0
        ]));
    }
}
