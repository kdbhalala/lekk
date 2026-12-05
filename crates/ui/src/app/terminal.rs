//! Terminal tab: the pane layout of the selected agent. A pane shows a terminal, the chat, the diff
//! or the browser. Keys go to the focused terminal's PTY while it has focus.

use gpui::{
    div, font, prelude::*, px, relative, rgb, AnyElement, ClickEvent, Context, Div, DragMoveEvent,
    Hsla, KeyDownEvent, MouseButton, MouseDownEvent, Render, ScrollDelta, ScrollEvent, SharedString,
    StyledText, TextRun, Window,
};
use serde_json::json;
use ui::layout::{drop_zone, Axis, Dir, Layout, Node, Pane, Rect, Zone, GAP};
use ui::screen::{key_bytes, Glyph, Screen};

use super::theme::{self, c};
use super::{Lekk, CELL_H, HEADER_H, SIDEBAR_W, STATUS_H, TITLEBAR_H};

/// Height of the tab bar above the panes.
pub(super) const BAR_H: f32 = 2. * CELL_H;
/// Height of a pane's title row. Only shown with two or more panes.
const TITLE_H: f32 = 22.;
/// Pane border and padding, both sides together.
pub(super) const CHROME: f32 = 10.;
/// Padding around the pane area, both sides together.
pub(super) const OUTER: f32 = 16.;
/// One resize key press moves a divider by this share of its split.
const RESIZE_STEP: f32 = 0.05;

/// A tab or sidebar agent being dragged onto a pane.
pub(super) struct Dragged(pub Pane);
/// A divider being dragged: the path of its split.
struct Divider(Vec<bool>);

/// The drag preview that follows the pointer. Empty for a divider.
pub(super) struct DragLabel(SharedString);

impl Render for DragLabel {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div().when(!self.0.is_empty(), |d| {
            d.px_2()
                .py_1()
                .rounded_md()
                .bg(c(theme::RAISED))
                .border_1()
                .border_color(c(theme::ACCENT))
                .text_color(c(theme::TEXT))
                .child(self.0.clone())
        })
    }
}

/// Make `d` draggable onto a pane as `pane`, with `label` under the pointer.
pub(super) fn draggable(d: gpui::Stateful<Div>, pane: Pane, label: &str) -> gpui::Stateful<Div> {
    let label = SharedString::from(label.to_owned());
    d.on_drag(Dragged(pane), move |_, _, _, cx| {
        cx.new(|_| DragLabel(label.clone()))
    })
}

/// One terminal row as styled text. Runs share colours, so one row is few runs.
fn term_line(glyphs: &[Glyph]) -> (SharedString, StyledText) {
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
    let text = SharedString::from(text);
    (text.clone(), StyledText::new(text).with_runs(runs))
}

/// The highlight that shows where a dragged tab will land.
fn zone_overlay(z: Zone) -> Div {
    let d = div().absolute().opacity(0.35).bg(c(theme::ACCENT));
    match z {
        Zone::Center => d.top_0().left_0().size_full(),
        Zone::Left => d.top_0().left_0().h_full().w(relative(0.5)),
        Zone::Right => d.top_0().right_0().h_full().w(relative(0.5)),
        Zone::Top => d.top_0().left_0().w_full().h(relative(0.5)),
        Zone::Bottom => d.bottom_0().left_0().w_full().h(relative(0.5)),
    }
}

fn pane_key(p: &Pane) -> String {
    match p {
        Pane::Term(id) => format!("term-{id}"),
        Pane::Chat => "chat".into(),
        Pane::Diff => "diff".into(),
        Pane::Browser => "browser".into(),
    }
}

impl Lekk {
    pub(super) fn layout(&self) -> Option<&Layout> {
        self.layouts.get(self.selected.as_ref()?)
    }

    pub(super) fn layout_mut(&mut self) -> Option<&mut Layout> {
        let id = self.selected.clone()?;
        Some(
            self.layouts
                .entry(id.clone())
                .or_insert_with(|| Layout::new(Pane::Term(id))),
        )
    }

    /// The terminal that reads keys: the focused pane's, or the agent's own.
    pub(super) fn term_id(&self) -> Option<String> {
        match self.layout().map(|l| &l.focus) {
            Some(Pane::Term(id)) => Some(id.clone()),
            Some(_) => None,
            None => self.selected.clone(),
        }
    }

