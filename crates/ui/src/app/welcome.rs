use std::time::{SystemTime, UNIX_EPOCH};

use gpui::{div, prelude::*, Context, Div, Window};
use serde_json::json;

use super::{
    management::{card, overlay},
    theme::{self, button, c},
    Lekk,
};

#[derive(Default)]
pub(super) struct Welcome {
    pub settings_loaded: bool,
    pub agents_loaded: bool,
    repo: Option<String>,
    kind: Option<String>,
    busy: bool,
    error: String,
}

fn first_run(
    settings_loaded: bool,
    agents_loaded: bool,
    has_settings: bool,
    agents: usize,
) -> bool {
    settings_loaded && agents_loaded && !has_settings && agents == 0
}

fn login_command(kind: &str) -> &str {
    match kind {
        "codex" => "codex login",
        "cursor" => "cursor-agent",
        "qoder" => "qodercli",
        _ => kind,
    }
}

#[test]
fn first_run_waits_for_both_replies_and_requires_an_empty_store() {
    assert!(first_run(true, true, false, 0));
    assert!(!first_run(false, true, false, 0));
    assert!(!first_run(true, false, false, 0));
    assert!(!first_run(true, true, true, 0));
    assert!(!first_run(true, true, false, 1));
}

impl Lekk {
    pub(super) fn first_run(&self) -> bool {
        first_run(
            self.welcome.settings_loaded,
            self.welcome.agents_loaded,
            !self.preferences.is_null(),
            self.agents.len(),
        )
    }

    fn welcome_kind(&self) -> Option<&str> {
        self.welcome.kind.as_deref().or_else(|| {
            self.kinds
                .iter()
                .find(|kind| kind.installed)
                .map(|kind| kind.id.as_str())
        })
    }

    fn choose_first_repo(&mut self, cx: &mut Context<Self>) {
        Self::choose_repo(cx, |v, path, cx| {
            v.welcome.busy = true;
            v.welcome.error.clear();
            v.call(
                json!({"cmd":"repo_check","path":path}),
                cx,
                |v, result, cx| {
                    v.welcome.busy = false;
                    match result {
                        Ok(reply) => v.welcome.repo = reply["path"].as_str().map(str::to_owned),
                        Err(error) => v.welcome.error = error,
                    }
                    cx.notify();
                },
            );
            cx.notify();
        });
    }

    fn start_first_agent(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let (Some(repo), Some(kind)) = (
            self.welcome.repo.clone(),
            self.welcome_kind().map(str::to_owned),
        ) else {
            return;
        };
        if self.welcome.busy {
            return;
        }
        self.welcome.busy = true;
        self.welcome.error.clear();
        let id = format!(
            "ui-{}",
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap_or_default()
                .as_nanos()
        );
        let (rows, cols) = (self.rows, self.cols);
        window.focus(&self.focus, cx);
        self.call(
            json!({"cmd":"spawn","id":id,"kind":kind,"worktree":repo,"rows":rows,"cols":cols}),
            cx,
            move |v, result, cx| {
                v.welcome.busy = false;
                match result {
                    Ok(_) => {
                        v.save_preferences(json!({"default_repo":repo,"default_kind":kind}), cx);
                        v.refresh(cx);
                    }
                    Err(error) => v.welcome.error = error,
                }
                cx.notify();
            },
        );
        cx.notify();
    }

    pub(super) fn welcome_panel(&self, cx: &mut Context<Self>) -> Option<Div> {
        if !self.first_run() {
            return None;
        }
        let selected = self.welcome_kind();
        let mut kinds = div()
            .id("welcome-kinds")
            .flex()
            .flex_wrap()
            .gap_1()
            .overflow_y_scroll()
            .max_h(gpui::px(180.));
        for kind in &self.kinds {
            let id = kind.id.clone();
            let label = if kind.installed {
                format!("✓ {}", kind.label)
            } else {
                kind.label.clone()
            };
            kinds = kinds.child(
                button(&label)
                    .id(format!("welcome-{id}"))
                    .when(selected == Some(id.as_str()), |d| {
                        d.bg(c(theme::ACCENT_DIM))
                    })
                    .when(kind.installed, |d| {
                        d.on_click(cx.listener(move |v, _, _, cx| {
                            v.welcome.kind = Some(id.clone());
                            cx.notify();
                        }))
                    })
                    .when(!kind.installed, |d| d.opacity(0.55)),
            );
        }
        let can_start = selected.is_some() && self.welcome.repo.is_some() && !self.welcome.busy;
        let panel = card()
            .child("Welcome to Lekk")
            .child("Installed agents")
            .child(kinds)
            .when_some(selected, |d, kind| {
                d.child(format!(
                    "If sign-in is required, run {} in your terminal.",
                    login_command(kind)
                ))
            })
            .when(selected.is_none(), |d| {
                d.child("Install an agent before starting.")
            })
            .when_some(self.welcome.repo.clone(), |d, path| {
                d.child(div().truncate().child(path))
            })
            .child(
                div()
                    .flex()
                    .gap_2()
                    .child(
                        button("Choose folder")
                            .id("welcome-choose")
                            .on_click(cx.listener(|v, _, _, cx| {
                                if !v.welcome.busy {
                                    v.choose_first_repo(cx);
                                }
                            })),
                    )
                    .child(
                        button("Start")
                            .id("welcome-start")
                            .when(!can_start, |d| d.opacity(0.55))
                            .on_click(cx.listener(|v, _, w, cx| v.start_first_agent(w, cx))),
                    )
                    .child(button("Skip").id("welcome-skip").on_click(cx.listener(
                        |v, _, _, cx| {
                            if !v.welcome.busy {
                                v.save_preferences(json!({}), cx);
                            }
                        },
                    ))),
            )
            .when(!self.welcome.error.is_empty(), |d| {
                d.child(self.welcome.error.clone())
            })
            .when(!self.settings_error.is_empty(), |d| {
                d.child(self.settings_error.clone())
            });
        Some(overlay(panel))
    }
}
