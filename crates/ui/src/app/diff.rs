//! Diff tab: changed files, the selected patch, and review actions.

use gpui::{div, prelude::*, px, relative, ClickEvent, Context, MouseButton, MouseDownEvent, Window};
use serde_json::json;
use ui::proto::DiffKind;
use super::comments::{review_lines, Comment};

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
        DiffKind::Context => theme::TEXT,
    }
}

/// git's "[main 2073fb4] Add x" first line reads as "Committed 2073fb4 on main: Add x".
fn commit_summary(output: &str) -> String {
    let line = output.lines().next().unwrap_or_default();
    match line.strip_prefix('[').and_then(|r| r.split_once("] ")) {
        Some((head, message)) => match head.rsplit_once(' ') {
            Some((branch, sha)) => format!("Committed {sha} on {branch}: {message}"),
            None => format!("Committed: {message}"),
        },
        None => output.to_owned(),
    }
}

#[test]
fn commit_output_reads_as_one_line() {
    let out = "[main 2073fb4] Add hello.txt\n 1 file changed, 1 insertion(+)\n";
    assert_eq!(commit_summary(out), "Committed 2073fb4 on main: Add hello.txt");
    assert_eq!(commit_summary("[main (root-commit) 1a2b3c4] init"), "Committed 1a2b3c4 on main (root-commit): init");
    assert_eq!(commit_summary("nothing to commit"), "nothing to commit");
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
        let update = matches!(cmd, "merge" | "rebase" | "abort");
        let request = if update {
            json!({"cmd":"update_base","id":id,"action":cmd})
        } else {
            json!({"cmd":cmd,"id":id,"message":self.commit_message})
        };
        self.call(request, cx, move |v, reply, cx| {
            if v.generation != generation {
                return;
            }
            v.review_pending = false;
            if update {
                v.load_diff(cx);
            }
            v.git_result = match reply {
                Ok(result) => {
                    if cmd == "commit" {
                        v.commit_message.clear();
                        v.load_diff(cx);
                    }
                    let output = result["output"].as_str().unwrap_or("Done");
                    if cmd == "commit" { commit_summary(output) } else { output.into() }
                }
                Err(error) => error,
            };
            cx.notify();
        });
        cx.notify();
    }

    pub(super) fn diff_panel(&self, width: f32, window: &Window, cx: &mut Context<Self>) -> impl IntoElement {
        let sendable = self.comment_count();
        let mut toolbar = div().flex().items_center().gap_2().px_2().py_2()
            .border_b_1().border_color(c(theme::BORDER))
            .child(theme::field(&self.commit_message, "Commit message", self.commit_focus.is_focused(window))
                .id("commit-message").flex_1().min_w_0().py_1().track_focus(&self.commit_focus)
                .on_mouse_down(MouseButton::Left, cx.listener(|v, _: &MouseDownEvent, window, cx| {
                    window.focus(&v.commit_focus, cx);
                    cx.stop_propagation();
                    cx.notify();
                })));
        let nothing = self.diff.is_empty();
        let no_message = self.commit_message.trim().is_empty();
        let no_remote = "This repository has no remote. Add one with git remote add.";
        for (label, cmd, help, off) in [
            ("Commit", "commit", if nothing { "Nothing to commit" } else if no_message { "Type a commit message first" }
                else { "Commit staged changes, or all changes when none are staged" }, nothing || no_message),
            ("Push", "push", if self.has_remote { "Push this branch" } else { no_remote }, !self.has_remote),
            ("Create PR", "pr_create", if self.has_remote { "Open a pull request for this branch" } else { no_remote }, !self.has_remote),
        ] {
            let b = theme::tip(button(label).id(cmd).flex_shrink_0(), help);
            toolbar = toolbar.child(if off {
                b.opacity(0.45).cursor_default()
            } else {
                b.on_click(cx.listener(move |v, _: &ClickEvent, _, cx| v.git_action(cmd, cx)))
            });
        }
        let toolbar = toolbar.when(sendable > 0, |d| d.child(theme::tip(
            theme::primary(&format!("Send to agent ({sendable})")).id("send-comments").flex_shrink_0(),
            "Send your line comments to the agent as one prompt",
        ).on_click(cx.listener(|v, _, _, cx| v.send_comments(cx)))));
        let mut update_bar = div().flex().items_center().gap_2().px_3().py_2()
            .border_b_1().border_color(c(theme::BORDER));
        let mut show_update = true;
        if let Some(operation) = &self.diff_operation {
            update_bar = update_bar.child(div().flex_1().child(format!("{} in progress",
                if operation == "rebase" { "Rebase" } else { "Merge" })));
            if self.selected_agent().is_some_and(|a| !a.is_terminal() &&
                matches!(a.status.as_str(), "running" | "idle" | "waiting")) {
                let text = format!("Resolve the Git {operation} conflicts in this worktree. Conflicted files: {}. Preserve the intended changes from both sides.",
                    self.diff.iter().filter(|f| f.status == "conflict").map(|f| f.path.as_str()).collect::<Vec<_>>().join(", "));
                update_bar = update_bar.child(button("Ask agent to resolve").id("resolve-conflicts")
                    .on_click(cx.listener(move |v, _, _, cx| v.submit_prompt(text.clone(), cx))));
            }
            update_bar = update_bar.child(button("Abort").id("abort-update")
                .on_click(cx.listener(|v, _, _, cx| v.git_action("abort", cx))));
        } else if let Some((base, behind)) = self.diff_base.as_ref().filter(|(_, n)| *n > 0) {
            update_bar = update_bar.child(div().flex_1().child(format!("{behind} behind {base}")));
            for (label, action) in [("Rebase", "rebase"), ("Merge", "merge")] {
                update_bar = update_bar.child(button(label).id(action)
                    .on_click(cx.listener(move |v, _, _, cx| v.git_action(action, cx))));
            }
        } else {
            show_update = false;
        }
        let controls = div().flex().flex_col().child(toolbar)
            .when(show_update, |d| d.child(update_bar))
            .when(!self.git_result.is_empty(), |d| d.child(theme::hint(self.git_result.clone()).px_3().py_1()));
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
                            .child(path.clone()),
                    )
                    .child(
                        div()
                            .flex()
                            .gap_2()
                            .text_xs()
                            .text_color(c(theme::MUTED))
                            .child(file.status.clone())
                            .when(file.status != "conflict", |d| d.child(
                                div()
                                    .text_color(c(theme::GREEN))
                                    .child(format!("+{}", file.additions)),
                            ))
                            .when(file.status != "conflict", |d| d.child(
                                div()
                                    .text_color(c(theme::RED))
                                    .child(format!("-{}", file.deletions)),
                            ))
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
            let mut actions = div().flex().items_center().gap_1().px_2().py_1()
                .child(div().flex_1().min_w_0().truncate().font_family(theme::MONO).text_xs()
                    .text_color(c(theme::MUTED)).child(file.path.clone()));
            for (label, cmd) in [(stage_label, stage_cmd), (revert_label, "revert")]
                .into_iter().filter(|(_, cmd)| file.status != "conflict" || *cmd != "revert")
            {
                actions = actions.child(
                    theme::ghost(label)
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
            // The path shows above, so git's header lines only add noise. A patch with no hunk
            // (a mode change or a binary file) keeps them, as they are all it has.
            let has_hunk = file.patch.lines().any(|l| l.starts_with("@@"));
            if file.status == "conflict" {
                for line in file.patch.lines() {
                    let color = if line.starts_with("<<<<<<<") || line.starts_with("=======") || line.starts_with(">>>>>>>") {
                        theme::ACCENT
                    } else {
                        theme::TEXT
                    };
                    patch = patch.child(div().h(px(CELL_H)).text_color(c(color)).child(line.to_owned()));
                }
            }
            for (index, (kind, text, location)) in review_lines(&file.patch).enumerate().filter(|_| file.status != "conflict") {
                if has_hunk && kind == DiffKind::Header {
                    continue;
                }
                let marked = location.is_some_and(|(n, old)| self.has_comment(&file.path, n, old));
                let line = div().flex().h(px(CELL_H)).text_color(c(diff_colour(kind)))
                    .child(div().w(px(12.)).flex_shrink_0().text_color(c(theme::ACCENT))
                        .child(if marked { "●" } else { "" }))
                    .child(text.to_owned());
                let Some((number, old)) = location else {
                    patch = patch.child(line);
                    continue;
                };
                let comment = Comment { path: file.path.clone(), line: number, old,
                    source: text.get(1..).unwrap_or(text).into(), text: String::new() };
                patch = patch.child(line.id(("patch-line", index)).cursor_pointer()
                    .hover(|s| s.bg(c(theme::HOVER)))
                    .on_click(cx.listener(move |v, _, w, cx| v.draft_comment(comment.clone(), w, cx))))
                    .children(self.line_comments(&file.path, number, old, window, cx));
            }
            review = review.child(actions).child(patch);
        }
        div().flex().flex_col().flex_1().min_h_0()
            .child(controls)
            .child(div().flex().when(stacked, |d| d.flex_col()).flex_1().min_h_0()
                .when(!self.diff.is_empty(), |d| d.child(files).child(review))
                .when(self.diff.is_empty(), |d| d.child(super::sidebar::centered(
                    "No changes yet",
                    "Files the agent changes show up here until you commit them.",
                ).child(button("Refresh").id("diff-refresh")
                    .on_click(cx.listener(|v, _, _, cx| v.load_diff(cx)))))))
    }
}