    /// The pane area in pixels, from the window size.
    pub(super) fn pane_area(&self, window: &Window) -> Rect {
        let vp = window.viewport_size();
        let banner = self.banner_h();
        Rect {
            x: 0.,
            y: 0.,
            w: (f32::from(vp.width) - SIDEBAR_W - OUTER).max(0.),
            h: (f32::from(vp.height) - if self.selected_agent().is_some_and(|a| a.is_terminal()) { TITLEBAR_H } else { HEADER_H } - STATUS_H - banner - BAR_H - OUTER).max(0.),
        }
    }

    /// Terminal sizes in (rows, cols) for the panes of the selected layout.
    pub(super) fn term_sizes(&self, window: &Window) -> Vec<(String, (usize, usize))> {
        let Some(l) = self.layout() else {
            return Vec::new();
        };
        term_cells(l, self.pane_area(window), self.cell())
    }

    /// The saved layout of agent `id`, once per run. Panes of gone agents are dropped.
    pub(super) fn load_layout(&mut self, id: String, cx: &mut Context<Self>) {
        if self.layouts.contains_key(&id) {
            return;
        }
        let default = Layout::new(Pane::Term(id.clone()));
        self.layouts.insert(id.clone(), default.clone());
        self.call(
            json!({"cmd": "layout_get", "id": id}),
            cx,
            move |v, reply, cx| {
                let saved = reply.ok().and_then(|r| {
                    let text = r["layout"].as_str()?.to_owned();
                    Layout::from_json(&serde_json::from_str(&text).ok()?)
                });
                let Some(mut saved) = saved else {
                    return;
                };
                let agents = &v.agents;
                let live = saved.retain(|p| match p {
                    Pane::Term(t) => agents.iter().any(|a| &a.id == t),
                    _ => true,
                });
                if live && v.layouts.get(&id) == Some(&default) {
                    v.layouts.insert(id, saved);
                    cx.notify();
                }
            },
        );
    }

    fn save_layout(&self, cx: &mut Context<Self>) {
        if let (Some(id), Some(l)) = (self.selected.clone(), self.layout()) {
            let req = json!({"cmd": "layout_set", "id": id, "layout": l.to_json().to_string()});
            self.call(req, cx, Self::report);
        }
    }

    /// Change the selected layout. A change is saved and the focused pane gets the keyboard.
    pub(super) fn edit_layout(
        &mut self,
        f: impl FnOnce(&mut Layout) -> bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.layout_mut().is_some_and(f) {
            self.save_layout(cx);
            self.focus_pane(window, cx);
            cx.notify();
        }
    }

    /// Open the Terminal on the agent's own pane when it waits for input, so its question is in view
    /// rather than a shell tab left open earlier.
    pub(super) fn show_agent_if_waiting(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        match self.selected_agent().filter(|a| a.needs_input()).map(|a| Pane::Term(a.id.clone())) {
            Some(pane) => {
                self.edit_layout(|l| show(l, pane), window, cx);
                self.focus_pane(window, cx);
            }
            None => self.focus_pane(window, cx),
        }
    }

    pub(super) fn focus_pane(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        match self.layout().map(|l| l.focus.clone()) {
            Some(Pane::Chat) => window.focus(&self.prompt_focus, cx),
            Some(Pane::Diff | Pane::Browser) => window.focus(&self.focus, cx),
            Some(Pane::Term(_)) | None => window.focus(&self.term_focus, cx),
        }
    }

    pub(super) fn zoom_pane(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.edit_layout(toggle_zoom, window, cx);
    }

