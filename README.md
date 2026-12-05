# Lekk

Lekk runs AI coding agents in git worktrees, with a chat view, diff review and an optional browser. It is a native Rust app. A headless daemon owns the agents, and the CLI and UI are clients of it.

## Why

- Native Rust, no Electron. Measured RSS on macOS (release build): daemon 12 MB and UI 100 MB with 3 agents running, browser pane closed.
- Each agent runs in its own git worktree. You review its diff and stage or revert files from the UI or the CLI.
- The daemon keeps agents running when the UI closes. Idle agents hibernate and resume with their session.

## Features

- Sidebar: projects with their agents, a status dot and word per agent, the agent kind and branch, unread marks and the last activity time.
- Status bar: agent counts by status, connected machines and the daemon's memory.
- First-run setup: pick an agent and a project folder, then start the first session. Settings: theme (dark, light, system), default agent, default repository, terminal font size and alert sound.
- Chat tab for every agent with a chat (see Status): markdown, tool rows with file names and +/- counts, and folded output.
- Prompt queue: prompts sent while an agent works wait, then go out when it is idle.
- Terminal tab: the agent's terminal plus extra shells, in tabs and splits that you can drag, resize, zoom and save.
- Diff tab: changed files and patches. Stage, revert, comment on lines and send the comments to the agent. Commit, push and create a pull request.
- Pull request chip with the checks result, on the branch of the selected agent.
- Needs-input banner and macOS notifications when an agent asks for permission or input.
- Hibernate and resume. Agents left running by a stopped daemon come back hibernated, ready to resume.
- Chat search across all agents and connected machines, with the speaker and a match count.
- Files and Browser tabs, quick commands per project, a command palette and a shortcut sheet (Cmd+/).
- Remote machines over SSH: run and watch agents on another computer from the same sidebar (see Remote machines).

<img src="docs/agents.png" alt="Three agents in the sidebar and a Copilot chat with tool rows" width="700">

<img src="docs/diff-review.png" alt="Diff tab with a line comment ready to send to the agent" width="700">

## Remote machines

Click **+ Add machine** in the sidebar and type a host alias from `~/.ssh/config`. Lekk starts `lekk daemon` on that host over ssh and forwards its socket. The machine's agents show under its name, and New agent, search, diff, commit and quick commands work there too.

Requirements on the remote host:

- `lekk` and `daemon` installed and on `PATH` for non-interactive ssh.
- Key-based ssh login. Lekk runs ssh with `BatchMode=yes`, so it never asks for a password.
- The agent CLIs you want to run there, installed and signed in.

<img src="docs/remote.png" alt="Sidebar with This Mac and a devbox machine section, and a remote Copilot chat" width="700">

## Status

Early. macOS only. Agent kinds: Claude Code (`claude`, the default), Codex (`codex`), Antigravity (`agy`), and 20 more CLI agents (see Agent kinds). Claude, Codex, Antigravity, Copilot, OpenCode, OMP, Droid, Kimi and Grok have a Chat tab, and search covers all of them.

## Requirements

- Rust toolchain (stable).
- Xcode command line tools.
- Claude Code installed and logged in, for Claude agents.
- Codex CLI (`codex`) installed and logged in, for Codex agents.
- Antigravity CLI (`agy`) installed and signed in, for Antigravity agents.
- For any other kind: that agent's CLI on `PATH`, installed and signed in. Lekk does not install or sign in to them.
- For remote machines: ssh with key login, and `lekk` installed on the remote host (see Remote machines).

## Install

1. Run `scripts/bundle-macos.sh`.
2. Open `target/Lekk.dmg`.
3. Drag Lekk to Applications.
4. On first launch, right-click Lekk and choose Open. The local build uses an ad-hoc signature.

## Build from source

```sh
cargo build --release
```

This builds three binaries in `target/release/`:

- `lekk`: the CLI and MCP server.
- `daemon`: the headless daemon. `lekk` starts it when it is not running. Keep it in the same directory as `lekk`.
- `lekk-ui`: the desktop UI.

## Quick start

Start from a repository with at least one commit. Replace the paths and names with yours. `--repo` creates the worktree next to the repository, in `REPO-worktrees/BRANCH`.

1. Create an agent in a new worktree on a new branch. `--kind` picks an agent kind (see Agent kinds). The default is `claude`:

   ```sh
   lekk agent spawn --id a1 --repo /path/to/repo --branch feat-login --kind codex
   ```

2. Send a prompt:

   ```sh
   lekk agent send a1 "Fix the login bug. Add a test."
   ```

3. Check status and chat:

   ```sh
   lekk agent list
   lekk agent chat a1 --limit 20
   ```

4. Review the diff, then stage a file:

   ```sh
   lekk agent diff a1
   lekk agent stage a1 src/login.rs
   ```

5. Stop the agent, then revert a file. `revert` needs a stopped or hibernated agent:

   ```sh
   lekk agent stop a1
   lekk agent revert a1 src/login.rs
   ```

6. Hibernate an idle agent, then resume it. `hibernate` needs an idle agent:

   ```sh
   lekk agent hibernate a1
   lekk agent resume a1
   ```

Other commands:

