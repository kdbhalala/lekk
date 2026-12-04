//! Root view: agent list, terminal, diff and prompt. Every change arrives as a daemon push or a reply.

use std::collections::HashMap;
use std::path::PathBuf;
use std::rc::Rc;
use std::time::{SystemTime, UNIX_EPOCH};

use futures::channel::mpsc;
use futures::StreamExt;
use gpui::{
    canvas, div, font, prelude::*, px, rgb, ClickEvent, Context, FocusHandle, Hsla, KeyDownEvent,
    MouseButton, MouseDownEvent, Render, StyledText, TextRun, Window,
};
use serde_json::{json, Value};
use ui::browser::normalize_url;
use ui::ipc;
use ui::proto::{
    branch_name, merge, messages, parse_diff_reply, patch_lines, DiffKind, FileDiff, Message,
    MessageKind, Push,
};
use ui::screen::{key_bytes, Glyph, Screen, DEFAULT_BG, DEFAULT_FG};

const MONO: &str = "Menlo";
const FONT_SIZE: f32 = 13.;
const CELL_W: f32 = 7.8; // ponytail: Menlo 13 px advance, fixed. Measure with the text system if the font changes.
const CELL_H: f32 = 17.;
const SIDEBAR_W: f32 = 220.;
const HEADER_H: f32 = 24.;

#[derive(Clone)]
struct AgentRow {
    id: String,
    kind: String,
    status: String,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Tab {
    Chat,
    Terminal,
    Diff,
    Browser,
}

pub struct Lekk {
    pub focus: FocusHandle,
    /// Focused when the user clicks the terminal: keys then go to the agent's PTY.
    term_focus: FocusHandle,
    branch_focus: FocusHandle,
    branch: String,
    url_focus: FocusHandle,
    url: String,
    /// Shown under the URL field; bad input never reaches wry.
    url_error: Option<String>,
    /// Built on the first Browser open, dropped when the agent changes. `None` costs no RAM.
    browser: Option<Rc<wry::WebView>>,
    sock: PathBuf,
    agents: Vec<AgentRow>,
    selected: Option<String>,
    screens: HashMap<String, Screen>,
    chat: Vec<Message>,
    generation: u64,
    watermark: u64,
    tab: Tab,
    expanded: std::collections::HashSet<u64>,
    scroll: gpui::ScrollHandle,
    rows: usize,
    cols: usize,
    diff: Vec<FileDiff>,
    diff_request: u64,
    diff_path: Option<String>,
    patch_scroll: gpui::ScrollHandle,
    confirm_revert: bool,
    review_pending: bool,
    prompt: String,
    error: Option<String>,
}

fn daemon_error(e: &std::io::Error) -> String {
    format!("Daemon not reachable ({e}). Start lekk-daemon first.")
}

fn parse_agents(reply: &Value) -> Vec<AgentRow> {
    let Some(list) = reply["agents"].as_array() else {
        return vec![];
    };
    list.iter()
        .filter_map(|a| {
            Some(AgentRow {
                id: a["id"].as_str()?.to_string(),
                kind: a["kind"].as_str()?.to_string(),
                status: a["status"].as_str()?.to_string(),
            })
        })
        .collect()
}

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
                font: font(MONO),
                color: fg,
                background_color: bg,
                underline: None,
                strikethrough: None,
            }),
        }
    }
    StyledText::new(text).with_runs(runs)
}

fn diff_colour(kind: DiffKind) -> u32 {
    match kind {
        DiffKind::Add => 0x7ec07e,
        DiffKind::Del => 0xe06c75,
        DiffKind::Hunk => 0x61afef,
        DiffKind::Header => 0x888888,
        DiffKind::Context => DEFAULT_FG,
    }
}

