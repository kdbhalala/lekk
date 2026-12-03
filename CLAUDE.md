# Lekk: agent rules

spec: BASELINE.md

## Hard rules
- Use as little RAM as possible. No polling loops: push events only.
- `core` and `daemon` have zero GUI dependencies. `ui` must not depend on GPUI until milestone 3.
- Smallest working code. Reuse std and already-added crates before adding new ones. No speculative abstractions.
- Non-trivial logic ships with at least one test.
- `cargo build`, `cargo test` and `cargo clippy -- -D warnings` must pass before work is done.
- Commit on main with `<type>: <description>` messages (feat, fix, test, docs, chore). Do not push.
- Report: what was built, test summary, RSS measurement if relevant, open problems.
