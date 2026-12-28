//! Cross-platform CLI for creating, checking, and running Rune apps with guarded hot reload.
//!
//! Workspace lints enforce `deny(unsafe_code)` across the crate; only the leaf process-group
//! signal helpers in `dev::proc` and the Linux `dlopen` probe in `doctor` opt in locally.

pub mod a11y_check;
#[cfg(test)]
mod a11y_check_tests;
pub mod android;
pub mod args;
pub mod bundle;
pub mod capture;
#[cfg(test)]
mod capture_tests;
pub mod config;
pub mod dev;
pub mod doctor;
pub mod dx;
pub mod external;
#[cfg(test)]
mod external_tests;
pub(crate) mod fs_safe;
#[cfg(test)]
mod fs_safe_tests;
pub mod git_rev;
pub mod glob;
pub mod guard;
pub mod inspect;
pub mod inspect_mcp;
pub(crate) mod json;
pub mod new;
pub mod pins;
pub mod pins_sync;
pub mod preview;
pub mod replay;
pub mod split;
pub mod strip_panics;
pub mod watch;

use std::ffi::OsString;
use std::fmt;

/// Default Rune git repository URL used when scaffolding new apps.
pub const DEFAULT_REPO_URL: &str = "https://github.com/anomalyco/rune";

/// Git commit `rune-cli` itself was compiled from (empty if built outside a git checkout).
pub const BUILD_REV: &str = env!("RUNE_BUILD_REV");

/// Verified upstream `anomalyco/rune` revision captured at compile time (empty if built from an
/// unverified fork, Cargo git checkout, or outside git; `rune new` falls back to `git ls-remote`).
pub const DEFAULT_REV: &str = env!("RUNE_DEFAULT_REV");

/// Required Dioxus CLI version for live function-body hot patching.
pub const REQUIRED_DX_VERSION: &str = "0.7.10";

const DEFAULT_PATCHES_CSV: &str = env!("RUNE_DEFAULT_PATCHES");

/// Returns the `[patch.crates-io]` crate names required by Rune at the revision this CLI was built from.
pub fn default_patches() -> Vec<String> {
    DEFAULT_PATCHES_CSV
        .split(',')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string)
        .collect()
}

/// The cargo binary to run: `$CARGO` when set (as under `cargo run` and `cargo test`), else
/// `cargo` from `PATH`.
pub fn cargo_program() -> std::ffi::OsString {
    std::env::var_os("CARGO").unwrap_or_else(|| std::ffi::OsString::from("cargo"))
}

/// Structured CLI error carrying a user-facing message and process exit code.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CliError {
    pub message: String,
    pub exit_code: i32,
}

impl CliError {
    pub fn new(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
            exit_code: 1,
        }
    }

    pub fn usage(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
            exit_code: 2,
        }
    }

    pub fn with_code(message: impl Into<String>, exit_code: i32) -> Self {
        Self {
            message: message.into(),
            exit_code,
        }
    }
}

impl fmt::Display for CliError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for CliError {}

/// Returns the non-zero process exit code to emit for `err`, preserving full `i32` codes.
pub fn exit_code_for_error(err: &CliError) -> i32 {
    if err.exit_code == 0 { 1 } else { err.exit_code }
}

/// Parses `argv` (including `argv[0]`) and executes the requested subcommand.
pub fn run(argv: &[String]) -> Result<(), CliError> {
    let os: Vec<OsString> = argv.iter().map(OsString::from).collect();
    run_os(&os)
}

/// Parses OS-native `argv` (including `argv[0]`) and executes the requested subcommand.
pub fn run_os(argv: &[OsString]) -> Result<(), CliError> {
    let (cmd, appimage, msix) = args::parse_os_with_extras(argv)?;
    run_command(cmd, &appimage, &msix)
}

fn run_command(
    command: args::Command,
    appimage: &bundle::AppImageArgs,
    msix: &bundle::MsixArgs,
) -> Result<(), CliError> {
    match command {
        args::Command::Help(topic) => match topic.as_deref() {
            None => {
                print!("{}", args::render_help(None));
                Ok(())
            }
            Some(name) if args::is_builtin_topic(name) => {
                print!("{}", args::help_text(Some(name)));
                Ok(())
            }
            Some(name) => {
                if external::is_valid_external_name(name) {
                    let dirs = external::search_dirs();
                    if let Some(program) = external::find_in_dirs(name, &dirs) {
                        return external::run(&external::ExternalArgs {
                            name: name.to_string(),
                            program,
                            args: vec![OsString::from("--help")],
                        });
                    }
                }
                print!("{}", args::help_text(None));
                Ok(())
            }
        },
        args::Command::List => {
            print!("{}", args::render_list());
            Ok(())
        }
        args::Command::Version => {
            let shown = if BUILD_REV.is_empty() {
                DEFAULT_REV
            } else {
                BUILD_REV
            };
            if shown.is_empty() {
                println!("rune {}", env!("CARGO_PKG_VERSION"));
            } else {
                let short = &shown[..shown.len().min(12)];
                println!("rune {} ({short})", env!("CARGO_PKG_VERSION"));
            }
            Ok(())
        }
        args::Command::New(opts) => new::run(&opts),
        args::Command::Dev(opts) => dev::run(&opts),
        args::Command::Check(opts) => pins::run_check(&opts),
        args::Command::PinsSync(opts) => pins_sync::run(&opts),
        args::Command::Doctor(opts) => doctor::run(&opts),
        args::Command::Preview(opts) => preview::run(&opts),
        args::Command::Capture(cmd) => capture::run(&cmd),
        args::Command::Replay(opts) => replay::run(&opts),
        args::Command::Inspect(cmd) => inspect::run(&cmd),
        args::Command::Android(cmd) => android::run(&cmd),
        args::Command::Bundle(opts) => bundle::run_with_extras(&opts, appimage, msix),
        args::Command::Split(opts) => split::run(&opts),
        args::Command::StripPanics(opts) => strip_panics::run(&opts),
        args::Command::External(opts) => external::run(&opts),
    }
}
