//! One chat: its transcript and its conversation with an agent.
//!
//! A thread can start as a **draft** (no stored session yet). Focusing the
//! composer warms it up: the agent starts and the ACP session is created, so
//! the model and mode pickers are filled before the first message. The stored
//! session is created on the first send.

use std::collections::{HashMap, VecDeque};
use std::path::PathBuf;
use std::time::{Duration, Instant};

use ph_store::usage::{SessionUsage, UsageReport};

use crate::transcript_scroll::TranscriptScroll;
use agent_client_protocol_schema::v1::{
    CancelNotification, ContentBlock, EnvVariable, McpServer, McpServerStdio, PromptRequest,
    PromptResponse, RequestPermissionRequest, SessionUpdate, StopReason, TextContent,
};
use futures::FutureExt as _;
use futures::future::Shared;
use gpui_kit::{
    App, AppContext as _, Context, Entity, EventEmitter, SharedString, Subscription, Task,
};
use ph_store::Store;
use ph_store::projects::ProjectId;
use ph_store::sessions::Session;
use serde_json::{Value, json};

use crate::agents::{self, AgentSpec};
use crate::connection::{AgentConnection, Ready, SignInMethod};
use crate::options::{self, AgentOption};
use crate::permission::{ApprovalInbox, PermissionChoice, PermissionRequest};
use crate::review_card::ReviewCardEvent;
use crate::transcript::{AttachmentSummary, Entry, PlanItem, ToolEntry, ToolKindLabel, block_text};

/// Replies that keep their drawn view (those in sight are drawn every
/// frame, so they stay among the newest).
const KEPT_VIEWS: usize = 48;

/// How much earlier conversation is replayed to a fresh agent session.
const HISTORY_PREAMBLE_CHARS: usize = 8_000;
/// Work the agent starts on its own (Claude Code following up on a
/// background command or subagent) counts as done after this long without
/// an update and with no tool call running…
const BACKGROUND_QUIET: Duration = Duration::from_secs(8);
/// What an agent's own program needs to go on with a chat's conversation
/// (see [`ChatThread::hand_over`]).
#[derive(Debug, Clone)]
pub struct Handover {
    pub agent: &'static AgentSpec,
    /// The chat as stored; `None` for one nothing was sent in.
    pub session: Option<Session>,
    /// The agent's own session to go on with; `None` when there is none
    /// yet, and the program starts one.
    pub resume: Option<String>,
    /// Where the agent works.
    pub cwd: std::path::PathBuf,
    /// The chat's model and mode, as the agent names them, to start the
    /// program with: a switch must not quietly change either.
    pub model: Option<String>,
    pub mode: Option<String>,
    /// Which of the agent's accounts the chat is in (empty: its own).
    pub account: String,
}

/// How long an agent has to stop when asked, before Stop offers to end its
/// process instead. Longer than a second press by mistake.
const STOP_GRACE: Duration = Duration::from_secs(3);
/// …or after this long without any update at all.
const BACKGROUND_SILENT: Duration = Duration::from_secs(90);

/// A message written while the agent was busy, sent when it is free.
#[derive(Clone)]
pub struct QueuedPrompt {
    pub display: String,
    pub attachments: Vec<AttachmentSummary>,
    pub title: String,
    pub blocks: Vec<ContentBlock>,
    /// Its entry, when the transcript already shows (and stored) it: it
    /// was steered into a turn that had just ended.
    pub shown_at: Option<usize>,
}

#[derive(Debug, Clone, PartialEq)]
pub enum ThreadStatus {
    Idle,
    /// Starting the agent or its session for a prompt.
    Connecting,
    /// The agent is working on a prompt.
    Working,
}

/// Facts about the project the thread belongs to.
#[derive(Clone)]
pub struct ThreadProject {
    pub id: ProjectId,
    pub name: String,
    /// Where the agent works: the primary folder (or a worktree, or the
    /// scratch folder of a workspace without folders).
    pub path: PathBuf,
    /// The workspace's other folders, given to the agent as extra roots.
    pub extra_dirs: Vec<PathBuf>,
    /// The workspace has no folders: `path` is its scratch folder.
    pub empty: bool,
    /// A GitHub repository's chat (the GitHub view): it reads and explains
    /// pull requests in PilotHouse's own copy, and never changes files.
    pub read_only: bool,
    /// The workspace's colour, as a place in [`ph_ui::WORKSPACE_COLORS`].
    pub shade: usize,
}

impl ThreadProject {
    pub fn of(project: &ph_store::projects::Project) -> Self {
        Self {
            id: project.id,
            name: project.name.clone(),
            path: project.path.clone(),
            extra_dirs: project.extra_folders.clone(),
            empty: project.empty,
            read_only: project.kind == ph_store::projects::ProjectKind::GitHub,
            shade: project.shade(ph_ui::WORKSPACE_COLORS.len()),
        }
    }

    /// The folders as Files names them, for mentions and attachments.
    pub fn roots(&self) -> ph_files::roots::Roots {
        let folders: Vec<_> =
            std::iter::once((self.path.clone(), self.empty.then(|| "Scratch".to_string())))
                .chain(self.extra_dirs.iter().map(|dir| (dir.clone(), None)))
                .collect();
        ph_files::roots::Roots::new(&folders)
    }

    /// Told to the agent with a chat's first message: the workspace's other
    /// folders, or that it has none.
    pub fn workspace_note(&self) -> Option<String> {
        if self.read_only {
            return Some(format!(
                "(Note from PilotHouse: this chat is about a GitHub repository, in PilotHouse's own copy of it at {}. It is \
                 read-only: read, search and run read-only commands such as git diff, log and show, but never edit files, \
                 commit, push or install anything. Changes are made from a workspace.)",
                self.path.display()
            ));
        }
        if self.empty && self.extra_dirs.is_empty() {
            return Some(format!(
                "(Workspace note from PilotHouse: this workspace has no project folder. You are working in its own scratch \
                 folder, {}, which you may use for any files you make. The user may just want to talk, or to use the \
                 browser and devices through the PilotHouse tools.)",
                self.path.display()
            ));
        }
        if self.extra_dirs.is_empty() {
            return None;
        }
        let roots = self.roots();
        let folders: Vec<String> = roots
            .list()
            .iter()
            .map(|root| format!("- {}: {}", root.name, root.path.display()))
            .collect();
        Some(format!(
            "(Workspace note from PilotHouse: this workspace has several folders, often separate Git repositories. You \
             work in the first; the others are open to you too:\n{}\nIn this chat a path like `{}/src/main.rs` names a file \
             in the folder of that name.)",
            folders.join("\n"),
            roots.list()[1].name
        ))
    }
}

#[derive(Debug, Clone)]
pub enum ThreadEvent {
    /// The agent finished a turn (or it stopped or failed).
    TurnEnded,
    /// The first send created the stored session.
    SessionCreated(Box<Session>),
    /// The agent named the session: lists of the chats show the new name.
    Renamed,
    /// A review card asks to open a file, or for a new review run.
    Review(ReviewCardEvent),
}

/// What a review chat's turn is for, read from the agent's reply when the
/// turn ends.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReviewTurn {
    /// A round of the chat's review: its findings.
    Round,
    /// Whether the author is right about finding `finding_id` (stored).
    Claim { finding_id: i64 },
    /// A walkthrough, saved as run `run_id`.
    Walkthrough { run_id: i64 },
    /// An explanation of a change, saved as explanation `id` (started in
    /// the store, without its text).
    Explanation { id: i64 },
}

/// The agent session id, once set up; shared so concurrent callers await one setup.
type SetupTask = Shared<Task<Result<String, SharedString>>>;

pub struct ChatThread {
    store: Store,
    project: ThreadProject,
    /// `None` while the chat is a draft.
    session: Option<Session>,
    agent: &'static AgentSpec,
    connection: Option<Entity<AgentConnection>>,
    acp_session_id: Option<String>,
    setup: Option<SetupTask>,
    /// Which set-up of an agent session is the chat's: counted up when one
    /// starts and when one is let go of (another account, the agent ended).
    /// A set-up still under way then finds another number here when it
    /// ends, and leaves the chat as it is: its session is the old account's
    /// or a process's that is gone, and a newer set-up may be under way.
    setup_generation: u64,
    /// What the agent offers (model, mode, effort…); from the cache until the session exists.
    options: Vec<AgentOption>,
    /// Ignore streamed history while the agent replays a resumed session.
    replaying: bool,
    /// Loading a session this chat has no transcript of: its replay is the
    /// history.
    importing: bool,
    /// Whether the running agent accepts images.
    accepts_images: bool,
    /// The agent session was started anew for a chat that had one before
    /// (the agent cannot resume it): the next message carries a recap.
    recap_due: bool,
    /// When the turn was asked to stop, while it has not.
    stop_asked: Option<Instant>,
    /// Which of the agent's accounts the chat is in (`profiles`); empty
    /// for the agent's own. Fixed once something was said.
    account: String,
    /// The name the chat was given by itself (from its first message, or
    /// by its agent), in this run: the agent's own name for the session
    /// may replace this one, never a name the user gave.
    auto_title: Option<String>,
    entries: Vec<Entry>,
    /// The questions of `entries` still waiting for an answer, oldest
    /// first: the sidebar and title bar ask on every frame, and a long
    /// transcript is too much to search each time.
    pending: Vec<Entity<PermissionRequest>>,
    /// Replies whose drawn view is kept, most recently drawn last (see
    /// [`KEPT_VIEWS`]).
    views: VecDeque<usize>,
    /// Where each open command's output is scrolled to, by the call's id.
    /// A command opens at its end: that is where a failure says why.
    output_scrolls: HashMap<String, gpui_kit::ScrollHandle>,
    /// `entries[..saved]` are in the store.
    saved: usize,
    /// What the chat did, in numbers, as the store has it.
    facts_saved: Option<ph_store::sessions::SessionFacts>,
    status: ThreadStatus,
    scroller: Entity<TranscriptScroll>,
    /// The PR review this chat runs, if it is a review chat.
    review_id: Option<i64>,
    /// What the turn under way is for (see [`ReviewTurn`]).
    review_turn: Option<ReviewTurn>,
    /// A round's reply came without its findings and the chat said so: it
    /// is not said again for every reply until they come.
    round_awaited: bool,
    /// A lane of a parallel run: the agent works in its own worktree
    /// (`project.path`), remembered with the session.
    parallel: bool,
    /// The chat works in a folder of the workspace other than the primary
    /// one (Files: New Chat Here), kept with the session.
    in_folder: bool,
    /// Read-only tools run without asking during the current turn (a quick
    /// question about code). Review chats always allow them.
    reads_this_turn: bool,
    /// PilotHouse's browser, device and test tools run without asking
    /// during the current turn (recording or repairing a UI test).
    app_tools_this_turn: bool,
    /// They do in every turn (a chat beside a Studio picture, where
    /// changing it is what the chat is for).
    app_tools_always: bool,
    /// A folder whose files this chat's agent changes without asking (a
    /// deck's own).
    own_files: Option<std::path::PathBuf>,
    /// Stored message ids of user entries, by entry index, so a checkpoint
    /// taken after the message was saved can be added to it.
    user_message_ids: HashMap<usize, i64>,
    /// A checkpoint restore in progress.
    restoring: bool,
    /// Told to the agent with the next message (files were restored, so
    /// what it read earlier may be stale).
    note_for_agent: Option<String>,
    /// Tokens, cost and context so far, as the agent reported them.
    usage: Option<SessionUsage>,
    /// When the current turn (or background work) started.
    turn_started: Option<Instant>,
    /// When the agent last sent anything.
    /// (`_quiet` ticks while a turn runs, and watches background work.)
    last_update: Instant,
    /// The agent works without a prompt of ours (see [`BACKGROUND_QUIET`]).
    background: bool,
    /// The agent's slash commands: name and description.
    commands: Vec<(String, String)>,
    /// Messages to send once the agent is free, oldest first.
    queued: VecDeque<QueuedPrompt>,
    /// Runs of steps the user opened, by their first tool call's id.
    open_runs: std::collections::HashSet<String>,
    /// The view mode the rows were last measured for.
    view_mode: crate::view_mode::ViewMode,
    /// Send the next queued message as soon as the current turn stops.
    send_when_stopped: bool,
    /// The next prompt sent is already this user entry (see
    /// [`QueuedPrompt::shown_at`]).
    resend: Option<usize>,
    _turn: Option<Task<()>>,
    _quiet: Option<Task<()>>,
    _cards: Vec<Subscription>,
}

impl EventEmitter<ThreadEvent> for ChatThread {}

impl ChatThread {
    /// A new, unsaved chat with `agent`.
    pub fn draft(
        store: Store,
        project: ThreadProject,
        agent: &'static AgentSpec,
        cx: &mut Context<Self>,
    ) -> Self {
        let options = changeable(
            agent,
            &store,
            options::with_preferences(
                options::cached(&store, agent.id),
                &options::preferences(&store, agent.id),
            ),
        );
        let scroller = cx.new(|cx| TranscriptScroll::new(0, cx));
        Self::end_session_on_release(cx);
        Self {
            store,
            project,
            session: None,
            agent,
            connection: None,
            acp_session_id: None,
            setup: None,
            setup_generation: 0,
            options,
            replaying: false,
            importing: false,
            accepts_images: true,
            recap_due: false,
            stop_asked: None,
            account: String::new(),
            auto_title: None,
            entries: Vec::new(),
            pending: Vec::new(),
            views: VecDeque::new(),
            output_scrolls: HashMap::new(),
            saved: 0,
            facts_saved: None,
            status: ThreadStatus::Idle,
            scroller,
            review_id: None,
            review_turn: None,
            round_awaited: false,
            parallel: false,
            in_folder: false,
            reads_this_turn: false,
            app_tools_this_turn: false,
            app_tools_always: false,
            own_files: None,
            user_message_ids: HashMap::new(),
            restoring: false,
            note_for_agent: None,
            usage: None,
            turn_started: None,
            last_update: Instant::now(),
            background: false,
            commands: Vec::new(),
            queued: VecDeque::new(),
            open_runs: Default::default(),
            view_mode: Default::default(),
            send_when_stopped: false,
            resend: None,
            _turn: None,
            _quiet: None,
            _cards: Vec::new(),
        }
    }

    /// When the chat goes away (a draft replaced by a new chat, a chat let
    /// go of or deleted), its agent session ends too. An agent otherwise
    /// keeps the session, and what it holds for it, until it exits: Claude
    /// Code a process of its own and its MCP servers, hundreds of MB.
    fn end_session_on_release(cx: &mut Context<Self>) {
        cx.on_release(|this, cx| {
            this.end_agent_session(cx);
            // Its pictures too (sent images, what tools gave back): each
            // one drawn stays decoded until GPUI is told to let go.
            let mut pictures = crate::attachment_view::pictures(&this.entries);
            pictures.extend(
                this.queued
                    .iter()
                    .flat_map(|prompt| &prompt.attachments)
                    .filter_map(|attachment| attachment.image.clone()),
            );
            ph_ui::images::release_paths(pictures, cx);
        })
        .detach();
    }

    /// Lets go of the chat's session set-up, done or still under way: one
    /// under way no longer writes to the chat when it ends (see
    /// `setup_generation`). Whoever takes it sees to the session it makes.
    fn take_setup(&mut self) -> Option<SetupTask> {
        self.setup_generation += 1;
        self.setup.take()
    }

    /// Ends the chat's agent session, where the agent can, and lets go of
    /// the agent. The agent keeps the conversation: a next message here
    /// would load it again.
    fn end_agent_session(&mut self, cx: &mut App) {
        let Some(connection) = self.connection.take() else {
            return;
        };
        let (known, setup) = (self.acp_session_id.take(), self.take_setup());
        if known.is_none() && setup.is_none() {
            return;
        }
        // A session still being set up (a draft warmed a moment ago) is
        // closed once it exists.
        let session = async move {
            match (known, setup) {
                (Some(id), _) => Some(id),
                (None, Some(setup)) => setup.await.ok(),
                (None, None) => None,
            }
        };
        connection.read(cx).close_session(session, cx);
    }

    /// Hands the conversation to the agent's own program (a session's CLI
    /// form): the chat's agent session ends, since two programs must never
    /// go on with one conversation, and what the program needs to go on is
    /// returned. Refused, with why, while the chat works or waits for an
    /// answer: a turn under way cannot be moved.
    ///
    /// The task with it resolves once the agent's side has let go: the
    /// program is started on the conversation only then. (An agent keeps a
    /// hold on a conversation it has open; Antigravity and Codex say
    /// "already open in another process" to a CLI started too soon, and
    /// Codex then takes no input.)
    pub fn hand_over(
        &mut self,
        cx: &mut Context<Self>,
    ) -> Result<(Handover, Task<()>), SharedString> {
        let name = self.agent.name;
        if self.status != ThreadStatus::Idle || self.background {
            return Err(format!(
                "{name} is still working. Stop it, or wait, then switch to its CLI."
            )
            .into());
        }
        if !self.pending.is_empty() {
            return Err(format!("{name} waits for an answer. Answer it, then switch.").into());
        }
        if !self.queued.is_empty() {
            return Err("Messages are still waiting to be sent in this chat.".into());
        }
        // One process serves every chat of this agent here. While another
        // of them works it cannot be ended, and an agent that cannot close
        // one session by itself would keep its hold on this conversation.
        let me = cx.entity_id();
        if let Some(connection) = &self.connection {
            let connection = connection.read(cx);
            if connection.busy(Some(me), cx) && connection.closes_sessions() == Some(false) {
                return Err(format!(
                    "{name} cannot let go of this conversation while another of its chats here is at work. Wait for that chat, then switch."
                )
                .into());
            }
        }
        // The agent keeps a session once something was said in it. One
        // only warmed up has nothing to go on with (and no file of its
        // own to find): the CLI then starts a session of its own.
        let said = self
            .entries
            .iter()
            .any(|entry| matches!(entry, Entry::User { .. }));
        let resume = said
            .then(|| {
                self.acp_session_id.clone().or_else(|| {
                    self.session
                        .as_ref()
                        .and_then(|session| session.acp_session_id.clone())
                })
            })
            .flatten();
        let choice = |category: options::OptionCategory| {
            self.options
                .iter()
                .find(|option| option.category == category)
                .map(|option| option.current.clone())
                .filter(|value| !value.is_empty())
        };
        let handover = Handover {
            agent: self.agent,
            session: self.session.clone(),
            resume,
            cwd: self.project.path.clone(),
            model: choice(options::OptionCategory::Model),
            mode: choice(options::OptionCategory::Mode),
            account: self.account.clone(),
        };
        self.persist(cx);
        let released = self.release_conversation(cx);
        self.reads_this_turn = false;
        self.app_tools_this_turn = false;
        cx.notify();
        Ok((handover, released))
    }

