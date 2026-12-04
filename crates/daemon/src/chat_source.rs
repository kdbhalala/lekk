//! Locate one agent's transcript by its session ID.

use std::{
    env, fs, io,
    path::{Path, PathBuf},
    process::Command,
};

use rusqlite::{Connection, OpenFlags};
use serde_json::Value;

use crate::{chat::Message, chat_formats};

#[derive(Clone)]
pub(crate) enum Source {
    Jsonl(PathBuf),
    Agy(PathBuf),
    OpenCode(PathBuf, String),
}

impl Source {
    pub(crate) fn path(&self) -> &Path {
        match self {
            Self::Jsonl(path) | Self::Agy(path) | Self::OpenCode(path, _) => path,
        }
    }

    pub(crate) fn read_snapshot(&self, emit: impl FnMut(Message)) -> io::Result<()> {
        if let Self::OpenCode(path, id) = self {
            opencode(path, id, emit).map_err(io::Error::other)?;
        }
        Ok(())
    }
}

fn home_path(key: &str, fallback: &str) -> Option<PathBuf> {
    env::var_os(key)
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .or_else(|| Some(PathBuf::from(env::var_os("HOME")?).join(fallback)))
}

fn component(id: &str) -> bool {
    matches!(
        Path::new(id).components().next(),
        Some(std::path::Component::Normal(_))
    ) && !id.contains(['/', '\\'])
}

fn omp_launch_dir() -> Option<PathBuf> {
    let home = PathBuf::from(env::var_os("HOME")?);
    let (_, data) = crate::paths::resolve(env::var_os("LEKK_HOME").map(PathBuf::from), None, &home);
    Some(data.join("omp-sessions"))
}

pub(crate) fn seed(kind: &str, cmd: &mut Command) -> io::Result<Option<String>> {
    let id = match kind {
        "copilot" | "grok" => {
            let id = uuid::Uuid::new_v4().to_string();
            cmd.arg(format!("--session-id={id}"));
            if kind == "grok" {
                cmd.env("GROK_STORAGE_MODE", "local");
            }
            id
        }
        "opencode" => {
            let id = format!("ses_{}", uuid::Uuid::new_v4().simple());
            cmd.arg("--session").arg(&id);
            id
        }
        "omp" => {
            let Some(dir) = omp_launch_dir() else {
                return Ok(None);
            };
            fs::create_dir_all(&dir)?;
            let path = dir.join(format!("{}.jsonl", uuid::Uuid::new_v4()));
            cmd.arg("--session").arg(&path);
            path.to_string_lossy().into_owned()
        }
        _ => return Ok(None),
    };
    Ok(Some(id))
}

