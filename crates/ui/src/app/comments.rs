use gpui::{div, prelude::*, px, Context, Div, FocusHandle, KeyDownEvent, MouseButton, Window};
use serde_json::json;
use ui::{
    edit::{edit, Edit},
    proto::{patch_lines, DiffKind},
};

use super::{
    theme::{self, button, c, field, ghost, hint, icon_button},
    Lekk,
};

#[derive(Clone, PartialEq, Eq)]
pub(super) struct Comment {
    pub path: String,
    pub line: u32,
    pub old: bool,
    pub source: String,
    pub text: String,
}

impl Comment {
    fn at(&self, path: &str, line: u32, old: bool) -> bool {
        self.path == path && self.line == line && self.old == old
    }
}

pub(super) struct Comments {
    focus: FocusHandle,
    draft: Option<Comment>,
    saved: Vec<Comment>,
    sending: bool,
}

impl Comments {
    pub(super) fn new(focus: FocusHandle) -> Self {
        Self {
            focus,
            draft: None,
            saved: Vec::new(),
            sending: false,
        }
    }
}

pub(super) fn review_lines(
    patch: &str,
) -> impl Iterator<Item = (DiffKind, &str, Option<(u32, bool)>)> {
    patch_lines(patch).scan((None, None), |(old, new), (kind, line)| {
        fn start(value: Option<&str>) -> Option<u32> {
            value?.get(1..)?.split(',').next()?.parse().ok()
        }
        fn increment(value: &mut Option<u32>) -> Option<u32> {
            let at = (*value)?;
            *value = at.checked_add(1);
            Some(at)
        }
        let number = match kind {
            DiffKind::Header => {
                *old = None;
                *new = None;
                None
            }
            DiffKind::Hunk => {
                let mut fields = line.split_whitespace().skip(1);
                *old = start(fields.next());
                *new = start(fields.next());
                None
            }
            DiffKind::Del => increment(old).map(|line| (line, true)),
            DiffKind::Add => increment(new).map(|line| (line, false)),
            DiffKind::Context if line.starts_with(' ') => {
                increment(old);
                increment(new).map(|line| (line, false))
            }
            _ => None,
        };
        Some((kind, line, number))
    })
}

fn prompt(comments: &[Comment]) -> String {
    use std::fmt::Write;
    let mut text = String::from("Please address these review comments:\n");
    for c in comments {
        let side = if c.old { " (removed line)" } else { "" };
        let _ = write!(
            text,
            "\n{}:{}{side}\n> {}\n{}\n",
            c.path,
            c.line,
            c.source,
            c.text.trim()
        );
    }
    text
}

#[test]
fn review_locations_follow_both_hunk_ranges_and_skip_markers() {
    let patch = "@@ -10,2 +21,3 @@\n before\n-old\n+new\n+more\n\\ No newline at end of file\n";
    let lines: Vec<_> = review_lines(patch).map(|row| row.2).collect();
    assert_eq!(
        lines,
        [
            None,
            Some((21, false)),
            Some((11, true)),
            Some((22, false)),
            Some((23, false)),
            None
        ]
    );
    assert!(prompt(&[Comment {
        path: "a".into(),
        line: 11,
        old: true,
        source: "old".into(),
        text: "why?".into()
    }])
    .contains("a:11 (removed line)\n> old\nwhy?"));
}

impl Lekk {
    pub(super) fn draft_comment(
        &mut self,
        comment: Comment,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.save_comment();
        let Some(id) = self.selected.clone() else {
            return;
        };
        let state = self
            .comments
            .entry(id)
            .or_insert_with(|| Comments::new(cx.focus_handle()));
        state.draft = Some(comment);
        window.focus(&state.focus, cx);
        cx.notify();
    }

    fn save_comment(&mut self) {
        let Some(state) = self
            .selected
            .as_ref()
            .and_then(|id| self.comments.get_mut(id))
        else {
            return;
        };
        if let Some(comment) = state.draft.take().filter(|d| !d.text.trim().is_empty()) {
            state.saved.push(comment);
        }
    }

    pub(super) fn send_comments(&mut self, cx: &mut Context<Self>) {
        self.save_comment();
        let Some(id) = self.selected.clone() else {
            return;
        };
        let Some(state) = self.comments.get_mut(&id) else {
            return;
        };
        if state.saved.is_empty() || state.sending {
            cx.notify();
            return;
        }
        state.sending = true;
        let count = state.saved.len();
        let text = prompt(&state.saved);
        self.call(
            json!({"cmd":"prompt","id":id,"text":text}),
            cx,
            move |v, reply, cx| {
                if let Some(state) = v.comments.get_mut(&id) {
                    state.sending = false;
                    match reply {
                        Ok(_) => {
                            state.saved.drain(..count.min(state.saved.len()));
                        }
                        Err(error) => v.error = Some(error),
                    }
                    cx.notify();
                }
            },
        );
        cx.notify();
    }