impl Lekk {
    pub fn new(sock: PathBuf, cx: &mut Context<Self>) -> Self {
        let mut lekk = Lekk {
            focus: cx.focus_handle(),
            term_focus: cx.focus_handle(),
            branch_focus: cx.focus_handle(),
            branch: String::new(),
            url_focus: cx.focus_handle(),
            url: String::new(),
            url_error: None,
            browser: None,
            sock: sock.clone(),
            agents: Vec::new(),
            selected: None,
            screens: HashMap::new(),
            generation: 0,
            watermark: 0,
            chat: Vec::new(),
            tab: Tab::Terminal,
            expanded: Default::default(),
            scroll: Default::default(),
            rows: 24,
            cols: 80,
            diff: Vec::new(),
            diff_request: 0,
            diff_path: None,
            patch_scroll: Default::default(),
            confirm_revert: false,
            review_pending: false,
            prompt: String::new(),
            error: None,
        };
        // Pushes arrive on a blocking reader thread; this task wakes only when one arrives.
        let (tx, mut rx) = mpsc::unbounded();
        match ipc::subscribe(&sock, tx) {
            Ok(()) => cx
                .spawn(async move |view, cx| {
                    while let Some(push) = rx.next().await {
                        if view.update(cx, |v, cx| v.on_push(push, cx)).is_err() {
                            break;
                        }
                    }
                })
                .detach(),
            Err(e) => lekk.error = Some(daemon_error(&e)),
        }
        lekk.refresh(cx);
        lekk
    }

    /// Send one request on a background thread. `done` runs on the UI thread with the reply.
    fn call(
        &self,
        req: Value,
        cx: &mut Context<Self>,
        done: impl FnOnce(&mut Self, Result<Value, String>, &mut Context<Self>) + 'static,
    ) {
        let sock = self.sock.clone();
        cx.spawn(async move |view, cx| {
            let io_reply = cx
                .background_executor()
                .spawn(async move { ipc::request(&sock, &req) })
                .await;
            let reply = match io_reply {
                Ok(v) if v["ok"] == true => Ok(v),
                Ok(v) => Err(v["error"].as_str().unwrap_or("request failed").to_string()),
                Err(e) => Err(daemon_error(&e)),
            };
            let _ = view.update(cx, |v, cx| done(v, reply, cx));
        })
        .detach();
    }

    fn refresh(&mut self, cx: &mut Context<Self>) {
        self.call(json!({"cmd": "list"}), cx, |v, reply, cx| {
            match reply {
                Ok(r) => {
                    v.agents = parse_agents(&r);
                    for id in v.agents.iter().map(|a| a.id.clone()).collect::<Vec<_>>() {
                        v.screen(id, cx);
                    }
                    if v.selected.is_none() {
                        if let Some(id) = v.agents.last().map(|a| a.id.clone()) {
                            return v.select(id, cx);
                        }
                    }
                }
                Err(e) => v.error = Some(e),
            }
            cx.notify();
        });
    }

    fn on_push(&mut self, push: Push, cx: &mut Context<Self>) {
        match push {
            Push::Chat { agent_id, messages } => {
                if self.selected.as_ref() == Some(&agent_id) {
                    self.follow_chat();
                    merge(&mut self.chat, messages, self.watermark);
                }
            }
            Push::Output {
                agent_id,
                seq,
                data,
            } => {
                // An agent another client spawned shows up on its first output.
                if !self.agents.iter().any(|a| a.id == agent_id) {
                    self.refresh(cx);
                }
                self.screen(agent_id, cx).live(seq, data.as_bytes());
            }
            Push::AgentDone { .. } | Push::PaneIdle { .. } | Push::Hibernated { .. } => {
                self.refresh(cx)
            }
            // A resumed agent runs in a new pane: start a fresh screen from its scrollback.
            Push::Resumed { agent_id } => {
                self.screens.remove(&agent_id);
                let (rows, cols) = (self.rows, self.cols);
                let req = json!({"cmd": "resize", "id": agent_id, "rows": rows, "cols": cols});
                self.call(req, cx, |_, _, _| {});
                self.screen(agent_id, cx);
                self.refresh(cx);
            }
            Push::DiffReady { agent_id } => {
                if self.tab == Tab::Diff && self.selected.as_deref() == Some(agent_id.as_str()) {
                    self.load_diff(cx);
                }
            }
            Push::Error { agent_id, message } => {
                self.error = Some(format!("{agent_id}: {message}"))
            }
        }
        cx.notify();
    }