    /// Makes the agent's side let go of the chat's conversation, for
    /// another program to go on with it; resolves when it has.
    ///
    /// Where no other chat of the agent's process is at work, the process
    /// is ended: the one sure way that nothing of it holds the
    /// conversation (its other chats, at rest, load their sessions again
    /// with their next message). Where one is, only this session is
    /// closed, and that is waited for.
    fn release_conversation(&mut self, cx: &mut Context<Self>) -> Task<()> {
        let Some(connection) = self.connection.take() else {
            return Task::ready(());
        };
        let (known, setup) = (self.acp_session_id.take(), self.take_setup());
        let me = cx.entity_id();
        if !connection.read(cx).busy(Some(me), cx) {
            let message = SharedString::from(format!("{} restarted.", self.agent.name));
            connection.update(cx, |connection, cx| connection.end(Some(me), message, cx));
            return Task::ready(());
        }
        let session = async move {
            match (known, setup) {
                (Some(id), _) => Some(id),
                (None, Some(setup)) => setup.await.ok(),
                (None, None) => None,
            }
        };
        connection.read(cx).closed_session(session, cx)
    }

    /// Whether this chat is a new one nothing happened in yet (no message,
    /// not stored, nothing made of it) for `agent` in `project`: what a new
    /// chat there would be, so a new chat can be this one.
    pub fn is_fresh_draft(&self, agent: &AgentSpec, project: &ThreadProject) -> bool {
        self.session.is_none()
            && self.entries.is_empty()
            && self.queued.is_empty()
            && self.status == ThreadStatus::Idle
            && self.review_id.is_none()
            && !self.parallel
            && !self.in_folder
            && !self.background
            && self.note_for_agent.is_none()
            && self.agent.id == agent.id
            && self.project.id == project.id
            && self.project.path == project.path
            && self.project.extra_dirs == project.extra_dirs
            && self.project.read_only == project.read_only
    }

    /// Makes this draft a PR review chat (the review run already exists):
    /// its first turn's reply is read as the round's findings.
    pub fn set_review(&mut self, review_id: i64) {
        self.review_id = Some(review_id);
        self.review_turn = Some(ReviewTurn::Round);
    }

    /// The next turn's reply is read as `turn` (an author's claim checked,
    /// a walkthrough). Reads run without asking, as in a review.
    pub fn set_review_turn(&mut self, turn: ReviewTurn) {
        self.review_turn = Some(turn);
    }

    pub fn review_id(&self) -> Option<i64> {
        self.review_id
    }

    /// Makes this draft a parallel-run lane working in its worktree.
    pub fn set_parallel(&mut self) {
        self.parallel = true;
    }

    /// Makes this draft work in its project path for good (a folder picked
    /// in Files), so the chat goes on there when reopened.
    pub fn keep_folder(&mut self) {
        self.in_folder = true;
    }

    /// Where the agent works.
    pub fn folder(&self) -> &std::path::Path {
        &self.project.path
    }

    /// Lets the next turn read and search without asking (cleared when the
    /// turn ends).
    pub fn allow_reads_for_turn(&mut self) {
        self.reads_this_turn = true;
    }

    /// Lets the next turn read and use PilotHouse's browser, device and
    /// test tools without asking (cleared when the turn ends).
    pub fn allow_app_tools_for_turn(&mut self) {
        self.reads_this_turn = true;
        self.app_tools_this_turn = true;
    }

    /// Lets every turn use PilotHouse's app tools without asking.
    pub fn trust_app_tools(&mut self) {
        self.app_tools_always = true;
    }

    /// Lets every turn change the files in `folder` without asking (a
    /// deck's own, in the chat beside it).
    pub fn trust_own_files(&mut self, folder: std::path::PathBuf) {
        self.own_files = Some(folder);
    }

    /// Forwards a review card's requests (open a file, review again).
    fn watch_card(&mut self, entry: &Entry, cx: &mut Context<Self>) {
        if let Entry::Review { card, .. } = entry {
            self._cards
                .push(cx.subscribe(card, |_, _, event: &ReviewCardEvent, cx| {
                    cx.emit(ThreadEvent::Review(event.clone()))
                }));
        }
    }

    /// After a review chat's turn: reads the agent's reply for what the turn
    /// was for (see [`ReviewTurn`]) and saves it; a round's findings show
    /// as a card.
    fn record_review(&mut self, cx: &mut Context<Self>) {
        let Some(turn) = self.review_turn.take() else {
            return;
        };
        let reply = self
            .entries
            .iter()
            .rev()
            .find_map(|entry| match entry {
                Entry::Agent { text, .. } => Some(text.clone()),
                Entry::User { .. } => Some(String::new()),
                _ => None,
            })
            .unwrap_or_default();
        match turn {
            ReviewTurn::Round => self.record_round(reply, cx),
            ReviewTurn::Claim { finding_id } => {
                let notice = match (
                    ph_review::prompt::parse_claim(&reply),
                    self.store.pr_finding(finding_id).ok().flatten(),
                ) {
                    (Some((agree, draft)), Some(mut finding)) => {
                        finding.claim = if agree { "agree" } else { "disagree" }.into();
                        finding.draft_reply = draft;
                        match self.store.update_finding(&finding) {
                            Ok(()) => format!(
                                "{} {} a reply is drafted under the finding, to post or change.",
                                finding.label,
                                if agree {
                                    "holds up for the author:"
                                } else {
                                    "still stands:"
                                }
                            ),
                            Err(err) => format!("Could not save the answer: {err:#}"),
                        }
                    }
                    _ => "No answer block in that reply (pilothouse-claim).".into(),
                };
                self.push(
                    Entry::Notice {
                        text: notice,
                        is_error: false,
                    },
                    cx,
                );
                cx.emit(ThreadEvent::TurnEnded);
            }
            ReviewTurn::Walkthrough { run_id } => {
                let notice = match ph_review::walkthrough::parse(&reply) {
                    Some(walkthrough) => {
                        match self.store.finish_pr_run(
                            run_id,
                            &walkthrough.summary(),
                            &walkthrough.to_data(),
                        ) {
                            Ok(()) => {
                                // Every view of the pull request shows it now.
                                crate::review_rounds::ReviewRounds::recorded(run_id, cx);
                                "The walkthrough is ready in the pull request's Walkthrough tab."
                                    .to_string()
                            }
                            Err(err) => format!("Could not save the walkthrough: {err:#}"),
                        }
                    }
                    None => format!(
                        "No walkthrough in that reply (between {} and {}).",
                        ph_review::walkthrough::START,
                        ph_review::walkthrough::END
                    ),
                };
                self.push(
                    Entry::Notice {
                        text: notice,
                        is_error: false,
                    },
                    cx,
                );
            }
            ReviewTurn::Explanation { id } => {
                let session = self.session.as_ref().map(|session| session.id);
                let notice = match ph_review::explanation::parse(&reply) {
                    Some(explanation) => match self.store.finish_explanation(
                        id,
                        &explanation.title(),
                        &explanation.markdown,
                        session,
                    ) {
                        Ok(()) => "The explanation is ready in the Git tab.".to_string(),
                        Err(err) => format!("Could not save the explanation: {err:#}"),
                    },
                    None => {
                        // Nothing to show for it: no one waits for it.
                        let _ = self.store.delete_explanation(id);
                        format!(
                            "No explanation in that reply (between {} and {}).",
                            ph_review::explanation::START,
                            ph_review::explanation::END
                        )
                    }
                };
                // Every view of the change shows it now.
                crate::explanations::Explanations::written(id, cx);
                self.push(
                    Entry::Notice {
                        text: notice,
                        is_error: false,
                    },
                    cx,
                );
            }
        }
    }

    /// A round's findings: built from the previous round's off the UI
    /// thread (git, files), saved, and shown as the card.
    fn record_round(&mut self, reply: String, cx: &mut Context<Self>) {
        let Some(review_id) = self.review_id else {
            return;
        };
        let Ok(Some(review)) = self.store.pr_review(review_id) else {
            return;
        };
        let store = self.store.clone();
        let worktree = self.project.path.clone();
        let agent = self.agent.name;
        let work = cx.background_spawn(async move {
            ph_review::rounds::finish(&store, &review, &reply, &worktree, agent)
        });
        cx.spawn(async move |this, cx| {
            let result = work.await;
            _ = this.update(cx, |this, cx| {
                match result {
                    Ok(Some(_)) => {
                        this.round_awaited = false;
                        let entry = Entry::review(review_id, cx);
                        this.watch_card(&entry, cx);
                        this.push(entry, cx);
                        crate::review_rounds::ReviewRounds::recorded(review_id, cx);
                    }
                    Ok(None) => {
                        // Not the review yet: something was said in between
                        // (a question, a nudge), and the agent answered
                        // that. The round stays open, and the reply that
                        // does end with the block is read as its findings.
                        this.review_turn = Some(ReviewTurn::Round);
                        if !std::mem::replace(&mut this.round_awaited, true) {
                            this.push(
                                Entry::Notice {
                                    text: "No findings block in that reply yet. The findings are read from the first reply that ends with the pilothouse-review block: go on, or ask the agent to finish with it.".into(),
                                    is_error: false,
                                },
                                cx,
                            );
                        }
                    }
                    Err(err) => this.push(
                        Entry::Notice {
                            text: format!("Could not save the review: {err:#}"),
                            is_error: true,
                        },
                        cx,
                    ),
                }
                this.persist(cx);
                cx.emit(ThreadEvent::TurnEnded);
            });
        })
        .detach();
    }

    /// A stored chat with its transcript.
    pub fn open(
        store: Store,
        project: ThreadProject,
        session: Session,
        cx: &mut Context<Self>,
    ) -> Self {
        Self::end_session_on_release(cx);
        let agent = agents::find(&session.agent_id).unwrap_or(&agents::AGENTS[0]);
        let entries: Vec<Entry> = store
            .messages(session.id)
            .unwrap_or_default()
            .iter()
            .filter_map(|message| Entry::from_stored(&message.body, cx))
            .collect();
        // A review chat works in its own worktree.
        let mut project = project;
        if let Some(cwd) = session
            .cwd
            .as_deref()
            .map(PathBuf::from)
            .filter(|cwd| cwd.is_dir())
        {
            project.path = cwd;
        }
        let review = store.pr_review_for_session(session.id).ok().flatten();
        let mut thread = Self::draft(store, project, agent, cx);
        thread.review_id = review.as_ref().map(|review| review.id);
        // A round whose findings never came (the app was closed meanwhile,
        // or the agent was asked something else first) is still open: the
        // reply that brings them is read, whenever it comes.
        if review.is_some_and(|review| review.round > 0 && !review.finished) {
            thread.review_turn = Some(ReviewTurn::Round);
            thread.round_awaited = true;
        }
        for entry in &entries {
            thread.watch_card(entry, cx);
        }
        thread.saved = entries.len();
        thread.facts_saved = session.facts.clone();
        thread.usage = thread.store.session_usage(session.id).ok().flatten();
        thread.scroller = cx.new(|cx| TranscriptScroll::new(entries.len(), cx));
        thread.entries = entries;
        thread.account = session.account.clone();
        // It shows what was chosen in it, not what new chats start in.
        thread.options =
            options::with_preferences(std::mem::take(&mut thread.options), &session.options);
        thread.session = Some(session);
        thread
    }

    pub fn session(&self) -> Option<&Session> {
        self.session.as_ref()
    }

    /// After the chat was renamed (stored already).
    pub fn set_title(&mut self, title: &str, cx: &mut Context<Self>) {
        if let Some(session) = &mut self.session {
            session.title = title.to_string();
            cx.notify();
        }
    }

    pub fn title(&self) -> SharedString {
        self.session
            .as_ref()
            .map(|session| SharedString::from(session.title.clone()))
            .unwrap_or_else(|| "New chat".into())
    }

    pub fn entries(&self) -> &[Entry] {
        &self.entries
    }

    /// Shows a history read from elsewhere (a terminal agent's session
    /// file): the first `keep` entries stay as they are, the rest become
    /// `entries`. Nothing is stored.
    pub fn show_history(&mut self, keep: usize, entries: Vec<Entry>, cx: &mut Context<Self>) {
        let keep = keep.min(self.entries.len());
        let old = self.entries.len();
        // The pictures of the entries that go are let go of with them.
        ph_ui::images::release_paths(crate::attachment_view::pictures(&self.entries[keep..]), cx);
        self.entries.truncate(keep);
        let added = entries.len();
        self.entries.extend(entries);
        self.scroller.update(cx, |scroller, cx| {
            scroller.splice(keep..old, added, cx);
        });
        cx.notify();
    }

    /// Readies entry `ix` to be drawn (see [`Entry::prepare`]).
    pub fn prepare_entry(&mut self, ix: usize, cx: &mut App) {
        if let Some(entry) = self.entries.get_mut(ix) {
            entry.prepare(cx);
            self.keep_view(ix);
        }
    }

    /// Notes that reply `ix` has its view, dropping the views of the
    /// replies drawn longest ago: each holds its parsed Markdown and laid
    /// out text, and a long run's thousands of replies held hundreds of MB.
    /// A dropped view is made again when its reply scrolls into sight.
    fn keep_view(&mut self, ix: usize) {
        if !matches!(
            self.entries.get(ix),
            Some(Entry::Agent { view: Some(_), .. })
        ) || self.views.back() == Some(&ix)
        {
            return;
        }
        self.views.retain(|&kept| kept != ix);
        self.views.push_back(ix);
        while self.views.len() > KEPT_VIEWS {
            let Some(old) = self.views.pop_front() else {
                break;
            };
            if let Some(Entry::Agent { view, .. }) = self.entries.get_mut(old) {
                *view = None;
            }
        }
    }

    pub fn scroller(&self) -> &Entity<TranscriptScroll> {
        &self.scroller
    }

    /// The agent waits for the user to answer a question (a permission).
    pub fn is_waiting(&self, cx: &gpui_kit::App) -> bool {
        self.pending
            .iter()
            .any(|request| request.read(cx).is_pending())
    }

    /// The question the agent waits on, if any (a permission request's
    /// title).
    pub fn pending_question(&self, cx: &App) -> Option<String> {
        self.pending.iter().rev().find_map(|request| {
            let request = request.read(cx);
            request.is_pending().then(|| request.title.to_string())
        })
    }

    /// The newest question still waiting for the user.
    pub fn pending_request(&self, cx: &App) -> Option<Entity<PermissionRequest>> {
        self.pending
            .iter()
            .rev()
            .find(|request| request.read(cx).is_pending())
            .cloned()
    }

    /// The last turn ended in an error (the agent failed or exited).
    pub fn failed(&self) -> bool {
        self.status == ThreadStatus::Idle
            && matches!(
                self.entries.last(),
                Some(Entry::Notice { is_error: true, .. } | Entry::SignIn { .. })
            )
    }

    /// The text of the agent's newest message.
    pub fn last_reply(&self) -> Option<String> {
        self.last_reply_text().map(str::to_string)
    }

    /// The newest reply's text, not copied (a sidebar row asks every frame).
    pub fn last_reply_text(&self) -> Option<&str> {
        self.entries.iter().rev().find_map(|entry| match entry {
            Entry::Agent { text, .. } => Some(text.as_str()),
            _ => None,
        })
    }

    pub fn status(&self) -> &ThreadStatus {
        &self.status
    }

    /// What the agent is doing, for the transcript's working row: how long
    /// it has been at it, and the step under way.
    pub fn activity(&self) -> Option<(Duration, Option<String>)> {
        if self.status == ThreadStatus::Idle {
            return None;
        }
        let elapsed = self.turn_started.map(|at| at.elapsed()).unwrap_or_default();
        let step = self.entries.iter().rev().find_map(|entry| match entry {
            Entry::User { .. } => Some(None),
            Entry::Tool(tool) if tool.is_running() => {
                let inner = tool.children.iter().rev().find(|child| child.is_running());
                Some(Some(match inner {
                    Some(child) => format!("{} › {}", tool.display_title(), child.display_title()),
                    None => tool.display_title(),
                }))
            }
            _ => None,
        });
        let step = step.flatten().or_else(|| match self.entries.last() {
            Some(Entry::Thought { .. }) => Some("Thinking".to_string()),
            Some(Entry::Agent { .. }) => Some("Writing".to_string()),
            _ => None,
        });
        Some((elapsed, step))
    }

    /// The commands the agent offers (`/name`), with their descriptions.
    pub fn commands(&self) -> &[(String, String)] {
        &self.commands
    }

    /// The agent works on its own, without a prompt of ours.
    pub fn is_background(&self) -> bool {
        self.background
    }

    pub fn queued(&self) -> &VecDeque<QueuedPrompt> {
        &self.queued
    }

