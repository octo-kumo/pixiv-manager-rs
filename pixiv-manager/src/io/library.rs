//! Ordered, generation-backed collections with legacy JSON import.
use super::blocks::{self, Collection};
use std::sync::{Arc, Mutex};

#[derive(Debug)]
pub struct Revision(Arc<Mutex<u64>>);
impl Clone for Revision {
    fn clone(&self) -> Self {
        Self(Arc::new(Mutex::new(
            *self.0.lock().unwrap_or_else(|poison| poison.into_inner()),
        )))
    }
}
impl Default for Revision {
    fn default() -> Self {
        Self(Arc::new(Mutex::new(u64::MAX)))
    }
}

use chrono::{DateTime, Utc};
use pixivj_rs::model::Illustration;
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

// ── Bookmark library ────────────────────────────────────────────────────

/// The full locally-mirrored bookmark list.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct BookmarkLibrary {
    #[serde(skip)]
    revision: Revision,
    pub illusts: Vec<Illustration>,
    /// When the library was last fully re-synced (used for periodic rebuilds).
    #[serde(default)]
    pub last_full_sync: Option<DateTime<Utc>>,
    /// The deepest pagination point reached by the last sync (the `next_url`
    /// after the last page actually merged). Lets a relaunch continue pulling
    /// old bookmarks past an interrupted run, while new bookmarks still stop
    /// early at the first page we already know. `None` = fully synced.
    #[serde(default)]
    pub cursor: Option<String>,
    /// The deepest Twitter likes cursor reached by the last sync (same role
    /// as `cursor` for the Twitter half of the library). `None` = done.
    #[serde(default)]
    pub twitter_cursor: Option<String>,
    /// O(1) membership index of every illust id, kept in sync with `illusts`
    /// by `merge`/`full_rebuild`/`load`. Not persisted (rebuilt on load).
    #[serde(skip, default)]
    ids: std::collections::HashSet<u64>,
}

impl Collection for BookmarkLibrary {
    type Row = Illustration;
    fn read_legacy(file: std::fs::File) -> Result<Self, String> {
        use std::io::{BufReader, Read, Seek};
        let mut input = BufReader::new(file);
        let array = input
            .by_ref()
            .bytes()
            .find(|b| !matches!(b, Ok(c) if c.is_ascii_whitespace()))
            .transpose()
            .map_err(|e| e.to_string())?
            == Some(b'[');
        input.rewind().map_err(|e| e.to_string())?;
        if array {
            let illusts: Vec<Illustration> =
                serde_json::from_reader(input).map_err(|e| e.to_string())?;
            Ok(Self {
                ids: illusts.iter().map(|w| w.id).collect(),
                illusts,
                ..Self::default()
            })
        } else {
            serde_json::from_reader(input).map_err(|e| e.to_string())
        }
    }
    type Header = (
        Vec<u64>,
        Option<DateTime<Utc>>,
        Option<String>,
        Option<String>,
    );
    fn header(&self) -> Self::Header {
        (
            self.illusts.iter().map(|w| w.id).collect(),
            self.last_full_sync,
            self.cursor.clone(),
            self.twitter_cursor.clone(),
        )
    }
    fn rows(&self) -> impl Iterator<Item = (u64, &Illustration)> {
        // Membership order is independent of immutable metadata blocks.
        let mut works: Vec<_> = self.illusts.iter().collect();
        works.sort_unstable_by_key(|w| w.id);
        works.into_iter().map(|i| (i.id, i))
    }
    fn revision(&self) -> Option<&Mutex<u64>> {
        Some(&self.revision.0)
    }
    fn restore(
        (order, last_full_sync, cursor, twitter_cursor): Self::Header,
        illusts: Vec<Illustration>,
    ) -> Result<Self, String> {
        if order.len() != illusts.len() {
            return Err("Bookmark count mismatch".into());
        }
        let mut records: std::collections::HashMap<_, _> =
            illusts.into_iter().map(|w| (w.id, w)).collect();
        let illusts: Vec<_> = order
            .into_iter()
            .map(|id| {
                records
                    .remove(&id)
                    .ok_or("Missing or duplicate bookmark ID")
            })
            .collect::<Result<_, _>>()?;
        Ok(Self {
            ids: illusts.iter().map(|i| i.id).collect(),
            illusts,
            last_full_sync,
            cursor,
            twitter_cursor,
            ..Self::default()
        })
    }
}

