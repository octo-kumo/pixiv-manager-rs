//! Content-addressed postcard blocks. A manifest is the only commit point.
//! Readers hold the same per-store lock as writers through the last block read.
use super::write_atomic;
use fs2::FileExt;
use serde::{de::DeserializeOwned, Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    collections::{HashMap, HashSet},
    fs::{self, File},
    io::Read,
    path::{Path, PathBuf},
};

const MAGIC: &[u8] = b"PMBL\x01";
const MAX: usize = 32 * 1024 * 1024;
type Hash = [u8; 32];
type Result<T> = std::result::Result<T, String>;

pub fn lock(dir: &Path) -> Result<File> {
    fs::create_dir_all(dir).map_err(err)?;
    let file = File::options()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .open(dir.join("write.lock"))
        .map_err(err)?;
    FileExt::lock_exclusive(&file).map_err(err)?;
    Ok(file)
}
fn err(e: impl std::fmt::Display) -> String {
    e.to_string()
}
pub fn encode(bytes: &[u8]) -> Result<Vec<u8>> {
    if bytes.len() > MAX {
        return Err("Block exceeds size limit".into());
    }
    let mut out = MAGIC.to_vec();
    out.extend(Sha256::digest(bytes));
    out.extend(zstd::bulk::compress(bytes, 3).map_err(err)?);
    Ok(out)
}
pub fn decode(bytes: &[u8]) -> Result<Vec<u8>> {
    let body = bytes
        .strip_prefix(MAGIC)
        .filter(|b| b.len() > 32)
        .ok_or("Invalid block version")?;
    let raw = zstd::bulk::decompress(&body[32..], MAX).map_err(err)?;
    if Sha256::digest(&raw)[..] != body[..32] {
        return Err("Block checksum mismatch".into());
    }
    Ok(raw)
}
fn read(path: &Path) -> Result<Vec<u8>> {
    let mut data = Vec::new();
    File::open(path)
        .map_err(err)?
        .take((MAX * 2) as u64)
        .read_to_end(&mut data)
        .map_err(err)?;
    decode(&data).map_err(|e| format!("{}: {e}", path.display()))
}
#[cfg(test)]
thread_local! {static FAIL_PUBLISH:std::cell::Cell<bool>=const{std::cell::Cell::new(false)};}
fn publish(path: &Path, raw: &[u8]) -> Result<()> {
    #[cfg(test)]
    if path.ends_with("current") && FAIL_PUBLISH.with(|v| v.replace(false)) {
        return Err("Injected failure: insufficient disk space".into());
    }
    write_atomic(path, &encode(raw)?).map_err(err)?;
    if read(path)? != raw {
        return Err("Block verification failed".into());
    }
    Ok(())
}
pub fn unpack<T: DeserializeOwned>(bytes: &[u8]) -> Result<T> {
    match postcard::take_from_bytes(bytes) {
        Ok((v, [])) => Ok(v),
        _ => Err("Invalid postcard record".into()),
    }
}

#[derive(Serialize, Deserialize, Default)]
struct Manifest {
    generation: u64,
    header: Vec<u8>,
    blocks: Vec<Hash>,
    header_pages: Vec<Hash>,
}
fn block_path(dir: &Path, hash: &Hash) -> PathBuf {
    use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine};
    dir.join(format!("{}.zst", URL_SAFE_NO_PAD.encode(hash)))
}

pub(crate) trait Collection: Sized + DeserializeOwned {
    type Row: Serialize + DeserializeOwned;
    type Header: Serialize + DeserializeOwned;
    fn read_legacy(file: File) -> Result<Self> {
        serde_json::from_reader(std::io::BufReader::new(file)).map_err(err)
    }
    fn header(&self) -> Self::Header;
    fn rows(&self) -> impl Iterator<Item = (u64, &Self::Row)>;
    fn restore(header: Self::Header, rows: Vec<Self::Row>) -> Result<Self>;
    fn revision(&self) -> Option<&std::sync::Mutex<u64>> {
        None
    }
}

