//! Headless domain core: models, agent adapter trait, git worktrees, SQLite store.

pub mod adapter;
pub mod error;
pub mod git;
pub mod model;
pub mod store;

pub use adapter::{AgentAdapter, Capabilities, Launch, StatusInput};
pub use error::{Error, Result};
pub use model::{Agent, AgentStatus, Event, Workspace};
pub use store::{Store, Task, TaskMessage};