impl BookmarkLibrary {
    pub(crate) fn unavailable() -> Self {
        Self {
            revision: Revision(Arc::new(Mutex::new(u64::MAX - 1))),
            ..Self::default()
        }
    }
    pub fn try_load(path: &Path) -> Result<Self, String> {
        let paths = super::paths::AppPaths::discover();
        let source =
            if path == paths.bookmarks_file() && !path.try_exists().map_err(|e| e.to_string())? {
                paths.legacy_bookmarks_file()
            } else {
                path.to_owned()
            };
        Ok(blocks::load_from(path, &source)?.unwrap_or_else(|| Self {
            revision: Revision(Arc::new(Mutex::new(0))),
            ..Self::default()
        }))
    }
    pub fn load(path: &Path) -> Self {
        Self::try_load(path).unwrap_or_else(|e| {
            log::error!("Cannot open {}: {e}", path.display());
            Self::unavailable()
        })
    }
    pub fn save_atomic(&self, path: &Path) -> Result<(), String> {
        blocks::save(path, self)
    }

    /// Append new illusts, deduplicated by id, as the oldest entries.
    /// Returns the illusts that were actually new.
    pub fn merge(&mut self, new: Vec<Illustration>) -> Vec<Illustration> {
        let mut added = Vec::new();
        for illust in new {
            if self.ids.insert(illust.id) {
                self.illusts.push(illust.clone());
                added.push(illust);
            }
        }
        added
    }

    /// Record works the user just bookmarked as the most recent entries.
    /// Returns how many were new.
    pub fn prepend(&mut self, works: Vec<Illustration>) -> usize {
        let fresh: Vec<_> = works
            .into_iter()
            .filter(|w| self.ids.insert(w.id))
            .collect();
        let count = fresh.len();
        self.illusts.splice(0..0, fresh);
        count
    }

    /// Merge one page of a provider's bookmark list (newest first) and make
    /// the library agree with the order the provider has reported so far.
    /// Returns how many works were new. See [`Self::reconcile`].
    pub fn sync_page(&mut self, walk: &mut SyncWalk, page: Vec<Illustration>) -> usize {
        let page = walk.observe(page);
        self.reconcile(walk, page)
    }

    /// Apply a page that `walk` has already observed. Already-known works are
    /// redistributed over their own slots in provider order, so other
    /// providers' entries keep their places. A new work goes directly after
    /// the work the provider lists before it. Without one it is the newest
    /// bookmark (`from_top`); on a walk resumed from a checkpoint it goes
    /// before the first known work, else last. Safe to repeat on a freshly
    /// loaded library after a concurrent write. Returns how many were new.
    pub fn reconcile(&mut self, walk: &SyncWalk, page: Vec<Illustration>) -> usize {
        use std::collections::HashMap;
        enum Row {
            Old(usize),
            New(usize),
        }
        let mut fresh = HashMap::new();
        let mut added = Vec::new();
        for work in page {
            if !self.ids.contains(&work.id) && !fresh.contains_key(&work.id) {
                fresh.insert(work.id, added.len());
                added.push(Some(work));
            }
        }
        let count = fresh.len();
        // Runs of new works, keyed by the known work the provider lists first.
        let mut after: HashMap<Option<u64>, Vec<Row>> = HashMap::new();
        let mut anchor = None;
        let mut known = Vec::new();
        for &id in &walk.order {
            match fresh.remove(&id) {
                Some(new) => after.entry(anchor).or_default().push(Row::New(new)),
                // Skip works removed from the library since the walk saw them.
                None if self.ids.contains(&id) => {
                    anchor = Some(id);
                    known.push(id);
                }
                None => {}
            }
        }
        // Plan with indices; a library already in provider order is untouched.
        let rank: HashMap<u64, usize> = known.iter().enumerate().map(|(r, &id)| (id, r)).collect();
        let mut at = vec![None; known.len()];
        let mut slots = Vec::with_capacity(self.illusts.len());
        for (i, work) in self.illusts.iter().enumerate() {
            match rank.get(&work.id) {
                // A legacy duplicate keeps only its first copy.
                Some(&r) if at[r].is_some() => {}
                Some(&r) => {
                    at[r] = Some(i);
                    slots.push(None);
                }
                None => slots.push(Some(i)),
            }
        }
        let mut plan = Vec::with_capacity(slots.len() + count);
        let mut leading = after.remove(&None).unwrap_or_default();
        if walk.from_top {
            plan.append(&mut leading);
        }
        let mut next = known.iter().zip(at);
        for slot in slots {
            match slot {
                Some(i) => plan.push(Row::Old(i)),
                None => {
                    let Some((&id, Some(i))) = next.next() else {
                        continue;
                    };
                    // On a resumed walk, these precede the first known work.
                    plan.append(&mut leading);
                    plan.push(Row::Old(i));
                    plan.extend(after.remove(&Some(id)).unwrap_or_default());
                }
            }
        }
        plan.append(&mut leading);
        // Unreachable while `ids` mirrors `illusts`, but never drop new works.
        plan.extend(after.into_values().flatten());
        let unchanged = plan.len() == self.illusts.len()
            && plan
                .iter()
                .enumerate()
                .all(|(i, row)| matches!(row, Row::Old(j) if *j == i));
        if unchanged {
            return 0;
        }
        let mut old: Vec<_> = std::mem::take(&mut self.illusts)
            .into_iter()
            .map(Some)
            .collect();
        self.illusts = plan
            .into_iter()
            .filter_map(|row| match row {
                Row::Old(i) => old[i].take(),
                Row::New(i) => added[i].take(),
            })
            .collect();
        self.ids = self.illusts.iter().map(|w| w.id).collect();
        count
    }

