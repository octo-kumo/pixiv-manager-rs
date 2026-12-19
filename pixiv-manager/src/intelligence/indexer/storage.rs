//! The cache is disposable; user corrections and reference labels are not.
//! Never include the latter in an index format migration or a rebuild.

use super::{models, AppPaths, Edits, Pack, PageKey, Quality, Tag};
use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine as _};
use fs2::FileExt;
use serde::{de::DeserializeOwned, Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, HashMap},
    fs::{self, File},
    io::ErrorKind,
    path::{Path, PathBuf},
};

pub(super) struct Store {
    pub gallery: PathBuf,
    pub paths: AppPaths,
    pub cache: PathBuf,
    pub edits: PathBuf,
    dir: PathBuf,
}

impl Store {
    pub fn open(paths: &AppPaths, gallery: &Path) -> Result<Option<Self>, String> {
        let gallery = match gallery.symlink_metadata() {
            Err(e) if e.kind() == ErrorKind::NotFound => {
                if !paths.image_cache_dir().is_dir() {
                    return Ok(None);
                }
                std::env::current_dir()
                    .map_err(|e| e.to_string())?
                    .join(gallery)
            }
            Err(e) => return Err(format!("Cannot access gallery: {e}")),
            Ok(m) if !m.is_dir() => {
                return Err("Select a gallery directory, not a file or link".into())
            }
            Ok(_) => gallery
                .canonicalize()
                .map_err(|e| format!("Cannot resolve gallery: {e}"))?,
        };
        let key = URL_SAFE_NO_PAD.encode(Sha256::digest(gallery.as_os_str().as_encoded_bytes()));
        let dir = paths.intelligence_dir().join("galleries").join(key);
        Ok(Some(Self {
            gallery,
            paths: paths.clone(),
            cache: dir.join("v1"),
            edits: dir.join("edits.bin"),
            dir,
        }))
    }

    // Readers may use the last atomic checkpoint during a long indexing pass.
    // Only read-modify-write operations need serialization. In particular a
    // correction must not block on inference or race another edits writer.
    pub fn lock(&self, resource: &str) -> Result<File, String> {
        fs::create_dir_all(&self.dir).map_err(|e| format!("Cannot create index directory: {e}"))?;
        let file = File::options()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(self.dir.join(format!("{resource}.lock")))
            .map_err(|e| format!("Cannot open {resource} lock: {e}"))?;
        FileExt::try_lock_exclusive(&file).map_err(|e| {
            format!("Cannot lock {resource}; another operation may be running: {e}")
        })?;
        Ok(file)
    }

    pub(super) fn collection_path(&self) -> PathBuf {
        self.dir.join("characters.json")
    }

    pub fn corrections(&self) -> Result<BTreeMap<PageKey, Edits>, String> {
        if !self.edits.try_exists().map_err(|e| e.to_string())?
            && !self
                .edits
                .with_extension("store")
                .try_exists()
                .map_err(|e| e.to_string())?
        {
            return Ok(Default::default());
        }
        crate::io::blocks::load(&self.edits).map(Option::unwrap_or_default)
    }
}

impl crate::io::blocks::Collection for BTreeMap<PageKey, Edits> {
    type Row = Edits;
    type Header = Vec<PageKey>;
    fn read_legacy(mut file: File) -> Result<Self, String> {
        use std::io::Read;
        let mut bytes = Vec::new();
        file.read_to_end(&mut bytes).map_err(|e| e.to_string())?;
        crate::io::blocks::unpack(&bytes)
    }
    fn header(&self) -> Self::Header {
        self.keys().copied().collect()
    }
    fn rows(&self) -> impl Iterator<Item = (u64, &Self::Row)> {
        self.iter().map(|(key, value)| (key.id, value))
    }
    fn restore(keys: Self::Header, rows: Vec<Self::Row>) -> Result<Self, String> {
        if keys.len() != rows.len() || !keys.windows(2).all(|pair| pair[0] < pair[1]) {
            return Err("Invalid correction records".into());
        }
        Ok(keys.into_iter().zip(rows).collect())
    }
}

pub(super) fn read<T: Default + DeserializeOwned>(path: &Path, rebuild: bool) -> Result<T, String> {
    let bytes = match fs::read(path) {
        Ok(bytes) => bytes,
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(T::default()),
        Err(e) => return Err(format!("Cannot read {}: {e}", path.display())),
    };
    match postcard::take_from_bytes(&bytes) {
        Ok((data, [])) => Ok(data),
        _ if rebuild => Ok(T::default()),
        _ => Err(format!("Invalid local index data: {}", path.display())),
    }
}

pub(super) fn save(path: &Path, value: &impl Serialize) -> Result<(), String> {
    let bytes =
        postcard::to_stdvec(value).map_err(|e| format!("Cannot encode local index: {e}"))?;
    crate::io::write_atomic_private(path, &bytes)
        .map_err(|e| format!("Cannot save {}: {e}", path.display()))
}

