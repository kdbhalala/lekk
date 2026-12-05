use super::{
    theme::{self, button, c},
    Lekk,
};
use gpui::{div, prelude::*, px, Context, Div, MouseButton};
use serde_json::{json, Value};

pub(super) enum Dialog {
    /// A new remote machine: an ssh host alias, and why it was refused.
    AddMachine {
        text: String,
        error: String,
    },
    Rename {
        id: String,
        text: String,
    },
    Close {
        id: String,
        error: String,
    },
    /// Saved shell commands for one project. Tab moves between the two fields.
    Quick {
        repo: String,
        name: String,
        command: String,
        on_command: bool,
    },
    Remove {
        id: String,
        branch: String,
        delete: bool,
        dirty: bool,
        error: String,
        busy: bool,
    },
    Cleanup {
        /// The machine whose worktrees are cleaned. `None` is this Mac.
        machine: Option<String>,
        agents: Vec<Value>,
        busy: bool,
        error: String,
    },
}

pub(super) fn overlay(card: Div) -> Div {
    div()
        .absolute()
        .size_full()
        .top_0()
        .left_0()
        .flex()
        .items_center()
        .justify_center()
        .bg(gpui::rgba(0x00000099))
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
        .child(card)
}
pub(super) fn card() -> Div {
    div()
        .w(px(520.))
        .max_h(px(560.))
        .p_4()
        .flex()
        .flex_col()
        .gap_2()
        .rounded_md()
        .border_1()
        .border_color(c(theme::BORDER))
        .bg(c(theme::PANEL))
}

impl Lekk {
    pub(super) fn check_ports(&mut self, cx: &mut Context<Self>) {
        self.offline_ports.clear();
        self.port_request += 1;
        let request = self.port_request;
        let Some(a) = self.selected_agent().filter(|a| !a.ports.is_empty()) else {
            return;
        };
        self.call(json!({"cmd":"ports","id":a.id}), cx, move |v, r, cx| {
            if request == v.port_request {
                if let Ok(r) = r {
                    v.offline_ports = r["ports"]
                        .as_array()
                        .into_iter()
                        .flatten()
                        .filter(|p| p["listening"] == false)
                        .filter_map(|p| u16::try_from(p["port"].as_u64()?).ok())
                        .collect();
                    cx.notify();
                }
            }
        });
    }

    pub(super) fn cleanup_preview(&mut self, machine: Option<String>, cx: &mut Context<Self>) {
        let req = json!({"cmd":"cleanup_preview","machine":machine});
        self.dialog = Some(Dialog::Cleanup {
            machine,
            agents: vec![],
            busy: true,
            error: String::new(),
        });
        self.call(req, cx, |v, r, cx| {
            if let Some(Dialog::Cleanup {
                agents,
                busy,
                error,
                ..
            }) = &mut v.dialog
            {
                *busy = false;
                match r {
                    Ok(r) => *agents = r["agents"].as_array().cloned().unwrap_or_default(),
                    Err(e) => *error = e,
                }
                cx.notify();
            }
        });
        cx.notify();
    }

    fn cleanup_run(&mut self, cx: &mut Context<Self>) {
        let Some(Dialog::Cleanup { busy, machine, .. }) = &mut self.dialog else { return };
        if *busy {
            return;
        }
        *busy = true;
        let req = json!({"cmd":"cleanup_run","machine":machine});
        self.call(req, cx, |v, r, cx| {
            match r {
                Ok(_) => {
                    v.dialog = None;
                    v.refresh(cx);
                }
                Err(e) => {
                    if let Some(Dialog::Cleanup { busy, error, .. }) = &mut v.dialog {
                        *busy = false;
                        *error = e;
                    }
                }
            }
            cx.notify();
        });
        cx.notify();
    }

