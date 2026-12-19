//! Read-only gallery discovery, resumable offline inference and user corrections.
//! Each pass owns one model. Only shards with incomplete work are revisited;
//! completed ones are projected directly into the in-memory search index.

pub mod collection;
mod discovery;
mod storage;

use super::{
    models,
    runtime::{Engine, Prediction},
    search, Backend, Edits, Index, Options, Pack, Page, PageKey, Progress, Quality, Tag,
};
use crate::io::paths::AppPaths;
use discovery::{Batch, Source};
use image::GenericImageView;
use rayon::prelude::*;
use std::{
    collections::BTreeSet,
    fs,
    path::Path,
    sync::atomic::{AtomicBool, Ordering},
};
use storage::{Generations, Keywords, Record, Shard, Store};

/// Load only compatible, current files. No runtime, vocabularies or installed
/// models are needed, even for previously blended ensemble predictions.
pub fn load(paths: &AppPaths, gallery: &Path, options: &Options) -> Result<Index, String> {
    let Some(store) = Store::open(paths, gallery)? else {
        return Ok(empty_index(options));
    };
    build(&store, options, None)
}

pub fn run(
    paths: &AppPaths,
    gallery: &Path,
    options: &Options,
    rebuild: bool,
    cancel: &AtomicBool,
    progress: impl Fn(Progress),
) -> Result<Index, String> {
    IndexSession::default().run(paths, gallery, options, rebuild, cancel, progress)
}

/// One resident image graph. Keep the query encoders in a separate session,
/// so CPU searches need not evict or wait for a GPU indexing pass.
#[derive(Default)]
pub struct IndexSession {
    target: Option<(AppPaths, Backend)>,
    engine: Option<Engine>,
    only: Option<u64>,
}

impl IndexSession {
    fn select(&mut self, paths: &AppPaths, backend: Backend) {
        if !self
            .target
            .as_ref()
            .is_some_and(|(p, b)| p == paths && *b == backend)
        {
            self.engine = None;
            self.target = Some((paths.clone(), backend));
        }
    }

    pub fn loaded(&self) -> Option<(Pack, Backend)> {
        let engine = self.engine.as_ref()?;
        Some((engine.loaded_image()?, engine.backend()))
    }

    pub fn warm(&mut self, paths: &AppPaths, backend: Backend, pack: Pack) -> Result<(), String> {
        self.select(paths, backend);
        if self.engine.is_none() {
            self.engine = Some(Engine::new(paths, backend)?);
        }
        self.engine.as_mut().unwrap().warm_image(pack)
    }

    /// Force just this artwork through the selected model passes.
    pub fn reindex(
        &mut self,
        id: u64,
        paths: &AppPaths,
        gallery: &Path,
        options: &Options,
        cancel: &AtomicBool,
        progress: impl Fn(Progress),
    ) -> Result<Index, String> {
        self.only = Some(id);
        let result = self.run(paths, gallery, options, false, cancel, progress);
        self.only = None;
        result
    }

    pub fn run(
        &mut self,
        paths: &AppPaths,
        gallery: &Path,
        options: &Options,
        rebuild: bool,
        cancel: &AtomicBool,
        progress: impl Fn(Progress),
    ) -> Result<Index, String> {
        self.select(paths, options.backend);
        let store = Store::open(paths, gallery)?.ok_or("Gallery directory not found")?;
        let _lock = store.lock("index")?;
        fs::create_dir_all(&store.cache).map_err(|e| format!("Cannot create local index: {e}"))?;
        let job = Job {
            only: self.only,
            paths,
            backend: options.backend,
            quality: options.quality,
            previews: std::sync::OnceLock::new(),
            rebuild,
            cancel,
            progress: &progress,
            engine: &mut self.engine,
            done: 0,
            total: 0,
        };
        job.check()?;
        build(&store, options, Some(job))
    }
}
/// Replace one page's manual labels, suppressions and reference memberships.
/// These survive a missing image, model removal and a complete cache rebuild.
pub fn edit(paths: &AppPaths, gallery: &Path, key: PageKey, edits: &Edits) -> Result<(), String> {
    save_edits(paths, gallery, key, None, edits)
}

