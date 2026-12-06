//! One running agent process for one project.
//!
//! All chat sessions of a project that use the same agent share a process
//! (agents such as the Claude adapter cost hundreds of MB each). The
//! connection performs the ACP handshake, then routes the agent's updates and
//! questions to the [`ChatThread`] that owns each ACP session.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use agent_client_protocol_schema::ProtocolVersion;
use agent_client_protocol_schema::v1::{
    ClientCapabilities, ElicitationCapabilities, ElicitationFormCapabilities,
    FileSystemCapabilities, Implementation, InitializeRequest, InitializeResponse,
    RequestPermissionOutcome, RequestPermissionRequest, RequestPermissionResponse,
    SelectedPermissionOutcome,
};
use futures::FutureExt as _;
use futures::future::Shared;
use gpui_kit::{App, AppContext as _, Context, SharedString, Task, WeakEntity};
use serde_json::{Value, json};

use crate::agents::{AgentSpec, Availability};
use crate::rpc::{Incoming, IncomingMessages, RpcError, RpcProcess};
use crate::thread::ChatThread;

/// How long the agent's messages are applied in one go before the window
/// gets its turn: a burst (a long history played back, a command that
/// prints a lot) must leave room for frames and for Stop to be pressed.
const BATCH: Duration = Duration::from_millis(4);

/// What a ready agent offers.
#[derive(Clone)]
pub struct Ready {
    pub process: Arc<RpcProcess>,
    /// The agent accepts files embedded in the prompt (else we send links).
    pub embedded_context: bool,
    /// The agent accepts images in prompts (screenshots, annotations).
    pub images: bool,
    /// The agent can resume an earlier session (`session/load`).
    pub load_session: bool,
    /// The agent can end a session it holds (`session/close`), freeing what
    /// it keeps for it (Claude Code: a process of its own, with its MCP
    /// servers).
    pub close_session: bool,
    /// Ways to sign in that the agent handles itself (`authenticate`).
    pub sign_in: Vec<SignInMethod>,
    /// A message can be added to a running turn (`_session/steering`).
    pub steering: bool,
}

#[derive(Debug, Clone, PartialEq)]
pub struct SignInMethod {
    pub id: String,
    pub name: String,
    pub description: Option<String>,
}

/// Resolves once the handshake is done; cloneable so every thread can await it.
pub type ReadyTask = Shared<Task<Result<Ready, SharedString>>>;

pub struct AgentConnection {
    spec: &'static AgentSpec,
    ready: ReadyTask,
    process: Option<Arc<RpcProcess>>,
    /// ACP session id → the thread that owns it.
    threads: HashMap<String, WeakEntity<ChatThread>>,
    /// Set when the process exits; new prompts then restart the agent.
    exited: Option<SharedString>,
    _incoming: Option<Task<()>>,
}

impl AgentConnection {
    /// Starts `spec` in `cwd`. Never fails: problems surface when a thread
    /// awaits [`Self::ready`], as a message the chat can show.
    pub fn start(spec: &'static AgentSpec, cwd: PathBuf, cx: &mut Context<Self>) -> Self {
        Self::start_with(spec, cwd, Vec::new(), cx)
    }

    /// [`Self::start`], with `env` set for the agent's process too.
    pub fn start_with(
        spec: &'static AgentSpec,
        cwd: PathBuf,
        env: Vec<(String, String)>,
        cx: &mut Context<Self>,
    ) -> Self {
        Self::start_prepared(spec, move || (cwd, env), cx)
    }

