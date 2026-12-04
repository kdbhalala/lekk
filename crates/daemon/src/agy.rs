//! Antigravity CLI (`agy`) adapter. It has no per-spawn hooks, so status comes from PTY text only.

use std::process::Command;

use lekk_core::{AgentAdapter, AgentStatus, Capabilities, Launch, StatusInput};

pub struct Agy;

/// Status of the marker that appears last in `text`. Text and markers compare without whitespace, in lower case.
/// With `spinner`, a braille spinner char (U+2801..U+28FF) counts as a Running marker.
pub(crate) fn last_status(
    text: &str,
    markers: &[(&str, AgentStatus)],
    spinner: bool,
) -> Option<AgentStatus> {
    let squash = |s: &str| -> String {
        s.chars()
            .filter(|c| !c.is_whitespace())
            .flat_map(char::to_lowercase)
            .collect()
    };
    let text = squash(text);
    let mut best = markers
        .iter()
        .filter_map(|(m, status)| Some((text.rfind(&squash(m))?, *status)))
        .max_by_key(|(at, _)| *at);
    if spinner {
        if let Some(at) = text.rfind(|c| ('\u{2801}'..='\u{28ff}').contains(&c)) {
            if best.is_none_or(|(b, _)| at > b) {
                best = Some((at, AgentStatus::Running));
            }
        }
    }
    best.map(|(_, status)| status)
}

/// Agy draws its "Antigravity CLI <version>" banner when ready (also after the trust menu), rings
/// OSC 9 "Antigravity CLI is ready for input" when a turn ends and draws a braille spinner while it works.
/// Its menus (trust, permission) end with "enter Confirm".
const MARKERS: [(&str, AgentStatus); 2] = [
    ("Antigravity CLI", AgentStatus::Idle),
    ("enter Confirm", AgentStatus::Waiting),
];

impl AgentAdapter for Agy {
    fn capabilities(&self) -> Capabilities {
        Capabilities { resume: true, hooks_cover_status: false, resume_latest: true }
    }

    fn spawn(&self, launch: &Launch<'_>) -> Command {
        let mut cmd = Command::new("agy");
        cmd.current_dir(launch.worktree).env("LEKK_AGENT_ID", launch.agent_id);
        cmd
    }

    /// `--continue` opens the latest conversation of the worktree; `session_id` is unused.
    fn resume(&self, launch: &Launch<'_>, _session_id: &str) -> Option<Command> {
        let mut cmd = self.spawn(launch);
        cmd.arg("--continue");
        Some(cmd)
    }

    fn send_prompt(&self, prompt: &str) -> Vec<u8> {
        format!("\x1b[200~{prompt}\x1b[201~\r").into_bytes()
    }

    fn parse_status(&self, input: StatusInput<'_>) -> Option<AgentStatus> {
        match input {
            StatusInput::Structured(_) => None,
            StatusInput::Pty(text) => last_status(text, &MARKERS, true),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;

    fn p(text: &str) -> Option<AgentStatus> {
        Agy.parse_status(StatusInput::Pty(text))
    }

    #[test]
    fn parses_real_screens() {
        // ANSI-stripped frames from agy 1.5.24.
        let trust = "Do you trust the contents of this project?\r\n\n> Yes, I trust this folder\r\n  No, exit\r\n\n  ↑/↓ Navigate · enter Confirm";
        assert_eq!(p(trust), Some(AgentStatus::Waiting));
        // Answered: the banner redrawn after the menu wins over the old menu text.
        let answered = format!("{trust}\r\n▄▀▀▄        Antigravity CLI 1.5.24\n ▀▀▀▀▀▀  kd\r\n────\r\n\r\n────");
        assert_eq!(p(&answered), Some(AgentStatus::Idle));
        let working = "\r⣻  Editing files...\r\n\n\n\n👤 kd  │  ag.16YE  │  🌿 main\r\n🪙 Tokens 20k  │  🧠 28k/1M [░░░░░░░░░░] 3%";
        assert_eq!(p(working), Some(AgentStatus::Running));
        let done = "⣷  Edit\r\n👤 kd │ 🌿 main\x07]9;Antigravity CLI is ready for input\x07\n────\r\n>\r\n────\r\n👤 kd";
        assert_eq!(p(done), Some(AgentStatus::Idle));
        // At start the input box appears after sign-in.
        let start = " Welcome to the Antigravity CLI. You are currently not signed in.\r\n\n ⣷  Signing in...";
        assert_eq!(p(start), Some(AgentStatus::Running));
        let start = format!("{start}\n Antigravity CLI 1.5.24\r\n────────\r\n>\r\n────────");
        assert_eq!(p(&start), Some(AgentStatus::Idle));
        // The status line alone redraws while idle and keeps the last status.
        assert_eq!(p("👤 kd  │  🌿 main\r\n⚡ 5h Quota [░░░░] 0%"), None);
    }

    #[test]
    fn later_marker_wins() {
        let m = [("go", AgentStatus::Running), ("stop", AgentStatus::Idle)];
        assert_eq!(last_status("go .. s t o p", &m, false), Some(AgentStatus::Idle));
        assert_eq!(last_status("stop go", &m, false), Some(AgentStatus::Running));
        assert_eq!(last_status("stop ⣾ x", &m, true), Some(AgentStatus::Running));
        assert_eq!(last_status("stop ⣾ x", &m, false), Some(AgentStatus::Idle));
        assert_eq!(last_status("none", &m, true), None);
    }

    #[test]
    fn resume_continues_the_worktree_conversation() {
        let launch = Launch { worktree: Path::new("/wt"), agent_id: "a1", lekk: None };
        let caps = Agy.capabilities();
        assert!(caps.resume && caps.resume_latest && !caps.hooks_cover_status);
        let cmd = Agy.resume(&launch, "latest").unwrap();
        assert_eq!(cmd.get_program(), "agy");
        assert_eq!(cmd.get_args().collect::<Vec<_>>(), ["--continue"]);
        assert_eq!(cmd.get_current_dir(), Some(Path::new("/wt")));
    }
}