/// Compare the page that was actually edited, so concurrent changes to
/// unrelated pages are retained without rejecting the operation.
pub fn edit_checked(
    paths: &AppPaths,
    gallery: &Path,
    key: PageKey,
    expected: &Edits,
    edits: &Edits,
) -> Result<(), String> {
    save_edits(paths, gallery, key, Some(expected), edits)
}

fn save_edits(
    paths: &AppPaths,
    gallery: &Path,
    key: PageKey,
    expected: Option<&Edits>,
    edits: &Edits,
) -> Result<(), String> {
    let store = Store::open(paths, gallery)?.ok_or("Gallery directory not found")?;
    let _lock = store.lock("edits")?;
    let mut all = store.corrections()?;
    if expected.is_some_and(|old| old != all.get(&key).unwrap_or(&Edits::default())) {
        return Err("This page was edited elsewhere. Reload before saving".into());
    }
    let normalize = |names: &[String]| {
        let mut names: Vec<_> = names
            .iter()
            .map(|name| search::canonical(name))
            .filter(|name| !name.is_empty())
            .collect();
        names.sort_unstable();
        names.dedup();
        names
    };
    let mut replacement = Edits {
        remove: normalize(&edits.remove),
        references: normalize(&edits.references),
        ..Edits::default()
    };
    for (name, &character) in &edits.add {
        let name = search::canonical(name);
        if !name.is_empty() {
            *replacement.add.entry(name).or_default() |= character;
        }
    }
    if replacement.add.is_empty()
        && replacement.remove.is_empty()
        && replacement.references.is_empty()
    {
        all.remove(&key);
    } else {
        all.insert(key, replacement);
    }
    crate::io::blocks::save(&store.edits, &all)
}

struct Job<'a> {
    only: Option<u64>,
    paths: &'a AppPaths,
    backend: Backend,
    quality: Quality,
    previews: std::sync::OnceLock<crate::image::segments::Previews>,
    rebuild: bool,
    cancel: &'a AtomicBool,
    progress: &'a dyn Fn(Progress),
    engine: &'a mut Option<Engine>,
    done: usize,
    total: usize,
}

