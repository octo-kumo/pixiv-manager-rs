//! Disposable, uncropped WebP previews. A segment contains a bounded table of
//! source keys and content hashes followed by the unique payloads. No catalog
//! rewrite or timestamp update on a hit. Loss of a segment is a cache miss.
use crate::io::{blocks::lock, write_atomic};
use sha2::{Digest, Sha256};
use std::{
    collections::HashMap,
    fs::{self, File},
    io::{Read, Seek, SeekFrom},
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
};

const LIMIT: u64 = 1024 << 20;
const SEGMENT: usize = 8 << 20;
const MAGIC: &[u8] = b"PMPV\x01";
const ENTRY: usize = 68;
const MAX_ENTRIES: usize = 4096;
type Hash = [u8; 32];

#[derive(Clone)]
struct Location {
    path: Arc<PathBuf>,
    offset: u64,
    len: u32,
}
#[derive(Default)]
struct Index {
    sources: HashMap<Hash, Hash>,
    data: HashMap<Hash, Location>,
}

fn files(root: &Path) -> Vec<(Option<std::time::SystemTime>, PathBuf, u64)> {
    let mut all = vec![];
    for f in fs::read_dir(root).into_iter().flatten().flatten() {
        let name = f.file_name();
        let Some(digest) = name.to_str().and_then(|s| s.strip_suffix(".pmpv")) else {
            continue;
        };
        if digest.len() != 64 || !digest.bytes().all(|b| b.is_ascii_hexdigit()) {
            continue;
        }
        if let Ok(m) = f.metadata() {
            if m.is_file() {
                all.push((m.modified().ok(), f.path(), m.len()))
            }
        }
    }
    all.sort_unstable();
    all
}

impl Index {
    fn open(root: &Path) -> Self {
        let mut index = Self::default();
        for (_, path, ..) in files(root) {
            let _ = index.add(path);
        }
        index
    }

    fn add(&mut self, path: PathBuf) -> Option<()> {
        let mut file = File::open(&path).ok()?;
        let mut header = [0; 41];
        file.read_exact(&mut header).ok()?;
        let count = u32::from_le_bytes(header[5..9].try_into().ok()?) as usize;
        if !header.starts_with(MAGIC) || count > MAX_ENTRIES {
            return None;
        }
        let mut table = vec![0; count * ENTRY];
        file.read_exact(&mut table).ok()?;
        if Sha256::digest(&table)[..] != header[9..] {
            return None;
        }
        let mut offset = (header.len() + table.len()) as u64;
        let total = file.metadata().ok()?.len();
        if total > SEGMENT as u64 {
            return None;
        }
        let path = Arc::new(path);
        for row in table.chunks_exact(ENTRY) {
            let key: Hash = row[..32].try_into().ok()?;
            let digest: Hash = row[32..64].try_into().ok()?;
            let len = u32::from_le_bytes(row[64..].try_into().ok()?);
            if offset + u64::from(len) > total {
                return None;
            }
            self.sources.insert(key, digest);
            if len > 0 {
                self.data.insert(
                    digest,
                    Location {
                        path: path.clone(),
                        offset,
                        len,
                    },
                );
                offset += u64::from(len);
            }
        }
        Some(())
    }

    fn read(&self, digest: &Hash) -> Option<Arc<[u8]>> {
        let loc = self.data.get(digest)?;
        let mut f = File::open(&*loc.path).ok()?;
        f.seek(SeekFrom::Start(loc.offset)).ok()?;
        let mut buf = vec![0; loc.len as usize];
        f.read_exact(&mut buf).ok()?;
        (Sha256::digest(&buf)[..] == digest[..]).then(|| buf.into())
    }
}

#[derive(Default)]
struct Batch {
    index: Index,
    pending: HashMap<Hash, Arc<[u8]>>,
    keys: Vec<(Hash, Hash)>,
    bytes: usize,
}

