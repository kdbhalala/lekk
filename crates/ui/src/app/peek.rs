//! Peek: another agent's live terminal over the current view, without leaving it.
//! Opens from the task list and from Cmd-click on an agent id in terminal text.

use gpui::{div, prelude::*, px, ClickEvent, Context, MouseButton, Window};
use ui::layout::{Axis, Pane};

use super::theme::{self, c, hint};
use super::Lekk;

impl Lekk {
    /// Show agent `id`: select-free when the current view does not already show it.
    pub(super) fn open_peek(&mut self, id: String, cx: &mut Context<Self>) {
        let shown = self.selected.as_deref() == Some(id.as_str())
            || self.layout().is_some_and(|l| l.contains(&Pane::Term(id.clone())));
        if shown || !self.agents.iter().any(|a| a.id == id) {
            return;
        }
        self.screen(id.clone(), cx);
        self.peek = Some(id);
        cx.notify();
    }

    /// Cmd-click on row `row` of terminal `term`: peek at the agent whose id is nearest column `col`.
    pub(super) fn peek_at(&mut self, term: &str, row: usize, col: usize, cx: &mut Context<Self>) -> bool {
        let Some(line) = self.screens.get(term).map(|s| s.row(row).iter().map(|g| g.c).collect::<String>()) else {
            return false;
        };
        let target = agent_token(&line, col, |t| t != term && self.agents.iter().any(|a| a.id == t));
        target.map(|id| self.open_peek(id, cx)).is_some()
    }

    pub(super) fn peek_panel(&self, window: &Window, cx: &mut Context<Self>) -> Option<impl IntoElement> {
        let id = self.peek.clone()?;
        let agent = self.agents.iter().find(|a| a.id == id)?;
        let keep = id.clone();
        let go = id.clone();
        let bar = div()
            .flex()
            .items_center()
            .gap_2()
            .px_3()
            .h(px(36.))
            .flex_shrink_0()
            .border_b_1()
            .border_color(c(theme::BORDER))
            .child(theme::dot(&agent.status))
            .child(div().font_weight(gpui::FontWeight::SEMIBOLD).truncate().child(agent.label().to_owned()))
            .child(hint(agent.kind_label().to_owned()))
            .child(div().flex_1())
            .child(theme::button("Keep as tab").id("peek-keep").on_click(cx.listener(move |v, _: &ClickEvent, window, cx| {
                v.peek = None;
                let pane = Pane::Term(keep.clone());
                v.edit_layout(|l| l.split(Axis::Row, pane), window, cx);
                v.set_tab(super::Tab::Terminal, window, cx);
            })))
            .child(theme::button("Go to").id("peek-go").on_click(cx.listener(move |v, _: &ClickEvent, window, cx| {
                v.peek = None;
                v.select(go.clone(), cx);
                v.set_tab(v.tab, window, cx);
            })))
            .child(theme::ghost("Close").id("peek-close").on_click(cx.listener(|v, _: &ClickEvent, _, cx| {
                v.peek = None;
                cx.notify();
            })));
        let panel = div()
                .absolute()
                .top(px(16.))
                .left(px(24.))
                .right(px(24.))
                .bottom(px(16.))
                .flex()
                .flex_col()
                .rounded_md()
                .border_1()
                .border_color(c(theme::ACCENT))
                .bg(c(theme::PANEL))
                .shadow_lg()
                .overflow_hidden()
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .child(bar)
                .child(self.term_view(&id, window, cx));
        // A dimmed backdrop: the view stays in sight, and a click on it closes the peek.
        Some(
            div()
                .id("peek-backdrop")
                .absolute()
                .size_full()
                .bg(gpui::rgba(0x0000_0059))
                .on_click(cx.listener(|v, _: &ClickEvent, _, cx| {
                    v.peek = None;
                    cx.notify();
                }))
                .child(panel),
        )
    }
}

/// The token of `line` nearest column `col` that `is_agent` accepts. Tokens split on spaces;
/// quotes, brackets and trailing punctuation are trimmed.
fn agent_token(line: &str, col: usize, is_agent: impl Fn(&str) -> bool) -> Option<String> {
    let chars: Vec<char> = line.chars().collect();
    let mut best: Option<(usize, String)> = None;
    let mut start = 0;
    while start < chars.len() {
        if chars[start].is_whitespace() {
            start += 1;
            continue;
        }
        let end = (start..chars.len()).find(|&i| chars[i].is_whitespace()).unwrap_or(chars.len());
        let raw: String = chars[start..end].iter().collect();
        let token = raw.trim_matches(|c: char| "\"'`()[]{}<>,.;:".contains(c));
        if !token.is_empty() && is_agent(token) {
            let distance = if col < start { start - col } else { col.saturating_sub(end - 1) };
            if best.as_ref().is_none_or(|(d, _)| distance < *d) {
                best = Some((distance, token.to_owned()));
            }
        }
        start = end;
    }
    best.map(|(_, token)| token)
}

#[cfg(test)]
mod tests {
    use super::agent_token;

    #[test]
    fn the_agent_id_nearest_the_click_wins() {
        let ids = |t: &str| t.starts_with("worker-");
        let line = "started worker-a1 (and \"worker-b2\"), see log";
        assert_eq!(agent_token(line, 10, ids).as_deref(), Some("worker-a1"));
        assert_eq!(agent_token(line, 27, ids).as_deref(), Some("worker-b2"));
        assert_eq!(agent_token(line, 44, ids).as_deref(), Some("worker-b2"));
        assert_eq!(agent_token("no agents here", 3, ids), None);
    }
}