pub(crate) fn resolve(kind: &str, id: &str) -> Option<Source> {
    if kind == "omp" {
        let path = Path::new(id);
        if path.is_absolute()
            && path.parent() == omp_launch_dir().as_deref()
            && path.extension().is_some_and(|e| e == "jsonl")
        {
            return Some(Source::Jsonl(path.into()));
        }
    }
    if !component(id) {
        return None;
    }
    let path = match kind {
        "agy" => {
            return Some(Source::Agy(
                home_path("AGY_HOME", ".gemini/antigravity-cli")?
                    .join("brain")
                    .join(id)
                    .join(".system_generated/logs"),
            ))
        }
        "copilot" => home_path("COPILOT_HOME", ".copilot")?
            .join("session-state")
            .join(id)
            .join("events.jsonl"),
        "opencode" => {
            return Some(Source::OpenCode(
                home_path("XDG_DATA_HOME", ".local/share")?.join("opencode/opencode.db"),
                id.into(),
            ))
        }
        "grok" => {
            let home = home_path("GROK_HOME", ".grok")?;
            let sessions = home.join("sessions");
            dirs(&sessions)
                .find_map(|dir| existing(dir.join(id).join("chat_history.jsonl")))
                .or_else(|| {
                    dirs(&home.join("agent-host/projects")).find_map(|dir| {
                        existing(dir.join("transcripts").join(id).join(format!("{id}.jsonl")))
                    })
                })?
        }
        "omp" => {
            let home = home_path("OMP_CODING_AGENT_DIR", ".omp/agent")?;
            let sessions = if home.ends_with("sessions") {
                home
            } else {
                home.join("sessions")
            };
            let matches = |p: &PathBuf| {
                p.extension().is_some_and(|e| e == "jsonl")
                    && p.file_stem().and_then(|s| s.to_str()).is_some_and(|stem| {
                        stem == id
                            || stem
                                .strip_suffix(id)
                                .is_some_and(|prefix| prefix.ends_with('_'))
                    })
            };
            let locate = |root: &Path| {
                files(root)
                    .find(matches)
                    .or_else(|| dirs(root).find_map(|dir| files(&dir).find(matches)))
            };
            if let Some(path) = locate(&sessions) {
                path
            } else {
                locate(&home_path("XDG_DATA_HOME", ".local/share")?.join("omp/sessions"))?
            }
        }
        "droid" => {
            let name = format!("{id}.jsonl");
            let home = home_path("FACTORY_HOME", ".factory")?;
            ["sessions", "projects"].iter().find_map(|root| {
                let root = home.join(root);
                existing(root.join(&name))
                    .or_else(|| dirs(&root).find_map(|dir| existing(dir.join(&name))))
            })?
        }
        "kimi" => {
            let root = home_path("KIMI_CODE_HOME", ".kimi-code")?.join("sessions");
            dirs(&root).find_map(|dir| {
                let dir = dir.join(id);
                let state = fs::read(dir.join("state.json"))
                    .ok()
                    .and_then(|bytes| serde_json::from_slice::<Value>(&bytes).ok());
                let primary = state
                    .as_ref()
                    .and_then(|v| v["agents"].as_object())
                    .and_then(|agents| {
                        agents.iter().find(|(id, a)| {
                            component(id) && a["type"] == "main" && a["parentAgentId"].is_null()
                        })
                    })
                    .map_or("main", |(key, _)| key.as_str());
                dir.is_dir()
                    .then(|| dir.join("agents").join(primary).join("wire.jsonl"))
            })?
        }
        _ => return None,
    };
    Some(Source::Jsonl(path))
}

fn existing(path: PathBuf) -> Option<PathBuf> {
    path.is_file().then_some(path)
}

fn dirs(path: &Path) -> impl Iterator<Item = PathBuf> {
    entries(path).filter_map(|e| e.file_type().ok()?.is_dir().then(|| e.path()))
}

fn files(path: &Path) -> impl Iterator<Item = PathBuf> {
    entries(path).filter_map(|e| e.file_type().ok()?.is_file().then(|| e.path()))
}

fn entries(path: &Path) -> impl Iterator<Item = fs::DirEntry> {
    fs::read_dir(path)
        .into_iter()
        .flatten()
        .filter_map(Result::ok)
}

pub(crate) fn agy_files(root: &Path) -> Vec<PathBuf> {
    for name in ["transcript_full", "transcript"] {
        if let Some(path) = existing(root.join(format!("{name}.jsonl"))) {
            return vec![path];
        }
        let mut chunks: Vec<_> = files(&root.join("chunks").join(name))
            .filter(|p| p.extension().is_some_and(|e| e == "jsonl"))
            .collect();
        chunks.sort_by_key(|p| {
            let stem = p.file_stem().and_then(|s| s.to_str()).unwrap_or("");
            let number = stem
                .rsplit(|c: char| !c.is_ascii_digit())
                .next()
                .and_then(|s| s.parse::<u64>().ok())
                .unwrap_or(0);
            (number, p.clone())
        });
        if !chunks.is_empty() {
            return chunks;
        }
    }
    Vec::new()
}

fn opencode(path: &Path, id: &str, mut emit: impl FnMut(Message)) -> rusqlite::Result<()> {
    if !path.is_file() {
        return Ok(());
    }
    let db = Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_ONLY)?;
    if db.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE name = 'session_message')",
        [],
        |r| r.get::<_, bool>(0),
    )? {
        let found = read_opencode_v2(&db, id, &mut emit)?;
        if found {
            return Ok(());
        }
    }
    if !db.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE name = 'message')",
        [],
        |r| r.get::<_, bool>(0),
    )? {
        return Ok(());
    }
    let mut stmt = db.prepare(
        "SELECT json_extract(message.data, '$.role'), part.data
         FROM message JOIN part ON part.message_id = message.id
         WHERE message.session_id = ?1
         ORDER BY message.time_created, message.id, part.id",
    )?;
    let mut rows = stmt.query([id])?;
    while let Some(row) = rows.next()? {
        let role: Option<String> = row.get(0)?;
        let data: String = row.get(1)?;
        if let Some(role @ ("user" | "assistant")) = role.as_deref() {
            if let Ok(part) = serde_json::from_str(&data) {
                if let Some(message) = chat_formats::opencode(role, &part) {
                    emit(message);
                }
            }
        }
    }
    Ok(())
}

