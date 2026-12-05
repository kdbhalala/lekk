use super::*;

pub(super) fn task_value(store: &Store, task: &Task) -> Value {
    json!({"task_id":task.id,"coordinator":task.coordinator,"worker":task.worker,
        "coordinator_name":display_name(store, &task.coordinator),"worker_name":display_name(store, &task.worker),
        "text":task.body,"status":task.status,"result":task.result,"last":task.last})
}

fn message_value(store: &Store, msg: &TaskMessage) -> Value {
    json!({"message_id":msg.id,"task_id":msg.task_id,"from":msg.sender,"to":msg.recipient,
        "from_name":display_name(store, &msg.sender),"to_name":display_name(store, &msg.recipient),
        "kind":msg.kind,"text":msg.body,"reply_to":msg.reply_to,"delivered":msg.delivered})
}

/// How people and agents see an agent: "Title (Kind)", the kind alone, or "Closed agent".
pub(super) fn display_name(store: &Store, id: &str) -> String {
    if super::remote::is_peer(id) {
        return "Coordinator on another machine".into();
    }
    let Ok(Some(agent)) = store.load_agent(id) else {
        return store.worker_label(id).ok().flatten().unwrap_or_else(|| "Closed agent".into());
    };
    let kind = crate::kinds::label(&agent.kind).unwrap_or(&agent.kind);
    match agent.title.trim() {
        "" => kind.to_owned(),
        title => format!("{title} ({kind})"),
    }
}

fn text_checked(text: String, max: usize) -> Result<String, String> {
    let text = text.trim();
    if text.is_empty() || text.len() > max {
        return Err(format!("text must contain 1 to {max} bytes"));
    }
    Ok(text.to_owned())
}

fn find_actor(store: &Store, selector: &str) -> Result<Agent, String> {
    if let Some(agent) = store.load_agent(selector).map_err(|e| e.to_string())? {
        return Ok(agent);
    }
    let mut matches = store.list_agents().map_err(|e| e.to_string())?.into_iter()
        .filter(|a| !a.title.is_empty() && a.title.eq_ignore_ascii_case(selector));
    let agent = matches.next().ok_or("unknown agent id or name")?;
    if matches.next().is_some() {
        return Err("agent name is ambiguous. Use the agent id.".into());
    }
    Ok(agent)
}

fn check_task_agent(agent: &Agent) -> Result<(), String> {
    if agent.parent.is_some() || adapter(&agent.kind).is_none() {
        return Err("select a coding agent".into());
    }
    Ok(())
}

impl Daemon {
    pub(super) fn task_start(
        self: &Arc<Self>, id: &str, worktree: PathBuf, kind: String, text: String, task_id: Option<String>,
    ) -> Result<Value, String> {
        let body = text_checked(text, 16_384)?;
        // A coordinator on another machine names the task; a local one is a coding agent here.
        let (coordinator, task_id) = if super::remote::is_peer(id) {
            let task_id = task_id.filter(|t| t.len() == 37 && t.starts_with("task-")
                && t[5..].chars().all(|c| c.is_ascii_hexdigit())).ok_or("a peer task needs a task id")?;
            (id.to_owned(), task_id)
        } else {
            if task_id.is_some() {
                return Err("only a coordinator on another machine names its task".into());
            }
            let coordinator = self.load_agent(id)?;
            check_task_agent(&coordinator)?;
            if let Some((host, path)) = self.remote_worktree(&worktree) {
                return self.remote_task_start(&coordinator, host, path, &kind, body);
            }
            (coordinator.id, format!("task-{}", uuid::Uuid::new_v4().simple()))
        };
        if adapter(&kind).is_none() {
            return Err("select a supported coding agent kind".into());
        }
        let worktree = worktree.canonicalize().map_err(|e| format!("worktree: {e}"))?;
        let task = Task {
            id: task_id,
            coordinator,
            worker: format!("worker-{}", uuid::Uuid::new_v4().simple()),
            body, status: "active".into(), result: None, worker_name: None, last: None,
        };
        let msg = self.store.lock().unwrap().start_task(&task, &task.body).map_err(|e| e.to_string())?;
        let launch = self.grant_trust(&task.worker, &kind, &worktree).and_then(|()| self.spawn(Spawn {
            id: task.worker.clone(), worktree: Some(worktree), parent: None,
            argv: Vec::new(), resume: None, task: None, kind: Some(kind),
            rows: None, cols: None,
        }));
        if let Err(error) = launch {
            self.revoke_trust(&task.worker);
            self.store.lock().unwrap().fail_task_start(&task.id, &error).map_err(|e| e.to_string())?;
            self.task_changed(&task.coordinator);
            return Err(format!("{} failed to start: {error}", task.id));
        }
        if let Some(title) = lekk_core::model::title_from_prompt(&task.body) {
            self.store.lock().unwrap().set_title(&task.worker, &title).map_err(|e| e.to_string())?;
            self.push_agent(&task.worker)?;
        }
        self.publish_task_message(&msg);
        self.flush_queue(&task.worker);
        let store = self.store.lock().unwrap();
        Ok(task_value(&store, &task))
    }

