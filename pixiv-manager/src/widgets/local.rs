use crate::{
    app::{
        local::{Action, Job, PER_PAGE},
        message::Message,
        query::split_tokens,
        state::AppState,
    },
    intelligence::{library::Correction, models, search, Backend, Options, Pack, PageKey},
    media::{native_id, provider_of},
    theme, ui,
    widgets::wrap::Wrap,
};
use iced::{
    widget::{column, container, image, row, text, Button, Column, Row, Space},
    Alignment, Element, Length,
};
use std::sync::atomic::Ordering;

pub const INPUT: &str = "local-search";
type El<'a> = Element<'a, Message>;

fn button<'a>(label: impl Into<String>, action: Action, enabled: bool) -> Button<'a, Message> {
    ui::button(text(label.into()).size(13))
        .padding([6, 10])
        .on_press_maybe(enabled.then_some(Message::Local(action)))
}

pub fn view(state: &AppState) -> El<'_> {
    let local = &state.local;
    let theme = theme::theme(state);
    let pages = local.index.as_ref().map_or(0, |i| i.pages.len());
    let heading = if local.manage {
        "Local AI"
    } else if local.selected.is_some() {
        "Illustration"
    } else {
        "Local Search"
    };
    let mut header = row![
        button("Back", Action::Back, true).style(ui::ghost),
        text(heading).size(21),
        Space::new().width(Length::Fill),
        text(format!("{pages} indexed pages"))
            .size(13)
            .color(theme::muted(&theme))
    ]
    .spacing(12)
    .align_y(Alignment::Center);
    if !local.manage {
        header = header.push(button("Models & indexing", Action::Manage, true));
    }
    let mut main = column![header]
        .spacing(12)
        .padding(18)
        .width(Length::Fill)
        .height(Length::Fill);
    if let Some(p) = &local.progress {
        let mut status = row![text(&p.stage).size(13)]
            .spacing(10)
            .align_y(Alignment::Center);
        if p.total > 0 {
            let fraction = (p.done as f32 / p.total as f32).min(1.0);
            status = status
                .push(
                    iced::widget::progress_bar(0.0..=1.0, fraction)
                        .girth(6)
                        .style(ui::progress),
                )
                .push(text(format!("{} / {}", p.done, p.total)).size(12));
        }
        if matches!(local.job, Some(Job::Index { .. } | Job::Install(_))) {
            let stopping = local.cancel.load(Ordering::Relaxed);
            status = status.push(button(
                if stopping { "Pausing…" } else { "Pause" },
                Action::Pause,
                !stopping,
            ));
        }
        main = main.push(status);
    }
    if let Some(error) = &local.error {
        main = main.push(
            container(text(error).size(13))
                .padding(8)
                .width(Length::Fill)
                .style(ui::error_banner),
        );
    }
    if let Some(note) = &local.note {
        main = main.push(text(note).size(13));
    }
    let body = if local.manage {
        manager(state)
    } else if let Some(key) = local.selected {
        detail(state, key)
    } else {
        gallery(state)
    };
    container(main.push(body)).style(ui::page).into()
}

fn toggle(
    label: &str,
    on: bool,
    options: &Options,
    enabled: bool,
    set: impl Fn(&mut Options, bool) + 'static,
) -> El<'static> {
    let mut check = ui::checkbox(on).label(label.to_owned()).text_size(13);
    if enabled {
        let opts = options.clone();
        check = check.on_toggle(move |value| {
            let mut changed = opts.clone();
            set(&mut changed, value);
            Message::Local(Action::Options(changed))
        });
    }
    check.into()
}

