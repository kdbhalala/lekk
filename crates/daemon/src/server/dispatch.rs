//! Request dispatch: one arm per command, plus the lookups the arms share.

use super::*;

impl Daemon {
    pub(super) fn dispatch(self: &Arc<Self>, req: Request, conn: &Conn) -> Result<Value, String> {
        match req {
            Request::Subscribe => {
                conn.lock()
                    .unwrap()
                    .set_write_timeout(Some(Duration::from_secs(1)))
                    .map_err(|e| e.to_string())?;
                self.subs.lock().unwrap().push(conn.clone());
                Ok(json!({}))
            }
            Request::Spawn(spawn) => self.spawn(spawn),
            Request::Fork { id } => self.fork_chat(&id),
            Request::TaskStart { id, worktree, kind, text, task_id } => self.task_start(&id, worktree, kind, text, task_id),
            Request::TaskSend { id, to, task_id, text, ask, wait_ms } =>
                self.task_send(&id, to.as_deref(), task_id, text, ask, wait_ms),
            Request::TaskReply { id, message_id, text } => self.task_reply(&id, message_id, text),
            Request::SecretSet { name, value } => self.secret_set(&name, &value),
            Request::SecretStatus => self.secret_status(),
            Request::AutomationRun { id } => self.automation_run(&id),
            Request::IssueList { repo } => self.issue_list(&repo),
            Request::TaskDone { id, task_id, text } => self.task_done(&id, &task_id, text),
            Request::TaskList { id, messages } => self.task_list(id.as_deref(), messages),
            Request::WorktreeRemove { id, force, delete_branch } => {
                let mut panes = self.panes.lock().unwrap();
                self.remove_worktree_agent(&mut panes, &id, force, delete_branch)?;
                Ok(json!({}))
            }
            Request::CleanupPreview | Request::CleanupRun => {
                let mut panes = self.panes.lock().unwrap();
                let candidates = self.cleanup_candidates(&panes)?;
                if matches!(req, Request::CleanupPreview) {
                    return Ok(json!({"agents": candidates.iter().map(|(agent, workspace)| {
                        json!({"id": agent.id, "branch": workspace.branch, "reason": "merged and clean"})
                    }).collect::<Vec<_>>()}));
                }
                let mut removed = Vec::new();
                let mut paths = HashSet::new();
                for (agent, _) in candidates {
                    if paths.insert(agent.worktree.clone()) {
                        self.remove_worktree_agent(&mut panes, &agent.id, false, true)?;
                    } else {
                        self.forget_workspace_agent(&mut panes, &agent)?;
                    }
                    removed.push(agent.id);
                }
                Ok(json!({"removed": removed}))
            }
            Request::ProjectCleanup { repo, worktrees } => {
                let mut panes = self.panes.lock().unwrap();
                let trees = git::list_worktrees(&repo).map_err(|e| e.to_string())?;
                let main = trees.first().ok_or("repository has no main folder")?.worktree_path.clone();
                let agents = self.store.lock().unwrap().list_agents().map_err(|e| e.to_string())?;
                let candidates: Vec<_> = trees.into_iter().skip(1)
                    .map(|tree| Workspace { repo_path: main.clone(), ..tree })
                    .filter(|tree| !agents.iter().any(|a| a.worktree == tree.worktree_path && panes.contains_key(&a.id))
                        && Self::clean_merged(tree).is_ok())
                    .collect();
                if let Some(paths) = worktrees {
                    if paths.iter().any(|p| !candidates.iter().any(|t| &t.worktree_path == p)) {
                        return Err("Some worktrees are no longer eligible. Reopen cleanup to check again.".into());
                    }
                    for tree in candidates.iter().filter(|t| paths.contains(&t.worktree_path)) {
                        self.archive_worktree(&mut panes, tree, &agents)?;
                    }
                    return Ok(json!({}));
                }
                Ok(json!({"agents": candidates.iter().map(|tree| json!({
                    "id":tree.worktree_path, "branch":tree.branch, "reason":"Merged and clean"
                })).collect::<Vec<_>>()}))
            }
            Request::WorktreeArchive { worktree } => {
                let mut panes = self.panes.lock().unwrap();
                let trees = git::list_worktrees(&worktree).map_err(|e| e.to_string())?;
                let main = trees.first().ok_or("repository has no main folder")?.worktree_path.clone();
                let tree = trees.into_iter().skip(1).find(|t| t.worktree_path == worktree)
                    .ok_or("expected a registered linked worktree")?;
                let agents = self.store.lock().unwrap().list_agents().map_err(|e| e.to_string())?;
                self.archive_worktree(&mut panes, &Workspace { repo_path: main, ..tree }, &agents)?;
                Ok(json!({}))
            }
            Request::Search { query, limit } => {
                let agents = self.store.lock().unwrap().agents_newest_first()
                    .map_err(|e| e.to_string())?;
                let mut chats = Vec::new();
                for agent in agents {
                    if let Some(source) = self.chat_source(&agent)? {
                        chats.push((agent.id, source));
                    }
                }
                let hits = crate::chat::search(&chats, &query, limit.unwrap_or(50))
                    .map_err(|e| e.to_string())?;
                Ok(json!({"hits": hits}))
            }
            Request::Wait { id, status, timeout_ms } => {
                self.wait_status(id, status, Duration::from_millis(timeout_ms.unwrap_or(600_000)))
            }
            Request::Rename { id, title } => {
                let _panes = self.panes.lock().unwrap();
                {
                    let store = self.store.lock().unwrap();
                    let agent = store.load_agent(&id).map_err(|e| e.to_string())?.ok_or("unknown agent")?;
                    let title = match lekk_core::model::title_from_prompt(&title) {
                        Some(title) => title,
                        None if agent.is_standalone_terminal() && title.trim().is_empty() => String::new(),
                        None => return Err("title is empty".into()),
                    };
                    store.rename(&id, &title).map_err(|e| e.to_string())?;
                }
                self.push_agent(&id)?;
                Ok(json!({}))
            }
            Request::Close { id } => {
                self.close(&id)?;
                Ok(json!({}))
            }
            Request::LayoutGet { id } => {
                let layout = self.store.lock().unwrap().layout(&id).map_err(|e| e.to_string())?;
                Ok(json!({"layout": layout}))
            }
            Request::LayoutSet { id, layout } => {
                if layout.len() > MAX_LAYOUT {
                    return Err("layout too large".into());
                }
                self.load_agent(&id)?;
                self.store.lock().unwrap().save_layout(&id, &layout).map_err(|e| e.to_string())?;
                Ok(json!({}))
            }
            Request::Ports { id } => {
                self.load_agent(&id)?;
                let ports = self.ports.lock().unwrap().get(&id).cloned().unwrap_or_default();
                let ports: Vec<_> = ports.into_iter().map(|port| {
                    let address = SocketAddr::from((Ipv4Addr::LOCALHOST, port));
                    let listening = TcpStream::connect_timeout(&address, Duration::from_millis(200)).is_ok();
                    json!({"port": port, "listening": listening})
                }).collect();
                Ok(json!({"ports": ports}))
            }
            Request::RepoCheck { path } => {
                let path = git::repository_root(&path).map_err(|e| e.to_string())?;
                Ok(json!({"path":path}))
            }
            Request::SettingsGet => {
                let path = self.config.lock().unwrap();
                Ok(json!({"settings":crate::config::settings(path.as_deref())?}))
            }
            Request::SettingsSet { patch } => {
                let path = self.config.lock().unwrap();
                let path = path.as_deref().ok_or("no settings file")?;
                let schedule = patch.get("automations").cloned();
                if let Some(list) = &schedule {
                    // An automation runs unattended, so only in a worktree of a project added to Lekk.
                    let known = self.project_worktrees()?;
                    let unknown = list.as_array().into_iter().flatten().find(|a|
                        !known.iter().any(|w| w["worktree_path"] == a["worktree"]));
                    if let Some(a) = unknown {
                        return Err(format!("{} is not a worktree of a project in Lekk", a["worktree"].as_str().unwrap_or("?")));
                    }
                }
                let settings = crate::config::update(path, patch)?;
                if let Some(list) = schedule {
                    crate::automations::sync(path.parent().ok_or("no data folder")?, &list)?;
                }
                self.broadcast(&json!({"event":"settings_changed","settings":settings}));
                Ok(json!({"settings":settings}))
            }
            Request::FilesList { id, path, recursive } => {
                let worktree = self.worktree(&id)?;
                let files = if recursive { git::project_files(&worktree) } else { git::files(&worktree, &path) }
                    .map_err(|e| e.to_string())?;
                let entries: Vec<_> = files.into_iter().map(|(path, directory)|
                    json!({"path":path,"directory":directory})).collect();
                Ok(json!({"entries":entries}))
            }
            Request::FileRead { id, path } => {
                let text = git::read_file(&self.worktree(&id)?, &path).map_err(|e| e.to_string())?;
                Ok(json!({"text":text}))
            }
            Request::FileWrite { id, path, text } => {
                git::write_file(&self.worktree(&id)?, &path, &text).map_err(|e| e.to_string())?;
                self.broadcast(&event_json(&Event::DiffReady { agent_id: id }));
                Ok(json!({}))
            }
            Request::Commit { id, message } => {
                let output = git::commit(&self.worktree(&id)?, &message).map_err(|e| e.to_string())?;
                self.broadcast(&event_json(&Event::DiffReady { agent_id: id }));
                Ok(json!({"output": output.trim()}))
            }
            Request::Push { id } => {
                let output = git::push(&self.worktree(&id)?).map_err(|e| e.to_string())?;
                Ok(json!({"output": if output.trim().is_empty() { "Push complete" } else { output.trim() }}))
            }
            Request::PrCreate { id } => {
                let repo = self.worktree(&id)?;
                if !crate::path_env::on_path("gh", &std::env::var("PATH").unwrap_or_default()) {
                    return Err("Install GitHub CLI (gh) to create a pull request".into());
                }
                let output = Command::new("gh").args(["pr", "create", "--fill"])
                    .env("GH_PROMPT_DISABLED", "1")
                    .current_dir(repo).stdin(std::process::Stdio::null()).output()
                    .map_err(|e| e.to_string())?;
                if !output.status.success() {
                    return Err(String::from_utf8_lossy(&output.stderr).trim().into());
                }
                Ok(json!({"output": String::from_utf8_lossy(&output.stdout).trim()}))
            }
            Request::PrStatus { id } => Ok(json!({"pr": pr_status(&self.worktree(&id)?)})),
            Request::UpdateBase { id, action } => {
                let _panes = self.panes.lock().unwrap();
                let output = git::update_base(&self.worktree(&id)?, &action).map_err(|e| e.to_string())?;
                self.broadcast(&event_json(&Event::DiffReady { agent_id: id }));
                Ok(json!({"output":output.trim()}))
            }
            Request::Diff { id } => {
                let worktree = self.worktree(&id)?;
                let files = git::diff(&worktree).map_err(|e| e.to_string())?;
                let files: Vec<_> = files.into_iter().map(|f| json!({
                    "path": f.path,
                    "status": f.status,
                    "staged": f.staged,
                    "additions": f.additions,
                    "deletions": f.deletions,
                    "patch": f.patch,
                })).collect();
                let base = git::base_status(&worktree).ok().flatten();
                let operation = git::update_operation(&worktree).ok().flatten();
                Ok(json!({"files": files, "remote": git::has_remote(&worktree), "base":base, "operation":operation}))
            }
            Request::Stage { id, path } => self.review_change(&id, &path, "stage"),
            Request::Unstage { id, path } => self.review_change(&id, &path, "unstage"),
            Request::Revert { id, path } => self.review_change(&id, &path, "revert"),
            Request::Kinds => Ok(kinds::reply(&std::env::var("PATH").unwrap_or_default())),
            Request::SpawnWorktree {
                id,
                repo,
                branch,
                task,
                kind,
                argv,
                rows,
                cols,
            } => {
                if self.panes.lock().unwrap().contains_key(&id) {
                    return Err("agent already running".into());
                }
                let kind = kind.unwrap_or_else(|| "claude".into());
                let launch = Launch { worktree: &repo, agent_id: &id, lekk: None };
                let program = match argv.first() {
                    Some(prog) => Command::new(prog),
                    None if kind == "shell" => login_shell(),
                    None => adapter(&kind).ok_or_else(|| format!("unknown agent kind {kind}"))?.spawn(&launch),
                };
                crate::path_env::require(&program.get_program().to_string_lossy())?;
                let ws = git::review_worktree(&repo, &branch).map_err(|e| e.to_string())?;
                self.store
                    .lock()
                    .unwrap()
                    .save_workspace(&ws)
                    .map_err(|e| e.to_string())?;
                self.spawn(Spawn {
                    id,
                    worktree: Some(ws.worktree_path.clone()),
                    argv,
                    resume: None,
                    parent: None,
                    task,
                    kind: Some(kind),
                    rows,
                    cols,
                })
                .map_err(|e| format!("worktree created at {}: {e}", ws.worktree_path.display()))?;
                self.run_project_setup(&ws)?;
                Ok(json!({"worktree":ws.worktree_path}))
            }
            Request::Resize { id, rows, cols } => {
                let mut panes = self.panes.lock().unwrap();
                let r = panes.get_mut(&id).ok_or("agent not running")?;
                r.pane.resize(rows, cols).map_err(|e| e.to_string())?;
                Ok(json!({}))
            }
            Request::Prompt { id, text } => {
                let _send = self.prompt_send.lock().unwrap();
                self.clear_idle_deadline(&id);
                let agent = self.load_agent(&id)?;
                if !self.panes.lock().unwrap().contains_key(&id) {
                    return Err("agent not running".into());
                }
                // An agent still starting or busy would drop the text: hold it until ready.
                let hold = adapter(&agent.kind).is_some()
                    && (!ready(&agent) || self.queued.lock().unwrap().get(&id).is_some_and(|q| !q.is_empty()));
                if hold {
                    self.queued.lock().unwrap().entry(id.clone()).or_default().push_back(text);
                    self.push_agent(&id)?;
                    return Ok(json!({"queued": true}));
                }
                self.write_prompt(&id, &agent.kind, &text)?;
                Ok(json!({}))
            }
            Request::Input { id, data } => {
                self.clear_idle_deadline(&id);
                {
                    let mut panes = self.panes.lock().unwrap();
                    let r = panes.get_mut(&id).ok_or("agent not running")?;
                    r.pane
                        .writer
                        .write_all(data.as_bytes())
                        .map_err(|e| e.to_string())?;
                }
                // Typing answers a permission or input request, so the agent runs again.
                self.set_status(&id, AgentStatus::Running)?;
                Ok(json!({}))
            }
            Request::Interrupt { id } => {
                let mut panes = self.panes.lock().unwrap();
                let agent = self.load_agent(&id)?;
                if agent.status == AgentStatus::Running {
                    let adapter = adapter(&agent.kind).ok_or("agent cannot interrupt")?;
                    let running = panes.get_mut(&id).ok_or("agent not running")?;
                    running.pane.writer.write_all(adapter.interrupt_key()).map_err(|e| e.to_string())?;
                }
                Ok(json!({}))
            }
            Request::Chat { id, limit } => {
                let agent = self.load_agent(&id)?;
                let source = self.chat_source(&agent)?;
                crate::chat::tail(source.as_ref(), limit.unwrap_or(200))
                    .map_err(|e| e.to_string())
            }
            Request::Hook { id, payload } => {
                let kind = self.kind_of(&id)?;
                let agent_adapter = adapter(&kind).unwrap_or(&Claude);
                self.hooked.lock().unwrap().insert(id.clone());
                let sid = match kind.as_str() {
                    "codex" => codex::session_id(&payload),
                    _ => claude::session_id(&payload),
                };
                if let Some(sid) = &sid {
                    self.store
                        .lock()
                        .unwrap()
                        .set_session_id(&id, sid)
                        .map_err(|e| e.to_string())?;
                }
                if let Ok(hook) = serde_json::from_str::<Value>(&payload) {
                    let transcript = match kind.as_str() {
                        // Codex names no transcript: find it by thread id once.
                        "codex" if self.store.lock().unwrap().transcript_path(&id).ok().flatten().is_none() => sid
                            .as_deref()
                            .and_then(|s| codex::transcript(&codex::home()?, s))
                            .map(|p| p.to_string_lossy().into_owned()),
                        "codex" => None,
                        _ => hook["transcript_path"].as_str().map(str::to_owned).or_else(|| {
                            let Source::Jsonl(path) = chat_source::resolve(&kind, sid.as_deref()?)? else {
                                return None;
                            };
                            Some(path.to_string_lossy().into_owned())
                        }),
                    };
                    if let Some(path) = transcript.as_deref() {
                        let mut panes = self.panes.lock().unwrap();
                        self.store
                            .lock()
                            .unwrap()
                            .set_transcript_path(&id, Some(path))
                            .map_err(|e| e.to_string())?;
                        if let Some(r) = panes.get_mut(&id) {
                            if r.chat.as_ref().is_none_or(|(p, _)| p != Path::new(path)) {
                                r.chat = self.watch_chat(&id, Source::Jsonl(PathBuf::from(path)), false);
                            }
                        }
                    }
                }
                let status = agent_adapter.parse_status(StatusInput::Structured(&payload));
                if let Some(status) = status {
                    self.set_status(&id, status)?;
                }
                // A new session id or status may make the agent ready for held prompts.
                self.flush_queue(&id);
                match status {
                    Some(AgentStatus::Idle) => self.pane_idle(id),
                    Some(_) => self.clear_idle_deadline(&id),
                    None => {}
                }
                Ok(json!({"status": status.map(AgentStatus::as_str)}))
            }
            Request::Kill { id } => {
                let mut panes = self.panes.lock().unwrap();
                let r = panes.get_mut(&id).ok_or("agent not running")?;
                // Set under the panes lock: the exit path cannot remove the pane before this.
                let killed = r.stop();
                r.killed = killed.is_ok();
                killed.map_err(|e| e.to_string())?;
                Ok(json!({}))
            }
            Request::Hibernate { id } => {
                self.hibernate(&id)?;
                Ok(json!({}))
            }
            Request::Resume { id } => {
                self.relaunch(&id, false)?;
                Ok(json!({}))
            }
            Request::Restart { id } => {
                self.relaunch(&id, true)?;
                Ok(json!({}))
            }
            Request::Get { id } => {
                let agent = self
                    .store
                    .lock()
                    .unwrap()
                    .load_agent(&id)
                    .map_err(|e| e.to_string())?;
                let agent = match agent {
                    Some(a) => Some(self.agent_value(&a)?),
                    None => None,
                };
                Ok(json!({"agent": agent}))
            }
            Request::Scrollback { id } => {
                let panes = self.panes.lock().unwrap();
                let r = panes.get(&id).ok_or("agent not running")?;
                let sb = r.scrollback.lock().unwrap();
                let bytes: Vec<u8> = sb.bytes.iter().copied().collect();
                Ok(json!({"data": String::from_utf8_lossy(&bytes), "seq": sb.seq}))
            }
            Request::List => {
                let agents = self
                    .store
                    .lock()
                    .unwrap()
                    .list_agents()
                    .map_err(|e| e.to_string())?;
                let agents = agents
                    .iter()
                    .map(|a| self.agent_value(a))
                    .collect::<Result<Vec<_>, _>>()?;
                let workspaces = self.project_worktrees()?;
                Ok(json!({"agents": agents, "workspaces": workspaces, "rss": resident_bytes()}))
            }
            Request::WorkspaceAdd { repo, path, branch } => {
                git::create_worktree(&repo, &path, &branch).map_err(|e| e.to_string())?;
                let worktree_path = path.canonicalize().map_err(|e| format!("worktree: {e}"))?;
                let ws = Workspace {
                    repo_path: repo,
                    worktree_path,
                    branch,
                };
                self.store
                    .lock()
                    .unwrap()
                    .save_workspace(&ws)
                    .map_err(|e| e.to_string())?;
                self.run_project_setup(&ws)?;
                Ok(json!({}))
            }
            Request::ProjectAdd { repo } => {
                if !repo.is_absolute() {
                    return Err("enter an absolute repository path".into());
                }
                let path = git::repository_root(&repo).map_err(|e| e.to_string())?;
                let main = git::list_worktrees(&path).map_err(|e| e.to_string())?
                    .into_iter().next().ok_or("repository has no main folder")?;
                let main = Workspace { repo_path: main.worktree_path.clone(), ..main };
                self.save_project_workspace(&main)
            }
            Request::ProjectSetup { repo, command } => {
                let repo = git::list_worktrees(&repo).map_err(|e| e.to_string())?
                    .into_iter().next().ok_or("repository has no main folder")?.worktree_path;
                let store = self.store.lock().unwrap();
                if let Some(command) = command {
                    store.set_project_setup(&repo, command.trim()).map_err(|e| e.to_string())?;
                }
                Ok(json!({"command":store.project_setup(&repo).map_err(|e| e.to_string())?}))
            }
            Request::WorktreeCreate { repo, branch } => {
                let workspace = git::review_worktree(&repo, &branch).map_err(|e| e.to_string())?;
                let reply = self.save_project_workspace(&workspace)?;
                self.run_project_setup(&workspace)?;
                Ok(reply)
            }
            Request::WorkspaceRemove { worktree } => {
                let mut panes = self.panes.lock().unwrap();
                let workspace = self.project_worktrees()?.into_iter()
                    .find(|w| w["worktree_path"].as_str() == worktree.to_str())
                    .ok_or("unknown worktree")?;
                let repo = PathBuf::from(workspace["repo_path"].as_str().ok_or("missing project")?);
                if repo == worktree {
                    return Err("cannot remove the main folder".into());
                }
                let agents = self.store.lock().unwrap().list_agents().map_err(|e| e.to_string())?;
                if agents.iter().any(|a| a.worktree == worktree && panes.contains_key(&a.id)) {
                    return Err("stop all agents and terminals in this worktree first".into());
                }
                git::remove_worktree(&repo, &worktree).map_err(|e| e.to_string())?;
                for agent in agents.iter().filter(|a| a.worktree == worktree && a.parent.is_none()) {
                    self.forget_workspace_agent(&mut panes, agent)?;
                }
                self.store.lock().unwrap().remove_workspace(&worktree).map_err(|e| e.to_string())?;
                self.broadcast(&json!({"event":"changed","agent_id":""}));
                Ok(json!({}))
            }
            Request::WorkspaceList => {
                let workspaces = self
                    .store
                    .lock()
                    .unwrap()
                    .list_workspaces()
                    .map_err(|e| e.to_string())?;
                let list: Vec<Value> = workspaces
                    .iter()
                    .map(|w| {
                        json!({
                            "repo_path": w.repo_path,
                            "worktree_path": w.worktree_path,
                            "branch": w.branch,
                        })
                    })
                    .collect();
                Ok(json!({"workspaces": list}))
            }
        }
    }