fn open<T: Collection>(dir: &Path, file: &str) -> Result<(T, u64)> {
    let manifest: Manifest = unpack(&read(&dir.join(file))?)?;
    let mut header = manifest.header;
    for hash in manifest.header_pages {
        let part = read(&block_path(dir, &hash))?;
        if Sha256::digest(&part)[..] != hash || header.len() + part.len() > MAX {
            return Err("Invalid membership block".into());
        }
        header.extend_from_slice(&part);
    }
    let mut rows = Vec::new();
    for hash in manifest.blocks {
        let bytes = read(&block_path(dir, &hash))?;
        if Sha256::digest(&bytes)[..] != hash {
            return Err("Wrong block in manifest".into());
        }
        let mut rest = &bytes[..];
        while !rest.is_empty() {
            let (row, next) = postcard::take_from_bytes(rest).map_err(err)?;
            if next.len() >= rest.len() {
                return Err("Empty record".into());
            }
            rows.push(row);
            rest = next;
        }
    }
    Ok((T::restore(unpack(&header)?, rows)?, manifest.generation))
}
// Even when both manifests disappear, a completed collection must never
// be treated as a first import of a potentially years-old JSON file.
fn initialized(dir: &Path) -> Result<bool> {
    Ok(dir.join("initialized").try_exists().map_err(err)?
        || dir.join("recovery/current").try_exists().map_err(err)?)
}

/// Verify each manifest independently, without implicit recovery or migration.
pub(crate) fn verify<T: Collection>(legacy: &Path) -> Result<usize> {
    let dir = legacy.with_extension("store");
    if !dir.try_exists().map_err(err)? && !legacy.try_exists().map_err(err)? {
        return Ok(0);
    }
    let _guard = lock(&dir)?;
    let mut verified = 0;
    for file in ["current", "previous"] {
        if dir.join(file).try_exists().map_err(err)? {
            open::<T>(&dir, file).map_err(|e| format!("{} ({file}): {e}", dir.display()))?;
            verified += 1;
        } else if file == "current"
            && (initialized(&dir)?
                || dir.join("previous").try_exists().map_err(err)?
                || legacy.try_exists().map_err(err)?)
        {
            return Err(format!("Missing current generation for {}", dir.display()));
        }
    }
    Ok(verified)
}
pub fn load<T: Collection>(legacy: &Path) -> Result<Option<T>> {
    load_from(legacy, legacy)
}
pub fn load_from<T: Collection>(destination: &Path, legacy: &Path) -> Result<Option<T>> {
    let dir = destination.with_extension("store");
    let _guard = lock(&dir)?;
    let (value, generation) = if dir.join("current").try_exists().map_err(err)?
        || dir.join("previous").try_exists().map_err(err)?
    {
        open::<T>(&dir, "current").or_else(|first| {
            log::error!("{}: {first}. Trying previous generation", dir.display());
            open(&dir, "previous").map_err(|e| format!("{first}. Recovery failed: {e}"))
        })?
    } else {
        if initialized(&dir)? {
            return Err(format!(
                "Missing collection manifests in {}. Recover from a verified snapshot.",
                dir.display()
            ));
        }
        if !legacy.try_exists().map_err(err)? {
            return Ok(None);
        }
        let file = File::open(legacy).map_err(err)?;
        let needed = file.metadata().map_err(err)?.len().saturating_add(4096);
        if fs2::available_space(&dir).is_ok_and(|free| free < needed) {
            return Err(format!(
                "Insufficient free space for migration. Allow {needed} bytes"
            ));
        }
        let old = T::read_legacy(file)?;
        commit(&dir, &old)?;
        drop(old);
        open::<T>(&dir, "current")?
    };
    if let Some(r) = value.revision() {
        *r.lock().map_err(err)? = generation
    }
    Ok(Some(value))
}
/// Read-modify-write a single entry against the latest committed map. Never
/// let a recovering reader overwrite the damaged generation automatically.
pub(crate) fn update_map<T: Serialize + DeserializeOwned + Default>(
    legacy: &Path,
    id: u64,
    edit: impl FnOnce(&mut T),
    empty: impl FnOnce(&T) -> bool,
) -> Result<T> {
    let dir = legacy.with_extension("store");
    let _guard = lock(&dir)?;
    let mut map = if dir.join("current").try_exists().map_err(err)? {
        open::<HashMap<u64, T>>(&dir, "current")?.0
    } else if initialized(&dir)? || dir.join("previous").try_exists().map_err(err)? {
        return Err("Current manifest missing. Recover the previous generation first".into());
    } else if legacy.try_exists().map_err(err)? {
        HashMap::<u64, T>::read_legacy(File::open(legacy).map_err(err)?)?
    } else {
        HashMap::new()
    };
    let item = map.entry(id).or_default();
    edit(item);
    if empty(item) {
        map.remove(&id);
    }
    commit(&dir, &map)?;
    Ok(map.remove(&id).unwrap_or_default())
}

