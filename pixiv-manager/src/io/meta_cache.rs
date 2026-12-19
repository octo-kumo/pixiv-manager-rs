//! Bounded, independent detail and comment buckets. Import legacy entries on demand.
use super::blocks;
use pixivj_rs::model::{Comment, Illustration};
use serde::{de::DeserializeOwned, Serialize};
use std::{collections::BTreeMap, path::PathBuf};

fn meta_dir() -> PathBuf {
    super::paths::AppPaths::discover().meta_dir()
}
fn shard(id: u64, suffix: &str) -> PathBuf {
    let bucket = id.wrapping_mul(0x9e3779b97f4a7c15) >> 54;
    meta_dir().join(format!("{bucket:03x}{suffix}.zst"))
}
fn records(id: u64, suffix: &str) -> Result<BTreeMap<u64, Vec<u8>>, String> {
    match std::fs::read(shard(id, suffix)) {
        Ok(bytes) => blocks::unpack(&blocks::decode(&bytes)?),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Default::default()),
        Err(e) => Err(e.to_string()),
    }
}
fn store(id: u64, suffix: &str, value: &impl Serialize) -> Result<(), String> {
    let _guard = blocks::lock(&meta_dir())?;
    let mut entries = records(id, suffix)?;
    let bytes = postcard::to_stdvec(value).map_err(|e| e.to_string())?;
    if entries.get(&id) == Some(&bytes) {
        return Ok(());
    }
    entries.insert(id, bytes);
    let raw = postcard::to_stdvec(&entries).map_err(|e| e.to_string())?;
    super::write_atomic(&shard(id, suffix), &blocks::encode(&raw)?).map_err(|e| e.to_string())
}
fn load<T: DeserializeOwned + Serialize>(id: u64, suffix: &str) -> Option<T> {
    if let Some(bytes) = records(id, suffix).unwrap_or_default().get(&id) {
        return blocks::unpack(bytes).ok();
    }
    let path = meta_dir().join(format!("{id}{suffix}.json"));
    let value = serde_json::from_slice(&std::fs::read(path).ok()?).ok()?;
    let _ = store(id, suffix, &value);
    Some(value)
}
pub fn load_detail(id: u64) -> Option<Illustration> {
    load::<Illustration>(id, "").filter(|i| i.id == id)
}
pub fn save_detail(id: u64, illust: &Illustration) {
    if let Err(e) = store(id, "", illust) {
        log::warn!("Cannot cache detail: {e}")
    }
}
pub fn load_comments(id: u64) -> Option<Vec<Comment>> {
    load(id, "_comments")
}
pub fn save_comments(id: u64, comments: &[Comment]) {
    if let Err(e) = store(id, "_comments", &comments) {
        log::warn!("Cannot cache comments: {e}")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use pixivj_rs::model::{Author, Illustration};

    fn illust(id: u64) -> Illustration {
        Illustration {
            id,
            title: Some(format!("t{id}")),
            user: Some(Author {
                id: 1,
                name: "a".into(),
                account: None,
                profile_image_urls: None,
                comment: None,
                is_followed: None,
            }),
            tags: vec![],
            tools: vec![],
            create_date: None,
            page_count: Some(2),
            ..Illustration::default_local()
        }
    }

    #[test]
    fn detail_roundtrip_and_corruption_tolerance() {
        crate::test_util::set_test_config_dir();

        assert!(load_detail(7).is_none(), "missing → miss");
        save_detail(7, &illust(7));
        assert_eq!(load_detail(7).unwrap().id, 7);
        assert_eq!(load_detail(7).unwrap().page_count, Some(2));

        // Corrupt the file → treated as a miss (never a panic).
        let path = shard(7, "");
        std::fs::write(&path, b"not json").unwrap();
        assert!(load_detail(7).is_none());
        assert!(store(7, "", &illust(7)).is_err());
        assert_eq!(std::fs::read(path).unwrap(), b"not json");
    }

    #[test]
    fn comments_roundtrip() {
        crate::test_util::set_test_config_dir();

        let comments = vec![Comment {
            id: 1,
            comment: "hi".into(),
            date: None,
            has_replies: None,
            user: None,
            stamp: None,
        }];
        save_comments(3, &comments);
        let loaded = load_comments(3).unwrap();
        assert_eq!(loaded.len(), 1);
        assert_eq!(loaded[0].comment, "hi");
    }
}
