//! Claude Code adapter.

use std::path::Path;
use std::process::Command;

use lekk_core::{AgentAdapter, AgentStatus, Capabilities, StatusInput};

pub struct Claude;

impl AgentAdapter for Claude {
    fn capabilities(&self) -> Capabilities {
        Capabilities { resume: true }
    }

    fn spawn(&self, worktree: &Path) -> Command {
        let mut cmd = Command::new("claude");
        cmd.current_dir(worktree);
        cmd
    }

    fn resume(&self, worktree: &Path, session_id: &str) -> Option<Command> {
        let mut cmd = self.spawn(worktree);
        cmd.arg("--resume").arg(session_id);
        Some(cmd)
    }

    fn send_prompt(&self, prompt: &str) -> Vec<u8> {
        format!("{prompt}\r").into_bytes()
    }

    /// Structured input is a Claude Code hook payload (JSON on the hook's stdin).
    fn parse_status(&self, input: StatusInput<'_>) -> Option<AgentStatus> {
        match input {
            StatusInput::Structured(json) => {
                let v: serde_json::Value = serde_json::from_str(json).ok()?;
                match v.get("hook_event_name")?.as_str()? {
                    "Stop" | "Notification" => Some(AgentStatus::Idle),
                    "UserPromptSubmit" | "PreToolUse" | "PostToolUse" => Some(AgentStatus::Running),
                    "SessionEnd" => Some(AgentStatus::Done),
                    _ => None,
                }
            }
            // ponytail: no PTY text parsing; hooks cover Claude. Add if a hookless agent needs it.
            StatusInput::Pty(_) => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_hook_payloads() {
        let s = |j| Claude.parse_status(StatusInput::Structured(j));
        assert_eq!(s(r#"{"hook_event_name":"Stop"}"#), Some(AgentStatus::Idle));
        assert_eq!(s(r#"{"hook_event_name":"PreToolUse"}"#), Some(AgentStatus::Running));
        assert_eq!(s(r#"{"hook_event_name":"Other"}"#), None);
        assert_eq!(s("not json"), None);
        assert_eq!(Claude.parse_status(StatusInput::Pty("> ")), None);
    }

    #[test]
    fn resume_adds_flag() {
        assert!(Claude.capabilities().resume);
        let cmd = Claude.resume(Path::new("/wt"), "abc").unwrap();
        let args: Vec<_> = cmd.get_args().collect();
        assert_eq!(args, ["--resume", "abc"]);
        assert_eq!(cmd.get_current_dir(), Some(Path::new("/wt")));
    }
}
