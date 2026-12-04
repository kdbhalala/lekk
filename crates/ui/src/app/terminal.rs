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
        let Some(id) = self.selected.clone() else {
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
        let focused = self.term_focus.is_focused(window);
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
            .track_focus(&self.term_focus)
            .on_key_down(cx.listener(|v, ev: &KeyDownEvent, _, cx| v.on_term_key(ev, cx)))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|v, _: &MouseDownEvent, window, cx| {
                    window.focus(&v.term_focus, cx);
                    cx.stop_propagation();
                }),
            );
        if let Some(screen) = self.selected.as_ref().and_then(|id| self.screens.get(id)) {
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