pub fn save<T: Collection>(legacy: &Path, value: &T) -> Result<()> {
    let dir = legacy.with_extension("store");
    let result = lock(&dir).and_then(|_guard| {
        if !dir.join("current").try_exists().map_err(err)?
            && (initialized(&dir)?
                || legacy.try_exists().map_err(err)?
                || dir.join("previous").try_exists().map_err(err)?)
        {
            return Err("Cannot replace an unreadable or unmigrated collection".into());
        }
        commit(&dir, value)
    });
    if let Err(e) = &result {
        log::error!("Cannot save {}: {e}", dir.display())
    }
    result
}

fn commit<T: Collection>(dir: &Path, value: &T) -> Result<()> {
    let current = dir.join("current");
    let previous = dir.join("previous");
    let old = if current.try_exists().map_err(err)? {
        Some(read(&current)?)
    } else {
        None
    };
    let prior: Manifest = old.as_deref().map(unpack).transpose()?.unwrap_or_default();
    let mut revision = value
        .revision()
        .map(|r| r.lock().map_err(err))
        .transpose()?;
    if revision
        .as_deref()
        .is_some_and(|&r| r != u64::MAX && r != prior.generation)
    {
        return Err("Collection changed on disk. Reload before saving".into());
    }
    // Detached replacements lack a checked read revision. Never let a
    // damaged collection become an unintentional empty replacement.
    if prior.generation != 0 && revision.as_deref().map_or(true, |r| *r == u64::MAX) {
        open::<T>(dir, "current")?;
    }
    let known: HashSet<_> = prior
        .blocks
        .iter()
        .chain(&prior.header_pages)
        .copied()
        .collect();
    let header = postcard::to_stdvec(&value.header()).map_err(err)?;
    if header.len() > MAX {
        return Err("Membership index exceeds its size limit".into());
    }
    let mut next = Manifest {
        generation: prior
            .generation
            .checked_add(1)
            .ok_or("Generation overflow")?,
        header: if header.len() <= 8192 {
            header.clone()
        } else {
            Vec::new()
        },
        header_pages: Vec::new(),
        blocks: vec![],
    };
    // Keep ordering and cursor changes out of artwork metadata. A typical
    // append changes just the last membership page and the manifest.
    if header.len() > 8192 {
        for bytes in header.chunks(8192) {
            let hash: Hash = Sha256::digest(bytes).into();
            let path = block_path(dir, &hash);
            if !known.contains(&hash) || !path.is_file() {
                publish(&path, bytes)?
            }
            next.header_pages.push(hash)
        }
    }
    let mut flush = |raw: &mut Vec<u8>| -> Result<()> {
        if raw.is_empty() {
            return Ok(());
        }
        let hash: Hash = Sha256::digest(&raw[..]).into();
        let path = block_path(dir, &hash);
        if !known.contains(&hash) || !path.try_exists().map_err(err)? {
            // An interrupted migration may already have verified this block.
            if !path.is_file() || read(&path).as_deref() != Ok(&raw[..]) {
                publish(&path, raw)?;
            }
        }
        next.blocks.push(hash);
        raw.clear();
        Ok(())
    };
    // Content-defined boundaries keep inserts and removals local even for ordered queues.
    let mut raw = Vec::new();
    for (id, row) in value.rows() {
        let bytes = postcard::to_stdvec(row).map_err(err)?;
        if raw.len() + bytes.len() > 1024 * 1024 {
            flush(&mut raw)?
        }
        raw.extend(bytes);
        if id.wrapping_mul(0x9e3779b97f4a7c15) >> 57 == 0 {
            flush(&mut raw)?
        }
    }
    flush(&mut raw)?;
    if prior.generation != 0
        && prior.header == next.header
        && prior.header_pages == next.header_pages
        && prior.blocks == next.blocks
    {
        if let Some(r) = revision.as_deref_mut() {
            *r = prior.generation;
        }
        return Ok(());
    }
    let obsolete = read(&previous)
        .ok()
        .and_then(|b| unpack::<Manifest>(&b).ok());
    if let Some(bytes) = old {
        publish(&previous, &bytes)?
    }
    let bytes = postcard::to_stdvec(&next).map_err(err)?;
    if prior.generation == 0 {
        // Decode and validate the initial collection before making it visible.
        let staged = dir.join("candidate");
        publish(&staged, &bytes)?;
        let (verified, _) = open::<T>(dir, "candidate")?;
        if !value
            .rows()
            .map(|(id, _)| id)
            .eq(verified.rows().map(|(id, _)| id))
        {
            return Err("Migrated identifier sequence differs from source".into());
        }
        if postcard::to_stdvec(&verified.header()).map_err(err)? != header {
            return Err("Migrated header differs from source".into());
        }
        drop(verified);
        publish(&current, &bytes)?;
        if let Err(error) = write_atomic(&dir.join("initialized"), MAGIC) {
            log::warn!("Cannot mark collection as initialized: {error}");
        }
        let _ = fs::remove_file(staged);
    } else {
        publish(&current, &bytes)?;
    }
    if let Some(r) = revision.as_deref_mut() {
        *r = next.generation
    }
    if let Some(old) = obsolete {
        let live: HashSet<_> = next
            .blocks
            .into_iter()
            .chain(prior.blocks)
            .chain(next.header_pages)
            .chain(prior.header_pages)
            .collect();
        for hash in old.blocks.into_iter().chain(old.header_pages) {
            if !live.contains(&hash) {
                let _ = fs::remove_file(block_path(dir, &hash));
            }
        }
    }
    Ok(())
}