    fn run_project_setup(self: &Arc<Self>, workspace: &Workspace) -> Result<(), String> {
        let repo = git::list_worktrees(&workspace.repo_path).map_err(|e| e.to_string())?
            .into_iter().next().ok_or("repository has no main folder")?.worktree_path;
        let command = self.store.lock().unwrap().project_setup(&repo)
            .map_err(|e| e.to_string())?;
        if let Some(command) = command.filter(|s| !s.is_empty()) {
            self.spawn(Spawn {
                id: format!("setup-{}", uuid::Uuid::new_v4().simple()),
                worktree: Some(workspace.worktree_path.clone()),
                argv: vec!["/bin/sh".into(), "-c".into(),
                    format!("printf '\\033]0;Worktree setup\\007'\n{command}")],
                task: None,
                resume: None,
                parent: None,
                kind: Some("cmd".into()),
                rows: None,
                cols: None,
            }).map_err(|e| format!("worktree created at {}. Setup failed: {e}", workspace.worktree_path.display()))?;
        }
        Ok(())
    }

    fn save_project_workspace(&self, workspace: &Workspace) -> Result<Value, String> {
        self.store.lock().unwrap().save_workspace(workspace).map_err(|e| e.to_string())?;
        self.broadcast(&json!({"event":"changed","agent_id":""}));
        Ok(json!({"worktree":workspace.worktree_path}))
    }

