//! Agent life cycle: status, idle and hibernate, spawn, exit, and pushes to subscribers.

use super::*;

impl Daemon {
    pub(super) fn broadcast(&self, v: &Value) {
        // Drop subscribers that are gone or too slow to read.
        self.subs
            .lock()
            .unwrap()
            .retain(|c| send_line(c, v).is_ok());
    }

    /// Agent `id` is idle: push `pane_idle` and start its hibernation timer.
    pub(super) fn pane_idle(&self, id: String) {
        self.deadlines
            .lock()
            .unwrap()
            .insert(id.clone(), Instant::now() + self.hibernate_after);
        self.idle_cv.notify_one();
        self.broadcast(&event_json(&Event::PaneIdle { agent_id: id }));
    }

    /// Apply a status read from PTY text. Running stops the idle timer; plain output does not.
    pub(super) fn pty_status_changed(self: &Arc<Self>, id: &str, status: AgentStatus) {
        if status == AgentStatus::Running {
            self.clear_idle_deadline(id);
        }
        let result = (|| {
            if status == AgentStatus::Idle {
                let mut panes = self.panes.lock().unwrap();
                if let Some(r) = panes.get_mut(id) {
                    self.record_agy_session(id, r)?;
                    if r.chat.is_none() {
                        r.chat = self.chat_source(&self.load_agent(id)?)?
                            .and_then(|source| self.watch_chat(id, source, false));
                    }
                }
            }
            self.set_status(id, status)
        })();
        if let Err(message) = result {
            self.broadcast(&event_json(&Event::Error {
                agent_id: id.into(),
                message,
            }));
        }
        self.flush_queue(id);
        if status == AgentStatus::Idle {
            self.pane_idle(id.into());
        }
    }

    /// Called with the panes lock so a session is recorded only for its own launch.
    pub(super) fn record_agy_session(&self, id: &str, running: &mut Running) -> Result<(), String> {
        let Some(sid) = running
            .agy_log
            .as_ref()
            .and_then(|dir| agy::session_id(&dir.path().join("agy.log")))
        else {
            return Ok(());
        };
        self.store
            .lock()
            .unwrap()
            .set_session_id(id, &sid)
            .map_err(|e| e.to_string())?;
        running.agy_log = None;
        self.push_agent(id)
    }

    /// Agent `id` is active again: stop its hibernation timer.
    pub(super) fn clear_idle_deadline(&self, id: &str) {
        self.deadlines.lock().unwrap().remove(id);
    }

    /// Hibernate agents whose deadline passed. Sleeps until the earliest deadline or a new one.
    pub(super) fn idle_timer(self: &Arc<Self>) {
        let mut deadlines = self.deadlines.lock().unwrap();
        loop {
            let now = Instant::now();
            let due: Vec<String> = deadlines
                .iter()
                .filter(|(_, t)| **t <= now)
                .map(|(id, _)| id.clone())
                .collect();
            if due.is_empty() {
                deadlines = match deadlines.values().min().copied() {
                    Some(t) => self.idle_cv.wait_timeout(deadlines, t - now).unwrap().0,
                    None => self.idle_cv.wait(deadlines).unwrap(),
                };
                continue;
            }
            for id in &due {
                deadlines.remove(id);
            }
            drop(deadlines);
            for id in due {
                // Refused agents (no resume, no session id) stay as they are.
                let _ = self.hibernate(&id);
            }
            deadlines = self.deadlines.lock().unwrap();
        }
    }

    /// Kill agent `id` and keep its row. The exit path stores `hibernated` and pushes the event.
    pub(super) fn hibernate(&self, id: &str) -> Result<(), String> {
        let mut panes = self.panes.lock().unwrap();
        if let Some(r) = panes.get_mut(id) {
            self.record_agy_session(id, r)?;
        }
        let agent = self
            .store
            .lock()
            .unwrap()
            .load_agent(id)
            .map_err(|e| e.to_string())?
            .ok_or("unknown agent")?;
        resume_id(&agent)?;
        let r = panes.get_mut(id).ok_or("agent not running")?;
        // Set under the panes lock: the exit path cannot remove the pane before this.
        let killed = r.stop();
        r.hibernating = killed.is_ok();
        killed.map_err(|e| e.to_string())
    }