fn manager(state: &AppState) -> El<'_> {
    let local = &state.local;
    let opts = &state.settings.local_ai;
    let idle = !local.busy();
    let theme = theme::theme(state);
    let muted = theme::muted(&theme);
    let path = state
        .settings
        .gallery_path
        .clone()
        .unwrap_or_else(crate::core::default_gallery_dir);
    let controls = row![
        button("Choose gallery…", Action::PickGallery, idle),
        text(path.display().to_string())
            .size(13)
            .width(Length::Fill),
        button("Rebuild", Action::Start(Job::Index { rebuild: true }), idle),
        button(
            "Index / resume",
            Action::Start(Job::Index { rebuild: false }),
            idle
        )
        .style(ui::primary)
    ]
    .spacing(10)
    .align_y(Alignment::Center);
    let detected = crate::platform::inference::detected();
    let choices = std::iter::once(Backend::Auto)
        .chain(detected.iter().copied())
        .map(|backend| {
            let next = Options {
                backend,
                ..opts.clone()
            };
            button(format!("{backend:?}"), Action::Options(next), idle)
                .style(ui::chip(backend == opts.backend))
                .into()
        })
        .collect();
    let vision = [
        ("No image encoder", None),
        ("SigLIP 2 Base", Some(Pack::Base)),
        ("SigLIP 2 So400m", Some(Pack::Large)),
    ]
    .into_iter()
    .map(|(name, vision)| {
        let next = Options {
            vision,
            ..opts.clone()
        };
        button(name, Action::Options(next), idle)
            .style(ui::chip(opts.vision == vision))
            .into()
    })
    .collect();
    let mut body = column![
        controls,
        text("Indexing reads downloaded files only. Photos and queries stay on this device. Pausing keeps completed work.").size(13).color(muted),
        text("Inference device").size(16), Wrap::with_children(choices),
        text(format!("Detected: {detected:?}. Install one compatible runtime below. CUDA also needs the NVIDIA driver and CUDA libraries. Restart to switch runtimes.")).size(12).color(muted),
        toggle("Use CPU for searches even when indexing on GPU", opts.cpu_queries, opts, idle, |o,v| o.cpu_queries=v),
        text("Image search").size(16), Wrap::with_children(vision),
        Wrap::with_children(vec![
            toggle("Haruka tags", opts.tagging, opts, idle, |o,v| {o.tagging=v; if !v {o.ensemble=false; o.keywords=false;}}),
            toggle("Add PixAI", opts.ensemble, opts, idle && opts.tagging, |o,v| o.ensemble=v),
            toggle("CCIP character references", opts.characters, opts, idle, |o,v| o.characters=v),
            toggle("Multilingual E5 suggestions", opts.keywords, opts, idle && opts.tagging, |o,v| o.keywords=v),
            toggle("Index new downloads", opts.automatic, opts, idle, |o,v| o.automatic=v),
        ]).spacing(14.0),
        text(format!("Model library · {:.1} MB on disk", local.model_bytes as f64 / 1_000_000.)).size(16),
        text("Start with one runtime, Haruka and one SigLIP model. Update checks and repairs files against this release’s pinned versions.").size(12).color(muted),
    ].spacing(12).width(Length::Fill);
    for pack in models::packs() {
        let ready = local.installed.contains(&pack);
        let title = models::title(pack);
        let source = models::source(pack)
            .map(|(repo, license)| format!("{repo} · {license}"))
            .unwrap_or_else(|| {
                if pack == Pack::CudaLibraries {
                    "NVIDIA proprietary CUDA and cuDNN licenses apply".into()
                } else {
                    "ONNX Runtime · native libraries".into()
                }
            });
        let size = models::size(pack) as f64 / 1_000_000.;
        let mut entry = row![
            column![text(title).size(14), text(source).size(11).color(muted)]
                .spacing(3)
                .width(Length::Fill),
            text(if opts.selected(pack) { "Selected" } else { "" })
                .size(12)
                .color(theme::accent(&theme)),
            text(format!("{size:.0} MB")).size(12),
        ]
        .spacing(10)
        .align_y(Alignment::Center);
        if ready {
            entry = entry
                .push(text("Installed").size(12))
                .push(button("Remove", Action::Start(Job::Remove(pack)), idle).style(ui::ghost));
        }
        entry = entry.push(button(
            if ready { "Update / repair" } else { "Download" },
            Action::Start(Job::Install(pack)),
            idle,
        ));
        body = body.push(
            container(entry)
                .style(ui::card)
                .padding(10)
                .width(Length::Fill),
        );
    }
    if opts.characters {
        let imported = local
            .index
            .as_ref()
            .map_or(0, |i| i.collection.names().count());
        body = body.push(text(format!("Character collections · {imported} imported names")).size(16))
            .push(text("Import replaces the previous collection. Export shares only your marked CCIP descriptors and names, not images.").size(12).color(muted))
            .push(row![
                button("Import JSON…", Action::Import, idle),
                button("Export references…", Action::Export, idle),
                button("Clear imported", Action::Start(Job::Import(None)), idle && imported>0),
            ].spacing(8));
    }
    ui::scrollable(body.padding([4, 12]))
        .height(Length::Fill)
        .into()
}

