use std::path::PathBuf;

/// A git worktree that agents run in.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Workspace {
    pub repo_path: PathBuf,
    pub worktree_path: PathBuf,
    pub branch: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AgentStatus {
    Idle,
    Running,
    Done,
    Failed,
    /// Process killed on purpose; the worktree and session id are kept for `resume`.
    Hibernated,
    /// Claude asked for permission or input and waits for the user.
    Waiting,
}

impl AgentStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            AgentStatus::Idle => "idle",
            AgentStatus::Running => "running",
            AgentStatus::Done => "done",
            AgentStatus::Failed => "failed",
            AgentStatus::Hibernated => "hibernated",
            AgentStatus::Waiting => "waiting",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        Some(match s {
            "idle" => AgentStatus::Idle,
            "running" => AgentStatus::Running,
            "done" => AgentStatus::Done,
            "failed" => AgentStatus::Failed,
            "hibernated" => AgentStatus::Hibernated,
            "waiting" => AgentStatus::Waiting,
            _ => return None,
        })
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Agent {
    pub id: String,
    pub kind: String,
    pub parent: Option<String>,
    pub status: AgentStatus,
    pub worktree: PathBuf,
    /// Claude Code session id, from the first hook that carries one. Needed to resume.
    pub session_id: Option<String>,
    /// First line of the first prompt, cut to 60 chars. Empty until a prompt arrives.
    pub title: String,
}

impl Agent {
    pub fn is_standalone_terminal(&self) -> bool {
        self.parent.is_none() && matches!(self.kind.as_str(), "cmd" | "shell")
    }
}

/// Longest agent title, in chars, including the trailing "…".
pub const TITLE_CHARS: usize = 60;

/// Title for a prompt: its first line, trimmed, cut to `TITLE_CHARS` with "…". `None` when the line is blank.
pub fn title_from_prompt(prompt: &str) -> Option<String> {
    let line = prompt.lines().next()?.trim();
    if line.chars().count() <= TITLE_CHARS {
        return (!line.is_empty()).then(|| line.to_string());
    }
    let cut: String = line.chars().take(TITLE_CHARS - 1).collect();
    Some(format!("{cut}…"))
}

/// Push events. Each carries the agent id it concerns.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Event {
    PaneIdle { agent_id: String },
    AgentDone { agent_id: String },
    DiffReady { agent_id: String },
    Error { agent_id: String, message: String },
    AgentHibernated { agent_id: String },
    AgentResumed { agent_id: String },
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn title_takes_first_line_and_cuts_to_60_chars() {
        assert_eq!(title_from_prompt("  fix login \nsecond line"), Some("fix login".into()));
        assert_eq!(title_from_prompt("\n  \n"), None);
        assert_eq!(title_from_prompt(""), None);
        let exact = "a".repeat(60);
        assert_eq!(title_from_prompt(&exact), Some(exact.clone()));
        let long = "é".repeat(61);
        let cut = title_from_prompt(&long).unwrap();
        assert_eq!(cut.chars().count(), 60);
        assert!(cut.ends_with('…'));
        assert_eq!(cut, format!("{}…", "é".repeat(59)));
    }

    #[test]
    fn waiting_round_trips_through_text() {
        assert_eq!(AgentStatus::parse("waiting"), Some(AgentStatus::Waiting));
        assert_eq!(AgentStatus::Waiting.as_str(), "waiting");
    }
}