    /// Mark resumable agents hibernated and collect terminals that need new shells.
    pub(super) fn settle_orphans(&self) -> Result<Vec<Agent>, String> {
        let store = self.store.lock().unwrap();
        let mut terminals = Vec::new();
        for agent in store.list_agents().map_err(|e| e.to_string())? {
            if matches!(agent.status, AgentStatus::Running | AgentStatus::Idle | AgentStatus::Waiting) {
                let status = if resume_id(&agent).is_ok() { AgentStatus::Hibernated } else { AgentStatus::Done };
                let agent = Agent { status, ..agent };
                store.save_agent(&agent).map_err(|e| e.to_string())?;
                if matches!(agent.kind.as_str(), "cmd" | "shell") {
                    terminals.push(agent);
                }
            }
        }
        Ok(terminals)
    }

    /// Start each terminal's shell again. A program that reported how to resume it starts in that
    /// shell; it reports again once it runs, so the old record goes.
    pub(super) fn restore_terminals(self: &Arc<Self>, terminals: Vec<Agent>) {
        for agent in terminals {
            let id = agent.id;
            let record = {
                let store = self.store.lock().unwrap();
                let record = store.terminal_resume(&id).ok().flatten();
                if record.is_some() {
                    let _ = store.set_terminal_resume(&id, None);
                }
                record
            };
            if let Err(e) = self.spawn(Spawn {
                id: id.clone(), worktree: Some(agent.worktree), argv: Vec::new(),
                resume: None, parent: agent.parent, task: None, kind: Some("shell".into()),
                rows: None, cols: None,
            }) {
                eprintln!("lekk: could not restore terminal {id}: {e}");
                continue;
            }
            let line = record.and_then(|r| serde_json::from_str(&r).ok()).and_then(|r| crate::resume::command_line(&r));
            if let Some(line) = line {
                // The shell reads its typed-ahead input once it starts.
                if let Some(r) = self.panes.lock().unwrap().get_mut(&id) {
                    if let Err(e) = r.pane.writer.write_all(line.as_bytes()) {
                        eprintln!("lekk: could not resume the program in {id}: {e}");
                    }
                }
            }
        }
    }

    /// Save or clear a terminal's resume record. A saved record goes when its program exits.
    fn save_resume(self: &Arc<Self>, id: &str, report: crate::resume::Report) {
        let pid = match &report {
            crate::resume::Report::Resume { pid, .. } | crate::resume::Report::Clear { pid } => *pid,
        };
        let record = report.record().map(|r| r.to_string());
        let saved = {
            let store = self.store.lock().unwrap();
            let stored_pid = store.terminal_resume(id).ok().flatten()
                .and_then(|r| serde_json::from_str::<Value>(&r).ok()).and_then(|r| r["pid"].as_u64());
            if record.is_none() && stored_pid != Some(u64::from(pid)) {
                return;
            }
            store.set_terminal_resume(id, record.as_deref())
        };
        if let Err(e) = saved {
            return eprintln!("lekk: could not save the resume record of {id}: {e}");
        }
        if record.is_some() {
            let (d, id) = (self.clone(), id.to_owned());
            thread::spawn(move || {
                crate::resume::wait_exit(pid);
                d.save_resume(&id, crate::resume::Report::Clear { pid });
            });
        }
    }

    /// Restart can start a fresh built-in agent when there is no session to resume.
    pub(super) fn relaunch(self: &Arc<Self>, id: &str, restart: bool) -> Result<(), String> {
        let agent = self
            .store
            .lock()
            .unwrap()
            .load_agent(id)
            .map_err(|e| e.to_string())?
            .ok_or("unknown agent")?;
        if !matches!(agent.status, AgentStatus::Hibernated | AgentStatus::Done | AgentStatus::Failed) {
            return Err(format!("agent {id} is still running"));
        }
        let session = match resume_id(&agent) {
            Ok(session) => Some(session),
            Err(_) if restart && agent.status != AgentStatus::Hibernated
                && (adapter(&agent.kind).is_some() || agent.kind == "shell") => None,
            Err(error) => return Err(error),
        };
        self.spawn(Spawn {
            id: id.into(),
            worktree: Some(agent.worktree),
            argv: Vec::new(),
            resume: session,
            parent: agent.parent,
            task: None,
            kind: Some(agent.kind),
            rows: None,
            cols: None,
        })?;
        self.broadcast(&event_json(&Event::AgentResumed { agent_id: id.into() }));
        Ok(())
    }