fn gallery(state: &AppState) -> El<'_> {
    let local = &state.local;
    let theme = theme::theme(state);
    let muted = theme::muted(&theme);
    let count = local.results.hits.len();
    let search_box = ui::text_input(
        "Describe an illustration or enter local filters…",
        &local.query,
    )
    .id(iced::widget::Id::new(INPUT))
    .size(16)
    .padding(10)
    .on_input(|q| Message::Local(Action::Input(q)))
    .on_submit(Message::Local(Action::Submit));
    let mut body = column![
        row![search_box, button("Clear",Action::Input(String::new()),!local.query.is_empty()),button("Search", Action::Submit, !local.busy()).style(ui::primary)].spacing(8).align_y(Alignment::Center),
        text("Try a scene in English, Chinese or Japanese. Filters: auto:cat_ears  -auto:glasses  character:hatsune_miku  source:twitter  is:landscape").size(12).color(muted),
    ].spacing(8);
    if local.index.as_ref().map_or(true, |i| i.pages.is_empty()) {
        return body.push(container(column![text("No indexed illustrations yet").size(20),text("Choose your gallery, download the packs you want, then start indexing.").size(14),button("Set up Local AI", Action::Manage, true).style(ui::primary)].spacing(12).align_x(Alignment::Center)).center(Length::Fill)).into();
    }
    let tokens: Vec<El<'_>> = split_tokens(&local.query)
        .into_iter()
        .enumerate()
        .filter(|(_, s)| s.contains(':') || s.starts_with('-'))
        .map(|(i, s)| {
            button(format!("{s}  ×"), Action::DropToken(i), true)
                .style(ui::chip(true))
                .into()
        })
        .collect();
    if !tokens.is_empty() {
        body = body.push(Wrap::with_children(tokens));
    }
    if !local.suggestions.is_empty() {
        let chips = local
            .suggestions
            .iter()
            .take(5)
            .map(|tag| {
                row![
                    button(
                        format!("+ {}", search::display(tag)),
                        Action::Require(tag.clone(), false),
                        true
                    ),
                    button("−", Action::Require(tag.clone(), true), true).style(ui::ghost)
                ]
                .spacing(1)
                .into()
            })
            .collect();
        body = body.push(Wrap::with_children(chips));
    }
    let range = if local.ranking {
        "Searching…".to_owned()
    } else if count == 0 {
        "No matches".into()
    } else {
        format!(
            "{}–{} of {count} illustrations",
            local.offset + 1,
            (local.offset + PER_PAGE).min(count)
        )
    };
    body = body.push(
        row![
            text(range).size(14),
            Space::new().width(Length::Fill),
            button(
                "Previous",
                Action::Browse(local.offset.saturating_sub(PER_PAGE)),
                local.offset > 0
            ),
            button(
                "Next",
                Action::Browse(local.offset + PER_PAGE),
                local.offset + PER_PAGE < count
            )
        ]
        .spacing(8)
        .align_y(Alignment::Center),
    );
    if !local.reveal {
        return body
            .push(button(
                "Local files have no age ratings. Reveal images",
                Action::Reveal,
                true,
            ))
            .into();
    }
    let width = (state.window_size.0 - 62.).max(220.);
    let columns = ((width / state.settings.grid_size.max(160) as f32) as usize).clamp(1, 8);
    let size = ((width - 8. * (columns - 1) as f32) / columns as f32).floor();
    let mut grid = Column::new().spacing(8);
    for group in local.hits().chunks(columns) {
        let mut tiles = Row::new().spacing(8);
        for hit in group {
            let key = hit.key;
            let cover: El<'_> = if let Some(h) = local.thumbnails.get(&key) {
                image(h.clone())
                    .width(size - 12.)
                    .height(size * 0.75)
                    .content_fit(iced::ContentFit::Contain)
                    .into()
            } else {
                Space::new().width(size - 12.).height(size * 0.75).into()
            };
            let caption = format!(
                "{} #{} · p{}",
                provider_of(key.id).label(),
                native_id(key.id),
                key.page + 1
            );
            let why = hit
                .matches
                .iter()
                .take(2)
                .cloned()
                .collect::<Vec<_>>()
                .join(" · ");
            let card = ui::button(
                column![
                    cover,
                    text(caption).size(12),
                    text(why).size(11).color(muted)
                ]
                .spacing(3),
            )
            .width(size)
            .padding(6)
            .on_press(Message::Local(Action::Inspect(key)));
            tiles = tiles.push(
                iced::widget::mouse_area(card).on_right_press(Message::Local(Action::Inspect(key))),
            );
        }
        grid = grid.push(tiles);
    }
    body.push(ui::scrollable(grid).height(Length::Fill)).into()
}

