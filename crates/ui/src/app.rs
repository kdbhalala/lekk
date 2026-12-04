//! Root view and its state. Every change arrives as a daemon push or a reply.
//! The views live in the child modules, one file per area.

mod alerts;
mod browser;
mod chat;
mod comments;
mod diff;
mod files;
mod header;
mod help;
mod management;
mod menu;
mod new_agent;
mod palette;
mod search;
mod settings;
mod sidebar;
mod status;
mod terminal;
mod theme;
mod welcome;

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::rc::Rc;

use futures::channel::mpsc;
use futures::StreamExt;
use gpui::{
    div, prelude::*, px, Context, FocusHandle, KeyDownEvent, MouseButton, MouseDownEvent, Render,
    ScrollHandle, Window,
};
use serde_json::{json, Value};
use ui::agents::{parse_agents, parse_kinds, step, AgentRow, KindRow};
use ui::edit::{edit, Edit};
use ui::ipc;
use ui::layout::{Layout, Pane, Zone};
use ui::proto::{merge, messages, parse_diff_reply, FileDiff, Message, Push};
use ui::screen::Screen;

use new_agent::NewAgent;
use theme::c;

const CELL_W: f32 = 7.8; // ponytail: Menlo 13 px advance, fixed. Measure with the text system if the font changes.
const CELL_H: f32 = 17.;
const SIDEBAR_W: f32 = 248.;
/// Agent header (title row and tab row) above the tab content.
const HEADER_H: f32 = 84.;
const BANNER_H: f32 = 44.;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Tab {
    Chat,
    Terminal,
    Diff,
    Browser,
    Files,
}

const TABS: [(&str, Tab); 5] = [
    ("Chat", Tab::Chat),
    ("Terminal", Tab::Terminal),
    ("Diff", Tab::Diff),
    ("Browser", Tab::Browser),
    ("Files", Tab::Files),
];

pub struct Lekk {
    pub focus: FocusHandle,
    /// Focused when the user clicks the terminal: keys then go to the agent's PTY.
    term_focus: FocusHandle,
    prompt_focus: FocusHandle,
    palette: Option<palette::Palette>,
    files: files::Files,
    comments: HashMap<String, comments::Comments>,
    settings_open: bool,
    preferences: Value,
    welcome: welcome::Welcome,
    settings_error: String,
    commit_focus: FocusHandle,
    commit_message: String,
    git_result: String,
    url_focus: FocusHandle,
    url: String,
    /// Shown under the URL field; bad input never reaches wry.
    url_error: Option<String>,
    /// Built on the first Browser open, dropped when the agent changes. `None` costs no RAM.
    browser: Option<Rc<wry::WebView>>,
    /// The open New agent panel, if any.
    new_agent: Option<NewAgent>,
    /// First tasks for new agents, sent once the agent is idle and ready for input.
    pending: HashMap<String, String>,
    /// Quick commands to type into new shells once each shows its first output.
    quick_pending: HashMap<String, String>,
    /// Pane layout per agent, loaded from the daemon on first select.
    layouts: HashMap<String, Layout>,
    /// The pane and zone under a dragged tab.
    drop_target: Option<(Pane, Zone)>,
    pane_sizes: HashMap<String, (usize, usize)>,
    dialog: Option<management::Dialog>,
    menu: Option<menu::Menu>,
    /// Agents that changed while another agent was selected.
    unread: HashSet<String>,
    search: Option<search::Search>,
    offline_ports: HashSet<u16>,
    port_request: u64,
    sock: PathBuf,
    agents: Vec<AgentRow>,
    selected: Option<String>,
    kinds: Vec<KindRow>,
    screens: HashMap<String, Screen>,
    chat: Vec<Message>,
    generation: u64,
    watermark: u64,
    chat_snapshot: u64,
    tab: Tab,
    expanded: HashSet<u64>,
    scroll: ScrollHandle,
    rows: usize,
    cols: usize,
    diff: Vec<FileDiff>,
    diff_request: u64,
    /// The selected worktree's repo has a remote, so Push and Create PR can work.
    has_remote: bool,
    /// The push stream from the daemon is open.
    connected: bool,
    /// The keyboard shortcuts sheet is open.
    help_open: bool,
    /// Pull request for the selected agent's branch: number, state, url, checks.
    pr: Option<Value>,
    pr_request: u64,
    /// Daemon resident memory from the last `list` reply.
    daemon_rss: Option<u64>,
    diff_path: Option<String>,
    patch_scroll: ScrollHandle,
    confirm_revert: bool,
    review_pending: bool,
    prompt: String,
    error: Option<String>,
}

