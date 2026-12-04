//! Diff tab: changed files, the selected patch, and review actions.

use gpui::{div, prelude::*, px, relative, rgb, ClickEvent, Context, MouseButton, MouseDownEvent, Window};
use serde_json::json;
use ui::proto::DiffKind;
use super::comments::{review_lines, Comment};
use ui::screen::DEFAULT_FG;

use super::theme::{self, button, c};
use super::{Lekk, Tab, CELL_H};

const FILE_LIST_W: f32 = 260.;
const MIN_REVIEW_W: f32 = 280.;

fn diff_colour(kind: DiffKind) -> u32 {
    match kind {
        DiffKind::Add => theme::GREEN,
        DiffKind::Del => theme::RED,
        DiffKind::Hunk => theme::ACCENT,
        DiffKind::Header => theme::MUTED,
        DiffKind::Context => DEFAULT_FG,
    }
}

impl Lekk {
    fn review_file(&mut self, cmd: &'static str, cx: &mut Context<Self>) {
        let (Some(id), Some(path)) = (self.selected.clone(), self.diff_path.clone()) else {
            return;
        };
        if self.review_pending {
            return;
        }
        if cmd == "revert" && !self.confirm_revert {
            self.confirm_revert = true;
            return cx.notify();
        }
        self.confirm_revert = false;
        self.review_pending = true;
        self.error = None;
        let generation = self.generation;
        self.call(
            json!({"cmd": cmd, "id": id, "path": path}),
            cx,
            move |v, reply, cx| {
                if v.generation == generation {
                    v.review_pending = false;
                    if let Err(e) = reply {
                        v.error = Some(e);
                    }
                }
                if v.selected.as_ref() == Some(&id) && v.tab == Tab::Diff {
                    v.load_diff(cx);
                }
                cx.notify();
            },
        );
    }

    pub(super) fn git_action(&mut self, cmd: &'static str, cx: &mut Context<Self>) {
        let Some(id) = self.selected.clone() else { return };
        if self.review_pending {
            return;
        }
        self.review_pending = true;
        self.git_result = "Working…".into();
        let generation = self.generation;
        self.call(json!({"cmd": cmd, "id": id, "message": self.commit_message}), cx, move |v, reply, cx| {
            if v.generation != generation {
                return;
            }
            v.review_pending = false;
            v.git_result = match reply {
                Ok(result) => {
                    if cmd == "commit" {
                        v.commit_message.clear();
                        v.load_diff(cx);
                    }
                    result["output"].as_str().unwrap_or("Done").into()
                }
                Err(error) => error,
            };
            cx.notify();
        });
        cx.notify();
    }