/// Explicit recovery only. Preserve the rejected manifest for analysis.
/// A verified generation is never replaced by an older one during cleanup.
pub(crate) fn maintain<T: Collection>(path: &Path, repair: bool) -> Result<u64> {
    let dir = path.with_extension("store");
    if !dir.is_dir() {
        return Ok(0);
    }
    let _guard = lock(&dir)?;
    let current = dir.join("current");
    let previous = dir.join("previous");
    let rescue = dir.join("recovery");
    let snapshot = rescue.join("current");
    if !current.is_file() && !previous.is_file() && !snapshot.is_file() {
        return Ok(0);
    }
    // Repair blocks shared by generations before attempting a rollback.
    if repair && rescue.is_dir() {
        for manifest in [&current, &previous, &snapshot] {
            let Ok(m) = read(manifest).and_then(|b| unpack::<Manifest>(&b)) else {
                continue;
            };
            for hash in m.blocks.iter().chain(&m.header_pages) {
                let dst = block_path(&dir, hash);
                if read(&dst).is_ok_and(|b| Sha256::digest(&b)[..] == *hash) {
                    continue;
                }
                if let Ok(raw) = read(&block_path(&rescue, hash)) {
                    if Sha256::digest(&raw)[..] == *hash {
                        publish(&dst, &raw)?
                    }
                }
            }
        }
    }
    let valid = open::<T>(&dir, "current").is_ok();
    let old = previous.is_file() && open::<T>(&dir, "previous").is_ok();
    if !valid || (previous.is_file() && !old) {
        if !repair {
            return Err(format!(
                "Damaged generation in {}. Use recovery first",
                dir.display()
            ));
        }
        let source = if valid {
            &current
        } else if old {
            &previous
        } else if open::<T>(&rescue, "current").is_ok() {
            &snapshot
        } else {
            return Err(format!(
                "No intact generation in {}. Originals and blocks retained",
                dir.display()
            ));
        };
        let bytes = read(source)?;
        for (to, intact) in [(&current, valid), (&previous, old)] {
            if intact {
                continue;
            }
            if to.try_exists().map_err(err)? {
                let rejected = fs::read(to).map_err(err)?;
                let backup = dir.join(format!(
                    "rejected-{:02x?}",
                    &Sha256::digest(&rejected)[..12]
                ));
                super::write_atomic_private(&backup, &rejected).map_err(err)?;
            }
            publish(to, &bytes)?;
        }
        open::<T>(&dir, "current")?;
        return Ok(0);
    }
    if repair {
        return Ok(0);
    }
    let mut live = HashSet::new();
    for name in ["current", "previous", "candidate"] {
        let manifest = dir.join(name);
        if manifest.exists() {
            let m: Manifest = unpack(&read(&manifest)?)?;
            live.extend(
                m.blocks
                    .iter()
                    .chain(&m.header_pages)
                    .map(|hash| block_path(&dir, hash)),
            );
        }
    }
    fs::create_dir_all(&rescue).map_err(err)?;
    for path in &live {
        let file = rescue.join(path.file_name().ok_or("Missing block filename")?);
        let raw = read(path)?;
        if read(&file).as_deref() != Ok(raw.as_slice()) {
            publish(&file, &raw)?;
        }
    }
    // Publish only after every independently stored block has been verified.
    let bytes = read(&current)?;
    if read(&snapshot).as_deref() != Ok(bytes.as_slice()) {
        publish(&snapshot, &bytes)?;
    }
    open::<T>(&rescue, "current")?;
    let mut reclaimed = 0;
    for entry in fs::read_dir(&dir).map_err(err)? {
        let entry = entry.map_err(err)?;
        let path = entry.path();
        if live.contains(&path)
            || !entry.file_type().map_err(err)?.is_file()
            || path.extension().map_or(true, |x| x != "zst")
        {
            continue;
        }
        let Ok(bytes) = read(&path) else { continue };
        if block_path(&dir, &Sha256::digest(bytes).into()) != path {
            continue;
        }
        let size = entry.metadata().map_err(err)?.len();
        fs::remove_file(path).map_err(err)?;
        reclaimed += size;
    }
    for entry in fs::read_dir(&rescue).map_err(err)? {
        let entry = entry.map_err(err)?;
        let path = entry.path();
        if live.contains(&dir.join(entry.file_name())) || !entry.file_type().map_err(err)?.is_file()
        {
            continue;
        }
        let Ok(bytes) = read(&path) else { continue };
        if block_path(&rescue, &Sha256::digest(bytes).into()) != path {
            continue;
        }
        let size = entry.metadata().map_err(err)?.len();
        fs::remove_file(path).map_err(err)?;
        reclaimed += size;
    }
    Ok(reclaimed)
}