    /// Pane keys on the Terminal tab, all with Cmd. True when handled.
    pub(super) fn pane_key(
        &mut self,
        ev: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let k = &ev.keystroke;
        let m = k.modifiers;
        let dir = match k.key.as_str() {
            "left" => Some(Dir::Left),
            "right" => Some(Dir::Right),
            "up" => Some(Dir::Up),
            "down" => Some(Dir::Down),
            _ => None,
        };
        match (k.key.as_str(), dir) {
            (_, Some(d)) if m.alt => {
                let area = self.pane_area(window);
                self.edit_layout(|l| l.focus_dir(d, area), window, cx);
            }
            (_, Some(d)) if m.control => self.edit_layout(|l| l.resize(d, RESIZE_STEP), window, cx),
            ("d", _) => self.spawn_shell(Some(if m.shift { Axis::Col } else { Axis::Row }), None, window, cx),
            ("w", _) => self.edit_layout(close_focused, window, cx),
            ("]", _) => self.edit_layout(|l| cycle(l, 1), window, cx),
            ("[", _) => self.edit_layout(|l| cycle(l, -1), window, cx),
            ("enter", _) if m.shift => self.edit_layout(toggle_zoom, window, cx),
            _ => return false,
        }
        true
    }

    /// A key pressed while the terminal has focus: send its bytes to the focused terminal as input.
    pub(super) fn on_term_key(&mut self, id: &str, ev: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        if self.menu_key(ev, cx) {
            return cx.stop_propagation();
        }
        if self.on_shortcut(ev, window, cx) {
            return;
        }
        let k = &ev.keystroke;
        let all = self.term_all.take();
        if k.modifiers.platform {
            match k.key.as_str() {
                "a" => self.term_all = Some(id.to_owned()),
                "c" if all.as_deref() == Some(id) => {
                    if let Some(screen) = self.screens.get(id) {
                        cx.write_to_clipboard(gpui::ClipboardItem::new_string(screen.text()));
                    }
                    self.term_all = all;
                }
                _ => return self.term_all = all,
            }
            cx.stop_propagation();
            return cx.notify();
        }
        if all.is_some() {
            cx.notify();
        }
        let app_cursor = self.screens.get(id).is_some_and(Screen::app_cursor);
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
        if let Some(screen) = self.screens.get_mut(id) {
            screen.scroll_to_bottom();
        }
        self.call(
            json!({"cmd": "input", "id": id, "data": data}),
            cx,
            Self::report,
        );
    }

    /// The agent's terminal and its shells, with tab labels.
    fn term_tabs(&self) -> Vec<(String, String)> {
        let parent = self.selected.as_deref().unwrap_or_default();
        let label = self.selected_agent().filter(|a| a.is_terminal()).map_or("Agent", |a| {
            if a.title.is_empty() { a.kind_label() } else { &a.title }
        });
        let mut ids = vec![(parent.to_owned(), label.to_owned())];
        for a in self
            .agents
            .iter()
            .filter(|a| a.kind == "shell" && a.parent == parent)
        {
            ids.push((a.id.clone(), format!("Shell {}", ids.len())));
        }
        ids
    }

    fn pane_label(&self, p: &Pane) -> String {
        match p {
            Pane::Term(id) => self
                .term_tabs()
                .into_iter()
                .find(|(t, _)| t == id)
                .map(|(_, label)| label)
                .or_else(|| {
                    let a = self.agents.iter().find(|a| &a.id == id)?;
                    Some(a.label().to_owned())
                })
                .unwrap_or_else(|| id.clone()),
            Pane::Chat => "Chat".into(),
            Pane::Diff => "Diff".into(),
            Pane::Browser => "Browser".into(),
        }
    }

