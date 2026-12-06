//! What the tools send to the chat: code to ask about, captures,
//! screenshots and logs of live panes, architecture and parallel prompts.

use super::*;

impl WorkspaceScreen {
    /// Selected code goes to the chat: attached, with a prompt for the
    /// chosen intent (or left for the user to finish typing).
    pub(super) fn ask_about_code(
        &mut self,
        ask: ph_files::Ask,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.reveal_chat(cx);
        let attachment = Attachment::Text {
            label: ask.label(),
            text: ask.attachment_text(),
        };
        let prompt = ask.prompt().map(|prompt| (ask.title(), prompt));
        self.chat.update(cx, |chat, cx| {
            chat.ask_about(attachment, prompt, window, cx)
        });
        cx.notify();
    }

    /// What the Files tree's menu asks of the rest of the workspace.
    pub(super) fn on_file_menu(
        &mut self,
        event: &FilesPanelEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match event {
            FilesPanelEvent::OpenInTerminal(dir) => {
                let terminal = self.terminal_for_run(window, cx);
                terminal.update(cx, |terminal, cx| {
                    terminal.new_terminal_in(dir.clone(), window, cx)
                });
            }
            FilesPanelEvent::InstallServer { name, command } => {
                self.run_in_terminal(&format!("Install {name}"), command, window, cx);
            }
            FilesPanelEvent::OpenInWindow(path) => {
                if let Err(err) = crate::file_window::open(path.clone(), cx) {
                    window.push_notification(
                        Notification::error(format!("Could not open the file: {err:#}")),
                        cx,
                    );
                }
            }
            FilesPanelEvent::AddToChat(path) => {
                self.reveal_chat(cx);
                let attachment = Attachment::File(path.clone());
                self.chat
                    .update(cx, |chat, cx| chat.attach(attachment, window, cx));
            }
            FilesPanelEvent::AskAboutFile(path) => {
                self.reveal_chat(cx);
                let attachment = Attachment::File(path.clone());
                self.chat.update(cx, |chat, cx| {
                    chat.draft_about(
                        attachment,
                        "Explain what this file does and how it fits into the project.",
                        window,
                        cx,
                    )
                });
            }
            FilesPanelEvent::NewChatIn(folder) => {
                self.new_session(window, cx);
                self.reveal_chat(cx);
                self.chat
                    .update(cx, |chat, cx| chat.new_chat_in(folder.clone(), window, cx));
            }
            FilesPanelEvent::CompareWithHead(root, path) => {
                self.open_changes_since_commit(root.clone(), path.clone(), window, cx)
            }
            FilesPanelEvent::CompareFiles(first, second) => {
                let (first, second) = (first.clone(), second.clone());
                let name = |path: &std::path::Path| {
                    path.file_name()
                        .map(|name| name.to_string_lossy().into_owned())
                        .unwrap_or_default()
                };
                let title = format!("{} ↔ {}", name(&first), name(&second));
                ph_changes::file_dialogs::load_diff(
                    title,
                    move || ph_changes::git::files::diff_files(&first, &second),
                    window,
                    cx,
                );
            }
            FilesPanelEvent::ShowHistory(root, path) => {
                ph_changes::file_dialogs::open_history(root.clone(), path.clone(), window, cx)
            }
            FilesPanelEvent::OpenInBrowser(path) => {
                if !AppState::enabled_tabs(cx).contains(&ContextTab::Browser) {
                    AppState::set_tab_enabled(ContextTab::Browser, true, cx);
                }
                self.show_tab(ContextTab::Browser, window, cx);
                let url = ph_ui::platform::file_url(path);
                ph_browser::BrowserHub::browser(self.project.id, cx)
                    .update(cx, |browser, cx| browser.open(&url, cx));
            }
            FilesPanelEvent::EditMedia(path) if crate::slides_window::opens(path, cx) => {
                crate::slides_window::create_from(path.clone(), window, cx);
            }
            FilesPanelEvent::EditMedia(path) => {
                let workspace = Some((AppState::store(cx).clone(), self.project.clone()));
                if let Err(err) = crate::studio_window::open(path.clone(), workspace, cx) {
                    window.push_notification(
                        Notification::error(format!("Could not open Studio: {err:#}")),
                        cx,
                    );
                }
            }
            FilesPanelEvent::RevealInTree => self.show_tab(ContextTab::Files, window, cx),
            FilesPanelEvent::AddFolder => {
                window.dispatch_action(Box::new(crate::actions::AddFolderToWorkspace), cx)
            }
            FilesPanelEvent::OpenFilesChanged
            | FilesPanelEvent::Opened
            | FilesPanelEvent::Ask(_)
            | FilesPanelEvent::Why(..)
            | FilesPanelEvent::MakePrimary(_)
            | FilesPanelEvent::RemoveFolder(_) => {}
        }
    }