impl Job<'_> {
    fn check(&self) -> Result<(), String> {
        if self.cancel.load(Ordering::Relaxed) {
            Err("Indexing cancelled; run again to resume".into())
        } else {
            Ok(())
        }
    }

    fn report(&self, stage: &str, done: usize, total: usize) -> Result<(), String> {
        (self.progress)(Progress {
            stage: stage.into(),
            done: done as u64,
            total: total as u64,
        });
        self.check()
    }

    fn engine(&mut self) -> Result<&mut Engine, String> {
        if self.engine.is_none() {
            *self.engine = Some(Engine::new(self.paths, self.backend)?);
        }
        Ok(self.engine.as_mut().unwrap())
    }

    fn update(
        &mut self,
        shard: &mut Shard,
        batch: &Batch,
        pack: Option<Pack>,
        first: bool,
        dirty: &mut BTreeSet<PageKey>,
    ) -> Result<(), String> {
        let stage = pack.map_or("Reading image dimensions", models::title);
        let paths = self.paths;
        let todo: Vec<_> = batch
            .sources
            .iter()
            .filter_map(|(&key, source)| {
                if self.only.is_some_and(|id| id != key.id) {
                    return None;
                }
                let previous = shard.records.get(&key);
                let quality = if source.preview {
                    Quality::Fast
                } else {
                    self.quality
                };
                if self.only.is_none()
                    && !previous.map_or(first, |record| {
                        pack.is_some_and(|p| record.needs(p) || record.upgrade(p, quality))
                    })
                {
                    return None;
                }
                let merge_only = self.only.is_none()
                    && pack == Some(Pack::Pixai)
                    && previous
                        .is_some_and(|r| r.pixai.is_some() && !r.upgrade(Pack::Pixai, quality));
                Some((key, source, quality, merge_only))
            })
            .collect();
        self.done += batch.sources.len() - todo.len();
        if todo.is_empty() {
            if self.done == self.total || self.done % 128 == 0 {
                self.report(stage, self.done, self.total)?
            }
            return self.check();
        }
        let size = std::sync::atomic::AtomicUsize::new(
            pack.map_or(8, |p| self.engine.as_ref().map_or(4, |e| e.batch_size(p))),
        );
        let previews = std::mem::take(&mut self.previews);
        let cancel = self.cancel;
        // One prepared batch ahead. Disconnecting the receiver on any
        // inference/commit error also releases a blocked producer.
        let result = std::thread::scope(|scope| {
            let (tx, rx) = std::sync::mpsc::sync_channel(1);
            let size = &size;
            let previews = &previews;
            scope.spawn(move || {
                let mut offset = 0;
                while offset < todo.len() && !cancel.load(Ordering::Relaxed) {
                    let end = (offset + size.load(Ordering::Relaxed)).min(todo.len());
                    let work: Vec<_> = todo[offset..end]
                        .par_iter()
                        .map(|&(key, source, quality, merge_only)| {
                            let input = if merge_only {
                                Ok(None)
                            } else {
                                read_image(source, pack, quality, paths, previews).map(Some)
                            };
                            (key, source.stamp, input)
                        })
                        .collect();
                    if tx.send(work).is_err() {
                        break;
                    }
                    offset = end;
                }
            });
            for work in rx {
                self.check()?;
                let count = work.len();
                let mut inputs = Vec::new();
                let mut keys = Vec::new();
                let mut blends = Vec::new();
                for (key, stamp, image) in work {
                    match image {
                        Ok(Some((dimensions, input))) => {
                            shard
                                .records
                                .entry(key)
                                .or_insert_with(|| Record::new(stamp, dimensions));
                            dirty.insert(key);
                            if let Some((input, used)) = input {
                                keys.push((key, used));
                                inputs.push(input)
                            }
                        }
                        Ok(None) => (),
                        Err(e) => {
                            log::warn!("Skipping download {} page {}: {e}", key.id, key.page);
                            if shard.records.remove(&key).is_some() {
                                dirty.insert(key);
                            }
                            continue;
                        }
                    }
                    if pack == Some(Pack::Pixai) {
                        blends.push(key)
                    }
                }
                self.check()?;
                if let Some(pack) = pack.filter(|_| !inputs.is_empty()) {
                    let predictions = self.engine()?.images(pack, &inputs)?;
                    for ((key, used), prediction) in keys.into_iter().zip(predictions) {
                        let record = shard.records.get_mut(&key).unwrap();
                        record.quality.insert(pack, used);
                        match (pack, prediction) {
                            (Pack::Haruka, Prediction::Tags(tags)) => {
                                record.haruka = Some(tags);
                                record.merged = None;
                            }
                            (Pack::Pixai, Prediction::Tags(tags)) => record.pixai = Some(tags),
                            (Pack::Compact, Prediction::Vector(v)) => record.compact = v,
                            (Pack::Base, Prediction::Vector(v)) => record.base = v,
                            (Pack::Large, Prediction::Vector(v)) => record.large = v,
                            (Pack::Ccip, Prediction::Vector(v)) => record.identity = v,
                            _ => {
                                return Err(format!(
                                    "Unexpected output from {}",
                                    models::title(pack)
                                ))
                            }
                        }
                    }
                }
                for key in blends {
                    let record = shard.records.get_mut(&key).unwrap();
                    if let (Some(a), Some(b)) = (&record.haruka, &record.pixai) {
                        record.merged = Some(self.engine()?.merge_tags(a, b)?);
                        dirty.insert(key);
                    }
                }
                self.done += count;
                if !dirty.is_empty() || self.done % 128 == 0 || self.done == self.total {
                    if let (Some(engine), Some(pack)) = (self.engine.as_ref(), pack) {
                        size.store(engine.batch_size(pack), Ordering::Relaxed);
                        self.report(
                            &format!(
                                "{stage} · {:?} · batch {}",
                                engine.backend(),
                                engine.batch_size(pack)
                            ),
                            self.done,
                            self.total,
                        )?
                    } else {
                        self.report(stage, self.done, self.total)?
                    }
                }
            }
            self.check()
        });
        self.previews = previews;
        result
    }
}

type Decoded = ((u32, u32), Option<(super::runtime::Prepared, Quality)>);

