//! Talking to the daemon: requests, the refresh, first tasks, and pushed events.

use super::*;

impl Lekk {
    /// Send one request on a background thread. `done` runs on the UI thread with the reply.
    pub(super) fn call(
        &self,
        req: Value,
        cx: &mut Context<Self>,
        done: impl FnOnce(&mut Self, Result<Value, String>, &mut Context<Self>) + 'static,
    ) {
        let sock = self.sock.clone();
        cx.spawn(async move |view, cx| {
            let io_reply = cx
                .background_executor()
                .spawn(async move { ipc::request(&sock, &req) })
                .await;
            let reply = match io_reply {
                Ok(v) if v["ok"] == true => Ok(v),
                Ok(v) => Err(v["error"].as_str().unwrap_or("request failed").to_string()),
                Err(e) => Err(daemon_error(&e)),
            };
            let _ = view.update(cx, |v, cx| done(v, reply, cx));
        })
        .detach();
    }

    /// Show a failed reply in the header; ignore a good one.
    pub(super) fn report(&mut self, reply: Result<Value, String>, cx: &mut Context<Self>) {
        if let Err(e) = reply {
            self.error = Some(e);
            cx.notify();
        }
    }

    pub(super) fn refresh(&mut self, cx: &mut Context<Self>) {
        self.call(json!({"cmd": "list"}), cx, |v, reply, cx| {
            match reply {
                Ok(r) => {
                    v.agents = parse_agents(&r);
                    v.daemon_rss = r["rss"].as_u64();
                    v.welcome.agents_loaded = true;
                    alerts::badge(&v.agents);
                    for id in v.agents.iter().map(|a| a.id.clone()).collect::<Vec<_>>() {
                        v.screen(id, cx);
                    }
                    v.send_pending(cx);
                    if v.selected.is_none() {
                        if let Some(id) = step(&v.agents, None, 0) {
                            return v.select(id, cx);
                        }
                    }
                }
                Err(e) => v.error = Some(e),
            }
            cx.notify();
        });
    }

    /// Send each first task whose agent can now read it. A waiting agent shows a dialog first.
    pub(super) fn send_pending(&mut self, cx: &mut Context<Self>) {
        let ready: Vec<String> = self
            .agents
            .iter()
            .filter(|a| a.ready && a.status != "waiting" && self.pending.contains_key(&a.id))
            .map(|a| a.id.clone())
            .collect();
        for id in ready {
            if let Some(text) = self.pending.remove(&id) {
                let req = json!({"cmd": "prompt", "id": id, "text": text});
                self.call(req, cx, Self::report);
            }
        }
    }

    pub(super) fn on_push(&mut self, push: Push, cx: &mut Context<Self>) {
        match push {
            Push::Settings(value) => {
                self.preferences = value;
                self.welcome.settings_loaded = true;
            }
            Push::Chat { agent_id, messages, snapshot } => {
                if self.selected.as_ref() == Some(&agent_id) {
                    self.follow_chat();
                    if snapshot {
                        self.chat_snapshot += 1;
                        self.watermark = messages.last().map_or(0, |m| m.seq);
                        self.chat = messages;
                    } else {
                        merge(&mut self.chat, messages, self.watermark);
                    }
                }
            }
            Push::Output {
                agent_id,
                seq,
                data,
            } => {
                // An agent another client spawned shows up on its first output.
                // A pending first task also reloads, to see when Claude starts its session.
                if self.pending.contains_key(&agent_id)
                    || !self.agents.iter().any(|a| a.id == agent_id)
                {
                    self.refresh(cx);
                }
                self.mark_active(&agent_id);
                if let Some(command) = self.quick_pending.remove(&agent_id) {
                    self.call(json!({"cmd":"input","id":agent_id,"data":format!("{command}\r")}), cx, Self::report);
                }
                self.screen(agent_id, cx).live(seq, data.as_bytes());
            }
            Push::Removed { agent_id } => {
                self.comments.remove(&agent_id);
                self.screens.remove(&agent_id);
                self.pane_sizes.remove(&agent_id);
                self.agents.retain(|a| a.id != agent_id);
                if self.selected.as_ref() == Some(&agent_id) {
                    self.selected = None;
                    self.dialog = None;
                }
                self.layouts.remove(&agent_id);
                let gone = Pane::Term(agent_id);
                for (id, l) in &mut self.layouts {
                    if !l.retain(|p| p != &gone) {
                        *l = Layout::new(Pane::Term(id.clone()));
                    }
                }
                self.refresh(cx);
            }
            Push::PaneIdle { agent_id } => {
                if self.selected.as_ref() == Some(&agent_id) {
                    self.load_pr(cx);
                }
                self.refresh(cx);
            }
            Push::AgentDone { .. }
            | Push::Hibernated { .. }
            | Push::Changed { .. } => self.refresh(cx),
            Push::Status { agent } => match self.agents.iter_mut().find(|a| a.id == agent.id) {
                Some(row) => {
                    if row.status != "waiting" && agent.status == "waiting" {
                        alerts::waiting(&agent, self.selected.as_ref() == Some(&agent.id), self.preferences["alert_sound"].as_bool().unwrap_or(false));
                    }
                    let ports_changed =
                        row.ports != agent.ports && self.selected.as_ref() == Some(&agent.id);
                    if row.status != agent.status && self.selected.as_ref() != Some(&agent.id) {
                        self.unread.insert(agent.id.clone());
                    }
                    *row = agent;
                    if ports_changed {
                        self.check_ports(cx);
                    }
                    alerts::badge(&self.agents);
                    self.send_pending(cx);
                }
                None => self.refresh(cx),
            },
            // A resumed agent runs in a new pane: start a fresh screen from its scrollback.
            Push::Resumed { agent_id } => {
                self.screens.remove(&agent_id);
                let (rows, cols) = self
                    .pane_sizes
                    .get(&agent_id)
                    .copied()
                    .unwrap_or((self.rows, self.cols));
                let req = json!({"cmd": "resize", "id": agent_id, "rows": rows, "cols": cols});
                self.call(req, cx, |_, _, _| {});
                self.screen(agent_id, cx);
                self.refresh(cx);
            }
            Push::DiffReady { agent_id } => {
                if self.selected.as_deref() == Some(agent_id.as_str()) {
                    self.load_diff(cx);
                }
            }
            Push::Error { agent_id, message } => {
                self.error = Some(format!("{agent_id}: {message}"))
            }
        }
        cx.notify();
    }
}