    fn project_worktrees(&self) -> Result<Vec<Value>, String> {
        let (saved, agents) = {
            let store = self.store.lock().unwrap();
            let saved = store.list_workspaces().map_err(|e| e.to_string())?;
            let agents = store.list_agents().map_err(|e| e.to_string())?;
            (saved, agents)
        };
        let mut known = HashSet::new();
        let mut result = Vec::new();
        for path in saved.iter().map(|w| &w.repo_path).chain(agents.iter().map(|a| &a.worktree)) {
            if !known.insert(path.clone()) {
                continue;
            }
            if let Ok(worktrees) = git::list_worktrees(path) {
                let Some(main) = worktrees.first().map(|w| w.worktree_path.clone()) else { continue };
                for tree in worktrees {
                    let path = tree.worktree_path;
                    if path.is_dir() {
                        result.push(json!({"repo_path":main,"worktree_path":path,"branch":tree.branch}));
                    }
                    known.insert(path);
                }
            }
        }
        Ok(result)
    }

    /// Kind of stored agent `id`.
    pub(super) fn kind_of(&self, id: &str) -> Result<String, String> {
        self.store
            .lock()
            .unwrap()
            .load_agent(id)
            .map_err(|e| e.to_string())?
            .map(|a| a.kind)
            .ok_or_else(|| "unknown agent".into())
    }

