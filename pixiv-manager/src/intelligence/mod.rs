//! Optional offline indexing and retrieval. Inference is never part of provider search.
pub mod indexer;
pub mod library;
pub mod models;
pub mod runtime;
pub mod search;

use serde::{Deserialize, Serialize};
use std::{collections::BTreeMap, path::PathBuf};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize, clap::ValueEnum)]
#[serde(rename_all = "kebab-case")]
pub enum Pack {
    Haruka,
    Pixai,
    Base,
    Large,
    E5,
    Ccip,
    Cpu,
    Cuda,
    DirectMl,
    OpenVino,
    MigraphX,
    CoreMl,
    CudaLibraries,
    Compact,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize, clap::ValueEnum)]
pub enum Backend {
    #[default]
    Auto,
    Cpu,
    Cuda,
    DirectMl,
    OpenVino,
    MigraphX,
    CoreMl,
}

#[derive(
    Clone,
    Copy,
    Debug,
    Default,
    PartialOrd,
    Ord,
    PartialEq,
    Eq,
    Serialize,
    Deserialize,
    clap::ValueEnum,
)]
pub enum Quality {
    Fast,
    #[default]
    Balanced,
    Original,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Options {
    pub quality: Quality,
    pub backend: Backend,
    pub cpu_queries: bool,
    // TOML omits None; disabling semantic search must survive a restart.
    #[serde(default)]
    pub vision: Option<Pack>,
    pub tagging: bool,
    pub ensemble: bool,
    pub characters: bool,
    pub keywords: bool,
    pub automatic: bool,
}

impl Default for Options {
    fn default() -> Self {
        Self {
            quality: Quality::Balanced,
            backend: Backend::Auto,
            cpu_queries: false,
            vision: Some(Pack::Compact),
            tagging: false,
            ensemble: false,
            characters: false,
            keywords: false,
            automatic: false,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub struct PageKey {
    pub id: u64,
    pub page: usize,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Tag {
    pub name: String,
    pub score: f32,
    pub character: bool,
}

#[derive(Clone, Debug)]
pub struct Page {
    pub key: PageKey,
    pub path: PathBuf,
    pub width: u32,
    pub height: u32,
    pub tags: Vec<Tag>,
    pub embedding: Vec<f32>,
    pub identity: Vec<f32>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Edits {
    /// Manually added tags (true for character names).
    pub add: BTreeMap<String, bool>,
    pub remove: Vec<String>,
    pub references: Vec<String>,
}

#[derive(Debug, Default)]
pub struct Index {
    pub pages: Vec<Page>,
    /// Feed pages arrive in provider order. Local inventories stay sorted by key.
    pub feed_ranges: std::collections::HashMap<u64, std::ops::Range<usize>>,
    pub collection: indexer::collection::Collection,
    pub vision: Option<Pack>,
    pub ensemble: bool,
    pub edits: BTreeMap<PageKey, Edits>,
    pub keyword_vectors: Vec<(String, Vec<f32>)>,
    pub vocabulary: Vec<String>,
}

#[derive(Debug, Clone)]
pub struct Progress {
    pub stage: String,
    pub done: u64,
    pub total: u64,
}

#[derive(Debug, Clone, Serialize)]
pub struct Hit {
    pub key: PageKey,
    pub score: f32,
    pub matches: Vec<String>,
}

#[derive(Debug, Default, Clone, Serialize)]
pub struct Results {
    pub hits: Vec<Hit>,
    pub suggestions: Vec<String>,
}
