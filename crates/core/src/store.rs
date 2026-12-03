//! SQLite store. Schema version lives in `PRAGMA user_version`.

use std::path::{Path, PathBuf};

use rusqlite::{params, Connection, OptionalExtension};

use crate::error::{Error, Result};
use crate::model::{Agent, AgentStatus, Workspace};

/// Append-only. Each entry moves the schema from version i to i+1.
const MIGRATIONS: &[&str] = &["CREATE TABLE workspaces (
        worktree_path TEXT PRIMARY KEY,
        repo_path     TEXT NOT NULL,
        branch        TEXT NOT NULL
    );
    CREATE TABLE agents (
        id            TEXT PRIMARY KEY,
        kind          TEXT NOT NULL,
        status        TEXT NOT NULL,
        worktree_path TEXT NOT NULL
    );"];

pub struct Store {
    conn: Connection,
}

impl Store {
    pub fn open(path: &Path) -> Result<Self> {
        Self::from_conn(Connection::open(path)?)
    }

    pub fn open_in_memory() -> Result<Self> {
        Self::from_conn(Connection::open_in_memory()?)
    }

    fn from_conn(conn: Connection) -> Result<Self> {
        let store = Store { conn };
        store.migrate()?;
        Ok(store)
    }

    fn migrate(&self) -> Result<()> {
        let current: i64 = self
            .conn
            .query_row("PRAGMA user_version", [], |r| r.get(0))?;
        let from = usize::try_from(current)
            .map_err(|_| Error::Corrupt(format!("user_version {current}")))?;
        for (i, sql) in MIGRATIONS.iter().enumerate().skip(from) {
            self.conn.execute_batch(&format!(
                "BEGIN; {sql} PRAGMA user_version = {}; COMMIT;",
                i + 1
            ))?;
        }
        Ok(())
    }

    pub fn save_workspace(&self, ws: &Workspace) -> Result<()> {
        self.conn.execute(
            "INSERT OR REPLACE INTO workspaces (worktree_path, repo_path, branch) VALUES (?1, ?2, ?3)",
            params![
                ws.worktree_path.to_string_lossy(),
                ws.repo_path.to_string_lossy(),
                ws.branch
            ],
        )?;
        Ok(())
    }

    pub fn list_workspaces(&self) -> Result<Vec<Workspace>> {
        let mut stmt = self.conn.prepare(
            "SELECT repo_path, worktree_path, branch FROM workspaces ORDER BY worktree_path",
        )?;
        let rows = stmt.query_map([], |r| {
            Ok(Workspace {
                repo_path: PathBuf::from(r.get::<_, String>(0)?),
                worktree_path: PathBuf::from(r.get::<_, String>(1)?),
                branch: r.get(2)?,
            })
        })?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    pub fn save_agent(&self, agent: &Agent) -> Result<()> {
        self.conn.execute(
            "INSERT OR REPLACE INTO agents (id, kind, status, worktree_path) VALUES (?1, ?2, ?3, ?4)",
            params![
                agent.id,
                agent.kind,
                agent.status.as_str(),
                agent.worktree.to_string_lossy()
            ],
        )?;
        Ok(())
    }

    pub fn load_agent(&self, id: &str) -> Result<Option<Agent>> {
        self.conn
            .query_row(
                "SELECT id, kind, status, worktree_path FROM agents WHERE id = ?1",
                params![id],
                agent_row,
            )
            .optional()?
            .map(to_agent)
            .transpose()
    }

    /// All agents, ordered by id.
    pub fn list_agents(&self) -> Result<Vec<Agent>> {
        let mut stmt = self
            .conn
            .prepare("SELECT id, kind, status, worktree_path FROM agents ORDER BY id")?;
        let rows = stmt.query_map([], agent_row)?;
        rows.map(|r| to_agent(r?)).collect()
    }
}

type AgentRow = (String, String, String, String);

fn agent_row(r: &rusqlite::Row<'_>) -> rusqlite::Result<AgentRow> {
    Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?))
}

fn to_agent((id, kind, status, worktree): AgentRow) -> Result<Agent> {
    Ok(Agent {
        id,
        kind,
        status: AgentStatus::parse(&status)
            .ok_or_else(|| Error::Corrupt(format!("unknown agent status {status:?}")))?,
        worktree: PathBuf::from(worktree),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn version(store: &Store) -> i64 {
        store
            .conn
            .query_row("PRAGMA user_version", [], |r| r.get(0))
            .unwrap()
    }

    #[test]
    fn migration_runs_on_empty_db_and_is_idempotent() {
        let store = Store::open_in_memory().unwrap();
        assert_eq!(version(&store), MIGRATIONS.len() as i64);
        store.migrate().unwrap();
        assert_eq!(version(&store), MIGRATIONS.len() as i64);
        // Tables exist after migration.
        store.list_workspaces().unwrap();
        store.load_agent("none").unwrap();
    }

    #[test]
    fn agent_round_trip() {
        let store = Store::open_in_memory().unwrap();
        let agent = Agent {
            id: "a1".into(),
            kind: "claude".into(),
            status: AgentStatus::Running,
            worktree: PathBuf::from("/tmp/wt/a1"),
        };
        store.save_agent(&agent).unwrap();
        assert_eq!(store.load_agent("a1").unwrap(), Some(agent.clone()));

        let updated = Agent {
            status: AgentStatus::Done,
            ..agent
        };
        store.save_agent(&updated).unwrap();
        assert_eq!(store.load_agent("a1").unwrap(), Some(updated));
        assert_eq!(store.load_agent("missing").unwrap(), None);
    }

    #[test]
    fn workspace_round_trip() {
        let store = Store::open_in_memory().unwrap();
        let ws = Workspace {
            repo_path: PathBuf::from("/repo"),
            worktree_path: PathBuf::from("/repo-wt"),
            branch: "feat".into(),
        };
        store.save_workspace(&ws).unwrap();
        assert_eq!(store.list_workspaces().unwrap(), vec![ws]);
    }
}
