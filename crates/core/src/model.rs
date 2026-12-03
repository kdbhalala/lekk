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
}

impl AgentStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            AgentStatus::Idle => "idle",
            AgentStatus::Running => "running",
            AgentStatus::Done => "done",
            AgentStatus::Failed => "failed",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        Some(match s {
            "idle" => AgentStatus::Idle,
            "running" => AgentStatus::Running,
            "done" => AgentStatus::Done,
            "failed" => AgentStatus::Failed,
            _ => return None,
        })
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Agent {
    pub id: String,
    pub kind: String,
    pub status: AgentStatus,
    pub worktree: PathBuf,
}

/// Push events. Each carries the agent id it concerns.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Event {
    PaneIdle { agent_id: String },
    AgentDone { agent_id: String },
    DiffReady { agent_id: String },
    Error { agent_id: String, message: String },
}
