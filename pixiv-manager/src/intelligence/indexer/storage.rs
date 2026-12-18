//! The cache is disposable; user corrections and reference labels are not.
//! Never include the latter in an index format migration or a rebuild.

use super::{models, AppPaths, Edits, Pack, PageKey, Tag};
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
    pub cache: PathBuf,
    pub edits: PathBuf,
    dir: PathBuf,
}

impl Store {
    pub fn open(paths: &AppPaths, gallery: &Path) -> Result<Option<Self>, String> {
        match gallery.symlink_metadata() {
            Err(e) if e.kind() == ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(format!("Cannot access gallery: {e}")),
            Ok(m) if !m.is_dir() => {
                return Err("Select a gallery directory, not a file or link".into())
            }
            Ok(_) => {}
        }
        let gallery = gallery
            .canonicalize()
            .map_err(|e| format!("Cannot resolve gallery: {e}"))?;
        let key = URL_SAFE_NO_PAD.encode(Sha256::digest(gallery.as_os_str().as_encoded_bytes()));
        let dir = paths.intelligence_dir().join("galleries").join(key);
        Ok(Some(Self {
            gallery,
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
        read(&self.edits, false)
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

/// Keep both encoder spaces independent and the *raw* tagger predictions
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
    pub base: Vec<f32>,
    pub large: Vec<f32>,
    pub identity: Vec<f32>,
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
            base: Vec::new(),
            large: Vec::new(),
            identity: Vec::new(),
        }
    }

    pub fn needs(&self, pack: Pack) -> bool {
        match pack {
            Pack::Haruka => self.haruka.is_none(),
            Pack::Pixai => self.merged.is_none(),
            Pack::Base => self.base.is_empty(),
            Pack::Large => self.large.is_empty(),
            Pack::Ccip => self.identity.is_empty(),
            _ => unreachable!(),
        }
    }
}
