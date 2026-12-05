//! Delegated tasks: the list under the header and the names it shows.

use gpui::{div, prelude::*, px, ClickEvent, Context};
use serde_json::json;
use ui::agents::{parse_tasks, tasks_of};

use super::theme::{self, c, hint};
use super::Lekk;

const ROW_H: f32 = 26.;
/// ponytail: newest three only; add a "show all" when agents run more workers.
const MAX_ROWS: usize = 3;

impl Lekk {
    /// Reload every task from this Mac's daemon.
    pub(super) fn load_tasks(&mut self, cx: &mut Context<Self>) {
        self.call(json!({"cmd":"task_list"}), cx, |v, reply, cx| {
            if let Ok(r) = reply {
                v.tasks = parse_tasks(&r);
                cx.notify();
            }
        });
    }

    /// An agent's name for the task list: its sidebar label, else the daemon's "Title (Kind)".
    pub(super) fn agent_name(&self, id: &str) -> String {
        if let Some(a) = self.agents.iter().find(|a| a.id == id) {
            return a.label().to_owned();
        }
        self.tasks.iter().find_map(|t| match id {
            _ if t.coordinator == id && !t.coordinator_name.is_empty() => Some(t.coordinator_name.clone()),
            _ if t.worker == id && !t.worker_name.is_empty() => Some(t.worker_name.clone()),
            _ => None,
        }).unwrap_or_else(|| "Closed agent".into())
    }

    /// The coordinator of a worker agent, for its sidebar row.
    pub(super) fn coordinator_of(&self, id: &str) -> Option<String> {
        self.tasks.iter().find(|t| t.worker == id).map(|t| self.agent_name(&t.coordinator))
    }

    fn task_rows(&self) -> usize {
        self.selected.as_deref().map_or(0, |id| tasks_of(&self.tasks, id).take(MAX_ROWS).count())
    }

    /// Height of the task list, so terminals fit below it.
    pub(super) fn tasks_h(&self) -> f32 {
        self.task_rows() as f32 * ROW_H
    }

    pub(super) fn tasks_panel(&self, cx: &mut Context<Self>) -> Option<impl IntoElement> {
        let id = self.selected.clone()?;
        if self.task_rows() == 0 {
            return None;
        }
        let rows = tasks_of(&self.tasks, &id).take(MAX_ROWS).map(|t| {
            let (role, peer) = if t.coordinator == id { ("Worker", &t.worker) } else { ("From", &t.coordinator) };
            let peer = peer.clone();
            let dot = if matches!(t.status.as_str(), "active") { "running" } else { t.status.as_str() };
            div()
                .id(format!("task-{}", t.id))
                .flex()
                .items_center()
                .gap_2()
                .px_4()
                .h(px(ROW_H))
                .cursor_pointer()
                .hover(|s| s.bg(c(theme::HOVER)))
                .child(theme::dot(dot))
                .child(hint(role).flex_shrink_0())
                .child(div().flex_shrink_0().max_w(px(220.)).truncate().child(self.agent_name(&peer)))
                .child(hint(t.status.clone()).flex_shrink_0())
                .child(hint(t.last.replace('\n', " ")).flex_1().min_w_0().truncate())
                .on_click(cx.listener(move |v, _: &ClickEvent, window, cx| {
                    v.select(peer.clone(), cx);
                    v.set_tab(v.tab, window, cx);
                }))
        });
        Some(
            div()
                .flex()
                .flex_col()
                .flex_shrink_0()
                .h(px(self.tasks_h()))
                .bg(c(theme::PANEL))
                .border_b_1()
                .border_color(c(theme::BORDER))
                .children(rows),
        )
    }
}