fn read_image(
    source: &Source,
    pack: Option<Pack>,
    quality: Quality,
    paths: &AppPaths,
    previews: &std::sync::OnceLock<crate::image::segments::Previews>,
) -> Result<Decoded, String> {
    let reader = source.reader()?;
    let Some(pack) = pack else {
        return Ok((reader.into_dimensions().map_err(|e| e.to_string())?, None));
    };
    let prepare = |dimensions, image: &image::DynamicImage, used| {
        Ok((
            dimensions,
            Some((super::runtime::prepare(pack, image)?, used)),
        ))
    };
    if source.preview {
        let image = reader.decode().map_err(|e| e.to_string())?;
        return prepare(image.dimensions(), &image, Quality::Fast);
    }
    let side = match quality {
        Quality::Fast => 512,
        Quality::Balanced => 1024,
        Quality::Original => {
            let image = reader.decode().map_err(|e| e.to_string())?;
            return prepare(image.dimensions(), &image, Quality::Original);
        }
    };
    let dims = reader.into_dimensions().map_err(|e| e.to_string())?;
    if dims.0.max(dims.1) <= side {
        let image = source.reader()?.decode().map_err(|e| e.to_string())?;
        return prepare(dims, &image, Quality::Original);
    }
    let cache =
        previews.get_or_init(|| crate::image::segments::Previews::open(paths.preview_dir()));
    let key = preview_key(&source.path, source.stamp, side);
    if let Some(bytes) = cache.get(&key) {
        if let Ok(image) = image::load_from_memory(&bytes) {
            if image.dimensions().0.max(image.dimensions().1) == side {
                return prepare(dims, &image, quality);
            }
        }
    }
    let source = source.reader()?.decode().map_err(|e| e.to_string())?;
    let image = source.resize(side, side, image::imageops::FilterType::Triangle);
    let mut bytes = std::io::Cursor::new(Vec::new());
    // Lossless WebP keeps alpha and makes a resumed pass see exactly the
    // same pixels as the first. A failed cache write never stops inference.
    if image.write_to(&mut bytes, image::ImageFormat::WebP).is_ok() {
        cache.insert(&key, bytes.into_inner())
    }
    prepare(dims, &image, quality)
}

fn preview_key(path: &Path, stamp: storage::Stamp, side: u32) -> String {
    // Gallery discovery canonicalizes its root. GUI inventory paths may
    // contain mixed separators or lack the Windows verbatim path prefix.
    use sha2::{Digest, Sha256};
    let normalized = path.canonicalize().unwrap_or_else(|_| path.to_owned());
    let digest = Sha256::digest(normalized.as_os_str().as_encoded_bytes());
    format!(
        "preview-v1:{:?}:{}:{}:{side}",
        digest, stamp.bytes, stamp.modified_ns
    )
}

pub fn packed_preview(
    cache: &crate::image::segments::Previews,
    file: &Path,
    high: bool,
) -> Option<std::sync::Arc<[u8]>> {
    let stamp = discovery::stamp(file).ok()?;
    [1024, 512]
        .into_iter()
        .filter(|side| !high || *side >= 800)
        .find_map(|side| cache.get(&preview_key(file, stamp, side)))
}

pub fn cached_preview(paths: &AppPaths, file: &Path) -> Option<std::path::PathBuf> {
    let stamp = discovery::stamp(file).ok()?;
    [1024, 512]
        .into_iter()
        .map(|side| {
            paths
                .preview_dir()
                .join(crate::image::cache::ImageCache::cache_key(&preview_key(
                    file, stamp, side,
                )))
        })
        .find(|p| p.is_file())
}

fn empty_index(options: &Options) -> Index {
    Index {
        ensemble: options.selected(Pack::Pixai),
        ..Index::default()
    }
}

