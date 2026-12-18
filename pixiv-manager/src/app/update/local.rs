use super::settings;
use crate::{
    app::{
        local::{Action, Job, State},
        message::Message,
        query::split_tokens,
        state::AppState,
    },
    intelligence::{indexer, library::download_client, models, search, PageKey, Progress},
    io::paths::AppPaths,
};
use iced::{widget::image::Handle, Task};
use std::{
    path::PathBuf,
    sync::{atomic::Ordering, Arc},
    time::Duration,
};

fn gallery(state: &AppState) -> PathBuf {
    state
        .settings
        .gallery_path
        .clone()
        .unwrap_or_else(crate::core::default_gallery_dir)
}

fn refresh_packs(local: &mut State) {
    let paths = AppPaths::discover();
    local.installed = models::packs()
        .into_iter()
        .filter(|&p| models::installed(&paths, p))
        .collect();
    local.model_bytes = models::disk_usage(&paths);
}

fn issue(action: Action) -> Task<Message> {
    Task::done(Message::Local(action))
}

/// Coalesce a burst of downloads into one incremental pass. If the current pass
/// has already scanned the new file's directory, schedule another when it exits.
pub(super) fn downloaded(state: &mut AppState) -> Task<Message> {
    state.local.auto_id += 1;
    let id = state.local.auto_id;
    Task::perform(
        async {
            tokio::time::sleep(Duration::from_secs(3)).await;
        },
        move |_| Message::Local(Action::AutoIndex(id)),
    )
}

fn start(state: &mut AppState, job: Job) -> Task<Message> {
    let dir = gallery(state);
    let local = &mut state.local;
    if local.busy() {
        return Task::none();
    }
    if local.gallery.as_ref() != Some(&dir) {
        local.index = None;
        local.results = Arc::default();
        local.thumbnails.clear();
        local.selected = None;
        local.preview = None;
        local.gallery = Some(dir.clone());
    }
    local.invalidate();
    local.job_id += 1;
    local.job = Some(job.clone());
    local.cancel = Arc::default();
    local.updates = Arc::default();
    local.error = None;
    local.note = None;
    let label = match job {
        Job::Load => "Opening local index",
        Job::Edit(..) => "Saving correction",
        Job::Import(_) => "Updating character collection",
        Job::Export(_) => "Exporting character references",
        Job::Index { .. } => "Scanning gallery",
        Job::Install(p) | Job::Remove(p) => models::title(p),
    };
    local.progress = Some(Progress {
        stage: label.into(),
        done: 0,
        total: 0,
    });
    let (id, updates, cancel) = (local.job_id, local.updates.clone(), local.cancel.clone());
    let session = local.session.clone();
    let options = state.settings.local_ai.clone();
    let proxy = state.settings.proxy.clone();
    Task::perform(
        async move {
            let paths = AppPaths::discover();
            let progress = move |p| *updates.lock().unwrap_or_else(|e| e.into_inner()) = Some(p);
            // Drop the warmed text model before loading the vision/tagging graphs.
            if !matches!(job, Job::Edit(..)) {
                tokio::task::spawn_blocking(move || {
                    *session.lock().unwrap_or_else(|e| e.into_inner()) = Default::default();
                })
                .await
                .map_err(|e| e.to_string())?;
            }
            if let Job::Install(pack) = job {
                let client = download_client(proxy.as_deref())?;
                models::install(&paths, pack, &client, &cancel, progress).await?;
                return Ok(None);
            }
            tokio::task::spawn_blocking(move || {
                let index = match job {
                    Job::Index { rebuild } => {
                        indexer::run(&paths, &dir, &options, rebuild, &cancel, progress)?
                    }
                    Job::Load => indexer::load(&paths, &dir, &options)?,
                    Job::Import(path) => {
                        indexer::collection::import(&paths, &dir, path.as_deref())?;
                        indexer::load(&paths, &dir, &options)?
                    }
                    Job::Export(path) => {
                        let index = indexer::load(&paths, &dir, &options)?;
                        indexer::collection::export(&index, &path)?;
                        index
                    }
                    Job::Edit(key, edits) => {
                        indexer::edit(&paths, &dir, key, &edits)?;
                        indexer::load(&paths, &dir, &options)?
                    }
                    Job::Remove(pack) => {
                        models::uninstall(&paths, pack)?;
                        return Ok(None);
                    }
                    Job::Install(_) => unreachable!(),
                };
                Ok(Some(Arc::new(index)))
            })
            .await
            .map_err(|e| e.to_string())?
        },
        move |out| Message::Local(Action::Finished(id, out)),
    )
}