    pub(super) fn terminal(&self, window: &Window, cx: &mut Context<Self>) -> impl IntoElement {
        let current = self.term_id();
        let mut bar = div()
            .flex()
            .gap_1()
            .px_2()
            .h(px(BAR_H))
            .items_center()
            .bg(c(theme::PANEL))
            .border_b_1()
            .border_color(c(theme::BORDER));
        for (id, label) in self.term_tabs() {
            let tab = theme::ghost(&label)
                .id(format!("term-{id}"))
                .when(current.as_ref() == Some(&id), |d| {
                    d.bg(c(theme::RAISED)).text_color(c(theme::TEXT))
                });
            let pane = Pane::Term(id);
            bar = bar.child(draggable(tab, pane.clone(), &label).on_click(cx.listener(
                move |v, _: &ClickEvent, window, cx| {
                    let pane = pane.clone();
                    v.edit_layout(|l| show(l, pane), window, cx);
                },
            )));
        }
        bar = bar.child(div().flex_1());
        for (label, help, split) in [
            ("+ Shell", "New shell in this worktree", None),
            ("Split right", "Split right  ⌘D", Some(Axis::Row)),
            ("Split down", "Split down  ⇧⌘D", Some(Axis::Col)),
        ] {
            bar = bar.child(theme::tip(theme::ghost(label).id(label), help).on_click(cx.listener(
                move |v, _: &ClickEvent, w, cx| {
                    w.focus(&v.term_focus, cx);
                    v.spawn_shell(split, None, w, cx)
                },
            )));
        }
        let panes = div()
            .flex()
            .flex_1()
            .min_h_0()
            .p_2()
            .track_focus(&self.term_focus)
            .on_key_down(cx.listener(|v, ev: &KeyDownEvent, w, cx| {
                if let Some(id) = v.term_id() {
                    v.on_term_key(&id, ev, w, cx);
                }
            }))
            .when_some(self.layout(), |d, l| {
                let multi = l.panes().len() > 1;
                d.child(if l.zoom {
                    self.pane_el(&l.focus, multi, window, cx)
                } else {
                    self.node_el(&l.root, Vec::new(), multi, window, cx)
                })
            });
        div()
            .flex()
            .flex_col()
            .flex_1()
            .min_h_0()
            .child(bar)
            .child(panes)
    }

    fn node_el(
        &self,
        n: &Node,
        path: Vec<bool>,
        multi: bool,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let Node::Split { axis, ratio, a, b } = n else {
            let Node::Leaf(p) = n else { unreachable!() };
            return self.pane_el(p, multi, window, cx);
        };
        let row = *axis == Axis::Row;
        let side = |s: bool| {
            let mut p = path.clone();
            p.push(s);
            p
        };
        let first = div()
            .flex()
            .flex_shrink_0()
            .min_w_0()
            .min_h_0()
            .map(|d| {
                if row {
                    d.h_full().w(relative(*ratio))
                } else {
                    d.w_full().h(relative(*ratio))
                }
            })
            .child(self.node_el(a, side(false), multi, window, cx));
        let second = div()
            .flex()
            .flex_1()
            .min_w_0()
            .min_h_0()
            .child(self.node_el(b, side(true), multi, window, cx));
        let divider = div()
            .id(SharedString::from(format!("divider-{path:?}")))
            .flex_shrink_0()
            .rounded_md()
            .hover(|s| s.bg(c(theme::ACCENT_DIM)))
            .map(|d| {
                if row {
                    d.w(px(GAP)).h_full().cursor_col_resize()
                } else {
                    d.h(px(GAP)).w_full().cursor_row_resize()
                }
            })
            .on_drag(Divider(path.clone()), |_, _, _, cx| {
                cx.new(|_| DragLabel(SharedString::default()))
            });
        div()
            .id(SharedString::from(format!("split-{path:?}")))
            .flex()
            .when(!row, |d| d.flex_col())
            .size_full()
            .min_w_0()
            .min_h_0()
            .on_drag_move(cx.listener(move |v, e: &DragMoveEvent<Divider>, _, cx| {
                if e.drag(cx).0 != path {
                    return;
                }
                let (pos, o, s) = (e.event.position, e.bounds.origin, e.bounds.size);
                let r = if row {
                    f32::from(pos.x - o.x) / f32::from(s.width)
                } else {
                    f32::from(pos.y - o.y) / f32::from(s.height)
                };
                if let Some(l) = v.layout_mut() {
                    l.set_ratio(&path, r);
                    cx.notify();
                }
            }))
            // Save once when the drag ends, not on every move.
            .on_drop(cx.listener(|v, _: &Divider, _, cx| v.save_layout(cx)))
            .child(first)
            .child(divider)
            .child(second)
            .into_any_element()
    }