    pub(super) fn task_send(
        &self, id: &str, to: Option<&str>, task_id: Option<String>, text: String,
        ask: bool, wait_ms: Option<u64>,
    ) -> Result<Value, String> {
        let body = text_checked(text, 16_384)?;
        if wait_ms.is_some_and(|ms| ms == 0 || ms > 600_000 || !ask) {
            return Err("wait_ms requires a question and must be between 1 and 600000".into());
        }
        if let Some(task) = task_id.as_deref().map(|t| self.store.lock().unwrap().task(t)).transpose()
            .map_err(|e| e.to_string())?.flatten()
            .filter(|t| t.coordinator == id && super::remote::split_host(&t.worker).is_some())
        {
            if ask || to.is_some_and(|to| to != task.worker) {
                return Err("send to a worker on another machine with --task only".into());
            }
            return self.remote_send(&task, None, body);
        }
        let (msg, wait) = {
            let store = self.store.lock().unwrap();
            if !super::remote::is_peer(id) {
                let from = store.load_agent(id).map_err(|e| e.to_string())?.ok_or("unknown sender")?;
                check_task_agent(&from)?;
            } else if task_id.is_none() {
                return Err("a coordinator on another machine sends with a task id".into());
            }
            let peer = match task_id.as_deref() {
                Some(task_id) => {
                    let task = store.task(task_id).map_err(|e| e.to_string())?.ok_or("unknown task")?;
                    if ask && (task.worker != id || !matches!(task.status.as_str(), "active" | "waiting")) {
                        return Err("only the worker can ask its coordinator about an active task".into());
                    }
                    if task.worker == id { Some(task.coordinator) }
                    else if task.coordinator == id { Some(task.worker) }
                    else { return Err("sender is not part of this task".into()); }
                }
                None if ask => return Err("a question requires a task id".into()),
                None => None,
            };
            let name = to.or(peer.as_deref()).ok_or("provide a recipient")?;
            // A coordinator on another machine gets the message through its daemon's event stream.
            let recipient = if super::remote::is_peer(name) && peer.as_deref() == Some(name) {
                name.to_owned()
            } else {
                let agent = find_actor(&store, name)?;
                check_task_agent(&agent)?;
                agent.id
            };
            if recipient == id || peer.as_ref().is_some_and(|peer| peer != &recipient) {
                return Err("recipient must be the other agent".into());
            }
            let msg = store.add_task_message(&TaskMessage {
                id: 0, task_id, sender: id.to_owned(), recipient, body,
                kind: if ask { "question" } else { "message" }.into(), reply_to: None, delivered: false,
            }).map_err(|e| e.to_string())?;
            let wait = wait_ms.map(|ms| {
                let (tx, rx) = mpsc::channel();
                self.task_waiters.lock().unwrap().insert(msg.id, tx);
                (rx, Duration::from_millis(ms))
            });
            (msg, wait)
        };
        self.publish_task_message(&msg);
        self.flush_queue(&msg.recipient);
        let mut result = self.message_json(&msg);
        if let Some((rx, timeout)) = wait {
            let answer = rx.recv_timeout(timeout).ok();
            self.task_waiters.lock().unwrap().remove(&msg.id);
            result["answer"] = match answer {
                Some(value) => value,
                None => {
                    let store = self.store.lock().unwrap();
                    store.task_answer(msg.id).map_err(|e| e.to_string())?
                        .as_ref().map_or(Value::Null, |m| message_value(&store, m))
                }
            };
        }
        Ok(result)
    }

