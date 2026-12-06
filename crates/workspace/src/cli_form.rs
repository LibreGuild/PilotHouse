//! A session's other form: its agent's own program (its CLI), shown in the
//! chat's place. A chat and the CLI go on with the same conversation, the
//! agent's session, so going from one to the other changes what is typed
//! into and nothing else.
//!
//! What keeps that true:
//!
//! - **One program at a time.** A chat hands its conversation over at rest
//!   and ends its agent session (`ChatThread::hand_over`); coming back, the
//!   CLI's terminal is closed before the chat loads the session again.
//! - **Never on a guess.** The CLI goes on with the session the chat had,
//!   by its id. Coming back needs the id the CLI is on; while that is not
//!   known, the switch waits and says so.
//! - **Nothing said is lost.** The chat keeps how much the agent's session
//!   file held as it left (a mark); what the file holds after it was said
//!   in the CLI, and is added to the chat's transcript when it comes back.
//!
//! Every place that shows a chat panel has this (a workspace's screen,
//! Reviews, the chat beside a deck, a board or a video): [`CliForm`] is
//! attached to the panel, acts on its switch, and tells whoever shows the
//! panel what it cannot do itself ([`CliFormEvent`]).
//!
//! The CLI's terminal belongs to the chat: it is among the workspace's
//! agent terminals (`TerminalHub::agent_terminals`), not the Terminal
//! tab's, and is followed like any agent CLI (`terminal_agents`), bound to
//! the chat's row so the Bridge and the tabs show one session.

use std::cell::RefCell;
use std::collections::HashMap;
use std::path::PathBuf;
use std::rc::Rc;

use anyhow::{Result, anyhow, bail};
use gpui_kit::{
    App, AppContext as _, Context, Entity, EntityId, EventEmitter, Focusable as _, Subscription,
    Task, WeakEntity, Window,
};
use ph_agent::cli_transcript::{self, Record};
use ph_agent::{ChatPanel, ChatPanelEvent, ChatState, CliView, Form};
use ph_store::Store;
use ph_store::projects::ProjectId;
use ph_store::sessions::{Session, SessionId};
use ph_terminal::{Terminal, TerminalHub, TerminalView, TerminalViewEvent};

use crate::AppState;
use crate::terminal_agents::{self, Launch, TerminalAgents};

/// The setting that keeps, for each session now in its CLI form, how many
/// steps its agent's session file held as it went there (by session id).
const MARKS: &str = "chat.cli_marks";

/// The views of the agent programs this window's chat shows, by terminal.
/// A view holds its terminal, so one is let go when its terminal closes.
type CliViews = Rc<RefCell<HashMap<EntityId, (Entity<TerminalView>, Subscription)>>>;

/// The terminal of the agent program session `session` shows as, while it
/// is open: one of the workspace's agent terminals, bound to the session.
fn cli_terminal(project: ProjectId, session: SessionId, cx: &App) -> Option<Entity<Terminal>> {
    let terminal = TerminalAgents::of_session(session, cx)?
        .terminal
        .upgrade()?;
    TerminalHub::existing_agent_terminals(project, cx)?
        .read(cx)
        .terminals()
        .contains(&terminal)
        .then_some(terminal)
}

/// Whether `terminal` is a chat's (shown in the chat, not in the Terminal
/// tab), and which chat's.
pub(crate) fn chat_of(
    project: ProjectId,
    terminal: &Entity<Terminal>,
    cx: &App,
) -> Option<SessionId> {
    TerminalHub::existing_agent_terminals(project, cx)?
        .read(cx)
        .terminals()
        .contains(terminal)
        .then(|| TerminalAgents::of_terminal(terminal, cx)?.session)
        .flatten()
}

/// Whether `session`'s messages in the store are a chat's own transcript:
/// it is a chat, or one that went on in its agent's CLI (it has a mark) and
/// gets what was said there added when it comes back. A session that was a
/// CLI's from its start keeps there what it said as text, for Search, and
/// that is written anew each time its terminal closes
/// (`terminal_agents::keep_last_reply`): never over a chat's transcript.
pub(crate) fn has_chat_transcript(store: &Store, session: &Session) -> bool {
    session.kind != "terminal"
        || store
            .setting::<HashMap<String, usize>>(MARKS)
            .contains_key(&session.id.to_string())
}