    pub(super) fn diff_panel(&self, width: f32, window: &Window, cx: &mut Context<Self>) -> impl IntoElement {
        let mut git_actions = div().flex().flex_wrap().gap_2();
        for (label, cmd) in [("Commit", "commit"), ("Push", "push"), ("Create pull request", "pr_create")] {
            git_actions = git_actions.child(button(label).id(cmd).on_click(
                cx.listener(move |v, _: &ClickEvent, _, cx| v.git_action(cmd, cx)),
            ));
        }
        let controls = div().flex().flex_col().gap_2().p_2()
            .child(theme::field(&self.commit_message, "Commit message", self.commit_focus.is_focused(window))
                .id("commit-message").track_focus(&self.commit_focus)
                .on_mouse_down(MouseButton::Left, cx.listener(|v, _: &MouseDownEvent, window, cx| {
                    window.focus(&v.commit_focus, cx);
                    cx.stop_propagation();
                    cx.notify();
                })))
            .child(git_actions)
            .when(!self.git_result.is_empty(), |d| d.child(div().text_sm().child(self.git_result.clone())));
        let stacked = width < FILE_LIST_W + MIN_REVIEW_W;
        let mut files = div()
            .id("changed-files")
            .flex_shrink_0()
            .overflow_y_scroll()
            .p_2()
            .when(stacked, |d| d.w_full().max_h(relative(0.33)).border_b_1())
            .when(!stacked, |d| d.w(px(FILE_LIST_W)).border_r_1())
            .border_color(c(theme::BORDER));
        for file in &self.diff {
            let path = file.path.clone();
            let active = Some(&path) == self.diff_path.as_ref();
            files = files.child(
                div()
                    .id(format!("changed-file-{path}"))
                    .px_2()
                    .py_1()
                    .rounded_md()
                    .cursor_pointer()
                    .when(active, |d| d.bg(c(theme::RAISED)))
                    .when(!active, |d| d.hover(|s| s.bg(c(theme::HOVER))))
                    .child(
                        div()
                            .truncate()
                            .font_family(theme::MONO)
                            .text_sm()
                            .child(path.clone()),
                    )
                    .child(
                        div()
                            .flex()
                            .gap_2()
                            .text_xs()
                            .text_color(c(theme::MUTED))
                            .child(file.status.clone())
                            .child(
                                div()
                                    .text_color(c(theme::GREEN))
                                    .child(format!("+{}", file.additions)),
                            )
                            .child(
                                div()
                                    .text_color(c(theme::RED))
                                    .child(format!("-{}", file.deletions)),
                            )
                            .when(file.staged, |d| d.child("staged")),
                    )
                    .on_click(cx.listener(move |v, _: &ClickEvent, _, cx| {
                        v.select_file(Some(path.clone()));
                        cx.notify();
                    })),
            );
        }

        let mut review = div().flex().flex_col().flex_1().min_w_0().min_h_0();
        if let Some(file) = self
            .diff
            .iter()
            .find(|file| Some(&file.path) == self.diff_path.as_ref())
        {
            let (stage_label, stage_cmd) = if file.staged {
                ("Unstage", "unstage")
            } else {
                ("Stage", "stage")
            };
            let revert_label = if self.confirm_revert {
                "Revert? Click again"
            } else {
                "Revert"
            };
            let mut actions = div().flex().flex_wrap().gap_2().p_2();
            for (label, cmd) in [(stage_label, stage_cmd), (revert_label, "revert")] {
                actions = actions.child(
                    button(label)
                        .id(cmd)
                        .when(cmd == "revert" && self.confirm_revert, |d| {
                            d.text_color(c(theme::RED))
                        })
                        .on_click(
                            cx.listener(move |v, _: &ClickEvent, _, cx| v.review_file(cmd, cx)),
                        ),
                );
            }
            let mut patch = div()
                .id("patch")
                .flex_1()
                .min_h_0()
                .overflow_scroll()
                .track_scroll(&self.patch_scroll)
                .mx_2()
                .mb_2()
                .p_2()
                .rounded_md()
                .bg(c(theme::CODE_BG))
                .font_family(theme::MONO)
                .whitespace_nowrap();
            for (index, (kind, text, location)) in review_lines(&file.patch).enumerate() {
                let line = div().h(px(CELL_H)).text_color(rgb(diff_colour(kind))).child(text.to_owned());
                patch = if let Some((number, old)) = location {
                    let comment = Comment { path: file.path.clone(), line: number, old,
                        source: text.get(1..).unwrap_or(text).into(), text: String::new() };
                    patch.child(line.id(("patch-line", index)).cursor_pointer()
                        .hover(|s| s.bg(c(theme::HOVER)))
                        .on_click(cx.listener(move |v, _, w, cx| v.draft_comment(comment.clone(), w, cx))))
                } else {
                    patch.child(line)
                };
            }
            review = review.child(actions).child(patch);
        }
        div().flex().flex_col().flex_1().min_h_0()
            .child(controls)
            .when_some(self.comments_panel(window, cx), |d, comments| d.child(comments))
            .child(div().flex().when(stacked, |d| d.flex_col()).flex_1().min_h_0()
                .when(!self.diff.is_empty(), |d| d.child(files).child(review))
                .when(self.diff.is_empty(), |d| d.p_2().child("No changes yet")))
    }
}