fn unix_now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

fn daemon_error(e: &std::io::Error) -> String {
    format!("Daemon not reachable ({e}). Start lekk-daemon first.")
}

impl Lekk {
    pub fn new(sock: PathBuf, cx: &mut Context<Self>) -> Self {
        let mut lekk = Lekk {
            focus: cx.focus_handle(),
            term_focus: cx.focus_handle(),
            prompt_focus: cx.focus_handle(),
            palette: None,
            files: files::Files::new(cx.focus_handle()),
            comments: HashMap::new(),
            settings_open: false,
            preferences: Value::Null,
            welcome: welcome::Welcome::default(),
            settings_error: String::new(),
            commit_focus: cx.focus_handle(),
            commit_message: String::new(),
            git_result: String::new(),
            url_focus: cx.focus_handle(),
            url: String::new(),
            url_error: None,
            browser: None,
            new_agent: None,
            pending: HashMap::new(),
            quick_pending: HashMap::new(),
            layouts: HashMap::new(),
            drop_target: None,
            pane_sizes: Default::default(),
            dialog: None,
            menu: None,
            unread: HashSet::new(),
            search: None,
            offline_ports: Default::default(),
            port_request: 0,
            sock: sock.clone(),
            agents: Vec::new(),
            selected: None,
            kinds: Vec::new(),
            screens: HashMap::new(),
            generation: 0,
            watermark: 0,
            chat_snapshot: 0,
            chat: Vec::new(),
            tab: Tab::Terminal,
            expanded: Default::default(),
            scroll: Default::default(),
            rows: 24,
            cols: 80,
            diff: Vec::new(),
            diff_request: 0,
            has_remote: false,
            connected: false,
            help_open: false,
            pr: None,
            pr_request: 0,
            daemon_rss: None,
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
            Ok(()) => {
                lekk.connected = true;
                cx.spawn(async move |view, cx| {
                    while let Some(push) = rx.next().await {
                        if view.update(cx, |v, cx| v.on_push(push, cx)).is_err() {
                            return;
                        }
                    }
                    // The stream ended: the daemon went away.
                    let _ = view.update(cx, |v, cx| {
                        v.connected = false;
                        cx.notify();
                    });
                })
                .detach()
            }
            Err(e) => lekk.error = Some(daemon_error(&e)),
        }
        let mut clicks = alerts::init();
        cx.spawn(async move |view, cx| {
            while let Some(id) = clicks.next().await {
                let _ = view.update(cx, |v, cx| {
                    cx.activate(true);
                    v.select(id, cx);
                });
            }
        })
        .detach();
        lekk.call(json!({"cmd":"settings_get"}), cx, |v, reply, cx| {
            if let Ok(reply) = reply {
                if !v.welcome.settings_loaded {
                    v.preferences = reply["settings"].clone();
                    v.welcome.settings_loaded = true;
                }
                cx.notify();
            }
        });
        lekk.call(json!({"cmd":"kinds"}), cx, |v, reply, cx| {
            v.kinds = reply.as_ref().map(parse_kinds).unwrap_or_default();
            v.refresh(cx);
        });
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

    /// Show a failed reply in the header; ignore a good one.
    fn report(&mut self, reply: Result<Value, String>, cx: &mut Context<Self>) {
        if let Err(e) = reply {
            self.error = Some(e);
            cx.notify();
        }
    }

    fn refresh(&mut self, cx: &mut Context<Self>) {
        self.call(json!({"cmd": "list"}), cx, |v, reply, cx| {
            match reply {
                Ok(r) => {
                    v.agents = parse_agents(&r);
                    v.daemon_rss = r["rss"].as_u64();
                    v.welcome.agents_loaded = true;
                    alerts::badge(&v.agents);
                    for id in v.agents.iter().map(|a| a.id.clone()).collect::<Vec<_>>() {
                        v.screen(id, cx);
                    }
                    v.send_pending(cx);
                    if v.selected.is_none() {
                        if let Some(id) = step(&v.agents, None, 0) {
                            return v.select(id, cx);
                        }
                    }
                }
                Err(e) => v.error = Some(e),
            }
            cx.notify();
        });
    }

    /// Send each first task whose agent can now read it. A waiting agent shows a dialog first.
    fn send_pending(&mut self, cx: &mut Context<Self>) {
        let ready: Vec<String> = self
            .agents
            .iter()
            .filter(|a| a.ready && a.status != "waiting" && self.pending.contains_key(&a.id))
            .map(|a| a.id.clone())
            .collect();
        for id in ready {
            if let Some(text) = self.pending.remove(&id) {
                let req = json!({"cmd": "prompt", "id": id, "text": text});
                self.call(req, cx, Self::report);
            }
        }
    }

    fn on_push(&mut self, push: Push, cx: &mut Context<Self>) {
        match push {
            Push::Settings(value) => {
                self.preferences = value;
                self.welcome.settings_loaded = true;
            }
            Push::Chat { agent_id, messages, snapshot } => {
                if self.selected.as_ref() == Some(&agent_id) {
                    self.follow_chat();
                    if snapshot {
                        self.chat_snapshot += 1;
                        self.watermark = messages.last().map_or(0, |m| m.seq);
                        self.chat = messages;
                    } else {
                        merge(&mut self.chat, messages, self.watermark);
                    }
                }
            }
            Push::Output {
                agent_id,
                seq,
                data,
            } => {
                // An agent another client spawned shows up on its first output.
                // A pending first task also reloads, to see when Claude starts its session.
                if self.pending.contains_key(&agent_id)
                    || !self.agents.iter().any(|a| a.id == agent_id)
                {
                    self.refresh(cx);
                }
                self.mark_active(&agent_id);
                if let Some(command) = self.quick_pending.remove(&agent_id) {
                    self.call(json!({"cmd":"input","id":agent_id,"data":format!("{command}\r")}), cx, Self::report);
                }
                self.screen(agent_id, cx).live(seq, data.as_bytes());
            }
            Push::Removed { agent_id } => {
                self.comments.remove(&agent_id);
                self.screens.remove(&agent_id);
                self.pane_sizes.remove(&agent_id);
                self.agents.retain(|a| a.id != agent_id);
                if self.selected.as_ref() == Some(&agent_id) {
                    self.selected = None;
                    self.dialog = None;
                }
                self.layouts.remove(&agent_id);
                let gone = Pane::Term(agent_id);
                for (id, l) in &mut self.layouts {
                    if !l.retain(|p| p != &gone) {
                        *l = Layout::new(Pane::Term(id.clone()));
                    }
                }
                self.refresh(cx);
            }
            Push::PaneIdle { agent_id } => {
                if self.selected.as_ref() == Some(&agent_id) {
                    self.load_pr(cx);
                }
                self.refresh(cx);
            }
            Push::AgentDone { .. }
            | Push::Hibernated { .. }
            | Push::Changed { .. } => self.refresh(cx),
            Push::Status { agent } => match self.agents.iter_mut().find(|a| a.id == agent.id) {
                Some(row) => {
                    if row.status != "waiting" && agent.status == "waiting" {
                        alerts::waiting(&agent, self.selected.as_ref() == Some(&agent.id), self.preferences["alert_sound"].as_bool().unwrap_or(false));
                    }
                    let ports_changed =
                        row.ports != agent.ports && self.selected.as_ref() == Some(&agent.id);
                    if row.status != agent.status && self.selected.as_ref() != Some(&agent.id) {
                        self.unread.insert(agent.id.clone());
                    }
                    *row = agent;
                    if ports_changed {
                        self.check_ports(cx);
                    }
                    alerts::badge(&self.agents);
                    self.send_pending(cx);
                }
                None => self.refresh(cx),
            },
            // A resumed agent runs in a new pane: start a fresh screen from its scrollback.
            Push::Resumed { agent_id } => {
                self.screens.remove(&agent_id);
                let (rows, cols) = self
                    .pane_sizes
                    .get(&agent_id)
                    .copied()
                    .unwrap_or((self.rows, self.cols));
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
        let (rows, cols) = self
            .pane_sizes
            .get(&id)
            .copied()
            .unwrap_or((self.rows, self.cols));
        self.screens
            .entry(id)
            .or_insert_with(|| Screen::new(rows, cols))
    }

    /// The kind's display name: the daemon's label first, then the built-in one.
    fn kind_name<'a>(&'a self, a: &'a AgentRow) -> &'a str {
        self.kinds
            .iter()
            .find(|k| k.id == a.kind)
            .map_or(a.kind_label(), |k| k.label.as_str())
    }

    fn selected_agent(&self) -> Option<&AgentRow> {
        let id = self.selected.as_ref()?;
        self.agents.iter().find(|a| &a.id == id)
    }

    fn select(&mut self, id: String, cx: &mut Context<Self>) {
        self.unread.remove(&id);
        self.select_chat(id, None, cx);
        self.load_pr(cx);
    }

    /// Ask the daemon for the selected branch's pull request. Runs on select, idle and window focus.
    pub fn load_pr(&mut self, cx: &mut Context<Self>) {
        self.pr_request += 1;
        let request = self.pr_request;
        let Some(id) = self.selected.clone() else { return };
        self.call(json!({"cmd": "pr_status", "id": id}), cx, move |v, reply, cx| {
            if request == v.pr_request {
                v.pr = reply.ok().map(|r| r["pr"].clone()).filter(|pr| pr["number"].is_u64());
                cx.notify();
            }
        });
    }

    /// Output from agent `id`: stamp its activity time and mark it unread unless selected.
    fn mark_active(&mut self, id: &str) {
        if self.selected.as_deref() != Some(id) {
            self.unread.insert(id.to_owned());
        }
        if let Some(a) = self.agents.iter_mut().find(|a| a.id == id) {
            a.active_at = Some(unix_now());
        }
    }

    fn select_chat(&mut self, id: String, target: Option<u64>, cx: &mut Context<Self>) {
        if self.files.dirty() && self.selected.is_some() {
            self.error = Some("Save or discard the open file before switching agents".into());
            cx.notify();
            return;
        }
        self.files.clear();
        self.load_layout(id.clone(), cx);
        self.dialog = None;
        self.generation += 1;
        let generation = self.generation;
        self.tab = if self
            .agents
            .iter()
            .find(|a| a.id == id)
            .is_none_or(|a| a.has_chat(&self.kinds))
        {
            Tab::Chat
        } else {
            Tab::Terminal
        };
        self.chat.clear();
        self.expanded.clear();
        self.scroll = Default::default();
        self.watermark = 0;
        self.load_chat(id.clone(), target, 200, generation, cx);
        self.selected = Some(id);
        self.check_ports(cx);
        self.browser = None;
        self.url.clear();
        self.url_error = None;
        self.diff.clear();
        self.select_file(None);
        self.review_pending = false;
        self.commit_message.clear();
        self.git_result.clear();
        self.error = None;
        // The diff loads now so the Diff tab can show its count.
        self.load_diff(cx);
        cx.notify();
    }

    fn load_chat(
        &self,
        id: String,
        target: Option<u64>,
        limit: u32,
        generation: u64,
        cx: &mut Context<Self>,
    ) {
        let snapshot = self.chat_snapshot;
        self.call(
            json!({"cmd":"chat","id":id,"limit":limit}),
            cx,
            move |v, reply, cx| {
                if generation != v.generation || snapshot != v.chat_snapshot {
                    return;
                }
                if let Ok(reply) = reply {
                    let last = reply["seq"].as_u64().unwrap_or(0);
                    if let Some(seq) = target {
                        let needed = last
                            .saturating_sub(seq)
                            .saturating_add(1)
                            .min(u32::MAX as u64) as u32;
                        if needed > limit
                            && !reply["messages"]
                                .as_array()
                                .is_some_and(|rows| rows.iter().any(|m| m["seq"] == seq))
                        {
                            return v.load_chat(id, target, needed, generation, cx);
                        }
                    }
                    v.follow_chat();
                    v.watermark = reply["seq"].as_u64().unwrap_or(0);
                    let pushes = std::mem::replace(&mut v.chat, messages(&reply));
                    merge(&mut v.chat, pushes, v.watermark);
                    if let Some(i) = target.and_then(|seq| v.chat.iter().position(|m| m.seq == seq))
                    {
                        v.expanded.insert(v.chat[i].seq);
                        v.scroll.scroll_to_top_of_item(i);
                    }
                    cx.notify();
                }
            },
        );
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
            if generation != v.generation || request != v.diff_request {
                return;
            }
            v.has_remote = reply.as_ref().is_ok_and(|r| r["remote"] == true);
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
                // An agent with no worktree yet has no diff: show the empty state, not an error.
                Err(_) => v.diff.clear(),
            }
            cx.notify();
        });
    }

