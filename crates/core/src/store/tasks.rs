use super::*;
use rusqlite::Row;

#[derive(Debug)]
pub struct Task {
    pub id: String,
    pub coordinator: String,
    pub worker: String,
    pub body: String,
    pub status: String,
    pub result: Option<String>,
    pub worker_name: Option<String>,
    /// Text of the newest message of the task.
    pub last: Option<String>,
}

#[derive(Debug)]
pub struct TaskMessage {
    pub id: i64,
    pub task_id: Option<String>,
    pub sender: String,
    pub recipient: String,
    pub kind: String,
    pub body: String,
    pub reply_to: Option<i64>,
    pub delivered: bool,
}

fn message(row: &Row<'_>) -> rusqlite::Result<TaskMessage> {
    Ok(TaskMessage {
        id: row.get(0)?, task_id: row.get(1)?, sender: row.get(2)?,
        recipient: row.get(3)?, kind: row.get(4)?, body: row.get(5)?,
        reply_to: row.get(6)?, delivered: row.get(7)?,
    })
}

const MESSAGE_COLUMNS: &str = "id, task_id, sender, recipient, kind, body, reply_to, delivered";
const TASK_COLUMNS: &str = "t.id, t.coordinator, t.worker, t.body,
    CASE WHEN t.status = 'active' AND t.worker_label IS NULL
        AND (a.id IS NULL OR a.status IN ('done', 'failed')) THEN 'stopped'
    WHEN t.status = 'active' AND EXISTS (
        SELECT 1 FROM task_messages q WHERE q.task_id = t.id AND q.kind = 'question'
        AND NOT EXISTS (SELECT 1 FROM task_messages r WHERE r.reply_to = q.id)
    ) THEN 'waiting' ELSE t.status END,
    t.result, COALESCE(NULLIF(a.title, ''), t.worker_label),
    (SELECT m.body FROM task_messages m WHERE m.task_id = t.id ORDER BY m.id DESC LIMIT 1)";

fn task(row: &Row<'_>) -> rusqlite::Result<Task> {
    Ok(Task {
        id: row.get(0)?, coordinator: row.get(1)?, worker: row.get(2)?,
        body: row.get(3)?, status: row.get(4)?, result: row.get(5)?,
        worker_name: row.get(6)?, last: row.get(7)?,
    })
}

impl Store {
    pub fn start_task(&self, task: &Task, first_prompt: &str) -> Result<TaskMessage> {
        let tx = self.conn.unchecked_transaction()?;
        tx.execute("INSERT INTO tasks (id, coordinator, worker, body, status) VALUES (?1, ?2, ?3, ?4, 'active')",
            params![task.id, task.coordinator, task.worker, task.body])?;
        let id = insert_message(&tx, Some(&task.id), &task.coordinator, &task.worker, "task", first_prompt, None)?;
        let msg = tx.query_row(&format!("SELECT {MESSAGE_COLUMNS} FROM task_messages WHERE id = ?1"), [id], message)?;
        tx.commit()?;
        Ok(msg)
    }

    pub fn fail_task_start(&self, id: &str, error: &str) -> Result<()> {
        let tx = self.conn.unchecked_transaction()?;
        tx.execute("UPDATE tasks SET status = 'failed', result = ?2 WHERE id = ?1", params![id, error])?;
        tx.execute("DELETE FROM task_messages WHERE task_id = ?1 AND kind = 'task'", [id])?;
        tx.commit()?;
        Ok(())
    }

    pub fn finish_task(&self, task: &Task, result: &str) -> Result<Option<TaskMessage>> {
        let tx = self.conn.unchecked_transaction()?;
        if tx.execute("UPDATE tasks SET status = 'done', result = ?2 WHERE id = ?1 AND status = 'active'",
            params![task.id, result])? == 0 {
            return Ok(None);
        }
        let id = insert_message(&tx, Some(&task.id), &task.worker, &task.coordinator, "done", result, None)?;
        let msg = tx.query_row(&format!("SELECT {MESSAGE_COLUMNS} FROM task_messages WHERE id = ?1"), [id], message)?;
        tx.commit()?;
        Ok(Some(msg))
    }

