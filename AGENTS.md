# AGENTS.md

Practical notes for working in this repository. For architecture, module responsibilities, and feature behavior, see [README.md](README.md) and [docs/adr/](docs/adr/).

## Workspace layout

- Four crates in one Cargo workspace (`edition = "2024"`, `resolver = "3"`):
  - `crates/waddle-protocol`: shared models, layout tree, transcript parser, terminal frames, WebSocket wire protocol (native + `wasm32`).
  - `crates/waddle-ui`: shared GPUI views (native + `wasm32`).
  - `crates/waddle-web`: `wasm32-unknown-unknown` browser entry point plus static assets in `crates/waddle-web/web/` (`index.html`, `manifest.webmanifest`, `sw.js`, icons).
  - `crates/waddle`: native binary only (no `lib` target — target it with `-p waddle --bin waddle`).
- `default-members` omits `waddle-web` because it only compiles for `wasm32-unknown-unknown`. Run `cargo test` (uses `default-members`) or `cargo test --workspace --exclude waddle-web`, not bare `cargo test --workspace`.
- `templates/bot/AGENTS.md` and `templates/bot/CLAUDE.md` are templates copied into new bot folders, not instructions for this repo.
- Keep `README.md` and the relevant ADR in `docs/adr/` updated in the same change when behavior, CLI flags, settings keys, or wire protocols change.

## UI

- Waddle has one look (`crates/waddle-ui/src/theme.rs`); there are no themes.
- Build views from the shared controls in `crates/waddle-ui/src/ui.rs` (glass and card surfaces, panels, buttons, pills, fields, segmented choices, steppers, menu rows). When one doesn't fit, extend it rather than adding a near-duplicate in the view.

## Building and testing

- **Native tests:** `cargo test`
- **Native lint:** `cargo clippy --all-targets -- -D warnings`
- **Web / WASM check & lint:**
  ```bash
  cargo check -p waddle-web --target wasm32-unknown-unknown
  cargo clippy -p waddle-web --target wasm32-unknown-unknown -- -D warnings
  ```
- **Web bundle:** `scripts/build-web.sh` (debug) or `scripts/build-web.sh --release` (runs `wasm-bindgen`, optional `wasm-opt -O3`, copies `crates/waddle-web/web/*` into `web-dist/`).
- **`ghostty-vt-sys` build dependency:** compiling `crates/waddle` into a cold `target/` directory or after `Cargo.lock` changes invokes `ghostty-vt-sys`'s build script, which downloads the `libghostty-vt` release tarball or builds with Zig. In a network-less or PATH-restricted sandbox, that fails with DNS errors or missing `zig`; run the `cargo` step outside the sandbox, or supply `GHOSTTY_RELEASE_DIR` / `ZIG`.
- **Worktrees build in their own `target/`:** the workspace's own crates get the same artifact paths in every checkout (`target/debug/build/waddle/<hash>/…`), so a worktree passing `--target-dir <main-checkout>/target` overwrites the main checkout's binaries, and `cargo test` can run the other checkout's test binary as fresh. A first build takes several minutes and gigabytes of disk.
- **Temp dirs in unit tests:** tests in `control.rs`, `bridge.rs`, and `projects.rs` create directories in `std::env::temp_dir()`. Give every test a distinct prefix plus `std::process::id()` so parallel `cargo test` runs do not collide.

## Runtime, sockets, and sandboxes