fn detail(state: &AppState, key: PageKey) -> El<'_> {
    let local = &state.local;
    let Some(index) = &local.index else {
        return text("No index").into();
    };
    let Some(page) = index.page(key) else {
        return text("Page not indexed").into();
    };
    let list = index.post(key.id);
    let position = list.partition_point(|p| p.key.page < key.page);
    let idle = !local.busy();
    let cover: El<'_> = if !local.reveal {
        button("Reveal unrated image", Action::Reveal, true).into()
    } else if let Some(h) = &local.preview {
        image::viewer(h.clone())
            .width(Length::Fill)
            .height(Length::Fill)
            .into()
    } else {
        text("Loading preview…").into()
    };
    let page_controls = row![
        button(
            "Previous",
            Action::Inspect(list[position.saturating_sub(1)].key),
            position > 0
        ),
        text(format!(
            "Page {} · {} × {}",
            key.page + 1,
            page.width,
            page.height
        ))
        .size(13),
        button(
            "Next",
            Action::Inspect(list[(position + 1).min(list.len() - 1)].key),
            position + 1 < list.len()
        )
    ]
    .spacing(8)
    .align_y(Alignment::Center);
    let mut info = column![
        text(format!(
            "{} #{}",
            provider_of(key.id).label(),
            native_id(key.id)
        ))
        .size(17),
        page_controls,
        row![
            button(
                "Similar images",
                Action::Similar(key, false),
                !page.embedding.is_empty()
            ),
            button(
                "Similar characters",
                Action::Similar(key, true),
                !page.identity.is_empty()
            )
        ]
        .spacing(6),
        text("Correct tags or name a character").size(14),
        ui::text_input("Tag or character name", &local.correction)
            .on_input(|s| Message::Local(Action::CorrectionText(s)))
            .size(14),
    ]
    .spacing(9);
    let enabled = idle && !local.correction.trim().is_empty();
    let correct = |op| Action::Correct(op, local.correction.clone());
    info = info.push(Wrap::with_children(vec![
        button("Add tag", correct(Correction::Add), enabled).into(),
        button("Character", correct(Correction::Character), enabled).into(),
        button(
            "Set reference",
            correct(Correction::Reference),
            enabled && !page.identity.is_empty(),
        )
        .into(),
    ]));
    if let Some(edits) = index.edits.get(&key) {
        for tag in edits
            .references
            .iter()
            .chain(edits.remove.iter())
            .chain(edits.add.keys())
        {
            let action = if edits.references.contains(tag) {
                "Reference"
            } else if edits.remove.contains(tag) {
                "Hidden"
            } else {
                "Added"
            };
            info = info.push(button(
                format!("{action}: {tag} · Undo"),
                Action::Correct(Correction::Reset, tag.clone()),
                idle,
            ));
        }
    }
    info = info.push(text("Select a tag to require it. − excludes it, × rejects it. Scores are model confidence, not probabilities.").size(12));
    for tag in search::effective_tags(index, page) {
        let source = match index.edits.get(&key) {
            Some(e) if e.references.contains(&tag.name) => "reference".to_owned(),
            Some(e) if e.add.contains_key(&tag.name) => "manual".to_owned(),
            _ => format!("{:.2}", tag.score),
        };
        let label = format!(
            "{}{} · {source}",
            if tag.character { "Character: " } else { "" },
            search::display(&tag.name)
        );
        info = info.push(
            row![
                button(label, Action::Require(tag.name.clone(), false), true).width(Length::Fill),
                button("−", Action::Require(tag.name.clone(), true), true),
                button("×", Action::Correct(Correction::Remove, tag.name), idle).style(ui::ghost)
            ]
            .spacing(4),
        );
    }
    row![
        container(cover).center(Length::Fill),
        ui::scrollable(info.padding([2, 10]))
            .width((state.window_size.0 * 0.4).clamp(315., 480.))
            .height(Length::Fill)
    ]
    .spacing(12)
    .into()
}