    /// [`Self::start_with`], with the folder and the environment worked
    /// out by `prepare` where the process is started: on a background
    /// task. Finding the program waits for the login shell's environment
    /// (seconds, right after the app started), and starting it takes a
    /// while too; neither may hold the window, nor may what `prepare`
    /// reads or writes.
    pub(crate) fn start_prepared(
        spec: &'static AgentSpec,
        prepare: impl FnOnce() -> (PathBuf, Vec<(String, String)>) + Send + 'static,
        cx: &mut Context<Self>,
    ) -> Self {
        let (started, starting) = futures::channel::oneshot::channel();
        let ready = cx
            .background_spawn(async move {
                let (cwd, env) = prepare();
                let (process, incoming) = launch(spec, &cwd, env)?;
                // Its messages are taken on the UI's thread, the answer to
                // the handshake among them.
                let _ = started.send((process.clone(), incoming));
                initialize(process, spec).await
            })
            .shared();

        let incoming_task = cx.spawn(async move |this, cx| {
            // Not started: `ready` says why.
            let Ok((process, incoming)) = starting.await else {
                return;
            };
            let kept = this.update(cx, |this, _| {
                // Ended while it was starting: it is not to run on.
                if this.exited.is_some() {
                    process.stop();
                    return false;
                }
                this.process = Some(process);
                true
            });
            if !matches!(kept, Ok(true)) {
                return;
            }
            while let Some(first) = incoming.next().await {
                let began = Instant::now();
                let mut message = Some(first);
                while let Some(next) = message.take() {
                    let closed = matches!(next, Incoming::Closed);
                    if this.update(cx, |this, cx| this.handle(next, cx)).is_err() || closed {
                        return;
                    }
                    if began.elapsed() < BATCH {
                        message = incoming.next_now();
                    }
                }
                // The window draws and takes input before the next ones,
                // and whoever got an answer among these acts on it.
                smol::future::yield_now().await;
            }
        });

        Self {
            spec,
            ready,
            process: None,
            threads: HashMap::new(),
            exited: None,
            _incoming: Some(incoming_task),
        }
    }

