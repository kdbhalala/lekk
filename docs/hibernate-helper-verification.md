# Detached helper verification

Hibernation stopped agent helpers inside their install roots. The PID and process start time check stayed in place.

| Agent | Stopped | Left running after hibernation | Stopped RSS (KiB) |
| --- | --- | --- | ---: |
| Copilot | Agent and same-group launcher child | None | 447,856 |
| Gemini | Gemini was unavailable on PATH | None | — |
| Pi | Agent and detached Node test helper | Detached Node dev server | 168,624 |
| Codex | Agent and detached `codex app-server` | Python HTTP server and four Git processes | 125,888 |
| OpenCode | Agent and detached `opencode serve --service` | None | 848,224 |

RSS is the sum of the last resident memory readings for stopped processes. The Python server returned HTTP 200 after hibernation.

Copilot 1.0.121 rejected the fresh-launch session flag. The installed launcher accepted the resume flag, which allowed the hibernation check.

The Pi and Codex checks supplied session IDs in isolated test state. They launched detached test children under the real agents.

`cargo build`, `cargo test`, and `cargo clippy -- -D warnings` passed. Tests reported 177 passed and 2 ignored.

The checks used isolated homes and ran without the GUI. Cleanup removed the test homes and stopped all test processes.
