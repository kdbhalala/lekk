//! Sidebar: agents grouped by project, and the empty states.

use gpui::{div, prelude::*, px, ClickEvent, Context, Div, FontWeight, MouseButton, MouseDownEvent};
use ui::agents::{ago, folder_name, status_word, worktree_projects, AgentRow, WorktreeRow};
use ui::layout::Pane;

use super::theme::{self, c, dot, hint, icon_button, primary};
use super::menu::MenuKind;
use super::Lekk;

impl Lekk {
    /// Sidebar tooltips only while nothing covers the sidebar; a tip would float over a menu or panel.
    pub(super) fn tips(&self) -> bool {
        self.menu.is_none() && self.new_agent.is_none() && self.dialog.is_none() && self.search.is_none()
    }

    fn agent_row(&self, a: &AgentRow, now: u64, cx: &mut Context<Self>) -> impl IntoElement {
        let id = a.id.clone();
        let active = self.selected.as_deref() == Some(a.id.as_str());
        let terminal = a.is_terminal();
        let waiting = a.needs_input();
        let unread = !terminal && self.unread.contains(&a.id);
        let word = if terminal {
            matches!(a.status.as_str(), "done" | "failed").then_some("Exited")
        } else { status_word(&a.status) };
        let word_colour = match a.status.as_str() {
            "waiting" => theme::ACCENT,
            "failed" => theme::RED,
            _ => theme::MUTED,
        };
        let meta = match self.coordinator_of(&a.id) {
            Some(boss) => format!("{} · for {boss}", a.kind_label()),
            None => a.kind_label().to_owned(),
        };
        let name = if terminal && a.title.is_empty() && a.terminal_default.is_empty() { a.kind_label() } else { a.label() };
        let menu_id = a.id.clone();
        let row = div().id(format!("agent-{}", a.id)).group("agent-row");
        super::terminal::draggable(row, Pane::Term(a.id.clone()), name)
            .relative()
            .flex()
            .items_center()
            .gap_2()
            .px_2()
            .py_1()
            .rounded_md()
            .border_1()
            .border_color(c(if active { theme::BORDER } else { theme::PANEL }))
            .cursor_pointer()
            .when(waiting, |d| d.bg(c(theme::AMBER_DIM)))
            .when(active && !waiting, |d| d.bg(c(theme::RAISED)))
            .when(!active && !waiting, |d| d.hover(|s| s.bg(c(theme::HOVER))))
            .ml_6()
            .when(!terminal, |d| d.child(dot(&a.status)))
            .when(terminal, |d| d.child(hint("›_").font_family(theme::MONO)))
            .child(
                div()
                    .flex()
                    .flex_col()
                    .flex_1()
                    .min_w_0()
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_2()
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .truncate()
                                    .when(unread, |d| d.font_weight(FontWeight::SEMIBOLD))
                                    .child(name.to_owned()),
                            )
                            .when(unread, |d| {
                                d.child(div().size(px(6.)).flex_shrink_0().rounded_full().bg(c(theme::ACCENT)))
                            })
                            .when_some(word.filter(|_| terminal), |d, word| {
                                d.child(hint(word).flex_shrink_0().group_hover("agent-row", |s| s.opacity(0.)))
                            })
                            .when_some(a.active_at.filter(|_| !terminal), |d, at| {
                                d.child(hint(ago(now, at)).flex_shrink_0().group_hover("agent-row", |s| s.opacity(0.)))
                            }),
                    )
                    .when(!terminal, |d| d.child(
                        div()
                            .flex()
                            .items_center()
                            .gap_2()
                            .text_xs()
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .truncate()
                                    .text_color(c(theme::MUTED))
                                    .child(meta),
                            )
                            .when_some(word, |d, w| {
                                d.child(div().flex_shrink_0().text_color(c(word_colour)).child(w))
                            }),
                    )),
            )
            .child(
                icon_button("…").id(format!("agent-menu-{}", a.id)).when(self.tips(), |d| theme::tip(d, if terminal { "Terminal actions" } else { "Agent actions" }))
                    .absolute()
                    .top_1()
                    .right_1()
                    .bg(c(theme::HOVER))
                    .opacity(0.)
                    .group_hover("agent-row", |s| s.opacity(1.))
                    .on_mouse_down(MouseButton::Left, {
                        let id = menu_id.clone();
                        cx.listener(move |v, ev: &MouseDownEvent, _, cx| {
                            cx.stop_propagation();
                            v.open_menu(MenuKind::Agent(id.clone()), ev.position, cx);
                        })
                    }),
            )
            .on_mouse_down(MouseButton::Right, cx.listener(move |v, ev: &MouseDownEvent, _, cx| {
                v.open_menu(MenuKind::Agent(menu_id.clone()), ev.position, cx);
            }))
            .on_click(cx.listener(move |v, event: &ClickEvent, window, cx| {
                if terminal && event.click_count() == 2 {
                    v.open_rename(&id, window, cx);
                    return;
                }
                v.select(id.clone(), cx);
                v.set_tab(v.tab, window, cx);
            }))
    }

    fn project_heading(&self, repo: &str, cx: &mut Context<Self>) -> Div {
        let name = folder_name(repo);
        let project = repo.to_owned();
        let create = project.clone();
        div().flex().items_center().gap_2().pl_2().pt_3().pb_1()
            .child(badge(name))
            .child(div().flex_1().truncate().font_weight(FontWeight::SEMIBOLD).child(name.to_owned()))
            .child(icon_button("…").id(format!("project-menu-{repo}")).on_mouse_down(
                MouseButton::Left, cx.listener(move |v, ev: &MouseDownEvent, _, cx| {
                    cx.stop_propagation();
                    v.open_menu(MenuKind::Project(project.clone()), ev.position, cx);
                }),
            ))
            .child(icon_button("+").id(format!("new-worktree-{repo}"))
                .when(self.tips(), |d| theme::tip(d, "New worktree"))
                .on_click(cx.listener(move |v, _, window, cx| v.open_worktree_dialog(create.clone(), window, cx))))
    }

    fn worktree_row(&self, tree: &WorktreeRow, cx: &mut Context<Self>) -> impl IntoElement {
        let collapsed = self.collapsed_worktrees.contains(&tree.path);
        let selected = self.selected.as_deref() == Some(tree.id().as_str());
        let (fold, agent, terminal, menu, select) =
            (tree.path.clone(), tree.path.clone(), tree.path.clone(), tree.path.clone(), tree.id());
        div().id(tree.id()).group("worktree-row").relative()
            .flex().items_center().gap_1().ml_1().pr_1().h(px(28.)).rounded_md()
            .cursor_pointer()
            .when(selected, |d| d.bg(c(theme::RAISED)))
            .hover(|s| s.bg(c(theme::HOVER)))
            .child(icon_button(if collapsed { "▸" } else { "▾" }).id("fold")
                .on_mouse_down(MouseButton::Left, cx.listener(move |v, _, _, cx| {
                    cx.stop_propagation();
                    if !v.collapsed_worktrees.remove(&fold) {
                        v.collapsed_worktrees.insert(fold.clone());
                    }
                    cx.notify();
                })))
            .child(div().min_w_0().truncate().group_hover("worktree-row", |s| s.max_w(px(88.))).child(tree.label().to_owned()))
            .when(tree.main(), |d| d.child(hint("main folder").flex_shrink_0().group_hover("worktree-row", |s| s.opacity(0.))))
            .child(div().absolute().right_1().flex().items_center().gap_1()
                .bg(c(theme::HOVER)).invisible().group_hover("worktree-row", |s| s.visible())
                .child(theme::ghost("+ Agent").id("add-agent").text_xs()
                    .on_mouse_down(MouseButton::Left, cx.listener(move |v, _, window, cx| {
                        cx.stop_propagation();
                        v.open_new_agent(Some(agent.clone()), window, cx);
                    })))
                .child(theme::ghost("+ Terminal").id("add-terminal").text_xs()
                    .on_mouse_down(MouseButton::Left, cx.listener(move |v, _, window, cx| {
                        cx.stop_propagation();
                        v.new_terminal(terminal.clone(), window, cx);
                    })))
                .child(icon_button("…").id("worktree-menu")
                    .on_mouse_down(MouseButton::Left, cx.listener(move |v, ev: &MouseDownEvent, _, cx| {
                        cx.stop_propagation();
                        v.open_menu(MenuKind::Worktree(menu.clone()), ev.position, cx);
                    }))))
            .on_click(cx.listener(move |v, _, window, cx| {
                v.select(select.clone(), cx);
                v.set_tab(v.tab, window, cx);
            }))
    }

    pub(super) fn sidebar(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let now = super::unix_now();
        let mut list = div()
            .id("agent-list")
            .flex()
            .flex_col()
            .flex_1()
            .min_h_0()
            .overflow_y_scroll()
            .px_2()
            .pb_2()
            .gap_1();
        if self.agents.is_empty() && self.worktrees.is_empty() && self.machines.is_empty() {
            list = list.child(
                hint("No projects yet.")
                    .px_2()
                    .pt_2(),
            );
        }
        let all = worktree_projects(&self.worktrees, &self.agents);
        // With machines added, each machine is a section: header, then its projects behind a left rule.
        let sections = !self.machines.is_empty();
        let hosts = std::iter::once(None).chain(self.machines.iter().map(Some));
        for m in hosts.filter(|m| sections || m.is_none()) {
            let host = m.map_or("", |m| m.host.as_str());
            if sections {
                list = list.child(self.machine_header(m, cx));
            }
            if sections && self.collapsed.contains(host) {
                continue;
            }
            let mut body = div().flex().flex_col().gap_1()
                .when(sections, |d| d.ml_3().pl_1().border_l_1().border_color(c(theme::BORDER)));
            let mut last = None;
            for (tree, rows) in all.iter().filter(|(tree, _)| ui::machines::host_of(&tree.repo).unwrap_or("") == host) {
                if last != Some(tree.repo.as_str()) {
                    body = body.child(self.project_heading(&tree.repo, cx));
                    last = Some(tree.repo.as_str());
                }
                body = body.child(self.worktree_row(tree, cx));
                if !self.collapsed_worktrees.contains(&tree.path) {
                    for a in rows {
                        body = body.child(self.agent_row(a, now, cx));
                    }
                }
            }
            if sections && last.is_none() && !all.is_empty() {
                body = body.child(hint("No projects yet.").px_2().py_1());
            }
            list = list.child(body);
        }
        list = list.child(
            theme::ghost("+ Add machine")
                .id("add-machine")
                .mt_3()
                .when(self.tips(), |d| theme::tip(d, "Run agents on another computer over ssh"))
                .on_click(cx.listener(|v, _: &ClickEvent, _, cx| v.open_add_machine(cx))),
        );
        div()
            .flex()
            .flex_col()
            .w(px(super::SIDEBAR_W))
            .flex_shrink_0()
            .h_full()
            .bg(c(theme::PANEL))
            .border_r_1()
            .border_color(c(theme::BORDER))
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .pl_4()
                    .pr_2()
                    .h(px(44.))
                    .child(
                        div()
                            .text_xs()
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(c(theme::MUTED))
                            .child("PROJECTS"),
                    )
                    .child(
                        div()
                            .flex()
                            .gap_1()
                            .child(
                                icon_button("").id("search").child(theme::magnifier()).when(self.tips(), |d| theme::tip(d, "Search chats  ⇧⌘F"))
                                    .on_click(cx.listener(|v, _, w, cx| v.open_search(w, cx))),
                            )
                            .child(
                                icon_button("+").id("add-project").when(self.tips(), |d| theme::tip(d, "Add project"))
                                    .on_click(cx.listener(|v, _: &ClickEvent, window, cx| {
                                        v.open_project_dialog(window, cx)
                                    })),
                            ),
                    ),
            )
            .child(list)
    }
}