fn build(store: &Store, options: &Options, mut job: Option<Job<'_>>) -> Result<Index, String> {
    if !matches!(
        options.vision,
        None | Some(Pack::Compact | Pack::Base | Pack::Large)
    ) {
        return Err("Select Compact, Base or Large for the image encoder".into());
    }
    let mut index = empty_index(options);
    if options.characters {
        index.collection = store.collection()?;
    }
    if !store.cache.try_exists().map_err(|e| e.to_string())? {
        index.edits = store.corrections()?;
        index.vocabulary = search::vocabulary(&index);
        return Ok(index);
    }
    let mut passes = Vec::new();
    if job.is_some() {
        passes.extend(
            [
                Pack::Haruka,
                Pack::Pixai,
                Pack::Compact,
                Pack::Base,
                Pack::Large,
                Pack::Ccip,
            ]
            .into_iter()
            .filter(|&pack| options.selected(pack)),
        );
    }
    let rebuild = job.as_ref().is_some_and(|job| job.rebuild);
    let manifest = store.cache.join("generations.bin");
    let mut generations: Generations = storage::read(&manifest, rebuild)?;
    if rebuild {
        generations.begin(&passes);
        if options.keywords {
            generations.begin(&[Pack::E5]);
        }
        storage::save(&manifest, &generations)?;
    }
    let mut batches = discovery::scan(&store.gallery, job.as_ref())?;
    if options.quality != Quality::Original {
        discovery::include_previews(&store.paths, &mut batches)?;
    }
    let only = job.as_ref().and_then(|j| j.only);
    if only.is_some_and(|id| {
        !batches
            .iter()
            .any(|b| b.sources.keys().any(|key| key.id == id))
    }) {
        return Err("No eligible image. Fetch a preview or download this artwork first".into());
    }
    // Calibration is global to an index. While loading interrupted work,
    // only switch to the blended predictions if the whole pass completed.
    // A successful indexing job always has all requested predictions.
    let mut blends = (job.is_none() && index.ensemble).then(Vec::new);
    // The first pass also reconciles additions, replacements and removals.
    // Metadata-only indexing and read-only loading do not require any model.
    for pass in 0..passes.len().max(1) {
        let first = pass == 0;
        let pack = passes.get(pass).copied();
        let active = |batch: &Batch| first || batch.pending.first().copied() == pack;
        if let Some(job) = &mut job {
            job.done = 0;
            job.total = batches
                .iter()
                .filter(|b| active(b))
                .map(|b| b.sources.len())
                .sum();
            if job.total > 0 {
                job.report(
                    pack.map_or("Reading image dimensions", models::title),
                    0,
                    job.total,
                )?;
            }
        }
        // Pool sparse shards for model execution only. Checkpoints keep
        // their stable on-disk identities and only changed shards are saved.
        let mut start = 0;
        while start < batches.len() {
            let mut end = start + 1;
            if pack.is_some() {
                let mut pages = batches[start].sources.len();
                while end < batches.len() && pages < 128 && end - start < 32 {
                    pages += batches[end].sources.len();
                    end += 1;
                }
            }
            let mut group = Vec::new();
            let mut pooled = Batch::default();
            let mut combined = Shard::default();
            for (number, batch) in batches.iter_mut().enumerate().take(end).skip(start) {
                if !active(batch) {
                    continue;
                }
                let path = store.cache.join(format!("pages-{number:02x}.bin"));
                let mut shard = Shard::load(&path, rebuild || job.is_some())?;
                let mut dirty = false;
                if first {
                    dirty = shard.invalidate(&generations);
                    let before = shard.records.len();
                    shard.records.retain(|key, record| {
                        batch
                            .sources
                            .get(key)
                            .is_some_and(|source| source.stamp == record.stamp)
                    });
                    dirty |= before != shard.records.len();
                } else {
                    batch.pending.remove(0);
                }
                if job.is_none() {
                    append(&mut index, batch, shard, options, &mut blends);
                    continue;
                }
                pooled
                    .sources
                    .extend(batch.sources.iter().map(|(&k, s)| (k, s.clone())));
                combined.records.append(&mut shard.records);
                group.push((number, path, shard, dirty));
            }
            start = end;
            let Some(job) = job.as_mut() else { continue };
            let mut touched = BTreeSet::new();
            let result = job.update(&mut combined, &pooled, pack, first, &mut touched);
            for (number, path, mut shard, mut dirty) in group {
                let batch = &mut batches[number];
                for key in batch.sources.keys() {
                    dirty |= touched.contains(key);
                    if let Some(record) = combined.records.remove(key) {
                        shard.records.insert(*key, record);
                    }
                }
                if dirty {
                    shard.checkpoint(&path)?;
                }
                if first {
                    for &next in passes.iter().skip(1) {
                        if only.is_some_and(|id| batch.sources.keys().any(|k| k.id == id))
                            || shard.records.iter().any(|(k, r)| {
                                r.needs(next)
                                    || (!batch.sources[k].preview
                                        && r.upgrade(next, options.quality))
                            })
                        {
                            batch.pending.push(next);
                        }
                    }
                }
                if batch.pending.is_empty() {
                    append(&mut index, batch, shard, options, &mut blends);
                }
            }
            result?;
        }
    }
    if let Some(blends) = blends {
        for (page, tags) in index.pages.iter_mut().zip(blends) {
            page.tags = tags;
        }
    }
    index.pages.sort_unstable_by_key(|page| page.key);
    index.edits = store.corrections()?;
    index.vocabulary = search::vocabulary(&index);
    if options.keywords {
        keywords(store, &mut index, &generations, job.as_mut())?;
    }
    if let Some(job) = job {
        job.check()?;
        if !generations.rebuilding.is_empty() {
            generations.rebuilding.clear();
            storage::save(&manifest, &generations)?;
        }
    }
    Ok(index)
}