fn read_opencode_v2(
    db: &Connection,
    id: &str,
    mut emit: impl FnMut(Message),
) -> rusqlite::Result<bool> {
    let parts = db.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE name = 'session_part')",
        [],
        |r| r.get::<_, bool>(0),
    )?;
    let mut main = db.prepare(
        "SELECT id, type, data FROM session_message
         WHERE session_id = ?1 ORDER BY seq",
    )?;
    let mut part_query = parts
        .then(|| {
            db.prepare(
        "SELECT data FROM session_part WHERE session_id = ?1 AND message_id = ?2 ORDER BY ordinal",
    )
        })
        .transpose()?;
    let mut rows = main.query([id])?;
    let mut found = false;
    while let Some(row) = rows.next()? {
        found = true;
        let role: String = row.get(1)?;
        if !matches!(role.as_str(), "user" | "assistant") {
            continue;
        }
        let data: String = row.get(2)?;
        let Ok(data) = serde_json::from_str::<Value>(&data) else {
            continue;
        };
        if let Some(content) = data["content"].as_array().filter(|a| !a.is_empty()) {
            for part in content {
                if let Some(message) = chat_formats::opencode(&role, part) {
                    emit(message);
                }
            }
        } else if let Some(text) = data["text"].as_str().filter(|t| !t.trim().is_empty()) {
            emit((role, "text", text.into(), None));
        } else if let Some(parts) = part_query.as_mut() {
            let msg: String = row.get(0)?;
            let mut rows = parts.query([id, &msg])?;
            while let Some(row) = rows.next()? {
                let part: String = row.get(0)?;
                if let Ok(part) = serde_json::from_str(&part) {
                    if let Some(message) = chat_formats::opencode(&role, &part) {
                        emit(message);
                    }
                }
            }
        }
    }
    Ok(found)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sqlite_projects_only_the_requested_chat() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("opencode.db");
        Connection::open(&path)
            .unwrap()
            .execute_batch(
                r#"
            CREATE TABLE message(id TEXT, session_id TEXT, time_created INT, data TEXT);
            CREATE TABLE part(id TEXT, message_id TEXT, data TEXT);
            INSERT INTO message VALUES ('a', 'own', 1, '{"role":"user"}'),
                                       ('b', 'other', 2, '{"role":"assistant"}');
            INSERT INTO part VALUES ('1', 'a', '{"type":"text","text":"hello"}'),
                                    ('2', 'b', '{"type":"text","text":"private"}');
        "#,
            )
            .unwrap();
        let mut found = Vec::new();
        opencode(&path, "own", |m| found.push(m)).unwrap();
        assert_eq!(found, vec![("user".into(), "text", "hello".into(), None)]);
    }
    #[test]
    fn opencode_v2_reads_inline_user_and_separate_assistant_parts() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("opencode.db");
        Connection::open(&path)
            .unwrap()
            .execute_batch(
                r#"
            CREATE TABLE session_message(id TEXT, session_id TEXT, type TEXT, seq INT, data TEXT);
            CREATE TABLE session_part(message_id TEXT, session_id TEXT, ordinal INT, data TEXT);
            INSERT INTO session_message VALUES ('a', 'own', 'user', 1, '{"text":"hello"}'),
                                               ('b', 'own', 'assistant', 2, '{"content":[]}');
            INSERT INTO session_part VALUES ('b', 'own', 1, '{"type":"text","text":"world"}');
        "#,
            )
            .unwrap();
        let mut found = Vec::new();
        opencode(&path, "own", |m| found.push(m)).unwrap();
        assert_eq!(
            found.iter().map(|m| m.2.as_str()).collect::<Vec<_>>(),
            ["hello", "world"]
        );
    }
}