    pub fn spec(&self) -> &'static AgentSpec {
        self.spec
    }

    pub fn ready(&self) -> ReadyTask {
        self.ready.clone()
    }

    pub fn has_exited(&self) -> bool {
        self.exited.is_some()
    }

    /// Whether one of its chats other than `except` (being updated) works.
    pub(crate) fn busy(&self, except: Option<gpui_kit::EntityId>, cx: &App) -> bool {
        self.threads
            .values()
            .filter_map(WeakEntity::upgrade)
            .filter(|thread| Some(thread.entity_id()) != except)
            .any(|thread| *thread.read(cx).status() != crate::ThreadStatus::Idle)
    }

    /// Stops the agent, so the next message starts it again (with what it
    /// is started with now, such as Cline's provider); its chats go on in
    /// new sessions. Not while one of them works: false then. `asking` is
    /// the chat that asked (being updated, so it sees to itself).
    pub fn restart(&mut self, asking: Option<gpui_kit::EntityId>, cx: &mut Context<Self>) -> bool {
        if self.busy(asking, cx) {
            return false;
        }
        self.end(asking, format!("{} restarted.", self.spec.name).into(), cx);
        true
    }

    /// Ends the agent's process, whatever its chats are doing: those other
    /// than `asking` are told `message`, and a turn of theirs ends with it.
    /// For a restart nothing is at work; a chat whose turn does not stop
    /// when asked ends the process under the others too.
    pub fn end(
        &mut self,
        asking: Option<gpui_kit::EntityId>,
        message: SharedString,
        cx: &mut Context<Self>,
    ) {
        let threads: Vec<_> = self
            .threads
            .values()
            .filter_map(WeakEntity::upgrade)
            .filter(|thread| Some(thread.entity_id()) != asking)
            .collect();
        if let Some(process) = self.process.take() {
            process.stop();
        }
        self.exited = Some(message.clone());
        // Its output closing later finds no chat to tell.
        self.threads.clear();
        for thread in threads {
            thread.update(cx, |thread, cx| thread.agent_exited(message.clone(), cx));
        }
    }

    /// Ends the agent session `session` (once known: it may still be being
    /// set up) when the agent can (`session/close`). A chat that goes away
    /// does this, so its session does not live on in the agent until the
    /// agent exits.
    pub(crate) fn close_session(
        &self,
        session: impl Future<Output = Option<String>> + Send + 'static,
        cx: &App,
    ) {
        let ready = self.ready.clone();
        cx.background_spawn(async move {
            let (Some(session_id), Ok(ready)) = (session.await, ready.await) else {
                return;
            };
            if !ready.close_session {
                return;
            }
            if let Err(err) = ready
                .process
                .request("session/close", json!({ "sessionId": session_id }))
                .await
            {
                tracing::debug!("closing agent session {session_id}: {err:#}");
            }
        })
        .detach();
    }

    /// Whether the agent can end one session and go on with its others
    /// (`session/close`); `None` while it has not started far enough to
    /// say.
    pub(crate) fn closes_sessions(&self) -> Option<bool> {
        self.ready
            .clone()
            .now_or_never()
            .and_then(Result::ok)
            .map(|ready| ready.close_session)
    }

    /// [`Self::close_session`], waited for: resolves once the agent said
    /// the session is closed (or will not: it cannot, it went away, or it
    /// took longer than a program should to let go of a conversation).
    /// What is started on the conversation next waits for this.
    pub(crate) fn closed_session(
        &self,
        session: impl Future<Output = Option<String>> + Send + 'static,
        cx: &App,
    ) -> Task<()> {
        let ready = self.ready.clone();
        let timeout = cx
            .background_executor()
            .timer(std::time::Duration::from_secs(5));
        cx.background_spawn(async move {
            let close = async {
                let (Some(session_id), Ok(ready)) = (session.await, ready.await) else {
                    return;
                };
                if !ready.close_session {
                    return;
                }
                if let Err(err) = ready
                    .process
                    .request("session/close", json!({ "sessionId": session_id }))
                    .await
                {
                    tracing::debug!("closing agent session {session_id}: {err:#}");
                }
            };
            futures::pin_mut!(close);
            futures::future::select(close, timeout).await;
        })
    }

    /// Runs an agent-handled sign-in (it may open the browser).
    pub fn sign_in(
        &self,
        method_id: String,
        cx: &mut Context<Self>,
    ) -> Task<Result<(), SharedString>> {
        let ready = self.ready.clone();
        cx.background_spawn(async move {
            let ready = ready.await?;
            ready
                .process
                .request("authenticate", json!({ "methodId": method_id }))
                .await
                .map(|_| ())
                .map_err(|err| SharedString::from(format!("Sign-in failed: {err:#}")))
        })
    }

    pub fn register_thread(&mut self, acp_session_id: String, thread: WeakEntity<ChatThread>) {
        // Chats closed since are forgotten.
        self.threads.retain(|_, known| known.upgrade().is_some());
        self.threads.insert(acp_session_id, thread);
    }

    fn thread(&self, acp_session_id: &str) -> Option<gpui_kit::Entity<ChatThread>> {
        self.threads
            .get(acp_session_id)
            .and_then(WeakEntity::upgrade)
    }

    fn handle(&mut self, message: Incoming, cx: &mut Context<Self>) {
        match message {
            Incoming::Update(parsed) => {
                let parsed = *parsed;
                if let Some(info) = &parsed.rate_limit {
                    crate::rate_limits::RateLimits::record(self.spec.name, info, cx);
                }
                if let Some(thread) = self.thread(&parsed.session_id) {
                    thread.update(cx, |thread, cx| {
                        thread.apply_update(parsed.update, parsed.parent, cx)
                    });
                }
            }
            Incoming::Notification { .. } => {}
            Incoming::Request { id, method, params } if method == "session/request_permission" => {
                self.request_permission(id, params, cx);
            }
            Incoming::Request { id, method, params } if method == "elicitation/create" => {
                self.ask(id, params, cx);
            }
            Incoming::Request { id, method, .. } => {
                // We advertise no fs/terminal capabilities, so agents should
                // not ask; answer politely if one does.
                if let Some(process) = &self.process {
                    let _ = process.respond(
                        id,
                        Err(RpcError {
                            code: -32601,
                            message: format!("{} does not support `{method}`", ph_brand::NAME),
                        }),
                    );
                }
            }
            Incoming::Closed => {
                let tail = self
                    .process
                    .as_ref()
                    .map(|process| process.stderr_tail().join("\n"))
                    .unwrap_or_default();
                let message: SharedString = if tail.trim().is_empty() {
                    format!("{} stopped.", self.spec.name).into()
                } else {
                    format!("{} stopped:\n{tail}", self.spec.name).into()
                };
                self.exited = Some(message.clone());
                for thread in self.threads.values().filter_map(WeakEntity::upgrade) {
                    thread.update(cx, |thread, cx| thread.agent_exited(message.clone(), cx));
                }
            }
        }
    }

    fn request_permission(&mut self, id: Value, params: Value, cx: &mut Context<Self>) {
        let Some(process) = self.process.clone() else {
            return;
        };
        let request: RequestPermissionRequest = match serde_json::from_value(params) {
            Ok(request) => request,
            Err(err) => {
                let _ = process.respond(
                    id,
                    Err(RpcError {
                        code: -32602,
                        message: err.to_string(),
                    }),
                );
                return;
            }
        };
        let respond = move |choice: Option<String>, _: &mut App| {
            let outcome = match choice {
                Some(option_id) => {
                    RequestPermissionOutcome::Selected(SelectedPermissionOutcome::new(option_id))
                }
                None => RequestPermissionOutcome::Cancelled,
            };
            let response = serde_json::to_value(RequestPermissionResponse::new(outcome))
                .unwrap_or(Value::Null);
            let _ = process.respond(id, Ok(response));
        };
        match self.thread(&request.session_id.0) {
            Some(thread) => thread.update(cx, |thread, cx| {
                thread.request_permission(request, respond, cx)
            }),
            None => respond(None, cx),
        }
    }
}