    /// The screen of agent `id`. A new one fetches the daemon scrollback once; live output waits for it.
    fn screen(&mut self, id: String, cx: &mut Context<Self>) -> &mut Screen {
        if !self.screens.contains_key(&id) {
            let req = json!({"cmd": "scrollback", "id": id});
            let fetched = id.clone();
            // An agent that is not running has no scrollback: show live output only.
            self.call(req, cx, move |v, reply, cx| {
                let reply = reply.unwrap_or_default();
                let data = reply["data"].as_str().unwrap_or_default();
                if let Some(s) = v.screens.get_mut(&fetched) {
                    s.backfill(reply["seq"].as_u64().unwrap_or(0), data.as_bytes());
                }
                cx.notify();
            });
        }
        let (rows, cols) = (self.rows, self.cols);
        self.screens
            .entry(id)
            .or_insert_with(|| Screen::new(rows, cols))
    }

    fn selected_agent(&self) -> Option<&AgentRow> {
        let id = self.selected.as_ref()?;
        self.agents.iter().find(|a| &a.id == id)
    }

    fn select(&mut self, id: String, cx: &mut Context<Self>) {
        self.generation += 1;
        let generation = self.generation;
        self.tab = if self
            .agents
            .iter()
            .find(|a| a.id == id)
            .is_none_or(|a| a.kind == "claude")
        {
            Tab::Chat
        } else {
            Tab::Terminal
        };
        self.chat.clear();
        self.expanded.clear();
        self.scroll = Default::default();
        self.watermark = 0;
        self.call(
            json!({"cmd":"chat","id":id,"limit":200}),
            cx,
            move |v, reply, cx| {
                if generation != v.generation {
                    return;
                }
                if let Ok(reply) = reply {
                    v.follow_chat();
                    v.watermark = reply["seq"].as_u64().unwrap_or(0);
                    let pushes = std::mem::replace(&mut v.chat, messages(&reply));
                    merge(&mut v.chat, pushes, v.watermark);
                    cx.notify();
                }
            },
        );
        self.selected = Some(id);
        self.browser = None;
        self.url.clear();
        self.url_error = None;
        self.diff.clear();
        self.select_file(None);
        self.review_pending = false;
        self.error = None;
        cx.notify();
    }

    fn select_file(&mut self, path: Option<String>) {
        self.diff_path = path;
        self.confirm_revert = false;
        self.patch_scroll = Default::default();
    }

    fn load_diff(&mut self, cx: &mut Context<Self>) {
        let Some(id) = self.selected.clone() else {
            return;
        };
        self.diff_request += 1;
        let request = self.diff_request;
        let generation = self.generation;
        self.call(json!({"cmd": "diff", "id": id}), cx, move |v, reply, cx| {
            if generation != v.generation || request != v.diff_request || v.tab != Tab::Diff {
                return;
            }
            match reply.and_then(|reply| {
                parse_diff_reply(&reply).ok_or_else(|| "Invalid diff reply".to_string())
            }) {
                Ok(files) => {
                    if !files
                        .iter()
                        .any(|file| Some(&file.path) == v.diff_path.as_ref())
                    {
                        v.select_file(files.first().map(|file| file.path.clone()));
                    }
                    v.diff = files;
                }
                Err(e) => v.error = Some(e),
            }
            cx.notify();
        });
    }