    /// Whether every illust in `new` already exists (used to stop incremental
    /// syncs once we reach data we already know).
    pub fn all_known(&self, new: &[Illustration]) -> bool {
        !new.is_empty() && new.iter().all(|i| self.ids.contains(&i.id))
    }

    /// Whether an item is in the library.
    pub fn contains(&self, id: u64) -> bool {
        self.ids.contains(&id)
    }

    /// Remove an item (used by locally-managed providers such as Bilibili,
    /// where un-bookmarking must actually delete the entry). Returns whether
    /// it was present.
    pub fn remove(&mut self, id: u64) -> bool {
        if !self.ids.remove(&id) {
            return false;
        }
        self.illusts.retain(|i| i.id != id);
        true
    }

    /// Replace the whole library (full re-sync; drops removed bookmarks).
    pub fn full_rebuild(&mut self, all: Vec<Illustration>) {
        self.ids = all.iter().map(|i| i.id).collect();
        self.illusts = all;
        self.last_full_sync = Some(Utc::now());
        self.cursor = None;
        self.twitter_cursor = None;
    }
}

/// The provider order observed by one sync run, newest bookmark first.
#[derive(Debug, Default)]
pub struct SyncWalk {
    order: Vec<u64>,
    seen: std::collections::HashSet<u64>,
    /// The walk began at the provider's newest bookmark rather than at a
    /// checkpoint left by an interrupted sync.
    from_top: bool,
}
impl SyncWalk {
    pub fn new(from_top: bool) -> Self {
        Self {
            from_top,
            ..Self::default()
        }
    }

    /// Record a provider page. Returns the works this walk had not seen;
    /// pagination can repeat a work when the list shifts during a walk.
    pub fn observe(&mut self, page: Vec<Illustration>) -> Vec<Illustration> {
        let page: Vec<_> = page
            .into_iter()
            .filter(|w| self.seen.insert(w.id))
            .collect();
        self.order.extend(page.iter().map(|w| w.id));
        page
    }

    /// The `n` newest works seen so far.
    pub fn newest(&self, n: usize) -> &[u64] {
        &self.order[..n.min(self.order.len())]
    }
}

// ── Download job queue ──────────────────────────────────────────────────

