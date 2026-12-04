use super::{
    theme::{self, button, c},
    Lekk,
};
use gpui::{div, prelude::*, px, Context, Div, MouseButton};
use serde_json::{json, Value};

pub(super) enum Dialog {
    AgentMenu,
    ProjectMenu,
    Remove {
        id: String,
        branch: String,
        delete: bool,
        dirty: bool,
        error: String,
        busy: bool,
    },
    Cleanup {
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

    fn cleanup_preview(&mut self, cx: &mut Context<Self>) {
        self.dialog = Some(Dialog::Cleanup {
            agents: vec![],
            busy: true,
            error: String::new(),
        });
        self.call(json!({"cmd":"cleanup_preview"}), cx, |v, r, cx| {
            if let Some(Dialog::Cleanup {
                agents,
                busy,
                error,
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
        match self.dialog.as_ref()? {
            Dialog::AgentMenu => {
                box_ = box_.child(theme::title("Agent actions")).child(button("Remove worktree…").id("remove-menu").on_click(
                    cx.listener(|v, _, _, cx| {
                        if let Some(a) = v.selected_agent() {
                            v.dialog = Some(Dialog::Remove {
                                id: a.id.clone(),
                                branch: a.branch.clone(),
                                delete: false,
                                dirty: false,
                                error: String::new(),
                                busy: false,
                            });
                            cx.notify();
                        }
                    }),
                ));
            }
            Dialog::ProjectMenu => {
                box_ = box_.child(theme::title("Project actions")).child(
                    button("Clean up merged worktrees…")
                        .id("cleanup-menu")
                        .on_click(cx.listener(|v, _, _, cx| v.cleanup_preview(cx))),
                )
            }
            Dialog::Remove {
                branch,
                id,
                delete,
                dirty,
                error,
                busy,
            } => {
                box_ = box_
                    .child(theme::title(&format!(
                        "Remove worktree for {}?",
                        if branch.is_empty() { id } else { branch }
                    )))
                    .child(
                        button(if *delete {
                            "☑ Delete branch"
                        } else {
                            "☐ Delete branch"
                        })
                        .id("delete-branch")
                        .on_click(cx.listener(|v, _, _, cx| {
                            if let Some(Dialog::Remove { delete, dirty, .. }) = &mut v.dialog {
                                *delete = !*delete;
                                *dirty = false;
                                cx.notify();
                            }
                        })),
                    )
                    .when(!error.is_empty(), |d| {
                        d.child(div().text_color(c(theme::RED)).child(error.clone()))
                    })
                    .when(!busy, |d| {
                        d.child(
                            button(if *dirty {
                                "Remove anyway"
                            } else {
                                "Remove worktree"
                            })
                            .when(*dirty, |d| d.text_color(c(theme::RED)))
                            .id("remove-confirm")
                            .on_click(cx.listener(|v, _, _, cx| v.remove(cx))),
                        )
                    });
            }
            Dialog::Cleanup {
                agents,
                busy,
                error,
            } => {
                box_ = box_
                    .child(theme::title("Clean up merged worktrees across all projects"))
                    .child(error.clone());
                for a in agents {
                    box_ = box_.child(format!(
                        "{} · {} · {}",
                        a["id"].as_str().unwrap_or(""),
                        a["branch"].as_str().unwrap_or(""),
                        a["reason"].as_str().unwrap_or("")
                    ));
                }
                if *busy {
                    box_ = box_.child("Checking…");
                } else if agents.is_empty() {
                    box_ = box_.child(theme::hint("No eligible worktrees. Only clean, merged worktrees are removed."));
                } else {
                    box_ = box_.child(
                        button("Remove worktrees and branches")
                            .id("cleanup-confirm")
                            .on_click(cx.listener(|v, _, _, cx| {
                                if let Some(Dialog::Cleanup { busy, .. }) = &mut v.dialog {
                                    if *busy {
                                        return;
                                    }
                                    *busy = true;
                                }
                                v.call(json!({"cmd":"cleanup_run"}), cx, |v, r, cx| {
                                    match r {
                                        Ok(_) => {
                                            v.dialog = None;
                                            v.refresh(cx);
                                        }
                                        Err(e) => {
                                            if let Some(Dialog::Cleanup { busy, error, .. }) =
                                                &mut v.dialog
                                            {
                                                *busy = false;
                                                *error = e;
                                            }
                                        }
                                    }
                                    cx.notify();
                                });
                                cx.notify();
                            })),
                    );
                }
            }
        }
        Some(overlay(box_.child(super::settings::footer(
            String::new(),
            button("Cancel")
                .id("dismiss")
                .on_click(cx.listener(|v, _, _, cx| {
                    v.dialog = None;
                    cx.notify();
                })),
        ))))
    }
}