    fn review_file(&mut self, cmd: &'static str, cx: &mut Context<Self>) {
        let (Some(id), Some(path)) = (self.selected.clone(), self.diff_path.clone()) else {
            return;
        };
        if self.review_pending {
            return;
        }
        if cmd == "revert" && !self.confirm_revert {
            self.confirm_revert = true;
            return cx.notify();
        }
        self.confirm_revert = false;
        self.review_pending = true;
        self.error = None;
        let generation = self.generation;
        self.call(
            json!({"cmd": cmd, "id": id, "path": path}),
            cx,
            move |v, reply, cx| {
                if v.generation == generation {
                    v.review_pending = false;
                    if let Err(e) = reply {
                        v.error = Some(e);
                    }
                }
                if v.selected.as_ref() == Some(&id) && v.tab == Tab::Diff {
                    v.load_diff(cx);
                }
                cx.notify();
            },
        );
    }

    fn new_agent(&mut self, cx: &mut Context<Self>) {
        let worktree = match std::env::current_dir() {
            Ok(w) => w,
            Err(e) => {
                self.error = Some(e.to_string());
                return cx.notify();
            }
        };
        let id = format!(
            "ui-{}",
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map(|d| d.as_millis())
                .unwrap_or(0)
        );
        let req = match branch_name(&self.branch) {
            Ok(None) => {
                json!({"cmd": "spawn", "id": id, "worktree": worktree, "argv": [], "rows": self.rows, "cols": self.cols})
            }
            Ok(Some(branch)) => {
                json!({"cmd": "spawn_worktree", "id": id, "repo": worktree, "branch": branch, "rows": self.rows, "cols": self.cols})
            }
            Err(e) => {
                self.error = Some(e);
                return cx.notify();
            }
        };
        let branch = self.branch.clone();
        self.call(req, cx, move |v, reply, cx| {
            match reply {
                Ok(_) => {
                    if v.branch == branch {
                        v.branch.clear();
                    }
                    v.select(id, cx);
                }
                Err(e) => v.error = Some(e),
            }
            v.refresh(cx);
        });
    }

    /// Send `hibernate` or `resume` for the selected agent. The pushed event updates the view.
    fn lifecycle(&mut self, cmd: &'static str, cx: &mut Context<Self>) {
        let Some(id) = self.selected.clone() else {
            return;
        };
        self.call(json!({"cmd": cmd, "id": id}), cx, |v, reply, cx| {
            if let Err(e) = reply {
                v.error = Some(e);
            }
            cx.notify();
        });
    }