/// A rebuild advances the selected model generations *before* starting work.
/// Either Resume or Rebuild after interruption reuses completed checkpoints,
/// while still rejecting old predictions in shards not yet processed.
#[derive(Default, Serialize, Deserialize)]
pub(super) struct Generations {
    epochs: HashMap<Pack, u64>,
    pub rebuilding: Vec<Pack>,
}

impl Generations {
    pub fn begin(&mut self, packs: &[Pack]) {
        for &pack in packs {
            if !self.rebuilding.contains(&pack) {
                *self.epochs.entry(pack).or_default() += 1;
                self.rebuilding.push(pack);
            }
        }
    }

    pub fn version(&self, pack: Pack) -> String {
        let epoch = self.epochs.get(&pack).copied().unwrap_or_default();
        format!("{}:{epoch}", models::revision(pack))
    }
}

#[derive(Default, Serialize, Deserialize)]
pub(super) struct Keywords {
    pub version: String,
    pub vectors: BTreeMap<String, Vec<f32>>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub(super) struct Stamp {
    pub path_digest: [u8; 32],
    pub bytes: u64,
    pub modified_ns: i128,
}

#[derive(Default, Serialize, Deserialize)]
pub(super) struct Shard {
    versions: HashMap<Pack, String>,
    pub records: BTreeMap<PageKey, Record>,
}

impl Shard {
    pub fn invalidate(&mut self, generations: &Generations) -> bool {
        let mut changed = false;
        for pack in [
            Pack::Haruka,
            Pack::Pixai,
            Pack::Compact,
            Pack::Base,
            Pack::Large,
            Pack::Ccip,
        ] {
            let version = generations.version(pack);
            if self.versions.get(&pack) == Some(&version) {
                continue;
            }
            for record in self.records.values_mut() {
                match pack {
                    Pack::Haruka => {
                        record.haruka = None;
                        record.merged = None;
                    }
                    Pack::Pixai => {
                        record.pixai = None;
                        record.merged = None;
                    }
                    Pack::Compact => record.compact.clear(),
                    Pack::Base => record.base = Vec::new(),
                    Pack::Large => record.large = Vec::new(),
                    Pack::Ccip => record.identity = Vec::new(),
                    _ => unreachable!(),
                }
            }
            self.versions.insert(pack, version);
            changed = true;
        }
        changed && !self.records.is_empty()
    }
}

/// Keep encoder spaces independent and the *raw* tagger predictions
/// separate. A changed tagger invalidates the blend but not its partner.
/// Cache the blend too: opening the index needs neither vocabulary nor ORT.
#[derive(Serialize, Deserialize)]
pub(super) struct Record {
    pub stamp: Stamp,
    pub width: u32,
    pub height: u32,
    pub haruka: Option<Vec<Tag>>,
    pub pixai: Option<Vec<Tag>>,
    pub merged: Option<Vec<Tag>>,
    #[serde(skip)]
    pub compact: Vec<f32>,
    pub base: Vec<f32>,
    pub large: Vec<f32>,
    pub identity: Vec<f32>,
    #[serde(skip)]
    pub quality: HashMap<Pack, Quality>,
}

impl Record {
    pub fn new(stamp: Stamp, (width, height): (u32, u32)) -> Self {
        Self {
            stamp,
            width,
            height,
            haruka: None,
            pixai: None,
            merged: None,
            compact: Vec::new(),
            base: Vec::new(),
            large: Vec::new(),
            identity: Vec::new(),
            quality: HashMap::new(),
        }
    }