    fn pane_el(
        &self,
        p: &Pane,
        multi: bool,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let focused = self.layout().is_some_and(|l| &l.focus == p);
        let accent = focused && (multi || self.term_focus.is_focused(window));
        let body = match p {
            Pane::Term(id) => self.term_view(id, window, cx).into_any_element(),
            Pane::Chat => self.chat_tab(window, cx).into_any_element(),
            Pane::Diff => {
                let area = self.pane_area(window);
                let width = self
                    .layout()
                    .and_then(|l| l.rects(area).into_iter().find(|(pane, _)| pane == p))
                    .map_or(area.w, |(_, rect)| rect.w);
                self.diff_panel(width, window, cx).into_any_element()
            }
            Pane::Browser => self.browser_panel(window, cx).into_any_element(),
        };
        let zone = self
            .drop_target
            .as_ref()
            .filter(|(t, _)| t == p)
            .map(|(_, z)| *z);
        let (focus, hover, drop) = (p.clone(), p.clone(), p.clone());
        div()
            .id(SharedString::from(format!("pane-{}", pane_key(p))))
            .relative()
            .flex()
            .flex_col()
            .size_full()
            .min_w_0()
            .min_h_0()
            .overflow_hidden()
            .rounded_md()
            .border_1()
            .border_color(c(if accent { theme::ACCENT } else { theme::BORDER }))
            .capture_any_mouse_down(cx.listener(move |v, _, _, cx| {
                if let Some(l) = v.layout_mut() {
                    if l.focus != focus {
                        l.focus = focus.clone();
                        cx.notify();
                    }
                }
            }))
            .on_drag_move(cx.listener(move |v, e: &DragMoveEvent<Dragged>, _, cx| {
                let (b, pos) = (e.bounds, e.event.position);
                let target = b.contains(&pos).then(|| {
                    let r = Rect {
                        x: f32::from(b.origin.x),
                        y: f32::from(b.origin.y),
                        w: f32::from(b.size.width),
                        h: f32::from(b.size.height),
                    };
                    (
                        hover.clone(),
                        drop_zone(r, f32::from(pos.x), f32::from(pos.y)),
                    )
                });
                let mine = v.drop_target.as_ref().is_some_and(|(t, _)| *t == hover);
                if (target.is_some() || mine) && v.drop_target != target {
                    v.drop_target = target;
                    cx.notify();
                }
            }))
            .on_drop(cx.listener(move |v, d: &Dragged, w, cx| {
                let zone = v.drop_target.take().map_or(Zone::Center, |(_, z)| z);
                let pane = d.0.clone();
                v.edit_layout(|l| l.insert(&drop, pane, zone), w, cx);
            }))
            .when(multi, |d| d.child(self.pane_title(p, focused, cx)))
            .child(body)
            .when_some(zone, |d, z| d.child(zone_overlay(z)))
            .into_any_element()
    }

