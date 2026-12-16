//! Minimal libtest-compatible CLI filter/list helper for single-test `harness = false` binaries.
//!
//! Lets `cargo nextest` and `cargo test` enumerate (`--list --format terse`, `--ignored`,
//! `--include-ignored`) and filter (`--exact`, `--skip`, positional patterns) tests without
//! initializing native media backends, COM, or child shards.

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
            "--color" | "--format" | "--test-threads" | "--logfile" | "--shuffle-seed" | "-Z" => {
                let _ = iter.next();
            }
            "--nocapture"
            | "--show-output"
            | "-q"
            | "--quiet"
            | "--report-time"
            | "--ensure-time"
            | "--shuffle"
            | "--test"
            | "--bench"
            | "--force-run-in-process"
            | "--exclude-should-panic" => {}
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

/// Handles libtest-compatible listing and filtering for a single `harness = false` test binary.
///
/// Returns `true` when the caller should run its test body, or `false` after printing (for
/// `--list` on a matching supported target) or skipping cleanly.
pub fn should_run_test(test_name: &str, supported: bool) -> bool {
    let cli = parse_cli(std::env::args().skip(1));
    let selected = supported
        && (!cli.ignored_only || cli.include_ignored)
        && (cli.filters.is_empty()
            || cli
                .filters
                .iter()
                .any(|f| matches_pattern(test_name, f, cli.exact)))
        && !cli
            .skips
            .iter()
            .any(|sk| matches_pattern(test_name, sk, cli.exact));

    if cli.list {
        if selected {
            println!("{test_name}: test");
        }
        return false;
    }

    selected
}
