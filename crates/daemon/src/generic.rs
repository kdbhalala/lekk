//! Data-driven adapter for CLI agents with no special logic. One row of `AGENTS` is one agent.
//! Status comes from PTY text only. Lekk does not learn these agents' session ids, so resume needs an id from the caller.

use std::process::Command;

use lekk_core::{AgentAdapter, AgentStatus, Capabilities, Launch, StatusInput};

use crate::agy::last_status;

/// One agent kind. Add a row to `AGENTS` to add an agent.
pub struct Spec {
    /// Kind id, as stored and sent over IPC.
    pub id: &'static str,
    pub label: &'static str,
    /// Program run on PATH.
    pub command: &'static str,
    /// Arguments that resume a session. `{}` is the session id. Empty when the agent cannot resume.
    pub resume: &'static [&'static str],
    /// Screen text that marks each status. The marker that appears last on screen wins.
    pub markers: &'static [(&'static str, AgentStatus)],
    /// True only when the agent writes a documented transcript that the Chat tab can read.
    pub chat: bool,
}

/// Markers shared by agents whose screens were not checked. Each row below may override them.
const DEFAULT_MARKERS: &[(&str, AgentStatus)] = &[
    ("esc to interrupt", AgentStatus::Running),
    ("esc to cancel", AgentStatus::Running),
    ("trust this folder", AgentStatus::Waiting),
    ("enter to confirm", AgentStatus::Waiting),
    ("(y/n)", AgentStatus::Waiting),
];

/// OpenCode 2.4.4 screens: "Thinking…" while it works, "All done" after a turn, "Ask anything" at the idle composer.
const OPENCODE_MARKERS: &[(&str, AgentStatus)] = &[
    ("thinking…", AgentStatus::Running),
    ("all done", AgentStatus::Idle),
    ("ask anything", AgentStatus::Idle),
];

/// Copilot 1.x screens: the busy footer "ctrl+c interrupt", menus ending in "enter to select", and the idle footer "/ commands".
const COPILOT_MARKERS: &[(&str, AgentStatus)] = &[
    ("ctrl+c interrupt", AgentStatus::Running),
    ("do you trust the files", AgentStatus::Waiting),
    ("do you want to run this command", AgentStatus::Waiting),
    ("enter to select", AgentStatus::Waiting),
    ("/ commands", AgentStatus::Idle),
];

/// Pi 1.3 screens. "Working" with a spinner shows while a turn runs. Its idle screen has no marker, so it stays Running.
const PI_MARKERS: &[(&str, AgentStatus)] = &[("working", AgentStatus::Running)];

/// Crush 0.55 first-run menus end with "enter confirm".
const CRUSH_MARKERS: &[(&str, AgentStatus)] = &[("enter confirm", AgentStatus::Waiting)];