    pub fn task(&self, id: &str) -> Result<Option<Task>> {
        Ok(self.conn.query_row(&format!("SELECT {TASK_COLUMNS} FROM tasks t
            LEFT JOIN agents a ON a.id = t.worker WHERE t.id = ?1"), [id], task).optional()?)
    }

    pub fn tasks(&self, actor: Option<&str>) -> Result<Vec<Task>> {
        let sql = format!("SELECT {TASK_COLUMNS} FROM tasks t LEFT JOIN agents a ON a.id = t.worker
            WHERE ?1 IS NULL OR t.coordinator = ?1 OR t.worker = ?1 ORDER BY t.rowid DESC LIMIT 50");
        let mut statement = self.conn.prepare(&sql)?;
        let rows = statement.query_map([actor], task)?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    pub fn add_task_message(&self, msg: &TaskMessage) -> Result<TaskMessage> {
        let id = insert_message(&self.conn, msg.task_id.as_deref(), &msg.sender, &msg.recipient,
            &msg.kind, &msg.body, msg.reply_to)?;
        Ok(self.task_message(id)?.expect("inserted message exists"))
    }

    pub fn task_message(&self, id: i64) -> Result<Option<TaskMessage>> {
        self.one_task_message("id = ?1", id)
    }

    pub fn task_answer(&self, question: i64) -> Result<Option<TaskMessage>> {
        self.one_task_message("reply_to = ?1", question)
    }

    fn one_task_message(&self, filter: &str, id: i64) -> Result<Option<TaskMessage>> {
        Ok(self.conn.query_row(&format!("SELECT {MESSAGE_COLUMNS} FROM task_messages WHERE {filter}"),
            [id], message).optional()?)
    }

    pub fn task_messages(&self, actor: &str) -> Result<Vec<TaskMessage>> {
        let mut statement = self.conn.prepare(&format!("SELECT {MESSAGE_COLUMNS} FROM task_messages
            WHERE sender = ?1 OR recipient = ?1 ORDER BY id DESC LIMIT 50"))?;
        let rows = statement.query_map([actor], message)?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    pub fn next_task_message(&self, recipient: &str) -> Result<Option<TaskMessage>> {
        Ok(self.conn.query_row(&format!("SELECT {MESSAGE_COLUMNS} FROM task_messages
            WHERE recipient = ?1 AND delivered = 0 ORDER BY id LIMIT 1"),
            [recipient], message).optional()?)
    }

    /// Close an active task whose worker on another machine stopped without a done report.
    pub fn stop_remote_task(&self, id: &str) -> Result<bool> {
        Ok(self.conn.execute("UPDATE tasks SET status = 'stopped' WHERE id = ?1 AND status = 'active'
            AND worker_label IS NOT NULL", [id])? > 0)
    }

    /// Name a worker that runs on another machine, such as "Fix login (Claude) on devbox".
    pub fn set_worker_label(&self, task: &str, label: &str) -> Result<()> {
        self.conn.execute("UPDATE tasks SET worker_label = ?2 WHERE id = ?1", params![task, label])?;
        Ok(())
    }

    /// The label of a worker on another machine.
    pub fn worker_label(&self, worker: &str) -> Result<Option<String>> {
        Ok(self.conn.query_row("SELECT worker_label FROM tasks WHERE worker = ?1 AND worker_label IS NOT NULL",
            [worker], |r| r.get(0)).optional()?)
    }

    /// Link local message `id` to its copy on the worker's machine.
    pub fn set_remote_id(&self, id: i64, remote_id: i64) -> Result<()> {
        self.conn.execute("UPDATE task_messages SET remote_id = ?2 WHERE id = ?1", params![id, remote_id])?;
        Ok(())
    }

    pub fn remote_id(&self, id: i64) -> Result<Option<i64>> {
        Ok(self.conn.query_row("SELECT remote_id FROM task_messages WHERE id = ?1", [id], |r| r.get(0))
            .optional()?.flatten())
    }

    /// Store a message from a worker on another machine once. `None` when it is already stored.
    /// `reply_to` is the remote id of the local message it answers.
    pub fn import_task_message(&self, msg: &TaskMessage, remote_id: i64) -> Result<Option<TaskMessage>> {
        let reply_to: Option<i64> = match msg.reply_to {
            Some(remote) => self.conn.query_row("SELECT id FROM task_messages WHERE task_id = ?1 AND remote_id = ?2",
                params![msg.task_id, remote], |r| r.get(0)).optional()?,
            None => None,
        };
        let added = self.conn.execute("INSERT OR IGNORE INTO task_messages
            (task_id, sender, recipient, kind, body, reply_to, remote_id) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
            params![msg.task_id, msg.sender, msg.recipient, msg.kind, msg.body, reply_to, remote_id])?;
        if added == 0 {
            return Ok(None);
        }
        let id = self.conn.last_insert_rowid();
        if msg.kind == "done" {
            self.conn.execute("UPDATE tasks SET status = 'done', result = ?2 WHERE id = ?1 AND status = 'active'",
                params![msg.task_id, msg.body])?;
        }
        self.task_message(id)
    }

    /// Hosts and coordinators of active tasks whose worker runs on another machine.
    pub fn remote_tasks(&self) -> Result<Vec<Task>> {
        let sql = format!("SELECT {TASK_COLUMNS} FROM tasks t LEFT JOIN agents a ON a.id = t.worker
            WHERE t.worker_label IS NOT NULL AND t.status = 'active'");
        let mut statement = self.conn.prepare(&sql)?;
        let rows = statement.query_map([], task)?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    pub fn mark_task_message_delivered(&self, id: i64) -> Result<()> {
        self.conn.execute("UPDATE task_messages SET delivered = 1 WHERE id = ?1", [id])?;
        Ok(())
    }
}

fn insert_message(
    db: &Connection, task: Option<&str>, sender: &str, recipient: &str,
    kind: &str, body: &str, reply_to: Option<i64>,
) -> Result<i64> {
    db.execute("INSERT INTO task_messages (task_id, sender, recipient, kind, body, reply_to)
        VALUES (?1, ?2, ?3, ?4, ?5, ?6)", params![task, sender, recipient, kind, body, reply_to])?;
    Ok(db.last_insert_rowid())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn task(id: &str) -> Task {
        Task {
            id: id.into(), coordinator: "boss".into(), worker: "w".into(), body: "Do it".into(),
            status: "active".into(), result: None, worker_name: None, last: None,
        }
    }

    /// A store with worker "w" running, so its tasks stay active.
    fn store() -> Store {
        let store = Store::open_in_memory().unwrap();
        store.conn.execute("INSERT INTO agents (id, kind, status, worktree_path) VALUES ('w', 'claude', 'idle', '/w')", []).unwrap();
        store
    }

    fn msg(sender: &str, recipient: &str, kind: &str, reply_to: Option<i64>) -> TaskMessage {
        TaskMessage {
            id: 0, task_id: Some("t1".into()), sender: sender.into(), recipient: recipient.into(),
            kind: kind.into(), body: "b".into(), reply_to, delivered: false,
        }
    }

    #[test]
    fn inbox_is_oldest_first_and_questions_mark_the_task_waiting() {
        let store = store();
        let first = store.start_task(&task("t1"), "prompt").unwrap();
        assert_eq!((first.kind.as_str(), first.recipient.as_str()), ("task", "w"));
        let q = store.add_task_message(&msg("w", "boss", "question", None)).unwrap();
        store.add_task_message(&msg("w", "boss", "message", None)).unwrap();
        assert_eq!(store.task("t1").unwrap().unwrap().status, "waiting");
        assert_eq!(store.next_task_message("boss").unwrap().unwrap().id, q.id);
        store.mark_task_message_delivered(q.id).unwrap();
        assert_eq!(store.next_task_message("boss").unwrap().unwrap().kind, "message");
        let answer = store.add_task_message(&msg("boss", "w", "reply", Some(q.id))).unwrap();
        assert_eq!(store.task_answer(q.id).unwrap().unwrap().id, answer.id);
        assert!(store.add_task_message(&msg("boss", "w", "reply", Some(q.id))).is_err(), "one reply per message");
        assert_eq!(store.task("t1").unwrap().unwrap().status, "active");
    }

    #[test]
    fn remote_messages_import_once_and_done_closes_the_task() {
        let store = store();
        let t = Task { worker: "dev:w9".into(), ..task("t1") };
        let sent = store.start_task(&t, "prompt").unwrap();
        store.set_worker_label("t1", "Fix (Claude) on dev").unwrap();
        store.set_remote_id(sent.id, 40).unwrap();
        assert_eq!(store.task("t1").unwrap().unwrap().worker_name.as_deref(), Some("Fix (Claude) on dev"));
        assert_eq!(store.worker_label("dev:w9").unwrap().as_deref(), Some("Fix (Claude) on dev"));
        assert_eq!(store.task("t1").unwrap().unwrap().status, "active", "a remote worker is not stopped");
        assert_eq!(store.remote_tasks().unwrap().len(), 1);
        let q = TaskMessage { reply_to: Some(40), ..msg("dev:w9", "boss", "message", None) };
        let local = store.import_task_message(&q, 41).unwrap().unwrap();
        assert_eq!(local.reply_to, Some(sent.id));
        assert!(store.import_task_message(&q, 41).unwrap().is_none(), "imported once");
        assert_eq!(store.remote_id(local.id).unwrap(), Some(41));
        store.import_task_message(&msg("dev:w9", "boss", "done", None), 42).unwrap().unwrap();
        assert_eq!(store.task("t1").unwrap().unwrap().status, "done");
        assert!(store.remote_tasks().unwrap().is_empty());
        assert!(!store.stop_remote_task("t1").unwrap(), "a done task stays done");
    }

    #[test]
    fn a_task_finishes_once_and_a_failed_start_drops_its_prompt() {
        let store = store();
        store.start_task(&task("t1"), "prompt").unwrap();
        let done = store.finish_task(&task("t1"), "ok").unwrap().unwrap();
        assert_eq!((done.sender.as_str(), done.recipient.as_str(), done.kind.as_str()), ("w", "boss", "done"));
        assert!(store.finish_task(&task("t1"), "again").unwrap().is_none());
        let t = store.task("t1").unwrap().unwrap();
        assert_eq!((t.status.as_str(), t.result.as_deref()), ("done", Some("ok")));

        store.start_task(&task("t2"), "prompt").unwrap();
        store.fail_task_start("t2", "no binary").unwrap();
        assert_eq!(store.task("t2").unwrap().unwrap().status, "failed");
        assert!(store.next_task_message("w").unwrap().is_some_and(|m| m.task_id.as_deref() == Some("t1")));
        assert_eq!(store.tasks(Some("boss")).unwrap().len(), 2);
        // A worker that is gone or exited before reporting done shows its task stopped.
        store.start_task(&Task { worker: "gone".into(), ..task("t3") }, "prompt").unwrap();
        assert_eq!(store.task("t3").unwrap().unwrap().status, "stopped");
        assert!(store.tasks(Some("other")).unwrap().is_empty());
    }
}