    /// Keeps a message for when the agent is free.
    pub fn queue(&mut self, prompt: QueuedPrompt, cx: &mut Context<Self>) {
        self.queued.push_back(prompt);
        cx.notify();
    }

    pub fn unqueue(&mut self, ix: usize, cx: &mut Context<Self>) -> Option<QueuedPrompt> {
        let prompt = self.queued.remove(ix);
        cx.notify();
        prompt
    }

    /// Stops the current turn and sends the first queued message right away.
    pub fn send_queued_now(&mut self, cx: &mut Context<Self>) {
        if self.queued.is_empty() {
            return;
        }
        if self.status == ThreadStatus::Idle {
            self.send_next_queued(cx);
            return;
        }
        if self.can_steer(cx) {
            self.steer_next_queued(cx);
            return;
        }
        self.send_when_stopped = true;
        self.cancel(cx);
    }

    /// Whether a message can join the turn under way instead of waiting
    /// for it (the agent supports steering).
    pub fn can_steer(&self, cx: &App) -> bool {
        self.status == ThreadStatus::Working
            && self.acp_session_id.is_some()
            && self.connection.as_ref().is_some_and(|connection| {
                matches!(connection.read(cx).ready().peek(), Some(Ok(ready)) if ready.steering)
            })
    }

    /// Adds the next queued message to the turn under way. Should the
    /// turn end first, it goes as a new prompt.
    fn steer_next_queued(&mut self, cx: &mut Context<Self>) {
        let (Some(connection), Some(session_id)) =
            (self.connection.clone(), self.acp_session_id.clone())
        else {
            return;
        };
        let Some(next) = self.queued.pop_front() else {
            return;
        };
        let user_ix = self.entries.len();
        self.push(
            Entry::User {
                text: next.display.clone(),
                attachments: next.attachments.clone(),
                checkpoint: None,
            },
            cx,
        );
        // Not stored yet: the turn's own entries above it still change
        // (tools finish, the plan moves on), and what is stored is not
        // written again. The turn's end stores them all as they ended.
        let ready = connection.read(cx).ready();
        let params = json!({
            "sessionId": session_id,
            "prompt": next.blocks,
            "_meta": { "steering": { "idleBehavior": "promptRequired" } },
        });
        cx.spawn(async move |this, cx| {
            let result = async {
                let ready = ready.await?;
                ready
                    .process
                    .request("_session/steering", params)
                    .await
                    .map_err(|err| SharedString::from(format!("{err:#}")))
            }
            .await;
            _ = this.update(cx, |this, cx| match result {
                Ok(reply) if reply["outcome"] == "promptRequired" => {
                    // The turn ended meanwhile: send it as the next prompt.
                    // Its message is in the transcript already.
                    this.queued.push_front(QueuedPrompt {
                        shown_at: Some(user_ix),
                        ..next
                    });
                    this.send_next_queued(cx);
                }
                Ok(_) => {}
                Err(err) => {
                    this.queued.push_front(next);
                    this.push(
                        Entry::Notice {
                            text: format!("Could not add the message to the turn: {err}"),
                            is_error: true,
                        },
                        cx,
                    );
                }
            });
        })
        .detach();
    }

    fn send_next_queued(&mut self, cx: &mut Context<Self>) {
        let Some(connection) = self.connection.clone() else {
            return;
        };
        if self.status != ThreadStatus::Idle {
            return;
        }
        if let Some(next) = self.queued.pop_front() {
            self.resend = next.shown_at;
            self.send(
                next.display,
                next.attachments,
                next.title,
                next.blocks,
                connection,
                cx,
            );
        }
    }

