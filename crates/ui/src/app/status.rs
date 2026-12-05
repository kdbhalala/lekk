//! Bottom status bar: agent counts that jump to an agent, and the daemon's state.

use gpui::{div, prelude::*, px, Context};

use super::theme::{self, c};
use super::Lekk;

/// Status and its label. A count of zero is hidden.
const COUNTS: [(&str, &str); 4] =
    [("running", "running"), ("waiting", "need input"), ("idle", "idle"), ("hibernated", "hibernated")];

impl Lekk {
    pub(super) fn status_bar(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let mut left = div().flex().items_center().gap_1();
        for (status, label) in COUNTS {
            let n = self.agents.iter().filter(|a| a.listed() && a.status == status).count();
            if n == 0 {
                continue;
            }
            left = left.child(
                theme::ghost("")
                    .id(status)
                    .flex()
                    .items_center()
                    .gap_1()
                    .child(theme::dot(status))
                    .child(format!("{n} {}", if n == 1 && status == "waiting" { "needs input" } else { label }))
                    .when(self.menu.is_none(), |d| theme::tip(d, "Show the first one"))
                    .on_click(cx.listener(move |v, _, _, cx| {
                        if let Some(id) = v.agents.iter().find(|a| a.listed() && a.status == status).map(|a| a.id.clone()) {
                            v.select(id, cx);
                        }
                    })),
            );
        }
        let daemon = match (self.connected, self.daemon_rss) {
            (false, _) => "Daemon disconnected".to_owned(),
            (true, Some(b)) => format!("Daemon connected · {} MB", b.div_ceil(1 << 20)),
            (true, None) => "Daemon connected".to_owned(),
        };
        div()
            .flex()
            .flex_shrink_0()
            .items_center()
            .justify_between()
            .h(px(super::STATUS_H))
            .px_2()
            .border_t_1()
            .border_color(c(theme::BORDER))
            .bg(c(theme::PANEL))
            .text_xs()
            .text_color(c(theme::MUTED))
            .child(left)
            .when(self.shortcuts.error, |d| d.child(div().truncate().text_color(c(theme::RED))
                .child("Invalid keys.json. Using default shortcuts.")))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .px_2()
                    // Each remote machine: a dot, its alias, and its state unless connected.
                    .children(self.machines.iter().map(|m| {
                        let (colour, word) = super::machines::state_look(&m.state);
                        let text = match &m.state {
                            ui::machines::State::Connected => m.host.clone(),
                            _ => format!("{} {}", m.host, word.to_lowercase()),
                        };
                        div().flex().items_center().gap_1().pr_2()
                            .child(div().size(px(6.)).rounded_full().bg(c(colour)))
                            .child(text)
                    }))
                    .child(div().size(px(6.)).rounded_full().bg(c(if self.connected { theme::GREEN } else { theme::RED })))
                    .child(daemon),
            )
    }
}