    fn pane_title(&self, p: &Pane, focused: bool, cx: &mut Context<Self>) -> impl IntoElement {
        let zoomed = self.layout().is_some_and(|l| l.zoom);
        let icon = |label: &'static str, key: String| {
            theme::ghost(label).id(SharedString::from(key)).py_0()
        };
        let (z, x) = (p.clone(), p.clone());
        div()
            .flex()
            .flex_shrink_0()
            .items_center()
            .gap_1()
            .h(px(TITLE_H))
            .px_2()
            .text_xs()
            .bg(c(if focused { theme::RAISED } else { theme::PANEL }))
            .text_color(c(if focused { theme::TEXT } else { theme::MUTED }))
            .child(div().flex_1().truncate().child(self.pane_label(p)))
            .child(
                theme::tip(
                    icon(
                        if zoomed { "Unzoom" } else { "Zoom" },
                        format!("zoom-{}", pane_key(p)),
                    ),
                    "Zoom pane  ⇧⌘Return",
                )
                .on_click(cx.listener(move |v, _: &ClickEvent, w, cx| {
                    let z = z.clone();
                    v.edit_layout(
                        |l| {
                            l.focus = z;
                            toggle_zoom(l)
                        },
                        w,
                        cx,
                    )
                })),
            )
            .child(theme::tip(icon("×", format!("close-{}", pane_key(p))), "Close pane  ⌘W").on_click(
                cx.listener(move |v, _: &ClickEvent, w, cx| v.edit_layout(|l| l.close(&x), w, cx)),
            ))
    }

    pub(super) fn new_terminal(&mut self, path: String, window: &Window, cx: &mut Context<Self>) {
        let host = ui::machines::host_of(&path);
        let id = host.map_or_else(|| super::new_agent::session_id("term"),
            |h| format!("{h}:{}", super::new_agent::session_id("term")));
        let layout = Layout::new(Pane::Term(id.clone()));
        let (rows, cols) = term_cells(&layout, self.pane_area(window), self.cell())
            .into_iter().next().map_or((self.rows, self.cols), |(_, size)| size);
        let request = json!({"cmd":"spawn","id":id,"kind":"shell","worktree":path,"rows":rows,"cols":cols});
        let window = window.window_handle();
        self.call(request, cx, move |v, reply, cx| match reply {
            Ok(_) => v.refresh_select(id, window, cx),
            Err(e) => v.report(Err(e), cx),
        });
    }

    /// Start a shell in the agent's worktree. `None` shows it in the focused pane; an axis splits.
    /// `run` is typed into the new shell and submitted.
    pub(super) fn spawn_shell(&mut self, split: Option<Axis>, run: Option<String>, window: &Window, cx: &mut Context<Self>) {
        let Some(a) = self.selected_agent() else {
            return;
        };
        let parent = a.id.clone();
        // A shell under a remote agent runs on that machine, so its id carries the same prefix.
        let host = ui::machines::host_of(&parent).map_or(String::new(), |h| format!("{h}:"));
        let id = format!(
            "{host}shell-{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default()
                .as_nanos()
        );
        // Start the shell at the size its pane will have, so its first prompt is drawn
        // at the final width instead of being redrawn after a resize.
        let mut planned = self.layout().cloned().unwrap_or_else(|| Layout::new(Pane::Term(parent.clone())));
        place(&mut planned, split, Pane::Term(id.clone()));
        let (rows, cols) = term_cells(&planned, self.pane_area(window), self.cell()).into_iter()
            .find(|(p, _)| *p == id).map_or((self.rows, self.cols), |(_, size)| size);
        let req = json!({"cmd":"spawn","id":id,"kind":"shell","parent":parent,"worktree":a.worktree,"rows":rows,"cols":cols});
        self.pane_sizes.insert(id.clone(), (rows, cols));
        self.call(req, cx, move |v, reply, cx| {
            match reply {
                Err(e) => v.error = Some(e),
                Ok(_) => {
                    // Typed on the shell's first output, so it lands after the prompt.
                    if let Some(command) = run {
                        v.quick_pending.insert(id.clone(), command);
                    }
                    if v.selected.as_ref() == Some(&parent) {
                        let pane = Pane::Term(id);
                        let changed = v.layout_mut().is_some_and(|l| place(l, split, pane));
                        if changed {
                            v.save_layout(cx);
                        }
                    }
                    v.refresh(cx);
                }
            }
            cx.notify();
        });
    }

    /// Wheel over terminal `id`: scroll its scrollback, or send arrows to a full-screen program.
    fn term_scroll(&mut self, id: &str, ev: &ScrollEvent, cx: &mut Context<Self>) {
        let speed = self.scroll_lines() as f32;
        let lines = match ev.delta {
            // A wheel notch is about one line; the setting says how many lines it moves.
            ScrollDelta::Lines(p) => p.y * speed,
            ScrollDelta::Pixels(p) => f32::from(p.y) / self.cell().1 * speed / 3.,
        } + self.scroll_rest;
        let whole = lines.trunc();
        self.scroll_rest = lines - whole;
        if whole == 0. {
            return;
        }
        let Some(screen) = self.screens.get_mut(id) else { return };
        if screen.alt_screen() {
            let arrow = if whole > 0. { "up" } else { "down" };
            let data = key_bytes(arrow, None, false, false, false, screen.app_cursor()).unwrap_or_default()
                .repeat(whole.abs() as usize);
            self.call(json!({"cmd": "input", "id": id, "data": data}), cx, Self::report);
        } else {
            screen.scroll(whole as i32);
            cx.notify();
        }
        cx.stop_propagation();
    }

    pub(super) fn term_view(&self, id: &str, window: &Window, cx: &mut Context<Self>) -> Div {
        let pane = Pane::Term(id.to_owned());
        let size = self.terminal_font_size();
        let cell_h = self.cell().1;
        let all = self.term_all.as_deref() == Some(id);
        let scroll_id = id.to_owned();
        let fg = theme::colour(theme::TEXT);
        let bg = theme::colour(theme::CODE_BG);
        let is_peek = self.peek.as_deref() == Some(id);
        let cursor = (if is_peek { self.peek_focus.is_focused(window) } else {
            self.term_focus.is_focused(window) && self.term_id().as_deref() == Some(id)
        })
            .then_some(theme::colour(theme::ACCENT));
        let mut view = div()
            .flex_1()
            .min_h_0()
            .min_w_0()
            .overflow_hidden()
            .p_1()
            .flex()
            .flex_col()
            .bg(rgb(bg))
            .font_family(theme::MONO)
            .text_size(px(size))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |v, _: &MouseDownEvent, window, cx| {
                    v.term_all = None;
                    if is_peek {
                        window.focus(&v.peek_focus, cx);
                    } else {
                        if let Some(l) = v.layout_mut() {
                            l.focus = pane.clone();
                        }
                        window.focus(&v.term_focus, cx);
                    }
                    cx.stop_propagation();
                    cx.notify();
                }),
            )
            .on_scroll(cx.listener(move |v, ev: &ScrollEvent, _, cx| v.term_scroll(&scroll_id, ev, cx)));
        if let Some(screen) = self.screens.get(id) {
            for r in 0..screen.rows() {
                let term = id.to_owned();
                let (line, styled) = term_line(&screen.themed_row(r, fg, bg, cursor));
                let layout = styled.layout().clone();
                view = view.child(
                    div()
                        .on_mouse_down(MouseButton::Left, cx.listener(move |v, e: &MouseDownEvent, w, cx| {
                            if e.modifiers.platform {
                                if let Ok(index) = layout.index_for_position(e.position) {
                                    v.peek_at(&term, &line, index, w, cx);
                                }
                            }
                        }))
                        .h(px(cell_h))
                        .line_height(px(cell_h))
                        .when(all, |d| d.bg(c(theme::ACCENT_DIM)))
                        .whitespace_nowrap()
                        .child(styled),
                );
            }
        }
        view
    }
}