    pub(super) fn load_agent(&self, id: &str) -> Result<Agent, String> {
        self.store.lock().unwrap().load_agent(id).map_err(|e| e.to_string())?
            .ok_or_else(|| "unknown agent".into())
    }

    pub(super) fn worktree(&self, id: &str) -> Result<PathBuf, String> {
        let agent = self.store.lock().unwrap().load_agent(id).map_err(|e| e.to_string())?;
        if let Some(agent) = agent {
            return Ok(agent.worktree);
        }
        if let Some(path) = id.strip_prefix("worktree/") {
            let path = format!("/{path}");
            return self.project_worktrees()?.iter().any(|w| w["worktree_path"] == path)
                .then(|| PathBuf::from(path)).ok_or_else(|| "unknown worktree".into());
        }
        Err("unknown agent".into())
    }

    pub(super) fn wait_status(&self, id: String, statuses: Vec<String>, timeout: Duration) -> Result<Value, String> {
        let statuses = statuses.iter().map(|s| {
            AgentStatus::parse(s).ok_or_else(|| format!("unknown status {s}"))
        }).collect::<Result<Vec<_>, _>>()?;
        if statuses.is_empty() {
            return Err("status must contain at least one value".into());
        }
        let (tx, rx) = mpsc::channel();
        let waiter = {
            // Register under the same lock that protects each status transition.
            let store = self.store.lock().unwrap();
            let current = store.load_agent(&id).map_err(|e| e.to_string())?
                .ok_or("unknown agent")?.status;
            if statuses.contains(&current) {
                return Ok(json!({"status": current.as_str()}));
            }
            let waiter = Arc::new(StatusWaiter { id, statuses, result: tx });
            self.waiters.lock().unwrap().push(waiter.clone());
            waiter
        };
        let result = rx.recv_timeout(timeout);
        self.waiters.lock().unwrap().retain(|w| !Arc::ptr_eq(w, &waiter));
        let status = result.map_err(|_| "timeout")?.ok_or("unknown agent")?;
        Ok(json!({"status": status.as_str()}))
    }