    fn remove(&mut self, cx: &mut Context<Self>) {
        let Some(Dialog::Remove {
            id,
            delete,
            dirty,
            busy,
            ..
        }) = &mut self.dialog
        else {
            return;
        };
        if *busy {
            return;
        }
        *busy = true;
        let req = json!({"cmd":"worktree_remove","id":id,"delete_branch":delete,"force":dirty});
        let target = id.clone();
        self.call(req, cx, move |v, r, cx| {
            if let Some(Dialog::Remove {
                id,
                busy,
                dirty,
                error,
                ..
            }) = &mut v.dialog
            {
                if *id != target {
                    return;
                }
                *busy = false;
                match r {
                    Ok(_) => {
                        v.dialog = None;
                        v.refresh(cx);
                    }
                    Err(e) => {
                        *dirty = e.contains("worktree has uncommitted changes");
                        *error = e;
                    }
                }
                cx.notify();
            }
        });
        cx.notify();
    }

    pub(super) fn dialog_panel(&self, cx: &mut Context<Self>) -> Option<Div> {
        let mut box_ = card();
        let mut action = None;
        let mut cancel = "Cancel";
        match self.dialog.as_ref()? {
            Dialog::AddMachine { text, error } => {
                box_ = box_
                    .child(theme::title("Add machine"))
                    .child(theme::hint("A host alias from ~/.ssh/config. Lekk must be installed there. Lekk signs in with your ssh agent and stores no passwords."))
                    .child(theme::field(text, "Host alias, such as devbox", true))
                    .when(!error.is_empty(), |d| d.child(div().text_color(c(theme::RED)).child(error.clone())));
                action = Some(theme::primary("Add").id("add-machine-confirm").on_click(
                    cx.listener(|v, _, _, cx| v.add_machine(cx)),
                ));
            }
            Dialog::Rename { text, .. } => {
                box_ = box_
                    .child(theme::title("Rename agent"))
                    .child(theme::field(text, "Agent name", true));
                action = Some(theme::primary("Rename").id("rename-confirm").on_click(
                    cx.listener(|v, _, _, cx| v.rename(cx)),
                ));
            }
            Dialog::Close { id, error } => {
                let name = self.agents.iter().find(|a| &a.id == id).map_or(id.as_str(), |a| a.label());
                box_ = box_
                    .child(theme::title(&format!("Close {name}?")))
                    .child(theme::hint("This stops the agent and its shells. Its worktree and branch stay on disk."))
                    .when(!error.is_empty(), |d| d.child(div().text_color(c(theme::RED)).child(error.clone())));
                action = Some(danger("Close agent").id("close-confirm").on_click(
                    cx.listener(|v, _, _, cx| v.close_agent(cx)),
                ));
            }
            Dialog::Quick { repo, name, command, on_command } => {
                let saved = self.quick_commands(repo);
                box_ = box_
                    .child(theme::title("Quick commands"))
                    .child(theme::hint("Run one from the project menu. It runs in a new shell under the selected agent."));
                for (i, (label, cmd)) in saved.iter().enumerate() {
                    let (run_repo, run_cmd, del_repo) = (repo.clone(), cmd.clone(), repo.clone());
                    box_ = box_.child(div().flex().items_center().gap_2().py_1().border_b_1().border_color(c(theme::BORDER))
                        .child(div().flex_shrink_0().font_weight(gpui::FontWeight::SEMIBOLD).child(label.clone()))
                        .child(div().flex_1().min_w_0().truncate().font_family(theme::MONO).text_xs()
                            .text_color(c(theme::MUTED)).child(cmd.clone()))
                        .child(theme::ghost("Run").id(("quick-run", i))
                            .on_click(cx.listener(move |v, _, w, cx| v.run_quick(&run_repo, run_cmd.clone(), w, cx))))
                        .child(theme::ghost("Delete").id(("quick-del", i))
                            .on_click(cx.listener(move |v, _, _, cx| {
                                let mut list = v.quick_commands(&del_repo);
                                list.remove(i);
                                v.save_quick(&del_repo, list, cx);
                            }))));
                }
                let pick = |on: bool| cx.listener(move |v, _: &gpui::MouseDownEvent, _, cx| {
                    if let Some(Dialog::Quick { on_command, .. }) = &mut v.dialog {
                        *on_command = on;
                        cx.notify();
                    }
                });
                box_ = box_.child(div().flex().gap_2().pt_2()
                    .child(theme::field(name, "Name, such as Test", !*on_command).id("quick-name").w(px(160.))
                        .on_mouse_down(MouseButton::Left, pick(false)))
                    .child(theme::field(command, "Command, such as cargo test", *on_command).id("quick-command")
                        .flex_1().min_w_0().font_family(theme::MONO).on_mouse_down(MouseButton::Left, pick(true))));
                cancel = "Done";
                action = Some(theme::primary("Add").id("quick-add").on_click(cx.listener(|v, _, _, cx| v.add_quick(cx))));
            }
            Dialog::Remove { branch, id, delete, dirty, error, busy } => {
                box_ = box_
                    .child(theme::title(&format!("Remove worktree for {}?", if branch.is_empty() { id } else { branch })))
                    .child(theme::hint("This deletes the worktree folder. Uncommitted work in it is lost."))
                    .child(theme::row("Also delete the branch", theme::toggle(*delete).id("delete-branch")
                        .on_click(cx.listener(|v, _, _, cx| {
                            if let Some(Dialog::Remove { delete, dirty, .. }) = &mut v.dialog {
                                *delete = !*delete;
                                *dirty = false;
                                cx.notify();
                            }
                        }))))
                    .when(!error.is_empty(), |d| d.child(div().text_color(c(theme::RED)).child(error.clone())));
                let label = match (*busy, *dirty) {
                    (true, _) => "Removing…",
                    (false, true) => "Remove anyway",
                    (false, false) => "Remove worktree",
                };
                action = Some(danger(label).id("remove-confirm").when(*busy, |d| d.opacity(0.6))
                    .on_click(cx.listener(|v, _, _, cx| v.remove(cx))));
            }
            Dialog::Cleanup { machine, agents, busy, error } => {
                let place = machine.as_ref().map_or(String::new(), |m| format!(" on {m}"));
                box_ = box_
                    .child(theme::title("Clean up merged worktrees"))
                    .child(theme::hint(format!("Removes clean worktrees whose branch is merged, in every project{place}, with their branches.")))
                    .when(!error.is_empty(), |d| d.child(div().text_color(c(theme::RED)).child(error.clone())));
                for a in agents {
                    box_ = box_.child(div().flex().gap_2().py_1().border_b_1().border_color(c(theme::BORDER))
                        .child(div().font_weight(gpui::FontWeight::SEMIBOLD).child(a["id"].as_str().unwrap_or("").to_owned()))
                        .child(div().flex_1().min_w_0().truncate().font_family(theme::MONO).text_xs().text_color(c(theme::MUTED))
                            .child(a["branch"].as_str().unwrap_or("").to_owned()))
                        .child(theme::hint(a["reason"].as_str().unwrap_or("").to_owned())));
                }
                if *busy && agents.is_empty() {
                    box_ = box_.child(theme::hint("Checking…"));
                } else if agents.is_empty() {
                    box_ = box_.child("Nothing to clean up right now.");
                    cancel = "Close";
                } else {
                    let label = if *busy { "Removing…".to_owned() } else { format!("Remove {}", agents.len()) };
                    action = Some(danger(&label).id("cleanup-confirm").when(*busy, |d| d.opacity(0.6))
                        .on_click(cx.listener(|v, _, _, cx| v.cleanup_run(cx))));
                }
            }
        }
        let buttons = div()
            .flex()
            .gap_2()
            .child(button(cancel).id("dismiss").on_click(cx.listener(|v, _, _, cx| {
                v.dialog = None;
                cx.notify();
            })))
            .children(action);
        Some(overlay(box_.child(super::settings::footer(String::new(), buttons))))
    }
}

/// A red action button for something that cannot be undone.
pub(super) fn danger(label: &str) -> Div {
    theme::primary(label).bg(c(theme::RED)).border_color(c(theme::RED))
}