    /// Paste `text` into agent `id`, press Enter and mark it running.
    pub(super) fn write_prompt(&self, id: &str, kind: &str, text: &str) -> Result<(), String> {
        let enter = {
            let mut panes = self.panes.lock().unwrap();
            let r = panes.get_mut(id).ok_or("agent not running")?;
            let paste_on = r.scrollback.lock().unwrap().modes.paste;
            let bytes = prompt_bytes(text, adapter(kind), paste_on);
            let (body, enter) = split_enter(&bytes);
            r.pane.writer.write_all(body).map_err(|e| e.to_string())?;
            enter.to_vec()
        };
        if !enter.is_empty() {
            // Some TUIs (Copilot) read an Enter that lands in the same read as the paste as a
            // new line in the box. A short pause puts it in a read of its own.
            thread::sleep(ENTER_AFTER_PASTE);
            let mut panes = self.panes.lock().unwrap();
            let r = panes.get_mut(id).ok_or("agent not running")?;
            r.pane.writer.write_all(&enter).map_err(|e| e.to_string())?;
        }
        self.set_status(id, AgentStatus::Running)
    }

    /// Send the prompts queued for agent `id`, oldest first, while it is ready.
    /// Call it with no lock held, after a status or session change.
    pub(super) fn flush_queue(&self, id: &str) {
        let _send = self.prompt_send.lock().unwrap();
        loop {
            let Ok(agent) = self.load_agent(id) else { return };
            if !ready(&agent) {
                return;
            }
            let Some(text) = self.queued.lock().unwrap().get_mut(id).and_then(VecDeque::pop_front) else {
                if let Err(message) = self.deliver_task_message(&agent) {
                    self.broadcast(&event_json(&Event::Error { agent_id: id.into(), message }));
                }
                return;
            };
            let sent = self.write_prompt(id, &agent.kind, &text).and_then(|()| self.push_agent(id));
            if let Err(message) = sent {
                self.broadcast(&event_json(&Event::Error { agent_id: id.into(), message }));
                return;
            }
        }
    }

    /// Save `status` for agent `id` and push `agent_status` when it changed. Does nothing when the store has no such agent.
    pub(super) fn set_status(&self, id: &str, status: AgentStatus) -> Result<(), String> {
        let changed = {
            let store = self.store.lock().unwrap();
            match store.load_agent(id).map_err(|e| e.to_string())? {
                Some(agent) if agent.status != status => {
                    let before = agent.status;
                    store
                        .save_agent(&Agent { status, ..agent })
                        .map_err(|e| e.to_string())?;
                    self.notify_waiters(id, Some(status));
                    Some(before)
                }
                _ => None,
            }
        };
        if let Some(before) = changed {
            self.touch(id);
            self.push_agent(id)?;
            // A finished turn is Running to Idle; a fresh agent going idle is not news.
            if status == AgentStatus::Waiting || before == AgentStatus::Running && status == AgentStatus::Idle {
                self.notify_slack(id, status);
            }
        }
        Ok(())
    }

    /// Post the change to Slack when a webhook is set in Settings.
    fn notify_slack(&self, id: &str, status: AgentStatus) {
        let webhook = {
            let mut cached = self.slack.lock().unwrap();
            cached.get_or_insert_with(|| {
                let config = self.config.lock().unwrap();
                config.as_deref().and_then(Path::parent).and_then(|data| crate::secrets::get(data, "slack_webhook"))
            }).clone()
        };
        let Some(webhook) = webhook else { return };
        let (name, coding) = {
            let store = self.store.lock().unwrap();
            let agent = store.load_agent(id).ok().flatten();
            let coding = agent.as_ref().is_some_and(|a| adapter(&a.kind).is_some() && a.parent.is_none());
            let folder = agent.as_ref().and_then(|a| a.worktree.file_name()).map(|f| f.to_string_lossy().into_owned());
            let name = super::tasks::display_name(&store, id);
            (folder.map_or(name.clone(), |f| format!("{name} in {f}")), coding)
        };
        if let Some(text) = coding.then(|| crate::slack::message(&name, status.as_str())).flatten() {
            crate::slack::post(webhook, text);
        }
    }

    /// Store or delete a secret from Settings. Only whether each is set comes back.
    pub(super) fn secret_set(&self, name: &str, value: &str) -> Result<Value, String> {
        let config = self.config.lock().unwrap().clone().ok_or("no settings file")?;
        let data = config.parent().ok_or("no data folder")?;
        crate::secrets::set(data, name, value.trim())?;
        if name == "slack_webhook" {
            *self.slack.lock().unwrap() = None;
        }
        self.secret_status()
    }