    /// Notify under the store lock, before a later transition can replace this status.
    pub(super) fn notify_waiters(&self, id: &str, status: Option<AgentStatus>) {
        self.waiters.lock().unwrap().retain(|w| {
            if w.id == id && status.is_none_or(|s| w.statuses.contains(&s)) {
                let _ = w.result.send(status);
                false
            } else {
                true
            }
        });
    }

    pub(super) fn record_ports(&self, id: &str, discovered: Vec<u16>) {
        let panes = self.panes.lock().unwrap();
        if !panes.contains_key(id) || self.load_agent(id).is_err() {
            return;
        }
        let changed = {
            let mut agents = self.ports.lock().unwrap();
            let ports = agents.entry(id.to_owned()).or_default();
            let before = ports.clone();
            for port in discovered {
                ports.retain(|p| *p != port);
                ports.insert(0, port);
                ports.truncate(5);
            }
            *ports != before
        };
        if changed {
            let _ = self.push_agent(id);
        }
    }

    pub(super) fn ensure_worktree_stopped(&self, agent: &Agent, panes: &HashMap<String, Running>) -> Result<(), String> {
        let store = self.store.lock().unwrap();
        for id in panes.keys() {
            let Some(other) = store.load_agent(id).map_err(|e| e.to_string())? else { continue };
            if other.worktree == agent.worktree {
                return Err("stop or hibernate the agent first".into());
            }
        }
        Ok(())
    }