/// Two letters of the project name on a tinted square.
fn badge(name: &str) -> Div {
    let letters: String = name
        .chars()
        .filter(|c| c.is_alphanumeric())
        .take(2)
        .collect();
    div()
        .size(px(20.))
        .flex_shrink_0()
        .flex()
        .items_center()
        .justify_center()
        .rounded_md()
        .bg(c(theme::ACCENT_DIM))
        .text_color(c(theme::ACCENT))
        .text_xs()
        .font_weight(FontWeight::BOLD)
        .child(letters.to_uppercase())
}

/// A title and one muted line in the middle of the main area.
pub(super) fn centered(title: &str, line: &str) -> Div {
    div()
        .flex()
        .flex_col()
        .flex_1()
        .h_full()
        .items_center()
        .justify_center()
        .gap_2()
        .child(
            div()
                .text_size(px(theme::TITLE_SIZE))
                .font_weight(FontWeight::SEMIBOLD)
                .child(title.to_string()),
        )
        .child(div().text_color(c(theme::MUTED)).child(line.to_string()))
}

pub(super) fn empty_state(cx: &mut Context<Lekk>) -> impl IntoElement {
    centered(
        "Add a project",
        "Choose a Git repository to see its worktrees.",
    )
    .child(div().pt_2().child(
        primary("Add project").id("empty-new-agent").on_click(
            cx.listener(|v, _: &ClickEvent, window, cx| v.open_project_dialog(window, cx)),
        ),
    ))
}
