use std::path::Path;
use std::process::Command;

use crate::model::AgentStatus;

/// Hibernation is allowed only when `resume` is true.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Capabilities {
    pub resume: bool,
    /// Hooks report every status, so PTY text is ignored once the first hook arrives.
    pub hooks_cover_status: bool,
}

/// One launch of an agent: where it runs, its id, and the `lekk` binary its hooks should call.
/// `lekk` is `None` when no hook binary was found, so the agent starts without hooks.
#[derive(Debug, Clone, Copy)]
pub struct Launch<'a> {
    pub worktree: &'a Path,
    pub agent_id: &'a str,
    pub lekk: Option<&'a Path>,
}

/// Status input. Structured output wins; PTY text is the fallback.
#[derive(Debug, Clone, Copy)]
pub enum StatusInput<'a> {
    Structured(&'a str),
    Pty(&'a str),
}

/// One implementation per CLI agent (Claude Code, Codex, ...).
/// Commands are returned, not run, so the daemon can host them in a PTY.
pub trait AgentAdapter: Sync {
    fn capabilities(&self) -> Capabilities;

    /// Command that starts a fresh agent for `launch`.
    fn spawn(&self, launch: &Launch<'_>) -> Command;

    /// Command that resumes session `session_id` for `launch`.
    /// Only call when `capabilities().resume` is true.
    fn resume(&self, launch: &Launch<'_>, session_id: &str) -> Option<Command>;

    /// Bytes to write to the agent's input for `prompt`.
    fn send_prompt(&self, prompt: &str) -> Vec<u8>;

    /// Bytes that interrupt a working turn without closing the agent.
    fn interrupt_key(&self) -> &'static [u8] {
        b"\x03"
    }

    /// Available choices for /model, without making a network request.
    fn models(&self) -> Vec<String> {
        Vec::new()
    }

    /// None when the input does not show a known status.
    fn parse_status(&self, input: StatusInput<'_>) -> Option<AgentStatus>;
}
