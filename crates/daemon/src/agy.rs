//! Antigravity CLI (`agy`) adapter. Status comes from PTY text.

use std::fs::File;
use std::io::{BufRead, BufReader};
use std::path::Path;
use std::process::Command;

use lekk_core::{AgentAdapter, AgentStatus, Capabilities, Launch, StatusInput};

pub struct Agy;

/// The launch-specific log ties a new conversation to this pane, even in a shared worktree.
/// A line over 16 MiB is skipped.
pub(crate) fn session_id(log: &Path) -> Option<String> {
    let mut reader = BufReader::new(File::open(log).ok()?);
    let mut line = Vec::new();
    loop {
        match crate::chat::read_line(&mut reader, &mut line) {
            Ok(false) => return None,
            Ok(true) => {
                if let Some(id) = parse_session_id(String::from_utf8_lossy(&line).trim_end()) {
                    return Some(id.to_owned());
                }
            }
            Err(e) if e.kind() == std::io::ErrorKind::InvalidData => {
                reader.skip_until(b'\n').ok()?;
            }
            Err(_) => return None,
        }
    }
}

fn parse_session_id(line: &str) -> Option<&str> {
    let (source, message) = line.split_once("] ")?;
    let (file, _) = source.split_whitespace().last()?.split_once(':')?;
    if file != "server.go" {
        return None;
    }
    let (id, _) = message.strip_prefix("Created conversation ")?.split_once(" (backend=")?;
    let mut parts = id.split('-');
    let valid = [8, 4, 4, 4, 12].into_iter().all(|len| {
        parts.next().is_some_and(|part| {
            part.len() == len && part.bytes().all(|b| b.is_ascii_hexdigit())
        })
    });
    (valid && parts.next().is_none()).then_some(id)
}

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
        Capabilities { resume: true, hooks_cover_status: false }
    }

    fn spawn(&self, launch: &Launch<'_>) -> Command {
        let mut cmd = Command::new("agy");
        cmd.current_dir(launch.worktree).env("LEKK_AGENT_ID", launch.agent_id);
        cmd
    }

    fn resume(&self, launch: &Launch<'_>, session_id: &str) -> Option<Command> {
        let mut cmd = self.spawn(launch);
        cmd.args(["--conversation", session_id]);
        Some(cmd)
    }

    fn send_prompt(&self, prompt: &str) -> Vec<u8> {
        format!("\x1b[200~{prompt}\x1b[201~\r").into_bytes()
    }

    fn interrupt_key(&self) -> &'static [u8] {
        b"\x1b"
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
    fn resumes_the_recorded_conversation() {
        let launch = Launch { worktree: Path::new("/wt"), agent_id: "a1", lekk: None };
        let caps = Agy.capabilities();
        assert!(caps.resume && !caps.hooks_cover_status);
        let id = "cf23e818-1553-4944-8933-d36e6071433e";
        let cmd = Agy.resume(&launch, id).unwrap();
        assert_eq!(cmd.get_program(), "agy");
        assert_eq!(cmd.get_args().collect::<Vec<_>>(), ["--conversation", id]);
        assert_eq!(cmd.get_current_dir(), Some(Path::new("/wt")));
    }

    #[test]
    fn reads_the_created_conversation_from_the_launch_log() {
        let dir = tempfile::tempdir().unwrap();
        let log = dir.path().join("agy.log");
        let id = "cf23e818-1553-4944-8933-d36e6071433e";
        assert_eq!(session_id(&log), None);
        std::fs::write(&log, format!(
            "I1204 15:32:01.655389 4777 other.go:1270] Created conversation 2798b270-6618-42e2-a37d-64e0a487b76a (backend=UNSPECIFIED)\n\
             I1204 15:32:01.655389 4777 server.go:1270] Created conversation truncated (backend=\n\
             I1204 15:32:01.655389 4777 server.go:1270] Created conversation {id} (backend=BACKEND_TYPE_UNSPECIFIED)\n"
        )).unwrap();
        assert_eq!(session_id(&log).as_deref(), Some(id));
    }

    #[test]
    fn a_log_line_over_the_limit_is_skipped() {
        let dir = tempfile::tempdir().unwrap();
        let log = dir.path().join("agy.log");
        let id = "cf23e818-1553-4944-8933-d36e6071433e";
        let mut text = vec![b'x'; crate::chat::LINE_LIMIT as usize + 10];
        text.extend(format!("\nI1204 15:32:01.655389 4777 server.go:1270] Created conversation {id} (backend=X)\n").bytes());
        std::fs::write(&log, text).unwrap();
        assert_eq!(session_id(&log).as_deref(), Some(id));
    }
}
