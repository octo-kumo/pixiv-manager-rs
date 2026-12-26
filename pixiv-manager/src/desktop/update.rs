//! Prompt for new releases and let the user install them in place.
use super::*;
use chrome::{caption, row};
use gpui_kit::component::switch::Switch;
use pixiv_manager::update::{self, Release, VERSION};
use std::{path::PathBuf, time::Duration};

const CHECK_INTERVAL: Duration = Duration::from_secs(12 * 60 * 60);

#[derive(Default)]
pub(super) enum State {
    #[default]
    Idle,
    Checking,
    Current,
    Available(Release),
    Installing(Release),
    /// Installed. The new version starts with the next launch.
    Ready(String),
    /// With a release, the installation failed and can be retried.
    Failed(String, Option<Release>),
}

#[derive(Default)]
pub(super) struct Updates {
    pub state: State,
    /// "Later" closes the prompt until the next launch.
    postponed: Option<String>,
    program: Option<PathBuf>,
    cancel: Arc<AtomicBool>,
    progress: Arc<Mutex<Option<intelligence::Progress>>>,
}

impl Updates {
    fn busy(&self) -> bool {
        matches!(
            self.state,
            State::Checking | State::Installing(_) | State::Ready(_)
        )
    }

    fn progress(&self) -> String {
        match &*self.progress.lock().unwrap() {
            Some(p) if p.total > 0 && p.stage.starts_with("Downloading") => {
                format!("Downloading · {}%", p.done * 100 / p.total)
            }
            Some(p) if p.stage == "Installing" => "Installing…".into(),
            _ => "Preparing…".into(),
        }
    }

    /// Apply the result of a check. Automatic checks fail silently and
    /// respect a skipped version.
    fn checked(
        &mut self,
        result: Result<Option<Release>, String>,
        manual: bool,
        skipped: Option<&str>,
    ) {
        self.state = match result {
            Ok(Some(release)) if manual || skipped != Some(&release.version) => {
                if manual {
                    self.postponed = None;
                }
                State::Available(release)
            }
            Ok(Some(_)) => State::Idle,
            Ok(None) => State::Current,
            Err(e) if manual => State::Failed(e, None),
            Err(e) => {
                log::info!("{e}");
                State::Idle
            }
        };
    }

    fn prompts(&self) -> bool {
        match &self.state {
            State::Available(release) => self.postponed.as_ref() != Some(&release.version),
            State::Installing(_) | State::Ready(_) | State::Failed(_, Some(_)) => true,
            _ => false,
        }
    }
}

impl Desktop {
    /// Check once the settings are known, then twice a day.
    pub(super) fn watch_updates(&mut self, cx: &mut Context<Self>) {
        let Some(program) = update::installed_program() else {
            return;
        };
        self.updates.program = Some(program.clone());
        cx.background_executor()
            .spawn(async move { update::clean_up(&program) })
            .detach();
        cx.spawn(async move |this, cx| loop {
            if this
                .update(cx, |d, cx| {
                    if d.preferences.check_updates {
                        d.check_updates(false, cx)
                    }
                })
                .is_err()
            {
                break;
            }
            cx.background_executor().timer(CHECK_INTERVAL).await;
        })
        .detach();
    }

    fn check_updates(&mut self, manual: bool, cx: &mut Context<Self>) {
        // Keep a prompt that is waiting for an answer.
        if self.updates.busy() || (!manual && self.updates.prompts()) {
            return;
        }
        self.updates.state = State::Checking;
        cx.notify();
        let proxy = self.preferences.proxy.clone();
        cx.spawn(async move |this, cx| {
            let result = cx
                .background_executor()
                .spawn(async move { feeds::runtime().block_on(update::check(proxy.as_deref())) })
                .await;
            let _ = this.update(cx, |d, cx| {
                let skipped = d.preferences.skipped_update.clone();
                d.updates.checked(result, manual, skipped.as_deref());
                cx.notify()
            });
        })
        .detach();
    }

