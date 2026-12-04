//! Terminal tab: the agent's PTY screen. Keys go to the PTY while it has focus.

use gpui::{
    div, font, prelude::*, px, rgb, Context, Hsla, KeyDownEvent, MouseButton, MouseDownEvent,
    StyledText, TextRun, Window,
};
use serde_json::json;
use ui::screen::{key_bytes, Glyph, Screen, DEFAULT_BG};

use super::theme::{self, c};
use super::{Lekk, CELL_H};

/// One terminal row as styled text. Runs share colours, so one row is few runs.
fn term_line(glyphs: &[Glyph]) -> StyledText {
    let mut text = String::new();
    let mut runs: Vec<TextRun> = Vec::new();
    for g in glyphs {
        let fg: Hsla = rgb(g.fg).into();
        let bg: Option<Hsla> = g.bg.map(|b| rgb(b).into());
        text.push(g.c);
        let len = g.c.len_utf8();
        match runs.last_mut() {
            Some(r) if r.color == fg && r.background_color == bg => r.len += len,
            _ => runs.push(TextRun {
                len,
                font: font(theme::MONO),
                color: fg,
                background_color: bg,
                underline: None,
                strikethrough: None,
            }),
        }
    }
    StyledText::new(text).with_runs(runs)
}

impl Lekk {
    /// A key pressed while the terminal has focus: send its bytes to the selected agent as input.
    fn on_term_key(&mut self, ev: &KeyDownEvent, cx: &mut Context<Self>) {
        let Some(id) = self.terminal_id.clone() else {
            return;
        };
        let k = &ev.keystroke;
        if k.modifiers.platform {
            return;
        }
        let app_cursor = self.screens.get(&id).is_some_and(Screen::app_cursor);
        let Some(data) = key_bytes(
            &k.key,
            k.key_char.as_deref(),
            k.modifiers.control,
            k.modifiers.shift,
            k.modifiers.alt,
            app_cursor,
        ) else {
            return;
        };
        cx.stop_propagation();
        self.call(
            json!({"cmd": "input", "id": id, "data": data}),
            cx,
            Self::report,
        );
    }

    pub(super) fn terminal(&self, window: &Window, cx: &mut Context<Self>) -> impl IntoElement {
        let parent = self.selected.as_deref().unwrap_or_default();
        let current = self.terminal_id.as_deref().unwrap_or(parent);
        let mut bar = div().flex().gap_1().px_2();
        let mut ids = vec![(parent.to_owned(), "Agent".to_owned())];
        for a in self
            .agents
            .iter()
            .filter(|a| a.kind == "shell" && a.parent == parent)
        {
            ids.push((a.id.clone(), format!("Shell {}", ids.len())));
        }
        let other = ids
            .iter()
            .find(|(id, _)| id != current)
            .map(|(id, _)| id.clone());
        for (id, label) in ids {
            bar = bar.child(
                theme::button(&label)
                    .id(format!("term-{id}"))
                    .when(id == current, |d| d.bg(c(theme::ACCENT_DIM)))
                    .on_click(cx.listener(move |v, _, window, cx| {
                        if v.split_peer.as_ref() == Some(&id) {
                            v.split_peer = v.terminal_id.clone();
                        }
                        v.terminal_id = Some(id.clone());
                        window.focus(&v.term_focus, cx);
                        cx.notify();
                    })),
            );
        }
        bar = bar
            .child(
                theme::button("+ Shell")
                    .id("spawn-shell")
                    .on_click(cx.listener(|v, _, w, cx| {
                        w.focus(&v.term_focus, cx);
                        v.spawn_shell(false, cx)
                    })),
            )
            .child(
                theme::button("Split")
                    .id("split")
                    .when(self.split_peer.is_some(), |d| d.bg(c(theme::ACCENT_DIM)))
                    .on_click(cx.listener(move |v, _, _, cx| {
                        if v.split_peer.is_some() {
                            v.split_peer = None;
                        } else if other.is_some() {
                            v.split_peer = other.clone();
                        } else {
                            v.spawn_shell(true, cx);
                        }
                        cx.notify();
                    })),
            );
        let mut panes = div()
            .flex()
            .flex_1()
            .min_h_0()
            .track_focus(&self.term_focus)
            .on_key_down(cx.listener(|v, ev: &KeyDownEvent, _, cx| v.on_term_key(ev, cx)));
        // Keep the physical panes stable when keyboard focus changes sides.
        let mut visible = vec![current];
        if let Some(peer) = self.split_peer.as_deref() {
            visible.push(peer);
            visible.sort_by_key(|id| (*id != parent, *id));
        }
        for id in visible {
            panes = panes.child(self.pane(id, window, cx));
        }
        div()
            .flex()
            .flex_col()
            .flex_1()
            .min_h_0()
            .child(bar)
            .child(panes)
    }

    fn spawn_shell(&mut self, split: bool, cx: &mut Context<Self>) {
        let Some(a) = self.selected_agent() else {
            return;
        };
        let parent = a.id.clone();
        let id = format!(
            "shell-{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default()
                .as_nanos()
        );
        let req = json!({"cmd":"spawn","id":id,"kind":"shell","parent":parent,"worktree":a.worktree,"rows":self.rows,"cols":self.cols});
        self.call(req, cx, move |v, reply, cx| {
            match reply {
                Err(e) => v.error = Some(e),
                Ok(_) => {
                    if v.selected.as_ref() == Some(&parent) {
                        if split {
                            v.split_peer = Some(id);
                        } else {
                            v.terminal_id = Some(id);
                            v.split_peer = None;
                        }
                    }
                    v.refresh(cx);
                }
            }
            cx.notify();
        });
    }

    fn pane(&self, id: &str, window: &Window, cx: &mut Context<Self>) -> gpui::Div {
        let focused = self.term_focus.is_focused(window) && self.terminal_id.as_deref() == Some(id);
        let pane = id.to_owned();
        let mut view = div()
            .flex_1()
            .min_h_0()
            .overflow_hidden()
            .m_2()
            .p_1()
            .flex()
            .flex_col()
            .rounded_md()
            .bg(rgb(DEFAULT_BG))
            .border_1()
            .border_color(c(if focused {
                theme::ACCENT
            } else {
                theme::BORDER
            }))
            .font_family(theme::MONO)
            .min_w_0()
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |v, _: &MouseDownEvent, window, cx| {
                    if v.split_peer.as_ref() == Some(&pane) {
                        v.split_peer = v.terminal_id.clone();
                    }
                    v.terminal_id = Some(pane.clone());
                    cx.notify();
                    window.focus(&v.term_focus, cx);
                    cx.stop_propagation();
                }),
            );
        if let Some(screen) = self.screens.get(id) {
            for r in 0..screen.rows() {
                view = view.child(
                    div()
                        .h(px(CELL_H))
                        .whitespace_nowrap()
                        .child(term_line(&screen.row(r))),
                );
            }
        }
        view
    }
}