    pub fn agent(&self) -> &'static AgentSpec {
        self.agent
    }

    pub fn options(&self) -> &[AgentOption] {
        &self.options
    }

    pub fn accepts_images(&self) -> bool {
        self.accepts_images
    }

    /// Whether the agent session is running (the agent can no longer change).
    pub fn has_started(&self) -> bool {
        self.acp_session_id.is_some() || self.setup.is_some() || !self.entries.is_empty()
    }

    /// The agent's own name for the session takes the place of the name
    /// the chat got from its first message (that one is the message cut
    /// short; the agent's says what the work is). A name the user gave
    /// stays.
    fn take_agent_title(&mut self, title: &str, cx: &mut Context<Self>) {
        let title = title.trim();
        let Some(session) = &mut self.session else {
            return;
        };
        if title.is_empty()
            || session.title == title
            || self.auto_title.as_deref() != Some(session.title.as_str())
        {
            return;
        }
        if self.store.rename_session(session.id, title).is_ok() {
            session.title = title.to_string();
            self.auto_title = Some(title.to_string());
            cx.emit(ThreadEvent::Renamed);
            cx.notify();
        }
    }

    /// Which of the agent's accounts the chat is in; empty for its own.
    pub fn account(&self) -> &str {
        &self.account
    }

    /// Whether the chat's account can still be another: nothing was said
    /// in it. A session only warmed up is let go for it.
    pub fn can_change_account(&self) -> bool {
        self.status == ThreadStatus::Idle
            && !self.background
            && !self
                .entries
                .iter()
                .any(|entry| matches!(entry, Entry::User { .. }))
    }

    /// Puts the chat in `account` of its agent (empty: the agent's own).
    /// Only before something is said: the agent keeps a conversation in
    /// its account's files, and it cannot move.
    pub fn set_account(&mut self, account: &str, cx: &mut Context<Self>) {
        if self.account == account || !self.can_change_account() {
            return;
        }
        // A session warmed up in the account it was in is not this one's.
        self.end_agent_session(cx);
        self.account = account.to_string();
        if let Some(session) = &mut self.session {
            let _ = self.store.set_session_account(session.id, account);
            session.account = account.to_string();
        }
        cx.notify();
    }

    /// Changes the agent. Only allowed before the agent session started.
    pub fn set_agent(&mut self, agent: &'static AgentSpec, cx: &mut Context<Self>) {
        if self.has_started() || self.agent.id == agent.id {
            return;
        }
        if let Some(session) = &mut self.session {
            if self.store.set_session_agent(session.id, agent.id).is_err() {
                return;
            }
            session.agent_id = agent.id.to_string();
        }
        self.agent = agent;
        self.connection = None;
        self.options = changeable(
            agent,
            &self.store,
            options::with_preferences(
                options::cached(&self.store, agent.id),
                &options::preferences(&self.store, agent.id),
            ),
        );
        cx.notify();
    }

    /// Before its session starts, a chat shows its agent's cached options:
    /// again once they were loaded in the background
    /// ([`crate::preload`]). One whose session runs keeps what it is set
    /// to, and takes what there is to choose from: a model the agent has
    /// learned of since the session started is listed.
    pub fn reload_cached_options(&mut self, cx: &mut Context<Self>) {
        if self.acp_session_id.is_some() || self.setup.is_some() {
            let cached = changeable(
                self.agent,
                &self.store,
                options::cached(&self.store, self.agent.id),
            );
            let mut changed = false;
            for option in &mut self.options {
                if let Some(newer) = cached
                    .iter()
                    .find(|newer| newer.id == option.id && newer.source == option.source)
                    // Only a list that still has what the chat is set to.
                    .filter(|newer| newer.kind != option.kind && newer.offers(&option.current))
                {
                    option.kind = newer.kind.clone();
                    changed = true;
                }
            }
            if changed {
                cx.notify();
            }
            return;
        }
        let options = changeable(
            self.agent,
            &self.store,
            options::with_preferences(
                options::cached(&self.store, self.agent.id),
                &options::preferences(&self.store, self.agent.id),
            ),
        );
        if options != self.options {
            self.options = options;
            cx.notify();
        }
    }

    /// Starts the agent session ahead of the first message, so pickers fill
    /// in and the first reply comes sooner. Errors surface on send instead.
    pub fn warm_up(&mut self, connection: Entity<AgentConnection>, cx: &mut Context<Self>) {
        if self.acp_session_id.is_none() {
            let setup = self.ensure_session(connection, cx);
            cx.background_spawn(async move {
                let _ = setup.await;
            })
            .detach();
        }
    }

    /// Picks `value` for option `option_id`, now and for future sessions.
    pub fn set_option(&mut self, option_id: &str, value: &str, cx: &mut Context<Self>) {
        // Cline's provider, when it is one it runs on from its start (see
        // `cline::launch_env`): Cline is started again on it.
        let pinned_before = (self.agent.id == "cline" && option_id == "provider")
            .then(|| crate::cline::pinned(&self.store));
        // In a chat nothing was said in yet, a choice is how the user wants
        // chats with this agent to start. Once something was said it is
        // this chat's own: putting one chat in plan mode must not put the
        // next one there. (Cline's provider is the agent's, always.)
        let said = self
            .entries
            .iter()
            .any(|entry| matches!(entry, Entry::User { .. }));
        if !said || pinned_before.is_some() {
            options::remember(&self.store, self.agent.id, option_id, value);
        }
        self.keep_choice(option_id, value);
        if let Some(before) = pinned_before {
            let after = crate::cline::pinned(&self.store);
            if crate::cline::needs_restart(before.as_deref(), after.as_deref()) {
                self.restart_agent(option_id, value, cx);
                return;
            }
        }
        let Some(option) = self
            .options
            .iter_mut()
            .find(|option| option.id == option_id)
        else {
            return;
        };
        let previous = std::mem::replace(&mut option.current, value.to_string());
        let option = option.clone();
        cx.notify();

        let (Some(connection), Some(session_id)) = (&self.connection, &self.acp_session_id) else {
            return; // Applied when the session starts.
        };
        let ready = connection.read(cx).ready();
        let (method, params) = option.set_request(session_id, value);
        cx.spawn(async move |this, cx| {
            let result = async {
                let ready = ready.await?;
                ready
                    .process
                    .request(method, params)
                    .await
                    .map_err(|err| SharedString::from(format!("{err:#}")))
            }
            .await;
            _ = this.update(cx, |this, cx| match result {
                Ok(response) => this.update_options(response.get("configOptions"), cx),
                Err(err) => {
                    // The agent is still on what it was: the chat says so
                    // again, instead of showing a choice that did not take.
                    if let Some(shown) = this
                        .options
                        .iter_mut()
                        .find(|shown| shown.id == option.id && shown.current == option.current)
                    {
                        shown.current = previous.clone();
                    }
                    this.keep_choice(&option.id, &previous);
                    // Gemini's refusal of a mode in a folder it does not
                    // trust reads like a fault ("internal error"): said as
                    // what it is, with what to do about it.
                    let text =
                        if this.agent.id == "gemini" && crate::gemini_trust::refuses_mode(&err) {
                            crate::gemini_trust::mode_explanation(&this.project.path)
                        } else {
                            format!("Could not change {}: {err}", option.name)
                        };
                    this.push(
                        Entry::Notice {
                            text,
                            is_error: true,
                        },
                        cx,
                    )
                }
            });
        })
        .detach();
    }

    /// Keeps a choice with the chat (once it is stored): what it is put
    /// back in when it is picked up again, whatever the agent's defaults
    /// are by then.
    fn keep_choice(&mut self, option_id: &str, value: &str) {
        let Some(session) = &mut self.session else {
            return;
        };
        if session.options.get(option_id).map(String::as_str) == Some(value) {
            return;
        }
        session
            .options
            .insert(option_id.to_string(), value.to_string());
        if let Err(err) = self.store.set_session_options(session.id, &session.options) {
            tracing::warn!("keeping a chat's choice: {err:#}");
        }
    }

    /// Starts the agent again, in every workspace, for an option it takes
    /// only at its start (`option_id` set to `value`); this chat goes on in
    /// a new session, told what was said. Not while one of its chats works:
    /// then the choice is undone.
    fn restart_agent(&mut self, option_id: &str, value: &str, cx: &mut Context<Self>) {
        let me = cx.entity_id();
        let restarted = self.status == ThreadStatus::Idle
            && crate::chats::ChatHub::restart_agent(
                self.agent.id,
                Some(me),
                self.connection.clone(),
                cx,
            );
        let Some(option) = self
            .options
            .iter_mut()
            .find(|option| option.id == option_id)
        else {
            return;
        };
        if restarted {
            option.current = value.to_string();
            self.acp_session_id = None;
            self.take_setup();
            self.connection = None;
        } else {
            // Kept as it is: the choice is the user's to make again.
            options::remember(&self.store, self.agent.id, option_id, &option.current);
            let name = option.name.clone();
            self.push(
                Entry::Notice {
                    text: format!(
                        "{} is at work in a chat: choose its {name} again when it is done.",
                        self.agent.name
                    ),
                    is_error: false,
                },
                cx,
            );
        }
        cx.notify();
    }

    /// Sends a prompt. `display` is what the user typed; `blocks` is what the
    /// agent receives (it may carry files, cards and screenshots).
    pub fn send(
        &mut self,
        display: String,
        attachments: Vec<AttachmentSummary>,
        title: String,
        blocks: Vec<ContentBlock>,
        connection: Entity<AgentConnection>,
        cx: &mut Context<Self>,
    ) {
        if self.status != ThreadStatus::Idle {
            return;
        }
        let resend = self.resend.take();
        if self.session.is_none() {
            match self
                .store
                .create_session(self.project.id, &title, self.agent.id)
            {
                Ok(mut session) => {
                    if let Some(acp_id) = &self.acp_session_id {
                        let _ = self.store.set_session_acp_id(session.id, Some(acp_id));
                        session.acp_session_id = Some(acp_id.clone());
                    }
                    if !self.account.is_empty() {
                        let _ = self.store.set_session_account(session.id, &self.account);
                        session.account = self.account.clone();
                    }
                    self.auto_title = Some(session.title.clone());
                    // What the chat starts in is its own from here on.
                    session.options = self
                        .options
                        .iter()
                        .filter(|option| !option.current.is_empty())
                        .map(|option| (option.id.clone(), option.current.clone()))
                        .collect();
                    let _ = self.store.set_session_options(session.id, &session.options);
                    if let Some(review_id) = self.review_id {
                        let cwd = self.project.path.to_string_lossy().to_string();
                        let _ = self
                            .store
                            .set_session_place(session.id, "review", Some(&cwd));
                        let _ = self.store.set_pr_review_session(review_id, session.id);
                        session.kind = "review".into();
                        session.cwd = Some(cwd);
                    } else if self.parallel {
                        let cwd = self.project.path.to_string_lossy().to_string();
                        let _ = self
                            .store
                            .set_session_place(session.id, "parallel", Some(&cwd));
                        session.kind = "parallel".into();
                        session.cwd = Some(cwd);
                    } else if self.project.read_only || self.in_folder {
                        // A GitHub chat is about the pull request its folder
                        // holds; a chat started in a folder stays there.
                        let cwd = self.project.path.to_string_lossy().to_string();
                        let _ = self.store.set_session_place(session.id, "chat", Some(&cwd));
                        session.cwd = Some(cwd);
                    }
                    cx.emit(ThreadEvent::SessionCreated(Box::new(session.clone())));
                    self.session = Some(session);
                }
                Err(err) => {
                    self.push(
                        Entry::Notice {
                            text: format!("Could not save the chat: {err:#}"),
                            is_error: true,
                        },
                        cx,
                    );
                    return;
                }
            }
        }

        // A chat whose agent session cannot be resumed gets a recap of the
        // past: one that never had a session, or whose session was started
        // anew (now, when it was warmed up, or as this message sets it up).
        let had_session = self
            .session
            .as_ref()
            .is_some_and(|session| session.acp_session_id.is_some());
        let recap_now = !self.entries.is_empty()
            && (std::mem::take(&mut self.recap_due)
                || (self.acp_session_id.is_none() && !had_session));
        let recap_later = !self.entries.is_empty() && self.acp_session_id.is_none() && had_session;
        let preamble = (recap_now || recap_later)
            .then(|| self.history_preamble(cx))
            .flatten();

        let first_message = !self
            .entries
            .iter()
            .any(|entry| matches!(entry, Entry::User { .. }));
        let label = display.clone();
        let shown = resend.filter(|ix| matches!(self.entries.get(*ix), Some(Entry::User { .. })));
        let user_ix = match shown {
            Some(ix) => ix,
            None => {
                self.push(
                    Entry::User {
                        text: display,
                        attachments,
                        checkpoint: None,
                    },
                    cx,
                );
                self.persist(cx);
                self.entries.len() - 1
            }
        };
        // The files as they are before the agent touches them, taken while
        // the agent session starts. Reviews and GitHub chats only read.
        let checkpoint = (self.review_id.is_none() && !self.project.read_only).then(|| {
            let root = self.project.path.clone();
            cx.background_spawn(async move { ph_git::checkpoint::create(&root, &label) })
        });
        self.status = ThreadStatus::Connecting;
        self.turn_started = Some(Instant::now());
        self.background = false;
        // Redraws the working row's clock each second until the turn ends.
        self._quiet = Some(cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(Duration::from_secs(1)).await;
                let working = this.update(cx, |this, cx| {
                    let working = this.status != ThreadStatus::Idle;
                    if working {
                        this.changed_last(cx);
                    }
                    working
                });
                if !working.unwrap_or(false) {
                    return;
                }
            }
        }));
        cx.notify();

        let mut prompt = Vec::new();
        let mut later_recap = None;
        if let Some(preamble) = preamble {
            if recap_now {
                prompt.push(ContentBlock::Text(TextContent::new(preamble)));
            } else {
                // Only if the session this message sets up is a new one.
                later_recap = Some(preamble);
            }
        }
        if let Some(note) = self.note_for_agent.take() {
            prompt.push(ContentBlock::Text(TextContent::new(note)));
        }
        // A chat's first message says what the workspace is made of.
        if first_message && let Some(note) = self.project.workspace_note() {
            prompt.push(ContentBlock::Text(TextContent::new(note)));
        }
        prompt.extend(blocks);
        if self.agent.quirks.text_prompts {
            prompt = crate::attachments::text_only(prompt);
        }

        let setup = self.ensure_session(connection.clone(), cx);
        let ready = connection.read(cx).ready();
        self._turn = Some(cx.spawn(async move |this, cx| {
            let result: Result<StopReason, SharedString> = async {
                let session_id = setup.await?;
                let ready = ready.await?;
                let mut prompt = prompt;
                if let Some(recap) = later_recap
                    && this
                        .update(cx, |this, _| std::mem::take(&mut this.recap_due))
                        .unwrap_or(false)
                {
                    prompt.insert(0, ContentBlock::Text(TextContent::new(recap)));
                }
                // Never let the agent start before the snapshot is taken.
                if let Some(checkpoint) = checkpoint {
                    match checkpoint.await {
                        Ok(Some(commit)) => {
                            _ = this
                                .update(cx, |this, cx| this.set_checkpoint(user_ix, commit, cx));
                        }
                        Ok(None) => {}
                        Err(err) => tracing::warn!("checkpoint failed: {err:#}"),
                    }
                }
                _ = this.update(cx, |this, cx| {
                    this.status = ThreadStatus::Working;
                    cx.notify();
                });
                let request = PromptRequest::new(session_id, prompt);
                let response = match ready
                    .process
                    .request("session/prompt", to_value(&request))
                    .await
                {
                    Ok(response) => response,
                    Err(err) => {
                        let err = SharedString::from(format!("{err:#}"));
                        // A sign-in that expired (Cline says so only now).
                        let methods = ready.sign_in.clone();
                        _ = this.update(cx, |this, cx| this.show_sign_in(&err, &methods, cx));
                        return Err(err);
                    }
                };
                // Token totals, when the agent reports them (not in the stable
                // schema yet, so read from the raw reply).
                if let Some(mut report) = response.get("usage").and_then(turn_usage) {
                    _ = this.update(cx, |this, cx| {
                        report.per_turn = counts_turn_tokens(this.agent().id);
                        this.record_usage(report, cx)
                    });
                }
                let response: PromptResponse = serde_json::from_value(response)
                    .map_err(|err| SharedString::from(format!("Unexpected prompt reply: {err}")))?;
                Ok(response.stop_reason)
            }
            .await;
            _ = this.update(cx, |this, cx| this.finish_turn(result, cx));
        }));
    }

    /// Asks the agent to stop the current turn (or its own background work).
    pub fn cancel(&mut self, cx: &mut Context<Self>) {
        // The prompt has not reached the agent yet (it or its session is
        // still starting): the turn ends here and the agent never gets it.
        // The session keeps starting, for the next message.
        if self.status == ThreadStatus::Connecting {
            self._turn = None;
            self.finish_turn(Ok(StopReason::Cancelled), cx);
            return;
        }
        // Background work has no turn of ours to end: it stops here. As
        // after a stopped turn, the queue waits unless "send now" asked.
        let background = self.background;
        if background {
            self.end_background(false, cx);
        }
        let send_after = background && std::mem::take(&mut self.send_when_stopped);
        let (Some(connection), Some(session_id)) = (&self.connection, &self.acp_session_id) else {
            if send_after {
                self.send_next_queued(cx);
            }
            return;
        };
        let ready = connection.read(cx).ready();
        let params = to_value(&CancelNotification::new(session_id.clone()));
        cx.spawn(async move |this, cx| {
            if let Ok(ready) = ready.await {
                let _ = ready.process.notify("session/cancel", params);
            }
            // Only after the cancel went, or it would stop this prompt too.
            if send_after {
                _ = this.update(cx, |this, cx| this.send_next_queued(cx));
            }
        })
        .detach();
        self.cancel_pending_permissions(cx);
        // Stopping is a request the agent answers. One that does not (a
        // tool that hangs, an agent that no longer reads) is seen as slow,
        // and Stop then ends its process.
        if self.status != ThreadStatus::Idle && self.stop_asked.is_none() {
            self.stop_asked = Some(Instant::now());
            cx.spawn(async move |this, cx| {
                cx.background_executor().timer(STOP_GRACE).await;
                _ = this.update(cx, |_, cx| cx.notify());
            })
            .detach();
        }
    }

    /// Whether the turn was asked to stop a while ago and still goes on.
    pub fn stop_is_slow(&self) -> bool {
        self.status != ThreadStatus::Idle
            && self
                .stop_asked
                .is_some_and(|asked| asked.elapsed() >= STOP_GRACE)
    }

    /// Ends the agent's process: for a turn that does not stop when asked.
    /// The process serves every chat of this agent in the workspace, so
    /// those at work lose their turn too, and are told why. Each chat picks
    /// its conversation up again with its next message.
    pub fn force_stop(&mut self, cx: &mut Context<Self>) {
        let me = cx.entity_id();
        let name = self.agent.name;
        if let Some(connection) = self.connection.take() {
            connection.update(cx, |connection, cx| {
                connection.end(
                    Some(me),
                    format!("{name} was stopped from another chat. Send a message to go on.")
                        .into(),
                    cx,
                )
            });
        }
        // The prompt's answer will not come: nothing waits for it.
        self._turn = None;
        self.acp_session_id = None;
        self.take_setup();
        self.reads_this_turn = false;
        self.app_tools_this_turn = false;
        if self.background {
            self.end_background(false, cx);
        } else if self.status != ThreadStatus::Idle {
            self.finish_turn(Ok(StopReason::Cancelled), cx);
        }
        self.push(
            Entry::Notice {
                text: format!(
                    "{name} did not stop when asked, so its process was ended. Your next message starts it again."
                ),
                is_error: false,
            },
            cx,
        );
        self.persist(cx);
    }

    /// Runs an agent-handled sign-in, then asks the user to retry.
    pub fn sign_in(&mut self, method: SignInMethod, cx: &mut Context<Self>) {
        let Some(connection) = self.connection.clone() else {
            return;
        };
        let task = connection.update(cx, |connection, cx| {
            connection.sign_in(method.id.clone(), cx)
        });
        self.push(
            Entry::Notice {
                text: format!(
                    "Signing in with {}… finish in your browser if it opens.",
                    method.name
                ),
                is_error: false,
            },
            cx,
        );
        cx.spawn(async move |this, cx| {
            let result = task.await;
            _ = this.update(cx, |this, cx| {
                let text = match result {
                    Ok(()) => "Signed in. Send your message again.".to_string(),
                    Err(err) => err.to_string(),
                };
                // A failed session setup is forgotten, so the next send retries.
                this.setup = None;
                this.push(
                    Entry::Notice {
                        text,
                        is_error: false,
                    },
                    cx,
                );
            });
        })
        .detach();
    }

    /// Applies one streamed update from the agent. `parent` is the tool call
    /// of the subagent that sent it, if one did.
    pub fn apply_update(
        &mut self,
        update: SessionUpdate,
        parent: Option<String>,
        cx: &mut Context<Self>,
    ) {
        match &update {
            SessionUpdate::ConfigOptionUpdate(update) => {
                let raw = serde_json::to_value(&update.config_options).unwrap_or(Value::Null);
                self.update_options(Some(&raw), cx);
                return;
            }
            SessionUpdate::CurrentModeUpdate(update) => {
                if let Some(mode) = self
                    .options
                    .iter_mut()
                    .find(|option| option.category == options::OptionCategory::Mode)
                {
                    mode.current = update.current_mode_id.0.to_string();
                    // The agent changed it (out of plan mode once the plan
                    // was approved): the chat keeps that.
                    let (id, value) = (mode.id.clone(), mode.current.clone());
                    self.keep_choice(&id, &value);
                    cx.notify();
                }
                return;
            }
            // The agent's own name for the session (Claude Code and Codex
            // name one after a turn or two).
            SessionUpdate::SessionInfoUpdate(info) => {
                let title = serde_json::to_value(info)
                    .ok()
                    .and_then(|info| info["title"].as_str().map(str::to_string));
                if let Some(title) = title {
                    self.take_agent_title(&title, cx);
                }
                return;
            }
            SessionUpdate::AvailableCommandsUpdate(update) => {
                self.commands = update
                    .available_commands
                    .iter()
                    .map(|command| (command.name.clone(), command.description.clone()))
                    .collect();
                return;
            }
            SessionUpdate::UsageUpdate(update) => {
                self.record_usage(
                    UsageReport {
                        cost: update
                            .cost
                            .as_ref()
                            .map(|cost| (cost.amount, cost.currency.clone())),
                        context: Some((update.used, update.size)),
                        ..Default::default()
                    },
                    cx,
                );
                return;
            }
            // A resumed session replays its history; the transcript is already local.
            _ if self.replaying => return,
            // Taking in a session's history: its user messages too.
            SessionUpdate::UserMessageChunk(chunk) if self.importing => {
                let Some(text) = block_text(&chunk.content) else {
                    return;
                };
                match self.entries.last_mut() {
                    Some(Entry::User { text: known, .. }) => {
                        known.push_str(&text);
                        self.changed_last(cx);
                    }
                    _ => self.push(
                        Entry::User {
                            text,
                            attachments: Vec::new(),
                            checkpoint: None,
                        },
                        cx,
                    ),
                }
                return;
            }
            _ => {}
        }
        self.last_update = Instant::now();
        // New work, not a late update to the turn that just ended.
        let starts_work = matches!(
            update,
            SessionUpdate::AgentMessageChunk(_)
                | SessionUpdate::AgentThoughtChunk(_)
                | SessionUpdate::ToolCall(_)
        );
        if starts_work
            && !self.importing
            && self.status == ThreadStatus::Idle
            && self.connection.is_some()
        {
            self.start_background(cx);
        }
        // A subagent's steps go under the tool call that started it.
        if let Some(ix) = parent.as_deref().and_then(|parent| self.tool_index(parent)) {
            if let Entry::Tool(tool) = &mut self.entries[ix] {
                match &update {
                    SessionUpdate::ToolCall(call) => tool.child_call(call),
                    SessionUpdate::ToolCallUpdate(update) => tool.child_update(update),
                    SessionUpdate::AgentMessageChunk(chunk) => {
                        if let Some(text) = block_text(&chunk.content) {
                            tool.push_agent_text(&text);
                        }
                    }
                    _ => return,
                }
            }
            self.changed(ix, cx);
            return;
        }
        match update {
            SessionUpdate::AgentMessageChunk(chunk) => {
                let Some(text) = block_text(&chunk.content) else {
                    return;
                };
                if let Some(Entry::Agent {
                    text: existing,
                    view,
                }) = self.entries.last_mut()
                {
                    existing.push_str(&text);
                    if let Some(view) = view {
                        view.update(cx, |view, cx| view.push_str(&text, cx));
                    }
                    self.changed_last(cx);
                } else {
                    let entry = Entry::agent(text, cx);
                    self.push(entry, cx);
                    self.keep_view(self.entries.len() - 1);
                }
            }
            SessionUpdate::AgentThoughtChunk(chunk) => {
                let Some(text) = block_text(&chunk.content) else {
                    return;
                };
                if let Some(Entry::Thought { text: existing, .. }) = self.entries.last_mut() {
                    existing.push_str(&text);
                    self.changed_last(cx);
                } else {
                    self.push(
                        Entry::Thought {
                            text,
                            expanded: false,
                        },
                        cx,
                    );
                }
            }
            SessionUpdate::ToolCall(call) => {
                let tool = ToolEntry::from_call(&call);
                match self.tool_index(&tool.id) {
                    Some(ix) => {
                        self.entries[ix] = Entry::Tool(tool);
                        self.changed(ix, cx);
                    }
                    None => self.push(Entry::Tool(tool), cx),
                }
            }
            SessionUpdate::ToolCallUpdate(update) => {
                if let Some(ix) = self.tool_index(&update.tool_call_id.0) {
                    if let Entry::Tool(tool) = &mut self.entries[ix] {
                        tool.apply(&update);
                    }
                    self.changed(ix, cx);
                }
            }
            SessionUpdate::Plan(plan) => {
                let items: Vec<PlanItem> = plan
                    .entries
                    .iter()
                    .map(|item| PlanItem {
                        content: item.content.clone(),
                        status: (&item.status).into(),
                    })
                    .collect();
                // One plan per turn: replace it as the agent revises it.
                let turn_start = self
                    .entries
                    .iter()
                    .rposition(|entry| matches!(entry, Entry::User { .. }))
                    .unwrap_or(0);
                let existing = self.entries[turn_start..]
                    .iter()
                    .position(|entry| matches!(entry, Entry::Plan(_)))
                    .map(|offset| turn_start + offset);
                match existing {
                    Some(ix) => {
                        self.entries[ix] = Entry::Plan(items);
                        self.changed(ix, cx);
                    }
                    None => self.push(Entry::Plan(items), cx),
                }
            }
            _ => {}
        }
    }

    /// Shows a permission question inline and in the approval inbox.
    pub fn request_permission(
        &mut self,
        request: RequestPermissionRequest,
        respond: impl FnOnce(Option<String>, &mut App) + 'static,
        cx: &mut Context<Self>,
    ) {
        let title = request
            .tool_call
            .fields
            .title
            .as_ref()
            .map(|title| {
                let fields = &request.tool_call.fields;
                let kind = fields
                    .kind
                    .as_ref()
                    .map_or(crate::transcript::ToolKindLabel::Other, Into::into);
                ToolEntry {
                    title: crate::transcript::readable_title(
                        title,
                        kind,
                        fields.raw_input.as_ref(),
                    ),
                    ..ToolEntry::placeholder()
                }
                .display_title()
            })
            .or_else(|| {
                self.tool_index(&request.tool_call.tool_call_id.0)
                    .and_then(|ix| match &self.entries[ix] {
                        Entry::Tool(tool) => Some(tool.display_title()),
                        _ => None,
                    })
            })
            .unwrap_or_else(|| "Use a tool".to_string());
        // A review, a quick question or a GitHub chat only reads: let it,
        // without waking anyone up.
        // App tools allowed for the turn (or always, in Studio) run too.
        let reads_only = self.review_id.is_some()
            || self.review_turn.is_some()
            || self.reads_this_turn
            || self.project.read_only;
        let app_tools = self.app_tools_this_turn || self.app_tools_always;
        // The files of the decks and whiteboards made from this workspace:
        // its chats work on those as a deck's or a board's own chat does.
        let decks: Vec<std::path::PathBuf> = crate::own_files::of(self.project.id, cx).to_vec();
        if reads_only || app_tools || self.own_files.is_some() || !decks.is_empty() {
            let known =
                self.tool_index(&request.tool_call.tool_call_id.0)
                    .and_then(|ix| match &self.entries[ix] {
                        Entry::Tool(tool) => Some(tool.clone()),
                        _ => None,
                    });
            use agent_client_protocol_schema::v1::ToolKind;
            let kind =
                request
                    .tool_call
                    .fields
                    .kind
                    .or(known.as_ref().map(|tool| match tool.kind {
                        ToolKindLabel::Read => ToolKind::Read,
                        ToolKindLabel::Search => ToolKind::Search,
                        ToolKindLabel::Think => ToolKind::Think,
                        ToolKindLabel::Execute => ToolKind::Execute,
                        ToolKindLabel::Edit => ToolKind::Edit,
                        ToolKindLabel::Delete => ToolKind::Delete,
                        ToolKindLabel::Move => ToolKind::Move,
                        _ => ToolKind::Other,
                    }));
            let raw_input = request.tool_call.fields.raw_input.clone();
            let allow = request.options.iter().find(|option| {
                matches!(
                    option.kind,
                    agent_client_protocol_schema::v1::PermissionOptionKind::AllowOnce
                )
            });
            // Antigravity can only go on with every permission for the rest
            // of the turn: that is the user's to give, never automatic.
            let escalates = title.contains("with every permission");
            if let Some(allow) = allow
                && !escalates
                && ((reads_only
                    && crate::review_policy::allows(kind, raw_input.as_ref(), &self.project.path))
                    || (app_tools
                        && crate::review_policy::is_app_tool(kind, &title, raw_input.as_ref()))
                    || self.own_files.as_ref().is_some_and(|folder| {
                        crate::review_policy::changes_within(
                            kind,
                            raw_input.as_ref(),
                            folder,
                            &self.project.path,
                        )
                    })
                    || (!decks.is_empty()
                        && !self.project.read_only
                        && (crate::review_policy::is_deck_tool(kind, &title, raw_input.as_ref())
                            || crate::review_policy::is_board_tool(
                                kind,
                                &title,
                                raw_input.as_ref(),
                            )
                            || decks.iter().any(|folder| {
                                crate::review_policy::changes_within(
                                    kind,
                                    raw_input.as_ref(),
                                    folder,
                                    &self.project.path,
                                )
                            }))))
            {
                respond(Some(allow.option_id.0.to_string()), cx);
                return;
            }
            // A GitHub chat never changes files: refused without asking.
            let reject = request.options.iter().find(|option| {
                matches!(
                    option.kind,
                    agent_client_protocol_schema::v1::PermissionOptionKind::RejectOnce
                )
            });
            if self.project.read_only
                && matches!(
                    kind,
                    Some(ToolKind::Edit | ToolKind::Delete | ToolKind::Move)
                )
                && let Some(reject) = reject
            {
                respond(Some(reject.option_id.0.to_string()), cx);
                self.push(
                    Entry::Notice {
                        text: format!(
                            "Refused “{title}”: chats in the GitHub view only read. Make changes from a workspace."
                        ),
                        is_error: false,
                    },
                    cx,
                );
                return;
            }
        }
        let source = format!("{} · {}", self.project.name, self.title());
        let choices = request
            .options
            .iter()
            .map(PermissionChoice::from_option)
            .collect();
        // The call as the transcript knows it, with what the question adds.
        let mut tool = self
            .tool_index(&request.tool_call.tool_call_id.0)
            .and_then(|ix| match &self.entries[ix] {
                Entry::Tool(tool) => Some(tool.clone()),
                _ => None,
            })
            .unwrap_or_else(ToolEntry::placeholder);
        tool.apply(&request.tool_call);
        // Approving a plan: the plan goes in the card, to read before
        // answering.
        let is_plan = request.tool_call.fields.kind
            == Some(agent_client_protocol_schema::v1::ToolKind::SwitchMode);
        let plan = is_plan
            .then(|| tool.output.clone())
            .filter(|plan| !plan.trim().is_empty())
            .map(|plan| cx.new(|cx| crate::reply::Reply::new(&plan, cx)));
        // Anything else: the command, the edit or the tool's input, whole.
        let asked = if is_plan {
            crate::permission::Asked::default()
        } else {
            // The card names files from the workspace's folder, as the
            // transcript does.
            let root = self.project.path.clone();
            for diff in &mut tool.diffs {
                let (folder, name) = crate::entry_view::shown_path(&diff.path, Some(&root));
                diff.path = format!("{folder}{name}");
            }
            crate::permission::Asked::of(
                &title,
                tool.kind,
                request.tool_call.fields.raw_input.as_ref(),
                tool.diffs,
            )
        };
        let permission = cx.new(|_| {
            let mut permission =
                PermissionRequest::new(source.into(), title.into(), choices, respond);
            permission.plan = plan;
            permission.asked = asked;
            permission
        });
        self.add_request(permission, cx);
    }

    /// The subagents of the latest turn, with their entry index.
    pub fn subagents(&self) -> Vec<(usize, &ToolEntry)> {
        let turn = self
            .entries
            .iter()
            .rposition(|entry| matches!(entry, Entry::User { .. }))
            .map_or(0, |user| user + 1);
        self.entries[turn..]
            .iter()
            .enumerate()
            .filter_map(|(at, entry)| match entry {
                Entry::Tool(tool) if tool.is_subagent() => Some((turn + at, tool)),
                _ => None,
            })
            .collect()
    }

    /// Shows entry `ix` (scrolled to, its details open).
    pub fn reveal(&mut self, ix: usize, cx: &mut Context<Self>) {
        if let Some(Entry::Tool(tool)) = self.entries.get_mut(ix)
            && !tool.expanded
        {
            tool.expanded = true;
        }
        // In a closed run, open it.
        if crate::view_mode::ViewMode::current(cx) == crate::view_mode::ViewMode::Normal
            && let Some(run) = crate::transcript::run_of(&self.entries, ix)
            && let Some(key) = crate::transcript::run_tools(&self.entries, run.clone())
                .first()
                .map(|tool| tool.id.clone())
        {
            self.open_runs.insert(key);
            self.scroller
                .update(cx, |scroller, cx| scroller.remeasure_items(run, cx));
        }
        self.changed(ix, cx);
        self.scroller
            .update(cx, |scroller, cx| scroller.scroll_to_item(ix, cx));
    }

    /// Whether the agent's tool call `id` is in this chat (or one of its
    /// subagents').
    pub fn has_tool_call(&self, id: &str) -> bool {
        self.entries.iter().any(|entry| match entry {
            Entry::Tool(tool) => tool.id == id || tool.children.iter().any(|child| child.id == id),
            _ => false,
        })
    }

    /// The agent asks a question with a form: a card to answer in the chat
    /// and the inbox.
    pub fn ask(
        &mut self,
        form: crate::form::Form,
        respond: impl FnOnce(crate::permission::Reply, &mut App) + 'static,
        cx: &mut Context<Self>,
    ) {
        let source = format!("{} · {}", self.project.name, self.title());
        let question = cx.new(|_| PermissionRequest::question(source.into(), form, respond));
        self.add_request(question, cx);
    }

    /// Shows a question in the chat and the inbox; its card is measured
    /// again as it is answered (here or in the inbox).
    fn add_request(&mut self, request: Entity<PermissionRequest>, cx: &mut Context<Self>) {
        ApprovalInbox::add(&request, cx);
        cx.observe(&request, |thread, request, cx| {
            // An answered question stays answered.
            thread
                .pending
                .retain(|pending| pending.read(cx).is_pending());
            if let Some(ix) = thread
                .entries
                .iter()
                .rposition(|entry| matches!(entry, Entry::Permission(known) if *known == request))
            {
                thread.changed(ix, cx);
            }
        })
        .detach();
        self.pending.push(request.clone());
        self.push(Entry::Permission(request), cx);
    }

    /// The agent process died: end the turn with its last words.
    pub fn agent_exited(&mut self, message: SharedString, cx: &mut Context<Self>) {
        self.acp_session_id = None;
        self.reads_this_turn = false;
        self.app_tools_this_turn = false;
        self.take_setup();
        self.connection = None;
        if self.status != ThreadStatus::Idle {
            // The prompt's own failure ("the agent process exited") would
            // end the turn a second time, saying less.
            self._turn = None;
            self.finish_turn(Err(message), cx);
        }
    }

    /// Where the output of the open command `id` is scrolled to.
    pub fn output_scroll(&self, id: &str) -> Option<gpui_kit::ScrollHandle> {
        self.output_scrolls.get(id).cloned()
    }

    pub fn toggle_expanded(&mut self, ix: usize, cx: &mut Context<Self>) {
        match self.entries.get_mut(ix) {
            Some(Entry::Tool(tool)) => {
                tool.expanded = !tool.expanded;
                if tool.expanded && tool.kind == crate::transcript::ToolKindLabel::Execute {
                    let scroll = gpui_kit::ScrollHandle::new();
                    scroll.scroll_to_bottom();
                    self.output_scrolls.insert(tool.id.clone(), scroll);
                } else {
                    self.output_scrolls.remove(&tool.id);
                }
            }
            Some(Entry::Thought { expanded, .. }) => *expanded = !*expanded,
            _ => return,
        }
        self.changed(ix, cx);
    }

    /// Sets up the agent session once: resume the stored one if the agent can,
    /// else start a new one; then apply the user's remembered options.
    fn ensure_session(
        &mut self,
        connection: Entity<AgentConnection>,
        cx: &mut Context<Self>,
    ) -> SetupTask {
        if let Some(setup) = &self.setup {
            return setup.clone();
        }
        // This set-up is the chat's from here; one before it that is still
        // under way is not any more (see `setup_generation`).
        self.setup_generation += 1;
        let generation = self.setup_generation;
        self.connection = Some(connection.clone());
        let ready = connection.read(cx).ready();
        let cwd = self.project.path.clone();
        let agent = self.agent;
        let resume_id = self
            .session
            .as_ref()
            .and_then(|session| session.acp_session_id.clone());
        // The agent's defaults, with the chat's own choices over them.
        let mut prefs = options::preferences(&self.store, agent.id);
        if let Some(session) = &self.session {
            prefs.extend(session.options.clone());
        }
        let store = self.store.clone();
        let mcp = pilothouse_mcp_server(&cwd, agent.id, self.project.id);
        // The servers set up in Settings → MCP & skills, for every agent.
        let extra_mcp = crate::mcp_config::for_session(&self.store);
        let extra_dirs = self.project.extra_dirs.clone();

        let task = cx.spawn(async move |this, cx| -> Result<String, SharedString> {
            let ready: Ready = match ready.await {
                Ok(ready) => ready,
                Err(err) => {
                    let _ = this.update(cx, |this, cx| {
                        if this.setup_generation == generation {
                            this.offer_sign_in(&err, &[], cx)
                        }
                    });
                    return Err(err);
                }
            };
            let mcp_servers: Vec<McpServer> = mcp.into_iter().chain(extra_mcp).collect();
            let extra: Vec<String> = extra_dirs
                .iter()
                .map(|dir| dir.to_string_lossy().into_owned())
                .collect();

            // Resume when possible; fall back to a fresh session.
            let mut response: Option<(String, Value)> = None;
            let can_load = ready.load_session && !agent.quirks.no_session_load;
            if let (Some(resume_id), true) = (&resume_id, can_load) {
                // The agent plays the session back. PilotHouse keeps its own
                // transcript, so the replay is dropped, except for a chat
                // that has none: one resumed from the agent's own sessions
                // (a CLI's), which takes it as its history.
                // Listen for the replay, which comes before the answer.
                let weak = this.clone();
                let replay_id = resume_id.clone();
                // Not for a set-up the chat let go of: its replay is no
                // one's to take in.
                let listening = this
                    .update(cx, |this, cx| {
                        if this.setup_generation != generation {
                            return false;
                        }
                        this.replaying = !this.entries.is_empty();
                        this.importing = !this.replaying;
                        connection.update(cx, |connection, _| {
                            connection.register_thread(replay_id, weak)
                        });
                        true
                    })
                    .unwrap_or(false);
                let mut params =
                    json!({ "sessionId": resume_id, "cwd": cwd, "mcpServers": mcp_servers });
                if !extra.is_empty() {
                    params["additionalDirectories"] = json!(extra);
                }
                if let Ok(result) = ready.process.request("session/load", params).await {
                    response = Some((resume_id.clone(), result));
                }
                let _ = this.update(cx, |this, cx| {
                    // Unless a newer set-up is under way: it may be taking
                    // in a replay of its own, which is its to end.
                    if listening && (this.setup_generation == generation || this.setup.is_none()) {
                        this.replaying = false;
                        this.importing = false;
                        this.persist(cx);
                    }
                });
            }
            let resumed = response.is_some();
            let (session_id, result) = match response {
                Some(found) => found,
                None => {
                    let mut params = json!({ "cwd": cwd, "mcpServers": mcp_servers });
                    if !extra.is_empty() {
                        params["additionalDirectories"] = json!(extra);
                    }
                    let result = match ready.process.request("session/new", params).await {
                        Ok(result) => result,
                        Err(err) => {
                            let err =
                                SharedString::from(format!("Could not start a session: {err:#}"));
                            let methods = ready.sign_in.clone();
                            let _ = this.update(cx, |this, cx| {
                                if this.setup_generation == generation {
                                    this.offer_sign_in(&err, &methods, cx)
                                }
                            });
                            return Err(err);
                        }
                    };
                    let id = result
                        .get("sessionId")
                        .and_then(Value::as_str)
                        .ok_or_else(|| SharedString::from("The agent did not return a session id"))?
                        .to_string();
                    (id, result)
                }
            };

            let offered = changeable(agent, &store, options::parse_session_options(&result));
            // Whether a mode asked for was refused for the folder's sake:
            // said in the chat, which else shows another mode in silence.
            let mut refused_mode = false;
            // Apply remembered choices the agent did not pick itself. One
            // the agent refuses here is left out (Gemini takes a mode that
            // acts without asking only in a folder it trusts): the chat
            // shows what the session is on, not what was asked for.
            for option in &offered {
                if let Some(value) = prefs
                    .get(&option.id)
                    .filter(|value| **value != option.current && option.offers(value))
                {
                    let (method, params) = option.set_request(&session_id, value);
                    if let Err(err) = ready.process.request(method, params).await {
                        tracing::info!(
                            "{} did not take the remembered {}: {err:#}",
                            agent.name,
                            option.name
                        );
                        prefs.remove(&option.id);
                        refused_mode |= agent.id == "gemini"
                            && crate::gemini_trust::refuses_mode(&format!("{err:#}"));
                    }
                }
            }
            let weak = this.clone();
            let id = session_id.clone();
            let _ = this.update(cx, |this, cx| {
                // Let go of meanwhile (another account was picked, the
                // agent ended): the session is not the chat's. Whoever let
                // go of it closes it, by the id returned below.
                if this.setup_generation != generation {
                    return;
                }
                this.acp_session_id = Some(id.clone());
                if refused_mode {
                    this.push(
                        Entry::Notice {
                            text: crate::gemini_trust::mode_explanation(&this.project.path),
                            is_error: false,
                        },
                        cx,
                    );
                }
                // The chat had a session the agent did not take back: it
                // starts over in this one.
                this.recap_due = resume_id.is_some() && !resumed;
                if this.recap_due {
                    // Said, not done quietly: the agent no longer knows
                    // what it knew, only what the summary tells it.
                    let why = if can_load {
                        "could not open its own record of this chat"
                    } else {
                        "cannot pick a chat up where it left off"
                    };
                    this.push(
                        Entry::Notice {
                            text: format!(
                                "{} {why}, so it starts fresh here. It is given a summary of what was said, not all it knew.",
                                agent.name
                            ),
                            is_error: false,
                        },
                        cx,
                    );
                }
                this.accepts_images = ready.images && !agent.quirks.text_prompts;
                if !offered.is_empty() {
                    let gone = this.forget_model_gone(&offered);
                    options::cache(&this.store, agent.id, &offered);
                    this.options = options::with_preferences(offered, &prefs);
                    if let Some(gone) = gone {
                        let now = this
                            .options
                            .iter()
                            .find(|option| option.category == options::OptionCategory::Model)
                            .map(AgentOption::current_name)
                            .unwrap_or_default();
                        this.push(
                            Entry::Notice {
                                text: format!(
                                    "{} no longer offers {gone}, the model chosen for this chat. It goes on with {now}.",
                                    agent.name
                                ),
                                is_error: false,
                            },
                            cx,
                        );
                    }
                }
                if let Some(session) = &mut this.session {
                    session.acp_session_id = Some(id.clone());
                    let _ = this.store.set_session_acp_id(session.id, Some(&id));
                }
                connection.update(cx, |connection, _| connection.register_thread(id, weak));
                cx.notify();
            });
            Ok(session_id)
        });
        let setup = task.shared();
        self.setup = Some(setup.clone());
        setup
    }

    /// When setup failed for lack of a login, offer the agent's sign-in methods.
    fn offer_sign_in(
        &mut self,
        error: &SharedString,
        methods: &[SignInMethod],
        cx: &mut Context<Self>,
    ) {
        self.setup = None;
        self.show_sign_in(error, methods, cx);
    }

    /// The agent's ways to sign in, when `error` says it needs one.
    fn show_sign_in(
        &mut self,
        error: &SharedString,
        methods: &[SignInMethod],
        cx: &mut Context<Self>,
    ) {
        if needs_login(error) && !methods.is_empty() {
            // Gemini asks for a login where it does not read the key the
            // user saved: said as what it is.
            let untrusted = self.agent.id == "gemini"
                && dirs::home_dir().is_some_and(|home| {
                    let environment = crate::profiles::Profiles::known()
                        .of(self.agent.id)
                        .environment_for(&self.account);
                    let var = |name: &str| {
                        environment
                            .iter()
                            .find(|(known, _)| known == name)
                            .map(|(_, value)| value.clone())
                            .or_else(|| ph_env::var(name).map(str::to_string))
                    };
                    crate::gemini_trust::keeps_saved_key_from(&self.project.path, &home, &var)
                });
            let (title, message) = if untrusted {
                (
                    Some(format!("{} does not trust this folder", self.agent.name)),
                    crate::gemini_trust::explanation(&self.project.path),
                )
            } else {
                (None, error.to_string())
            };
            self.push(
                Entry::SignIn {
                    title,
                    message,
                    methods: methods.to_vec(),
                },
                cx,
            );
        }
    }

    /// The model chosen in this chat, by the name it went by, when the
    /// agent's session does not offer it any more (`offered`). It was not
    /// asked for (see `ensure_session`), so the session is on the model the
    /// agent started it on; the choice is let go of, so this is found, and
    /// said, once.
    fn forget_model_gone(&mut self, offered: &[AgentOption]) -> Option<String> {
        let session = self.session.as_mut()?;
        let (option_id, value) = options::model_gone(offered, &session.options)?;
        session.options.remove(&option_id);
        if let Err(err) = self.store.set_session_options(session.id, &session.options) {
            tracing::warn!("letting go of a chat's model: {err:#}");
        }
        // The name it had in the list the chat showed until now.
        let name = self
            .options
            .iter()
            .find(|option| option.id == option_id)
            .and_then(|option| option.name_of(&value))
            .unwrap_or(&value)
            .to_string();
        Some(name)
    }

    fn update_options(&mut self, raw: Option<&Value>, cx: &mut Context<Self>) {
        let Some(raw) = raw else {
            return;
        };
        let mut options = changeable(self.agent, &self.store, options::parse_options(raw));
        if options.is_empty() {
            return;
        }
        // A model or mode from the older lists stays unless replaced.
        let older = self.options.iter().filter(|option| {
            option.source != options::OptionSource::ConfigOption
                && !options.iter().any(|new| new.category == option.category)
        });
        options.extend(older.cloned().collect::<Vec<_>>());
        options::cache(&self.store, self.agent.id, &options);
        self.options = options;
        cx.notify();
    }

    /// The agent sent updates with no turn of ours running: Claude Code
    /// carries on by itself after background work. Shown as working until it
    /// goes quiet.
    fn start_background(&mut self, cx: &mut Context<Self>) {
        self.start_background_from(self.entries.len(), cx)
    }

    /// [`Self::start_background`], counting tools from entry `started` on as
    /// work still going.
    fn start_background_from(&mut self, started: usize, cx: &mut Context<Self>) {
        self.background = true;
        self.status = ThreadStatus::Working;
        self.turn_started = Some(Instant::now());
        self._quiet = Some(cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(Duration::from_secs(1)).await;
                let done = this.update(cx, |this, cx| {
                    let quiet = this.last_update.elapsed();
                    let running = this.tools_running_from(started);
                    let done = !this.background
                        || (quiet > BACKGROUND_QUIET && !running)
                        || quiet > BACKGROUND_SILENT;
                    if done && this.background {
                        this.end_background(true, cx);
                    }
                    cx.notify();
                    done
                });
                if done.unwrap_or(true) {
                    return;
                }
            }
        }));
        cx.notify();
    }

    /// The agent's own work is over (`send_queued`: it ended by itself, so
    /// a queued message goes now).
    fn end_background(&mut self, send_queued: bool, cx: &mut Context<Self>) {
        self.background = false;
        self.status = ThreadStatus::Idle;
        self.turn_started = None;
        self.stop_asked = None;
        self.changed_last(cx);
        self.persist(cx);
        cx.emit(ThreadEvent::TurnEnded);
        cx.notify();
        if send_queued {
            self.send_next_queued(cx);
        }
    }

    /// Whether a tool (or a subagent's step) from entry `from` on still runs.
    fn tools_running_from(&self, from: usize) -> bool {
        self.entries[from.min(self.entries.len())..]
            .iter()
            .any(|entry| matches!(entry, Entry::Tool(tool) if tool.is_busy()))
    }

    fn finish_turn(&mut self, result: Result<StopReason, SharedString>, cx: &mut Context<Self>) {
        // The reply ended, but subagents or tools sent to the background
        // still work (Claude Code): the chat stays at work, and is done
        // only once they are, so "finished" is not said too early.
        let turn_start = self
            .entries
            .iter()
            .rposition(|entry| matches!(entry, Entry::User { .. }))
            .unwrap_or(0);
        let carries_on = matches!(result, Ok(StopReason::EndTurn))
            && self.agent.id == "claude"
            && self.connection.is_some()
            && self.tools_running_from(turn_start);
        if !carries_on {
            cx.emit(ThreadEvent::TurnEnded);
        }
        self.status = ThreadStatus::Idle;
        self.turn_started = None;
        self.stop_asked = None;
        // The working row goes and the turn's summary comes.
        self.changed_last(cx);
        self.reads_this_turn = false;
        self.app_tools_this_turn = false;
        self.cancel_pending_permissions(cx);
        let notice = |text: &str, is_error| Entry::Notice {
            text: text.to_string(),
            is_error,
        };
        let result_kind = result.as_ref().ok().cloned();
        let result_failed = result.is_err();
        // A turn that did not finish has no answer to read; what is said
        // next is conversation.
        if !matches!(result_kind, Some(StopReason::EndTurn)) {
            // An explanation that will not come is not waited for.
            if let Some(ReviewTurn::Explanation { id }) = self.review_turn.take() {
                let _ = self.store.delete_explanation(id);
                crate::explanations::Explanations::written(id, cx);
            }
        }
        match result {
            Ok(StopReason::EndTurn) => self.record_review(cx),
            Ok(StopReason::Cancelled) => self.push(notice("Stopped.", false), cx),
            Ok(StopReason::MaxTokens) => {
                self.push(notice("The agent hit its output limit.", true), cx)
            }
            Ok(StopReason::Refusal) => {
                self.push(notice("The agent declined to continue.", true), cx)
            }
            Ok(_) => {}
            // A sign-in card was already shown for login problems.
            Err(_) if matches!(self.entries.last(), Some(Entry::SignIn { .. })) => {}
            Err(message) => {
                let text = if needs_login(&message) {
                    format!("{message}\n\n{}", self.agent.login_hint)
                } else {
                    message.to_string()
                };
                self.push(notice(&text, true), cx);
            }
        }
        if carries_on {
            // Stored when the work ends, as it ended (what is stored is not
            // written again: a tool stored running would stay running).
            // Queued messages wait for it too.
            cx.notify();
            self.start_background_from(turn_start, cx);
            return;
        }
        self.persist(cx);
        cx.notify();
        // Messages written meanwhile go next: after a finished turn, or at
        // once when the user asked to stop for one.
        let stopped = matches!(result_kind, Some(StopReason::Cancelled)) || result_failed;
        if !stopped || std::mem::take(&mut self.send_when_stopped) {
            self.send_next_queued(cx);
        }
    }

    fn cancel_pending_permissions(&mut self, cx: &mut Context<Self>) {
        for request in std::mem::take(&mut self.pending) {
            request.update(cx, |request, cx| request.cancel(cx));
        }
    }

    /// Writes entries that are not stored yet (drafts store nothing).
    /// Stores what is not stored yet (the app quits mid-turn).
    pub(crate) fn persist_now(&mut self, cx: &mut Context<Self>) {
        self.persist(cx);
    }

    fn persist(&mut self, cx: &mut Context<Self>) {
        let Some(session) = &self.session else {
            return;
        };
        // One transaction for all of them; on failure nothing counts as
        // saved, so the next save tries again.
        let mut stored = Vec::new();
        let mut users = Vec::new();
        for (ix, entry) in self.entries.iter().enumerate().skip(self.saved) {
            let Some((role, body)) = entry.to_stored(cx) else {
                continue;
            };
            if matches!(entry, Entry::User { .. }) {
                users.push((ix, stored.len()));
            }
            stored.push((role, body));
        }
        match self.store.append_messages(session.id, &stored) {
            Ok(ids) => {
                for (ix, at) in users {
                    if let Some(id) = ids.get(at) {
                        self.user_message_ids.insert(ix, *id);
                    }
                }
                self.saved = self.entries.len();
            }
            Err(err) => tracing::warn!("saving chat messages failed: {err:#}"),
        }
        self.save_facts();
    }

    /// What the chat did, in numbers: the files and lines its edits
    /// changed, and what it ran to check them.
    fn facts(&self) -> ph_store::sessions::SessionFacts {
        let (files, added, removed) = crate::transcript::turn_change_counts(&self.entries);
        let evidence = crate::evidence::of(&self.entries);
        let total = |count: fn(&crate::evidence::TestRun) -> Option<usize>| {
            evidence
                .tests
                .iter()
                .filter_map(count)
                .reduce(|sum, count| sum + count)
        };
        ph_store::sessions::SessionFacts {
            files,
            added,
            removed,
            tests_ok: (!evidence.tests.is_empty()).then(|| evidence.tests.iter().all(|run| run.ok)),
            tests_passed: total(|run| run.passed),
            tests_failed: total(|run| run.failed),
            commands: evidence.commands,
            screenshots: evidence.screenshots,
        }
    }

    /// Keeps the chat's facts with it when they changed, for its card on
    /// the Bridge (which does not read transcripts).
    fn save_facts(&mut self) {
        let Some(session) = &self.session else {
            return;
        };
        let facts = self.facts();
        if self.facts_saved.as_ref() == Some(&facts) {
            return;
        }
        match self.store.set_session_facts(session.id, &facts) {
            Ok(()) => self.facts_saved = Some(facts),
            Err(err) => tracing::warn!("saving what the chat did failed: {err:#}"),
        }
    }

    /// Records the checkpoint taken before user message `ix`.
    fn set_checkpoint(&mut self, ix: usize, commit: String, cx: &mut Context<Self>) {
        let Some(Entry::User { checkpoint, .. }) = self.entries.get_mut(ix) else {
            return;
        };
        *checkpoint = Some(commit);
        if let (Some(id), Some((_, body))) = (
            self.user_message_ids.get(&ix),
            self.entries[ix].to_stored(cx),
        ) && let Err(err) = self.store.update_message(*id, &body)
        {
            tracing::warn!("saving the checkpoint failed: {err:#}");
        }
        cx.notify();
    }

    pub fn usage(&self) -> Option<&SessionUsage> {
        self.usage.as_ref()
    }

    /// Counts an agent's usage report for this chat (kept in memory for a
    /// draft, stored once the chat is).
    fn record_usage(&mut self, mut report: UsageReport, cx: &mut Context<Self>) {
        report.agent_session = self
            .acp_session_id
            .as_ref()
            .map(|id| id.to_string())
            .unwrap_or_default();
        // Kept with what it adds, for usage by model: the model's id (what
        // prices are listed by), not its name in the picker.
        report.model = self
            .options
            .iter()
            .find(|option| option.category == crate::options::OptionCategory::Model)
            .map(|option| option.current.clone());
        match &self.session {
            Some(session) => match self.store.record_usage(session.id, &report) {
                Ok(usage) => self.usage = Some(usage),
                Err(err) => tracing::warn!("saving usage failed: {err:#}"),
            },
            None => {
                let usage = self.usage.get_or_insert_with(SessionUsage::default);
                if report.context.is_some() {
                    usage.context = report.context;
                }
            }
        }
        cx.notify();
    }

    /// Whether files can be restored now: not while the agent works on
    /// them, nor during another restore.
    pub fn can_restore(&self) -> bool {
        self.status == ThreadStatus::Idle && !self.restoring
    }

    /// Puts the project's files back to `checkpoint`, noting it in the chat
    /// with a way to undo. `message` is the user message the checkpoint was
    /// taken before; `None` when undoing a restore.
    pub fn restore_checkpoint(
        &mut self,
        checkpoint: String,
        message: Option<String>,
        cx: &mut Context<Self>,
    ) {
        if !self.can_restore() {
            return;
        }
        self.restoring = true;
        cx.notify();
        let root = self.project.path.clone();
        let work =
            cx.background_spawn(async move { ph_git::checkpoint::restore(&root, &checkpoint) });
        cx.spawn(async move |this, cx| {
            let result = work.await;
            _ = this.update(cx, |this, cx| {
                this.restoring = false;
                let entry = match result {
                    Ok(restored) => {
                        this.note_for_agent = Some(
                            "(Note from PilotHouse: the user restored the project's files to an earlier checkpoint. \
                             Files may differ from what you read or wrote since; read them again before relying on them.)"
                                .to_string(),
                        );
                        Entry::Restored {
                            text: restore_summary(&restored, message.as_deref()),
                            undo: Some(restored.undo),
                        }
                    }
                    Err(err) => Entry::Notice {
                        text: format!("Could not restore the files: {err:#}"),
                        is_error: true,
                    },
                };
                this.push(entry, cx);
                this.persist(cx);
            });
        })
        .detach();
    }

    /// Earlier conversation, for an agent session that could not be resumed.
    fn history_preamble(&self, cx: &App) -> Option<String> {
        let history = self.recent_history(cx)?;
        Some(format!(
            "Context: this continues an earlier conversation in {app}. Here is the recent history:\n\n{history}\n\n---\n",
            app = ph_brand::NAME,
        ))
    }

    /// What another agent needs to take this chat over: who had it and
    /// what was said and done.
    pub fn handoff_recap(&self, cx: &App) -> Option<String> {
        let history = self.recent_history(cx)?;
        Some(format!(
            "Context: you are taking over work the user started with another coding agent ({}) in PilotHouse, \
             in the chat “{}”. Here is its recent history:\n\n{history}\n\n---\n\
             The project's files are as that agent left them; check their current state before relying on \
             the history. Then continue with the user's message below.\n",
            self.agent.name,
            self.title()
        ))
    }

    /// What a side chat's agent needs: this chat's recent history, and that
    /// the user asks something aside.
    pub fn side_recap(&self, cx: &App) -> Option<String> {
        let history = self.recent_history(cx)?;
        Some(format!(
            "Context: the user steps aside from the chat “{}” in PilotHouse to ask something about it. \
             Here is its recent history:\n\n{history}\n\n---\n\
             Answer the question below. Nothing said here goes back to that chat, and do not change \
             files unless the user asks.\n",
            self.title()
        ))
    }

    /// Starts this draft as a continuation: `note` goes to the agent with
    /// the first message, and the chat says where it came from.
    pub fn continue_from(&mut self, note: String, origin: String, cx: &mut Context<Self>) {
        self.note_for_agent = Some(note);
        self.push(
            Entry::Notice {
                text: origin,
                is_error: false,
            },
            cx,
        );
    }

    /// The transcript as plain lines, cut to the most recent part.
    fn recent_history(&self, cx: &App) -> Option<String> {
        let mut lines = Vec::new();
        for entry in &self.entries {
            match entry {
                Entry::User { text, .. } => lines.push(format!("User: {text}")),
                Entry::Agent { text, .. } => lines.push(format!("Assistant: {text}")),
                Entry::Tool(tool) => lines.push(format!("(tool: {})", tool.title)),
                Entry::Permission(request) => {
                    lines.push(format!("(permission: {})", request.read(cx).summary()))
                }
                _ => {}
            }
        }
        let mut history = lines.join("\n");
        if history.trim().is_empty() {
            return None;
        }
        if history.len() > HISTORY_PREAMBLE_CHARS {
            let mut cut = history.len() - HISTORY_PREAMBLE_CHARS;
            while !history.is_char_boundary(cut) {
                cut += 1;
            }
            history = format!("…{}", &history[cut..]);
        }
        Some(history)
    }

    fn tool_index(&self, id: &str) -> Option<usize> {
        self.entries
            .iter()
            .rposition(|entry| matches!(entry, Entry::Tool(tool) if tool.id == id))
    }

    fn push(&mut self, entry: Entry, cx: &mut Context<Self>) {
        self.entries.push(entry);
        self.scroller.update(cx, |scroller, cx| {
            scroller.append(1, cx);
        });
        // A new step can make a run of the ones before it, or grow one:
        // its first row's summary and the others' heights change.
        let last = self.entries.len() - 1;
        if let Some(run) = crate::transcript::run_of(&self.entries, last) {
            self.scroller.update(cx, |scroller, cx| {
                scroller.remeasure_items(run.start..last, cx);
            });
        }
        cx.notify();
    }

    fn changed_last(&mut self, cx: &mut Context<Self>) {
        if let Some(ix) = self.entries.len().checked_sub(1) {
            self.changed(ix, cx);
        }
    }

    /// Row `ix` changed height (streamed text, expanded tool, new status);
    /// in a run, the run's first row (its summary) changes with it.
    fn changed(&mut self, ix: usize, cx: &mut Context<Self>) {
        let rows = crate::transcript::run_of(&self.entries, ix).map_or(ix..ix + 1, |run| {
            run.start.min(ix)..(ix + 1).max(run.start + 1)
        });
        self.scroller.update(cx, |scroller, cx| {
            scroller.remeasure_items(rows, cx);
        });
        cx.notify();
    }

    /// Shown in `mode`: every row is measured again if it changed.
    pub fn set_view_mode(&mut self, mode: crate::view_mode::ViewMode, cx: &mut Context<Self>) {
        if self.view_mode != mode {
            self.view_mode = mode;
            self.scroller
                .update(cx, |scroller, cx| scroller.remeasure(cx));
        }
    }

    /// Whether the run whose first tool call is `key` is open.
    pub fn is_run_open(&self, key: &str) -> bool {
        self.open_runs.contains(key)
    }

    /// Opens or closes the run entry `ix` belongs to.
    pub fn toggle_run(&mut self, ix: usize, cx: &mut Context<Self>) {
        let Some(run) = crate::transcript::run_of(&self.entries, ix) else {
            return;
        };
        let Some(key) = crate::transcript::run_tools(&self.entries, run.clone())
            .first()
            .map(|tool| tool.id.clone())
        else {
            return;
        };
        if !self.open_runs.remove(&key) {
            self.open_runs.insert(key);
        }
        self.scroller.update(cx, |scroller, cx| {
            scroller.remeasure_items(run, cx);
        });
        cx.notify();
    }
}