    fn install_update(&mut self, release: Release, cx: &mut Context<Self>) {
        let Some(program) = self.updates.program.clone() else {
            return;
        };
        if self.updates.busy() {
            return;
        }
        let cancel = Arc::new(AtomicBool::new(false));
        let progress = Arc::new(Mutex::new(None));
        self.updates.cancel = cancel.clone();
        self.updates.progress = progress.clone();
        self.updates.state = State::Installing(release.clone());
        cx.notify();
        let proxy = self.preferences.proxy.clone();
        let job = cx.background_executor().spawn(async move {
            let report = |p| *progress.lock().unwrap() = Some(p);
            feeds::runtime()
                .block_on(update::install(
                    &release,
                    &program,
                    proxy.as_deref(),
                    &cancel,
                    report,
                ))
                .map(|()| release.version.clone())
                .map_err(|e| (e, cancel.load(Ordering::Relaxed), release))
        });
        cx.spawn(async move |this, cx| {
            let result = job.await;
            let _ = this.update(cx, |d, cx| {
                d.updates.state = match result {
                    Ok(version) => State::Ready(version),
                    Err((_, true, release)) => State::Available(release),
                    Err((e, false, release)) => State::Failed(e, Some(release)),
                };
                cx.notify()
            });
        })
        .detach();
        cx.spawn(async move |this, cx| loop {
            cx.background_executor()
                .timer(Duration::from_millis(200))
                .await;
            let installing = this.update(cx, |d, cx| {
                cx.notify();
                matches!(d.updates.state, State::Installing(_))
            });
            if !installing.unwrap_or(false) {
                break;
            }
        })
        .detach();
    }

    fn restart_updated(&mut self, cx: &mut Context<Self>) {
        // The new process reads the settings as soon as this one exits.
        if let Err(e) = self.changes.flush() {
            self.notice = format!("Could not save settings: {e}");
            cx.notify();
            return;
        }
        // The running program was renamed or unlinked, so its own path is stale.
        if let Some(program) = self.updates.program.clone() {
            cx.set_restart_path(program);
            cx.restart();
        }
    }

    /// The actions that fit the current state, shared by both places.
    fn update_actions(&self, cx: &Context<Self>) -> Vec<Button> {
        let install = |label, release: &Release, cx: &Context<Self>| {
            let release = release.clone();
            Button::new("install-update")
                .small()
                .primary()
                .label(label)
                .on_click(cx.listener(move |d, _, _, cx| d.install_update(release.clone(), cx)))
        };
        let notes = |release: &Release| {
            let page = release.page.clone();
            Button::new("release-notes")
                .small()
                .ghost()
                .label("What's new")
                .on_click(move |_, _, cx| cx.open_url(&page))
        };
        match &self.updates.state {
            State::Available(release) => vec![notes(release), install("Update now", release, cx)],
            State::Failed(_, Some(release)) => {
                vec![notes(release), install("Try again", release, cx)]
            }
            State::Installing(_) => vec![Button::new("cancel-update")
                .small()
                .ghost()
                .label("Cancel")
                .on_click(
                    cx.listener(|d, _, _, _| d.updates.cancel.store(true, Ordering::Relaxed)),
                )],
            State::Ready(_) => vec![Button::new("restart-update")
                .small()
                .primary()
                .label("Restart now")
                .on_click(cx.listener(|d, _, _, cx| d.restart_updated(cx)))],
            _ => vec![],
        }
    }

    fn update_message(&self) -> String {
        match &self.updates.state {
            State::Idle => String::new(),
            State::Checking => "Checking for updates…".into(),
            State::Current => "You have the latest version.".into(),
            State::Available(release) => format!("Version {} is available.", release.version),
            State::Installing(release) => {
                format!("Version {} · {}", release.version, self.updates.progress())
            }
            State::Ready(version) => format!("Version {version} is installed. Restart to use it."),
            State::Failed(e, _) => e.clone(),
        }
    }

    /// A card over the gallery's corner.
    pub(super) fn update_prompt(&self, cx: &Context<Self>) -> Option<Div> {
        if !self.updates.prompts() {
            return None;
        }
        let mut dismiss = row().gap_1().flex_1();
        if let State::Available(release) | State::Failed(_, Some(release)) = &self.updates.state {
            let (later, skip) = (release.version.clone(), release.version.clone());
            dismiss = dismiss
                .child(
                    Button::new("later-update")
                        .small()
                        .ghost()
                        .label("Later")
                        .on_click(cx.listener(move |d, _, _, cx| {
                            d.updates.postpone(later.clone());
                            cx.notify()
                        })),
                )
                .child(
                    Button::new("skip-update")
                        .small()
                        .ghost()
                        .label("Skip version")
                        .on_click(cx.listener(move |d, _, _, cx| {
                            d.updates.state = State::Idle;
                            let version = skip.clone();
                            d.change(
                                "skipped-update",
                                move |s| s.skipped_update = Some(version.clone()),
                                cx,
                            )
                        })),
                );
        }
        Some(
            div()
                .absolute()
                .right_4()
                .bottom_4()
                .w(px(400.))
                .max_w_full()
                .p_3()
                .gap_2()
                .flex()
                .flex_col()
                .rounded_lg()
                .shadow_lg()
                .border_1()
                .border_color(cx.theme().border)
                .bg(cx.theme().background)
                .text_sm()
                // Clicks must not reach the artwork below.
                .occlude()
                .child(
                    div()
                        .font_weight(FontWeight::SEMIBOLD)
                        .child(self.update_message()),
                )
                .child(caption(format!("Running version: {VERSION}"), cx))
                .child(
                    row()
                        .gap_1()
                        .child(dismiss)
                        .children(self.update_actions(cx)),
                ),
        )
    }

