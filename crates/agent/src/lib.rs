//! Agent chat for PilotHouse.
//!
//! PilotHouse drives the coding agents the user already has (Claude Code,
//! Codex, Gemini CLI, Antigravity, Cline) over the [Agent Client Protocol](https://agentclientprotocol.com):
//! each agent runs as a child process speaking JSON-RPC on stdio.
//!
//! - [`rpc`]: the process and JSON-RPC plumbing.
//! - [`AgentConnection`]: one agent process per project; the ACP handshake and
//!   message routing.
//! - [`ChatThread`]: one session's transcript and prompt turns.
//! - [`chats`]: each workspace's agents and chats, kept outside any window.
//! - [`ChatPanel`]: the chat column UI.
//! - [`ApprovalInbox`]: permission requests from every agent, in one place.
//!
//! Every new agent session is given the PilotHouse MCP server, so agents can
//! use the app's browser, devices and tests.

pub mod agents;
pub mod agents_view;
mod antigravity_store;
pub mod approvals;
mod attachment_view;
pub mod attachments;
mod chat_panel;
pub mod chats;
pub mod claude_rules;
pub mod cli_sessions;
pub mod cli_transcript;
pub mod cline;
mod codex;
mod connection;
mod entry_view;
pub mod evidence;
pub mod explanations;
pub mod form;
mod gemini_trust;
pub mod installed;
pub mod instructions;
pub mod mcp_config;
mod mention_complete;
mod model_picker;
pub mod oneshot;
pub mod options;
pub mod own_files;
mod permission;
pub mod preload;
pub mod profiles;
pub mod rate_limits;
pub mod reply;
pub mod review_card;
mod review_policy;
pub mod review_rounds;
pub mod rpc;
pub mod setup;
pub mod setup_view;
pub mod skills;
mod thread;
pub mod tools_view;
mod transcript;
mod transcript_scroll;
pub mod usage_logs;
pub mod usage_meter;
pub mod view_mode;

pub use attachments::{Attachment, LiveSources, PullBrief};
pub use chat_panel::{
    ChatAction, ChatContext, ChatMarks, ChatPanel, ChatPanelEvent, CliView, Form, HeaderTabs,
    Instructions, Prepare, Starter,
};
pub use chats::{
    ChatHub, ChatState, ChatSummary, ChatsActivity, Preparing, WorkspaceChats, WorkspaceChatsEvent,
};
pub use connection::AgentConnection;
pub use permission::{ApprovalInbox, PermissionRequest};
pub use thread::{ChatThread, Handover, ReviewTurn, ThreadStatus, own_tools_command};
