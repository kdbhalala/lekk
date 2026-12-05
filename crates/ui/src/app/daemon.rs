//! Talking to the daemon: requests, the refresh, first tasks, and pushed events.

use super::*;

impl Lekk {
    /// Send one request on a background thread. `done` runs on the UI thread with the reply.
    /// A request for a remote agent or path goes to that machine's forwarded socket.
    pub(super) fn call(
        &self,
        mut req: Value,
        cx: &mut Context<Self>,
        done: impl FnOnce(&mut Self, Result<Value, String>, &mut Context<Self>) + 'static,
    ) {
        let target = match ui::machines::route(&mut req, &self.machine_hosts()) {
            None => Ok((self.sock.clone(), None)),
            Some(host) => match self.machines.iter().find(|m| m.host == host) {
                Some(m) if m.state == ui::machines::State::Connected => Ok((m.sock.clone(), Some(host))),
                _ => Err(format!("{host} is not connected")),
            },
        };
        cx.spawn(async move |view, cx| {
            let reply = match target {
                Err(e) => Err(e),
                Ok((sock, host)) => {
                    let io_reply = cx
                        .background_executor()
                        .spawn(async move { ipc::request(&sock, &req) })
                        .await;
                    match io_reply {
                        Ok(mut v) if v["ok"] == true => {
                            if let Some(host) = &host {
                                ui::machines::tag(&mut v, host);
                            }
                            Ok(v)
                        }
                        Ok(v) => Err(v["error"].as_str().unwrap_or("request failed").to_string()),
                        Err(e) => Err(daemon_error(&e)),
                    }
                }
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

    /// Reload the agent list from this Mac and from each connected machine.
    pub(crate) fn refresh(&mut self, cx: &mut Context<Self>) {
        self.load_tasks(cx);
        self.call(json!({"cmd": "list"}), cx, |v, reply, cx| {
            match reply {
                Ok(r) => {
                    v.daemon_rss = r["rss"].as_u64();
                    v.welcome.agents_loaded = true;
                    v.replace_agents(None, &r, cx);
                }
                Err(e) => v.error = Some(e),
            }
            cx.notify();
        });
        for m in self.machines.iter().filter(|m| m.state == ui::machines::State::Connected) {
            let (sock, host) = (m.sock.clone(), m.host.clone());
            cx.spawn(async move |view, cx| {
                let reply = cx.background_executor()
                    .spawn(async move { ipc::request(&sock, &json!({"cmd": "list"})) })
                    .await;
                let _ = view.update(cx, |v, cx| match reply {
                    Ok(mut r) if r["ok"] == true => {
                        ui::machines::tag(&mut r, &host);
                        v.replace_agents(Some(&host), &r, cx);
                        cx.notify();
                    }
                    _ => {}
                });
            })
            .detach();
        }
    }

    pub(super) fn refresh_select(&mut self, id: String, window: gpui::AnyWindowHandle, cx: &mut Context<Self>) {
        let host = ui::machines::host_of(&id).map(str::to_owned);
        self.call(json!({"cmd":"list","machine":host}), cx, move |v, reply, cx| {
            match reply {
                Ok(reply) => {
                    v.replace_agents(host.as_deref(), &reply, cx);
                    if let Some(path) = v.agents.iter().find(|a| a.id == id).map(|a| &a.worktree) {
                        v.collapsed_worktrees.remove(path);
                    }
                    v.select(id.clone(), cx);
                    if v.selected.as_ref() == Some(&id) {
                        let focus = if v.tab == Tab::Terminal { v.term_focus.clone() } else { v.prompt_focus.clone() };
                        let _ = window.update(cx, |_, window, cx| window.focus(&focus, cx));
                    }
                }
                Err(e) => v.error = Some(e),
            }
            cx.notify();
        });
    }

    /// Swap in the agents of one machine (`None` is this Mac) from a `list` reply.
    fn replace_agents(&mut self, host: Option<&str>, reply: &Value, cx: &mut Context<Self>) {
        if host.is_some_and(|host| !self.machines.iter().any(|m|
            m.host == host && m.state == ui::machines::State::Connected)) {
            return;
        }
        self.agents.retain(|a| ui::machines::host_of(&a.id) != host);
        self.agents.extend(parse_agents(reply));
        self.worktrees.retain(|w| ui::machines::host_of(&w.repo) != host);
        self.worktrees.extend(ui::agents::parse_worktrees(reply));
        alerts::badge(&self.agents);
        for id in self.agents.iter().map(|a| a.id.clone()).collect::<Vec<_>>() {
            self.screen(id, cx);
        }
        if self.selected.as_ref().is_some_and(|id| ui::machines::host_of(id) == host
            && ui::machines::untagged(id).starts_with("worktree/") && self.selected_worktree().is_none()) {
            self.selected = None;
        }
        if self.selected.is_none() {
            if let Some(id) = step(&self.agents, None, 0).or_else(|| self.worktrees.iter().find(|w| w.main()).map(|w| w.id())) {
                self.select(id, cx);
            }
        }
    }

    pub(super) fn on_push(&mut self, push: Push, cx: &mut Context<Self>) {
        match push {
            Push::Settings(value) => {
                self.preferences = value;
                self.welcome.settings_loaded = true;
                self.sync_machines(cx);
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
                if !self.agents.iter().any(|a| a.id == agent_id) {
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
            Push::Tasks => self.load_tasks(cx),
            Push::AgentDone { .. }
            | Push::Hibernated { .. }
            | Push::Changed { .. } => self.refresh(cx),
            Push::Status { agent } => match self.agents.iter_mut().find(|a| a.id == agent.id) {
                Some(row) => {
                    if !row.needs_input() && agent.needs_input() {
                        alerts::waiting(&agent, self.selected.as_ref() == Some(&agent.id), self.preferences["alert_sound"].as_bool().unwrap_or(false));
                    }
                    let ports_changed =
                        row.ports != agent.ports && self.selected.as_ref() == Some(&agent.id);
                    if row.status != agent.status && self.selected.as_ref() != Some(&agent.id) {
                        self.unread.insert(agent.id.clone());
                    }
                    *row = *agent;
                    if ports_changed {
                        self.check_ports(cx);
                    }
                    alerts::badge(&self.agents);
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
                if self.selected.as_deref() == Some(agent_id.as_str())
                    || self.selected_worktree_path().is_some_and(|path| self.agents.iter().any(|a| a.id == agent_id && a.worktree == path))
                {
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
