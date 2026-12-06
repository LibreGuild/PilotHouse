//! Work for agents about pull requests, asked from their views: review
//! rounds, checking an author's answer, walkthroughs, questions about
//! lines, and fixes (in a task, through the window).

use gpui_kit::component::{WindowExt as _, notification::Notification};
use gpui_kit::{AppContext as _, Context, Window};
use ph_agent::ReviewTurn;
use ph_agent::agents::{AGENTS, AgentSpec, Availability};
use ph_github::models::PullRequest;
use ph_pulls::clones::RepoId;
use ph_pulls::{AgentRequest, Hosting};
use ph_review::templates::Template;

use super::GithubView;

impl GithubView {
    /// Does `request` about a pull request of `hosting`'s repository.
    pub fn agent(
        &mut self,
        hosting: Hosting,
        request: AgentRequest,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // What is asked here is answered in the chat: it comes back if it
        // was folded away.
        if matches!(
            request,
            AgentRequest::Review { .. }
                | AgentRequest::Claim { .. }
                | AgentRequest::Walkthrough { .. }
                | AgentRequest::AskLines { .. }
        ) {
            self.reveal_chat(cx);
        }
        match request {
            AgentRequest::Review { pull, kind } => {
                let template = ph_review::templates::default_review(&self.store);
                self.review(hosting, *pull, template, kind, window, cx)
            }
            AgentRequest::Claim { finding_id } => self.check_claim(hosting, finding_id, window, cx),
            AgentRequest::Walkthrough { pull } => self.walkthrough(hosting, *pull, window, cx),
            AgentRequest::AskLines {
                pull,
                path,
                start,
                end,
                question,
            } => self.ask_lines(hosting, *pull, path, start, end, question, window, cx),
            request @ (AgentRequest::Fix { .. }
            | AgentRequest::Address { .. }
            | AgentRequest::FixCheck { .. }) => {
                // Fixes are made in a task: a workspace on the PR's branch.
                let workspace = self.workspace.clone();
                window.defer(cx, move |window, cx| {
                    _ = workspace.update(cx, |workspace, cx| {
                        workspace.fix_pull(hosting, request, window, cx)
                    });
                });
            }
            AgentRequest::FixIssue { issue, text } => {
                let workspace = self.workspace.clone();
                window.defer(cx, move |window, cx| {
                    _ = workspace.update(cx, |workspace, cx| {
                        workspace.fix_issue(hosting, *issue, text, window, cx)
                    });
                });
            }
        }
    }