- `lekk agent spawn --id shell1 --kind shell --parent a1` opens a login shell in the agent’s worktree.
- `lekk agent ports a1` checks which detected ports accept connections.
- `lekk search "login" --limit 20` searches chats across agents.
- `lekk agent wait a1 --status idle,waiting --timeout-ms 60000` waits for either status.
- `lekk agent remove a1 --delete-branch` removes a stopped agent’s worktree and merged branch. Add `--force` to discard changes or delete an unmerged branch.
- `lekk cleanup preview` lists clean, merged worktrees that qualify for removal. Run `lekk cleanup run` to remove them and their branches.
- `lekk agent get ID`: one agent.
- `lekk agent keys ID KEY...`: send keys, such as `enter`, `esc`, `up`, `down`, `ctrl-c`.
- `lekk agent resize ID --rows N --cols N`: resize the terminal.
- `lekk events follow --count N --idle-timeout-ms MS`: print pushed events.
- `lekk workspace add --repo REPO --path DIR --branch BRANCH`: create a worktree without an agent. Prints nothing on success in text mode.
- `lekk workspace list`: list worktrees.

Add `--json` before any command for JSON output.

Run `lekk --help` or `lekk agent --help` for the full list.

Open the UI:

```sh
target/release/lekk-ui
```

<img src="docs/chat.png" alt="Codex chat with Bash and Edit tool rows" width="700">

<img src="docs/search.png" alt="Chat search results for hello in a Codex chat" width="700">

## Agent kinds

`lekk agent spawn --kind KIND` runs the program below. An agent whose program is not on `PATH` fails with `PROGRAM not found on PATH`.

| Kind | Program | Resume | Chat | Status from | Tested |
|---|---|---|---|---|---|
| `claude` | `claude` | `--resume ID` | yes | Claude hooks, then screen | not retested here |
| `codex` | `codex` | `resume ID` | yes | Codex `notify`, then screen | not retested here |
| `agy` | `agy` | `--conversation ID` | yes | screen | not retested here |
| `opencode` | `opencode` | `--session ID` | yes | screen | yes: file edit, idle, resume, hibernate |
| `copilot` | `copilot` | `--resume=ID` | yes | screen | yes: trust and permission menus, idle, resume, hibernate |
| `pi` | `pi` | `--session ID` | no | screen | partly: running, resume. Idle not shown on screen |
| `crush` | `crush` | `--session ID` | no | screen | needs login: stopped at the provider menu |
| `cursor` | `cursor-agent` | `--resume ID` | no | screen | not tested |
| `omp` | `omp` | `--resume=ID` | yes | screen | not tested |
| `droid` | `droid` | `--resume ID` | yes | screen | not tested |
| `devin` | `devin` | `--resume ID` | no | screen | not tested |
| `kimi` | `kimi` | `--session ID` | yes | screen | not tested |
| `kilo` | `kilo` | `--session ID` | no | screen | not tested |
| `hermes` | `hermes` | `--resume ID` | no | screen | not tested |
| `qoder` | `qodercli` | `--resume ID` | no | screen | not tested |
| `qwen` | `qwen` | `--resume ID` | no | screen | not tested |
| `letta` | `letta` | `--conversation ID` | no | screen | not tested |
| `mastracode` | `mastracode` | `--thread ID` | no | screen | not tested |
| `grok` | `grok` | `--resume ID` | yes | screen | not tested |
| `amp` | `amp` | none | no | screen | not tested |
| `kiro` | `kiro` | none | no | screen | not tested |
| `gemini` | `gemini` | none | no | screen | not tested |
| `cline` | `cline` | none | no | screen | not tested |

- Screen status reads the terminal text only. Lekk does not learn the session id of these kinds. To resume one, pass its id: `lekk agent spawn --id a2 --worktree PATH --kind opencode --resume ID`. Hibernate works after that.
- A kind with no resume, or with no session id, cannot hibernate.
- Idle is not shown on the Pi screen. A Pi agent stays `running` after its turn.
- The "not tested" rows come from the command names and resume flags in the agent docs. Their screen markers are not checked.
- Custom command: the New agent panel runs any command you type, in a terminal only. No status, no Chat, no resume.

## MCP

`lekk mcp` runs an MCP server over stdio. Its tools are the same handlers as the CLI commands.

Add it to Claude Code:

```sh
claude mcp add lekk /path/to/target/release/lekk mcp
```

## Architecture

- `crates/core`: domain models, the `AgentAdapter` trait, git worktrees, and the SQLite store. No GUI dependencies.
- `crates/daemon`: owns the PTYs, the IPC server, push events and hibernation. No GUI dependencies.
- `crates/cli`: the `lekk` command, JSON output and the MCP server.
- `crates/ui`: the `lekk-ui` desktop client.

The daemon and clients talk over a Unix socket with mode `0600`. The daemon checks the peer UID on each connection. The daemon pushes events when state changes. Clients do not poll.

Environment variables:

- `LEKK_HOME`: one directory for the socket, `lekk.db` and `config.json`. Use it for isolated test runs.
- `LEKK_SOCKET`: the socket path. It overrides `LEKK_HOME` for the socket only.

Without these variables, the socket is `$XDG_RUNTIME_DIR/lekk/lekk.sock`, or `~/Library/Caches/lekk/lekk.sock` when `XDG_RUNTIME_DIR` is unset. The data is in `~/Library/Application Support/lekk`.

## Development

```sh
cargo build
cargo test
cargo clippy -- -D warnings
```

## License

License: MIT. See LICENSE.

### Keyboard shortcuts

Set shortcuts by command name in `keys.json` beside `config.json`. Restart Lekk to load changes.
Open the Keyboard Shortcuts sheet to see active keys. Hover over an entry for its command name.

```json
{"settings.open": "cmd-shift-o", "pane.split_right": "cmd-alt-d"}
```