/// Every agent kind that runs through `Spec`. Claude, Codex and Antigravity have their own adapters.
pub static AGENTS: &[Spec] = &[
    Spec { id: "copilot", label: "Copilot", command: "copilot", resume: &["--resume={}"], markers: COPILOT_MARKERS, chat: true },
    Spec { id: "cursor", label: "Cursor", command: "cursor-agent", resume: &["--resume", "{}"], markers: DEFAULT_MARKERS, chat: false },
    Spec { id: "opencode", label: "OpenCode", command: "opencode", resume: &["--session", "{}"], markers: OPENCODE_MARKERS, chat: true },
    Spec { id: "pi", label: "Pi", command: "pi", resume: &["--session", "{}"], markers: PI_MARKERS, chat: false },
    Spec { id: "omp", label: "OMP", command: "omp", resume: &["--resume={}"], markers: DEFAULT_MARKERS, chat: true },
    Spec { id: "droid", label: "Droid", command: "droid", resume: &["--resume", "{}"], markers: DEFAULT_MARKERS, chat: true },
    Spec { id: "devin", label: "Devin", command: "devin", resume: &["--resume", "{}"], markers: DEFAULT_MARKERS, chat: false },
    Spec { id: "kimi", label: "Kimi", command: "kimi", resume: &["--session", "{}"], markers: DEFAULT_MARKERS, chat: true },
    Spec { id: "kilo", label: "Kilo", command: "kilo", resume: &["--session", "{}"], markers: DEFAULT_MARKERS, chat: false },
    Spec { id: "hermes", label: "Hermes", command: "hermes", resume: &["--resume", "{}"], markers: DEFAULT_MARKERS, chat: false },
    Spec { id: "qoder", label: "Qoder", command: "qodercli", resume: &["--resume", "{}"], markers: DEFAULT_MARKERS, chat: false },
    Spec { id: "qwen", label: "Qwen", command: "qwen", resume: &["--resume", "{}"], markers: DEFAULT_MARKERS, chat: false },
    Spec { id: "letta", label: "Letta", command: "letta", resume: &["--conversation", "{}"], markers: DEFAULT_MARKERS, chat: false },
    Spec { id: "mastracode", label: "Mastra Code", command: "mastracode", resume: &["--thread", "{}"], markers: DEFAULT_MARKERS, chat: false },
    Spec { id: "grok", label: "Grok", command: "grok", resume: &["--resume", "{}"], markers: DEFAULT_MARKERS, chat: true },
    Spec { id: "amp", label: "Amp", command: "amp", resume: &[], markers: DEFAULT_MARKERS, chat: false },
    Spec { id: "kiro", label: "Kiro", command: "kiro", resume: &[], markers: DEFAULT_MARKERS, chat: false },
    Spec { id: "gemini", label: "Gemini", command: "gemini", resume: &[], markers: DEFAULT_MARKERS, chat: false },
    Spec { id: "cline", label: "Cline", command: "cline", resume: &[], markers: DEFAULT_MARKERS, chat: false },
    Spec { id: "crush", label: "Crush", command: "crush", resume: &["--session", "{}"], markers: CRUSH_MARKERS, chat: false },
];

/// The spec for kind `kind`, if it is one of `AGENTS`.
pub fn find(kind: &str) -> Option<&'static Spec> {
    AGENTS.iter().find(|s| s.id == kind)
}

impl AgentAdapter for Spec {
    fn capabilities(&self) -> Capabilities {
        Capabilities { resume: !self.resume.is_empty(), hooks_cover_status: false }
    }

    fn spawn(&self, launch: &Launch<'_>) -> Command {
        let mut cmd = Command::new(self.command);
        cmd.current_dir(launch.worktree).env("LEKK_AGENT_ID", launch.agent_id);
        cmd
    }

    fn resume(&self, launch: &Launch<'_>, session_id: &str) -> Option<Command> {
        if self.resume.is_empty() {
            return None;
        }
        let mut cmd = self.spawn(launch);
        cmd.args(self.resume.iter().map(|arg| arg.replace("{}", session_id)));
        Some(cmd)
    }

    fn send_prompt(&self, prompt: &str) -> Vec<u8> {
        format!("\x1b[200~{prompt}\x1b[201~\r").into_bytes()
    }