fn append(
    index: &mut Index,
    batch: &mut Batch,
    shard: Shard,
    options: &Options,
    blends: &mut Option<Vec<Vec<Tag>>>,
) {
    for (key, mut record) in shard.records {
        let Some(source) = batch.sources.remove(&key) else {
            continue;
        };
        if let Some(current) = blends {
            if record.merged.is_none() && record.haruka.is_some() {
                *blends = None;
                index.ensemble = false;
            } else {
                current.push(record.merged.take().unwrap_or_default());
            }
        }
        let tags = if !options.tagging {
            Vec::new()
        } else if index.ensemble && blends.is_none() {
            record.merged.unwrap_or_default()
        } else {
            // Very low confidence raw scores are only inputs to blending.
            let mut tags = record.haruka.unwrap_or_default();
            tags.retain(|tag| tag.score >= 0.05);
            tags.shrink_to_fit();
            tags
        };
        let embedding = match options.vision {
            Some(Pack::Compact) => record.compact,
            Some(Pack::Base) => record.base,
            Some(Pack::Large) => record.large,
            _ => Vec::new(),
        };
        if !embedding.is_empty() {
            index.vision = options.vision;
        }
        index.pages.push(Page {
            key,
            path: source.path,
            width: record.width,
            height: record.height,
            tags,
            embedding,
            identity: if options.characters {
                record.identity
            } else {
                Vec::new()
            },
        });
    }
}

fn keywords(
    store: &Store,
    index: &mut Index,
    generations: &Generations,
    mut job: Option<&mut Job<'_>>,
) -> Result<(), String> {
    let path = store.cache.join("keywords.bin");
    let version = generations.version(Pack::E5);
    let mut cache: Keywords = storage::read(&path, job.as_ref().is_some_and(|job| job.rebuild))?;
    let mut dirty = cache.version != version;
    if dirty {
        cache = Keywords {
            version,
            ..Keywords::default()
        };
    }
    let mut words = BTreeSet::new();
    for page in &index.pages {
        let edits = index.edits.get(&page.key);
        for tag in &page.tags {
            if tag.score >= 0.2 && !edits.is_some_and(|e| e.remove.contains(&tag.name)) {
                words.insert(tag.name.as_str());
            }
        }
        if let Some(edits) = edits {
            words.extend(
                edits
                    .add
                    .keys()
                    .chain(&edits.references)
                    .map(String::as_str),
            );
        }
    }
    let old_count = cache.vectors.len();
    cache
        .vectors
        .retain(|name, _| words.contains(name.as_str()));
    dirty |= old_count != cache.vectors.len();
    if let Some(job) = &mut job {
        let total = words.len();
        let stage = models::title(Pack::E5);
        let result = (|| {
            job.report(stage, 0, total)?;
            let mut added = 0;
            for (i, word) in words.into_iter().enumerate() {
                job.check()?;
                if !cache.vectors.contains_key(word) {
                    let vector = job.engine()?.text(Pack::E5, word)?;
                    cache.vectors.insert(word.to_owned(), vector);
                    dirty = true;
                    added += 1;
                    if added == 256 {
                        storage::save(&path, &cache)?;
                        dirty = false;
                        added = 0;
                    }
                    job.report(stage, i + 1, total)?;
                }
            }
            job.report(stage, total, total)
        })();
        if dirty {
            storage::save(&path, &cache)?;
        }
        result?;
    }
    index.keyword_vectors = cache.vectors.into_iter().collect();
    Ok(())
}

#[cfg(test)]
mod tests;