/// A persistent queue of illust ids to download (for "download all").
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct DownloadQueue {
    /// Illust ids that have been enqueued but not yet completed.
    #[serde(skip)]
    pub revision: Revision,
    pub remaining: Vec<u64>,
    /// Total ids ever enqueued in this job (done = total - remaining.len()).
    /// Persisted so progress survives restarts.
    pub total: usize,
    /// Illust ids that permanently failed (deleted from Pixiv — HTTP 404/410),
    /// so a "download all" doesn't re-attempt them every run.
    #[serde(default)]
    pub failed: Vec<u64>,
}

impl Collection for DownloadQueue {
    type Row = u64;
    type Header = (usize, usize);
    fn header(&self) -> Self::Header {
        (self.total, self.remaining.len())
    }
    fn rows(&self) -> impl Iterator<Item = (u64, &u64)> {
        self.remaining
            .iter()
            .chain(&self.failed)
            .map(|id| (*id, id))
    }
    fn revision(&self) -> Option<&Mutex<u64>> {
        Some(&self.revision.0)
    }
    fn restore((total, n): Self::Header, mut remaining: Vec<u64>) -> Result<Self, String> {
        if n > remaining.len() {
            return Err("Queue length mismatch".into());
        }
        let failed = remaining.split_off(n);
        Ok(Self {
            remaining,
            total,
            failed,
            ..Self::default()
        })
    }
}
/// Queue operations are replayable against a newer revision if a CLI
/// process or a worker completed a batch during an edit.
pub fn edit_queue(edit: impl Fn(&mut DownloadQueue)) -> Result<DownloadQueue, String> {
    let path = download_queue_path();
    for _ in 0..8 {
        let mut queue = DownloadQueue::open(&path)?;
        edit(&mut queue);
        match queue.save_atomic(&path) {
            Ok(()) => return Ok(queue),
            Err(e) if e.starts_with("Collection changed on disk") => continue,
            Err(e) => return Err(e),
        }
    }
    Err("Queue busy. Retry the operation".into())
}
impl DownloadQueue {
    pub fn open(path: &Path) -> Result<Self, String> {
        Ok(blocks::load(path)?.unwrap_or_else(|| Self {
            revision: Revision(Arc::new(Mutex::new(0))),
            ..Self::default()
        }))
    }
    pub fn load(path: &Path) -> Option<Self> {
        blocks::load(path).unwrap_or_else(|e| {
            log::error!("Cannot open queue: {e}");
            None
        })
    }
    pub fn save_atomic(&self, path: &Path) -> Result<(), String> {
        blocks::save(path, self)
    }

    /// Add an id to the queue (returns false if it's already queued or is a
    /// known-permanently-failed id).
    pub fn enqueue(&mut self, id: u64) -> bool {
        if self.remaining.contains(&id) || self.failed.contains(&id) {
            return false;
        }
        self.remaining.push(id);
        self.total += 1;
        true
    }

    /// Mark an id as completed (removes it from the queue).
    pub fn mark_done(&mut self, id: u64) {
        self.remaining.retain(|&r| r != id);
    }

    /// Whether an id permanently failed (deleted) and should not be retried.
    pub fn is_failed(&self, id: u64) -> bool {
        self.failed.contains(&id)
    }

    /// Record a permanent failure (deleted illust) and drop it from the
    /// queue so future runs skip it.
    pub fn mark_failed(&mut self, id: u64) {
        self.remaining.retain(|&r| r != id);
        if !self.failed.contains(&id) {
            self.failed.push(id);
        }
    }

    /// Raise an item's priority: move it one slot earlier in the queue
    /// (earlier = downloaded sooner). Returns whether it moved.
    pub fn move_up(&mut self, id: u64) -> bool {
        let Some(pos) = self.remaining.iter().position(|&r| r == id) else {
            return false;
        };
        if pos == 0 {
            return false;
        }
        self.remaining.swap(pos, pos - 1);
        true
    }

    /// Lower an item's priority: move it one slot later in the queue.
    /// Returns whether it moved.
    pub fn move_down(&mut self, id: u64) -> bool {
        let Some(pos) = self.remaining.iter().position(|&r| r == id) else {
            return false;
        };
        if pos + 1 >= self.remaining.len() {
            return false;
        }
        self.remaining.swap(pos, pos + 1);
        true
    }

    /// Completed count.
    pub fn done(&self) -> usize {
        self.total.saturating_sub(self.remaining.len())
    }

