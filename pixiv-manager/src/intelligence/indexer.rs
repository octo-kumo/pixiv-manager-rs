//! Read-only gallery discovery, resumable offline inference and user corrections.
//! Each pass owns one model. Only shards with incomplete work are revisited;
//! completed ones are projected directly into the in-memory search index.

pub mod collection;
mod discovery;
mod storage;

use super::{
    models,
    runtime::{Engine, Prediction},
    search, Backend, Edits, Index, Options, Pack, Page, PageKey, Progress, Tag,
};
use crate::io::paths::AppPaths;
use discovery::{Batch, Source};
use image::GenericImageView;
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
    let store = Store::open(paths, gallery)?.ok_or("Gallery directory not found")?;
    let _lock = store.lock("index")?;
    fs::create_dir_all(&store.cache).map_err(|e| format!("Cannot create local index: {e}"))?;
    let job = Job {
        paths,
        backend: options.backend,
        rebuild,
        cancel,
        progress: &progress,
        engine: None,
        done: 0,
        total: 0,
    };
    job.check()?;
    build(&store, options, Some(job))
}

/// Replace one page's manual labels, suppressions and reference memberships.
/// These survive a missing image, model removal and a complete cache rebuild.
pub fn edit(paths: &AppPaths, gallery: &Path, key: PageKey, edits: &Edits) -> Result<(), String> {
    let store = Store::open(paths, gallery)?.ok_or("Gallery directory not found")?;
    let _lock = store.lock("edits")?;
    let mut all = store.corrections()?;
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
    storage::save(&store.edits, &all)
}

struct Job<'a> {
    paths: &'a AppPaths,
    backend: Backend,
    rebuild: bool,
    cancel: &'a AtomicBool,
    progress: &'a dyn Fn(Progress),
    engine: Option<Engine>,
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
            self.engine = Some(Engine::new(self.paths, self.backend)?);
        }
        Ok(self.engine.as_mut().unwrap())
    }

    fn predict(
        &mut self,
        pack: Pack,
        image: &image::DynamicImage,
        record: &mut Record,
    ) -> Result<(), String> {
        match (pack, self.engine()?.image(pack, image)?) {
            (Pack::Haruka, Prediction::Tags(tags)) => record.haruka = Some(tags),
            (Pack::Pixai, Prediction::Tags(tags)) => record.pixai = Some(tags),
            (Pack::Base, Prediction::Vector(v)) => record.base = v,
            (Pack::Large, Prediction::Vector(v)) => record.large = v,
            (Pack::Ccip, Prediction::Vector(v)) => record.identity = v,
            _ => return Err(format!("Unexpected output from {}", models::title(pack))),
        }
        Ok(())
    }

    fn update(
        &mut self,
        shard: &mut Shard,
        batch: &Batch,
        pack: Option<Pack>,
        first: bool,
        dirty: &mut bool,
    ) -> Result<(), String> {
        let stage = pack.map_or("Reading image dimensions", models::title);
        for (&key, source) in &batch.sources {
            self.check()?;
            let previous = shard.records.get(&key);
            let needed = match previous {
                None => first,
                Some(record) => pack.is_some_and(|pack| record.needs(pack)),
            };
            if needed {
                let merge_only =
                    pack == Some(Pack::Pixai) && previous.is_some_and(|r| r.pixai.is_some());
                if !merge_only {
                    match read_image(source, pack.is_some()) {
                        Ok((dimensions, image)) => {
                            let record = shard
                                .records
                                .entry(key)
                                .or_insert_with(|| Record::new(source.stamp, dimensions));
                            *dirty = true;
                            if let (Some(pack), Some(image)) = (pack, image) {
                                self.check()?;
                                self.predict(pack, &image, record)?;
                            }
                        }
                        Err(e) => {
                            // A damaged or concurrently removed download must not
                            // prevent the rest of a large library from indexing.
                            log::warn!("Skipping download {} page {}: {e}", key.id, key.page);
                            *dirty |= shard.records.remove(&key).is_some();
                        }
                    }
                }
                if pack == Some(Pack::Pixai) {
                    if let Some(record) = shard.records.get_mut(&key) {
                        if let (Some(a), Some(b)) = (&record.haruka, &record.pixai) {
                            record.merged = Some(self.engine()?.merge_tags(a, b)?);
                            *dirty = true;
                        }
                    }
                }
            }
            self.done += 1;
            if needed || self.done % 128 == 0 || self.done == self.total {
                self.report(stage, self.done, self.total)?;
            }
        }
        Ok(())
    }
}

type Decoded = ((u32, u32), Option<image::DynamicImage>);

fn read_image(source: &Source, pixels: bool) -> Result<Decoded, String> {
    let reader = source.reader()?;
    if !pixels {
        let dimensions = reader.into_dimensions().map_err(|e| e.to_string())?;
        return Ok((dimensions, None));
    }
    let image = reader.decode().map_err(|e| e.to_string())?;
    Ok((image.dimensions(), Some(image)))
}

fn empty_index(options: &Options) -> Index {
    Index {
        ensemble: options.selected(Pack::Pixai),
        ..Index::default()
    }
}

fn build(store: &Store, options: &Options, mut job: Option<Job<'_>>) -> Result<Index, String> {
    if !matches!(options.vision, None | Some(Pack::Base | Pack::Large)) {
        return Err("Select Base or Large for the image encoder".into());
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
        for (number, batch) in batches.iter_mut().enumerate() {
            if !active(batch) {
                continue;
            }
            let path = store.cache.join(format!("pages-{number:02x}.bin"));
            let mut shard: Shard = storage::read(&path, rebuild)?;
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
            if let Some(job) = &mut job {
                let result = job.update(&mut shard, batch, pack, first, &mut dirty);
                // Never lose the successful part of a pass on cancellation or
                // on an inference failure further along in this shard.
                if dirty {
                    storage::save(&path, &shard)?;
                }
                result?;
                if first {
                    for &next in passes.iter().skip(1) {
                        if shard.records.values().any(|r| r.needs(next)) {
                            batch.pending.push(next);
                        }
                    }
                }
            }
            if batch.pending.is_empty() {
                append(&mut index, batch, shard, options, &mut blends);
            }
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