pub struct Previews {
    root: PathBuf,
    batch: Mutex<Batch>,
}
impl Previews {
    pub fn open(root: PathBuf) -> Self {
        Self {
            batch: Mutex::new(Batch {
                index: Index::open(&root),
                ..Default::default()
            }),
            root,
        }
    }
    pub fn get(&self, key: &str) -> Option<Arc<[u8]>> {
        let batch = self.batch.lock().unwrap();
        let digest = batch.index.sources.get(&Hash::from(Sha256::digest(key)))?;
        batch
            .pending
            .get(digest)
            .cloned()
            .or_else(|| batch.index.read(digest))
    }
    pub fn insert(&self, key: &str, bytes: Vec<u8>) {
        if bytes.is_empty() || bytes.len() + ENTRY + 41 > SEGMENT {
            return;
        }
        let key = Hash::from(Sha256::digest(key));
        let digest = Hash::from(Sha256::digest(&bytes));
        let mut b = self.batch.lock().unwrap();
        if b.keys.len() >= MAX_ENTRIES
            || 41 + b.bytes + bytes.len() + (b.keys.len() + 1) * ENTRY > SEGMENT
        {
            self.publish(&mut b);
        }
        if !b.pending.contains_key(&digest) && b.index.read(&digest).is_none() {
            b.bytes += bytes.len();
            b.pending.insert(digest, bytes.into());
        }
        b.index.sources.insert(key, digest);
        b.keys.push((key, digest));
    }
    fn publish(&self, b: &mut Batch) {
        if b.keys.is_empty() {
            return;
        }
        let keys = std::mem::take(&mut b.keys);
        let mut payload = Vec::<u8>::with_capacity(std::mem::take(&mut b.bytes));
        let mut table = Vec::with_capacity(keys.len() * ENTRY);
        for (key, digest) in keys {
            table.extend(key);
            table.extend(digest);
            let bytes = b.pending.remove(&digest).unwrap_or_default();
            table.extend((bytes.len() as u32).to_le_bytes());
            payload.extend(&*bytes);
        }
        let mut data = MAGIC.to_vec();
        data.extend(((table.len() / ENTRY) as u32).to_le_bytes());
        data.extend(Sha256::digest(&table));
        data.extend(table);
        data.extend(payload);
        let path = self.root.join(format!(
            "{}.pmpv",
            Sha256::digest(&data)
                .iter()
                .map(|b| format!("{b:02x}"))
                .collect::<String>()
        ));
        let Ok(_lock) = lock(&self.root) else { return };
        if let Err(e) = write_atomic(&path, &data) {
            log::warn!("Cannot save generated previews: {e}");
            return;
        }
        let _ = b.index.add(path);
        let entries = files(&self.root);
        let mut total: u64 = entries.iter().map(|e| e.2).sum();
        for (_, old, len) in entries {
            if total <= LIMIT {
                break;
            }
            if fs::remove_file(old).is_ok() {
                total -= len
            }
        }
    }
    pub fn clear(root: &Path) -> Result<(), String> {
        let _guard = lock(root)?;
        for (_, path, _) in files(root) {
            fs::remove_file(path).map_err(|e| e.to_string())?;
        }
        Ok(())
    }
}
impl Drop for Previews {
    fn drop(&mut self) {
        if let Ok(mut b) = self.batch.lock() {
            self.publish(&mut b)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn content_is_shared_verified_and_repaired() {
        let tmp = tempfile::tempdir().unwrap();
        let open = || Previews::open(tmp.path().to_owned());
        let bytes = vec![12; 8192];
        let cache = open();
        cache.insert("a", bytes.clone());
        cache.insert("b", bytes.clone());
        assert_eq!(&*cache.get("b").unwrap(), &bytes);
        drop(cache);
        let segments = files(tmp.path());
        assert_eq!(segments.len(), 1);
        assert!(segments[0].2 < 9000);
        for key in ["a", "b"] {
            assert_eq!(&*open().get(key).unwrap(), &bytes)
        }
        let path = &segments[0].1;
        let mut data = fs::read(path).unwrap();
        *data.last_mut().unwrap() ^= 1;
        fs::write(path, data).unwrap();
        assert!(open().get("a").is_none());
        open().insert("a", bytes.clone());
        assert_eq!(&*open().get("a").unwrap(), &bytes);
        fs::write(tmp.path().join("unrelated"), [0]).unwrap();
        Previews::clear(tmp.path()).unwrap();
        assert!(tmp.path().join("unrelated").exists());
        assert!(open().get("a").is_none());
    }
}
