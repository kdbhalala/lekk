//! Peek: another agent's live terminal over the current view, without leaving it.
//! Opens from the task list and from Cmd-click on an agent id in terminal text.

use gpui::{div, prelude::*, px, ClickEvent, Context, KeyDownEvent, Window};
use ui::layout::{Axis, Pane};

use super::terminal::{BAR_H, CHROME, OUTER};
use super::theme::{self, c, hint};
use super::Lekk;

const INSET_X: f32 = 24.;
const INSET_Y: f32 = 16.;
const HEADER: f32 = 36.;

impl Lekk {
    pub(super) fn peek_size(&self, window: &Window) -> (usize, usize) {
        let area = self.pane_area(window);
        let (cell_w, cell_h) = self.cell();
        let width = area.w + OUTER - 2. * INSET_X - CHROME;
        let height = area.h + OUTER + BAR_H - 2. * INSET_Y - CHROME - HEADER;
        ((height / cell_h).floor().max(3.) as usize, (width / cell_w).floor().max(10.) as usize)
    }

    /// Show agent `id`: select-free when the current view does not already show it.
    pub(super) fn open_peek(&mut self, id: String, window: &mut Window, cx: &mut Context<Self>) {
        let shown = self.selected.as_deref() == Some(id.as_str())
            || self.layout().is_some_and(|l| l.contains(&Pane::Term(id.clone())));
        if shown || !self.agents.iter().any(|a| a.id == id) {
            return;
        }
        self.screen(id.clone(), cx);
        if self.peek.is_none() {
            self.peek_previous_focus = window.focused(cx);
        }
        self.peek = Some(id);
        window.focus(&self.peek_focus, cx);
        cx.notify();
    }

    pub(super) fn peek_at(&mut self, term: &str, line: &str, index: usize, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(id) = agent_token(line, index)
            .filter(|id| *id != term && self.agents.iter().any(|a| a.id == *id))
        {
            self.open_peek(id.to_owned(), window, cx);
            cx.stop_propagation();
        }
    }

    fn close_peek(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.peek = None;
        if let Some(focus) = self.peek_previous_focus.take() {
            window.focus(&focus, cx);
        }
        cx.notify();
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
            .h(px(HEADER))
            .flex_shrink_0()
            .border_b_1()
            .border_color(c(theme::BORDER))
            .child(theme::dot(&agent.status))
            .child(div().font_weight(gpui::FontWeight::SEMIBOLD).truncate().child(agent.label().to_owned()))
            .child(hint(agent.kind_label().to_owned()))
            .child(div().flex_1())
            .child(theme::button("Keep as tab").id("peek-keep").on_click(cx.listener(move |v, _: &ClickEvent, window, cx| {
                v.close_peek(window, cx);
                let pane = Pane::Term(keep.clone());
                v.edit_layout(|l| l.split(Axis::Row, pane), window, cx);
                v.set_tab(super::Tab::Terminal, window, cx);
            })))
            .child(theme::button("Go to").id("peek-go").on_click(cx.listener(move |v, _: &ClickEvent, window, cx| {
                v.close_peek(window, cx);
                v.select(go.clone(), cx);
                v.set_tab(v.tab, window, cx);
            })))
            .child(theme::ghost("Close").id("peek-close").on_click(cx.listener(|v, _: &ClickEvent, window, cx| {
                v.close_peek(window, cx);
            })));
        let panel = div()
                .absolute()
                .top(px(INSET_Y))
                .left(px(INSET_X))
                .right(px(INSET_X))
                .bottom(px(INSET_Y))
                .flex()
                .flex_col()
                .rounded_md()
                .border_1()
                .border_color(c(theme::ACCENT))
                .bg(c(theme::PANEL))
                .shadow_lg()
                .overflow_hidden()
                .occlude()
                .track_focus(&self.peek_focus)
                .on_key_down(cx.listener(|v, ev: &KeyDownEvent, w, cx| {
                    if let Some(id) = v.peek.clone() {
                        v.on_term_key(&id, ev, w, cx);
                    }
                }))
                .on_mouse_down(gpui::MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .child(bar)
                .child(self.term_view(&id, window, cx));
        // A dimmed backdrop: the view stays in sight, and a click on it closes the peek.
        Some(
            div()
                .absolute()
                .size_full()
                .child(div().id("peek-backdrop").absolute().size_full()
                    .occlude()
                    .bg(gpui::rgba(0x0000_0059))
                    .on_click(cx.listener(|v, _: &ClickEvent, window, cx| {
                        v.close_peek(window, cx);
                    })))
                .child(panel),
        )
    }
}

/// The address under the hit-tested byte index, excluding surrounding punctuation.
fn agent_token(line: &str, index: usize) -> Option<&str> {
    let (before, after) = line.split_at_checked(index)?;
    let boundary = |c: char| c.is_whitespace() || r#""'`()[]{}<>,;"#.contains(c);
    if after.chars().next().is_none_or(boundary) {
        return None;
    }
    let start = before.rfind(boundary).map_or(0, |i| {
        i + line[i..].chars().next().unwrap().len_utf8()
    });
    let end = index + after.find(boundary).unwrap_or(after.len());
    let raw = &line[start..end];
    let trimmed = raw.trim_start_matches(['.', ':']);
    let start = end - trimmed.len();
    let token = trimmed.trim_end_matches(['.', ':']);
    (start..start + token.len()).contains(&index).then_some(token)
}

#[cfg(test)]
mod tests {
    use super::agent_token;

    #[test]
    fn only_the_address_under_the_pointer_is_selected() {
        let line = r#"界 worker-a1 (and "host:worker-b2"), see log"#;
        assert_eq!(agent_token(line, 4), Some("worker-a1"));
        assert_eq!(agent_token(line, line.find("worker-b2").unwrap()), Some("host:worker-b2"));
        assert_eq!(agent_token(line, 3), None);
        assert_eq!(agent_token("worker-a1.", 9), None);
    }
}