    pub(super) fn secret_status(&self) -> Result<Value, String> {
        let config = self.config.lock().unwrap().clone();
        let data = config.as_deref().and_then(Path::parent);
        let set: serde_json::Map<String, Value> = crate::secrets::NAMES.iter()
            .map(|n| ((*n).to_owned(), Value::Bool(data.is_some_and(|d| crate::secrets::is_set(d, n)))))
            .collect();
        Ok(json!({"secrets": set}))
    }

    /// Record activity on agent `id` now.
    pub(super) fn touch(&self, id: &str) {
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_secs());
        self.activity.lock().unwrap().insert(id.to_owned(), now);
    }

    /// Stop agent `id` and its shells, then forget them. The worktree and workspace stay.
    pub(super) fn close(&self, id: &str) -> Result<(), String> {
        let mut panes = self.panes.lock().unwrap();
        let mut store = self.store.lock().unwrap();
        let agent = store.load_agent(id).map_err(|e| e.to_string())?.ok_or("unknown agent")?;
        let mut ids = vec![agent.id.clone()];
        ids.extend(store.list_agents().map_err(|e| e.to_string())?.into_iter()
            .filter(|c| c.parent.as_deref() == Some(id)).map(|c| c.id));
        for id in &ids {
            if let Some(r) = panes.get_mut(id) {
                r.killed = r.stop().is_ok();
            }
        }
        store.remove_agent(id).map_err(|e| e.to_string())?;
        drop(store);
        drop(panes);
        for id in ids {
            self.notify_waiters(&id, None);
            self.ports.lock().unwrap().remove(&id);
            self.activity.lock().unwrap().remove(&id);
            self.hooked.lock().unwrap().remove(&id);
            self.clear_idle_deadline(&id);
            self.broadcast(&json!({"event": "agent_removed", "agent_id": id}));
        }
        Ok(())
    }

    /// Wire form of `a`, with its workspace's branch and repo.
    pub(super) fn agent_value(&self, a: &Agent) -> Result<Value, String> {
        let (ws, terminal_names) = {
            let store = self.store.lock().unwrap();
            let ws = store.workspace_for(&a.worktree).map_err(|e| e.to_string())?;
            let number = if a.is_standalone_terminal() {
                store.terminal_names(&a.id).map_err(|e| e.to_string())?
            } else {
                None
            };
            (ws, number)
        };
        let active_at = self.activity.lock().unwrap().get(&a.id).copied();
        let ports = self.ports.lock().unwrap();
        let mut value = agent_json(a, ws.as_ref(), ports.get(&a.id).map_or(&[], Vec::as_slice), active_at);
        drop(ports);
        if let Some((number, live_title)) = terminal_names {
            value["terminal_default"] = json!(format!("Terminal {number}"));
            value["terminal_title"] = json!(live_title);
        }
        let queued: Vec<String> = self.queued.lock().unwrap().get(&a.id).map_or_else(Vec::new, |q| q.iter().cloned().collect());
        value["queued"] = json!(queued);
        if matches!(a.kind.as_str(), "claude" | "codex") {
            value["can_fork"] = json!(fork_source(a).is_ok());
        }
        Ok(value)
    }

    /// Push `agent_status` with the stored agent `id`. Does nothing when the store has no such agent.
    pub(super) fn chat_source(&self, agent: &Agent) -> Result<Option<Source>, String> {
        let source = agent.session_id.as_deref()
            .and_then(|session| chat_source::resolve(&agent.kind, session));
        if source.is_some() {
            return Ok(source);
        }
        let path = self.store.lock().unwrap().transcript_path(&agent.id)
            .map_err(|e| e.to_string())?;
        Ok(path.map(|p| Source::Jsonl(p.into())))
    }

    pub(super) fn push_agent(&self, id: &str) -> Result<(), String> {
        let agent = self
            .store
            .lock()
            .unwrap()
            .load_agent(id)
            .map_err(|e| e.to_string())?;
        if let Some(agent) = agent {
            let value = self.agent_value(&agent)?;
            self.broadcast(&json!({"event": "agent_status", "agent_id": id, "agent": value}));
        }
        Ok(())
    }

    pub(super) fn fork_chat(self: &Arc<Self>, id: &str) -> Result<Value, String> {
        let agent = self.load_agent(id)?;
        let session = fork_source(&agent)?.to_owned();
        let id = format!("fork-{}", uuid::Uuid::new_v4().simple());
        self.launch(Spawn {
            id: id.clone(), worktree: Some(agent.worktree), parent: None,
            task: None, argv: Vec::new(), resume: None, kind: Some(agent.kind),
            rows: None, cols: None,
        }, Some(&session))?;
        if !agent.title.is_empty() {
            self.store.lock().unwrap().set_title(&id, &format!("Fork of {}", agent.title))
                .map_err(|e| e.to_string())?;
            self.push_agent(&id)?;
        }
        Ok(json!({"id":id}))
    }

    pub(super) fn spawn(self: &Arc<Self>, request: Spawn) -> Result<Value, String> {
        self.launch(request, None)
    }

    fn launch(self: &Arc<Self>, request: Spawn, fork: Option<&str>) -> Result<Value, String> {
        let Spawn { id, worktree, parent, task, argv, resume, kind, rows, cols } = request;
        let kind = kind.as_deref().unwrap_or("claude");
        let shell = kind == "shell";
        if (parent.is_some() && !shell) || (shell && (!argv.is_empty() || resume.is_some())) {
            return Err("parent is only for a shell, and a shell only runs the login shell".into());
        }
        let mut panes = self.panes.lock().unwrap();
        if panes.contains_key(&id) {
            return Err("agent already running".into());
        }
        let worktree = if let Some(parent) = &parent {
            let agent = self.load_agent(parent)?;
            if agent.parent.is_some() || parent == &id {
                return Err("invalid shell parent".into());
            }
            agent.worktree
        } else {
            worktree.ok_or("missing worktree")?
        };
        let worktree = worktree.canonicalize().map_err(|e| format!("worktree: {e}"))?;
        let (kind, mut cmd) = match argv.split_first() {
            Some((prog, args)) => {
                let mut cmd = Command::new(prog);
                cmd.args(args).current_dir(&worktree);
                ("cmd", cmd)
            }
            None if shell => {
                let mut cmd = login_shell();
                let store = self.store.lock().unwrap();
                let saved = store.load_agent(&id).map_err(|e| e.to_string())?;
                let cwd = if saved.is_some_and(|a| a.worktree == worktree && matches!(a.kind.as_str(), "shell" | "cmd")) {
                    store.terminal_cwd(&id).map_err(|e| e.to_string())?.filter(|p| p.is_dir())
                } else {
                    None
                };
                cmd.current_dir(cwd.as_deref().unwrap_or(&worktree));
                ("shell", cmd)
            }
            None => {
                let adapter = adapter(kind).ok_or_else(|| format!("unknown agent kind {kind}"))?;
                let lekk = lekk_binary();
                let launch = Launch { worktree: &worktree, agent_id: &id, lekk: lekk.as_deref() };
                let cmd = match fork {
                    Some(session) => fork_command(kind, &launch, session)?,
                    None => match &resume {
                        Some(s) => adapter.resume(&launch, s).ok_or("resume unsupported")?,
                        None => adapter.spawn(&launch),
                    },
                };
                (kind, cmd)
            }
        };
        crate::path_env::require(&cmd.get_program().to_string_lossy())?;
        let session = if resume.is_some() {
            resume.clone()
        } else {
            chat_source::seed(kind, &mut cmd).map_err(|e| format!("chat session: {e}"))?
        };
        let rows = rows.unwrap_or(pty::DEFAULT_ROWS);
        let cols = cols.unwrap_or(pty::DEFAULT_COLS);
        let agy_log = if kind == "agy" && resume.is_none() {
            let dir = tempfile::Builder::new()
                .prefix("lekk-agy-")
                .tempdir()
                .map_err(|e| format!("create Antigravity log directory: {e}"))?;
            cmd.arg("--log-file").arg(dir.path().join("agy.log"));
            Some(dir)
        } else {
            None
        };
        if adapter(kind).is_some() {
            cmd.env("LEKK_AGENT_ID", &id);
            if let Some(lekk) = lekk_binary() {
                cmd.env("LEKK_BIN", lekk);
            }
        }
        let droid_settings = if kind == "droid" {
            lekk_binary().map(|lekk| {
                let mut file = tempfile::Builder::new().suffix(".json").tempfile()?;
                let command = format!("{} hook \"$LEKK_AGENT_ID\"", claude::shell_quote(&lekk.to_string_lossy()));
                serde_json::to_writer(file.as_file_mut(), &json!({
                    "hooks":{"SessionStart":[{"hooks":[{"type":"command","command":command}]}]},
                }))?;
                cmd.arg("--settings").arg(file.path()).env("LEKK_AGENT_ID", &id);
                Ok::<_, io::Error>(file)
            }).transpose().map_err(|e| format!("Droid hook settings: {e}"))?
        } else {
            None
        };
        let d = self.clone();
        let out_id = id.clone();
        let status_adapter = adapter(kind).unwrap_or(&Claude);
        let hooks_cover_status = status_adapter.capabilities().hooks_cover_status;
        let mut pty_status = PtyStatus::new(status_adapter);
        let mut port_scanner = crate::ports::Scanner::default();
        // A terminal tells programs it takes OSC 7577 resume reports through its own token.
        let resume_token = matches!(kind, "shell" | "cmd").then(|| uuid::Uuid::new_v4().simple().to_string());
        if let Some(token) = &resume_token {
            cmd.env(crate::resume::TOKEN_VAR, token);
        }
        let scrollback = Arc::new(Mutex::new(Scrollback {
            modes: PtyModes { resume_token, ..PtyModes::default() },
            ..Scrollback::default()
        }));
        let out_scrollback = scrollback.clone();
        let mut pending = Vec::new();
        let terminal = parent.is_none() && matches!(kind, "cmd" | "shell");
        let track_cwd = matches!(kind, "shell" | "cmd");
        let mut last_cwd = cmd.get_current_dir().map(Path::to_owned);
        let on_output = move |b: &[u8]| {
            let (seq, title, report) = {
                let mut scrollback = out_scrollback.lock().unwrap();
                let seq = scrollback.push(b);
                (seq, scrollback.modes.title.take(), scrollback.modes.resume.take())
            };
            if let Some(report) = report {
                d.save_resume(&out_id, report);
            }
            if let Some(title) = title.filter(|_| terminal) {
                // The reader can run before spawn saves the row. Wait for spawn to insert the pane.
                let panes = d.panes.lock().unwrap();
                if panes.contains_key(&out_id) {
                    let changed = d.store.lock().unwrap().set_terminal_title(&out_id, &title);
                    let result = changed.map_err(|e| e.to_string()).and_then(|changed| {
                        if changed { d.push_agent(&out_id) } else { Ok(()) }
                    });
                    if let Err(message) = result {
                        d.broadcast(&event_json(&Event::Error { agent_id: out_id.clone(), message }));
                    }
                }
            }
            if track_cwd {
                let pid = d.panes.lock().unwrap().get(&out_id).and_then(|r| r.pane.pid);
                if let Some(cwd) = pid.and_then(crate::helpers::cwd).filter(|p| Some(p) != last_cwd.as_ref()) {
                    let result = d.store.lock().unwrap().set_terminal_cwd(&out_id, &cwd);
                    match result {
                        Ok(()) => last_cwd = Some(cwd),
                        Err(e) => eprintln!("lekk: could not save terminal folder: {e}"),
                    }
                }
            }
            d.touch(&out_id);
            // A character split across two reads waits for its last bytes instead of showing U+FFFD.
            // ponytail: a client that attaches between those two reads sees one U+FFFD.
            pending.extend_from_slice(b);
            let keep = crate::pty::utf8_tail(&pending);
            let tail = pending.split_off(pending.len() - keep);
            let data = String::from_utf8_lossy(&pending).into_owned();
            pending = tail;
            d.broadcast(&json!({"event": "output", "agent_id": out_id, "data": data, "seq": seq}));
            let ports = port_scanner.feed(b);
            if !ports.is_empty() {
                d.record_ports(&out_id, ports);
            }
            if shell || (hooks_cover_status && d.hooked.lock().unwrap().contains(&out_id)) {
                return;
            }
            if let Some(status) = pty_status.feed(b) {
                d.pty_status_changed(&out_id, status);
            }
        };
        let d = self.clone();
        let exit_id = id.clone();
        let exit_scrollback = scrollback.clone();
        let on_exit = move |code: u32| {
            let tail = {
                let sb = exit_scrollback.lock().unwrap();
                let start = sb.bytes.len().saturating_sub(crate::ports::TAIL);
                sb.bytes.range(start..).copied().collect::<Vec<_>>()
            };
            let ports = crate::ports::Scanner::finish(&tail);
            if !ports.is_empty() {
                d.record_ports(&exit_id, ports);
            }
            d.exited(exit_id, code);
        };
        // Every process of this launch inherits the token, so its helpers can be found after it exits.
        let run = uuid::Uuid::new_v4().simple().to_string();
        cmd.env(crate::helpers::RUN_VAR, &run);
        if id.starts_with("worker-") || id.starts_with("auto-") {
            self.store.lock().unwrap().set_trust_run(&id, &run).map_err(|e| e.to_string())?;
        }
        let roots = crate::path_env::resolve(&cmd.get_program().to_string_lossy(), &std::env::var("PATH").unwrap_or_default())
            .map(|program| {
                let entry = if kind == "pi" { crate::helpers::managed_pi_entry(&program) } else { None };
                crate::helpers::install_root(entry.as_deref().unwrap_or(&program)).to_owned()
            })
            .into_iter()
            .collect();
        let pane =
            pty::spawn(&cmd, rows, cols, on_output, on_exit).map_err(|e| format!("spawn: {e}"))?;

        let watcher = self.watch(id.clone(), &worktree).map_err(|e| {
            let message = format!("watch: {e}");
            self.broadcast(&event_json(&Event::Error {
                agent_id: id.clone(),
                message,
            }));
        });
        let terminal_title = match kind {
            "shell" if parent.is_some() => Path::new(cmd.get_program()).file_name().unwrap_or(cmd.get_program()).to_string_lossy().into_owned(),
            _ => String::new(),
        };
        let agent = Agent {
            id: id.clone(),
            kind: kind.into(),
            status: AgentStatus::Running,
            worktree,
            parent,
            session_id: session,
            // Kept from the stored row when the agent resumes; a fresh agent starts untitled.
            title: terminal_title,
        };
        let resetting_chat = {
            let store = self.store.lock().unwrap();
            let resetting_chat = resume.is_none() && store.load_agent(&id).map_err(|e| e.to_string())?.is_some();
            store.save_agent(&agent).map_err(|e| e.to_string())?;
            if let Some(cwd) = cmd.get_current_dir().filter(|_| track_cwd) {
                store.set_terminal_cwd(&id, cwd).map_err(|e| e.to_string())?;
            }
            if terminal && resetting_chat {
                store.set_terminal_title(&id, "").map_err(|e| e.to_string())?;
            }
            if resume.is_none() && !agent.is_standalone_terminal() {
                if let Some(title) = task.as_deref().and_then(lekk_core::model::title_from_prompt) {
                    store.set_title(&id, &title).map_err(|e| e.to_string())?;
                }
            }
            self.notify_waiters(&id, Some(AgentStatus::Running));
            resetting_chat
        };
        self.ports.lock().unwrap().remove(&id);
        self.push_agent(&id)?;
        if resume.is_none() {
            self.store
                .lock()
                .unwrap()
                .set_transcript_path(&id, None)
                .map_err(|e| e.to_string())?;
            if resetting_chat {
                self.broadcast(&json!({"event":"chat", "agent_id":id, "messages":[], "snapshot":true}));
            }
        }
        let chat = self.chat_source(&agent)?
            .and_then(|source| self.watch_chat(&id, source, resume.is_some()));
        panes.insert(
            id,
            Running {
                pane,
                agy_log,
                _droid_settings: droid_settings,
                chat,
                _watcher: watcher.ok(),
                killed: false,
                hibernating: false,
                kind: kind.to_owned(),
                helpers: Vec::new(),
                run,
                roots,
                scrollback,
            },
        );
        Ok(json!({}))
    }

    /// Runs on the pane's reader thread. Blocks on `panes` until `spawn` has inserted it.
    pub(super) fn exited(&self, id: String, code: u32) {
        let mut panes = self.panes.lock().unwrap();
        let (killed, hibernating) = match panes.remove(&id) {
            Some(mut r) => {
                let (killed, hibernating) = (r.killed, r.hibernating);
                let still = panes.values().any(|other| other.kind == r.kind);
                let detached = r.leftovers();
                let done = crate::helpers::release(&mut self.helpers.lock().unwrap(), &r.kind, detached, still);
                crate::helpers::stop(&done);
                (killed, hibernating)
            }
            None => (false, false),
        };
        // Prompts for a stopped agent would land in its next run unasked.
        self.queued.lock().unwrap().remove(&id);
        self.revoke_trust(&id);
        let status = if hibernating {
            AgentStatus::Hibernated
        } else if code == 0 || killed {
            AgentStatus::Done
        } else {
            AgentStatus::Failed
        };
        let saved = {
            let store = self.store.lock().unwrap();
            match store.load_agent(&id) {
                Ok(Some(a)) => store.save_agent(&Agent { status, ..a }).map(|()| {
                    self.notify_waiters(&id, Some(status));
                }),
                Ok(None) => return,
                Err(e) => Err(e),
            }
        };
        match saved {
            Err(e) => self.broadcast(&event_json(&Event::Error {
                agent_id: id.clone(),
                message: e.to_string(),
            })),
            Ok(()) => {
                if let Err(message) = self.push_agent(&id) {
                    self.broadcast(&event_json(&Event::Error {
                        agent_id: id.clone(),
                        message,
                    }));
                }
            }
        }
        self.clear_idle_deadline(&id);
        let event = if hibernating {
            Event::AgentHibernated { agent_id: id }
        } else {
            Event::AgentDone { agent_id: id }
        };
        self.broadcast(&event_json(&event));
    }
}