    pub(super) fn managed_workspace(&self, agent: &Agent) -> Result<Workspace, String> {
        if agent.parent.is_some() {
            return Err("a shell does not own its worktree".into());
        }
        let workspace = self.store.lock().unwrap().workspace_for(&agent.worktree)
            .map_err(|e| e.to_string())?.ok_or("agent has no managed worktree")?;
        git::managed_worktree(&workspace.repo_path, &workspace.worktree_path).map_err(|e| e.to_string())
    }

    pub(super) fn remove_worktree_agent(
        &self, panes: &mut HashMap<String, Running>, id: &str, force: bool, delete_branch: bool,
    ) -> Result<(), String> {
        let agent = self.load_agent(id)?;
        self.ensure_worktree_stopped(&agent, panes)?;
        let workspace = self.managed_workspace(&agent)?;
        if !force && !git::worktree_clean(&workspace.worktree_path).map_err(|e| e.to_string())? {
            return Err("worktree has uncommitted changes".into());
        }
        let check_merge = || {
            if delete_branch && !workspace.branch.is_empty() && !force &&
                !git::branch_merged(&workspace.repo_path, &workspace.branch).map_err(|e| e.to_string())?
            {
                return Err("branch is not fully merged into HEAD".to_owned());
            }
            Ok(())
        };
        check_merge()?;
        git::remove_managed_worktree(&workspace, force).map_err(|e| e.to_string())?;
        self.forget_workspace_agent(panes, &agent)?;
        if delete_branch && !workspace.branch.is_empty() {
            check_merge()?;
            git::delete_branch(&workspace.repo_path, &workspace.branch).map_err(|e| e.to_string())?;
        }
        Ok(())
    }