    /// Whether every enqueued item has completed.
    pub fn is_finished(&self) -> bool {
        self.remaining.is_empty()
    }

    /// Progress fraction [0, 1].
    pub fn fraction(&self) -> f32 {
        if self.total == 0 {
            0.0
        } else {
            self.done() as f32 / self.total as f32
        }
    }
}

// ── Job status (UI-facing) ──────────────────────────────────────────────

/// Status of the bookmark library sync job.
#[derive(Debug, Clone, Default)]
pub struct SyncJobState {
    pub running: bool,
    /// Pages processed.
    pub done: usize,
    /// Total pages, when known (pagination makes this unknown until the end).
    pub total: Option<usize>,
    pub current: String,
    pub error: Option<String>,
}

/// Status of the download job (the shared, persistent queue).
#[derive(Debug, Clone, Default)]
pub struct DownloadJobState {
    pub running: bool,
    pub current: String,
    pub error: Option<String>,
    /// Illust ids currently downloading (in-memory; not persisted).
    pub in_flight: Vec<u64>,
}

// ── Shared paths ────────────────────────────────────────────────────────

/// Directory holding the local library and job state.
///
/// The location is owned by [`crate::io::paths::AppPaths`]; test builds get a
/// per-process temp directory (or whatever `PIXIV_MANAGER_CONFIG_DIR` says)
/// so `cargo test` can never touch real bookmarks.
pub fn library_dir() -> PathBuf {
    crate::io::paths::AppPaths::discover().library_dir()
}

pub fn bookmarks_library_path() -> PathBuf {
    crate::io::paths::AppPaths::discover().bookmarks_file()
}

pub fn download_queue_path() -> PathBuf {
    crate::io::paths::AppPaths::discover().download_queue_file()
}

#[cfg(test)]
mod tests {
    use super::*;
    use pixivj_rs::model::{Author, Illustration};

    fn illust(id: u64) -> Illustration {
        Illustration {
            id,
            title: Some(format!("t{}", id)),
            illust_type: None,
            image_urls: None,
            caption: None,
            restrict: None,
            user: Some(Author {
                id: 1,
                profile_image_urls: None,
                name: "a".into(),
                account: None,
                comment: None,
                is_followed: None,
            }),
            tags: vec![],
            tools: vec![],
            create_date: None,
            page_count: Some(1),
            width: None,
            height: None,
            sanity_level: None,
            x_restrict: None,
            series: None,
            meta_single_page: None,
            meta_pages: vec![],
            total_view: None,
            total_bookmarks: None,
            is_bookmarked: None,
            visible: None,
            is_muted: None,
            illust_ai_type: None,
            provider_data: None,
        }
    }

    #[test]
    fn library_merge_dedup() {
        let mut lib = BookmarkLibrary::default();
        assert_eq!(lib.merge(vec![illust(1), illust(2)]).len(), 2);
        assert_eq!(lib.merge(vec![illust(2), illust(3)]).len(), 1);
        assert_eq!(lib.illusts.len(), 3);
        assert!(lib.illusts.iter().any(|i| i.id == 1));
        assert!(lib.illusts.iter().any(|i| i.id == 3));
    }

    fn order(lib: &BookmarkLibrary) -> Vec<u64> {
        lib.illusts.iter().map(|w| w.id).collect()
    }
    fn page(ids: &[u64]) -> Vec<Illustration> {
        ids.iter().copied().map(illust).collect()
    }

    #[test]
    fn app_bookmarks_are_the_newest() {
        let mut lib = BookmarkLibrary::default();
        lib.merge(page(&[1, 2]));
        assert_eq!(lib.prepend(page(&[5, 1])), 1);
        assert_eq!(order(&lib), [5, 1, 2]);
        assert!(lib.contains(5));
    }

    #[test]
    fn sync_places_site_bookmarks_by_provider_order() {
        // 100+ are another provider's works; they keep their slots.
        let mut lib = BookmarkLibrary::default();
        lib.merge(page(&[3, 101, 2, 102, 1]));
        let mut walk = SyncWalk::new(true);
        // 9 was bookmarked on the site most recently, 8 between 3 and 2.
        assert_eq!(lib.sync_page(&mut walk, page(&[9, 3, 8])), 2);
        assert_eq!(order(&lib), [9, 3, 8, 101, 2, 102, 1]);
        // A page repeating a shifted item changes nothing twice.
        assert_eq!(lib.sync_page(&mut walk, page(&[8, 2, 1])), 0);
        assert_eq!(order(&lib), [9, 3, 8, 101, 2, 102, 1]);
    }