impl<T: Serialize + DeserializeOwned> Collection for HashMap<u64, T> {
    type Row = T;
    type Header = Vec<u64>;
    fn header(&self) -> Vec<u64> {
        let mut ids: Vec<_> = self.keys().copied().collect();
        ids.sort_unstable();
        ids
    }
    fn rows(&self) -> impl Iterator<Item = (u64, &T)> {
        self.header().into_iter().map(|id| (id, &self[&id]))
    }
    fn restore(ids: Vec<u64>, rows: Vec<T>) -> Result<Self> {
        if ids.len() != rows.len() {
            return Err("Invalid map length".into());
        }
        Ok(ids.into_iter().zip(rows).collect())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        io::library::{BookmarkLibrary, DownloadQueue},
        media::{bilibili_key, twitter_key},
        test_util::mock_illust,
    };
    #[test]
    fn legacy_order_namespaces_cursors_and_failed_queue_survive_migration() {
        let root = tempfile::tempdir().unwrap();
        let file = root.path().join("bookmarks.json");
        let mut library = BookmarkLibrary::default();
        let ids = [twitter_key(9), bilibili_key(9), 9];
        library.merge(ids.map(mock_illust).to_vec());
        library.cursor = Some("next".into());
        library.twitter_cursor = Some("more".into());
        library.illusts[1].provider_data = Some(pixivj_rs::model::ProviderData {
            comment_oid: Some("123".into()),
        });
        let legacy = serde_json::to_vec(&library).unwrap();
        fs::write(&file, &legacy).unwrap();
        let dir = file.with_extension("store");
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join("interrupted.zst"), b"partial").unwrap();
        for _ in 0..2 {
            let migrated = BookmarkLibrary::try_load(&file).unwrap();
            assert_eq!(serde_json::to_vec(&migrated).unwrap(), legacy);
            for id in ids {
                assert!(migrated.contains(id))
            }
        }
        assert_eq!(fs::read(&file).unwrap(), legacy);
        let queue = root.path().join("queue.json");
        fs::write(
            &queue,
            format!(
                r#"{{"remaining":[{},9],"failed":[{}],"total":3}}"#,
                ids[1], ids[0]
            ),
        )
        .unwrap();
        let queue = DownloadQueue::load(&queue).unwrap();
        assert_eq!(queue.remaining, [ids[1], 9]);
        assert_eq!(queue.failed, [ids[0]]);
    }

    #[test]
    fn corruption_recovers_prior_generation_and_rejects_stale_edits() {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("bookmarks.json");
        let mut a = BookmarkLibrary::try_load(&path).unwrap();
        a.merge(vec![mock_illust(1)]);
        a.save_atomic(&path).unwrap();
        let mut stale = BookmarkLibrary::try_load(&path).unwrap();
        a.merge(vec![mock_illust(2)]);
        a.save_atomic(&path).unwrap();
        stale.remove(1);
        assert!(stale.save_atomic(&path).is_err());
        assert!(BookmarkLibrary::try_load(&path).unwrap().contains(2));
        let dir = path.with_extension("store");
        let current = dir.join("current");
        let manifest: Manifest = unpack(&read(&current).unwrap()).unwrap();
        fs::write(block_path(&dir, &manifest.blocks[0]), b"partial").unwrap();
        assert!(verify::<BookmarkLibrary>(&path).is_err());
        let recovered = BookmarkLibrary::try_load(&path).unwrap();
        assert!(recovered.contains(1));
        assert!(!recovered.contains(2));
        assert!(recovered.save_atomic(&path).is_err());
        fs::write(&current, b"broken").unwrap();
        assert!(BookmarkLibrary::try_load(&path).unwrap().contains(1));
        fs::write(dir.join("previous"), b"broken").unwrap();
        assert!(BookmarkLibrary::try_load(&path).is_err());
        assert!(BookmarkLibrary::load(&path).save_atomic(&path).is_err());
        assert_eq!(fs::read(&current).unwrap(), b"broken");
    }

    #[test]
    fn serialized_map_edits_preserve_other_writers_and_detect_corruption() {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("map.json");
        std::thread::scope(|scope| {
            for id in 1..=8 {
                let path = &path;
                scope.spawn(move || {
                    update_map(path, id, |v: &mut u64| *v = id * 2, |_| false).unwrap()
                });
            }
        });
        let map: HashMap<u64, u64> = load(&path).unwrap().unwrap();
        assert_eq!(map.len(), 8);
        assert_eq!(verify::<HashMap<u64, u64>>(&path).unwrap(), 2);
        let current = path.with_extension("store").join("current");
        fs::write(&current, b"damaged").unwrap();
        assert!(update_map(&path, 8, |v: &mut u64| *v = 0, |_| true).is_err());
        assert_eq!(fs::read(current).unwrap(), b"damaged");
    }

    #[test]
    fn independent_snapshot_recovers_two_lost_manifests() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("library.json");
        let mut a = BookmarkLibrary::try_load(&path).unwrap();
        for id in [14, 28] {
            a.merge(vec![mock_illust(id)]);
            a.save_atomic(&path).unwrap();
        }
        maintain::<BookmarkLibrary>(&path, false).unwrap();
        let dir = path.with_extension("store");
        fs::write(dir.join("current"), b"torn").unwrap();
        fs::write(dir.join("previous"), b"damaged").unwrap();
        assert!(BookmarkLibrary::try_load(&path).is_err());
        maintain::<BookmarkLibrary>(&path, true).unwrap();
        let restored = BookmarkLibrary::try_load(&path).unwrap();
        assert_eq!(restored.illusts.len(), 2);
        assert_eq!(verify::<BookmarkLibrary>(&path).unwrap(), 2);
    }

    #[test]
    fn lost_manifests_do_not_reimport_a_stale_backup() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("bookmarks.json");
        fs::write(&path, b"[]").unwrap();
        let mut library = BookmarkLibrary::try_load(&path).unwrap();
        library.merge(vec![mock_illust(77)]);
        library.save_atomic(&path).unwrap();
        maintain::<BookmarkLibrary>(&path, false).unwrap();
        let dir = path.with_extension("store");
        for name in ["current", "previous"] {
            fs::remove_file(dir.join(name)).unwrap();
        }
        assert!(BookmarkLibrary::try_load(&path).is_err());
        assert!(verify::<BookmarkLibrary>(&path).is_err());
        assert!(BookmarkLibrary::default().save_atomic(&path).is_err());
        maintain::<BookmarkLibrary>(&path, true).unwrap();
        assert!(BookmarkLibrary::try_load(&path).unwrap().contains(77));
    }

    #[test]
    fn failed_manifest_publish_preserves_previous_commit() {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("bookmarks.json");
        let mut a = BookmarkLibrary::try_load(&path).unwrap();
        a.merge(vec![mock_illust(1)]);
        a.save_atomic(&path).unwrap();
        a.merge(vec![mock_illust(2)]);
        FAIL_PUBLISH.with(|v| v.set(true));
        assert!(a.save_atomic(&path).is_err());
        assert_eq!(BookmarkLibrary::try_load(&path).unwrap().illusts.len(), 1);
        a.save_atomic(&path).unwrap();
        assert_eq!(BookmarkLibrary::try_load(&path).unwrap().illusts.len(), 2);
    }

    #[test]
    fn shared_blocks_can_be_repaired_and_stale_clones_cannot_replace_newer_order() {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("bookmarks.json");
        let mut a = BookmarkLibrary::try_load(&path).unwrap();
        a.merge((1..=4000).map(mock_illust).collect());
        a.save_atomic(&path).unwrap();
        let stale = a.clone();
        a.illusts.reverse();
        a.save_atomic(&path).unwrap();
        assert!(stale.save_atomic(&path).is_err());
        maintain::<BookmarkLibrary>(&path, false).unwrap();
        let dir = path.with_extension("store");
        let m: Manifest = unpack(&read(&dir.join("current")).unwrap()).unwrap();
        let old: Manifest = unpack(&read(&dir.join("previous")).unwrap()).unwrap();
        assert_eq!(m.blocks, old.blocks);
        fs::write(block_path(&dir, &m.blocks[0]), b"broken").unwrap();
        assert!(BookmarkLibrary::try_load(&path).is_err());
        maintain::<BookmarkLibrary>(&path, true).unwrap();
        assert_eq!(verify::<BookmarkLibrary>(&path).unwrap(), 2);
        assert_eq!(
            BookmarkLibrary::try_load(&path).unwrap().illusts[0].id,
            4000
        );
    }

    #[test]
    fn recovery_keeps_rejected_manifest_and_restores_a_writable_generation() {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("queue.json");
        let mut q = DownloadQueue::open(&path).unwrap();
        q.enqueue(1);
        q.save_atomic(&path).unwrap();
        q.enqueue(2);
        q.save_atomic(&path).unwrap();
        let dir = path.with_extension("store");
        fs::write(dir.join("current"), b"failed").unwrap();
        maintain::<DownloadQueue>(&path, true).unwrap();
        let mut restored = DownloadQueue::open(&path).unwrap();
        assert_eq!(restored.remaining, [1]);
        restored.enqueue(3);
        restored.save_atomic(&path).unwrap();
        assert!(fs::read_dir(dir)
            .unwrap()
            .flatten()
            .any(|f| f.file_name().to_string_lossy().starts_with("rejected-")));
    }
}