    /// Send `hibernate` or `resume` for the selected agent. The pushed event updates the view.
    fn lifecycle(&mut self, cmd: &'static str, cx: &mut Context<Self>) {
        let Some(id) = self.selected.clone() else {
            return;
        };
        self.call(json!({"cmd": cmd, "id": id}), cx, Self::report);
    }

    fn set_tab(&mut self, tab: Tab, window: &mut Window, cx: &mut Context<Self>) {
        if self.selected.is_none() {
            return;
        }
        self.tab = tab;
        self.confirm_revert = false;
        if let Some(wv) = &self.browser {
            let _ = wv.focus_parent();
        }
        match tab {
            Tab::Browser => self.open_browser(window, cx),
            Tab::Files => { window.focus(&self.focus, cx); self.open_files(cx); }
            Tab::Terminal => self.focus_pane(window, cx),
            Tab::Chat => window.focus(&self.prompt_focus, cx),
            Tab::Diff => {
                window.focus(&self.focus, cx);
                self.load_diff(cx);
            }
        }
        cx.notify();
    }

    /// App shortcuts. They work from every field, the terminal included. True when handled.
    fn on_shortcut(
        &mut self,
        ev: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let k = &ev.keystroke;
        if self.first_run() || !k.modifiers.platform {
            return false;
        }
        if self.tab == Tab::Terminal && self.selected.is_some() && self.pane_key(ev, window, cx) {
            cx.stop_propagation();
            return true;
        }
        match k.key.as_str() {
            "f" | "F" if k.modifiers.shift => self.open_search(window, cx),
            "j" | "k" => self.open_palette(window, cx),
            "," => self.open_settings(window, cx),
            "/" => {
                self.help_open = !self.help_open;
                cx.notify();
            }
            "n" => self.open_new_agent(None, window, cx),
            "s" if self.tab == Tab::Files => self.save_file(cx),
            "1" | "2" | "3" | "4" | "5" => {
                let i = k.key.parse::<usize>().unwrap_or(1) - 1;
                self.set_tab(TABS[i].1, window, cx);
            }
            "up" | "down" => {
                let dir = if k.key == "up" { -1 } else { 1 };
                if let Some(id) = step(&self.agents, self.selected.as_deref(), dir) {
                    if self.selected.as_ref() != Some(&id) {
                        self.select(id, cx);
                        self.set_tab(self.tab, window, cx);
                    }
                }
            }
            _ => return false,
        }
        cx.stop_propagation();
        true
    }