    #[test]
    fn reconcile_repeats_on_a_reloaded_library() {
        let mut walk = SyncWalk::new(true);
        let mut lib = BookmarkLibrary::default();
        lib.merge(page(&[3, 2, 1]));
        lib.sync_page(&mut walk, page(&[3, 2]));
        // Another writer saved first: the app bookmarked 7 and removed 2.
        let mut reloaded = lib.clone();
        reloaded.prepend(page(&[7]));
        reloaded.remove(2);
        let latest = walk.observe(page(&[6, 1]));
        assert_eq!(lib.reconcile(&walk, latest.clone()), 1);
        assert_eq!(reloaded.reconcile(&walk, latest), 1);
        assert_eq!(order(&reloaded), [7, 3, 6, 1]);
    }

    #[test]
    fn sync_repairs_appended_legacy_order() {
        // Earlier versions appended later bookmarks after the first sync.
        let mut lib = BookmarkLibrary::default();
        lib.merge(page(&[3, 2, 1, 101, 4, 5]));
        let mut walk = SyncWalk::new(true);
        for chunk in [&[5, 4][..], &[3, 2], &[1, 0]] {
            lib.sync_page(&mut walk, page(chunk));
        }
        assert_eq!(order(&lib), [5, 4, 3, 101, 2, 1, 0]);
        assert_eq!(lib.illusts.len(), lib.ids.len());
    }

    #[test]
    fn resumed_sync_keeps_unanchored_bookmarks_in_provider_order() {
        let mut lib = BookmarkLibrary::default();
        lib.merge(page(&[9, 101, 8]));
        let mut walk = SyncWalk::new(false);
        lib.sync_page(&mut walk, page(&[4, 3, 8, 2]));
        assert_eq!(order(&lib), [9, 101, 4, 3, 8, 2]);
        let mut lib = BookmarkLibrary::default();
        lib.merge(page(&[9]));
        lib.sync_page(&mut SyncWalk::new(false), page(&[4, 3]));
        assert_eq!(order(&lib), [9, 4, 3]);
    }

    #[test]
    fn library_all_known() {
        let mut lib = BookmarkLibrary::default();
        lib.merge(vec![illust(1), illust(2)]);
        assert!(lib.all_known(&[illust(1), illust(2)]));
        assert!(!lib.all_known(&[illust(1), illust(9)]));
        assert!(!lib.all_known(&[]));
    }

    #[test]
    fn library_save_load_roundtrip_atomic() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("bookmarks.json");
        let mut lib = BookmarkLibrary::default();
        lib.merge(vec![illust(42)]);
        lib.full_rebuild(vec![illust(7), illust(8)]);
        lib.save_atomic(&path).unwrap();