    /// Captures, picked elements and log lines from a live pane.
    pub(super) fn receive_to_chat(
        &mut self,
        item: &ToChat,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let attachments = match item {
            ToChat::Captured { images, note } => images
                .iter()
                .map(|image| Attachment::Image {
                    label: image.label.clone(),
                    path: image.path.clone(),
                })
                .chain(note.iter().map(|note| Attachment::Text {
                    label: format!(
                            "About the {}",
                            images
                                .first()
                                .map_or("capture", |image| image.label.as_str())
                        ),
                    text: note.clone(),
                }))
                .collect(),
            ToChat::Text { label, text } => vec![Attachment::Text {
                label: label.clone(),
                text: text.clone(),
            }],
        };
        self.attach_to_chat(attachments, window, cx);
    }

    /// Whether the chat on screen can take a message (not a read-only
    /// terminal session).
    pub(crate) fn chat_takes_messages(&self, cx: &gpui_kit::App) -> bool {
        self.chat.read(cx).takes_messages()
    }

    /// Drafts a message about `attachment` in the chat, for the user to
    /// change and send.
    pub(crate) fn draft_in_chat(
        &mut self,
        attachment: Attachment,
        prompt: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.reveal_chat(cx);
        self.chat.update(cx, |chat, cx| {
            chat.draft_about(attachment, prompt, window, cx)
        });
        cx.notify();
    }

    /// Adds attachments to the composer, bringing the chat into view.
    pub(crate) fn attach_to_chat(
        &mut self,
        attachments: Vec<Attachment>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.reveal_chat(cx);
        self.chat.update(cx, |chat, cx| {
            for attachment in attachments {
                chat.attach(attachment, window, cx);
            }
        });
        cx.notify();
    }

    /// ⌘⇧S: send the visible browser or device (with its marks) to chat.
    pub fn capture_to_chat(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let tools = match self.context_tab() {
            tab if !self.shown.contains(&Pane::Tool(tab)) => None,
            ContextTab::Browser => self
                .browser
                .as_ref()
                .map(|browser| browser.read(cx).tools().clone()),
            ContextTab::Devices => self
                .devices
                .as_ref()
                .map(|devices| devices.read(cx).tools().clone()),
            _ => None,
        };
        match tools {
            Some(tools) => tools.update(cx, |tools, cx| tools.capture(cx)),
            None => {
                if let Some(attachment) = self.live_screenshot(cx) {
                    self.attach_to_chat(vec![attachment], window, cx);
                }
            }
        }
    }

    /// For `@screenshot`: the visible live pane first, else whichever of the
    /// browser and device has a picture.
    pub(super) fn live_screenshot(&self, cx: &gpui_kit::App) -> Option<Attachment> {
        let browser = || Some(("browser", self.browser.as_ref()?.read(cx).composite(cx)?));
        let device = || Some(("device", self.devices.as_ref()?.read(cx).composite(cx)?));
        let (source, frame) = if self.context_tab() == ContextTab::Devices {
            device().or_else(browser)
        } else {
            browser().or_else(device)
        }?;
        let path = ph_media::capture::save_png(&frame, source).ok()?;
        Some(Attachment::Image {
            label: format!("{source} screenshot"),
            path,
        })
    }

    /// For `@log`: browser console errors and failed requests, and logcat errors.
    pub(super) fn live_logs(&self, cx: &gpui_kit::App) -> Option<Attachment> {
        let browser = self
            .browser
            .as_ref()
            .and_then(|browser| browser.read(cx).recent_logs(cx));
        let device = self
            .logcat
            .as_ref()
            .and_then(|logcat| logcat.read(cx).recent_logs(cx));
        let text: Vec<String> = browser.into_iter().chain(device).collect();
        (!text.is_empty()).then(|| Attachment::Text {
            label: "logs".into(),
            text: text.join("\n"),
        })
    }

    /// Starts the chats of a parallel run whose worktrees are ready.
    pub fn run_parallel(
        &mut self,
        prompt: &str,
        agents: Vec<&'static ph_agent::agents::AgentSpec>,
        lanes: Vec<(i64, std::path::PathBuf)>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.reveal_chat(cx);
        let title: String = prompt
            .lines()
            .next()
            .unwrap_or(prompt)
            .chars()
            .take(50)
            .collect();
        let starts = agents
            .iter()
            .copied()
            .zip(lanes.iter().map(|(_, path)| path.clone()))
            .collect();
        let sessions = self.chat.update(cx, |chat, cx| {
            chat.start_parallel(starts, &title, prompt, window, cx)
        });
        let store = AppState::store(cx);
        for ((lane, _), session) in lanes.iter().zip(sessions) {
            if let Some(session) = session {
                let _ = store.set_lane_session(*lane, session);
            }
        }
        self.reload_sessions(cx);
        let names: Vec<_> = agents.iter().map(|agent| agent.name).collect();
        window.push_notification(
            Notification::info(format!(
                "{} are working side by side. Compare and keep one in Parallel runs (⌘K).",
                names.join(" and ")
            )),
            cx,
        );
    }
}