fn fork_source(agent: &Agent) -> Result<&str, String> {
    if !matches!(agent.kind.as_str(), "claude" | "codex") {
        return Err("this agent kind does not support forking".into());
    }
    agent.session_id.as_deref().filter(|id| uuid::Uuid::parse_str(id).is_ok())
        .ok_or_else(|| "the agent has no saved session to fork".into())
}

fn fork_command(kind: &str, launch: &Launch<'_>, session: &str) -> Result<Command, String> {
    match kind {
        "codex" => Ok(Codex::fork(launch, session)),
        "claude" => {
            let mut cmd = Claude.resume(launch, session).ok_or("resume unsupported")?;
            cmd.arg("--fork-session");
            Ok(cmd)
        }
        _ => Err("this agent kind does not support forking".into()),
    }
}

#[test]
fn fork_uses_native_cli_flags_and_new_agent_identity() {
    let launch = Launch { worktree: Path::new("/work"), agent_id: "new", lekk: None };
    let source = "a532cfb6-3fb9-4585-b119-6079626d2180";
    for (kind, suffix) in [("claude", vec!["--resume", source, "--fork-session"]),
        ("codex", vec!["fork", source])] {
        let cmd = fork_command(kind, &launch, source).unwrap();
        assert_eq!(cmd.get_current_dir(), Some(launch.worktree));
        let args: Vec<_> = cmd.get_args().map(|arg| arg.to_str().unwrap()).collect();
        assert!(args.ends_with(&suffix));
        assert!(cmd.get_envs().any(|(key, value)| key == "LEKK_AGENT_ID" && value == Some("new".as_ref())));
    }
    assert!(fork_command("agy", &launch, source).is_err());
}