    /// The agent a round of kind `kind` runs with: the default, or for a
    /// second opinion one that has not reviewed the pull request yet.
    fn reviewer(
        &self,
        hosting: &Hosting,
        number: u64,
        kind: &str,
    ) -> Result<&'static AgentSpec, String> {
        let default = ph_agent::chats::default_agent(&self.store);
        if kind != "second" {
            return Ok(default);
        }
        let pull = crate::review::pull_ref(hosting, number);
        let used: Vec<String> = ph_review::github::current(&self.store, &pull)
            .ok()
            .flatten()
            .map(|(_, findings)| {
                findings
                    .iter()
                    .flat_map(|f| f.agents.split(", ").map(str::to_string))
                    .collect()
            })
            .unwrap_or_default();
        AGENTS
            .iter()
            .filter(|agent| !used.iter().any(|name| name == agent.name))
            .find(|agent| matches!(agent.availability(), Availability::Ready { .. }))
            .ok_or_else(|| {
                "A second opinion needs another agent installed: every installed agent has reviewed this pull request.".to_string()
            })
    }

    /// Starts a review round of kind `kind` (`full`, `followup`, `second`,
    /// `double_check`) of `pull` with review `template`: checks it out
    /// beside the repository's clone (made the first time), then opens a
    /// review chat there that starts by itself.
    pub fn review(
        &mut self,
        hosting: Hosting,
        pull: PullRequest,
        template: Template,
        kind: &'static str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let agent = match self.reviewer(&hosting, pull.number, kind) {
            Ok(agent) => agent,
            Err(why) => {
                window.push_notification(Notification::warning(why), cx);
                return;
            }
        };
        let id = RepoId::of(&hosting);
        let number = pull.number;
        // One round at a time on a pull request: they share its checkout,
        // and the second would be read as the first one's findings.
        let key = (id.host.clone(), id.owner.clone(), id.name.clone(), number);
        if self.is_under_review(&key, cx) {
            window.push_notification(
                Notification::info(format!(
                    "A review of #{number} is under way already. Its row in the queue says how far it is."
                ))
                .title("Reviews"),
                cx,
            );
            return;
        }
        self.show_pull(id.clone(), number, window, cx);
        let project = match self.space(&id) {
            Ok(project) => project,
            Err(err) => {
                window.push_notification(Notification::error(format!("{err:#}")), cx);
                return;
            }
        };
        let chat = self.chat_for(&id, project.clone(), window, cx);
        let first = !id.clone_dir().join(".git").exists();
        // The chat shows the review as begun, its first step the copy of
        // the repository: a click on Review must show at once that
        // something is under way, however long a clone takes.
        let what = match kind {
            "followup" => "Check the fixes for",
            "second" => "A second opinion on",
            "double_check" => "Double-check the review of",
            _ => "Review",
        };
        chat.update(cx, |chat, cx| {
            chat.set_preparing(
                format!("{what} #{number} {}", pull.title),
                if first {
                    format!("Cloning {}…", id.full_name())
                } else {
                    format!("Checking out #{number}…")
                },
                cx,
            )
        });
        // The queue shows it among the agents at work.
        self.set_starting(
            &key,
            Some(super::queue::Starting {
                label: if first {
                    format!("Cloning {}", id.full_name())
                } else {
                    format!("Checking out #{number}")
                }
                .into(),
                since: std::time::Instant::now(),
                title: format!("{what} #{number} {}", pull.title).into(),
                // The chat beside the pull request says so itself.
                behind: None,
            }),
            cx,
        );
        let store = self.store.clone();
        let (space, repo) = (project.id, id.clone());
        let work = cx.background_spawn(async move {
            crate::review::prepare(
                &store, project.id, &hosting, &pull, &template, kind, agent.name,
            )
        });
        super::push_work(
            &mut self._work,
            cx.spawn_in(window, async move |this, cx| {
                let result = work.await;
                _ = this.update_in(cx, |this, window, cx| {
                    this.set_starting(&key, None, cx);
                    // With the chat showing a CLI, the review is asked for
                    // and answered there: its findings are read from what
                    // the agent says in it, as from a chat's reply.
                    let in_cli = this.cli_taking(&repo, agent, cx);
                    let started = match (result, in_cli) {
                        (Ok(prepared), Some(cli)) => {
                            let review = prepared.review_id;
                            let asked = this.ask_in_cli(
                                &cli,
                                &chat,
                                agent,
                                prepared.worktree,
                                &prepared.title,
                                prepared.prompt,
                                cx,
                            );
                            if let Some(session) = asked
                                && let Err(err) = this.store.set_pr_review_session(review, session)
                            {
                                tracing::warn!("binding a review to its CLI session: {err:#}");
                            }
                            // Followed by its terminal, not by the chats.
                            false
                        }
                        (Ok(prepared), None) => {
                            chat.update(cx, |chat, cx| {
                                chat.start_review_turn(
                                    Some(prepared.review_id),
                                    Some(ReviewTurn::Round),
                                    Some(agent),
                                    prepared.worktree,
                                    prepared.title,
                                    prepared.display,
                                    prepared.prompt,
                                    window,
                                    cx,
                                )
                            });
                            true
                        }
                        (Err(err), _) => {
                            chat.update(cx, |chat, cx| {
                                chat.set_failed(format!("Could not start the review: {err:#}"), cx)
                            });
                            false
                        }
                    };
                    if started && let Some(session) = chat.read(cx).active_session_id(cx) {
                        this.set_running(key, space, session, window, cx);
                    }
                    cx.notify();
                });
            }),
        );
    }

    /// Checks the fixes for review `review_id`: a new round on its pull
    /// request's latest head, about each open finding and what changed.
    pub fn review_again(&mut self, review_id: i64, window: &mut Window, cx: &mut Context<Self>) {
        self.with_pull(review_id, window, cx, |this, hosting, pull, window, cx| {
            let template = ph_review::templates::default_review(&this.store);
            this.review(hosting, pull, template, "followup", window, cx)
        });
    }

    /// Shows the findings of the pull request review `review_id` is about.
    pub fn open_findings(&mut self, review_id: i64, window: &mut Window, cx: &mut Context<Self>) {
        let Some(review) = self.store.pr_review(review_id).ok().flatten() else {
            return;
        };
        let id = RepoId {
            host: review.pull.host.clone(),
            owner: review.pull.owner.clone(),
            name: review.pull.repo.clone(),
        };
        self.show_pull(id.clone(), review.pull.number, window, cx);
        if let Some(panel) = self.panel_of(&id).cloned() {
            panel.update(cx, |panel, cx| panel.show_findings(cx));
        }
    }

    /// Finds review `review_id`'s repository and pull request (as it is
    /// now), then runs `then` with them.
    fn with_pull(
        &mut self,
        review_id: i64,
        window: &mut Window,
        cx: &mut Context<Self>,
        then: impl FnOnce(&mut Self, Hosting, PullRequest, &mut Window, &mut Context<Self>) + 'static,
    ) {
        let store = self.store.clone();
        let find = cx.background_spawn(async move {
            let review = store
                .pr_review(review_id)?
                .ok_or_else(|| anyhow::anyhow!("review not found"))?;
            let id = RepoId {
                host: review.pull.host.clone(),
                owner: review.pull.owner.clone(),
                name: review.pull.repo.clone(),
            };
            let hosting = ph_pulls::hosting::for_repo(&store, &id)
                .map_err(|missing| anyhow::anyhow!("{}", missing.explain()))?;
            let pull = ph_github::pulls::get(&hosting.client, &hosting.repo, review.pull.number)?;
            anyhow::Ok((hosting, pull))
        });
        super::push_work(
            &mut self._work,
            cx.spawn_in(window, async move |this, cx| {
                let result = find.await;
                _ = this.update_in(cx, |this, window, cx| match result {
                    Ok((hosting, pull)) => then(this, hosting, pull, window, cx),
                    Err(err) => {
                        window.push_notification(Notification::error(format!("{err:#}")), cx)
                    }
                });
            }),
        );
    }

    /// Asks an agent whether the author's answer on finding `finding_id`
    /// holds up, in the pull request's checkout; the verdict and a drafted
    /// reply land on the finding.
    fn check_claim(
        &mut self,
        hosting: Hosting,
        finding_id: i64,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(finding) = self.store.pr_finding(finding_id).ok().flatten() else {
            return;
        };
        let Some(review) = self.store.pr_review(finding.review_id).ok().flatten() else {
            return;
        };
        let number = review.pull.number;
        let (id, title) = (
            RepoId::of(&hosting),
            format!("{} on #{number}", finding.label),
        );
        let Some(chat) = self.chat_ready(&id, number, window, cx) else {
            return;
        };
        let work = cx.background_spawn(async move {
            let (worktree, _, _) = ph_pulls::clones::check_out_pull(&hosting, number)?;
            anyhow::Ok(worktree)
        });
        let who = if finding.status_by.is_empty() {
            "The author".to_string()
        } else {
            finding.status_by.clone()
        };
        let claim = format!(
            "{}: {}",
            ph_review::comment::status_label(&finding.status),
            finding.reason
        );
        let prompt = ph_review::prompt::claim_prompt(&finding, &who, &claim);
        let display = format!(
            "Is {who} right about {} (“{}”)? They said: {claim}",
            finding.label, finding.title
        );
        super::push_work(
            &mut self._work,
            cx.spawn_in(window, async move |_, cx| {
                let result = work.await;
                _ = chat.update_in(cx, |chat, window, cx| match result {
                    Ok(worktree) => chat.start_review_turn(
                        None,
                        Some(ReviewTurn::Claim { finding_id }),
                        None,
                        worktree,
                        title,
                        display,
                        prompt,
                        window,
                        cx,
                    ),
                    Err(err) => chat.set_failed(format!("{err:#}"), cx),
                });
            }),
        );
    }

    /// Asks an agent for a walkthrough of `pull`, shown in its Walkthrough
    /// tab when the turn ends.
    fn walkthrough(
        &mut self,
        hosting: Hosting,
        pull: PullRequest,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let id = RepoId::of(&hosting);
        let number = pull.number;
        let Some(chat) = self.chat_ready(&id, number, window, cx) else {
            return;
        };
        let Ok(project) = self.space(&id) else {
            return;
        };
        let (store, agent) = (
            self.store.clone(),
            ph_agent::chats::default_agent(&self.store),
        );
        let work = cx.background_spawn(async move {
            let (worktree, sha, _) = ph_pulls::clones::check_out_pull(&hosting, number)?;
            let info = ph_review::prompt::PullInfo {
                number,
                title: &pull.title,
                body: pull.body.as_deref().unwrap_or_default(),
                author: &pull.user.login,
                owner: &hosting.repo.owner,
                repo: &hosting.repo.name,
                base: &pull.base.name,
                head: &pull.head.name,
                head_sha: &sha,
            };
            let prompt = ph_review::prompt::walkthrough_prompt(&info);
            let run = store.create_pr_run(
                project.id,
                &crate::review::pull_ref(&hosting, number),
                &pull.title,
                &sha,
                "walkthrough",
                agent.name,
            )?;
            anyhow::Ok((
                run.id,
                worktree,
                format!("Walkthrough #{number}: {}", pull.title),
                format!("Walk me through #{number} “{}”.", pull.title),
                prompt,
            ))
        });
        super::push_work(
            &mut self._work,
            cx.spawn_in(window, async move |this, cx| {
                let result = work.await;
                _ = this.update_in(cx, |this, window, cx| match result {
                    Ok((run_id, worktree, title, display, prompt)) => {
                        match this.cli_taking(&id, agent, cx) {
                            // Asked for and written in the CLI in front.
                            Some(cli) => {
                                let asked = this
                                    .ask_in_cli(&cli, &chat, agent, worktree, &title, prompt, cx);
                                if let Some(session) = asked {
                                    let _ = this.store.set_pr_review_session(run_id, session);
                                }
                            }
                            None => chat.update(cx, |chat, cx| {
                                chat.start_review_turn(
                                    None,
                                    Some(ReviewTurn::Walkthrough { run_id }),
                                    Some(agent),
                                    worktree,
                                    title,
                                    display,
                                    prompt,
                                    window,
                                    cx,
                                )
                            }),
                        }
                        // Every view of the pull request shows it being written.
                        ph_agent::review_rounds::ReviewRounds::recorded(run_id, cx);
                    }
                    Err(err) => chat.update(cx, |chat, cx| chat.set_failed(format!("{err:#}"), cx)),
                });
            }),
        );
    }

    /// Asks `question` about lines `start..=end` of `path` in `pull`, in a
    /// chat beside it.
    #[allow(clippy::too_many_arguments)]
    fn ask_lines(
        &mut self,
        hosting: Hosting,
        pull: PullRequest,
        path: String,
        start: u64,
        end: u64,
        question: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let id = RepoId::of(&hosting);
        let number = pull.number;
        let Some(chat) = self.chat_ready(&id, number, window, cx) else {
            return;
        };
        let work = cx.background_spawn(async move {
            let (worktree, sha, _) = ph_pulls::clones::check_out_pull(&hosting, number)?;
            let info = ph_review::prompt::PullInfo {
                number,
                title: &pull.title,
                body: pull.body.as_deref().unwrap_or_default(),
                author: &pull.user.login,
                owner: &hosting.repo.owner,
                repo: &hosting.repo.name,
                base: &pull.base.name,
                head: &pull.head.name,
                head_sha: &sha,
            };
            let prompt = ph_review::prompt::lines_prompt(&info, &path, start, end, &question);
            anyhow::Ok((
                worktree,
                format!("{path}:{start} in #{number}"),
                format!("About `{path}` lines {start}-{end}: {}", question.trim()),
                prompt,
            ))
        });
        let agent = ph_agent::chats::default_agent(&self.store);
        super::push_work(
            &mut self._work,
            cx.spawn_in(window, async move |this, cx| {
                let result = work.await;
                _ = this.update_in(cx, |this, window, cx| match result {
                    Ok((worktree, title, display, prompt)) => {
                        match this.cli_taking(&id, agent, cx) {
                            Some(cli) => {
                                this.ask_in_cli(&cli, &chat, agent, worktree, &title, prompt, cx);
                            }
                            None => chat.update(cx, |chat, cx| {
                                chat.start_question(worktree, title, display, prompt, window, cx)
                            }),
                        }
                    }
                    Err(err) => chat.update(cx, |chat, cx| chat.set_failed(format!("{err:#}"), cx)),
                });
            }),
        );
    }

    /// The CLI form of repository `id`'s chat, when what is asked of
    /// `agent` there now goes to its CLI (see `CliForm::takes`).
    fn cli_taking(
        &self,
        id: &RepoId,
        agent: &'static ph_agent::agents::AgentSpec,
        cx: &gpui_kit::App,
    ) -> Option<gpui_kit::Entity<crate::cli_form::CliForm>> {
        let (cli, _) = self.clis.get(id)?;
        cli.read(cx).takes(agent, cx).then(|| cli.clone())
    }

    /// Asks `agent` `prompt` in its CLI, in the pull request's checkout
    /// `worktree` (see `CliForm::ask`); the session it was asked in, or
    /// `None` with the chat saying why not.
    #[allow(clippy::too_many_arguments)]
    fn ask_in_cli(
        &self,
        cli: &gpui_kit::Entity<crate::cli_form::CliForm>,
        chat: &gpui_kit::Entity<ph_agent::ChatPanel>,
        agent: &'static ph_agent::agents::AgentSpec,
        worktree: std::path::PathBuf,
        title: &str,
        prompt: String,
        cx: &mut Context<Self>,
    ) -> Option<ph_store::sessions::SessionId> {
        // What a chat here is told with its first message, and holds its
        // agent to: the CLI's own rules for what it may do apply instead,
        // so it is said at least.
        let prompt = format!(
            "(Note from {}: this is its own checkout of a pull request, at {}. It is read-only: read, search and run \
             read-only commands such as git diff, log and show, but never edit files, commit, push or install anything.)\n\n{prompt}",
            ph_brand::NAME,
            worktree.display()
        );
        let asked = cli.update(cx, |cli, cx| cli.ask(agent, worktree, title, prompt, cx));
        chat.update(cx, |chat, cx| match &asked {
            Ok(_) => chat.set_busy(None, cx),
            Err(err) => chat.set_failed(format!("{err:#}"), cx),
        });
        asked.ok().map(|session| session.id)
    }

    /// The chat beside pull request `number` of repository `id`, shown and
    /// busy getting it ready.
    fn chat_ready(
        &mut self,
        id: &RepoId,
        number: u64,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<gpui_kit::Entity<ph_agent::ChatPanel>> {
        self.show_pull(id.clone(), number, window, cx);
        let project = match self.space(id) {
            Ok(project) => project,
            Err(err) => {
                window.push_notification(Notification::error(format!("{err:#}")), cx);
                return None;
            }
        };
        let chat = self.chat_for(id, project, window, cx);
        chat.update(cx, |chat, cx| {
            chat.set_busy(Some(format!("Getting #{number} ready…")), cx)
        });
        Some(chat)
    }
}