/// What the project's own suites last found when run from the Tests tab:
/// a line per suite, and under it the tests that failed with why.
fn suite_results(project_id: ph_store::projects::ProjectId, root: &std::path::Path) -> Vec<String> {
    use ph_uitest::suite::{self, Outcome};
    /// Failures told per suite at most; the rest are counted.
    const TOLD: usize = 8;
    let mut lines = Vec::new();
    for found in suite::detect(root) {
        let Some(result) = suite::last_result(project_id, &found.id) else {
            continue;
        };
        if lines.is_empty() {
            lines.push(
                "The project's own tests, by their newest run from the Tests tab:".to_string(),
            );
        }
        lines.push(format!(
            "- {} (`{}`): {}",
            found.name,
            found.command,
            ph_uitest::suite_run::summary(&result)
        ));
        let failed: Vec<_> = result
            .cases
            .iter()
            .filter(|case| case.outcome == Outcome::Failed)
            .collect();
        for case in failed.iter().take(TOLD) {
            let place = match (&case.file, case.line) {
                (Some(file), Some(line)) => format!(" at {file}:{line}"),
                _ => String::new(),
            };
            let why: String = case
                .message
                .as_deref()
                .unwrap_or_default()
                .chars()
                .take(600)
                .collect();
            lines.push(format!("  - {}{place}: {}", case.name, why.trim()));
        }
        if failed.len() > TOLD {
            lines.push(format!("  - and {} more", failed.len() - TOLD));
        }
        // It did not get as far as a test: the end of what it printed.
        if result.broke() {
            let end: Vec<&str> = result.output.lines().rev().take(20).collect();
            lines.push(format!(
                "  It printed last:\n{}",
                end.into_iter().rev().collect::<Vec<_>>().join("\n")
            ));
        }
    }
    lines
}

/// `@test-run`: how each test of the workspace last went (the project's
/// own suites, then its UI tests), and the screen of the first failing step.
pub(super) fn test_results(
    project_id: ph_store::projects::ProjectId,
    root: &std::path::Path,
) -> Vec<ph_agent::Attachment> {
    let tests = ph_uitest::model::list(root);
    let mut lines = suite_results(project_id, root);
    if tests.is_empty() && lines.is_empty() {
        return vec![ph_agent::Attachment::Text {
            label: "Tests".into(),
            text: "No test of this workspace was run from the Tests tab yet.".into(),
        }];
    }
    if !tests.is_empty() {
        lines.push("UI tests in this workspace, by their newest run:".to_string());
    }
    let mut failing_screen = None;
    for (_, test) in &tests {
        let slug = ph_uitest::model::slug(&test.name);
        let reports = ph_uitest::run::last_reports(project_id, &slug);
        if reports.is_empty() {
            lines.push(format!("- {}: not run yet", test.name));
            continue;
        }
        for (dir, report) in &reports {
            let on = report
                .variant
                .as_ref()
                .map(|variant| format!(" on {}", variant.label()))
                .unwrap_or_default();
            match report.failure() {
                Some((ix, step)) => {
                    lines.push(format!(
                        "- {}{on}: failed at step {} ({}): {} (report: {})",
                        test.name,
                        ix + 1,
                        step.step.describe(),
                        step.error.clone().unwrap_or_default(),
                        dir.display()
                    ));
                    if failing_screen.is_none()
                        && let Some(shot) = &step.screenshot
                    {
                        failing_screen = Some(ph_agent::Attachment::Image {
                            label: format!("{} step {}", test.name, ix + 1),
                            path: dir.join(shot),
                        });
                    }
                }
                None if report.looks_different() > 0 => lines.push(format!(
                    "- {}{on}: every step worked, but {} look different from what was accepted",
                    test.name,
                    report.looks_different()
                )),
                None => lines.push(format!("- {}{on}: passed", test.name)),
            }
        }
    }
    let mut attachments = vec![ph_agent::Attachment::Text {
        label: "Test results".into(),
        text: lines.join("\n"),
    }];
    attachments.extend(failing_screen);
    attachments
}
