//! Root view: agent list, terminal, diff and prompt. Every change arrives as a daemon push or a reply.

use std::collections::HashMap;
use std::path::PathBuf;
use std::process::Command;
use std::time::{SystemTime, UNIX_EPOCH};

use futures::channel::mpsc;
use futures::StreamExt;
use gpui::{
    div, font, prelude::*, px, rgb, ClickEvent, Context, FocusHandle, Hsla, KeyDownEvent,
    MouseButton, MouseDownEvent, Render, StyledText, TextRun, Window,
};
use serde_json::{json, Value};
use ui::ipc;
use ui::proto::{classify_diff_line, merge, messages, DiffKind, Message, MessageKind, Push};
use ui::screen::{key_bytes, Glyph, Screen, DEFAULT_BG, DEFAULT_FG};

const MONO: &str = "Menlo";
const FONT_SIZE: f32 = 13.;
const CELL_W: f32 = 7.8; // ponytail: Menlo 13 px advance, fixed. Measure with the text system if the font changes.
const CELL_H: f32 = 17.;
const SIDEBAR_W: f32 = 220.;
const BOTTOM_H: f32 = 260.; // ponytail: fixed height of the diff panel, prompt bar and header.
const DIFF_H: f32 = 180.;

#[derive(Clone)]
struct AgentRow {
    id: String,
    kind: String,
    status: String,
    worktree: PathBuf,
}

pub struct Lekk {
    pub focus: FocusHandle,
    /// Focused when the user clicks the terminal: keys then go to the agent's PTY.
    term_focus: FocusHandle,
    sock: PathBuf,
    agents: Vec<AgentRow>,
    selected: Option<String>,
    screens: HashMap<String, Screen>,
    chat: Vec<Message>,
    generation: u64,
    watermark: u64,
    show_chat: bool,
    expanded: std::collections::HashSet<u64>,
    scroll: gpui::ScrollHandle,
    rows: usize,
    cols: usize,
    diff: Vec<(DiffKind, String)>,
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
                worktree: PathBuf::from(a["worktree"].as_str()?),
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
            sock: sock.clone(),
            agents: Vec::new(),
            selected: None,
            screens: HashMap::new(),
            generation: 0,
            watermark: 0,
            chat: Vec::new(),
            show_chat: false,
            expanded: Default::default(),
            scroll: Default::default(),
            rows: 24,
            cols: 80,
            diff: Vec::new(),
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
                if self.selected.as_deref() == Some(agent_id.as_str()) {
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
        self.show_chat = self
            .agents
            .iter()
            .find(|a| a.id == id)
            .is_none_or(|a| a.kind == "claude");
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
        self.diff.clear();
        self.load_diff(cx);
        cx.notify();
    }

    /// Run `git diff HEAD` in the selected worktree on a background thread.
    fn load_diff(&mut self, cx: &mut Context<Self>) {
        let Some(agent) = self.selected_agent().cloned() else {
            return;
        };
        cx.spawn(async move |view, cx| {
            let out = cx
                .background_executor()
                .spawn(async move {
                    Command::new("git")
                        .arg("-C")
                        .arg(&agent.worktree)
                        .args(["diff", "HEAD", "--no-color"])
                        .output()
                })
                .await;
            let text = match out {
                Ok(o) => String::from_utf8_lossy(&o.stdout).into_owned(),
                Err(e) => e.to_string(),
            };
            let lines: Vec<(DiffKind, String)> = text
                .lines()
                .map(|l| (classify_diff_line(l), l.to_string()))
                .collect();
            let _ = view.update(cx, |v, cx| {
                if v.selected.as_deref() == Some(agent.id.as_str()) {
                    v.diff = lines;
                    cx.notify();
                }
            });
        })
        .detach();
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
        let req = json!({"cmd": "spawn", "id": id, "worktree": worktree, "argv": [], "rows": self.rows, "cols": self.cols});
        self.call(req, cx, move |v, reply, cx| {
            match reply {
                Ok(_) => v.select(id, cx),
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

    fn on_key(&mut self, ev: &KeyDownEvent, cx: &mut Context<Self>) {
        let k = &ev.keystroke;
        match k.key.as_str() {
            "enter" => return self.send_prompt(cx),
            "backspace" => {
                self.prompt.pop();
            }
            _ if k.modifiers.platform || k.modifiers.control => return,
            _ => match &k.key_char {
                Some(ch) => self.prompt.push_str(ch),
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
        let rows = ((f32::from(vp.height) - BOTTOM_H) / CELL_H).floor().max(5.) as usize;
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

    fn sidebar(&self, cx: &mut Context<Self>) -> impl IntoElement {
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

    fn diff_panel(&self) -> impl IntoElement {
        let mut panel = div()
            .id("diff")
            .h(px(DIFF_H))
            .overflow_y_scroll()
            .px_2()
            .border_t_1()
            .border_color(rgb(0x303030))
            .whitespace_nowrap();
        for (kind, line) in &self.diff {
            panel = panel.child(
                div()
                    .text_color(rgb(diff_colour(*kind)))
                    .child(line.clone()),
            );
        }
        panel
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
            .h(px(24.))
            .px_2()
            .flex()
            .gap_2()
            .items_center()
            .child(header);
        if self.selected.is_some() {
            for (label, chat) in [("Chat", true), ("Terminal", false)] {
                status = status.child(
                    div()
                        .id(label)
                        .px_2()
                        .rounded_sm()
                        .when(self.show_chat == chat, |d| d.bg(rgb(0x294869)))
                        .child(label)
                        .on_click(cx.listener(move |v, _: &ClickEvent, window, cx| {
                            v.show_chat = chat;
                            window.focus(if chat { &v.focus } else { &v.term_focus }, cx);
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
            .on_key_down(cx.listener(|v, ev: &KeyDownEvent, _, cx| v.on_key(ev, cx)))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|v, _: &MouseDownEvent, window, cx| window.focus(&v.focus, cx)),
            )
            .child(self.sidebar(cx))
            .child(
                div()
                    .flex()
                    .flex_col()
                    .flex_1()
                    .h_full()
                    .child(status)
                    .child(if self.show_chat {
                        self.chat_panel(cx).into_any_element()
                    } else {
                        self.terminal(window, cx).into_any_element()
                    })
                    .child(self.diff_panel())
                    .child(self.prompt_bar()),
            )
    }
}