impl Daemon {
    /// Start automation `id`: a new agent of its kind in its worktree, with its prompt.
    pub(super) fn automation_run(self: &Arc<Self>, id: &str) -> Result<Value, String> {
        let path = self.config.lock().unwrap().clone().ok_or("no settings file")?;
        let mut list = crate::config::settings(Some(&path))?["automations"].clone();
        let entry = list.as_array_mut().and_then(|l| l.iter_mut().find(|a| a["id"] == id))
            .ok_or_else(|| format!("no automation {id}"))?;
        let worktree = PathBuf::from(entry["worktree"].as_str().unwrap_or_default());
        if !worktree.is_dir() {
            return Err(format!("{} does not exist", worktree.display()));
        }
        let worktree = worktree.canonicalize().map_err(|e| format!("worktree: {e}"))?;
        let agent = format!("auto-{}", &uuid::Uuid::new_v4().simple().to_string()[..12]);
        let kind = entry["kind"].as_str();
        let launch = self.grant_trust(&agent, kind.unwrap_or("claude"), &worktree).and_then(|()| self.spawn(Spawn {
            id: agent.clone(), worktree: Some(worktree), parent: None,
            task: entry["prompt"].as_str().map(str::to_owned), argv: Vec::new(), resume: None,
            kind: kind.map(str::to_owned), rows: None, cols: None,
        }));
        if let Err(e) = launch {
            self.revoke_trust(&agent);
            return Err(e);
        }
        if let Some(name) = entry["name"].as_str().and_then(lekk_core::model::title_from_prompt) {
            self.store.lock().unwrap().rename(&agent, &name).map_err(|e| e.to_string())?;
            self.push_agent(&agent)?;
        }
        let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs());
        entry["last_run"] = json!(now);
        entry["last_agent"] = json!(agent);
        let settings = crate::config::update(&path, json!({"automations": list}))?;
        self.broadcast(&json!({"event":"settings_changed","settings":settings}));
        Ok(json!({"agent": agent}))
    }
}