    fn send_prompt(&mut self, cx: &mut Context<Self>) {
        let Some(id) = self.selected.clone() else {
            return;
        };
        if self.prompt.trim().is_empty() {
            return;
        }
        let text = std::mem::take(&mut self.prompt);
        self.call(
            json!({"cmd": "prompt", "id": id, "text": text}),
            cx,
            |v, reply, cx| {
                if let Err(e) = reply {
                    v.error = Some(e);
                }
                cx.notify();
            },
        );
    }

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
            |v, reply, cx| {
                if let Err(e) = reply {
                    v.error = Some(e);
                    cx.notify();
                }
            },
        );
    }

    fn on_key(&mut self, ev: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        let branch_active = self.branch_focus.is_focused(window);
        let url_active = self.url_focus.is_focused(window);
        if !branch_active && !url_active && self.tab != Tab::Chat {
            return;
        }
        let text = if branch_active {
            &mut self.branch
        } else if url_active {
            &mut self.url
        } else {
            &mut self.prompt
        };
        let k = &ev.keystroke;
        match k.key.as_str() {
            // Hand the keyboard to the prompt so the next typing is the agent's first message,
            // not more branch text.
            "enter" if branch_active => {
                if branch_name(&self.branch).is_ok() {
                    window.focus(&self.focus, cx);
                }
                return self.new_agent(cx);
            }
            "enter" if url_active => return self.load_url(cx),
            "enter" => return self.send_prompt(cx),
            "backspace" => {
                text.pop();
            }
            _ if k.modifiers.platform || k.modifiers.control => return,
            // option+space types U+00A0 on macOS; store a plain space.
            _ => match &k.key_char {
                Some(ch) => text.push_str(&ch.replace('\u{a0}', " ")),
                None => return,
            },
        }
        cx.notify();
    }

    /// Resize every screen and tell the daemon when the window size changes.
    fn sync_size(&mut self, window: &Window, cx: &mut Context<Self>) {
        let vp = window.viewport_size();
        let cols = ((f32::from(vp.width) - SIDEBAR_W) / CELL_W)
            .floor()
            .max(10.) as usize;
        let rows = ((f32::from(vp.height) - HEADER_H) / CELL_H).floor().max(5.) as usize;
        if (rows, cols) == (self.rows, self.cols) {
            return;
        }
        (self.rows, self.cols) = (rows, cols);
        for s in self.screens.values_mut() {
            s.resize(rows, cols);
        }
        for a in self.agents.clone() {
            // A reply error (for example an old daemon without resize) is ignored: the view still works.
            self.call(
                json!({"cmd": "resize", "id": a.id, "rows": rows, "cols": cols}),
                cx,
                |_, _, _| {},
            );
        }
    }

    fn sidebar(&self, window: &Window, cx: &mut Context<Self>) -> impl IntoElement {
        let mut list = div()
            .flex()
            .flex_col()
            .gap_1()
            .w(px(SIDEBAR_W))
            .h_full()
            .p_2()
            .border_r_1()
            .border_color(rgb(0x303030))
            .child(
                div()
                    .id("new-branch")
                    .track_focus(&self.branch_focus)
                    .px_2()
                    .py_1()
                    .rounded_sm()
                    .border_1()
                    .border_color(rgb(if self.branch_focus.is_focused(window) {
                        0x2a4d7a
                    } else {
                        0x303030
                    }))
                    .truncate()
                    .child(if self.branch.is_empty() {
                        "New branch".into()
                    } else {
                        self.branch.clone()
                    })
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|v, _: &MouseDownEvent, window, cx| {
                            window.focus(&v.branch_focus, cx);
                            cx.stop_propagation();
                            cx.notify();
                        }),
                    ),
            )
            .child(
                div()
                    .id("new-agent")
                    .px_2()
                    .py_1()
                    .rounded_sm()
                    .bg(rgb(0x2a4d7a))
                    .child("New agent")
                    .on_click(cx.listener(|v, _: &ClickEvent, _, cx| v.new_agent(cx))),
            );
        for a in &self.agents {
            let id = a.id.clone();
            let active = self.selected.as_deref() == Some(a.id.as_str());
            list = list.child(
                div()
                    .id(format!("agent-{}", a.id))
                    .px_2()
                    .py_1()
                    .rounded_sm()
                    .when(active, |d| d.bg(rgb(0x2a2a2a)))
                    .child(format!("{}  {}", a.id, a.status))
                    .child(div().text_color(rgb(0x888888)).child(a.kind.clone()))
                    .on_click(
                        cx.listener(move |v, _: &ClickEvent, _, cx| v.select(id.clone(), cx)),
                    ),
            );
        }
        list
    }

    fn terminal(&self, window: &Window, cx: &mut Context<Self>) -> impl IntoElement {
        let border = if self.term_focus.is_focused(window) {
            0x2a4d7a
        } else {
            DEFAULT_BG
        };
        let mut view = div()
            .flex_1()
            .overflow_hidden()
            .px_2()
            .flex()
            .flex_col()
            .border_1()
            .border_color(rgb(border))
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

    fn follow_chat(&self) {
        if self.scroll.max_offset().y + self.scroll.offset().y <= px(1.) {
            self.scroll.scroll_to_bottom();
        }
    }

    fn chat_panel(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let mut panel = div()
            .id("chat-list")
            .flex_1()
            .min_h_0()
            .px_2()
            .overflow_y_scroll()
            .track_scroll(&self.scroll);
        for m in &self.chat {
            let seq = m.seq;
            let mut row = div().flex().py_1();
            let mut bubble = div()
                .id(("message", seq))
                .max_w_full()
                .px_2()
                .py_1()
                .rounded_md();
            match &m.kind {
                MessageKind::Text => {
                    if m.user {
                        row = row.justify_end();
                        bubble = bubble.bg(rgb(0x294869));
                    }
                    bubble = bubble.child(m.text.clone());
                }
                MessageKind::Tool(name) => {
                    bubble = bubble.text_color(rgb(0x94b2d0)).truncate().child(format!(
                        "{}  {}",
                        name,
                        m.text.lines().next().unwrap_or_default()
                    ));
                }
                MessageKind::Result => {
                    let long = m.text.lines().nth(3).is_some();
                    let expanded = self.expanded.contains(&seq);
                    let text = if long && !expanded {
                        m.text.lines().take(3).collect::<Vec<_>>().join("\n")
                    } else {
                        m.text.clone()
                    };
                    bubble = bubble.bg(rgb(0x252525)).child(text);
                    if long {
                        bubble = bubble
                            .child(if expanded { "Collapse" } else { "Expand" })
                            .on_click(cx.listener(move |v, _: &ClickEvent, _, cx| {
                                if !v.expanded.remove(&seq) {
                                    v.expanded.insert(seq);
                                }
                                cx.notify();
                            }));
                    }
                }
            }
            panel = panel.child(row.child(bubble));
        }
        panel
    }

    fn diff_panel(&self, cx: &mut Context<Self>) -> impl IntoElement {
        if self.diff.is_empty() {
            return div().p_2().child("No changed files");
        }
        let mut files = div()
            .id("changed-files")
            .w(px(250.))
            .flex_shrink_0()
            .overflow_y_scroll()
            .border_r_1()
            .border_color(rgb(0x303030));
        for file in &self.diff {
            let path = file.path.clone();
            files = files.child(
                div()
                    .id(format!("changed-file-{}", path))
                    .p_2()
                    .when(Some(&path) == self.diff_path.as_ref(), |d| {
                        d.bg(rgb(0x294869))
                    })
                    .child(div().truncate().child(path.clone()))
                    .child(div().text_color(rgb(0xa0a0a0)).child(format!(
                        "{}  +{} -{}{}",
                        file.status,
                        file.additions,
                        file.deletions,
                        if file.staged { "  staged" } else { "" },
                    )))
                    .on_click(cx.listener(move |v, _: &ClickEvent, _, cx| {
                        v.select_file(Some(path.clone()));
                        cx.notify();
                    })),
            );
        }

        let mut review = div().flex().flex_col().flex_1().min_w_0();
        if let Some(file) = self
            .diff
            .iter()
            .find(|file| Some(&file.path) == self.diff_path.as_ref())
        {
            let (stage_label, stage_cmd) = if file.staged {
                ("Unstage", "unstage")
            } else {
                ("Stage", "stage")
            };
            let revert_label = if self.confirm_revert {
                "Revert? click again"
            } else {
                "Revert"
            };
            let mut actions = div().flex().gap_2().p_2();
            for (label, cmd) in [(stage_label, stage_cmd), (revert_label, "revert")] {
                actions = actions.child(
                    div()
                        .id(cmd)
                        .px_2()
                        .rounded_sm()
                        .bg(rgb(0x303030))
                        .child(label)
                        .on_click(
                            cx.listener(move |v, _: &ClickEvent, _, cx| v.review_file(cmd, cx)),
                        ),
                );
            }
            let mut patch = div()
                .id("patch")
                .flex_1()
                .min_h_0()
                .overflow_scroll()
                .track_scroll(&self.patch_scroll)
                .px_2()
                .whitespace_nowrap();
            for (kind, line) in patch_lines(&file.patch) {
                patch = patch.child(
                    div()
                        .h(px(CELL_H))
                        .text_color(rgb(diff_colour(kind)))
                        .child(line.to_owned()),
                );
            }
            review = review.child(actions).child(patch);
        }
        div().flex().flex_1().min_h_0().child(files).child(review)
    }

    /// Build the webview on the first open only. It starts blank; the URL field takes the keys.
    fn open_browser(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.browser.is_none() {
            match wry::WebViewBuilder::new()
                .with_focused(false)
                .build_as_child(window)
            {
                Ok(wv) => self.browser = Some(Rc::new(wv)),
                Err(e) => self.error = Some(format!("Browser failed: {e}")),
            }
        }
        self.focus_url(window, cx);
    }

    /// Give the keyboard back to GPUI (the webview may hold it after a click) and focus the URL field.
    fn focus_url(&self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(wv) = &self.browser {
            let _ = wv.focus_parent();
        }
        window.focus(&self.url_focus, cx);
    }

    fn load_url(&mut self, cx: &mut Context<Self>) {
        let Some(wv) = &self.browser else {
            return;
        };
        match normalize_url(&self.url) {
            Ok(url) => {
                self.url_error = wv.load_url(&url).err().map(|e| e.to_string());
                self.url = url;
            }
            Err(e) => self.url_error = Some(e),
        }
        cx.notify();
    }

    fn browser_panel(&self, window: &Window, cx: &mut Context<Self>) -> impl IntoElement {
        let mut bar = div().flex().gap_2().p_2().items_center();
        for label in ["Back", "Reload"] {
            bar = bar.child(
                div()
                    .id(label)
                    .px_2()
                    .rounded_sm()
                    .bg(rgb(0x303030))
                    .child(label)
                    .on_click(cx.listener(move |v, _: &ClickEvent, _, cx| {
                        if let Some(wv) = &v.browser {
                            let res = if label == "Back" {
                                wv.go_back()
                            } else {
                                wv.reload()
                            };
                            v.error = res.err().map(|e| e.to_string());
                            cx.notify();
                        }
                    })),
            );
        }
        let focused = self.url_focus.is_focused(window);
        bar = bar.child(
            div()
                .id("url")
                .flex_1()
                .px_2()
                .rounded_sm()
                .border_1()
                .border_color(rgb(if focused { 0x2a4d7a } else { 0x303030 }))
                .track_focus(&self.url_focus)
                .truncate()
                .child(match (self.url.is_empty(), focused) {
                    (true, false) => "URL. Enter loads.".to_string(),
                    (_, true) => format!("{}|", self.url),
                    (false, false) => self.url.clone(),
                })
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|v, _: &MouseDownEvent, window, cx| {
                        v.focus_url(window, cx);
                        cx.stop_propagation();
                        cx.notify();
                    }),
                ),
        );
        // The webview is a native child view: move it onto this area on every layout.
        let wv = self.browser.clone();
        let area = canvas(
            move |bounds, _, _| {
                if let Some(wv) = wv {
                    let o = bounds.origin;
                    let _ = wv.set_bounds(wry::Rect {
                        position: wry::dpi::LogicalPosition::new(f32::from(o.x), f32::from(o.y))
                            .into(),
                        size: wry::dpi::LogicalSize::new(
                            f32::from(bounds.size.width),
                            f32::from(bounds.size.height),
                        )
                        .into(),
                    });
                }
            },
            |_, _, _, _| {},
        )
        .flex_1()
        .w_full();
        div()
            .flex()
            .flex_col()
            .flex_1()
            .min_h_0()
            .child(bar)
            .when_some(self.url_error.clone(), |d, e| {
                d.child(div().px_2().pb_1().text_color(rgb(0xe06c75)).child(e))
            })
            .child(area)
    }

    fn prompt_bar(&self) -> impl IntoElement {
        let text = if self.prompt.is_empty() {
            div()
                .text_color(rgb(0x666666))
                .child("Message the selected agent. Enter sends.")
        } else {
            div().child(format!("{}|", self.prompt))
        };
        div()
            .h(px(44.))
            .px_2()
            .flex()
            .items_center()
            .border_t_1()
            .border_color(rgb(0x303030))
            .child(text)
    }
}