fn mark_of(store: &Store, session: SessionId) -> usize {
    store
        .setting::<HashMap<String, usize>>(MARKS)
        .get(&session.to_string())
        .copied()
        .unwrap_or(0)
}

fn set_mark(store: &Store, session: SessionId, mark: Option<usize>) {
    let mut marks: HashMap<String, usize> = store.setting(MARKS);
    match mark {
        Some(mark) => marks.insert(session.to_string(), mark),
        None => marks.remove(&session.to_string()),
    };
    if let Err(err) = store.set_setting(MARKS, &marks) {
        tracing::warn!("keeping a session's mark: {err:#}");
    }
}

/// The other form of the sessions of one chat panel.
pub(crate) struct CliForm {
    chat: Entity<ChatPanel>,
    /// The workspace (or space) the panel's sessions are of.
    project: ProjectId,
    /// Where a session that has no folder of its own works.
    folder: PathBuf,
    /// The views of the agent programs the panel shows.
    views: CliViews,
    /// The session on its way to its CLI (its agent's side is letting go
    /// of the conversation): a second press starts no second program.
    opening: Option<SessionId>,
    /// Follows the agent terminals, once a CLI was started here.
    _watch: Option<Subscription>,
    _chat: Subscription,
}

/// What a [`CliForm`] leaves to whoever shows its chat panel.
pub(crate) enum CliFormEvent {
    /// This session shows as it is stored now (its form changed, or it was
    /// made for a CLI): a list of the sessions is read again.
    Shown(SessionId),
    /// A CLI started or ended.
    Changed,
    /// A link was clicked in a CLI that works in `cwd`.
    OpenLink {
        link: ph_terminal::links::Link,
        cwd: PathBuf,
    },
    /// The session goes on in this terminal already, outside the chat (it
    /// was started by hand in the Terminal tab).
    ShowTerminal(Entity<Terminal>),
}

impl EventEmitter<CliFormEvent> for CliForm {}

impl CliForm {
    /// Gives the sessions of `chat` (those of `project`, working in
    /// `folder` unless they have a folder of their own) their CLI form, in
    /// a build with terminals.
    pub(crate) fn attach(
        chat: &Entity<ChatPanel>,
        project: ProjectId,
        folder: PathBuf,
        window: &mut Window,
        cx: &mut App,
    ) -> Option<Entity<Self>> {
        if !ph_brand::enabled(ph_brand::Feature::Terminal) {
            return None;
        }
        let views = CliViews::default();
        let form = cx.new(|cx| Self {
            chat: chat.clone(),
            project,
            folder,
            views: views.clone(),
            opening: None,
            _watch: None,
            // The panel's switch, and what is sent while a CLI shows.
            _chat: cx.subscribe_in(
                chat,
                window,
                |this: &mut Self, _, event: &ChatPanelEvent, window, cx| match event {
                    ChatPanelEvent::ShowAs(form) => this.show_as(*form, window, cx),
                    ChatPanelEvent::TypeInCli(text) => this.type_in_cli(text, window, cx),
                    ChatPanelEvent::StartCli { agent, account } => {
                        this.start_new_cli(agent, account, window, cx)
                    }
                    _ => {}
                },
            ),
        });
        let view = Self::cli_view(project, form.downgrade(), views);
        chat.update(cx, |chat, _| chat.set_cli_view(view));
        Some(form)
    }