    /// An open menu or shortcuts sheet takes every key; Escape closes it. True when one was open.
    fn menu_key(&mut self, ev: &KeyDownEvent, cx: &mut Context<Self>) -> bool {
        if self.menu.is_none() && !self.help_open {
            return false;
        }
        if ev.keystroke.key == "escape" {
            self.menu = None;
            self.help_open = false;
            cx.notify();
        }
        true
    }

    /// Typing into the focused text field.
    fn on_key(&mut self, ev: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        if self.menu_key(ev, cx) {
            return;
        }
        if self.palette.is_some() {
            return self.palette_key(ev, window, cx);
        }
        if self.settings_open {
            if ev.keystroke.key == "escape" {
                self.settings_open = false;
                cx.notify();
            }
            return;
        }
        if self.search.is_some() {
            return self.search_key(ev, cx);
        }
        if let Some(management::Dialog::Quick { name, command, on_command, .. }) = &mut self.dialog {
            let k = &ev.keystroke;
            if k.key == "tab" {
                *on_command = !*on_command;
                return cx.notify();
            }
            let text = if *on_command { command } else { name };
            match edit(text, &k.key, k.key_char.as_deref(), k.modifiers.shift,
                k.modifiers.platform || k.modifiers.control, false) {
                Edit::Submit => self.add_quick(cx),
                Edit::Changed => cx.notify(),
                Edit::Ignored if k.key == "escape" => {
                    self.dialog = None;
                    cx.notify();
                }
                Edit::Ignored => {}
            }
            return;
        }
        if let Some(management::Dialog::Rename { text, .. }) = &mut self.dialog {
            let k = &ev.keystroke;
            match edit(text, &k.key, k.key_char.as_deref(), k.modifiers.shift,
                k.modifiers.platform || k.modifiers.control, false) {
                Edit::Submit => self.rename(cx),
                Edit::Changed => cx.notify(),
                Edit::Ignored if k.key == "escape" => {
                    self.dialog = None;
                    cx.notify();
                }
                Edit::Ignored => {}
            }
            return;
        }
        if self.dialog.is_some() {
            if ev.keystroke.key == "escape" {
                self.dialog = None;
                cx.notify();
            }
            return;
        }
        if self.new_agent.is_some() {
            return self.new_agent_key(ev, window, cx);
        }
        if self.comment_key(ev, window, cx) { return; }
        if self.commit_focus.is_focused(window) {
            let k = &ev.keystroke;
            match edit(&mut self.commit_message, &k.key, k.key_char.as_deref(), k.modifiers.shift,
                k.modifiers.platform || k.modifiers.control, true) {
                Edit::Submit => self.git_action("commit", cx),
                Edit::Changed => cx.notify(),
                Edit::Ignored => {}
            }
            return;
        }
        if self.tab == Tab::Files && self.file_key(ev, window, cx) { return; }
        let url = self.url_focus.is_focused(window);
        let text = if url {
            &mut self.url
        } else if self.prompt_focus.is_focused(window) {
            &mut self.prompt
        } else {
            return;
        };
        let k = &ev.keystroke;
        let command = k.modifiers.platform || k.modifiers.control;
        match edit(
            text,
            &k.key,
            k.key_char.as_deref(),
            k.modifiers.shift,
            command,
            !url,
        ) {
            Edit::Submit if url => self.load_url(cx),
            Edit::Submit => self.send_prompt(cx),
            Edit::Changed => cx.notify(),
            Edit::Ignored => {}
        }
    }