    fn interrupt_key(&self) -> &'static [u8] {
        match self.id {
            "gemini" | "pi" | "opencode" => b"\x1b",
            _ => b"\x03",
        }
    }

    fn parse_status(&self, input: StatusInput<'_>) -> Option<AgentStatus> {
        match input {
            StatusInput::Structured(_) => None,
            StatusInput::Pty(text) => last_status(text, self.markers, false),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashSet;
    use std::path::Path;

    fn args(cmd: &Command) -> Vec<String> {
        cmd.get_args().map(|a| a.to_string_lossy().into_owned()).collect()
    }

    #[test]
    fn ids_are_unique_and_programs_named() {
        let ids: HashSet<_> = AGENTS.iter().map(|s| s.id).collect();
        assert_eq!(ids.len(), AGENTS.len());
        assert!(AGENTS.iter().all(|s| !s.command.is_empty() && !s.command.contains(' ')));
        assert!(find("claude").is_none() && find("cursor").is_some());
    }

    #[test]
    fn resume_fills_the_session_id() {
        let launch = Launch { worktree: Path::new("/wt"), agent_id: "a1", lekk: None };
        let copilot = find("copilot").unwrap();
        assert!(copilot.capabilities().resume);
        let cmd = copilot.resume(&launch, "s-1").unwrap();
        assert_eq!(cmd.get_program(), "copilot");
        assert_eq!(args(&cmd), ["--resume=s-1"]);
        assert_eq!(args(&find("cursor").unwrap().resume(&launch, "s-2").unwrap()), ["--resume", "s-2"]);
        assert_eq!(cmd.get_current_dir(), Some(Path::new("/wt")));
    }

    #[test]
    fn agent_without_resume_refuses() {
        let launch = Launch { worktree: Path::new("/wt"), agent_id: "a1", lekk: None };
        let amp = find("amp").unwrap();
        assert!(!amp.capabilities().resume);
        assert!(amp.resume(&launch, "x").is_none());
        assert_eq!(args(&amp.spawn(&launch)), Vec::<String>::new());
    }

    /// Screen text from OpenCode 2.4.4, ANSI-stripped.
    #[test]
    fn opencode_screens() {
        let oc = find("opencode").unwrap();
        let p = |t| oc.parse_status(StatusInput::Pty(t));
        let working = "┃ Write a notes file ┃ ⠋ Thinking… ■■⬝⬝⬝⬝⬝⬝⠙■■■";
        assert_eq!(p(working), Some(AgentStatus::Running));
        let done = "┃ Ask anything… ┃ ✓ All done · Write notes · took 5s · create1 file Build";
        assert_eq!(p(done), Some(AgentStatus::Idle));
        let next_turn = format!("{done} ┃ Append a line ⠋ Thinking…");
        assert_eq!(p(&next_turn), Some(AgentStatus::Running));
    }

    /// Screen text from Copilot, ANSI-stripped.
    #[test]
    fn copilot_screens() {
        let cp = find("copilot").unwrap();
        let p = |t| cp.parse_status(StatusInput::Pty(t));
        let trust = "Do you trust the files in this folder?  ❯ 1. Yes  ↑/↓ to navigate · enter to select";
        assert_eq!(p(trust), Some(AgentStatus::Waiting));
        let busy = "· 6 B ctrl+c interrupt  ❯ Create hello.txt containing hi";
        assert_eq!(p(busy), Some(AgentStatus::Running));
        let menu = "┃ Do you want to run this command? ❯ 1. Yes ↑/↓ to navigate · enter to select";
        assert_eq!(p(menu), Some(AgentStatus::Waiting));
        let idle = "← open sidebar · Interactive · Manual Approval · / commands";
        assert_eq!(p(&format!("{menu} {idle}")), Some(AgentStatus::Idle));
    }

    /// Screen text from Pi 1.3 while a turn runs, ANSI-stripped.
    #[test]
    fn pi_screens() {
        let pi = find("pi").unwrap();
        let p = |t| pi.parse_status(StatusInput::Pty(t));
        assert_eq!(p("── ⠙ Working ─────────"), Some(AgentStatus::Running));
        assert_eq!(p("Created hello.txt containing hi.  ↑8.5k ↓30 (auto)"), None);
    }

    #[test]
    fn status_comes_from_the_screen() {
        let amp = find("amp").unwrap();
        let p = |t| amp.parse_status(StatusInput::Pty(t));
        assert_eq!(p("working · esc to interrupt"), Some(AgentStatus::Running));
        assert_eq!(p("Do you trust this folder?\n  enter to confirm"), Some(AgentStatus::Waiting));
        assert_eq!(p("plain text"), None);
        assert_eq!(amp.parse_status(StatusInput::Structured("{}")), None);
    }
}
