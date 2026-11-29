//! Shared suite dispatcher for consolidated `harness = false` integration test binaries.
//!
//! Each matched suite runs in its own isolated child process (`RUNE_HARNESS_SUITE=<name>`) so
//! OS-global state (`NSApplication`, `EventLoop`, swizzled selectors, `std::process::exit`) never
//! leaks between suites. Supports libtest-compatible CLI flags (`--list`, `--exact`, `--skip`,
//! `--ignored`, positional substring filters) as well as `RUNE_HARNESS_SUITE=<name>` directly.
#![allow(dead_code)]

use std::process::Command;

pub const SUITE_ENV: &str = "RUNE_HARNESS_SUITE";

pub struct Suite {
    pub name: &'static str,
    /// When true, the suite opens windows or requires a live desktop session and skips without
    /// spawning a child process unless `RUNE_GUI_TESTS` is set.
    pub gui_only: bool,
    /// Printed when `gui_only` is true and `RUNE_GUI_TESTS` is unset.
    pub skip_message: &'static str,
    pub run: fn(),
}

#[derive(Default)]
struct Cli {
    list: bool,
    exact: bool,
    ignored_only: bool,
    include_ignored: bool,
    filters: Vec<String>,
    skips: Vec<String>,
}

fn parse_cli<I: IntoIterator<Item = String>>(args: I) -> Cli {
    let mut cli = Cli::default();
    let mut iter = args.into_iter();
    let mut positional_only = false;
    while let Some(arg) = iter.next() {
        if positional_only {
            cli.filters.push(arg);
            continue;
        }
        match arg.as_str() {
            "--" => positional_only = true,
            "--list" => cli.list = true,
            "--exact" => cli.exact = true,
            "--ignored" => cli.ignored_only = true,
            "--include-ignored" => cli.include_ignored = true,
            "--skip" => {
                if let Some(pat) = iter.next() {
                    cli.skips.push(pat);
                }
            }
            "--color" | "--format" | "--test-threads" | "--logfile" | "--report-time" | "--shuffle-seed" | "-Z" => {
                let _ = iter.next();
            }
            "--nocapture" | "--show-output" | "-q" | "--quiet" | "--ensure-time" | "--shuffle" | "--test"
            | "--bench" | "--force-run-in-process" | "--exclude-should-panic" => {}
            other => {
                if let Some(pat) = other.strip_prefix("--skip=") {
                    cli.skips.push(pat.to_owned());
                } else if !other.starts_with('-') {
                    cli.filters.push(arg);
                }
            }
        }
    }
    cli
}

fn matches_pattern(name: &str, pat: &str, exact: bool) -> bool {
    if exact { name == pat } else { name.contains(pat) }
}

pub fn dispatch(harness_name: &str, suites: &[Suite]) {
    if let Some(requested) = rune::env::var(SUITE_ENV).filter(|s| !s.is_empty()) {
        if let Some(suite) = suites.iter().find(|s| s.name == requested) {
            (suite.run)();
            return;
        }
        let available: Vec<&str> = suites.iter().map(|s| s.name).collect();
        panic!("{harness_name}: unknown {SUITE_ENV}={requested:?} (available: {available:?})");
    }

    let cli = parse_cli(std::env::args().skip(1));
    let selected: Vec<&Suite> = if cli.ignored_only && !cli.include_ignored {
        Vec::new()
    } else {
        suites
            .iter()
            .filter(|s| {
                (cli.filters.is_empty() || cli.filters.iter().any(|f| matches_pattern(s.name, f, cli.exact)))
                    && !cli.skips.iter().any(|sk| matches_pattern(s.name, sk, cli.exact))
            })
            .collect()
    };

    if cli.list {
        for suite in &selected {
            println!("{}: test", suite.name);
        }
        return;
    }

    let gui_enabled = std::env::var_os("RUNE_GUI_TESTS").is_some();
    let exe = std::env::current_exe().expect("current test executable");
    let mut failed = Vec::new();

    for suite in selected {
        if suite.gui_only && !gui_enabled {
            if !suite.skip_message.is_empty() {
                println!("{}", suite.skip_message);
            }
            continue;
        }
        let status = Command::new(&exe)
            .env(SUITE_ENV, suite.name)
            .status()
            .unwrap_or_else(|e| panic!("{harness_name}: failed to spawn suite {}: {e}", suite.name));
        if !status.success() {
            failed.push((suite.name, status));
        }
    }

    if !failed.is_empty() {
        eprintln!("{harness_name}: {} suite(s) failed:", failed.len());
        for (name, status) in &failed {
            eprintln!("  - {name}: {status}");
        }
        std::process::exit(1);
    }
}