    pub(super) fn forget_workspace_agent(&self, panes: &mut HashMap<String, Running>, agent: &Agent) -> Result<(), String> {
        let mut store = self.store.lock().unwrap();
        let mut ids = vec![agent.id.clone()];
        for child in store.list_agents().map_err(|e| e.to_string())? {
            if child.parent.as_deref() == Some(&agent.id) {
                if let Some(running) = panes.get_mut(&child.id) {
                    if let Err(e) = running.stop() {
                        eprintln!("lekk: stop shell {}: {e}", child.id);
                    }
                }
                ids.push(child.id);
            }
        }
        store.remove_workspace_agent(&agent.id, &agent.worktree).map_err(|e| e.to_string())?;
        for id in &ids {
            self.notify_waiters(id, None);
        }
        drop(store);
        for id in ids {
            self.ports.lock().unwrap().remove(&id);
            self.hooked.lock().unwrap().remove(&id);
            self.clear_idle_deadline(&id);
            self.broadcast(&json!({"event": "agent_removed", "agent_id": id}));
        }
        Ok(())
    }

    fn clean_merged(workspace: &Workspace) -> Result<(), String> {
        if !git::worktree_clean(&workspace.worktree_path).map_err(|e| e.to_string())? {
            return Err("worktree has uncommitted changes".into());
        }
        if !git::branch_merged(&workspace.repo_path, &workspace.branch).map_err(|e| e.to_string())? {
            return Err("branch is not fully merged into the main folder branch".into());
        }
        Ok(())
    }

