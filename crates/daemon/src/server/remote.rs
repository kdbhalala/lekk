//! Tasks whose worker runs on a connected machine. This daemon reaches the machine's daemon over
//! the user's own ssh: each request runs `lekk task` there as `peer:<coordinator>`, and one
//! `lekk events follow` per machine brings the worker's messages back while a task is active.

use super::*;
use std::io::BufRead;
use std::process::{Child, Command, Stdio};

/// Run `lekk <args>` on `host`. The machine's daemon starts detached first: one that `lekk`
/// started itself would keep ssh's stderr open. `LEKK_SSH` replaces ssh in tests.
fn ssh(host: &str, args: &[&str]) -> Command {
    let mut cmd = Command::new(std::env::var_os("LEKK_SSH").unwrap_or_else(|| "ssh".into()));
    let line: Vec<_> = args.iter().map(|a| crate::claude::shell_quote(a)).collect();
    cmd.args(["-o", "BatchMode=yes", "-o", "ConnectTimeout=10", "--", host])
        .arg(format!("lekk daemon --detach >/dev/null && exec lekk {}", line.join(" ")));
    cmd
}

/// Run `lekk <args> --json` on `host` and return its reply.
fn lekk_on(host: &str, args: &[&str]) -> Result<Value, String> {
    let out = ssh(host, &[args, &["--json"]].concat())
        .stdin(Stdio::null())
        .output()
        .map_err(|e| format!("ssh: {e}"))?;
    if !out.status.success() {
        let err = String::from_utf8_lossy(&out.stderr);
        return Err(format!("{host}: {}", err.lines().last().unwrap_or("lekk failed").trim()));
    }
    serde_json::from_slice(&out.stdout).map_err(|e| format!("{host}: bad reply: {e}"))
}

/// The coordinator's id as the worker's machine knows it.
fn peer(coordinator: &str) -> String {
    format!("peer:{coordinator}")
}

pub(super) fn is_peer(id: &str) -> bool {
    id.starts_with("peer:")
}

/// The machine of a tagged worker id such as `devbox:worker-1`, and the id there.
pub(super) fn split_host(tagged: &str) -> Option<(&str, &str)> {
    if tagged.starts_with('/') {
        return None;
    }
    let (host, rest) = tagged.split_once(':')?;
    let valid = !host.is_empty() && host.len() <= 64 && !host.starts_with('-')
        && host.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_'));
    (valid && !rest.is_empty() && host != "peer").then_some((host, rest))
}