    pub(super) fn task_reply(&self, id: &str, message_id: i64, text: String) -> Result<Value, String> {
        let body = text_checked(text, 16_384)?;
        let remote_task = {
            let store = self.store.lock().unwrap();
            let original = store.task_message(message_id).map_err(|e| e.to_string())?.ok_or("unknown message")?;
            match original.task_id.as_deref() {
                Some(t) if original.recipient == id && super::remote::split_host(&original.sender).is_some() =>
                    store.task(t).map_err(|e| e.to_string())?,
                _ => None,
            }
        };
        if let Some(task) = remote_task {
            if self.store.lock().unwrap().task_answer(message_id).map_err(|e| e.to_string())?.is_some() {
                return Err("this message already has a reply".into());
            }
            return self.remote_send(&task, Some(message_id), body);
        }
        let msg = {
            let store = self.store.lock().unwrap();
            let original = store.task_message(message_id).map_err(|e| e.to_string())?.ok_or("unknown message")?;
            if original.recipient != id {
                return Err("only the recipient can reply".into());
            }
            if let Some(reply) = store.task_answer(message_id).map_err(|e| e.to_string())? {
                if reply.body == body {
                    return Ok(message_value(&store, &reply));
                }
                return Err("this message already has a reply".into());
            }
            let reply = store.add_task_message(&TaskMessage {
                id: 0, task_id: original.task_id, sender: original.recipient,
                recipient: original.sender, kind: "reply".into(), body,
                reply_to: Some(message_id), delivered: false,
            }).map_err(|e| e.to_string())?;
            if let Some(waiter) = self.task_waiters.lock().unwrap().remove(&message_id) {
                if waiter.send(message_value(&store, &reply)).is_ok() {
                    store.mark_task_message_delivered(reply.id).map_err(|e| e.to_string())?;
                }
            }
            reply
        };
        self.publish_task_message(&msg);
        self.flush_queue(&msg.recipient);
        Ok(self.message_json(&msg))
    }

    pub(super) fn task_done(&self, id: &str, task_id: &str, text: String) -> Result<Value, String> {
        let text = text_checked(text, 2_048)?;
        let msg = {
            let store = self.store.lock().unwrap();
            let task = store.task(task_id).map_err(|e| e.to_string())?.ok_or("unknown task")?;
            if task.worker != id {
                return Err("only the worker can report this task done".into());
            }
            if task.status == "done" && task.result.as_deref() == Some(&text) {
                return Ok(task_value(&store, &task));
            }
            store.finish_task(&task, &text).map_err(|e| e.to_string())?.ok_or("task is already closed")?
        };
        self.publish_task_message(&msg);
        self.flush_queue(&msg.recipient);
        Ok(self.message_json(&msg))
    }

    pub(super) fn task_list(&self, id: Option<&str>, messages: bool) -> Result<Value, String> {
        let store = self.store.lock().unwrap();
        let id = id.map(|name| match super::remote::is_peer(name) {
            true => Ok(name.to_owned()),
            false => find_actor(&store, name).map(|a| a.id),
        }).transpose()?;
        let tasks = store.tasks(id.as_deref()).map_err(|e| e.to_string())?;
        let mut result = json!({"tasks":tasks.iter().map(|t| task_value(&store, t)).collect::<Vec<_>>()});
        if messages {
            let id = id.ok_or("select an agent to list messages")?;
            let messages = store.task_messages(&id).map_err(|e| e.to_string())?;
            result["messages"] = json!(messages.iter().map(|m| message_value(&store, m)).collect::<Vec<_>>());
        }
        Ok(result)
    }

    pub(super) fn grant_trust(&self, id: &str, kind: &str, folder: &Path) -> Result<(), String> {
        let store = self.store.lock().unwrap();
        let record = |grant: &crate::trust::Grant, new: bool| {
            let file = grant.file.as_os_str().as_encoded_bytes();
            let shared = !new && store.trust_grants().map_err(io::Error::other)?
                .iter().any(|g| g.file == file && g.folder == grant.folder);
            if new || shared {
                store.save_trust_grant(id, file, &grant.folder, &grant.kind).map_err(io::Error::other)?;
            }
            Ok(())
        };
        crate::trust::grant(kind, folder, &record).map(|_| ())
            .map_err(|e| format!("trust {}: {e}", folder.display()))
    }