    /// Resize every screen and tell the daemon when the window size changes.
    fn sync_size(&mut self, window: &Window, cx: &mut Context<Self>) {
        let vp = window.viewport_size();
        let font_scale = self.terminal_font_size() / theme::TEXT_SIZE;
        let banner = if self.waiting() { BANNER_H } else { 0. };
        let cols = ((f32::from(vp.width) - SIDEBAR_W - 24.) / (CELL_W * font_scale))
            .floor()
            .max(10.) as usize;
        let rows = ((f32::from(vp.height) - HEADER_H - banner - 16.) / (CELL_H * font_scale))
            .floor()
            .max(5.) as usize;
        let rows = rows.saturating_sub(2).max(5);
        (self.rows, self.cols) = (rows, cols);
        // Terminals in the selected layout fit their pane; the rest keep the full size.
        let panes: HashMap<String, (usize, usize)> = self.term_sizes(window).into_iter().collect();
        for a in &self.agents {
            let (rows, cols) = panes.get(&a.id).copied().unwrap_or((rows, cols));
            if self.pane_sizes.get(&a.id) == Some(&(rows, cols)) {
                continue;
            }
            self.pane_sizes.insert(a.id.clone(), (rows, cols));
            if let Some(s) = self.screens.get_mut(&a.id) {
                s.resize(rows, cols);
            }
            self.call(
                json!({"cmd":"resize","id":a.id,"rows":rows,"cols":cols}),
                cx,
                |_, _, _| {},
            );
        }
    }