        let loaded = BookmarkLibrary::load(&path);
        assert_eq!(loaded.illusts.len(), 2);
        assert_eq!(loaded.illusts[0].id, 7);
        assert!(loaded.last_full_sync.is_some());
        // No stray temp files.
        assert!(!tmp.path().join("bookmarks.tmp").exists());
    }

    /// The library is rewritten on every bookmark and sync, so replacing an
    /// existing file repeatedly must keep working on every platform.
    #[test]
    fn library_survives_repeated_saves() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("bookmarks.json");
        for round in 1..=5u64 {
            let mut lib = BookmarkLibrary::default();
            lib.merge(vec![illust(round), illust(round + 100)]);
            lib.save_atomic(&path).unwrap();
            let loaded = BookmarkLibrary::load(&path);
            assert_eq!(loaded.illusts.len(), 2, "round {round}");
        }
    }

    /// Same for the persisted download queue.
    #[test]
    fn download_queue_survives_repeated_saves() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("download_queue.json");
        for round in 1..=5u64 {
            let mut q = DownloadQueue::default();
            q.enqueue(round);
            q.enqueue(round + 100);
            q.save_atomic(&path).unwrap();
            let loaded = DownloadQueue::load(&path).expect("queue readable");
            assert_eq!(loaded.remaining.len(), 2, "round {round}");
        }
    }

    #[test]
    fn library_load_missing_or_corrupt_is_empty() {
        let tmp = tempfile::tempdir().unwrap();
        assert!(BookmarkLibrary::load(&tmp.path().join("nope.json"))
            .illusts
            .is_empty());
        let bad = tmp.path().join("bad.json");
        std::fs::write(&bad, b"not json").unwrap();
        assert!(BookmarkLibrary::load(&bad).illusts.is_empty());
    }

    #[test]
    fn queue_enqueue_mark_done() {
        let mut q = DownloadQueue::default();
        assert!(q.enqueue(1));
        assert!(q.enqueue(2));
        assert!(!q.enqueue(1), "dedup");
        assert_eq!(q.total, 2);
        assert_eq!(q.done(), 0);
        q.mark_done(1);
        assert_eq!(q.done(), 1);
        assert_eq!(q.fraction(), 0.5);
        assert!(!q.remaining.contains(&1));
        assert!(!q.is_finished());
        q.mark_done(2);
        assert!(q.is_finished());
        assert_eq!(q.fraction(), 1.0);
    }

    #[test]
    fn queue_save_load_roundtrip() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("queue.json");
        let mut q = DownloadQueue::default();
        q.enqueue(5);
        q.enqueue(6);
        q.mark_done(5);
        q.save_atomic(&path).unwrap();
        let loaded = DownloadQueue::load(&path).unwrap();
        assert_eq!(loaded.remaining, vec![6]);
        assert_eq!(loaded.total, 2);
        assert_eq!(loaded.done(), 1);
    }

    #[test]
    fn queue_missing_load_is_none() {
        let tmp = tempfile::tempdir().unwrap();
        assert!(DownloadQueue::load(&tmp.path().join("none.json")).is_none());
    }

    #[test]
    fn queue_mark_failed_skips_future_enqueues() {
        let mut q = DownloadQueue::default();
        q.enqueue(1);
        q.enqueue(2);
        q.mark_failed(1); // e.g. deleted illust → permanent
        assert!(q.is_failed(1));
        assert!(!q.remaining.contains(&1), "failed id leaves the queue");
        // A later "download all" must not re-enqueue a failed id.
        assert!(!q.enqueue(1), "failed id is never re-enqueued");
        assert!(q.enqueue(3), "other ids still enqueue");
        assert_eq!(q.total, 3, "failed id still counts toward progress");
    }

    #[test]
    fn queue_move_up_down_reorders_priority() {
        let mut q = DownloadQueue::default();
        q.enqueue(1);
        q.enqueue(2);
        q.enqueue(3);
        // Move 3 up one slot.
        assert!(q.move_up(3));
        assert_eq!(q.remaining, vec![1, 3, 2]);
        // Move it up again → front.
        assert!(q.move_up(3));
        assert_eq!(q.remaining, vec![3, 1, 2]);
        // It can't move past the front.
        assert!(!q.move_up(3));
        assert_eq!(q.remaining, vec![3, 1, 2]);
        // Move 1 down.
        assert!(q.move_down(1));
        assert_eq!(q.remaining, vec![3, 2, 1]);
        // Last item can't move down.
        assert!(!q.move_down(1));
        // Unknown ids do nothing.
        assert!(!q.move_up(99));
        assert!(!q.move_down(99));
    }

    #[test]
    fn queue_failed_persists_roundtrip() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("queue.json");
        let mut q = DownloadQueue::default();
        q.enqueue(1);
        q.enqueue(2);
        q.mark_failed(2);
        q.save_atomic(&path).unwrap();
        let loaded = DownloadQueue::load(&path).unwrap();
        assert!(loaded.is_failed(2));
        assert!(!loaded.remaining.contains(&2));
        // Old queue files without the `failed` field load as empty.
        let path = tmp.path().join("legacy.json");
        std::fs::write(&path, r#"{"remaining":[5],"total":1}"#).unwrap();
        let legacy = DownloadQueue::load(&path).unwrap();
        assert!(legacy.failed.is_empty());
        assert_eq!(legacy.remaining, vec![5]);
    }
}
