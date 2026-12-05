//! Remote machines: one ssh runner and one push stream per saved host alias, and their sidebar rows.

use gpui::{div, prelude::*, px, Context, FontWeight};
use ui::machines::{self, host_of, valid_host, State, Stop};

use super::management::Dialog;
use super::theme::{self, c};
use super::*;

pub(super) struct Machine {
    pub(super) host: String,
    pub(super) state: State,
    /// The local end of the forwarded daemon socket.
    pub(super) sock: PathBuf,
    stop: Stop,
}

impl Drop for Machine {
    fn drop(&mut self) {
        self.stop.stop();
    }
}

/// Dot colour and word for a machine state.
pub(super) fn state_look(state: &State) -> (u32, &'static str) {
    match state {
        State::Connected => (theme::GREEN, "Connected"),
        State::Connecting => (theme::AMBER, "Connecting…"),
        State::Failed(_) => (theme::RED, "Failed"),
    }
}

impl Lekk {
    /// Host aliases saved in the settings, in order.
    fn saved_machines(&self) -> Vec<String> {
        self.preferences["machines"].as_array().into_iter().flatten()
            .filter_map(|h| h.as_str().filter(|h| valid_host(h)).map(str::to_owned))
            .collect()
    }

    pub(super) fn machine_hosts(&self) -> Vec<String> {
        self.machines.iter().map(|m| m.host.clone()).collect()
    }

    /// Start a runner for each newly saved machine and stop the ones no longer saved.
    pub(super) fn sync_machines(&mut self, cx: &mut Context<Self>) {
        let wanted = self.saved_machines();
        self.machines.retain(|m| wanted.contains(&m.host));
        self.agents.retain(|a| host_of(&a.id).is_none_or(|h| wanted.iter().any(|w| w == h)));
        self.worktrees.retain(|w| host_of(&w.repo).is_none_or(|h| wanted.iter().any(|host| host == h)));
        if self.selected.as_deref().and_then(host_of).is_some_and(|host| !wanted.iter().any(|h| h == host)) {
            self.selected = None;
            self.refresh(cx);
        }
        for host in wanted {
            if self.machines.iter().any(|m| m.host == host) {
                continue;
            }
            // Next to the local socket, so the path stays short for Unix sockets.
            let sock = self.sock.with_file_name(format!("ssh-{host}.sock"));
            let stop = machines::run(host.clone(), sock.clone(), self.machine_tx.clone());
            self.machines.push(Machine { host, state: State::Connecting, sock, stop });
        }
        cx.notify();
    }

    /// A runner reported a new state for `host`.
    pub(super) fn on_machine(&mut self, host: String, state: State, cx: &mut Context<Self>) {
        let Some(m) = self.machines.iter_mut().find(|m| m.host == host) else { return };
        m.state = state.clone();
        let sock = m.sock.clone();
        match state {
            State::Connected => {
                let (tx, mut rx) = mpsc::unbounded();
                match ipc::subscribe(&sock, Some(host.clone()), tx) {
                    Ok(()) => cx.spawn(async move |view, cx| {
                        while let Some(push) = rx.next().await {
                            if view.update(cx, |v, cx| v.on_push(push, cx)).is_err() {
                                return;
                            }
                        }
                    }).detach(),
                    Err(e) => m.state = State::Failed(format!("forwarded socket: {e}")),
                }
                self.refresh(cx);
            }
            // Its agents cannot be reached until it reconnects.
            _ => {
                self.agents.retain(|a| host_of(&a.id) != Some(host.as_str()));
                self.worktrees.retain(|w| host_of(&w.repo) != Some(host.as_str()));
                if self.selected.as_deref().and_then(host_of) == Some(host.as_str()) {
                    self.selected = None;
                    self.refresh(cx);
                }
            }
        }
        cx.notify();
    }

    pub(super) fn open_add_machine(&mut self, cx: &mut Context<Self>) {
        self.dialog = Some(Dialog::AddMachine { text: String::new(), error: String::new() });
        cx.notify();
    }

    /// Save the host alias typed in the Add machine dialog. The settings push starts its runner.
    pub(super) fn add_machine(&mut self, cx: &mut Context<Self>) {
        let mut list = self.saved_machines();
        let Some(Dialog::AddMachine { text, error }) = &mut self.dialog else { return };
        let host = text.trim().to_owned();
        if !valid_host(&host) {
            *error = "Use a host alias from ~/.ssh/config: letters, digits, dot, dash and underscore.".into();
            return cx.notify();
        }
        if list.contains(&host) {
            *error = format!("{host} is already added.");
            return cx.notify();
        }
        list.push(host);
        self.dialog = None;
        self.save_preferences(json!({"machines": list}), cx);
    }

    pub(super) fn remove_machine(&mut self, host: &str, cx: &mut Context<Self>) {
        let list: Vec<String> = self.saved_machines().into_iter().filter(|h| h != host).collect();
        self.save_preferences(json!({"machines": list}), cx);
    }

    /// The sidebar header of a machine section: fold arrow, state dot, name, state and Remove.
    /// `None` is this Mac. Clicking the header folds or unfolds the section.
    pub(super) fn machine_header(&self, m: Option<&Machine>, cx: &mut Context<Self>) -> impl IntoElement {
        let (colour, word) = match m {
            Some(m) => state_look(&m.state),
            None if self.connected => (theme::GREEN, ""),
            None => (theme::RED, "Daemon not connected"),
        };
        let host = m.map_or(String::new(), |m| m.host.clone());
        let folded = self.collapsed.contains(&host);
        div()
            .flex()
            .flex_col()
            .pt_4()
            .child(
                div()
                    .id(format!("machine-{host}"))
                    .flex()
                    .items_center()
                    .gap_2()
                    .px_2()
                    .py_1()
                    .rounded_md()
                    .cursor_pointer()
                    .hover(|s| s.bg(c(theme::HOVER)))
                    .child(div().w(px(12.)).flex_shrink_0().text_color(c(theme::MUTED)).child(if folded { "▸" } else { "▾" }))
                    .child(div().size(px(8.)).flex_shrink_0().rounded_full().bg(c(colour)))
                    .child(div().flex_1().min_w_0().truncate().font_weight(FontWeight::SEMIBOLD)
                        .child(m.map_or("This Mac".to_owned(), |m| m.host.clone())))
                    .child(theme::hint(word).flex_shrink_0())
                    .when_some(m.map(|m| m.host.clone()), |d, remove| d.child(
                        theme::icon_button("×").id(format!("remove-machine-{remove}"))
                            .when(self.tips(), |d| theme::tip(d, "Remove machine"))
                            .on_click(cx.listener(move |v, _, _, cx| {
                                cx.stop_propagation();
                                v.remove_machine(&remove, cx);
                            })),
                    ))
                    .on_click(cx.listener(move |v, _, _, cx| {
                        if !v.collapsed.remove(&host) {
                            v.collapsed.insert(host.clone());
                        }
                        cx.notify();
                    })),
            )
            .when_some(m.and_then(|m| match &m.state {
                State::Failed(e) => Some(e.clone()),
                _ => None,
            }), |d, e| d.child(theme::hint(e).pl_6().text_color(c(theme::RED))))
    }
}