    fn waiting(&self) -> bool {
        self.selected_agent().is_some_and(|a| a.status == "waiting")
    }

    /// The main area: the agent view, or an empty state.
    fn main_area(&mut self, window: &mut Window, cx: &mut Context<Self>) -> gpui::AnyElement {
        if self.agents.is_empty() {
            return sidebar::empty_state(cx).into_any_element();
        }
        if self.selected_agent().is_none() {
            return sidebar::centered("Select an agent", "Pick one on the left, or press ⌘N.")
                .into_any_element();
        }
        let chat = self.selected_agent().is_some_and(|a| a.has_chat(&self.kinds)) || !self.chat.is_empty();
        let body = match self.tab {
            Tab::Chat if chat => self.chat_tab(window, cx).into_any_element(),
            Tab::Chat => self.terminal(window, cx).into_any_element(),
            Tab::Terminal => self.terminal(window, cx).into_any_element(),
            Tab::Diff => self
                .diff_panel(f32::from(window.viewport_size().width) - SIDEBAR_W, window, cx)
                .into_any_element(),
            Tab::Browser => self.browser_panel(window, cx).into_any_element(),
            Tab::Files => self.files_tab(window, cx).into_any_element(),
        };
        div()
            .flex()
            .flex_col()
            .flex_1()
            .min_w_0()
            .h_full()
            .child(self.header(cx))
            .when(self.waiting(), |d| d.child(self.waiting_banner(cx)))
            .child(body)
            .into_any_element()
    }
}

