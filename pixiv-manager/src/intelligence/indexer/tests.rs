use super::*;
use crate::media::{bilibili_key, twitter_key};
use std::path::PathBuf;

fn image(gallery: &Path, relative: &str, width: u32) -> PathBuf {
    let path = gallery.join(relative);
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    image::RgbImage::new(width, 3).save(&path).unwrap();
    path
}

fn metadata_only() -> Options {
    Options {
        tagging: false,
        vision: None,
        ..Options::default()
    }
}

#[test]
fn discovery_preserves_sparse_pages_legacy_paths_and_provider_namespaces() {
    let tmp = tempfile::tempdir().unwrap();
    let paths = AppPaths::rooted(tmp.path().join("data"));
    let gallery = tmp.path().join("gallery");
    let legacy = image(&gallery, "90_old/90.png", 1);
    image(&gallery, "1/1.png", 2);
    image(&gallery, "1/0.png", 3);
    image(&gallery, "1/1_p8.png", 4);
    image(&gallery, "tw_1/0.png", 5);
    image(&gallery, "bl_1/0.png", 6);
    image(&gallery, "1other/4.png", 7);
    image(&gallery, "1/preview.png", 8);
    fs::write(gallery.join("1/3.png"), b"incomplete").unwrap();
    let index = run(
        &paths,
        &gallery,
        &metadata_only(),
        false,
        &AtomicBool::new(false),
        |_| {},
    )
    .unwrap();
    assert_eq!(
        index
            .pages
            .iter()
            .map(|p| (p.key.id, p.key.page, p.width))
            .collect::<Vec<_>>(),
        [
            (1, 0, 3),
            (1, 1, 2),
            (1, 8, 4),
            (90, 0, 1),
            (bilibili_key(1), 0, 6),
            (twitter_key(1), 0, 5),
        ]
    );
    assert!(legacy.is_file());
}

#[test]
fn cancelled_job_checkpoints_then_resumes_and_prunes_obsolete_downloads() {
    let tmp = tempfile::tempdir().unwrap();
    let paths = AppPaths::rooted(tmp.path().join("data"));
    let gallery = tmp.path().join("gallery");
    let first = image(&gallery, "91/0.png", 1);
    let second = image(&gallery, "91/2.png", 2);
    let opts = metadata_only();
    let cancel = AtomicBool::new(false);
    let result = run(&paths, &gallery, &opts, false, &cancel, |p| {
        if p.done == 1 && p.total == 2 {
            cancel.store(true, Ordering::Relaxed);
        }
    });
    assert!(result.unwrap_err().contains("cancelled"));
    assert_eq!(load(&paths, &gallery, &opts).unwrap().pages.len(), 1);
    cancel.store(false, Ordering::Relaxed);
    let resumed = run(&paths, &gallery, &opts, false, &cancel, |_| {}).unwrap();
    assert_eq!(
        resumed.pages.iter().map(|p| p.width).collect::<Vec<_>>(),
        [1, 2]
    );
    fs::remove_file(second).unwrap();
    image(&gallery, "91/0.png", 87);
    // Guarantee a different stamp even on coarse timestamp filesystems.
    fs::File::options()
        .write(true)
        .open(first)
        .unwrap()
        .set_modified(std::time::UNIX_EPOCH + std::time::Duration::from_secs(2_000_000_000))
        .unwrap();
    assert!(load(&paths, &gallery, &opts).unwrap().pages.is_empty());
    let updated = run(&paths, &gallery, &opts, false, &cancel, |_| {}).unwrap();
    assert_eq!(
        updated.pages.iter().map(|p| p.width).collect::<Vec<_>>(),
        [87]
    );
}

#[test]
fn edits_survive_removal_and_rebuild_without_crossing_gallery_roots() {
    let tmp = tempfile::tempdir().unwrap();
    let paths = AppPaths::rooted(tmp.path().join("data"));
    let gallery = tmp.path().join("gallery");
    let other = tmp.path().join("other");
    let file = image(&gallery, "tw_50/2.png", 2);
    image(&other, "tw_50/2.png", 3);
    let key = PageKey {
        id: twitter_key(50),
        page: 2,
    };
    let mut edits = Edits::default();
    edits.add.insert("test_character".into(), true);
    edits.remove.push("hat".into());
    edits.references.push("test_character".into());
    edit(&paths, &gallery, key, &edits).unwrap();
    let cancel = AtomicBool::new(false);
    let opts = metadata_only();
    assert!(run(&paths, &other, &opts, false, &cancel, |_| {})
        .unwrap()
        .edits
        .is_empty());
    fs::remove_file(file).unwrap();
    let empty = run(&paths, &gallery, &opts, true, &cancel, |_| {}).unwrap();
    assert!(empty.pages.is_empty());
    assert_eq!(empty.edits[&key].references, ["test_character"]);
    image(&gallery, "tw_50/2.png", 4);
    let restored = run(&paths, &gallery, &opts, true, &cancel, |_| {}).unwrap();
    assert_eq!(restored.edits[&key].remove, ["hat"]);
    assert!(restored.edits[&key].add["test_character"]);
    assert!(restored.pages[0].tags.is_empty());
    assert_eq!(restored.vocabulary, ["test_character"]);
    edit(&paths, &gallery, key, &Edits::default()).unwrap();
    assert!(load(&paths, &gallery, &opts).unwrap().edits.is_empty());
}

