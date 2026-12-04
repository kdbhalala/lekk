//! Chat transcript and worktree watchers that push chat and diff events.

use super::*;

impl Daemon {
    pub(super) fn watch_chat(
        self: &Arc<Self>,
        id: &str,
        source: Source,
        resume: bool,
    ) -> Option<(PathBuf, RecommendedWatcher)> {
        let d = Arc::downgrade(self);
        let id = id.to_owned();
        let path = source.path().to_owned();
        #[cfg(target_os = "macos")]
        let open_file = match &source {
            Source::OpenCode(db, _) => Some(db.with_extension("db-wal")),
            Source::Jsonl(file) => Some(file.clone()),
            _ => None,
        };
        let mut cursor = crate::chat::Cursor::default();
        if let Source::Jsonl(file) = &source {
            if resume {
                if let Err(e) = cursor.read(file, |_| {}) {
                    eprintln!("lekk: read {}: {e}", file.display());
                }
            }
        }
        let snapshot = Mutex::new(Value::Null);
        let cursor = Mutex::new(cursor);
        let read = Arc::new(move || {
            let Some(d) = d.upgrade() else { return };
            let Source::Jsonl(file) = &source else {
                let mut previous = snapshot.lock().unwrap();
                if let Ok(reply) = crate::chat::tail(Some(&source), 200) {
                    if *previous != reply {
                        d.broadcast(&json!({
                            "event":"chat", "agent_id":id, "messages":reply["messages"],
                            "snapshot":true, "seq":reply["seq"],
                        }));
                        *previous = reply;
                    }
                }
                return;
            };
            let mut cursor = cursor.lock().unwrap();
            let mut messages = Vec::new();
            let result = cursor.read(file, |m| {
                messages.push(m);
                if messages.len() == 64 {
                    d.broadcast(&json!({"event":"chat","agent_id":id,"messages":messages}));
                    messages.clear();
                }
            });
            if !messages.is_empty() {
                d.broadcast(&json!({"event":"chat","agent_id":id,"messages":messages}));
            }
            if let Err(e) = result {
                d.broadcast(&json!({"event":"error","agent_id":id,"message":e.to_string()}));
            }
        });
        let changed = read.clone();
        let watched = path.clone();
        #[cfg(target_os = "macos")]
        let mut file_watch = open_file.as_ref().and_then(|file| {
            let read = changed.clone();
            crate::chat_wal::watch(file, move || read()).ok()
        });
        let result = (|| {
            let mut watcher =
                notify::recommended_watcher(move |event: notify::Result<notify::Event>| {
                    if event.is_ok_and(|e| !e.kind.is_access() && e.paths.iter().any(|p| {
                        p == &watched || p.starts_with(&watched) || watched.starts_with(p)
                            || (watched.extension().is_some_and(|ext| ext == "db")
                                && p.parent() == watched.parent()
                                && p.file_name().is_some_and(|name| name == "opencode.db-wal"))
                    })) {
                        #[cfg(target_os = "macos")]
                        if file_watch.is_none() {
                            if let Some(file) = &open_file {
                                let read = changed.clone();
                                file_watch = crate::chat_wal::watch(file, move || read()).ok();
                            }
                        }
                        changed();
                    }
                })?;
            // SessionStart can precede creation of the project directory.
            let parent = path.parent().unwrap_or(&path);
            let dir = parent.ancestors().find(|dir| dir.is_dir()).unwrap_or(parent);
            let mode = if dir == parent && path.extension().is_some() {
                RecursiveMode::NonRecursive
            } else {
                RecursiveMode::Recursive
            };
            watcher.watch(dir, mode)?;
            Ok::<_, notify::Error>(watcher)
        })();
        match result {
            Ok(w) => {
                read();
                Some((path, w))
            }
            Err(e) => {
                eprintln!("lekk: watch {}: {e}", path.display());
                None
            }
        }
    }

    /// Watch `dir` (ignoring `.git`) and push one DiffReady per burst of changes.
    pub(super) fn watch(self: &Arc<Self>, id: String, dir: &Path) -> notify::Result<RecommendedWatcher> {
        let (tx, rx) = mpsc::channel();
        let mut watcher =
            notify::recommended_watcher(move |res: notify::Result<notify::Event>| {
                let Ok(ev) = res else { return };
                if ev
                    .paths
                    .iter()
                    .any(|p| !p.components().any(|c| c.as_os_str() == ".git"))
                {
                    let _ = tx.send(());
                }
            })?;
        watcher.watch(dir, RecursiveMode::Recursive)?;
        let d = self.clone();
        // Thread ends when the watcher (and so `tx`) is dropped.
        thread::spawn(move || {
            while rx.recv().is_ok() {
                while rx.recv_timeout(DIFF_DEBOUNCE).is_ok() {}
                d.broadcast(&event_json(&Event::DiffReady {
                    agent_id: id.clone(),
                }));
            }
        });
        Ok(watcher)
    }
}