impl Render for Lekk {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        theme::set_light(self.light_mode(window));
        self.sync_size(window, cx);
        // Hidden, not dropped, on other tabs so the page stays loaded. The panel covers it too.
        let in_pane = self.tab == Tab::Terminal
            && self.layout().is_some_and(|l| {
                (!l.zoom && l.contains(&Pane::Browser)) || l.focus == Pane::Browser
            });
        if in_pane && self.browser.is_none() {
            self.build_browser(window);
        }
        if let Some(wv) = &self.browser {
            let _ = wv.set_visible(
                (self.tab == Tab::Browser || in_pane)
                    && self.new_agent.is_none()
                    && self.dialog.is_none()
                    && self.search.is_none() && self.palette.is_none() && !self.settings_open,
            );
        }
        div()
            .relative()
            .size_full()
            .flex()
            .flex_col()
            .bg(c(theme::BG))
            .text_color(c(theme::TEXT))
            .font_family(theme::UI_FONT)
            .text_size(px(theme::TEXT_SIZE))
            .track_focus(&self.focus)
            .on_key_down(cx.listener(|v, ev: &KeyDownEvent, window, cx| {
                if !v.on_shortcut(ev, window, cx) {
                    v.on_key(ev, window, cx);
                }
            }))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|v, _: &MouseDownEvent, window, cx| window.focus(&v.focus, cx)),
            )
            .child(div().flex().flex_1().min_h_0().child(self.sidebar(cx)).child(self.main_area(window, cx)))
            .child(self.status_bar(cx))
            .when_some(self.dialog_panel(cx), |d, p| d.child(p))
            .when_some(self.search_panel(cx), |d, p| d.child(p))
            .when_some(self.new_agent_panel(window, cx), |d, panel| d.child(panel))
            .when_some(self.palette_panel(cx), |d, p| d.child(p))
            .when_some(self.settings_panel(cx), |d, p| d.child(p))
            .when_some(self.welcome_panel(cx), |d, p| d.child(p))
            .when_some(self.help_panel(cx), |d, p| d.child(p))
            .when_some(self.menu_panel(cx), |d, p| d.child(p))
    }
}