impl Render for Lekk {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.sync_size(window, cx);
        let header = match self.selected_agent() {
            Some(a) => format!("{}  {}  {}", a.id, a.kind, a.status),
            None => "No agent selected".to_string(),
        };
        let mut status = div()
            .h(px(HEADER_H))
            .px_2()
            .flex()
            .gap_2()
            .items_center()
            .child(header);
        if self.selected.is_some() {
            for (label, tab) in [
                ("Chat", Tab::Chat),
                ("Terminal", Tab::Terminal),
                ("Diff", Tab::Diff),
                ("Browser", Tab::Browser),
            ] {
                status = status.child(
                    div()
                        .id(label)
                        .px_2()
                        .rounded_sm()
                        .when(self.tab == tab, |d| d.bg(rgb(0x294869)))
                        .child(label)
                        .on_click(cx.listener(move |v, _: &ClickEvent, window, cx| {
                            v.tab = tab;
                            v.confirm_revert = false;
                            if let Some(wv) = &v.browser {
                                let _ = wv.focus_parent();
                            }
                            match tab {
                                Tab::Browser => v.open_browser(window, cx),
                                Tab::Terminal => window.focus(&v.term_focus, cx),
                                _ => window.focus(&v.focus, cx),
                            }
                            if tab == Tab::Diff {
                                v.load_diff(cx);
                            } else {
                                v.diff.clear();
                            }
                            cx.notify();
                        })),
                );
            }
        }
        // Hibernate a running or idle agent; resume a hibernated one.
        let action = match self.selected_agent().map(|a| a.status.as_str()) {
            Some("hibernated") => Some(("Resume", "resume")),
            Some("running" | "idle") => Some(("Hibernate", "hibernate")),
            _ => None,
        };
        if let Some((label, cmd)) = action {
            status = status.child(
                div()
                    .id("lifecycle")
                    .px_2()
                    .rounded_sm()
                    .bg(rgb(0x2a4d7a))
                    .child(label)
                    .on_click(cx.listener(move |v, _: &ClickEvent, _, cx| v.lifecycle(cmd, cx))),
            );
        }
        // Hidden, not dropped, on other tabs so the page stays loaded.
        if let Some(wv) = &self.browser {
            let _ = wv.set_visible(self.tab == Tab::Browser);
        }
        if let Some(e) = &self.error {
            status = status.child(div().ml_4().text_color(rgb(0xe06c75)).child(e.clone()));
        }
        div()
            .size_full()
            .flex()
            .bg(rgb(DEFAULT_BG))
            .text_color(rgb(DEFAULT_FG))
            .font_family(MONO)
            .text_size(px(FONT_SIZE))
            .track_focus(&self.focus)
            .on_key_down(cx.listener(|v, ev: &KeyDownEvent, window, cx| v.on_key(ev, window, cx)))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|v, _: &MouseDownEvent, window, cx| window.focus(&v.focus, cx)),
            )
            .child(self.sidebar(window, cx))
            .child(
                div()
                    .flex()
                    .flex_col()
                    .flex_1()
                    .min_w_0()
                    .h_full()
                    .child(status)
                    .child(match self.tab {
                        Tab::Chat => div()
                            .flex()
                            .flex_col()
                            .flex_1()
                            .min_h_0()
                            .child(self.chat_panel(cx))
                            .child(self.prompt_bar())
                            .into_any_element(),
                        Tab::Terminal => self.terminal(window, cx).into_any_element(),
                        Tab::Diff => self.diff_panel(cx).into_any_element(),
                        Tab::Browser => self.browser_panel(window, cx).into_any_element(),
                    }),
            )
    }
}