/// Whether an error looks like "you need to log in first".
fn needs_login(message: &str) -> bool {
    let lower = message.to_lowercase();
    [
        "auth",
        "login",
        "log in",
        "sign in",
        "api key",
        "credential",
    ]
    .iter()
    .any(|needle| lower.contains(needle))
}

/// The agent's options as PilotHouse offers them: Cline's Provider also
/// lists the saved providers it can run on here (`cline::adjust_options`).
fn changeable(
    agent: &'static AgentSpec,
    store: &Store,
    mut options: Vec<options::AgentOption>,
) -> Vec<options::AgentOption> {
    if agent.id == "cline" {
        crate::cline::adjust_options(&mut options, store);
    }
    options
}

fn to_value(value: &impl serde::Serialize) -> Value {
    serde_json::to_value(value).unwrap_or(Value::Null)
}

/// The PilotHouse MCP server, offered to every new agent session so agents
/// can use the browser, devices and tests. It is this binary in `mcp` mode.
/// `project_id` names the workspace outright: the agent may work in a copy
/// (a review, a parallel lane) that no workspace's folder holds.
pub(crate) fn pilothouse_mcp_server(
    project_path: &std::path::Path,
    agent_id: &str,
    project_id: ProjectId,
) -> Option<McpServer> {
    let (exe, args, env) = own_tools_command(project_path, agent_id, project_id)?;
    Some(McpServer::Stdio(
        McpServerStdio::new("pilothouse", exe).args(args).env(
            env.into_iter()
                .map(|(name, value)| EnvVariable::new(name, value))
                .collect(),
        ),
    ))
}

