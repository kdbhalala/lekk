use std::time::{SystemTime, UNIX_EPOCH};

use gpui::{div, prelude::*, px, Context, Div, Window};
use serde_json::json;

use super::{
    management::{card, overlay},
    settings::footer,
    theme::{self, button, c, ghost, hint, primary, row, segment, title},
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
        let chip = |kind: &ui::agents::KindRow| {
            segment(&kind.label, selected == Some(kind.id.as_str()))
                .id(format!("welcome-{}", kind.id))
                .text_xs()
                .border_1()
                .border_color(c(theme::BORDER))
        };
        let mut installed = div().flex().flex_wrap().gap_1();
        for kind in &self.kinds {
            let id = kind.id.clone();
            if kind.installed {
                installed = installed.child(chip(kind).on_click(cx.listener(move |v, _, _, cx| {
                    v.welcome.kind = Some(id.clone());
                    cx.notify();
                })));
            }
        }
        let missing: Vec<&str> = self
            .kinds
            .iter()
            .filter(|k| !k.installed)
            .map(|k| k.label.as_str())
            .collect();
        let kinds = div()
            .id("welcome-kinds")
            .flex()
            .flex_col()
            .gap_2()
            .overflow_y_scroll()
            .max_h(px(180.))
            .child(installed)
            .when(!missing.is_empty(), |d| {
                d.child(
                    div()
                        .flex()
                        .flex_col()
                        .gap_1()
                        .child(hint("Not installed").font_weight(gpui::FontWeight::SEMIBOLD))
                        .child(hint(missing.join(", "))),
                )
            });
        let repo = self.welcome.repo.clone();
        let can_start = selected.is_some() && repo.is_some() && !self.welcome.busy;
        let blocker = if selected.is_none() {
            "Install an agent to start."
        } else if repo.is_none() {
            "Choose a project folder to start."
        } else {
            ""
        };
        let folder = div()
            .flex()
            .items_center()
            .gap_2()
            .min_w_0()
            .child(
                hint(repo.unwrap_or_else(|| "No folder selected".into()))
                    .truncate()
                    .min_w_0(),
            )
            .child(
                button("Choose…")
                    .id("welcome-choose")
                    .flex_shrink_0()
                    .on_click(cx.listener(|v, _, _, cx| {
                        if !v.welcome.busy {
                            v.choose_first_repo(cx);
                        }
                    })),
            );
        let error = [&self.welcome.error, &self.settings_error]
            .into_iter()
            .find(|e| !e.is_empty())
            .cloned()
            .unwrap_or_default();
        let panel = card()
            .gap_0()
            .child(title("Welcome to Lekk"))
            .child(hint("Pick an agent and a project folder to start your first session.").pb_2())
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap_2()
                    .py_2()
                    .border_b_1()
                    .border_color(c(theme::BORDER))
                    .child("Agent")
                    .child(kinds)
                    .when_some(selected, |d, kind| {
                        d.child(hint(format!(
                            "If sign-in is required, run {} in your terminal.",
                            login_command(kind)
                        )))
                    }),
            )
            .child(row("Project folder", folder))
            .when(error.is_empty() && !blocker.is_empty(), |d| d.child(hint(blocker).pt_3()))
            .child(footer(
                error,
                div()
                    .flex()
                    .gap_2()
                    .child(ghost("Skip").id("welcome-skip").on_click(cx.listener(
                        |v, _, _, cx| {
                            if !v.welcome.busy {
                                v.save_preferences(json!({}), cx);
                            }
                        },
                    )))
                    .child(
                        primary("Start")
                            .id("welcome-start")
                            .when(!can_start, |d| d.opacity(0.4).cursor_default())
                            .on_click(cx.listener(|v, _, w, cx| v.start_first_agent(w, cx))),
                    ),
            ));
        Some(overlay(panel))
    }
}