    /// [`Self::attach`] for a chat whose owner has nothing of its own to do
    /// about its CLI form (the chat beside a deck, a board, a video): it
    /// draws again when a session changes form, and a web link a CLI prints
    /// opens in the browser. The form lives as long as what is returned.
    pub(crate) fn attach_quietly<V: 'static>(
        chat: &Entity<ChatPanel>,
        project: ProjectId,
        folder: PathBuf,
        window: &mut Window,
        cx: &mut Context<V>,
    ) -> Option<Subscription> {
        let form = Self::attach(chat, project, folder, window, cx)?;
        let events = cx.subscribe(&form, |_, _, event: &CliFormEvent, cx| match event {
            CliFormEvent::Shown(_) | CliFormEvent::Changed => cx.notify(),
            CliFormEvent::OpenLink {
                link: ph_terminal::links::Link::Url(url),
                ..
            } => cx.open_url(url),
            // A file a CLI names has no editor to open in here, and no
            // Terminal tab holds a session of this chat.
            CliFormEvent::OpenLink { .. } | CliFormEvent::ShowTerminal(_) => {}
        });
        Some(Subscription::join(
            events,
            Subscription::new(move || drop(form)),
        ))
    }

    /// The folder its sessions work in changed (the workspace's folders
    /// did).
    pub(crate) fn set_folder(&mut self, folder: PathBuf) {
        self.folder = folder;
    }

    /// What the chat panel asks for the CLI of the session it shows: the
    /// view of its terminal, made the first time, with the keyboard in it
    /// (it was just asked for).
    fn cli_view(project: ProjectId, form: WeakEntity<Self>, views: CliViews) -> CliView {
        Rc::new(move |session, window, cx| {
            let terminal = cli_terminal(project, session, cx)?;
            let id = terminal.entity_id();
            if let Some((view, _)) = views.borrow().get(&id) {
                return Some(view.clone().into());
            }
            let view = cx.new(|cx| TerminalView::new(terminal.clone(), cx));
            let form = form.clone();
            let subscription = cx.subscribe(&view, move |view, event: &TerminalViewEvent, cx| {
                // "Ask about this" is for a terminal beside the chat;
                // here the agent would be asked about itself.
                let TerminalViewEvent::Open(link) = event else {
                    return;
                };
                let cwd = view.read(cx).terminal().read(cx).cwd().to_path_buf();
                let link = link.clone();
                _ = form.update(cx, |_, cx| cx.emit(CliFormEvent::OpenLink { link, cwd }));
            });
            view.read(cx).focus_handle(cx).focus(window, cx);
            views.borrow_mut().insert(id, (view.clone(), subscription));
            Some(view.into())
        })
    }

    /// The chat panel's switch: the session in front goes on in its other
    /// form. A switch that cannot be made now says why and changes nothing.
    pub(crate) fn show_as(&mut self, form: Form, window: &mut Window, cx: &mut Context<Self>) {
        if !ph_brand::enabled(ph_brand::Feature::Terminal) {
            return;
        }
        let shown = self.chat.read(cx).form();
        let done = match (shown, form) {
            (Form::Chat, Form::Cli) => self.chat_to_cli(window, cx),
            (Form::Cli, Form::Cli) => self.continue_cli(cx),
            (Form::Cli, Form::Chat) => self.cli_to_chat(false, window, cx),
            (Form::Chat, Form::Chat) => Ok(()),
        };
        if let Err(why) = done {
            use gpui_kit::component::WindowExt as _;
            window.push_notification(format!("{why:#}"), cx);
        }
        cx.notify();
    }

    /// The chat in front goes on in its agent's CLI: once the agent's side
    /// has let go of the conversation, and not before.
    fn chat_to_cli(&mut self, window: &mut Window, cx: &mut Context<Self>) -> Result<()> {
        // Asked for again while the first is on its way (the agent's side
        // takes a few seconds to let go): one conversation, one CLI. A
        // second press started a second program on it.
        if self.opening.is_some() {
            return Ok(());
        }
        let store = AppState::store(cx).clone();
        let thread = self.chat.read(cx).active_thread().clone();
        let (handover, released) = thread
            .update(cx, |thread, cx| thread.hand_over(cx))
            .map_err(|why| anyhow!("{why}"))?;
        let agent = handover.agent;
        // A chat nothing was sent in has no row yet: its CLI gets one,
        // named by the first thing asked there.
        let (session, named) = match handover.session.clone() {
            Some(session) => (session, true),
            None => {
                let session = store.create_session(
                    self.project,
                    &format!("{} session", agent.name),
                    agent.id,
                )?;
                // In the account picked for it: its CLI is started there,
                // and its record is looked for in that account's files.
                if !handover.account.is_empty() {
                    store.set_session_account(session.id, &handover.account)?;
                }
                (
                    Session {
                        account: handover.account.clone(),
                        ..session
                    },
                    false,
                )
            }
        };
        let cwd = handover.cwd.to_string_lossy().into_owned();
        store.set_session_place(session.id, "terminal", Some(&cwd))?;
        if let Some(resume) = &handover.resume {
            store.set_session_acp_id(session.id, Some(resume))?;
        }
        // The mark: what the agent's record holds now was said in the chat
        // (and is in its transcript); what comes after, in the CLI. Read
        // off the UI thread, before the CLI is there to add to it.
        let mark = match handover.resume.clone() {
            Some(resume) => {
                let folder = handover.cwd.clone();
                let agent_id = agent.id;
                let environment = ph_agent::profiles::Profiles::load(&store)
                    .of(agent.id)
                    .environment_for(&handover.account);
                cx.background_spawn(async move {
                    Record {
                        agent: agent_id,
                        id: &resume,
                        cwd: &folder,
                        environment: &environment,
                        file: None,
                    }
                    .step_count()
                    // A record that cannot be read: all that can be read
                    // of it later is taken as new.
                    .unwrap_or(0)
                })
            }
            // A session of its own starts: all of its record is new.
            None => Task::ready(0),
        };
        // Read from the store again when it comes back, with what the CLI
        // added.
        let chats = self.chat.read(cx).chats().clone();
        chats.update(cx, |chats, cx| chats.forget(session.id, cx));
        // Nothing is sent in the chat meanwhile: that would take the
        // conversation up again under the CLI about to start.
        self.chat.update(cx, |chat, cx| {
            chat.set_busy(Some(format!("Opening {}'s CLI…", agent.name)), cx)
        });
        self.opening = Some(session.id);
        cx.spawn_in(window, async move |this, cx| {
            let mark = mark.await;
            // Never two programs on one conversation: the CLI starts once
            // the agent's side said it let go (its process ended, or its
            // session closed).
            released.await;
            _ = this.update_in(cx, |this, window, cx| {
                this.opening = None;
                set_mark(&store, session.id, Some(mark));
                this.chat.update(cx, |chat, cx| chat.set_busy(None, cx));
                let started = this.start_cli(
                    &session,
                    handover.cwd,
                    handover.resume,
                    named,
                    (handover.model, handover.mode),
                    cx,
                );
                // Shown as it now is either way: one that did not start
                // says so and offers to go on.
                this.show_session_again(session.id, cx);
                if let Err(why) = started {
                    use gpui_kit::component::WindowExt as _;
                    window.push_notification(format!("{why:#}"), cx);
                }
            });
        })
        .detach();
        Ok(())
    }

    /// A new session starts in the CLI of the agent (and account of it)
    /// picked for it.
    pub(crate) fn start_new_cli(
        &mut self,
        agent: &str,
        account: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(agent) = ph_agent::agents::find(agent) else {
            return;
        };
        self.chat
            .update(cx, |chat, cx| chat.start_with(agent, account, cx));
        self.show_as(Form::Cli, window, cx);
    }

    /// The session in front as the store has it now. The panel holds it
    /// as it was when it was shown, and a CLI's own session (which of the
    /// agent's sessions it is in) becomes known, and is kept, after that:
    /// going on from what the panel holds would start another
    /// conversation, or take none of what was said back to the chat.
    fn front_session(&self, cx: &App) -> Result<Session> {
        let shown = self
            .chat
            .read(cx)
            .shown_session(cx)
            .ok_or_else(|| anyhow!("There is no session to go on with."))?;
        Ok(AppState::store(cx)
            .session(shown.id)
            .ok()
            .flatten()
            .unwrap_or(shown))
    }

    /// A session in its CLI form whose program is not running goes on:
    /// the CLI starts again and resumes it.
    fn continue_cli(&mut self, cx: &mut Context<Self>) -> Result<()> {
        let session = self.front_session(cx)?;
        // On its way there already (the agent's side is letting go of the
        // conversation): started now, it would be a second program on it.
        if self.opening == Some(session.id) {
            return Ok(());
        }
        if cli_terminal(self.project, session.id, cx).is_some() {
            return Ok(());
        }
        // Going on already in a terminal of the Terminal tab (started
        // there by hand): that one, not a second program on it.
        let elsewhere = session.acp_session_id.as_deref().and_then(|id| {
            TerminalAgents::of_cli_session(&session.agent_id, id, cx)
                .and_then(|running| running.terminal.upgrade())
        });
        if let Some(terminal) = elsewhere {
            cx.emit(CliFormEvent::ShowTerminal(terminal));
            return Ok(());
        }
        let cwd = session
            .cwd
            .clone()
            .map(PathBuf::from)
            .unwrap_or_else(|| self.folder.clone());
        let resume = session.acp_session_id.clone();
        self.start_cli(&session, cwd, resume, true, (None, None), cx)
    }

    /// The session in front, in its CLI form, goes on in the chat.
    /// `looked`: the agent's own session was just looked for.
    fn cli_to_chat(
        &mut self,
        looked: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Result<()> {
        let session = self.front_session(cx)?;
        // Still on its way to its CLI: there is nothing to come back from
        // yet, and its mark is not kept until the CLI starts.
        if self.opening == Some(session.id) {
            return Ok(());
        }
        let agent = ph_agent::agents::find(&session.agent_id)
            .ok_or_else(|| anyhow!("{} is not a known agent", session.agent_id))?;
        let running = TerminalAgents::of_session(session.id, cx).map(|running| {
            // A program that ended badly keeps its terminal, to be read,
            // and what it last said of itself: it is at work on nothing
            // and waits for no one, whatever that was.
            let ended = running
                .terminal
                .upgrade()
                .is_none_or(|terminal| terminal.read(cx).has_exited());
            (
                if ended {
                    ChatState::Idle
                } else {
                    running.state
                },
                // Something happened there: it works, waits, or said
                // something (its name alone may be the chat's own).
                running.state != ChatState::Idle || running.line.is_some(),
                running.session_id.clone(),
                running.transcript.clone(),
            )
        });
        let (state, asked, cli_id, file) = running.unwrap_or((ChatState::Idle, false, None, None));
        match state {
            ChatState::Working => bail!(
                "{} is at work in its CLI. Wait for it, or stop it there, then switch to the chat.",
                agent.name
            ),
            // A question, a permission, a sign-in: answering is done
            // there, and closing it now would drop what it is in.
            ChatState::NeedsYou => bail!(
                "{} waits for you in its CLI. Answer it there, or leave the CLI, then switch to the chat.",
                agent.name
            ),
            _ => {}
        }
        let cli_id = cli_id.or_else(|| session.acp_session_id.clone());
        // Never on a guess: something was said there, and which of the
        // agent's sessions holds it is not known yet (an agent without
        // hooks says so only in its files, which are looked at every so
        // often). Looked for now, and the switch goes on once it is
        // known, rather than asking for a second press a moment later.
        if cli_id.is_none() && asked {
            if looked {
                bail!(
                    "{} has not written this session down yet, so what was said in its CLI cannot be read. Try again once it has answered.",
                    agent.name
                );
            }
            let found = terminal_agents::find_session_now(session.id, cx);
            cx.spawn_in(window, async move |this, cx| {
                found.await;
                _ = this.update_in(cx, |this, window, cx| {
                    // Still the session in front, in its CLI: it goes on
                    // (or says why not, now for good).
                    let front = this.chat.read(cx).shown_session(cx).map(|shown| shown.id);
                    if front == Some(session.id) && this.chat.read(cx).form() == Form::Cli {
                        if let Err(why) = this.cli_to_chat(true, window, cx) {
                            use gpui_kit::component::WindowExt as _;
                            window.push_notification(format!("{why:#}"), cx);
                        }
                        cx.notify();
                    }
                });
            })
            .detach();
            return Ok(());
        }
        // What is known of it by now is kept first (the name the first
        // thing asked gave it, its own session): the look that keeps it
        // every second may not have come by since.
        terminal_agents::save_now(cx);
        // The program ends first: never two on one conversation. It is
        // let go of with that: the chat's transcript is its own from here,
        // and what is kept of a CLI whose terminal went would replace it.
        self.close_cli(session.id, cx);
        TerminalAgents::let_go(session.id, cx);
        let store = AppState::store(cx).clone();
        let mark = mark_of(&store, session.id);
        let cwd = session
            .cwd
            .clone()
            .map(PathBuf::from)
            .unwrap_or_else(|| self.folder.clone());
        let environment = ph_agent::profiles::Profiles::load(&store)
            .of(agent.id)
            .environment_for(&session.account);
        let taken = {
            let (store, id, cli_id, agent_id) =
                (store.clone(), session.id, cli_id.clone(), agent.id);
            cx.background_spawn(async move {
                // Nothing was said there: there is nothing to take in.
                let Some(cli_id) = cli_id else {
                    return Ok(Some(0));
                };
                Record {
                    agent: agent_id,
                    id: &cli_id,
                    cwd: &cwd,
                    environment: &environment,
                    file,
                }
                .take_in(&store, id, mark)
            })
        };
        cx.spawn_in(window, async move |this, cx| {
            let taken = taken.await;
            _ = this.update_in(cx, |this, window, cx| {
                // Something was said in the CLI and is not in the chat
                // now: said, with what is known of why, since the chat
                // would otherwise look as if nothing had been.
                let name = agent.name;
                let missing = match &taken {
                    // Its record was read and holds nothing new.
                    Ok(Some(0)) if asked => Some(format!(
                        "{name}'s own record of this session holds nothing new, so what was said in its CLI is not in this chat. If {name} kept no record of it (its transcript saving was off), it will not remember it either."
                    )),
                    // Its record cannot be read here: the agent has it.
                    Ok(None) if asked => Some(format!(
                        "What was said in {name}'s CLI cannot be shown in this chat: {name}'s own record of it could not be read. {name} still knows it."
                    )),
                    Err(err) => {
                        tracing::warn!("reading a session's CLI part into its chat: {err:#}");
                        Some(format!(
                            "What was said in {name}'s CLI could not be read into this chat. {name} still knows it."
                        ))
                    }
                    _ => None,
                };
                if let Some(missing) = missing {
                    let _ = cli_transcript::note(&store, session.id, &missing);
                }
                set_mark(&store, session.id, None);
                let _ = store.set_session_place(session.id, "chat", session.cwd.as_deref());
                if let Some(cli_id) = &cli_id {
                    let _ = store.set_session_acp_id(session.id, Some(cli_id));
                }
                let chats = this.chat.read(cx).chats().clone();
                chats.update(cx, |chats, cx| chats.forget(session.id, cx));
                this.show_session_again(session.id, cx);
                this.chat
                    .update(cx, |chat, cx| chat.focus_composer(window, cx));
            });
        })
        .detach();
        Ok(())
    }

    /// Starts `session`'s agent CLI among the workspace's agent terminals,
    /// bound to the session. `named`: the session has its name already.
    fn start_cli(
        &mut self,
        session: &Session,
        cwd: PathBuf,
        resume: Option<String>,
        named: bool,
        (model, mode): (Option<String>, Option<String>),
        cx: &mut Context<Self>,
    ) -> Result<()> {
        // One conversation, one CLI: a session whose CLI runs has it.
        if cli_terminal(self.project, session.id, cx).is_some() {
            return Ok(());
        }
        let terminals = TerminalHub::agent_terminals(self.project, self.folder.clone(), cx);
        // A CLI that ends (the user left it, it failed to start) closes
        // its terminal: its view is let go, and the chat shows that it is
        // not running.
        if self._watch.is_none() {
            self._watch = Some(cx.observe(&terminals, |this, terminals, cx| {
                let open: Vec<EntityId> = terminals
                    .read(cx)
                    .terminals()
                    .iter()
                    .map(Entity::entity_id)
                    .collect();
                this.views
                    .borrow_mut()
                    .retain(|terminal, _| open.contains(terminal));
                this.chat.update(cx, |_, cx| cx.notify());
                cx.emit(CliFormEvent::Changed);
                cx.notify();
            }));
        }
        terminal_agents::launch(
            Launch {
                agent_id: &session.agent_id,
                project: self.project,
                cwd,
                resume: resume.as_deref(),
                chat: Some((session.id, named)),
                model: model.as_deref(),
                mode: mode.as_deref(),
            },
            &terminals,
            cx,
        )?;
        cx.notify();
        Ok(())
    }

    /// Whether what is asked of `agent` here goes to its CLI rather than
    /// to a chat: the panel shows a session in its CLI form now, or the
    /// agent's new sessions open as a CLI (Settings → Agents). Whoever is
    /// in the CLI is answered there.
    pub(crate) fn takes(&self, agent: &ph_agent::agents::AgentSpec, cx: &App) -> bool {
        ph_agent::agents::has_cli(agent.id)
            && (self.chat.read(cx).form() == Form::Cli
                || ph_agent::profiles::Profiles::load(AppState::store(cx)).opens_as(agent.id)
                    == Form::Cli)
    }

    /// Asks `agent` in its CLI what a chat would have been started for (a
    /// review, a walkthrough, a question about some lines): `prompt`, in
    /// `cwd`. The CLI in front takes it when it is that agent's, works
    /// there and is at rest; otherwise a session named `title` starts in
    /// a CLI of its own. Its session: what the agent answers is read from
    /// it (`terminal_agents::read_reviews`).
    pub(crate) fn ask(
        &mut self,
        agent: &'static ph_agent::agents::AgentSpec,
        cwd: PathBuf,
        title: &str,
        prompt: String,
        cx: &mut Context<Self>,
    ) -> Result<Session> {
        let store = AppState::store(cx).clone();
        let folder = cwd.to_string_lossy().into_owned();
        let front = self
            .chat
            .read(cx)
            .shown_session(cx)
            .filter(|_| self.chat.read(cx).form() == Form::Cli)
            .and_then(|shown| store.session(shown.id).ok().flatten())
            .filter(|session| {
                session.agent_id == agent.id && session.cwd.as_deref() == Some(folder.as_str())
            })
            .filter(|session| {
                cli_terminal(self.project, session.id, cx)
                    .is_some_and(|terminal| !terminal.read(cx).has_exited())
                    && TerminalAgents::of_session(session.id, cx).is_none_or(|running| {
                        !matches!(running.state, ChatState::Working | ChatState::NeedsYou)
                    })
            });
        let session = match front {
            Some(session) => session,
            None => {
                let session = store.create_session(self.project, title, agent.id)?;
                store.set_session_place(session.id, "terminal", Some(&folder))?;
                let session = store.session(session.id)?.unwrap_or(session);
                self.start_cli(&session, cwd, None, true, (None, None), cx)?;
                self.show_session_again(session.id, cx);
                session
            }
        };
        // Held weakly: a terminal closed meanwhile is asked nothing.
        let terminal = cli_terminal(self.project, session.id, cx)
            .ok_or_else(|| anyhow!("{}'s CLI did not start", agent.name))?
            .downgrade();
        cx.spawn(async move |_, cx| {
            // A CLI just started reads nothing yet: it is ready once it
            // asks for pastes to be marked (every agent's does), and a
            // paste before that would land in the shell under it. One that
            // never asks is given it after a minute all the same.
            let tick = std::time::Duration::from_millis(250);
            for _ in 0..240 {
                let ready = terminal.read_with(cx, |terminal, _| {
                    (!terminal.has_exited()).then(|| terminal.takes_pastes())
                });
                match ready {
                    Ok(Some(true)) => break,
                    Ok(Some(false)) => cx.background_executor().timer(tick).await,
                    // It ended, or its terminal was closed.
                    _ => return,
                }
            }
            // Its box is drawn a moment after; and Enter is its own key
            // press, not the paste's last character.
            cx.background_executor().timer(tick * 3).await;
            _ = terminal.read_with(cx, |terminal, _| terminal.paste_text(&prompt));
            cx.background_executor().timer(tick * 2).await;
            _ = terminal.read_with(cx, |terminal, _| terminal.press_enter());
        })
        .detach();
        Ok(session)
    }

    /// Types `text` into the CLI of the session in front, for the user to
    /// send there (it is pasted, not entered). A session whose CLI is not
    /// running says so: nothing is typed into nowhere.
    pub(crate) fn type_in_cli(&mut self, text: &str, window: &mut Window, cx: &mut Context<Self>) {
        let terminal = self
            .chat
            .read(cx)
            .active_session_id(cx)
            .and_then(|session| cli_terminal(self.project, session, cx));
        let Some(terminal) = terminal else {
            use gpui_kit::component::WindowExt as _;
            window.push_notification(
                "This session's CLI is not running. Continue it, or switch to the chat, then send that again.",
                cx,
            );
            return;
        };
        terminal.read(cx).paste_text(text);
        if let Some((view, _)) = self.views.borrow().get(&terminal.entity_id()) {
            view.read(cx).focus_handle(cx).focus(window, cx);
        }
    }

    /// Closes the CLI of `session` (its program ends).
    pub(crate) fn close_cli(&mut self, session: SessionId, cx: &mut Context<Self>) {
        let Some(terminal) = cli_terminal(self.project, session, cx) else {
            return;
        };
        self.views.borrow_mut().remove(&terminal.entity_id());
        if let Some(terminals) = TerminalHub::existing_agent_terminals(self.project, cx) {
            terminals.update(cx, |terminals, cx| terminals.close(&terminal, cx));
        }
    }

    /// Shows session `id` as it is stored now (its form changed).
    fn show_session_again(&mut self, id: SessionId, cx: &mut Context<Self>) {
        let session = AppState::store(cx).session(id).ok().flatten();
        self.chat
            .update(cx, |chat, cx| chat.set_session(session, cx));
        cx.emit(CliFormEvent::Shown(id));
        cx.notify();
    }
}