/// A command to start: its program, its arguments and the environment it
/// needs.
pub type ToolsCommand = (std::path::PathBuf, Vec<String>, Vec<(String, String)>);

/// The PilotHouse MCP server as a command. An agent's own program in a
/// terminal takes its servers as flags, not from a session's set-up.
pub fn own_tools_command(
    project_path: &std::path::Path,
    agent_id: &str,
    project_id: ProjectId,
) -> Option<ToolsCommand> {
    let exe = ph_store::paths::helper_program("mcp").ok()?;
    let mut env = Vec::new();
    if let Some(dir) = std::env::var_os(ph_store::paths::DATA_DIR_ENV) {
        env.push((
            ph_store::paths::DATA_DIR_ENV.to_string(),
            dir.to_string_lossy().to_string(),
        ));
    }
    Some((
        exe,
        vec![
            "mcp".into(),
            "--project".into(),
            project_path.to_string_lossy().to_string(),
            "--agent".into(),
            agent_id.to_string(),
            "--workspace".into(),
            project_id.to_string(),
        ],
        env,
    ))
}

/// Whether `agent`'s prompt reply counts that turn's tokens alone, as the
/// protocol describes it, rather than a running total. Read in their
/// sources: claude-agent-acp 0.95.0 (pinned in `agents.rs`) sets its tally to
/// zero when a turn starts, codex-acp 2.13.0 (pinned) reports the prompt's
/// total less the one it started from, Gemini CLI 0.70.0 counts in the
/// prompt's own variables. Check again when a pin changes; an agent not
/// read yet is taken as a running total, which can count too little but
/// never twice.
fn counts_turn_tokens(agent: &str) -> bool {
    matches!(agent, "claude" | "codex" | "gemini")
}

