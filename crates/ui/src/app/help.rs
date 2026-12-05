//! Keyboard shortcuts sheet, opened with ⌘/.

use gpui::{div, prelude::*, px, Context, Div};

use super::management::{card, overlay};
use super::theme::{self, button, c};
use super::Lekk;

use super::keys::{Scope, SHORTCUTS};

/// One shortcut in a small key box.
fn keys(text: &str) -> Div {
    div()
        .flex_shrink_0()
        .px_2()
        .rounded_md()
        .border_1()
        .border_color(c(theme::BORDER))
        .bg(c(theme::CODE_BG))
        .text_xs()
        .text_color(c(theme::MUTED))
        .child(text.to_owned())
}

impl Lekk {
    pub(super) fn help_panel(&self, cx: &mut Context<Self>) -> Option<Div> {
        if !self.help_open {
            return None;
        }
        let columns = div().id("shortcut-list").flex().gap_4().max_h(px(460.)).overflow_y_scroll()
            .children([&[Scope::App][..], &[Scope::Pane, Scope::Text][..]].into_iter().map(|scopes| {
                let mut column = div().flex().flex_col().flex_1().gap_0();
                for &scope in scopes {
                    let title = match scope {
                        Scope::App => "General and tabs",
                        Scope::Pane => "Terminal panes",
                        Scope::Text => "Text fields",
                    };
                    column = column.child(theme::hint(title).py_1());
                    for &(_, command, label, default) in SHORTCUTS.iter().filter(|x| x.0 == scope) {
                        column = column.child(div().flex().items_center().justify_between().gap_2()
                            .child(theme::tip(div().id(command).child(label), command))
                            .child(keys(&self.shortcuts.label(command, default))));
                    }
                }
                column
            }));
        let done = button("Done").id("help-done").on_click(cx.listener(|v, _, _, cx| {
            v.help_open = false;
            cx.notify();
        }));
        Some(overlay(card().w(px(640.)).gap_4().child(theme::title("Keyboard shortcuts"))
            .child(theme::hint("Hover over a shortcut for its command name. Edit keys.json and restart Lekk to change keys."))
            .child(columns)
            .child(div().flex().justify_end().child(done))))
    }
}