    pub(super) fn comment_key(
        &mut self,
        ev: &KeyDownEvent,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some(state) = self
            .selected
            .as_ref()
            .and_then(|id| self.comments.get_mut(id))
        else {
            return false;
        };
        let Some(draft) = &mut state.draft else {
            return false;
        };
        if !state.focus.is_focused(window) {
            return false;
        }
        let key = &ev.keystroke;
        if key.key == "escape" {
            state.draft = None;
        } else if edit(
            &mut draft.text,
            &key.key,
            key.key_char.as_deref(),
            key.modifiers.shift,
            key.modifiers.platform || key.modifiers.control,
            true,
        ) == Edit::Submit
        {
            self.save_comment();
        }
        cx.notify();
        true
    }

    fn comment_state(&self) -> Option<&Comments> {
        self.comments.get(self.selected.as_ref()?)
    }

    /// Saved comments plus a draft with text: what "Send to agent" sends.
    pub(super) fn comment_count(&self) -> usize {
        self.comment_state().map_or(0, |s| {
            s.saved.len() + usize::from(s.draft.as_ref().is_some_and(|d| !d.text.trim().is_empty()))
        })
    }

    pub(super) fn has_comment(&self, path: &str, line: u32, old: bool) -> bool {
        self.comment_state().is_some_and(|s| {
            s.saved.iter().chain(&s.draft).any(|c| c.at(path, line, old))
        })
    }

    fn remove_comment(&mut self, index: usize, cx: &mut Context<Self>) {
        if let Some(state) = self.selected.as_ref().and_then(|id| self.comments.get_mut(id)) {
            if !state.sending && index < state.saved.len() {
                state.saved.remove(index);
            }
        }
        cx.notify();
    }

    /// Saved notes and the open draft for one diff line, shown right under it.
    pub(super) fn line_comments(
        &self,
        path: &str,
        line: u32,
        old: bool,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> Option<Div> {
        let state = self.comment_state()?;
        let draft = state.draft.as_ref().filter(|d| d.at(path, line, old));
        let saved: Vec<_> = state.saved.iter().enumerate().filter(|(_, c)| c.at(path, line, old)).collect();
        if draft.is_none() && saved.is_empty() {
            return None;
        }
        let mut box_ = div()
            .flex()
            .flex_col()
            .gap_2()
            .w(px(480.))
            .my_1()
            .ml_3()
            .p_2()
            .rounded_md()
            .border_1()
            .border_color(c(theme::BORDER))
            .bg(c(theme::PANEL))
            .font_family(theme::UI_FONT)
            .text_color(c(theme::TEXT))
            .whitespace_normal();
        for (index, comment) in saved {
            box_ = box_.child(
                div()
                    .flex()
                    .items_start()
                    .gap_2()
                    .child(div().flex_1().min_w_0().child(comment.text.trim().to_owned()))
                    .child(theme::tip(icon_button("×").id(("remove-comment", index)), "Remove comment")
                        .on_click(cx.listener(move |v, _, _, cx| v.remove_comment(index, cx)))),
            );
        }
        if let Some(draft) = draft {
            let focus = state.focus.clone();
            box_ = box_
                .child(
                    field(&draft.text, "Leave a comment for the agent", focus.is_focused(window))
                        .id("diff-comment")
                        .py_1()
                        .track_focus(&focus)
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(move |_, _, w, cx| {
                                w.focus(&focus, cx);
                                cx.stop_propagation();
                                cx.notify();
                            }),
                        ),
                )
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap_2()
                        .child(hint("Return adds the comment · Esc cancels").flex_1())
                        .child(ghost("Cancel").id("cancel-comment").on_click(cx.listener(|v, _, _, cx| {
                            if let Some(s) = v.selected.as_ref().and_then(|id| v.comments.get_mut(id)) {
                                s.draft = None;
                            }
                            cx.notify();
                        })))
                        .child(button("Add comment").id("add-comment").on_click(cx.listener(|v, _, _, cx| {
                            v.save_comment();
                            cx.notify();
                        }))),
                );
        }
        Some(box_)
    }
}

#[test]
fn a_comment_marks_only_its_own_side_of_a_line() {
    let c = Comment {
        path: "a.rs".into(),
        line: 3,
        old: true,
        source: String::new(),
        text: String::new(),
    };
    assert!(c.at("a.rs", 3, true));
    assert!(!c.at("a.rs", 3, false));
    assert!(!c.at("b.rs", 3, true));
}