impl AgentConnection {
    /// A question with a form (Claude's AskUserQuestion, an MCP server
    /// asking for a value), shown in the chat it belongs to.
    fn ask(&mut self, id: Value, params: Value, cx: &mut Context<Self>) {
        let Some(process) = self.process.clone() else {
            return;
        };
        let respond = move |reply: crate::permission::Reply, _: &mut App| {
            use crate::permission::Reply;
            let response = match reply {
                Reply::Answered(content) => json!({ "action": "accept", "content": content }),
                Reply::Declined => json!({ "action": "decline" }),
                Reply::Chose(_) | Reply::Cancelled => json!({ "action": "cancel" }),
            };
            let _ = process.respond(id, Ok(response));
        };
        let Some(form) = crate::form::Form::parse(&params) else {
            return respond(crate::permission::Reply::Declined, cx);
        };
        // A subagent's question names its own session: find the chat by
        // the tool call it asks for instead.
        let session = params["sessionId"].as_str().unwrap_or_default();
        let tool_call = params["toolCallId"].as_str();
        let thread = self.thread(session).or_else(|| {
            self.threads
                .values()
                .filter_map(WeakEntity::upgrade)
                .find(|thread| tool_call.is_some_and(|id| thread.read(cx).has_tool_call(id)))
        });
        match thread {
            Some(thread) => thread.update(cx, |thread, cx| thread.ask(form, respond, cx)),
            None => respond(crate::permission::Reply::Cancelled, cx),
        }
    }
}