    pub(super) fn revoke_trust(&self, id: &str) {
        use std::os::unix::ffi::OsStringExt;

        let store = self.store.lock().unwrap();
        let result = (|| {
            let grants = store.trust_grants().map_err(io::Error::other)?;
            let Some(grant) = grants.iter().find(|g| g.agent == id) else {
                return Ok(());
            };
            if !grants.iter().any(|g| g.agent != id && g.file == grant.file && g.folder == grant.folder) {
                crate::trust::revoke(&crate::trust::Grant {
                    file: std::ffi::OsString::from_vec(grant.file.clone()).into(),
                    folder: grant.folder.clone(),
                    kind: grant.kind.clone(),
                })?;
            }
            store.delete_trust_grant(id).map_err(io::Error::other)
        })();
        if let Err(e) = result {
            eprintln!("lekk: remove trust for {id}: {e}");
        }
    }

    pub(super) fn revoke_orphan_trust(self: &Arc<Self>) {
        let grants = self.store.lock().unwrap().trust_grants();
        match grants {
            Ok(grants) => {
                for grant in grants {
                    let leader = grant.run.as_deref().and_then(|run| {
                        crate::helpers::tagged(run).into_iter().find(|p| p.pid == p.pgid)
                    });
                    if let Some(process) = leader {
                        let daemon = self.clone();
                        thread::spawn(move || {
                            crate::resume::wait_exit(process.pid);
                            daemon.revoke_trust(&grant.agent);
                        });
                    } else {
                        self.revoke_trust(&grant.agent);
                    }
                }
            }
            Err(e) => eprintln!("lekk: load orphan trust grants: {e}"),
        }
    }

    fn task_changed(&self, agent: &str) {
        self.broadcast(&json!({"event":"tasks_changed","agent_id":agent}));
    }

    pub(super) fn message_json(&self, msg: &TaskMessage) -> Value {
        message_value(&self.store.lock().unwrap(), msg)
    }

    pub(super) fn publish_task_message(&self, msg: &TaskMessage) {
        self.broadcast(&json!({"event":"task_message","agent_id":msg.recipient,"message":self.message_json(msg)}));
        self.task_changed(&msg.sender);
    }

    pub(super) fn deliver_task_message(&self, agent: &Agent) -> Result<bool, String> {
        if agent.status != AgentStatus::Idle || adapter(&agent.kind).is_none() {
            return Ok(false);
        }
        let (pending, sender) = {
            let store = self.store.lock().unwrap();
            let pending = store.next_task_message(&agent.id).map_err(|e| e.to_string())?;
            let sender = pending.as_ref().map(|m| display_name(&store, &m.sender));
            (pending, sender)
        };
        let (Some(msg), Some(sender)) = (pending, sender) else { return Ok(false) };
        let context = msg.task_id.as_ref().map_or(String::new(), |task| format!(" for {task}"));
        let footer = match &msg.task_id {
            Some(task) if msg.kind == "task" => format!(
                "\n\nWhen finished, run: \"$LEKK_BIN\" task done {task} \"short result\"\n\
                To ask your coordinator and wait for the answer, run: \"$LEKK_BIN\" task ask {task} \"question\""),
            // ponytail: no footer on a reply, so two agents do not thank each other forever.
            _ if msg.kind == "reply" => String::new(),
            _ => format!("\n\nIf it needs an answer, run: \"$LEKK_BIN\" task reply {} \"answer\". \
                Do not reply only to acknowledge.", msg.id),
        };
        self.write_prompt(&agent.id, &agent.kind,
            &format!("Lekk {} #{} from {sender}{context}\n\n{}{footer}", msg.kind, msg.id, msg.body))?;
        self.store.lock().unwrap().mark_task_message_delivered(msg.id).map_err(|e| e.to_string())?;
        self.broadcast(&json!({"event":"task_delivered","agent_id":msg.recipient,"message_id":msg.id}));
        Ok(true)
    }
}
