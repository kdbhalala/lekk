//! Keyboard shortcuts sheet, opened with ⌘/.

use gpui::{div, prelude::*, px, Context, Div};

use super::management::{card, overlay};
use super::theme::{self, button, c};
use super::Lekk;

const GROUPS: [(&str, &[(&str, &str)]); 4] = [
    ("General", &[
        ("New agent in worktree", "⌘N"),
        ("New terminal in worktree", "⌘T"),
        ("Command palette", "⌘K"),
        ("Search all agents", "⇧⌘F"),
        ("Settings", "⌘,"),
        ("Keyboard shortcuts", "⌘/"),
    ]),
    ("Agents and tabs", &[
        ("Previous or next agent", "⌘↑  ⌘↓"),
        ("Switch tab", "⌘1 – ⌘5"),
        ("Hibernate agent", "⌘⇧H"),
        ("Save file in Files", "⌘S"),
    ]),
    ("Terminal panes", &[
        ("Split right with a shell", "⌘D"),
        ("Split down with a shell", "⇧⌘D"),
        ("Close pane", "⌘W"),
        ("Next or previous pane", "⌘]  ⌘["),
        ("Move focus", "⌥⌘ arrows"),
        ("Resize pane", "⌃⌘ arrows"),
        ("Zoom pane", "⇧⌘Return"),
    ]),
    ("Text fields", &[
        ("Send or confirm", "Return"),
        ("New line in a prompt", "⇧Return"),
        ("Close a dialog or menu", "Esc"),
    ]),
];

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
        let mut columns = div().flex().gap_6();
        for pair in GROUPS.chunks(2) {
            let mut column = div().flex().flex_col().flex_1().gap_4();
            for (group, rows) in pair {
                let mut list = div().flex().flex_col().gap_1()
                    .child(div().text_xs().font_weight(gpui::FontWeight::SEMIBOLD).text_color(c(theme::MUTED)).child(*group));
                for (label, key) in *rows {
                    list = list.child(div().flex().items_center().justify_between().gap_3().child(*label).child(keys(key)));
                }
                column = column.child(list);
            }
            columns = columns.child(column);
        }
        let done = button("Done").id("help-done").on_click(cx.listener(|v, _, _, cx| {
            v.help_open = false;
            cx.notify();
        }));
        Some(overlay(card().w(px(640.)).gap_4().child(theme::title("Keyboard shortcuts")).child(columns)
            .child(div().flex().justify_end().child(done))))
    }
}
