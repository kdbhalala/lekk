//! SQLite store. Schema version lives in `PRAGMA user_version`.

mod tasks;
pub use tasks::{Task, TaskMessage};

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
    );",
    "ALTER TABLE agents ADD COLUMN session_id TEXT;",
    "ALTER TABLE agents ADD COLUMN transcript_path TEXT;",
    "ALTER TABLE agents ADD COLUMN title TEXT NOT NULL DEFAULT '';",
    "ALTER TABLE agents ADD COLUMN parent TEXT;",
    "CREATE TABLE layouts (agent_id TEXT PRIMARY KEY, layout TEXT NOT NULL);",
    "ALTER TABLE agents ADD COLUMN terminal_number INTEGER;
    WITH numbered AS (
        SELECT rowid, ROW_NUMBER() OVER (PARTITION BY worktree_path ORDER BY rowid) AS number
        FROM agents WHERE parent IS NULL AND kind IN ('cmd', 'shell')
    )
    UPDATE agents SET terminal_number = (SELECT number FROM numbered WHERE numbered.rowid = agents.rowid)
    WHERE parent IS NULL AND kind IN ('cmd', 'shell');
    UPDATE agents SET title = '' WHERE terminal_number IS NOT NULL AND kind = 'shell'
        AND title IN ('sh', 'bash', 'zsh', 'fish', 'dash', 'ksh', 'csh', 'tcsh');",
    "ALTER TABLE agents ADD COLUMN terminal_title TEXT NOT NULL DEFAULT '';",
    "CREATE TABLE project_setup (repo TEXT PRIMARY KEY, command TEXT NOT NULL);",
    "ALTER TABLE agents ADD COLUMN terminal_cwd TEXT;",
    "CREATE TABLE tasks (
        id TEXT PRIMARY KEY, coordinator TEXT NOT NULL, worker TEXT NOT NULL,
        body TEXT NOT NULL, status TEXT NOT NULL, result TEXT
    );
    CREATE TABLE task_messages (
        id INTEGER PRIMARY KEY, task_id TEXT REFERENCES tasks(id),
        sender TEXT NOT NULL, recipient TEXT NOT NULL, kind TEXT NOT NULL,
        body TEXT NOT NULL, reply_to INTEGER REFERENCES task_messages(id),
        delivered INTEGER NOT NULL DEFAULT 0
    );
    CREATE UNIQUE INDEX task_one_reply ON task_messages(reply_to);
    CREATE INDEX task_inbox ON task_messages(recipient, delivered, id);",
    "ALTER TABLE tasks ADD COLUMN worker_label TEXT;
    ALTER TABLE task_messages ADD COLUMN remote_id INTEGER;
    CREATE UNIQUE INDEX task_remote ON task_messages(task_id, remote_id);",
    "ALTER TABLE agents ADD COLUMN resume TEXT;",
    "CREATE TABLE trust_grants (
        agent TEXT PRIMARY KEY, file BLOB NOT NULL, folder TEXT NOT NULL, codex INTEGER NOT NULL, run TEXT
    );",

];

pub struct TrustGrant {
    pub agent: String,
    pub file: Vec<u8>,
    pub folder: String,
    pub codex: bool,
    pub run: Option<String>,
}

pub struct Store {
    conn: Connection,
}

impl Store {
    pub fn save_trust_grant(&self, agent: &str, file: &[u8], folder: &str, codex: bool) -> Result<()> {
        self.conn.execute("INSERT INTO trust_grants (agent, file, folder, codex) VALUES (?1, ?2, ?3, ?4)",
            params![agent, file, folder, codex])?;
        Ok(())
    }

    pub fn set_trust_run(&self, agent: &str, run: &str) -> Result<()> {
        self.conn.execute("UPDATE trust_grants SET run = ?2 WHERE agent = ?1 AND run IS NULL",
            params![agent, run])?;
        Ok(())
    }