/// Focus `pane` if it shows, else show it in the focused pane.
/// Rows and columns of each terminal pane in `l` when it fills `area`.
fn term_cells(l: &Layout, area: Rect, (cell_w, cell_h): (f32, f32)) -> Vec<(String, (usize, usize))> {
    let rects = l.rects(area);
    let title = if rects.len() > 1 { TITLE_H } else { 0. };
    rects
        .into_iter()
        .filter_map(|(p, r)| match p {
            Pane::Term(id) => Some((
                id,
                (
                    ((r.h - CHROME - title) / cell_h).floor().max(3.) as usize,
                    ((r.w - CHROME) / cell_w).floor().max(10.) as usize,
                ),
            )),
            _ => None,
        })
        .collect()
}

/// Put `pane` in `l`: split the focused pane along `split`, or show it in the focused pane.
fn place(l: &mut Layout, split: Option<Axis>, pane: Pane) -> bool {
    match split {
        Some(axis) => l.split(axis, pane),
        None => show(l, pane),
    }
}

fn show(l: &mut Layout, pane: Pane) -> bool {
    if l.contains(&pane) {
        l.focus = pane;
        l.zoom = l.zoom && l.panes().len() > 1;
        return true;
    }
    let focus = l.focus.clone();
    l.insert(&focus, pane, Zone::Center)
}

fn toggle_zoom(l: &mut Layout) -> bool {
    l.zoom = !l.zoom && l.panes().len() > 1;
    true
}

fn cycle(l: &mut Layout, step: isize) -> bool {
    l.cycle(step);
    true
}

fn close_focused(l: &mut Layout) -> bool {
    let focus = l.focus.clone();
    l.close(&focus)
}

#[test]
fn a_split_shell_gets_half_the_width() {
    let mut l = Layout::new(Pane::Term("agent".into()));
    let area = Rect { x: 0., y: 0., w: 1000., h: 600. };
    let full = term_cells(&l, area, (super::CELL_W, CELL_H))[0].1;
    assert!(place(&mut l, Some(Axis::Row), Pane::Term("shell".into())));
    let cells: std::collections::HashMap<_, _> = term_cells(&l, area, (super::CELL_W, CELL_H)).into_iter().collect();
    assert!(cells["shell"].1 < full.1 * 6 / 10, "{cells:?} vs {full:?}");
    assert_eq!(cells["shell"], cells["agent"]);
}