/// The prompt reply's `usage` (a running total for the agent session, or
/// the turn's own: see [`counts_turn_tokens`]).
fn turn_usage(usage: &Value) -> Option<UsageReport> {
    let number = |key: &str| usage.get(key).and_then(Value::as_u64);
    let report = UsageReport {
        input_tokens: number("inputTokens"),
        output_tokens: number("outputTokens"),
        cached_tokens: number("cachedReadTokens"),
        ..Default::default()
    };
    (report.input_tokens.is_some() || report.output_tokens.is_some()).then_some(report)
}

/// What a restore did, for the chat: "Restored 2 files and removed 1
/// created since “Fix the login…”." (`message` is `None` for an undo.)
fn restore_summary(restored: &ph_git::checkpoint::Restored, message: Option<&str>) -> String {
    let files = |n: usize| format!("{n} file{}", if n == 1 { "" } else { "s" });
    let Some(message) = message else {
        return match restored.restored + restored.removed {
            0 => "Undid the restore; the files already matched.".to_string(),
            changed => format!("Undid the restore ({} changed back).", files(changed)),
        };
    };
    let mut short: String = message.chars().take(60).collect();
    if message.chars().count() > 60 {
        short.push('…');
    }
    let message = short;
    let said = match (restored.restored, restored.removed) {
        (0, 0) => format!("The files already matched how they were before “{message}”."),
        (0, removed) => format!("Removed {} created since “{message}”.", files(removed)),
        (written, 0) => format!("Restored {} to before “{message}”.", files(written)),
        (written, removed) => format!(
            "Restored {} and removed {} created since “{message}”.",
            files(written),
            files(removed)
        ),
    };
    match restored.kept {
        0 => said,
        kept => format!(
            "{said} Kept {} that may be new: the checkpoint could not hold every untracked file.",
            files(kept)
        ),
    }
}

#[cfg(test)]
mod restore_tests {
    use super::*;

    #[test]
    fn restore_summaries_say_what_changed() {
        let done = |restored, removed| ph_git::checkpoint::Restored {
            restored,
            removed,
            kept: 0,
            undo: String::new(),
        };
        assert_eq!(
            restore_summary(&done(0, 1), Some("Add hello")),
            "Removed 1 file created since “Add hello”."
        );
        assert_eq!(
            restore_summary(&done(2, 0), Some("Fix")),
            "Restored 2 files to before “Fix”."
        );
        assert_eq!(
            restore_summary(&done(1, 3), Some("x")),
            "Restored 1 file and removed 3 files created since “x”."
        );
        assert!(
            restore_summary(&done(0, 0), Some(&"a".repeat(80)))
                .contains(&format!("{}…", "a".repeat(60)))
        );
        assert_eq!(
            restore_summary(&done(1, 1), None),
            "Undid the restore (2 files changed back)."
        );
    }
}

#[cfg(test)]
mod session_tests {
    //! A chat that goes away ends its agent session, with a fake agent: a
    //! shell script that answers ACP and writes down each method it gets.

    use std::path::{Path, PathBuf};
    use std::time::{Duration, Instant};

    use gpui_kit::TestAppContext;

    use super::*;
    use crate::agents::{AgentGlyph, Launch};

    /// A fake agent in `dir` that logs the methods it gets to
    /// `dir/methods.log`, and offers `session/close` when `can_close`.
    fn fake_agent(dir: &Path, can_close: bool) -> &'static AgentSpec {
        let capabilities = if can_close {
            r#"{\"sessionCapabilities\":{\"close\":{}}}"#
        } else {
            "{}"
        };
        fake_agent_that(dir, capabilities, "")
    }

    /// A fake agent with these `capabilities` (JSON, quotes escaped for the
    /// shell) that treats some methods its own way: `cases` are lines of
    /// the script's `case "$method"`, tried before starting a session
    /// (`session/new`) and before answering `{}`.
    fn fake_agent_that(dir: &Path, capabilities: &str, cases: &str) -> &'static AgentSpec {
        let log = dir.join("methods.log");
        let script = format!(
            r#"n=0
while IFS= read -r line; do
  id=$(printf '%s' "$line" | sed -n 's/^[^}}]*"id":\([0-9][0-9]*\).*/\1/p')
  method=$(printf '%s' "$line" | sed -n 's/^[^}}]*"method":"\([^"]*\)".*/\1/p')
  echo "$method" >> '{log}'
  case "$method" in
    initialize) echo "{{\"jsonrpc\":\"2.0\",\"id\":$id,\"result\":{{\"protocolVersion\":1,\"agentCapabilities\":{capabilities}}}}}" ;;
    {cases}
    session/new) n=$((n+1)); echo "{{\"jsonrpc\":\"2.0\",\"id\":$id,\"result\":{{\"sessionId\":\"fake-$n\"}}}}" ;;
    *) [ -n "$id" ] && echo "{{\"jsonrpc\":\"2.0\",\"id\":$id,\"result\":{{}}}}" ;;
  esac
