//! Help text for every `rune` command.

use std::fmt::Write as _;
use std::path::PathBuf;

use crate::external;

const BUILTIN_SUMMARIES: &[(&str, &str)] = &[
    (
        "new",
        "Create a new Rune application with pinned dependencies and hot reload wired in",
    ),
    (
        "dev",
        "Run the app with guarded hot patching (or automatic watch-and-restart fallback)",
    ),
    (
        "check",
        "Verify Rune git/[patch.crates-io] pins and run `cargo check`",
    ),
    (
        "pins",
        "Sync Rune git revs, [patch.crates-io], and .rune-pin.json, or check pins only",
    ),
    (
        "doctor",
        "Check Rust toolchain, `dx` 0.7.10 status, platform libraries, and project config",
    ),
    (
        "preview",
        "Build or verify an offline static-first story preview bundle",
    ),
    (
        "capture",
        "Inspect, diff, or save privacy-safe observed .runecap diagnostic bundles",
    ),
    (
        "replay",
        "Validate a declared fixture replay plan and pinpoint semantic divergence",
    ),
    (
        "inspect",
        "Query, control, capture, or bridge MCP over a live --inspect-socket",
    ),
    (
        "android",
        "Build, sign, install, and launch Android APKs (Windows, macOS, Linux)",
    ),
    (
        "bundle",
        "Build signed, installable desktop app packages (macOS, Windows, Linux)",
    ),
    (
        "split",
        "Split a WebAssembly module into main, shared, and content-hashed feature chunks",
    ),
    (
        "strip-panics",
        "Strip panic-formatting code and embedded .rs source paths from a WebAssembly module",
    ),
    ("help", "Show help for a command"),
    ("version", "Show version and pinned Rune revision"),
];

/// Returns `true` if `topic` names a built-in `rune` command.
pub fn is_builtin_topic(topic: &str) -> bool {
    matches!(
        topic,
        "new"
            | "dev"
            | "check"
            | "pins"
            | "doctor"
            | "preview"
            | "capture"
            | "replay"
            | "inspect"
            | "android"
            | "bundle"
            | "split"
            | "strip-panics"
            | "help"
            | "version"
    )
}

/// Renders help for `topic`, appending discovered external commands to the root help text.
pub fn render_help(topic: Option<&str>) -> String {
    if let Some(topic) = topic {
        return help_text(Some(topic)).to_string();
    }
    let dirs = external::search_dirs();
    render_help_with_dirs(None, &dirs)
}

/// Renders help for `topic` using explicit external-command search directories.
pub fn render_help_with_dirs(topic: Option<&str>, dirs: &[PathBuf]) -> String {
    let mut out = help_text(topic).to_string();
    if topic.is_some() {
        return out;
    }
    let externals = external::list_in_dirs(dirs);
    if externals.is_empty() {
        return out;
    }
    let width = externals
        .iter()
        .map(|cmd| cmd.name.len())
        .max()
        .unwrap_or(0)
        .max(11);
    out.push_str("\nExternal commands:\n");
    for cmd in externals {
        writeln!(
            out,
            "  {:<width$}  (external: {})",
            cmd.name,
            cmd.program.display()
        )
        .ok();
    }
    out
}

/// Renders `rune --list` output for built-in and installed external commands.
pub fn render_list() -> String {
    let dirs = external::search_dirs();
    render_list_with_dirs(&dirs)
}

/// Renders `rune --list` output using explicit external-command search directories.
pub fn render_list_with_dirs(dirs: &[PathBuf]) -> String {
    let externals = external::list_in_dirs(dirs);
    let width = BUILTIN_SUMMARIES
        .iter()
        .map(|(name, _)| name.len())
        .chain(externals.iter().map(|cmd| cmd.name.len()))
        .max()
        .unwrap_or(7);
    let mut out = String::from("Installed commands:\n");
    for (name, summary) in BUILTIN_SUMMARIES {
        writeln!(out, "  {name:<width$}  {summary}").ok();
    }
    for cmd in externals {
        writeln!(
            out,
            "  {:<width$}  (external: {})",
            cmd.name,
            cmd.program.display()
        )
        .ok();
    }
    out
}

