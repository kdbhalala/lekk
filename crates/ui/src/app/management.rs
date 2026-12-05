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
    ProjectAdd { text: String, busy: bool, error: String },
    ProjectSetup { repo: String, text: String, busy: bool, error: String },
    WorktreeCreate { repo: String, text: String, busy: bool, error: String },
    WorktreeRemove { path: String, branch: String, archive: bool, busy: bool, error: String },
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
    Automations(Box<super::automations::AutoForm>),
    /// Open issues for a project, and a filter typed over them.
    Issues { repo: String, list: Vec<Value>, notes: Vec<String>, filter: String, busy: bool, error: String },
    Cleanup {
        repo: String,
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
    pub(super) fn open_project_dialog(&mut self, window: &mut gpui::Window, cx: &mut Context<Self>) {
        self.dialog = Some(Dialog::ProjectAdd { text: String::new(), busy: false, error: String::new() });
        window.focus(&self.focus, cx);
        cx.notify();
    }

    pub(super) fn open_worktree_dialog(&mut self, repo: String, window: &mut gpui::Window, cx: &mut Context<Self>) {
        self.dialog = Some(Dialog::WorktreeCreate { repo, text: String::new(), busy: false, error: String::new() });
        window.focus(&self.focus, cx);
        cx.notify();
    }

    pub(super) fn open_setup_dialog(&mut self, repo: String, window: &mut gpui::Window, cx: &mut Context<Self>) {
        window.focus(&self.focus, cx);
        self.call(json!({"cmd":"project_setup","repo":repo}), cx, move |v, reply, cx| {
            match reply {
                Ok(reply) => v.dialog = Some(Dialog::ProjectSetup {
                    repo, text: reply["command"].as_str().unwrap_or_default().into(),
                    busy: false, error: String::new(),
                }),
                Err(e) => v.error = Some(e),
            }
            cx.notify();
        });
    }

    pub(super) fn submit_workspace_dialog(&mut self, cx: &mut Context<Self>) {
        let Some(dialog) = &mut self.dialog else { return };
        let (request, busy, error) = match dialog {
            Dialog::ProjectSetup { repo, text, busy, error } => {
                (json!({"cmd":"project_setup","repo":repo,"command":text}), busy, error)
            }
            Dialog::ProjectAdd { text, busy, error } => {
                (json!({"cmd":"project_add","repo":text.trim()}), busy, error)
            }
            Dialog::WorktreeCreate { repo, text, busy, error } => {
                (json!({"cmd":"worktree_create","repo":repo,"branch":text.trim()}), busy, error)
            }
            Dialog::WorktreeRemove { path, archive, busy, error, .. } => {
                let cmd = if *archive { "worktree_archive" } else { "workspace_remove" };
                (json!({"cmd":cmd,"worktree":path}), busy, error)
            }
            _ => return,
        };
        if *busy { return; }
        *busy = true;
        error.clear();
        self.call(request, cx, |v, reply, cx| {
            match (&mut v.dialog, reply) {
                (Some(Dialog::ProjectSetup { busy, error, .. } | Dialog::ProjectAdd { busy, error, .. } | Dialog::WorktreeCreate { busy, error, .. }
                    | Dialog::WorktreeRemove { busy, error, .. }), Err(e)) => {
                    *busy = false;
                    *error = e;
                }
                (_, Ok(_)) => {
                    v.dialog = None;
                    v.refresh(cx);
                }
                _ => {}
            }
            cx.notify();
        });
        cx.notify();
    }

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

    pub(super) fn cleanup_preview(&mut self, repo: String, cx: &mut Context<Self>) {
        let req = json!({"cmd":"project_cleanup","repo":repo});
        self.dialog = Some(Dialog::Cleanup {
            repo,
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
        let Some(Dialog::Cleanup { busy, repo, agents, .. }) = &mut self.dialog else { return };
        if *busy {
            return;
        }
        *busy = true;
        let worktrees: Vec<_> = agents.iter().filter_map(|a| a["id"].as_str())
            .map(ui::machines::untagged).collect();
        let req = json!({"cmd":"project_cleanup","repo":repo,"worktrees":worktrees});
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
            Dialog::ProjectSetup { text, busy, error, .. } => {
                box_ = box_.child(theme::title("Worktree setup command"))
                    .child(theme::hint("Runs in a terminal in each new worktree. Leave blank to skip setup."))
                    .child(theme::field(text, "Command, such as npm install", true).font_family(theme::MONO))
                    .when(!error.is_empty(), |d| d.child(div().text_color(c(theme::RED)).child(error.clone())));
                action = Some(theme::primary(if *busy { "Saving…" } else { "Save" }).id("setup-save")
                    .on_click(cx.listener(|v, _, _, cx| v.submit_workspace_dialog(cx))));
            }
            Dialog::ProjectAdd { text, busy, error } | Dialog::WorktreeCreate { text, busy, error, .. } => {
                let (title, placeholder, label, detail) = match self.dialog.as_ref()? {
                    Dialog::WorktreeCreate { repo, .. } => (
                        "New worktree", "Branch name", "Create worktree",
                        self.worktrees.iter().find(|w| &w.path == repo)
                            .map_or(String::new(), |w| format!("Base branch · {}", w.label())),
                    ),
                    _ => ("Add project", "/path/to/repository", "Add project",
                        if self.machines.is_empty() { String::new() } else { "For a remote machine, enter host:/path.".into() }),
                };
                box_ = box_.child(theme::title(title))
                    .child(div().flex().gap_2()
                        .child(theme::field(text, placeholder, true).flex_1().min_w_0().truncate())
                        .when(matches!(self.dialog, Some(Dialog::ProjectAdd { .. })), |d| {
                            d.child(button("Choose…").id("choose-project").on_click(cx.listener(|_, _, _, cx| {
                                Self::choose_repo(cx, |v, path, cx| {
                                    if let Some(Dialog::ProjectAdd { text, error, .. }) = &mut v.dialog {
                                        *text = path;
                                        error.clear();
                                        cx.notify();
                                    }
                                });
                            })))
                        }))
                    .when(!detail.is_empty(), |d| d.child(theme::hint(detail)))
                    .when(!error.is_empty(), |d| d.child(div().text_color(c(theme::RED)).child(error.clone())));
                action = Some(theme::primary(if *busy { "Working…" } else { label }).id("workspace-confirm")
                    .on_click(cx.listener(|v, _, _, cx| v.submit_workspace_dialog(cx))));
            }
            Dialog::WorktreeRemove { branch, archive, busy, error, .. } => {
                let action_name = if *archive { "Archive" } else { "Remove" };
                box_ = box_.child(theme::title(&format!("{action_name} {branch}?")))
                    .child(theme::hint(if *archive {
                        "Git removes the worktree folder if it is clean and merged. The branch stays."
                    } else { "Git removes the worktree folder and keeps its branch." }))
                    .when(!error.is_empty(), |d| d.child(div().text_color(c(theme::RED)).child(error.clone())));
                action = Some(danger(if *busy { "Removing…" } else if *archive { "Archive worktree" } else { "Remove worktree" }).id("workspace-remove-confirm")
                    .on_click(cx.listener(|v, _, _, cx| v.submit_workspace_dialog(cx))));
            }
            Dialog::Rename { id, text } => {
                let terminal = self.agents.iter().any(|row| &row.id == id && row.is_terminal());
                box_ = box_
                    .child(theme::title(if terminal { "Rename terminal" } else { "Rename agent" }))
                    .child(theme::field(text, if terminal { "Terminal name" } else { "Agent name" }, true))
                    .when(terminal, |d| d.child(theme::hint("Leave blank to use the automatic name.")));
                action = Some(theme::primary("Rename").id("rename-confirm").on_click(
                    cx.listener(|v, _, _, cx| v.rename(cx)),
                ));
            }
            Dialog::Close { id, error } => {
                let row = self.agents.iter().find(|a| &a.id == id);
                let name = row.map_or(id.as_str(), |a| a.label());
                let terminal = row.is_some_and(|a| a.is_terminal());
                box_ = box_
                    .child(theme::title(&format!("Close {name}?")))
                    .child(theme::hint(if terminal { "This stops the terminal and its shells." } else { "This stops the agent and its shells." }))
                    .when(!error.is_empty(), |d| d.child(div().text_color(c(theme::RED)).child(error.clone())));
                action = Some(danger(if terminal { "Close terminal" } else { "Close agent" }).id("close-confirm").on_click(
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
            Dialog::Issues { list, notes, filter, busy, error, .. } => {
                box_ = box_.w(px(640.)).child(self.issues_body(list, notes, filter, *busy, error, cx));
            }
            Dialog::Automations(f) => {
                box_ = box_.w(px(640.)).max_h(px(620.)).child(self.automations_body(f, cx));
                cancel = "Done";
                action = Some(theme::primary("Add automation").id("auto-add").on_click(cx.listener(|v, _, _, cx| v.add_automation(cx))));
            }
            Dialog::Cleanup { agents, busy, error, .. } => {
                box_ = box_
                    .child(theme::title("Clean up merged worktrees"))
                    .child(theme::hint("Removes clean, merged worktree folders in this project and keeps their branches."))
                    .when(!error.is_empty(), |d| d.child(div().text_color(c(theme::RED)).child(error.clone())));
                let mut list = div().id("cleanup-candidates").max_h(px(280.)).overflow_y_scroll();
                for a in agents {
                    list = list.child(div().py_1().border_b_1().border_color(c(theme::BORDER))
                        .truncate().font_family(theme::MONO)
                        .child(a["branch"].as_str().unwrap_or("").to_owned()));
                }
                box_ = box_.child(list);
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