fn finished(
    state: &mut AppState,
    id: u64,
    result: Result<Option<Arc<crate::intelligence::Index>>, String>,
) -> Task<Message> {
    let dir = gallery(state);
    let local = &mut state.local;
    if id != local.job_id || !local.busy() {
        return Task::none();
    }
    let job = local.job.take();
    local.progress = None;
    refresh_packs(local);
    if local.gallery.as_ref() != Some(&dir) {
        local.index = None;
        if local.open {
            return start(state, Job::Load);
        }
        return Task::none();
    }
    match result {
        Ok(Some(index)) => {
            if matches!(job, Some(Job::Edit(..))) {
                local.correction.clear();
            }
            if local.selected.is_some_and(|key| index.page(key).is_none()) {
                local.selected = None;
                local.preview = None;
            }
            local.thumbnails.clear();
            local.index = Some(index);
        }
        Ok(None) => {
            local.note =
                Some("Model files updated. Restart before switching native runtimes.".into());
        }
        Err(error) => {
            local.error = Some(error);
            local.pending_auto = false;
            local.pending_inspect = None;
            return Task::none();
        }
    }
    if std::mem::take(&mut local.pending_auto) && state.settings.local_ai.automatic {
        return start(state, Job::Index { rebuild: false });
    }
    if local.open {
        if let Some(id) = local.pending_inspect.take() {
            if let Some(key) = local
                .index
                .as_ref()
                .and_then(|i| i.post(id).first())
                .map(|p| p.key)
            {
                return inspect(local, key);
            }
            local.error =
                Some("This post has not been indexed. Update the index in Local AI.".into());
            return Task::none();
        }
        if !local.manage {
            return submit(local);
        }
    }
    Task::none()
}

fn submit(local: &mut State) -> Task<Message> {
    let id = local.invalidate();
    issue(Action::Search(id))
}

fn rank(state: &mut AppState, id: u64) -> Task<Message> {
    let local = &mut state.local;
    if local.busy() || !local.open || id != local.query_id.load(Ordering::Relaxed) {
        return Task::none();
    }
    let Some(index) = local.index.clone() else {
        return Task::none();
    };
    local.ranking = true;
    local.error = None;
    local.note = None;
    let query = local.query.clone();
    let token = local.query_id.clone();
    let session = local.session.clone();
    let backend = state.settings.local_ai.query_backend();
    Task::perform(
        async move {
            tokio::task::spawn_blocking(move || {
                let mut session = session.lock().unwrap_or_else(|e| e.into_inner());
                if token.load(Ordering::Relaxed) != id {
                    return Ok((Arc::default(), None));
                }
                session
                    .run(&AppPaths::discover(), backend, &index, &query)
                    .map(|(r, note)| (Arc::new(r), note))
            })
            .await
            .map_err(|e| e.to_string())?
        },
        move |result| Message::Local(Action::Ranked(id, result)),
    )
}

fn decode(path: &std::path::Path, edge: u32) -> Result<Handle, String> {
    let mut image = image::ImageReader::open(path)
        .map_err(|e| e.to_string())?
        .with_guessed_format()
        .map_err(|e| e.to_string())?
        .decode()
        .map_err(|e| e.to_string())?;
    if image.width().max(image.height()) > edge {
        image = image.thumbnail(edge, edge);
    }
    Ok(Handle::from_rgba(
        image.width(),
        image.height(),
        image.into_rgba8().into_raw(),
    ))
}

