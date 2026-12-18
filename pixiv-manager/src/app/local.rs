use crate::intelligence::{
    library::{Correction, QuerySession},
    Edits, Index, Options, Pack, PageKey, Progress, Results,
};
use iced::widget::image::Handle;
use std::{
    collections::HashMap,
    path::PathBuf,
    sync::{
        atomic::{AtomicBool, AtomicU64, Ordering},
        Arc, Mutex,
    },
};

pub const PER_PAGE: usize = 20;

#[derive(Debug, Clone)]
pub enum Job {
    Load,
    Import(Option<PathBuf>),
    Export(PathBuf),
    Index { rebuild: bool },
    Install(Pack),
    Remove(Pack),
    Edit(PageKey, Edits),
}

#[derive(Debug, Clone)]
pub enum Action {
    Open,
    Manage,
    Back,
    PickGallery,
    Import,
    Export,
    GalleryPicked(Option<PathBuf>),
    Options(Options),
    Start(Job),
    Pause,
    Tick,
    Finished(u64, Result<Option<Arc<Index>>, String>),
    AutoIndex(u64),
    Input(String),
    Submit,
    Search(u64),
    Ranked(u64, Result<(Arc<Results>, Option<String>), String>),
    Require(String, bool),
    DropToken(usize),
    Browse(usize),
    Thumbnails(u64, Vec<(PageKey, Handle)>),
    InspectFirst(u64),
    Inspect(PageKey),
    Preview(PageKey, Result<Handle, String>),
    Similar(PageKey, bool),
    CorrectionText(String),
    Correct(Correction, String),
    Reveal,
}

#[derive(Clone, Default)]
pub struct State {
    pub open: bool,
    pub manage: bool,
    pub gallery: Option<PathBuf>,
    pub installed: Vec<Pack>,
    pub model_bytes: u64,
    pub index: Option<Arc<Index>>,
    pub query: String,
    pub results: Arc<Results>,
    pub suggestions: Vec<String>,
    pub note: Option<String>,
    pub error: Option<String>,
    pub ranking: bool,
    pub offset: usize,
    pub thumbnails: HashMap<PageKey, Handle>,
    pub selected: Option<PageKey>,
    pub preview: Option<Handle>,
    pub correction: String,
    pub reveal: bool,
    pub progress: Option<Progress>,
    pub job: Option<Job>,
    pub cancel: Arc<AtomicBool>,
    pub(crate) job_id: u64,
    pub(crate) updates: Arc<Mutex<Option<Progress>>>,
    pub(crate) query_id: Arc<AtomicU64>,
    pub(crate) thumbnail_id: Arc<AtomicU64>,
    pub(crate) session: Arc<Mutex<QuerySession>>,
    pub(crate) auto_id: u64,
    pub(crate) pending_auto: bool,
    pub(crate) pending_inspect: Option<u64>,
}

impl State {
    pub fn busy(&self) -> bool {
        self.job.is_some()
    }

    pub(crate) fn invalidate(&mut self) -> u64 {
        self.ranking = false;
        self.query_id.fetch_add(1, Ordering::Relaxed) + 1
    }

    pub fn hits(&self) -> &[crate::intelligence::Hit] {
        let start = self.offset.min(self.results.hits.len());
        &self.results.hits[start..(start + PER_PAGE).min(self.results.hits.len())]
    }
}