done"#,
            log = log.display(),
        );
        let script: &'static str = Box::leak(script.into_boxed_str());
        let args: &'static [&'static str] = Box::leak(vec!["-c", script].into_boxed_slice());
        Box::leak(Box::new(AgentSpec {
            id: "fake",
            name: "Fake agent",
            cli: "sh",
            launch: Launch::Native {
                program: "sh",
                args,
            },
            login_hint: "",
            install: ("", ""),
            color: 0,
            glyph: AgentGlyph::Asterisk,
            provider: "",
            env: &[],
            quirks: crate::agents::Quirks::NONE,
        }))
    }

    fn temp_dir(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("ph-session-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn project(dir: &Path) -> ThreadProject {
        ThreadProject {
            id: 1,
            name: "test".into(),
            path: dir.to_path_buf(),
            extra_dirs: Vec::new(),
            empty: true,
            read_only: false,
            shade: 0,
        }
    }

    fn methods(dir: &Path) -> Vec<String> {
        std::fs::read_to_string(dir.join("methods.log"))
            .unwrap_or_default()
            .lines()
            .map(str::to_string)
            .collect()
    }

    /// Runs the app until `done`, letting the agent's process answer.
    fn wait_until(
        cx: &mut TestAppContext,
        what: &str,
        mut done: impl FnMut(&mut TestAppContext) -> bool,
    ) {
        let deadline = Instant::now() + Duration::from_secs(15);
        loop {
            cx.run_until_parked();
            if done(cx) {
                return;
            }
            assert!(Instant::now() < deadline, "timed out waiting for {what}");
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    /// Warms a draft with the fake agent (its session starts), drops it,
    /// and returns what the agent got.
    fn warm_and_drop(cx: &mut TestAppContext, dir: &Path, can_close: bool) -> Vec<String> {
        warm_and_drop_after(cx, dir, can_close, true)
    }

    /// [`warm_and_drop`], dropping the chat before its session is set up
    /// when `wait` is false.
    fn warm_and_drop_after(
        cx: &mut TestAppContext,
        dir: &Path,
        can_close: bool,
        wait: bool,
    ) -> Vec<String> {
        cx.executor().allow_parking();
        let spec = fake_agent(dir, can_close);
        let store = Store::open_in_memory().unwrap();
        let connection = cx.new(|cx| AgentConnection::start(spec, dir.to_path_buf(), cx));
        let thread = cx.new(|cx| ChatThread::draft(store, project(dir), spec, cx));
        thread.update(cx, |thread, cx| thread.warm_up(connection.clone(), cx));
        if wait {
            wait_until(cx, "the session to start", |cx| {
                thread.read_with(cx, |thread, _| thread.acp_session_id.is_some())
            });
        }
        drop(thread);
        // The app lets go of dropped entities when it next flushes.
        cx.update(|_| {});
        let deadline = Instant::now() + Duration::from_millis(if can_close { 15_000 } else { 500 });
        while Instant::now() < deadline && !methods(dir).iter().any(|m| m == "session/close") {
            cx.run_until_parked();
            std::thread::sleep(Duration::from_millis(20));
        }
        drop(connection);
        methods(dir)
    }

    #[gpui_kit::test]
    fn a_chat_that_goes_away_closes_its_agent_session(cx: &mut TestAppContext) {
        let dir = temp_dir("close");
        let methods = warm_and_drop(cx, &dir, true);
        assert_eq!(
            methods.iter().filter(|m| *m == "session/new").count(),
            1,
            "{methods:?}"
        );
        assert!(
            methods.iter().any(|m| m == "session/close"),
            "the session is closed when the chat goes away: {methods:?}"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[gpui_kit::test]
    fn a_chat_gone_while_its_session_starts_closes_it_once_it_exists(cx: &mut TestAppContext) {
        let dir = temp_dir("close-early");
        let methods = warm_and_drop_after(cx, &dir, true, false);
        assert!(
            methods.ends_with(&["session/new".to_string(), "session/close".to_string()]),
            "{methods:?}"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[gpui_kit::test]
    fn an_agent_that_cannot_close_sessions_is_not_asked_to(cx: &mut TestAppContext) {
        let dir = temp_dir("no-close");
        let methods = warm_and_drop(cx, &dir, false);
        assert!(methods.iter().any(|m| m == "session/new"), "{methods:?}");
        assert!(!methods.iter().any(|m| m == "session/close"), "{methods:?}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A session still being set up when the chat's account changes is the
    /// old account's: it is closed once it exists and never becomes the
    /// chat's (the new account's agent knows nothing by its id).
    #[gpui_kit::test]
    fn a_set_up_let_go_of_does_not_become_the_chats_session(cx: &mut TestAppContext) {
        cx.executor().allow_parking();
        let dir = temp_dir("account");
        let spec = fake_agent(&dir, true);
        let store = Store::open_in_memory().unwrap();
        let connection = cx.new(|cx| AgentConnection::start(spec, dir.to_path_buf(), cx));
        let thread = cx.new(|cx| ChatThread::draft(store, project(&dir), spec, cx));
        thread.update(cx, |thread, cx| {
            thread.warm_up(connection.clone(), cx);
            // Before the agent has answered, another account is picked.
            thread.set_account("work", cx);
        });
        // Closed only after the set-up ended: what it did to the chat shows.
        wait_until(cx, "the old account's session to be closed", |_| {
            methods(&dir).iter().any(|m| m == "session/close")
        });
        thread.read_with(cx, |thread, _| {
            assert_eq!(thread.account(), "work");
            assert!(
                thread.acp_session_id.is_none(),
                "the old account's session is not the chat's"
            );
            assert!(thread.connection.is_none() && thread.setup.is_none());
        });
        // The new account's agent then sets the chat up as usual.
        let other = cx.new(|cx| AgentConnection::start(spec, dir.to_path_buf(), cx));
        thread.update(cx, |thread, cx| thread.warm_up(other.clone(), cx));
        wait_until(cx, "the new account's session to start", |cx| {
            thread.read_with(cx, |thread, _| thread.acp_session_id.is_some())
        });
        thread.read_with(cx, |thread, _| {
            assert!(thread.connection.as_ref() == Some(&other));
        });
        drop((thread, connection, other));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[gpui_kit::test]
    fn a_restarted_agent_leaves_its_chats_to_start_again(cx: &mut TestAppContext) {
        cx.executor().allow_parking();
        let dir = temp_dir("restart");
        let spec = fake_agent(&dir, false);
        let store = Store::open_in_memory().unwrap();
        let connection = cx.new(|cx| AgentConnection::start(spec, dir.to_path_buf(), cx));
        let thread = cx.new(|cx| ChatThread::draft(store, project(&dir), spec, cx));
        thread.update(cx, |thread, cx| thread.warm_up(connection.clone(), cx));
        wait_until(cx, "the session to start", |cx| {
            thread.read_with(cx, |thread, _| thread.acp_session_id.is_some())
        });
        // Not while a chat of it works.
        thread.update(cx, |thread, _| thread.status = ThreadStatus::Working);
        assert!(!connection.update(cx, |connection, cx| connection.restart(None, cx)));
        assert!(!connection.read_with(cx, |connection, _| connection.has_exited()));
        thread.update(cx, |thread, _| thread.status = ThreadStatus::Idle);
        // Asked from the chat itself, as choosing an option does.
        let restarted = thread.update(cx, |thread, cx| {
            let me = cx.entity_id();
            let connection = thread.connection.clone().unwrap();
            let restarted =
                connection.update(cx, |connection, cx| connection.restart(Some(me), cx));
            thread.acp_session_id = None;
            thread.setup = None;
            thread.connection = None;
            restarted
        });
        assert!(restarted);
        cx.run_until_parked();
        assert!(connection.read_with(cx, |connection, _| connection.has_exited()));
        thread.read_with(cx, |thread, _| {
            assert!(thread.acp_session_id.is_none() && thread.setup.is_none());
            assert!(
                thread.connection.is_none(),
                "the next message starts it again"
            );
        });
        let _ = std::fs::remove_dir_all(&dir);
    }

    fn say(text: &str) -> Vec<ContentBlock> {
        vec![ContentBlock::Text(TextContent::new(text.to_string()))]
    }

    fn last_notice(thread: &ChatThread) -> Option<(String, bool)> {
        thread.entries.iter().rev().find_map(|entry| match entry {
            Entry::Notice { text, is_error } => Some((text.clone(), *is_error)),
            _ => None,
        })
    }

    #[gpui_kit::test]
    fn an_agent_that_does_not_stop_when_asked_is_ended(cx: &mut TestAppContext) {
        cx.executor().allow_parking();
        let dir = temp_dir("stubborn");
        // It takes a prompt and never answers, and does not hear "stop".
        let spec = fake_agent_that(&dir, "{}", "session/prompt|session/cancel) ;;");
        let store = Store::open_in_memory().unwrap();
        let place = store.add_project(&dir).unwrap();
        let here = ThreadProject {
            id: place.id,
            ..project(&dir)
        };
        let connection = cx.new(|cx| AgentConnection::start(spec, dir.to_path_buf(), cx));
        let thread = cx.new(|cx| ChatThread::draft(store.clone(), here.clone(), spec, cx));
        let other = cx.new(|cx| ChatThread::draft(store, here, spec, cx));
        for (chat, text) in [(&thread, "go"), (&other, "you too")] {
            chat.update(cx, |chat, cx| {
                chat.send(
                    text.into(),
                    Vec::new(),
                    text.into(),
                    say(text),
                    connection.clone(),
                    cx,
                )
            });
        }
        wait_until(cx, "both prompts to reach the agent", |_| {
            methods(&dir)
                .iter()
                .filter(|m| *m == "session/prompt")
                .count()
                == 2
        });
        // Asked to stop: the agent gets the request, and time to answer it.
        thread.update(cx, |thread, cx| thread.cancel(cx));
        wait_until(cx, "the request to stop to reach the agent", |_| {
            methods(&dir).iter().any(|m| m == "session/cancel")
        });
        thread.read_with(cx, |thread, _| {
            assert_eq!(thread.status, ThreadStatus::Working);
            assert!(
                !thread.stop_is_slow(),
                "a second press by mistake ends nothing"
            );
        });
        // It did not stop: Stop now ends its process.
        thread.update(cx, |thread, _| {
            thread.stop_asked = Some(Instant::now() - STOP_GRACE);
        });
        assert!(thread.read_with(cx, |thread, _| thread.stop_is_slow()));
        thread.update(cx, |thread, cx| thread.force_stop(cx));
        cx.run_until_parked();
        assert!(connection.read_with(cx, |connection, _| connection.has_exited()));
        thread.read_with(cx, |thread, _| {
            assert_eq!(thread.status, ThreadStatus::Idle);
            assert!(!thread.stop_is_slow());
            assert!(thread.connection.is_none() && thread.acp_session_id.is_none());
            let (text, is_error) = last_notice(thread).unwrap();
            assert!(text.contains("its process was ended"), "{text}");
            assert!(!is_error);
            // It keeps the session to pick up again.
            assert!(
                thread
                    .session
                    .as_ref()
                    .is_some_and(|session| session.acp_session_id.is_some())
            );
        });
        // The agent's other chat at work lost its turn, and is told why.
        other.read_with(cx, |other, _| {
            assert_eq!(other.status, ThreadStatus::Idle);
            let (text, is_error) = last_notice(other).unwrap();
            assert!(text.contains("stopped from another chat"), "{text}");
            assert!(is_error);
        });
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The agent's own name for a session replaces the name the chat got
    /// from its first message, and never one the user gave.
    #[gpui_kit::test]
    fn the_agents_name_for_a_session_replaces_the_first_messages(cx: &mut TestAppContext) {
        cx.executor().allow_parking();
        let dir = temp_dir("named");
        let spec = fake_agent_that(
            &dir,
            "{}",
            r#"session/prompt) echo "{\"jsonrpc\":\"2.0\",\"id\":$id,\"result\":{\"stopReason\":\"end_turn\"}}" ;;"#,
        );
        let store = Store::open_in_memory().unwrap();
        let place = store.add_project(&dir).unwrap();
        let here = ThreadProject {
            id: place.id,
            ..project(&dir)
        };
        let connection = cx.new(|cx| AgentConnection::start(spec, dir.to_path_buf(), cx));
        let thread = cx.new(|cx| ChatThread::draft(store.clone(), here, spec, cx));
        thread.update(cx, |thread, cx| {
            thread.send(
                "fix it".into(),
                Vec::new(),
                "fix it".into(),
                say("fix it"),
                connection.clone(),
                cx,
            )
        });
        wait_until(cx, "the turn to end", |cx| {
            thread.read_with(cx, |thread, _| thread.status == ThreadStatus::Idle)
        });
        let named = |title: &str| -> SessionUpdate {
            serde_json::from_value(
                json!({ "sessionUpdate": "session_info_update", "title": title }),
            )
            .unwrap()
        };
        let stored_title = |cx: &mut TestAppContext| {
            let id = thread.read_with(cx, |thread, _| thread.session().unwrap().id);
            store.session(id).unwrap().unwrap().title
        };
        thread.update(cx, |thread, cx| {
            thread.apply_update(named("Fix the tide table's off-by-one"), None, cx)
        });
        assert_eq!(stored_title(cx), "Fix the tide table's off-by-one");
        // The agent may name it again as the work goes on.
        thread.update(cx, |thread, cx| {
            thread.apply_update(named("Tide table fixes"), None, cx)
        });
        assert_eq!(stored_title(cx), "Tide table fixes");
        // The user's own name stays, whatever the agent says after.
        thread.update(cx, |thread, cx| {
            let id = thread.session().unwrap().id;
            thread.store.rename_session(id, "Tides").unwrap();
            thread.set_title("Tides", cx);
            thread.apply_update(named("Something else"), None, cx);
            thread.apply_update(named("  "), None, cx);
        });
        assert_eq!(stored_title(cx), "Tides");
        drop(connection);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Putting one chat in plan mode must not put the next one there: a
    /// choice made once something was said is the chat's own.
    #[gpui_kit::test]
    fn a_choice_made_in_a_chat_is_the_chats_own(cx: &mut TestAppContext) {
        cx.executor().allow_parking();
        let dir = temp_dir("choices");
        let spec = fake_agent_that(
            &dir,
            "{}",
            r#"session/prompt) echo "{\"jsonrpc\":\"2.0\",\"id\":$id,\"result\":{\"stopReason\":\"end_turn\"}}" ;;"#,
        );
        let store = Store::open_in_memory().unwrap();
        let place = store.add_project(&dir).unwrap();
        let here = ThreadProject {
            id: place.id,
            ..project(&dir)
        };
        let connection = cx.new(|cx| AgentConnection::start(spec, dir.to_path_buf(), cx));
        let thread = cx.new(|cx| ChatThread::draft(store.clone(), here.clone(), spec, cx));
        // Before anything is said: how chats with this agent start.
        thread.update(cx, |thread, cx| thread.set_option("mode", "default", cx));
        assert_eq!(
            options::preferences(&store, "fake")
                .get("mode")
                .map(String::as_str),
            Some("default")
        );
        thread.update(cx, |thread, cx| {
            thread.send(
                "plan it".into(),
                Vec::new(),
                "plan it".into(),
                say("plan it"),
                connection.clone(),
                cx,
            )
        });
        wait_until(cx, "the turn to end", |cx| {
            thread.read_with(cx, |thread, _| thread.status == ThreadStatus::Idle)
        });
        // Something was said: this chat goes to plan mode, by itself.
        thread.update(cx, |thread, cx| thread.set_option("mode", "plan", cx));
        assert_eq!(
            options::preferences(&store, "fake")
                .get("mode")
                .map(String::as_str),
            Some("default"),
            "the next chat does not start in plan mode"
        );
        let id = thread.read_with(cx, |thread, _| thread.session().unwrap().id);
        let stored = store.session(id).unwrap().unwrap();
        assert_eq!(stored.options.get("mode").map(String::as_str), Some("plan"));
        // Picked up again, it is still its own, whatever new chats start in.
        options::remember(&store, "fake", "mode", "acceptEdits");
        let again = cx.new(|cx| ChatThread::open(store.clone(), here, stored, cx));
        again.read_with(cx, |again, _| {
            assert_eq!(
                again
                    .session()
                    .unwrap()
                    .options
                    .get("mode")
                    .map(String::as_str),
                Some("plan")
            )
        });
        drop(connection);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A model the agent has dropped since it was chosen is never asked
    /// for: the chat goes on with the model the agent starts it on, and
    /// says so once.
    #[gpui_kit::test]
    fn a_chat_whose_model_is_gone_goes_on_with_the_agents_own(cx: &mut TestAppContext) {
        cx.executor().allow_parking();
        let dir = temp_dir("model-gone");
        // Its second model has no description, as one an agent knows only
        // by its id.
        let spec = fake_agent_that(
            &dir,
            "{}",
            r#"session/new) n=$((n+1)); echo "{\"jsonrpc\":\"2.0\",\"id\":$id,\"result\":{\"sessionId\":\"fake-$n\",\"configOptions\":[{\"id\":\"model\",\"name\":\"Model\",\"category\":\"model\",\"type\":\"select\",\"currentValue\":\"new\",\"options\":[{\"value\":\"new\",\"name\":\"New\",\"description\":\"The one of today.\"},{\"value\":\"bare\",\"name\":\"Bare\",\"description\":null}]}]}}" ;;"#,
        );
        let store = Store::open_in_memory().unwrap();
        let place = store.add_project(&dir).unwrap();
        let session = store.create_session(place.id, "Tides", "claude").unwrap();
        // Chosen in this chat, and for new chats, when the agent had them.
        let own = std::collections::HashMap::from([("model".to_string(), "old".to_string())]);
        store.set_session_options(session.id, &own).unwrap();
        options::remember(&store, "fake", "model", "older");
        let stored = |store: &Store| store.session(session.id).unwrap().unwrap();
        let here = ThreadProject {
            id: place.id,
            ..project(&dir)
        };
        let open = |cx: &mut TestAppContext| {
            let (store, here, session) = (store.clone(), here.clone(), stored(&store));
            let connection = cx.new(|cx| AgentConnection::start(spec, dir.to_path_buf(), cx));
            let thread = cx.new(|cx| {
                let mut thread = ChatThread::open(store, here, session, cx);
                thread.agent = spec;
                thread
            });
            thread.update(cx, |thread, cx| thread.warm_up(connection.clone(), cx));
            wait_until(cx, "a session to start", |cx| {
                thread.read_with(cx, |thread, _| thread.acp_session_id.is_some())
            });
            (thread, connection)
        };
        let (thread, connection) = open(cx);
        thread.read_with(cx, |thread, _| {
            let model = &thread.options()[0];
            assert_eq!(model.current, "new", "the agent's own, not one it dropped");
            assert_eq!(model.name_of("bare"), Some("Bare"));
            let (text, is_error) = last_notice(thread).unwrap();
            assert_eq!(
                text,
                "Fake agent no longer offers old, the model chosen for this chat. It goes on with New."
            );
            assert!(!is_error);
        });
        assert!(
            !methods(&dir)
                .iter()
                .any(|m| m == "session/set_config_option"),
            "no model the agent does not offer is asked for: {:?}",
            methods(&dir)
        );
        // Let go of, so it is said once; what new chats start in is kept
        // (another provider of the agent may offer it).
        assert!(!stored(&store).options.contains_key("model"));
        assert_eq!(
            options::preferences(&store, "fake")
                .get("model")
                .map(String::as_str),
            Some("older")
        );
        drop((thread, connection));
        let (again, connection) = open(cx);
        again.read_with(cx, |again, _| {
            assert_eq!(again.options()[0].current, "new");
            let said_again = again.entries.iter().any(|entry| {
                matches!(entry, Entry::Notice { text, .. } if text.contains("no longer offers"))
            });
            assert!(!said_again, "said once");
        });
        // A model it does offer is asked for as before.
        again.update(cx, |again, cx| again.set_option("model", "bare", cx));
        wait_until(cx, "the model to be asked for", |_| {
            methods(&dir)
                .iter()
                .any(|m| m == "session/set_config_option")
        });
        assert_eq!(
            stored(&store).options.get("model").map(String::as_str),
            Some("bare")
        );
        drop((again, connection));
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Waits for `released` (what [`ChatThread::hand_over`] gives back).
    fn wait_released(cx: &mut TestAppContext, released: Task<()>) {
        let done = std::rc::Rc::new(std::cell::Cell::new(false));
        let flag = done.clone();
        cx.spawn(async move |_| {
            released.await;
            flag.set(true);
        })
        .detach();
        wait_until(cx, "the agent's side to let go", |_| done.get());
    }

    /// A chat's conversation goes on in its agent's own program: the
    /// agent's side lets go first, and only at rest. With no other chat of
    /// the agent at work its process ends, the one sure way that nothing
    /// holds the conversation.
    #[gpui_kit::test]
    fn a_chat_hands_its_conversation_to_the_agents_cli(cx: &mut TestAppContext) {
        cx.executor().allow_parking();
        let dir = temp_dir("handover");
        // It answers a prompt at once.
        let spec = fake_agent_that(
            &dir,
            "{}",
            r#"session/prompt) echo "{\"jsonrpc\":\"2.0\",\"id\":$id,\"result\":{\"stopReason\":\"end_turn\"}}" ;;"#,
        );
        let store = Store::open_in_memory().unwrap();
        let place = store.add_project(&dir).unwrap();
        let here = ThreadProject {
            id: place.id,
            ..project(&dir)
        };
        let connection = cx.new(|cx| AgentConnection::start(spec, dir.to_path_buf(), cx));
        let thread = cx.new(|cx| ChatThread::draft(store.clone(), here, spec, cx));
        // Nothing said yet: there is no conversation to go on with, and
        // the agent's program starts one of its own.
        thread.update(cx, |thread, cx| thread.warm_up(connection.clone(), cx));
        wait_until(cx, "the session to start", |cx| {
            thread.read_with(cx, |thread, _| thread.acp_session_id.is_some())
        });
        let (empty, released) = thread
            .update(cx, |thread, cx| thread.hand_over(cx))
            .unwrap();
        wait_released(cx, released);
        assert!(empty.resume.is_none() && empty.session.is_none());
        thread.read_with(cx, |thread, _| {
            assert!(thread.acp_session_id.is_none() && thread.connection.is_none())
        });
        assert!(
            connection.read_with(cx, |connection, _| connection.has_exited()),
            "nothing of the agent holds a conversation any more"
        );

        // Something said: the session it was said in is what goes on.
        let connection = cx.new(|cx| AgentConnection::start(spec, dir.to_path_buf(), cx));
        thread.update(cx, |thread, cx| {
            thread.send(
                "go".into(),
                Vec::new(),
                "go".into(),
                say("go"),
                connection.clone(),
                cx,
            );
            // Not while it works: a turn under way cannot be moved.
            let refused = thread.hand_over(cx).unwrap_err();
            assert!(refused.contains("still working"), "{refused}");
        });
        wait_until(cx, "the turn to end", |cx| {
            thread.read_with(cx, |thread, _| {
                thread.status == ThreadStatus::Idle && thread.acp_session_id.is_some()
            })
        });
        let session_id = thread.read_with(cx, |thread, _| thread.acp_session_id.clone().unwrap());
        let (handover, released) = thread
            .update(cx, |thread, cx| thread.hand_over(cx))
            .unwrap();
        // Already let go as this returns: the process is gone.
        assert!(connection.read_with(cx, |connection, _| connection.has_exited()));
        wait_released(cx, released);
        assert_eq!(handover.resume, Some(session_id.clone()));
        assert_eq!(handover.agent.id, "fake");
        assert_eq!(handover.cwd, dir);
        let stored = handover
            .session
            .expect("a chat something was said in is stored");
        assert_eq!(
            store.session(stored.id).unwrap().unwrap().acp_session_id,
            Some(session_id)
        );
        thread.read_with(cx, |thread, _| {
            assert!(thread.acp_session_id.is_none() && thread.connection.is_none())
        });
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// With another chat of the agent at work, its process cannot be ended
    /// under that chat: only this session is closed, and waited for; an
    /// agent that cannot close one session keeps the chat where it is.
    #[gpui_kit::test]
    fn a_handover_does_not_end_the_agent_under_another_chat(cx: &mut TestAppContext) {
        cx.executor().allow_parking();
        for (name, can_close) in [("handover-busy", true), ("handover-held", false)] {
            let dir = temp_dir(name);
            let capabilities = if can_close {
                r#"{\"sessionCapabilities\":{\"close\":{}}}"#
            } else {
                "{}"
            };
            // A prompt is never answered: the other chat stays at work.
            let spec = fake_agent_that(&dir, capabilities, "session/prompt) ;;");
            let store = Store::open_in_memory().unwrap();
            let place = store.add_project(&dir).unwrap();
            let here = ThreadProject {
                id: place.id,
                ..project(&dir)
            };
            let connection = cx.new(|cx| AgentConnection::start(spec, dir.to_path_buf(), cx));
            let thread = cx.new(|cx| ChatThread::draft(store.clone(), here.clone(), spec, cx));
            let other = cx.new(|cx| ChatThread::draft(store.clone(), here, spec, cx));
            thread.update(cx, |thread, cx| thread.warm_up(connection.clone(), cx));
            wait_until(cx, "the session to start", |cx| {
                thread.read_with(cx, |thread, _| thread.acp_session_id.is_some())
            });
            other.update(cx, |other, cx| {
                other.send(
                    "work".into(),
                    Vec::new(),
                    "work".into(),
                    say("work"),
                    connection.clone(),
                    cx,
                )
            });
            wait_until(cx, "the other chat's prompt to reach the agent", |_| {
                methods(&dir).iter().any(|m| m == "session/prompt")
            });
            let handed = thread.update(cx, |thread, cx| thread.hand_over(cx));
            if can_close {
                let (_, released) = handed.unwrap();
                wait_released(cx, released);
                assert!(
                    methods(&dir).iter().any(|m| m == "session/close"),
                    "this chat's session was closed: {:?}",
                    methods(&dir)
                );
            } else {
                let refused = handed.unwrap_err();
                assert!(refused.contains("cannot let go"), "{refused}");
                thread.read_with(cx, |thread, _| {
                    assert!(thread.acp_session_id.is_some(), "the chat stays as it was")
                });
            }
            // Either way the other chat's agent goes on.
            assert!(!connection.read_with(cx, |connection, _| connection.has_exited()));
            other.read_with(cx, |other, _| {
                assert_eq!(other.status, ThreadStatus::Working)
            });
            drop((thread, other, connection));
            let _ = std::fs::remove_dir_all(&dir);
        }
    }

    #[gpui_kit::test]
    fn a_chat_whose_agent_lost_it_says_it_starts_fresh(cx: &mut TestAppContext) {
        cx.executor().allow_parking();
        for (name, capabilities, cases, why) in [
            (
                // It can load sessions, and does not know this one.
                "lost",
                r#"{\"loadSession\":true}"#,
                r#"session/load) echo "{\"jsonrpc\":\"2.0\",\"id\":$id,\"error\":{\"code\":-32002,\"message\":\"no such session\"}}" ;;"#,
                "could not open its own record of this chat",
            ),
            // It cannot load sessions at all.
            (
                "no-load",
                "{}",
                "",
                "cannot pick a chat up where it left off",
            ),
        ] {
            let dir = temp_dir(name);
            let spec = fake_agent_that(&dir, capabilities, cases);
            let store = Store::open_in_memory().unwrap();
            let place = store.add_project(&dir).unwrap();
            let session = store.create_session(place.id, "Tides", "claude").unwrap();
            store
                .set_session_acp_id(session.id, Some("from-before"))
                .unwrap();
            let session = store.session(session.id).unwrap().unwrap();
            let here = ThreadProject {
                id: place.id,
                ..project(&dir)
            };
            let connection = cx.new(|cx| AgentConnection::start(spec, dir.to_path_buf(), cx));
            let thread = cx.new(|cx| {
                let mut thread = ChatThread::open(store.clone(), here, session, cx);
                thread.agent = spec;
                thread
            });
            thread.update(cx, |thread, cx| thread.warm_up(connection.clone(), cx));
            wait_until(cx, "a session to start", |cx| {
                thread.read_with(cx, |thread, _| thread.acp_session_id.is_some())
            });
            thread.read_with(cx, |thread, _| {
                assert_eq!(thread.acp_session_id.as_deref(), Some("fake-1"));
                assert!(thread.recap_due, "the next message tells it what was said");
                let (text, is_error) = last_notice(thread).unwrap();
                assert!(text.contains(why), "{name}: {text}");
                assert!(text.contains("starts fresh here") && !is_error);
            });
            assert_eq!(
                methods(&dir).iter().any(|m| m == "session/load"),
                name == "lost",
                "{:?}",
                methods(&dir)
            );
            let _ = std::fs::remove_dir_all(&dir);
        }
    }

    #[gpui_kit::test]
    fn a_new_chat_reuses_one_nothing_happened_in(cx: &mut TestAppContext) {
        let dir = temp_dir("fresh");
        let spec = &crate::agents::AGENTS[0];
        let other = &crate::agents::AGENTS[1];
        let store = Store::open_in_memory().unwrap();
        let here = project(&dir);
        let thread = cx.new(|cx| ChatThread::draft(store, here.clone(), spec, cx));
        thread.read_with(cx, |thread, _| {
            assert!(thread.is_fresh_draft(spec, &here));
            // Another agent, or another place, is another chat.
            assert!(!thread.is_fresh_draft(other, &here));
            let elsewhere = ThreadProject {
                path: dir.join("elsewhere"),
                ..here.clone()
            };
            assert!(!thread.is_fresh_draft(spec, &elsewhere));
        });
        // A chat at work, or one made for something, is not fresh.
        thread.update(cx, |thread, _| thread.status = ThreadStatus::Working);
        thread.read_with(cx, |thread, _| assert!(!thread.is_fresh_draft(spec, &here)));
        thread.update(cx, |thread, _| {
            thread.status = ThreadStatus::Idle;
            thread.review_id = Some(1);
        });
        thread.read_with(cx, |thread, _| assert!(!thread.is_fresh_draft(spec, &here)));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