    pub fn upgrade(&self, pack: Pack, requested: Quality) -> bool {
        self.quality
            .get(&pack)
            .is_some_and(|&quality| quality < requested)
    }
    pub fn needs(&self, pack: Pack) -> bool {
        match pack {
            Pack::Haruka => self.haruka.is_none(),
            Pack::Pixai => self.merged.is_none(),
            Pack::Compact => self.compact.is_empty(),
            Pack::Base => self.base.is_empty(),
            Pack::Large => self.large.is_empty(),
            Pack::Ccip => self.identity.is_empty(),
            _ => unreachable!(),
        }
    }
}

// Each shard has its own dictionary so rewriting one never renumbers another.
// Keep confidence scores and feature vectors lossless until retrieval parity
// has been established with lower precision.
#[derive(Serialize, Deserialize)]
struct CompactShard {
    versions: HashMap<Pack, String>,
    names: Vec<String>,
    pages: BTreeMap<PageKey, CompactPage>,
    vectors: [Vec<f32>; 3],
}

type Labels = Option<Vec<(usize, f32, bool)>>;

#[derive(Serialize, Deserialize)]
struct CompactPage {
    stamp: Stamp,
    width: u32,
    height: u32,
    labels: [Labels; 3],
    lengths: [usize; 3],
    quality: HashMap<Pack, Quality>,
}

impl Shard {
    pub fn checkpoint(&self, path: &Path) -> Result<(), String> {
        let mut ids = HashMap::new();
        let mut block = CompactShard {
            versions: self.versions.clone(),
            names: vec![],
            pages: BTreeMap::new(),
            vectors: Default::default(),
        };
        for (&key, r) in &self.records {
            let labels = [&r.haruka, &r.pixai, &r.merged].map(|tags| {
                tags.as_ref().map(|tags| {
                    tags.iter()
                        .map(|t| {
                            let id = ids.entry(&t.name).or_insert_with(|| {
                                block.names.push(t.name.clone());
                                block.names.len() - 1
                            });
                            (*id, t.score, t.character)
                        })
                        .collect()
                })
            });
            let features = [&r.base, &r.large, &r.identity];
            for (column, values) in block.vectors.iter_mut().zip(features) {
                column.extend_from_slice(values)
            }
            block.pages.insert(
                key,
                CompactPage {
                    stamp: r.stamp,
                    width: r.width,
                    height: r.height,
                    labels,
                    lengths: features.map(Vec::len),
                    quality: r.quality.clone(),
                },
            );
        }
        // Keep INT8 and FP32 predictions separate, even though they share a
        // source revision. The extra column is sparse for partial indexes.
        let compact: BTreeMap<_, _> = self
            .records
            .iter()
            .filter(|(_, r)| !r.compact.is_empty())
            .map(|(k, r)| (k, &r.compact))
            .collect();
        let bytes = postcard::to_stdvec(&(block, compact)).map_err(|e| e.to_string())?;
        let compressed = crate::io::blocks::encode(&bytes)?;
        crate::io::write_atomic_private(path, &compressed).map_err(|e| e.to_string())
    }

    pub fn load(path: &Path, rebuild: bool) -> Result<Self, String> {
        let bytes = match fs::read(path) {
            Ok(bytes) => bytes,
            Err(e) if e.kind() == ErrorKind::NotFound => return Ok(Self::default()),
            Err(e) => return Err(e.to_string()),
        };
        let result = if bytes.starts_with(b"PMBL") {
            crate::io::blocks::decode(&bytes).and_then(|raw| {
                let (base, extra) =
                    postcard::take_from_bytes::<CompactShard>(&raw).map_err(|e| e.to_string())?;
                let mut shard = base.expand()?;
                // Original checkpoints end immediately after the three columns.
                if !extra.is_empty() {
                    let compact: BTreeMap<PageKey, Vec<f32>> = crate::io::blocks::unpack(extra)?;
                    for (key, vector) in compact {
                        shard
                            .records
                            .get_mut(&key)
                            .ok_or("Unknown compact embedding page")?
                            .compact = vector;
                    }
                }
                Ok(shard)
            })
        } else {
            crate::io::blocks::unpack(&bytes)
        };
        match result {
            Err(e) if rebuild => {
                log::warn!("Rebuilding {}: {e}", path.display());
                Ok(Self::default())
            }
            Err(e) => Err(format!("Cannot load {}: {e}", path.display())),
            Ok(shard) => Ok(shard),
        }
    }
}

impl CompactShard {
    fn expand(self) -> Result<Shard, String> {
        let mut columns = [
            &self.vectors[0][..],
            &self.vectors[1][..],
            &self.vectors[2][..],
        ];
        let mut records = BTreeMap::new();
        for (key, page) in self.pages {
            let mut row = Record::new(page.stamp, (page.width, page.height));
            for (slot, tags) in [&mut row.haruka, &mut row.pixai, &mut row.merged]
                .into_iter()
                .zip(page.labels)
            {
                if let Some(tags) = tags {
                    let mut decoded = Vec::with_capacity(tags.len());
                    for (id, score, character) in tags {
                        let name = self.names.get(id).ok_or("Invalid tag identifier")?.clone();
                        decoded.push(Tag {
                            name,
                            score,
                            character,
                        });
                    }
                    *slot = Some(decoded);
                }
            }
            for ((slot, column), len) in [&mut row.base, &mut row.large, &mut row.identity]
                .into_iter()
                .zip(&mut columns)
                .zip(page.lengths)
            {
                *slot = column.get(..len).ok_or("Truncated embedding")?.to_vec();
                *column = &column[len..];
            }
            row.quality = page.quality;
            records.insert(key, row);
        }
        if columns.iter().any(|c| !c.is_empty()) {
            return Err("Unreferenced embedding values".into());
        }
        Ok(Shard {
            versions: self.versions,
            records,
        })
    }
}
