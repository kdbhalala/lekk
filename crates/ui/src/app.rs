//! Root view and its state. Every change arrives as a daemon push or a reply.
//! The views live in the child modules, one file per area.

mod alerts;
mod automations;
mod browser;
mod chat;
mod comments;
mod daemon;
mod dictation;
mod diff;
mod files;
mod header;
mod help;
mod issues;
pub(crate) mod keys;
mod machines;
mod management;
mod mentions;
mod menu;
mod new_agent;
mod palette;
mod peek;
mod search;
mod secrets;
mod settings;
mod sidebar;
mod status;
mod tasks;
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
const SIDEBAR_W: f32 = 280.;
/// The title bar strip drawn under the macOS window buttons.
const TITLEBAR_H: f32 = 28.;
/// Title bar plus the agent header (title row and tab row) above the tab content.
const HEADER_H: f32 = TITLEBAR_H + 84.;
const BANNER_H: f32 = 44.;
const STATUS_H: f32 = 28.;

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
    shortcuts: keys::Shortcuts,
    /// Focused when the user clicks the terminal: keys then go to the agent's PTY.
    term_focus: FocusHandle,
    peek_focus: FocusHandle,
    peek_previous_focus: Option<FocusHandle>,
    prompt_focus: FocusHandle,
    /// Text an input method or dictation is still composing in the prompt, in UTF-16 units.
    prompt_marked: Option<std::ops::Range<usize>>,
    palette: Option<palette::Palette>,
    files: files::Files,
    comments: HashMap<String, comments::Comments>,
    settings_open: bool,
    preferences: Value,
    welcome: welcome::Welcome,
    settings_error: String,
    /// Which Keychain secrets are set, by name. Values never reach the UI.
    secrets: Value,
    /// The secret being typed in Settings: its name and the text so far.
    secret_edit: Option<(String, String)>,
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
    /// Delegated tasks on this Mac, newest first.
    tasks: Vec<ui::agents::TaskRow>,
    /// The agent shown in the peek overlay.
    peek: Option<String>,
    /// The task list shows every task, not only the newest three.
    all_tasks: bool,
    /// The terminal whose whole text Cmd+A selected; Cmd+C copies it.
    term_all: Option<String>,
    /// Part of a line left over from trackpad scrolling.
    scroll_rest: f32,
    worktrees: Vec<ui::agents::WorktreeRow>,
    collapsed_worktrees: HashSet<String>,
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
    diff_base: Option<(String, u64)>,
    diff_operation: Option<String>,
    /// The selected worktree's repo has a remote, so Push and Create PR can work.
    has_remote: bool,
    /// The push stream from the daemon is open.
    connected: bool,
    /// Remote machines from the settings, each with its ssh runner.
    machines: Vec<machines::Machine>,
    /// Machine sections folded in the sidebar, by host. The empty string is this Mac.
    collapsed: HashSet<String>,
    /// Runners report machine states here.
    machine_tx: mpsc::UnboundedSender<(String, ui::machines::State)>,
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
    mentions: mentions::Mentions,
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
    pub fn new(sock: PathBuf, shortcuts: keys::Shortcuts, cx: &mut Context<Self>) -> Self {
        let (machine_tx, mut machine_rx) = mpsc::unbounded();
        let mut lekk = Lekk {
            shortcuts,
            focus: cx.focus_handle(),
            term_focus: cx.focus_handle(),
            peek_focus: cx.focus_handle(),
            peek_previous_focus: None,
            prompt_focus: cx.focus_handle(),
            prompt_marked: None,
            palette: None,
            files: files::Files::new(cx.focus_handle()),
            comments: HashMap::new(),
            settings_open: false,
            preferences: Value::Null,
            welcome: welcome::Welcome::default(),
            settings_error: String::new(),
            secrets: Value::Null,
            secret_edit: None,
            commit_focus: cx.focus_handle(),
            commit_message: String::new(),
            git_result: String::new(),
            url_focus: cx.focus_handle(),
            url: String::new(),
            url_error: None,
            browser: None,
            new_agent: None,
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
            tasks: Vec::new(),
            peek: None,
            all_tasks: false,
            term_all: None,
            scroll_rest: 0.,
            worktrees: Vec::new(),
            collapsed_worktrees: HashSet::new(),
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
            diff_base: None,
            diff_operation: None,
            has_remote: false,
            connected: false,
            machines: Vec::new(),
            collapsed: HashSet::new(),
            machine_tx,
            help_open: false,
            pr: None,
            pr_request: 0,
            daemon_rss: None,
            diff_path: None,
            patch_scroll: Default::default(),
            confirm_revert: false,
            review_pending: false,
            prompt: String::new(),
            mentions: mentions::Mentions::default(),
            error: None,
        };
        // Pushes arrive on a blocking reader thread; this task wakes only when one arrives.
        let (tx, mut rx) = mpsc::unbounded();
        match ipc::subscribe(&sock, None, tx) {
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
        cx.spawn(async move |view, cx| {
            while let Some((host, state)) = machine_rx.next().await {
                if view.update(cx, |v, cx| v.on_machine(host, state, cx)).is_err() {
                    return;
                }
            }
        })
        .detach();
        // Ends each ssh tunnel with the app; a remote daemon and its agents keep running.
        cx.on_app_quit(|v: &mut Self, _| {
            v.machines.clear();
            async {}
        })
        .detach();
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
                    v.sync_machines(cx);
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

    fn selected_agent(&self) -> Option<&AgentRow> {
        let id = self.selected.as_ref()?;
        self.agents.iter().find(|a| &a.id == id)
    }

    fn selected_worktree(&self) -> Option<&ui::agents::WorktreeRow> {
        let id = self.selected.as_ref()?;
        self.worktrees.iter().find(|w| w.id() == *id)
    }

    fn selected_worktree_path(&self) -> Option<String> {
        self.selected_worktree().map(|w| w.path.clone())
            .or_else(|| self.selected_agent().map(|a| a.worktree.clone()).filter(|p| !p.is_empty()))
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
        self.mentions = Default::default();
        let tree = ui::machines::untagged(&id).starts_with("worktree/");
        let agent = self.agents.iter().find(|a| a.id == id);
        let chat = !tree && agent.is_none_or(|a| a.has_chat(&self.kinds));
        self.tab = if tree { Tab::Diff } else if chat { Tab::Chat } else { Tab::Terminal };
        if !tree {
            self.load_layout(id.clone(), cx);
        }
        self.dialog = None;
        self.generation += 1;
        self.chat.clear();
        self.expanded.clear();
        self.scroll = Default::default();
        self.watermark = 0;
        if chat {
            self.load_chat(id.clone(), target, 200, self.generation, cx);
        }
        self.selected = Some(id);
        self.check_ports(cx);
        self.browser = None;
        self.url.clear();
        self.url_error = None;
        self.diff.clear();
        self.diff_base = None;
        self.diff_operation = None;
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
            v.diff_base = reply.as_ref().ok().and_then(|r| serde_json::from_value(r["base"].clone()).ok());
            v.diff_operation = reply.as_ref().ok().and_then(|r| r["operation"].as_str()).map(str::to_owned);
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

    /// Send a life-cycle request for the selected agent. The pushed event updates the view.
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
        if self.selected_worktree().is_some() && !matches!(tab, Tab::Diff | Tab::Files)
            || self.selected_agent().is_some_and(|a| a.is_terminal()) && tab != Tab::Terminal
        {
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
            Tab::Terminal => self.show_agent_if_waiting(window, cx),
            Tab::Chat => window.focus(&self.prompt_focus, cx),
            Tab::Diff => {
                window.focus(&self.focus, cx);
                self.load_diff(cx);
            }
        }
        cx.notify();
    }

    /// Resize every screen and tell the daemon when the window size changes.
    fn sync_size(&mut self, window: &Window, cx: &mut Context<Self>) {
        let vp = window.viewport_size();
        let (cell_w, cell_h) = self.cell();
        let banner = self.banner_h();
        let cols = ((f32::from(vp.width) - SIDEBAR_W - 24.) / cell_w)
            .floor()
            .max(10.) as usize;
        let rows = ((f32::from(vp.height) - HEADER_H - banner - 16.) / cell_h)
            .floor()
            .max(5.) as usize;
        let rows = rows.saturating_sub(2).max(5);
        (self.rows, self.cols) = (rows, cols);
        // Terminals in the selected layout fit their pane; the rest keep the full size.
        let panes: HashMap<String, (usize, usize)> = self.term_sizes(window).into_iter().collect();
        for a in &self.agents {
            let (rows, cols) = if self.peek.as_ref() == Some(&a.id) {
                self.peek_size(window)
            } else {
                panes.get(&a.id).copied().unwrap_or((rows, cols))
            };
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
        self.selected_agent().is_some_and(AgentRow::needs_input)
    }

    /// Height of the waiting banner and the task list under the header.
    fn banner_h(&self) -> f32 {
        (if self.waiting() { BANNER_H } else { 0. }) + self.tasks_h()
    }

    /// The main area: the agent view, or an empty state.
    fn main_area(&mut self, window: &mut Window, cx: &mut Context<Self>) -> gpui::AnyElement {
        if self.agents.is_empty() && self.worktrees.is_empty() {
            return sidebar::empty_state(cx).into_any_element();
        }
        if self.selected_agent().is_none() && self.selected_worktree().is_none() {
            return sidebar::centered("Select a worktree", "Choose a worktree, agent or terminal in the sidebar.")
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
            .when(!self.selected_agent().is_some_and(|a| a.is_terminal()), |d| d.child(self.header(cx)))
            .when(self.waiting(), |d| d.child(self.waiting_banner(cx)))
            .when_some(self.tasks_panel(cx), |d, p| d.child(p))
            .child(
                div().relative().flex().flex_col().flex_1().min_h_0()
                    .child(body)
                    .when_some(self.peek_panel(window, cx), |d, p| d.child(p)),
            )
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
            .child(
                div().id("titlebar").h(px(TITLEBAR_H)).flex_shrink_0()
                    .bg(c(theme::PANEL)).border_b_1().border_color(c(theme::BORDER))
                    .on_mouse_down(MouseButton::Left, |ev: &MouseDownEvent, window, _| {
                        if ev.click_count == 2 {
                            window.titlebar_double_click();
                        } else {
                            window.start_window_move();
                        }
                    }),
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
