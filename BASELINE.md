# Project Baseline: Native Rust AI Agent Workspace

## 1. Goal
Build a native Rust workspace for AI coding agents.
Combine Orca's UX (git worktrees, graphical chat, diff review, optional browser) with Herdr's lightweight daemon and CLI.
Use as little RAM as possible; Orca (Electron) uses about 1.3 GB idle, so stay far below that.

---

## 2. Non-Negotiable Architecture

### Strict Core / UI Split
- **`core` + `daemon` (Headless):** Owns PTYs (`portable-pty`), git worktrees, SQLite state, agent lifecycle, CLI, and MCP server. It has zero GUI dependencies.
- **`ui` (GPUI):** Pure client of the daemon over local IPC. Closing the UI never kills running agents.
- **GPUI Dependency:** GPUI has no stable crates.io release. Pin GPUI to a specific Zed git commit. macOS is the first target; Windows support is less mature.
- **Terminal Renderer:** The terminal renderer uses `alacritty_terminal` for VT parsing. Do not write a custom VT parser.
- **Diff Updates:** Diff updates use a file watcher (`notify` crate), so zero polling holds.
- **`webview` (`wry`, Optional, Later):** Lazy-load `wry` only when a browser pane opens (`WKWebView` / `WebView2` / `WebKitGTK`). It uses zero RAM when closed.

### Security
- Create the IPC socket with mode `0600`.
- The daemon checks the peer UID on every connection.

---

## 3. Resource & Performance Targets
Measure RAM as RSS after 60 s idle on macOS using a release build.
- **Daemon idle RAM (reference target, not a limit):** `< 30 MB`
- **GPUI idle RAM (no browser open, reference target, not a limit):** `< 150 MB`
- **RAM rule:** Every milestone reports measured idle RSS. A RAM increase needs a stated reason.
- **Zero polling:** All state updates use push events over IPC, never polling loops.
- **Auto-hibernation:** Kill idle agent processes (500 MB–1 GB each in Node/Python) on timeout or demand. Resume them from disk (`--resume`) without losing workspace state.

---

## 4. Agent-First Contract
Every user-facing feature in `core` must expose three surfaces from a single handler:
1. **CLI command** with `--json` output
2. **MCP tool** for native agent discovery and control
3. **Push event** on state change (`pane_idle`, `agent_done`, `diff_ready`, `error`)

---

## 5. Flexibility Boundaries (For Future Growth)
- **`AgentAdapter` trait:** Standardizes `spawn`, `resume`, `send_prompt`, `parse_status`, and `capabilities`. New CLI agents (Claude Code, Codex, Gemini, Aider) plug in without changing `core` or `ui`.
- **`parse_status` priority:** Prefer structured output (hooks or JSON stream). Use PTY text parsing only as a fallback.
- **Hibernation capability:** Hibernation/resume is a capability flag in `capabilities()`, not a guarantee. Do not hibernate agents without `--resume`.
- **Versioned SQLite + JSON config:** Use forward-compatible schema migrations so new features never break existing sessions.
- **Transport-agnostic IPC:** Keep a transport-agnostic IPC trait. Version 1 implements only the local Unix socket; SSH is later work.

---

## 6. Proposed Workspace Layout
```text
workspace/
├── Cargo.toml
├── crates/
│   ├── core/       # Domain models, AgentAdapter trait, git worktree, SQLite
│   ├── daemon/     # PTY host (portable-pty), IPC server, push events, hibernation
│   ├── cli/        # Fast CLI + --json + MCP server
│   └── ui/         # GPUI app, terminal (alacritty_terminal), chat/diff views (wry webview later)
```

---

## 7. Version 1 Scope
- **In:** macOS only; `core`, `daemon`, `cli` (with `--json` and MCP), `ui` with terminal, chat, and diff views; Claude Code adapter first.
- **Out (Later):** `wry` webview pane, Windows named pipes, Linux, SSH/remote daemon.

---

## 8. Milestones
1. **`core` + `daemon`:** Spawn an agent in a PTY inside a git worktree and store state in SQLite. Exit: report idle RSS.
2. **`cli` + MCP:** Expose every `core` handler through CLI `--json` and MCP. Exit: one command drives a full agent session.
3. **`ui`:** Build the GPUI client with terminal, chat, and diff views over IPC. Exit: closing the UI leaves agents running; report idle RSS.
4. **Hibernation:** Kill and resume an idle agent. Exit: the resumed session keeps its worktree and history.