/// Starts `spec`'s program in `cwd`, with the login shell's environment,
/// the agent's own variables and `env` over it. Called on a background
/// task: it waits for the login shell and for the system.
fn launch(
    spec: &'static AgentSpec,
    cwd: &Path,
    env: Vec<(String, String)>,
) -> Result<(Arc<RpcProcess>, IncomingMessages), SharedString> {
    match spec.availability() {
        Availability::Ready { program, args } => {
            let mut vars = ph_env::shell_env().clone();
            vars.extend(
                spec.env
                    .iter()
                    .map(|(name, value)| (name.to_string(), value.to_string())),
            );
            // Codex's adapter runs the user's own Codex when that is the
            // newer one: the models a chat offers are those of the Codex
            // it runs.
            if spec.id == "codex" {
                crate::codex::run_own(&mut vars, &env);
            }
            vars.extend(env);
            RpcProcess::spawn(&program, &args, cwd, &vars).map_err(|err| {
                SharedString::from(format!("Could not start {}: {err:#}", spec.name))
            })
        }
        Availability::Missing(reason) => Err(reason.into()),
    }
}

/// The ACP handshake. We offer no file-system or terminal capabilities:
/// agents use their own tools, and PilotHouse watches the results.
async fn initialize(
    process: Arc<RpcProcess>,
    spec: &'static AgentSpec,
) -> Result<Ready, SharedString> {
    let request = InitializeRequest::new(ProtocolVersion::V1)
        .client_capabilities(
            ClientCapabilities::new()
                .fs(FileSystemCapabilities::new()
                    .read_text_file(false)
                    .write_text_file(false))
                .terminal(false)
                // Questions with forms are answered in the chat.
                .elicitation(
                    ElicitationCapabilities::new().form(ElicitationFormCapabilities::new()),
                )
                // What a command prints comes as it is printed, with the
                // command's exit code at its end (see `CommandRun`).
                .meta(
                    json!({ "terminal_output_delta": true })
                        .as_object()
                        .cloned(),
                ),
        )
        .client_info(Implementation::new("pilothouse", env!("CARGO_PKG_VERSION")));
    let params = serde_json::to_value(&request).unwrap_or_else(|_| json!({}));
    let result = process.request("initialize", params).await.map_err(|err| {
        let tail = process.stderr_tail().join("\n");
        // A build of the CLI without its editor mode: said plainly, with
        // the way that does work.
        if let Some(flag) = spec.refused_flag(&format!("{err:#}\n{tail}")) {
            crate::agents::note_chat_unsupported(spec);
            return SharedString::from(format!(
                "{name} here cannot run in a chat: this build of it does not know `{flag}`, its editor mode. It works in a terminal of a workspace, where {app} follows it like a chat.",
                name = spec.name,
                app = ph_brand::NAME,
            ));
        }
        SharedString::from(if tail.trim().is_empty() {
            format!("{} did not start: {err:#}", spec.name)
        } else {
            format!("{} did not start: {err:#}\n{tail}", spec.name)
        })
    })?;
    crate::agents::note_chat_supported(spec);
    let steering = result["_meta"]["steering"]["supported"].as_bool() == Some(true);
    // Sign-in methods are read from raw JSON: the typed enum also holds
    // terminal-based methods we cannot run.
    let sign_in = result
        .get("authMethods")
        .and_then(Value::as_array)
        .map(|methods| {
            methods
                .iter()
                .filter(|method| {
                    method
                        .get("type")
                        .and_then(Value::as_str)
                        .is_none_or(|kind| kind == "agent")
                })
                .filter_map(|method| {
                    Some(SignInMethod {
                        id: method.get("id")?.as_str()?.to_string(),
                        name: method.get("name")?.as_str()?.to_string(),
                        description: method
                            .get("description")
                            .and_then(Value::as_str)
                            .map(str::to_string),
                    })
                })
                .collect()
        })
        .unwrap_or_default();
    let response: InitializeResponse = serde_json::from_value(result).map_err(|err| {
        SharedString::from(format!("{} sent an unexpected handshake: {err}", spec.name))
    })?;
    let capabilities = response.agent_capabilities;
    Ok(Ready {
        process,
        embedded_context: capabilities.prompt_capabilities.embedded_context,
        images: capabilities.prompt_capabilities.image,
        load_session: capabilities.load_session,
        close_session: capabilities.session_capabilities.close.is_some(),
        sign_in,
        steering,
    })
}