- **CLI behavior:** bare `waddle` (or `waddle --url <url>`) launches the desktop GUI. In headless/agent shells, always pass an explicit subcommand (`waddle --help`, `waddle ls`, `waddle split`, `waddle show`, `waddle serve`, `waddle bridge`, `waddle remote`).
- **Control socket:** `waddle serve` listens on `$XDG_RUNTIME_DIR/waddle/waddle.sock` (fallback `$XDG_STATE_HOME/waddle/run/waddle.sock`, both directories mode `0700`; `WADDLE_SOCKET` overrides).
  - Speaks one JSON line per connection: `Split` (no reply), `{"op":"replacing","address":...}` (`waddle split --name` before it ends the split its `Split` replaces, replies `ok`), `{"op":"list","all":bool}` (`waddle ls`, replies with `Vec<ListedSession>`), `{"session_patch":...}` (`waddle remote session`, replies `ok`), `{"op":"todos"}` (`waddle todo`, no reply: reload `todos.json`), `{"op":"new_task","task":...}` (`waddle task new`, replies `{"task","session"}` or `{"error"}` once the chat is made), `{"op":"new_chat","session":<id>,"chat":...}` (`waddle chat new`, replies `{"session","address"}` or `{"error"}`), `{"op":"remove_task","task":<path>|null,"session":<id>|null,"trash_leftovers":bool}` (`waddle task remove`, replies `{"task"}` or `{"error"}`; the task's sessions end after the client hangs up), and `{"op":"show","paths":[...],"session":...}` (`waddle show`, replies `{"shown":N}` or `{"error"}`).
  - Keep new request/response fields backward-compatible (`#[serde(default)]`) so rolling restarts and remote machines running slightly older builds do not break.
- **Sandbox socket exposure:** `bridge.rs` adds dedicated parent directories of `WADDLE_SOCKET` and `HC_TERMINAL_SOCKET` to `extra_dirs` (Antigravity `--add-dir`, Codex `writableRoots`) so sandboxed agents can run `waddle split`, `waddle ls`, and `hc`. It skips shared roots (`/`, `/tmp`, `/run`, `/var/run`, `/run/user/<uid>`, `$XDG_RUNTIME_DIR`). Never expose `$XDG_RUNTIME_DIR` directly.
- **`HC_TERMINAL_ID`:** `hc::command()` strips `HC_TERMINAL_ID` because running `hc send` from inside an hc terminal wraps payloads in `<hc from="...">...</hc>`, which breaks Waddle's JSON control/queue messages. Keep `UnsetEnvironment=HC_TERMINAL_ID` in systemd units running `waddle serve`.
- **Remote machines:** `waddle remote …` runs on connected machines via `hc exec` using the `waddle` binary on that machine's `PATH`. Remote machines must be updated when `Listing` or `waddle remote` subcommands gain required capabilities; keep new `Listing` fields `#[serde(default)]`.

## State on disk and task cleanup

- `waddle serve` keeps authoritative state in memory and writes `$XDG_STATE_HOME/waddle/sessions.json` and `layout.json` on updates. Do not edit those files on disk while `waddle serve` is running — it will overwrite your changes.
- To archive/remove a task against a running server, run `waddle task remove [--trash-leftovers] <folder>` or send `ClientMsg::RemoveTask` (`{"type":"remove_task","task":"<path>"}`; add `"trash_leftovers":true` to move other files in the task folder to the trash, else a folder holding any gets `ServerMsg::TaskLeftovers` back and nothing is removed) over `/ws` (or stop the service before editing state files).
- `projects::remove_task` only runs `git worktree remove --force` for linked worktrees under `~/.worktrees/<task-slug>/`, after checking that none has changes (`git status --porcelain --ignore-submodules=none`; one with changes stops it before anything is removed) and removes the task folder with `remove_dir`, after moving other files and subdirectories in `~/.waddle/tasks/<task-slug>/` to the trash when `trash_leftovers` is set (else `remove_dir` fails on them). Non-standard worktree paths must be cleaned up separately.

## Local dev and redeploying a server host

- **Desktop live-reload:** `scripts/dev.sh` watches the workspace with `watchexec` and replaces only the desktop window, leaving running `waddle bridge` sessions alive.
- **Desktop entry:** `scripts/install-desktop.sh [path-to-binary]` installs the desktop file and icon with the current shell's `PATH` embedded so GUI launchers find `hc`, `claude`, `agy`, `codex`, `glab`, and `gh`.
- **Redeploying `waddle serve` (release):**
  1. `cargo build --release -p waddle --bin waddle`
  2. `scripts/build-web.sh --release`
  3. Install the binary atomically to avoid `ETXTBSY` on the running executable:
     ```bash
     install -m 755 target/release/waddle ~/.local/bin/waddle.new
     mv ~/.local/bin/waddle.new ~/.local/bin/waddle
     ```
  4. Sync `web-dist/` to the server's `--web-dir` (default `~/.local/share/waddle/web/`):
     ```bash
     rsync -a --delete web-dist/ ~/.local/share/waddle/web/
     ```
  5. Restart the user service (`systemctl --user restart waddle.service`; set `XDG_RUNTIME_DIR=/run/user/$(id -u)` in SSH or non-graphical sessions).
  6. Verify service health (`systemctl --user status waddle.service`, `GET /health`, `GET /sw.js`, and `waddle ls`).