#[test]
fn compatible_predictions_and_keywords_are_available_without_installed_models() {
    let tmp = tempfile::tempdir().unwrap();
    let paths = AppPaths::rooted(tmp.path().join("data"));
    let gallery = tmp.path().join("gallery");
    image(&gallery, "8/0.png", 2);
    let opts = Options {
        keywords: true,
        ensemble: true,
        characters: true,
        ..Options::default()
    };
    let store = Store::open(&paths, &gallery).unwrap().unwrap();
    fs::create_dir_all(&store.cache).unwrap();
    let key = PageKey { id: 8, page: 0 };
    let batches = discovery::scan(&store.gallery, None).unwrap();
    let (bucket, source) = batches
        .iter()
        .enumerate()
        .find_map(|(i, b)| Some((i, b.sources.get(&key)?)))
        .unwrap();
    let generations = Generations::default();
    let mut shard = Shard::default();
    shard.invalidate(&generations);
    let mut record = Record::new(source.stamp, (2, 3));
    let tag = |name: &str, score| Tag {
        name: name.to_owned(),
        score,
        character: false,
    };
    record.haruka = Some(vec![tag("hat", 0.8), tag("skirt", 0.01)]);
    record.pixai = Some(vec![tag("hat", 0.6)]);
    record.merged = Some(vec![tag("hat", 0.7)]);
    record.base = vec![1.0, 0.0];
    record.large = vec![0.0, 1.0];
    record.identity = vec![0.5];
    shard.records.insert(key, record);
    let file = store.cache.join(format!("pages-{bucket:02x}.bin"));
    storage::save(&file, &shard).unwrap();
    let mut words = Keywords {
        version: generations.version(Pack::E5),
        ..Keywords::default()
    };
    words.vectors.insert("hat".into(), vec![1.0]);
    storage::save(&store.cache.join("keywords.bin"), &words).unwrap();
    let cancel = AtomicBool::new(false);
    let index = run(&paths, &gallery, &opts, false, &cancel, |_| {}).unwrap();
    assert_eq!(index.pages[0].tags[0].score, 0.7);
    assert_eq!(index.pages[0].embedding, [1.0, 0.0]);
    assert_eq!(index.pages[0].identity, [0.5]);
    assert_eq!(index.keyword_vectors, [("hat".to_string(), vec![1.0])]);
    let raw = Options {
        ensemble: false,
        vision: Some(Pack::Large),
        ..opts.clone()
    };
    let index = load(&paths, &gallery, &raw).unwrap();
    assert_eq!(index.pages[0].tags.len(), 1);
    assert_eq!(index.pages[0].tags[0].score, 0.8);
    assert_eq!(index.pages[0].embedding, [0.0, 1.0]);

    // A rebuild interrupted before the first Base prediction hides the stale
    // vector but preserves tags, keywords, identity and the other encoder.
    let base = Options {
        vision: Some(Pack::Base),
        ..metadata_only()
    };
    let result = run(&paths, &gallery, &base, true, &cancel, |_| {
        cancel.store(true, Ordering::Relaxed)
    });
    assert!(result.unwrap_err().contains("cancelled"));
    let partial = load(&paths, &gallery, &opts).unwrap();
    assert!(partial.pages[0].embedding.is_empty());
    assert_eq!(partial.pages[0].tags[0].score, 0.7);
    assert_eq!(partial.keyword_vectors, index.keyword_vectors);
    assert_eq!(partial.pages[0].identity, [0.5]);
    assert_eq!(
        load(&paths, &gallery, &raw).unwrap().pages[0].embedding,
        [0.0, 1.0]
    );
    // Simulate a completed Base checkpoint before cancellation. Repeating
    // Rebuild must keep this generation rather than require inference again.
    let pending = storage::read(&store.cache.join("generations.bin"), false).unwrap();
    shard.invalidate(&pending);
    shard.records.get_mut(&key).unwrap().base = vec![0.6, 0.8];
    storage::save(&file, &shard).unwrap();
    cancel.store(false, Ordering::Relaxed);
    let resumed = run(&paths, &gallery, &base, true, &cancel, |_| {}).unwrap();
    assert_eq!(resumed.pages[0].embedding, [0.6, 0.8]);
}