    fn archive_worktree(&self, panes: &mut HashMap<String, Running>, tree: &Workspace, agents: &[Agent]) -> Result<(), String> {
        if agents.iter().any(|a| a.worktree == tree.worktree_path && panes.contains_key(&a.id)) {
            return Err("stop all agents and terminals in this worktree first".into());
        }
        Self::clean_merged(tree)?;
        git::remove_worktree(&tree.repo_path, &tree.worktree_path).map_err(|e| e.to_string())?;
        for agent in agents.iter().filter(|a| a.worktree == tree.worktree_path && a.parent.is_none()) {
            self.forget_workspace_agent(panes, agent)?;
        }
        self.store.lock().unwrap().remove_workspace(&tree.worktree_path).map_err(|e| e.to_string())?;
        self.broadcast(&json!({"event":"changed","agent_id":""}));
        Ok(())
    }

    pub(super) fn cleanup_candidates(&self, panes: &HashMap<String, Running>) -> Result<Vec<(Agent, Workspace)>, String> {
        let agents = self.store.lock().unwrap().list_agents().map_err(|e| e.to_string())?;
        let mut candidates = Vec::new();
        for agent in agents {
            if !matches!(agent.status, AgentStatus::Done | AgentStatus::Failed | AgentStatus::Hibernated)
                || self.ensure_worktree_stopped(&agent, panes).is_err()
            {
                continue;
            }
            let Ok(workspace) = self.managed_workspace(&agent) else { continue };
            if Self::clean_merged(&workspace).is_ok() {
                candidates.push((agent, workspace));
            }
        }
        Ok(candidates)
    }

    pub(super) fn review_change(&self, id: &str, path: &str, action: &str) -> Result<Value, String> {
        // Keep spawn and resume excluded until the destructive operation completes.
        let guard = (action == "revert").then(|| self.panes.lock().unwrap());
        let worktree = self.worktree(id)?;
        if let Some(panes) = &guard {
            // Legacy agents can share the same worktree.
            for active in panes.keys() {
                if self.worktree(active)? == worktree {
                    return Err("stop or hibernate the agent first".into());
                }
            }
        }
        git::change_file(&worktree, path, action).map_err(|e| e.to_string())?;
        drop(guard);
        self.broadcast(&event_json(&Event::DiffReady {
            agent_id: id.into(),
        }));
        Ok(json!({}))
    }
}
