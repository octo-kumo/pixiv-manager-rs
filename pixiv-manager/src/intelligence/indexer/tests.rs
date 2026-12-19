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
        tagging: true,
        vision: Some(Pack::Base),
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

    shard.records.get_mut(&key).unwrap().compact = vec![0.8, 0.6];
    shard.checkpoint(&file).unwrap();
    let compact = load(&paths, &gallery, &Options::default()).unwrap();
    assert_eq!(compact.vision, Some(Pack::Compact));
    assert_eq!(compact.pages[0].embedding, [0.8, 0.6]);
    assert!(compact.pages[0].tags.is_empty());
    assert_eq!(
        load(&paths, &gallery, &opts).unwrap().pages[0].embedding,
        [1., 0.]
    );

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

#[test]
fn preview_reuse_does_not_change_dimensions_or_original() {
    let tmp = tempfile::tempdir().unwrap();
    let gallery = tmp.path().join("art");
    let path = image(&gallery, "5/0.png", 1100);
    let original = fs::read(&path).unwrap();
    let paths = AppPaths::rooted(tmp.path().join("data"));
    let batches = discovery::scan(&gallery, None).unwrap();
    let source = batches
        .iter()
        .find_map(|batch| batch.sources.values().next())
        .unwrap();
    let cache = std::sync::OnceLock::new();
    for quality in [Quality::Fast, Quality::Balanced, Quality::Original] {
        let (dims, result) = read_image(source, Some(Pack::Base), quality, &paths, &cache).unwrap();
        assert_eq!(dims, (1100, 3));
        assert_eq!(result.unwrap().1, quality);
    }
    drop(cache);
    let cache = crate::image::segments::Previews::open(paths.preview_dir());
    let preview = packed_preview(&cache, &path, true).unwrap();
    assert_eq!(image::load_from_memory(&preview).unwrap().width(), 1024);
    let inventory = || {
        let mut files = fs::read_dir(paths.preview_dir())
            .unwrap()
            .map(|f| {
                let f = f.unwrap();
                (f.path(), f.metadata().unwrap().modified().unwrap())
            })
            .collect::<Vec<_>>();
        files.sort();
        files
    };
    let before = inventory();
    let cold = std::sync::OnceLock::new();
    read_image(source, Some(Pack::Base), Quality::Balanced, &paths, &cold).unwrap();
    drop(cold);
    assert_eq!(before, inventory());
    assert_eq!(fs::read(path).unwrap(), original);
}

#[test]
fn stale_correction_cannot_replace_new_reference() {
    let temp = tempfile::tempdir().unwrap();
    let paths = AppPaths::rooted(temp.path().join("data"));
    let gallery = temp.path().join("gallery");
    image(&gallery, "1/0.png", 4);
    let key = PageKey { id: 1, page: 0 };
    let fresh = Edits {
        references: vec!["hero".into()],
        ..Default::default()
    };
    edit_checked(&paths, &gallery, key, &Edits::default(), &fresh).unwrap();
    assert!(edit_checked(&paths, &gallery, key, &Edits::default(), &Edits::default()).is_err());
    let stored = Store::open(&paths, &gallery)
        .unwrap()
        .unwrap()
        .corrections()
        .unwrap();
    assert_eq!(stored[&key], fresh);
}

#[test]
fn bookmark_preview_is_an_offline_source_and_an_original_wins() {
    use crate::{image::cache::ImageCache, io::library::BookmarkLibrary, test_util::mock_illust};
    let tmp = tempfile::tempdir().unwrap();
    let paths = AppPaths::rooted(tmp.path().join("profile"));
    let gallery = tmp.path().join("art");
    fs::create_dir_all(&gallery).unwrap();
    let work = mock_illust(456);
    let url = work.image_urls.as_ref().unwrap().large.clone().unwrap();
    let mut bookmarks = BookmarkLibrary::default();
    bookmarks.merge(vec![work]);
    bookmarks.save_atomic(&paths.bookmarks_file()).unwrap();
    let mut data = std::io::Cursor::new(Vec::new());
    image::RgbImage::new(4, 4)
        .write_to(&mut data, image::ImageFormat::Png)
        .unwrap();
    ImageCache::new(paths.image_cache_dir(), 0).insert(&url, data.into_inner());
    let opts = metadata_only();
    let mut session = IndexSession::default();
    let cancel = AtomicBool::new(false);
    let result = session
        .run(&paths, &gallery, &opts, false, &cancel, |_| {})
        .unwrap();
    assert_eq!(result.pages[0].width, 4);
    assert_eq!(fs::read_dir(&gallery).unwrap().count(), 0);
    image(&gallery, "456/0.png", 7);
    let result = session
        .reindex(456, &paths, &gallery, &opts, &cancel, |_| {})
        .unwrap();
    assert_eq!(result.pages.len(), 1);
    assert_eq!(result.pages[0].width, 7);
}

#[test]
fn legacy_page_edits_migrate_and_recover_independently_of_index() {
    let tmp = tempfile::tempdir().unwrap();
    let paths = AppPaths::rooted(tmp.path().join("data"));
    let gallery = tmp.path().join("art");
    fs::create_dir_all(&gallery).unwrap();
    let store = Store::open(&paths, &gallery).unwrap().unwrap();
    fs::create_dir_all(store.edits.parent().unwrap()).unwrap();
    let key = PageKey {
        id: twitter_key(35),
        page: 2,
    };
    let original = Edits {
        references: vec!["alice".into()],
        remove: vec!["hat".into()],
        ..Default::default()
    };
    let old = std::collections::BTreeMap::from([(key, original.clone())]);
    storage::save(&store.edits, &old).unwrap();
    crate::io::migrate::run_startup_migrations(&paths);
    assert_eq!(store.corrections().unwrap(), old);
    edit(&paths, &gallery, key, &Edits::default()).unwrap();
    assert!(store.corrections().unwrap().is_empty());
    fs::write(
        store.edits.with_extension("store").join("current"),
        b"incomplete",
    )
    .unwrap();
    assert!(crate::io::report::verify(&paths).is_err());
    crate::io::report::maintain(&paths, true).unwrap();
    assert_eq!(store.corrections().unwrap(), old);
    crate::io::report::verify(&paths).unwrap();
}