impl Daemon {
    /// A worktree on a machine from Settings, such as `devbox:/src/app`.
    pub(super) fn remote_worktree<'a>(&self, worktree: &'a Path) -> Option<(&'a str, &'a str)> {
        let (host, path) = split_host(worktree.to_str()?)?;
        let settings = crate::config::settings(self.config.lock().unwrap().as_deref()).ok()?;
        let known = settings["machines"].as_array()?.iter().any(|h| h == host);
        (known && path.starts_with('/')).then_some((host, path))
    }

    pub(super) fn remote_task_start(
        self: &Arc<Self>, coordinator: &Agent, host: &str, path: &str, kind: &str, body: String,
    ) -> Result<Value, String> {
        let id = format!("task-{}", uuid::Uuid::new_v4().simple());
        let reply = lekk_on(host, &["task", "--as", &peer(&coordinator.id), "start",
            "--task-id", &id, "--worktree", path, "--kind", kind, &body])?;
        let worker = reply["worker"].as_str().filter(|w| !w.is_empty()).ok_or("no worker in reply")?;
        let label = format!("{} on {host}", reply["worker_name"].as_str().unwrap_or(kind));
        let task = Task {
            id, coordinator: coordinator.id.clone(), worker: format!("{host}:{worker}"),
            body, status: "active".into(), result: None, worker_name: None, last: None,
        };
        let msg = {
            let store = self.store.lock().unwrap();
            let msg = store.start_task(&task, &task.body).map_err(|e| e.to_string())?;
            store.set_worker_label(&task.id, &label).map_err(|e| e.to_string())?;
            store.mark_task_message_delivered(msg.id).map_err(|e| e.to_string())?;
            msg
        };
        self.watch_machine(host);
        self.publish_task_message(&msg);
        let store = self.store.lock().unwrap();
        let task = store.task(&task.id).map_err(|e| e.to_string())?.ok_or("task vanished")?;
        Ok(super::tasks::task_value(&store, &task))
    }

    /// Send `body` from the coordinator to a remote worker: a reply to `reply_to` (a local message) or a task message.
    pub(super) fn remote_send(&self, task: &Task, reply_to: Option<i64>, body: String) -> Result<Value, String> {
        let (host, _) = split_host(&task.worker).ok_or("worker is not on a machine")?;
        let remote_reply = match reply_to {
            Some(id) => Some(self.store.lock().unwrap().remote_id(id).map_err(|e| e.to_string())?
                .ok_or("this message has no copy on the worker's machine")?),
            None => None,
        };
        let as_peer = peer(&task.coordinator);
        let reply = match remote_reply {
            Some(r) => lekk_on(host, &["task", "--as", &as_peer, "reply", &r.to_string(), &body])?,
            None => lekk_on(host, &["task", "--as", &as_peer, "send", "--task", &task.id, &body])?,
        };
        let msg = {
            let store = self.store.lock().unwrap();
            let msg = store.add_task_message(&TaskMessage {
                id: 0, task_id: Some(task.id.clone()), sender: task.coordinator.clone(),
                recipient: task.worker.clone(), kind: if reply_to.is_some() { "reply" } else { "message" }.into(),
                body, reply_to, delivered: false,
            }).map_err(|e| e.to_string())?;
            store.mark_task_message_delivered(msg.id).map_err(|e| e.to_string())?;
            if let Some(remote) = reply["message_id"].as_i64() {
                store.set_remote_id(msg.id, remote).map_err(|e| e.to_string())?;
            }
            msg
        };
        self.publish_task_message(&msg);
        Ok(self.message_json(&msg))
    }

    /// Follow events on every machine that has an active remote task. Runs at startup.
    pub(super) fn watch_machines(self: &Arc<Self>) {
        let tasks = self.store.lock().unwrap().remote_tasks().unwrap_or_default();
        for task in tasks {
            if let Some((host, _)) = split_host(&task.worker) {
                self.watch_machine(host);
            }
        }
    }

    /// Start `lekk events follow` on `host` unless it runs. It ends when no task there is active.
    pub(super) fn watch_machine(self: &Arc<Self>, host: &str) {
        let mut watched = self.machine_watch.lock().unwrap();
        if watched.contains_key(host) {
            return;
        }
        let child = ssh(host, &["events", "follow", "--event", "task_message", "--json"]).stdin(Stdio::null())
            .stdout(Stdio::piped()).stderr(Stdio::null()).spawn();
        let mut child = match child {
            Ok(child) => child,
            Err(e) => return eprintln!("lekk: follow {host}: {e}"),
        };
        let Some(out) = child.stdout.take() else { return };
        watched.insert(host.to_owned(), child);
        drop(watched);
        let (d, host) = (self.clone(), host.to_owned());
        thread::spawn(move || {
            // ponytail: messages sent before the stream subscribes come from this one list call.
            d.sync_machine(&host);
            for line in io::BufReader::new(out).lines().map_while(Result::ok) {
                let Ok(event) = serde_json::from_str::<Value>(&line) else { continue };
                if event["event"] == "task_message" {
                    d.import_remote(&host, &event["message"]);
                }
            }
            if let Some(mut child) = d.machine_watch.lock().unwrap().remove(&host) {
                let _ = child.wait();
            }
            let active = d.store.lock().unwrap().remote_tasks().unwrap_or_default()
                .iter().any(|t| split_host(&t.worker).is_some_and(|(h, _)| h == host));
            if active {
                // ponytail: fixed pause before one reconnect per drop; a backoff when links flap.
                thread::sleep(Duration::from_secs(5));
                d.watch_machine(&host);
            }
        });
    }

    /// Import messages for this Mac's coordinators that the machine stored while nobody followed it.
    fn sync_machine(&self, host: &str) {
        let tasks = self.store.lock().unwrap().remote_tasks().unwrap_or_default();
        let mut coordinators: Vec<_> = tasks.iter()
            .filter(|t| split_host(&t.worker).is_some_and(|(h, _)| h == host))
            .map(|t| t.coordinator.clone()).collect();
        coordinators.dedup();
        for coordinator in coordinators {
            match lekk_on(host, &["task", "--as", &peer(&coordinator), "list", "--messages"]) {
                Ok(v) => {
                    v["messages"].as_array().into_iter().flatten().rev().for_each(|m| self.import_remote(host, m));
                    self.close_stopped(host, &v);
                }
                Err(e) => eprintln!("lekk: sync {host}: {e}"),
            }
        }
    }

    /// Close local tasks whose worker on `host` exited without reporting done.
    fn close_stopped(&self, host: &str, list: &Value) {
        let stopped = list["tasks"].as_array().into_iter().flatten()
            .filter(|t| matches!(t["status"].as_str(), Some("stopped" | "failed")))
            .filter_map(|t| t["task_id"].as_str());
        let mut changed = false;
        for id in stopped {
            changed |= self.store.lock().unwrap().stop_remote_task(id).unwrap_or(false);
        }
        if changed {
            self.broadcast(&json!({"event":"tasks_changed","agent_id":""}));
            self.stop_idle_watch(host);
        }
    }

    /// Store a worker's message from `host` for its coordinator here, and deliver it.
    fn import_remote(&self, host: &str, m: &Value) {
        let text = |k: &str| m[k].as_str().unwrap_or_default().to_owned();
        let (Some(remote_id), Some(to)) = (m["message_id"].as_i64(), text("to").strip_prefix("peer:").map(str::to_owned))
        else { return };
        let worker = format!("{host}:{}", text("from"));
        let imported = {
            let store = self.store.lock().unwrap();
            let Ok(Some(task)) = store.task(&text("task_id")) else { return };
            if task.worker != worker || task.coordinator != to {
                return;
            }
            store.import_task_message(&TaskMessage {
                id: 0, task_id: Some(task.id), sender: worker, recipient: to, kind: text("kind"),
                body: text("text"), reply_to: m["reply_to"].as_i64(), delivered: false,
            }, remote_id)
        };
        match imported {
            Ok(Some(msg)) => {
                self.publish_task_message(&msg);
                self.flush_queue(&msg.recipient);
                if msg.kind == "done" {
                    self.stop_idle_watch(host);
                }
            }
            Ok(None) => {}
            Err(e) => eprintln!("lekk: import from {host}: {e}"),
        }
    }

    /// End the event stream of `host` when it has no active task left.
    fn stop_idle_watch(&self, host: &str) {
        let active = self.store.lock().unwrap().remote_tasks().unwrap_or_default()
            .iter().any(|t| split_host(&t.worker).is_some_and(|(h, _)| h == host));
        if !active {
            if let Some(child) = self.machine_watch.lock().unwrap().get_mut(host) {
                let _ = child.kill();
            }
        }
    }
}

/// Running `lekk events follow` per machine.
pub(super) type MachineWatch = Mutex<HashMap<String, Child>>;

#[cfg(test)]
mod tests {
    #[test]
    fn worker_ids_split_into_machine_and_id() {
        assert_eq!(super::split_host("devbox:worker-1"), Some(("devbox", "worker-1")));
        assert_eq!(super::split_host("devbox:/src/app"), Some(("devbox", "/src/app")));
        assert_eq!(super::split_host("/local/path"), None);
        assert_eq!(super::split_host("peer:boss"), None);
        assert_eq!(super::split_host("-oProxy=x:y"), None);
        assert_eq!(super::split_host("worker-1"), None);
    }
}
