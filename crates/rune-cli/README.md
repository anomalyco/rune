# rune-cli

First-class cross-platform CLI (`rune`) for creating, checking, and running Rune applications without repository scripts, Bash, or Python.

## Install

```sh
cargo install --git https://github.com/anomalyco/rune --rev <dev-rev> rune-cli
```

Or from a local Rune checkout:

```sh
cargo install --path crates/rune-cli
```

## Commands

- `rune new <name>` — scaffolds a working Rune app with a pinned upstream `rune` revision (resolving `dev` from upstream rather than pinning unpushed local or fork-only commits), matching `[patch.crates-io]` entries, `[features] hot = ["rune/hot"]`, `[profile.rune-hot]`, `rune.toml`, a live-patchable `src/view.rs`, a headless spring test, and best-effort `Cargo.lock` generation (skip with `--no-lockfile`). Pass `--path <rune-dir>` to target a local Rune checkout, or `--rev <sha>` / `--git <url>` to customize the pin.
- `rune dev` — runs your app in development mode:
  - On macOS and Linux with Dioxus CLI `0.7.10` (`dx`) installed and `[features] hot` present, runs guarded live function-body hot patching (with the AST contract guard embedded directly in `rune`, so no external guard binary or Python/Bash script is needed) and automatically rebuilds and relaunches on structural/state edits. `dx`'s interactive TUI (build progress list and keyboard shortcuts) is enabled automatically when attached to a TTY and can be overridden with `--interactive[=<bool>]`, `--no-interactive`, or `[dev] interactive`.
  - When `dx` `0.7.10` is not installed — or by default on Windows, where stock upstream `dx` `0.7.10` has known patching bugs — automatically falls back to a native watch-and-restart `cargo run` loop. Pass `--mode hot` to require `dx` hot patching or `--mode restart` to always use watch-and-restart. Set `RUNE_DX=/path/to/dx` (or `RUNE_DX_UNPINNED=1`) to use a patched or newer Dioxus CLI build without hitting the exact `0.7.10` version pin. Hot-patch builds default `CARGO_TARGET_DIR` to the workspace's own `target/` directory (overridable via `--target-dir` or `RUNE_DEV_TARGET_DIR`).
- `rune check` — verifies Rune git URL, revision, `[patch.crates-io]` list, and `Cargo.lock` alignment (plus optional `--wasm-bindgen-cli`), then runs `cargo check` (or `--pins-only`).
- `rune doctor` — inspects `rustc`, `cargo`, platform prerequisites (Windows GNU `dlltool`, Linux runtime `libxkbcommon.so.0`/`libwayland-client.so.0` via `dlopen`), `dx` `0.7.10` status, and the current project's config and pins.

## Project configuration

Defaults can be placed in `rune.toml`:

```toml
[dev]
patch = ["src/view.rs", "src/ui/**/*.rs"]
features = []
bin = "my-app"
```

Or in `Cargo.toml` under `[package.metadata.rune.dev]`. Precedence is: built-in defaults < `Cargo.toml` metadata < `rune.toml` < CLI flags.