fn browse(local: &mut State, offset: usize) -> Task<Message> {
    let Some(index) = local.index.clone() else {
        return Task::none();
    };
    local.offset = if offset >= local.results.hits.len() {
        0
    } else {
        offset
    };
    let keys: Vec<_> = local.hits().iter().map(|h| h.key).collect();
    local.thumbnails.retain(|key, _| keys.contains(key));
    let token = local.thumbnail_id.clone();
    let id = token.fetch_add(1, Ordering::Relaxed) + 1;
    let mut tasks = Vec::new();
    for chunk in keys.chunks(5) {
        let files: Vec<_> = chunk
            .iter()
            .filter(|key| !local.thumbnails.contains_key(key))
            .filter_map(|&key| index.page(key).map(|p| (key, p.path.clone())))
            .collect();
        if files.is_empty() {
            continue;
        }
        let token = token.clone();
        tasks.push(Task::perform(
            async move {
                tokio::task::spawn_blocking(move || {
                    files
                        .into_iter()
                        .take_while(|_| token.load(Ordering::Relaxed) == id)
                        .filter_map(|(key, path)| decode(&path, 360).ok().map(|h| (key, h)))
                        .collect()
                })
                .await
                .unwrap_or_default()
            },
            move |out| Message::Local(Action::Thumbnails(id, out)),
        ));
    }
    Task::batch(tasks)
}

fn inspect(local: &mut State, key: PageKey) -> Task<Message> {
    let Some(page) = local.index.as_ref().and_then(|index| index.page(key)) else {
        return Task::none();
    };
    let path = page.path.clone();
    local.selected = Some(key);
    local.preview = None;
    local.correction.clear();
    local.error = None;
    Task::perform(
        async move {
            tokio::task::spawn_blocking(move || decode(&path, 2560))
                .await
                .map_err(|e| e.to_string())?
        },
        move |result| Message::Local(Action::Preview(key, result)),
    )
}