pub fn help_text(topic: Option<&str>) -> &'static str {
    match topic {
        Some("new") => "Create a new Rune application project.

Usage:
  rune new <path> [options]

Options:
  --name <pkg>        Override Cargo package name (defaults to directory name)
  --rev <rev>         Pin a specific Rune git revision (defaults to upstream `dev`)
  --git <url>         Use a custom Rune git URL or mirror
  --path <rune-dir>   Depend on a local Rune checkout instead of git
  --android           Also scaffold Android entry point (`src/lib.rs`, `AndroidManifest.xml`, cdylib)
  --force             Write into a non-empty target directory
  --no-git            Do not run `git init` in the new project
  --no-lockfile       Do not run `cargo generate-lockfile` after creating the project
  -h, --help          Show this help message
",
        Some("dev") => "Run a Rune application with guarded live hot reload (or watch-and-restart fallback).

Usage:
  rune dev [options] [-- <app-args>...]

Options:
  --manifest-path <Cargo.toml>  Path to the app's Cargo.toml (auto-detected by default)
  -p, --package <name>          Cargo package name
  --bin <name>                  Binary target name
  -F, --features <a,b>          Extra Cargo features (repeatable or comma-separated)
  --patch <glob>                Relative source globs eligible for live fn-body patching (repeatable)
  --port <port>                 Devserver port for dx hot patching (default: 18745)
  --mode <auto|cdylib|hot|restart>  Dev loop mode (default: auto)
  --cdylib                      Opt into native cdylib hot reload (alias for --mode cdylib; also via [package.metadata.rune] hot = \"cdylib\")
  --interactive[=<bool>]        Enable or disable dx interactive TUI (default: auto on TTY)
  --no-interactive              Disable dx interactive TUI (alias for --interactive=false)
  -j, --jobs <n>                Cargo build jobs (default: RUNE_DEV_JOBS / CARGO_BUILD_JOBS / CPU count)
  --target-dir <dir>            Override Cargo target directory (default: <workspace>/target)
  -h, --help                    Show this help message

Environment:
  RUNE_DX                       Explicit path to a custom/patched `dx` binary (relaxes exact 0.7.10 pin)
  RUNE_DX_UNPINNED=1            Accept any Dioxus CLI version on PATH (still skips Deno `dx`)
  RUNE_DEV_TARGET_DIR           Default override for --target-dir

Configuration:
  Defaults can be stored in `rune.toml` under `[dev]` or in `Cargo.toml` under
  `[package.metadata.rune.dev]` (keys: patch, features, bin, package, port, mode, interactive).
",
        Some("check") => "Verify Rune git/patch pins and run `cargo check`.

Usage:
  rune check [options] [-- <cargo-args>...]

Options:
  --manifest-path <Cargo.toml>  Path to Cargo.toml (auto-detected by default)
  --lock <Cargo.lock>           Path to Cargo.lock (defaults to workspace Cargo.lock)
  --rune-manifest <Cargo.toml>  Rune root Cargo.toml to read required [patch.crates-io] from
  --wasm-bindgen-cli <version>  Verify Cargo.lock's wasm-bindgen matches this CLI version
  --pins-only                   Validate Rune pins only; skip `cargo check`
  --a11y                        Check Rust view sources for accessibility issues without building
  --base <rev>                  With --a11y, report only issues added or changed since <rev>
  -h, --help                    Show this help message
",
        Some("preview") => crate::preview::PREVIEW_HELP,
        Some("capture") => "Inspect, diff, or save privacy-safe observed diagnostic .runecap bundles.

Usage:
  rune capture inspect <file.runecap> [--json]
  rune capture diff <base.runecap> <other.runecap> [--json]
  rune capture save --socket <path> --out <file.runecap> [options]
  rune capture view <file.runecap> [--viewer-bin <path>] [--manifest-path <Cargo.toml>] [--dry-run] [--json]

Options (save):
  --socket <path>     Unix socket path or Windows named pipe (\\\\.\\pipe\\<name>)
  --out <file>        Output .runecap file path
  --window <key>      Target window key (defaults to primary window)
  --max-bytes <n>     Byte budget (oldest observations truncated explicitly if exceeded)
  --build-id <id>     Optional non-sensitive build identifier
  --json              Emit machine-readable JSON output
",
        Some("replay") => "Validate a declared fixture replay plan and compare per-step semantic revisions.

Usage:
  rune replay <plan.json> [--actual-revisions <revisions.json>] [--validate-only] [--json]

Notes:
  Deterministic replay requires every external effect (clock_dt_s, seed, network_responses,
  ipc_responses, assets) to be declared explicitly. Exit codes: 0 matched (or valid with
  --validate-only), 3 missing external effects, 4 diverged, 5 no actual revisions supplied.
",
        Some("inspect") => crate::inspect::INSPECT_HELP,
        Some("android") => crate::android::ANDROID_HELP,
        Some("bundle") => crate::bundle::BUNDLE_HELP,
        Some("split") => crate::split::SPLIT_HELP,
        Some("strip-panics") => crate::strip_panics::STRIP_PANICS_HELP,
        Some("pins") => "Keep a downstream app's Rune pin, [patch.crates-io] entries, and Cargo.lock in step.

Usage:
  rune pins sync [options]
  rune pins check [options]

`rune pins sync` rewrites every workspace member's `anomalyco/rune` git dependency (and Rune git
entries in any `[patch.*]` table) to one 40-character commit and the canonical
https://github.com/anomalyco/rune URL, upserts Rune's required `[patch.crates-io]` entries
(removing stale Rune patches and leaving app-owned patches alone), writes `.rune-pin.json` beside
the workspace `Cargo.toml`, and refreshes `Cargo.lock` with `cargo metadata`. Members come from
`cargo metadata --no-deps`, so glob members, `exclude`, and unlisted path-dependency members all
count. It fails when no member pins anomalyco/rune by git (a mirror or path dependency).

`rune pins check` is an alias for `rune check --pins-only`.

sync options:
  --manifest-path <Cargo.toml>  Any app/workspace member manifest (auto-detected by default)
  --rev <sha>                   Target 40-character anomalyco/rune commit
  --rune-manifest <Cargo.toml>  Local Rune checkout's root Cargo.toml for required patches
                                (read at the target rev) and, without --rev, the target rev
  --from-peer <path>            Peer workspace or Cargo.toml to copy the Rune rev from
  --peer-rev <sha>              Also set that peer repository's own git rev (requires --from-peer)
  --dry-run                     Report changes without writing manifests, pins, or the lockfile
  --no-lock                     Skip refreshing Cargo.lock
  -h, --help                    Show this help message

check options:
  Same as `rune check` (--manifest-path, --lock, --rune-manifest, --wasm-bindgen-cli).

Resolution:
  --rune-manifest without --rev pins that checkout's HEAD, or the newest anomalyco/rune dev
  commit beneath it when HEAD holds unpushed work. With neither, `refs/heads/dev` is resolved
  from anomalyco/rune via `git ls-remote`. Without --rune-manifest, required patches are read
  from the Rune root Cargo.toml at the target rev (a shallow, blob-filtered fetch).
",
        Some("doctor") => "Inspect local toolchain, `dx` hot-reload readiness, and current project configuration.

Usage:
  rune doctor [options]

Options:
  --manifest-path <Cargo.toml>  Path to a Rune app's Cargo.toml
  --rune-manifest <Cargo.toml>  Rune root Cargo.toml to check [patch.crates-io] against
  -h, --help                    Show this help message
",
        _ => "Rune CLI — project scaffolding, pin checks, and cross-platform guarded hot reload.

Usage:
  rune <command> [options]

Commands:
  new <path>   Create a new Rune application with pinned dependencies and hot reload wired in
  dev          Run the app with guarded hot patching (or automatic watch-and-restart fallback)
  check        Verify Rune git/[patch.crates-io] pins and run `cargo check`
  pins         Sync Rune git revs, [patch.crates-io], and .rune-pin.json, or check pins only
  doctor       Check Rust toolchain, `dx` 0.7.10 status, platform libraries, and project config
  preview      Build or verify an offline static-first story preview bundle
  capture      Inspect, diff, or save privacy-safe observed .runecap diagnostic bundles
  replay       Validate a declared fixture replay plan and pinpoint semantic divergence
  inspect      Query, control, capture, or bridge MCP over a live --inspect-socket
  android      Build, sign, install, and launch Android APKs (Windows, macOS, Linux)
  bundle       Build signed, installable desktop app packages (macOS, Windows, Linux)
  split        Split a WebAssembly module into main, shared, and content-hashed feature chunks
  strip-panics Strip panic-formatting code and embedded .rs source paths from a WebAssembly module
  help [cmd]   Show help for a command

Flags:
  --list         List built-in and installed external commands
  -h, --help     Show help
  -V, --version  Show version and pinned Rune revision
",
    }
}