    pub fn trust_grants(&self) -> Result<Vec<TrustGrant>> {
        let mut stmt = self.conn.prepare("SELECT agent, file, folder, codex, run FROM trust_grants")?;
        let rows = stmt.query_map([], |r| Ok(TrustGrant {
            agent: r.get(0)?, file: r.get(1)?, folder: r.get(2)?, codex: r.get(3)?, run: r.get(4)?,
        }))?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    pub fn delete_trust_grant(&self, agent: &str) -> Result<()> {
        self.conn.execute("DELETE FROM trust_grants WHERE agent = ?1", [agent])?;
        Ok(())
    }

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

    pub fn project_setup(&self, repo: &Path) -> Result<Option<String>> {
        Ok(self.conn.query_row("SELECT command FROM project_setup WHERE repo = ?1",
            [repo.to_string_lossy()], |row| row.get(0)).optional()?)
    }

    pub fn set_project_setup(&self, repo: &Path, command: &str) -> Result<()> {
        self.conn.execute(
            "INSERT OR REPLACE INTO project_setup (repo, command) VALUES (?1, ?2)",
            params![repo.to_string_lossy(), command],
        )?;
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

    pub fn remove_workspace(&self, path: &Path) -> Result<()> {
        self.conn.execute("DELETE FROM workspaces WHERE worktree_path = ?1", [path.to_string_lossy()])?;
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

    /// Insert or update an agent. The title is not changed on update; use `set_title`.
    pub fn save_agent(&self, agent: &Agent) -> Result<()> {
        self.conn.execute(
            "INSERT INTO agents (id, kind, status, worktree_path, session_id, parent, title, terminal_number)
            VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7,
                CASE WHEN ?6 IS NULL AND ?2 IN ('cmd', 'shell') THEN
                    (SELECT COALESCE(MAX(terminal_number), 0) + 1 FROM agents WHERE worktree_path = ?4)
                END) ON CONFLICT(id) DO UPDATE SET kind=excluded.kind,status=excluded.status,worktree_path=excluded.worktree_path,session_id=excluded.session_id,parent=excluded.parent,title=agents.title,
                terminal_number=CASE WHEN agents.worktree_path = excluded.worktree_path
                    AND excluded.terminal_number IS NOT NULL
                    THEN COALESCE(agents.terminal_number, excluded.terminal_number)
                    ELSE excluded.terminal_number END",
            params![
                agent.id,
                agent.kind,
                agent.status.as_str(),
                agent.worktree.to_string_lossy(),
                agent.session_id,
                agent.parent,
                agent.title
            ],
        )?;
        Ok(())
    }

    pub fn terminal_cwd(&self, id: &str) -> Result<Option<PathBuf>> {
        let cwd: Option<String> = self.conn.query_row(
            "SELECT terminal_cwd FROM agents WHERE id = ?1", [id], |r| r.get(0),
        ).optional()?.flatten();
        Ok(cwd.map(PathBuf::from))
    }

    /// A terminal's program resume record (JSON), from OSC 7577.
    pub fn terminal_resume(&self, id: &str) -> Result<Option<String>> {
        Ok(self.conn.query_row("SELECT resume FROM agents WHERE id = ?1", [id], |r| r.get(0)).optional()?.flatten())
    }

    /// Save or clear a terminal's resume record.
    pub fn set_terminal_resume(&self, id: &str, record: Option<&str>) -> Result<()> {
        self.conn.execute("UPDATE agents SET resume = ?2 WHERE id = ?1", params![id, record])?;
        Ok(())
    }

    pub fn set_terminal_cwd(&self, id: &str, cwd: &Path) -> Result<()> {
        if let Some(cwd) = cwd.to_str() {
            self.conn.execute("UPDATE agents SET terminal_cwd = ?2 WHERE id = ?1", params![id, cwd])?;
        }
        Ok(())
    }

    pub fn terminal_names(&self, id: &str) -> Result<Option<(i64, String)>> {
        Ok(self.conn.query_row(
            "SELECT terminal_number, terminal_title FROM agents WHERE id = ?1 AND terminal_number IS NOT NULL",
            [id],
            |r| Ok((r.get(0)?, r.get(1)?)),
        ).optional()?)
    }

    /// Save a changed PTY title, including an empty title that clears it.
    pub fn set_terminal_title(&self, id: &str, title: &str) -> Result<bool> {
        Ok(self.conn.execute(
            "UPDATE agents SET terminal_title = ?2
            WHERE id = ?1 AND terminal_number IS NOT NULL AND terminal_title != ?2",
            params![id, title],
        )? > 0)
    }

    /// Set the title of agent `id` if it has none. Returns `false` when it already has one or the agent is unknown.
    pub fn set_title(&self, id: &str, title: &str) -> Result<bool> {
        let rows = self.conn.execute(
            "UPDATE agents SET title = ?2 WHERE id = ?1 AND title = '' AND kind != 'shell'",
            params![id, title],
        )?;
        Ok(rows > 0)
    }

    /// Replace the title of agent `id`. Returns `false` when the agent is unknown.
    pub fn rename(&self, id: &str, title: &str) -> Result<bool> {
        let rows = self.conn.execute("UPDATE agents SET title = ?2 WHERE id = ?1", params![id, title])?;
        Ok(rows > 0)
    }

    /// Forget agent `id`, its shells and its layout. Its workspace row stays.
    pub fn remove_agent(&mut self, id: &str) -> Result<()> {
        let tx = self.conn.transaction()?;
        tx.execute("DELETE FROM agents WHERE id = ?1 OR parent = ?1", [id])?;
        tx.execute("DELETE FROM layouts WHERE agent_id = ?1", [id])?;
        tx.commit()?;
        Ok(())
    }

    /// Save the UI pane layout of agent `id`. The UI owns the JSON format.
    pub fn save_layout(&self, id: &str, layout: &str) -> Result<()> {
        self.conn.execute(
            "INSERT OR REPLACE INTO layouts (agent_id, layout) VALUES (?1, ?2)",
            params![id, layout],
        )?;
        Ok(())
    }

    pub fn layout(&self, id: &str) -> Result<Option<String>> {
        Ok(self
            .conn
            .query_row("SELECT layout FROM layouts WHERE agent_id = ?1", [id], |r| r.get(0))
            .optional()?)
    }

    /// The workspace whose worktree is `worktree`, if one is saved.
    pub fn workspace_for(&self, worktree: &Path) -> Result<Option<Workspace>> {
        Ok(self
            .conn
            .query_row(
                "SELECT repo_path, worktree_path, branch FROM workspaces WHERE worktree_path = ?1",
                [worktree.to_string_lossy()],
                |r| {
                    Ok(Workspace {
                        repo_path: PathBuf::from(r.get::<_, String>(0)?),
                        worktree_path: PathBuf::from(r.get::<_, String>(1)?),
                        branch: r.get(2)?,
                    })
                },
            )
            .optional()?)
    }

    /// Store the session id for agent `id`. Does nothing when the agent is unknown.
    pub fn set_session_id(&self, id: &str, session_id: &str) -> Result<()> {
        self.conn.execute(
            "UPDATE agents SET session_id = ?2 WHERE id = ?1",
            params![id, session_id],
        )?;
        Ok(())
    }

    pub fn set_transcript_path(&self, id: &str, path: Option<&str>) -> Result<()> {
        self.conn.execute(
            "UPDATE agents SET transcript_path=?2 WHERE id=?1",
            params![id, path],
        )?;
        Ok(())
    }

    pub fn transcript_path(&self, id: &str) -> Result<Option<String>> {
        Ok(self.conn.query_row(
            "SELECT transcript_path FROM agents WHERE id=?1",
            [id],
            |r| r.get(0),
        )?)
    }

    /// All agents, the most recently added first.
    pub fn agents_newest_first(&self) -> Result<Vec<Agent>> {
        let mut stmt = self.conn.prepare(
            "SELECT id, kind, status, worktree_path, session_id, title, parent FROM agents ORDER BY rowid DESC",
        )?;
        let rows = stmt.query_map([], agent_row)?;
        rows.map(|r| to_agent(r?)).collect()
    }

    /// Forget the workspace, its agent, and that agent's shells in one transaction.
    pub fn remove_workspace_agent(&mut self, id: &str, path: &Path) -> Result<()> {
        let tx = self.conn.transaction()?;
        tx.execute("DELETE FROM agents WHERE id = ?1 OR parent = ?1", [id])?;
        tx.execute("DELETE FROM layouts WHERE agent_id = ?1", [id])?;
        tx.execute("DELETE FROM workspaces WHERE worktree_path = ?1", [path.to_string_lossy()])?;
        tx.commit()?;
        Ok(())
    }

    pub fn load_agent(&self, id: &str) -> Result<Option<Agent>> {
        self.conn
            .query_row(
                "SELECT id, kind, status, worktree_path, session_id, title, parent FROM agents WHERE id = ?1",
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
            .prepare("SELECT id, kind, status, worktree_path, session_id, title, parent FROM agents ORDER BY id")?;
        let rows = stmt.query_map([], agent_row)?;
        rows.map(|r| to_agent(r?)).collect()
    }
}

type AgentRow = (String, String, String, String, Option<String>, String, Option<String>);

fn agent_row(r: &rusqlite::Row<'_>) -> rusqlite::Result<AgentRow> {
    Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?, r.get(6)?))
}

fn to_agent((id, kind, status, worktree, session_id, title, parent): AgentRow) -> Result<Agent> {
    Ok(Agent {
        id,
        kind,
        status: AgentStatus::parse(&status)
            .ok_or_else(|| Error::Corrupt(format!("unknown agent status {status:?}")))?,
        worktree: PathBuf::from(worktree),
        session_id,
        title,
        parent,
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
    fn terminal_numbers_are_assigned_per_worktree_and_survive_updates() {
        let conn = Connection::open_in_memory().unwrap();
        for sql in &MIGRATIONS[..6] {
            conn.execute_batch(sql).unwrap();
        }
        conn.execute_batch("PRAGMA user_version = 6;
            INSERT INTO agents (id, kind, status, worktree_path, parent, title) VALUES
                ('z', 'shell', 'done', '/one', NULL, 'sh'),
                ('child', 'shell', 'done', '/one', 'z', 'sh'),
                ('a', 'shell', 'done', '/one', NULL, 'Logs'),
                ('b', 'shell', 'done', '/two', NULL, 'sh');").unwrap();
        let store = Store::from_conn(conn).unwrap();
        assert_eq!(store.terminal_names("z").unwrap(), Some((1, String::new())));
        assert_eq!(store.terminal_names("a").unwrap(), Some((2, String::new())));
        assert_eq!(store.terminal_names("b").unwrap(), Some((1, String::new())));
        assert_eq!(store.terminal_names("child").unwrap(), None);
        let first = store.load_agent("z").unwrap().unwrap();
        assert!(first.title.is_empty());
        assert_eq!(store.load_agent("a").unwrap().unwrap().title, "Logs");
        store.save_agent(&Agent { id: "new".into(), ..first.clone() }).unwrap();
        store.save_agent(&first).unwrap();
        assert_eq!(store.terminal_names("new").unwrap(), Some((3, String::new())));
        assert_eq!(store.terminal_names("z").unwrap(), Some((1, String::new())));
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
    fn parent_migration_keeps_existing_agents() {
        let conn = Connection::open_in_memory().unwrap();
        for sql in &MIGRATIONS[..4] {
            conn.execute_batch(sql).unwrap();
        }
        conn.execute_batch(
            "PRAGMA user_version = 4;
             INSERT INTO agents (id, kind, status, worktree_path, title)
             VALUES ('old', 'claude', 'done', '/wt', 'Original title');",
        ).unwrap();
        let store = Store::from_conn(conn).unwrap();
        let old = store.load_agent("old").unwrap().unwrap();
        assert_eq!(old.parent, None);
        assert_eq!(old.title, "Original title");
    }

    #[test]
    fn agent_round_trip() {
        let store = Store::open_in_memory().unwrap();
        let agent = Agent {
            id: "a1".into(),
            kind: "claude".into(),
            parent: Some("parent".into()),
            status: AgentStatus::Running,
            worktree: PathBuf::from("/tmp/wt/a1"),
            session_id: None,
            title: String::new(),
        };
        store.save_agent(&agent).unwrap();
        assert_eq!(store.load_agent("a1").unwrap(), Some(agent.clone()));

        let updated = Agent {
            status: AgentStatus::Done,
            ..agent
        };
        store.save_agent(&updated).unwrap();
        assert_eq!(store.load_agent("a1").unwrap(), Some(updated.clone()));
        assert_eq!(store.load_agent("missing").unwrap(), None);

        store.set_session_id("a1", "sess-1").unwrap();
        let with_session = Agent {
            session_id: Some("sess-1".into()),
            ..updated
        };
        assert_eq!(store.load_agent("a1").unwrap(), Some(with_session.clone()));

        // The first title sticks. A later save keeps it.
        assert!(store.set_title("a1", "first").unwrap());
        assert!(!store.set_title("a1", "second").unwrap());
        store.save_agent(&with_session).unwrap();
        let titled = Agent {
            title: "first".into(),
            ..with_session
        };
        assert_eq!(store.load_agent("a1").unwrap(), Some(titled));
    }

    #[test]
    fn layout_round_trips_and_goes_with_its_agent() {
        let mut store = Store::open_in_memory().unwrap();
        assert_eq!(store.layout("a").unwrap(), None);
        store.save_layout("a", "{}").unwrap();
        store.save_layout("a", "{\"zoom\":true}").unwrap();
        assert_eq!(store.layout("a").unwrap().as_deref(), Some("{\"zoom\":true}"));
        store.remove_workspace_agent("a", Path::new("/wt")).unwrap();
        assert_eq!(store.layout("a").unwrap(), None);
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