pub(super) fn handle(state: &mut AppState, action: Action) -> Task<Message> {
    let local = &mut state.local;
    match action {
        Action::Open | Action::Manage | Action::InspectFirst(_) => {
            local.open = true;
            local.manage = matches!(action, Action::Manage);
            local.selected = None;
            local.preview = None;
            local.reveal = !state.settings.blur_r18;
            local.pending_inspect = if let Action::InspectFirst(id) = action {
                Some(id)
            } else {
                None
            };
            refresh_packs(local);
            if local.busy() {
                return Task::none();
            }
            start(state, Job::Load)
        }
        Action::Back => {
            if local.selected.take().is_some() {
                local.preview = None;
                local.error = None;
                if local.results.hits.is_empty() {
                    return submit(local);
                }
            } else if local.manage {
                local.manage = false;
                if !local.busy() {
                    return start(state, Job::Load);
                }
            } else {
                local.open = false;
                local.invalidate();
                local.pending_inspect = None;
                local.thumbnail_id.fetch_add(1, Ordering::Relaxed);
                local.thumbnails.clear();
                let session = std::mem::take(&mut local.session);
                return Task::perform(
                    async move {
                        let _ = tokio::task::spawn_blocking(move || drop(session)).await;
                    },
                    |_| Message::Noop,
                );
            }
            Task::none()
        }
        Action::Import | Action::Export if !local.busy() => {
            let export = matches!(action, Action::Export);
            Task::perform(
                async move {
                    let dialog =
                        rfd::AsyncFileDialog::new().add_filter("CCIP characters", &["json"]);
                    if export {
                        dialog
                            .set_file_name("characters.json")
                            .save_file()
                            .await
                            .map(|f| Job::Export(f.path().to_owned()))
                    } else {
                        dialog
                            .pick_file()
                            .await
                            .map(|f| Job::Import(Some(f.path().to_owned())))
                    }
                },
                |job| job.map_or(Message::Noop, |j| Message::Local(Action::Start(j))),
            )
        }
        Action::PickGallery if !local.busy() => Task::perform(
            async {
                rfd::AsyncFileDialog::new()
                    .pick_folder()
                    .await
                    .map(|p| p.path().to_owned())
            },
            |path| Message::Local(Action::GalleryPicked(path)),
        ),
        Action::GalleryPicked(Some(path)) if !local.busy() => {
            state.settings.gallery_path = Some(path);
            settings::mark_config_dirty(state);
            Task::batch([
                settings::schedule_config_flush(),
                Task::done(Message::RefreshDownloaded),
                start(state, Job::Load),
            ])
        }
        Action::Options(options) if !local.busy() => {
            state.settings.local_ai = options;
            settings::mark_config_dirty(state);
            settings::schedule_config_flush()
        }
        Action::Start(job) => start(state, job),
        Action::Pause => {
            local.cancel.store(true, Ordering::Relaxed);
            local.pending_auto = false;
            local.auto_id += 1;
            if matches!(local.job, Some(Job::Index { .. })) && state.settings.local_ai.automatic {
                state.settings.local_ai.automatic = false;
                settings::mark_config_dirty(state);
                return settings::schedule_config_flush();
            }
            Task::none()
        }
        Action::Tick => {
            if let Some(p) = local
                .updates
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .take()
            {
                local.progress = Some(p);
            }
            Task::none()
        }
        Action::Finished(id, result) => finished(state, id, result),
        Action::AutoIndex(id) if state.settings.local_ai.automatic && local.auto_id == id => {
            if local.busy() {
                local.pending_auto = true;
                return Task::none();
            }
            start(state, Job::Index { rebuild: false })
        }
        Action::Input(text) => {
            local.query = text;
            let id = local.invalidate();
            local.suggestions = local
                .index
                .as_ref()
                .map(|i| search::suggest(i, &local.query))
                .unwrap_or_default();
            Task::perform(
                async {
                    tokio::time::sleep(Duration::from_millis(250)).await;
                },
                move |_| Message::Local(Action::Search(id)),
            )
        }
        Action::Submit => submit(local),
        Action::Search(id) => rank(state, id),
        Action::Ranked(id, result) if id == local.query_id.load(Ordering::Relaxed) => {
            local.ranking = false;
            match result {
                Ok((results, note)) => {
                    local.note = note;
                    let mut suggestions = results.suggestions.clone();
                    if let Some(index) = &local.index {
                        for tag in search::suggest(index, &local.query) {
                            if !suggestions.contains(&tag) {
                                suggestions.push(tag);
                            }
                        }
                    }
                    local.suggestions = suggestions;
                    local.results = results;
                    browse(local, 0)
                }
                Err(e) => {
                    local.results = Arc::default();
                    local.error = Some(e);
                    Task::none()
                }
            }
        }
        Action::Require(tag, exclude) => {
            let mut tokens = split_tokens(&local.query);
            let mut name = "auto";
            let mut negative = exclude;
            if local.selected.is_none() && !local.query.ends_with(char::is_whitespace) {
                if let Some(last) = tokens.last() {
                    let body = last.trim_start_matches(['-', '+']);
                    if let Some((kind, prefix)) = body.split_once(':') {
                        if matches!(kind, "auto" | "character")
                            && !prefix.is_empty()
                            && tag.starts_with(&search::canonical(prefix))
                        {
                            if kind == "character" {
                                name = "character";
                            }
                            negative |= last.starts_with('-');
                            tokens.pop();
                        }
                    }
                }
            }
            let token = format!(
                "{}{name}:{}",
                if negative { "-" } else { "" },
                tag.replace(' ', "_")
            );
            if !tokens.contains(&token) {
                tokens.push(token);
            }
            local.query = tokens.join(" ");
            local.selected = None;
            local.preview = None;
            submit(local)
        }
        Action::DropToken(i) => {
            let mut tokens = split_tokens(&local.query);
            if i < tokens.len() {
                tokens.remove(i);
            }
            local.query = tokens.join(" ");
            submit(local)
        }
        Action::Browse(offset) => browse(local, offset),
        Action::Thumbnails(id, batch) if id == local.thumbnail_id.load(Ordering::Relaxed) => {
            local.thumbnails.extend(batch);
            Task::none()
        }
        Action::Inspect(key) => inspect(local, key),
        Action::Preview(key, result) if local.selected == Some(key) => {
            match result {
                Ok(h) => local.preview = Some(h),
                Err(e) => local.error = Some(e),
            }
            Task::none()
        }
        Action::Similar(key, character) => {
            local.query = format!(
                "{}:{}:{}",
                if character { "identity" } else { "similar" },
                key.id,
                key.page
            );
            local.selected = None;
            local.preview = None;
            submit(local)
        }
        Action::CorrectionText(value) => {
            local.correction = value;
            Task::none()
        }
        Action::Correct(op, tag) if !local.busy() => {
            let (Some(index), Some(key)) = (&local.index, local.selected) else {
                return Task::none();
            };
            match index.correction(key, op, &tag) {
                Ok(edits) => start(state, Job::Edit(key, edits)),
                Err(e) => {
                    local.error = Some(e);
                    Task::none()
                }
            }
        }
        Action::Reveal => {
            local.reveal = true;
            Task::none()
        }
        _ => Task::none(),
    }
}