    pub(super) fn update_settings(&self, cx: &Context<Self>) -> Div {
        let supported = self.updates.program.is_some();
        let message = if supported {
            self.update_message()
        } else {
            "This copy does not update itself. Only release builds for Linux and Windows do.".into()
        };
        let mut status = options::field(
            "Version",
            &[VERSION.to_owned(), message]
                .into_iter()
                .filter(|s| !s.is_empty())
                .collect::<Vec<_>>()
                .join(" · "),
            cx,
        );
        if supported {
            let actions = self.update_actions(cx);
            if actions.is_empty() {
                status = status.child(
                    Button::new("check-updates")
                        .small()
                        .label("Check now")
                        .loading(matches!(self.updates.state, State::Checking))
                        .on_click(cx.listener(|d, _, _, cx| d.check_updates(true, cx))),
                );
            }
            status = status.child(row().gap_1().children(actions));
        }
        div().child(status).when(supported, |d| {
            d.child(
                options::field(
                    "Check automatically",
                    "Ask GitHub for a new release at startup and twice a day.",
                    cx,
                )
                .child(
                    Switch::new("check-updates-automatically")
                        .small()
                        .accessibility_label("Check for updates automatically")
                        .color(chrome::accent(cx))
                        .checked(self.preferences.check_updates)
                        .on_click(cx.listener(|d, on: &bool, _, cx| {
                            let on = *on;
                            d.change("check-updates", move |s| s.check_updates = on, cx)
                        })),
                ),
            )
        })
    }
}

impl Updates {
    fn postpone(&mut self, version: String) {
        if let State::Failed(_, Some(release)) = &self.state {
            self.state = State::Available(release.clone());
        }
        self.postponed = Some(version);
    }
}

#[cfg(test)]
mod tests {
    use super::{Release, State, Updates};

    fn release(version: &str) -> Release {
        Release::fixture(version)
    }

    #[test]
    fn automatic_checks_prompt_once_and_respect_skipped_versions() {
        let mut updates = Updates::default();
        updates.checked(Ok(Some(release("9.0.0"))), false, Some("9.0.0"));
        assert!(!updates.prompts());
        updates.checked(Ok(Some(release("9.0.1"))), false, Some("9.0.0"));
        assert!(updates.prompts());

        // "Later" hides this version until the next launch, not a newer one.
        updates.postpone("9.0.1".into());
        updates.checked(Ok(Some(release("9.0.1"))), false, None);
        assert!(!updates.prompts());
        updates.checked(Ok(Some(release("9.0.2"))), false, None);
        assert!(updates.prompts());

        // Asking explicitly always shows the answer.
        updates.postpone("9.0.2".into());
        updates.checked(Ok(Some(release("9.0.2"))), true, Some("9.0.2"));
        assert!(updates.prompts());
    }

    #[test]
    fn only_a_requested_check_reports_a_failure() {
        let mut updates = Updates::default();
        updates.checked(Err("offline".into()), false, None);
        assert!(matches!(updates.state, State::Idle));
        updates.checked(Err("offline".into()), true, None);
        assert!(matches!(updates.state, State::Failed(_, None)));
        assert!(!updates.prompts());
    }

    #[gpui_kit::test]
    fn development_builds_do_not_check(cx: &mut gpui_kit::TestAppContext) {
        let (view, cx) = crate::tests::window(cx);
        cx.run_until_parked();
        cx.update(|_, cx| {
            let updates = &view.read(cx).updates;
            assert!(updates.program.is_none() && matches!(updates.state, State::Idle));
        });
    }
}
