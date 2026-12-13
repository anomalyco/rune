//! Argument parser and help text for the `rune` CLI.

mod capture;
mod commands;
mod flags;
mod help;

use std::fmt;
use std::path::PathBuf;

use crate::CliError;

use capture::parse_capture;
use commands::{parse_check, parse_dev, parse_doctor, parse_new, parse_pins, parse_replay};
pub(crate) use flags::{parse_bool_flag, split_flag, value_or_next};
pub use crate::external::ExternalArgs;
pub use help::{
    help_text, is_builtin_topic, render_help, render_help_with_dirs, render_list,
    render_list_with_dirs,
};

#[cold]
#[inline(never)]
pub(crate) fn usage_fmt(args: fmt::Arguments<'_>) -> CliError {
    CliError::usage(fmt::format(args))
}

#[cold]
#[inline(never)]
pub(crate) fn error_fmt(args: fmt::Arguments<'_>) -> CliError {
    CliError::new(fmt::format(args))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DevMode {
    Auto,
    Hot,
    Restart,
}

impl DevMode {
    pub fn parse(value: &str) -> Result<Self, CliError> {
        match value {
            "auto" => Ok(Self::Auto),
            "hot" => Ok(Self::Hot),
            "restart" => Ok(Self::Restart),
            other => Err(usage_fmt(format_args!(
                "invalid --mode '{other}'; expected one of: auto, hot, restart"
            ))),
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Auto => "auto",
            Self::Hot => "hot",
            Self::Restart => "restart",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewArgs {
    pub target: PathBuf,
    pub name: Option<String>,
    pub rev: Option<String>,
    pub git: Option<String>,
    pub rune_path: Option<PathBuf>,
    pub android: bool,
    pub force: bool,
    pub no_git: bool,
    pub no_lockfile: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DevArgs {
    pub manifest_path: Option<PathBuf>,
    pub package: Option<String>,
    pub bin: Option<String>,
    pub features: Vec<String>,
    pub patch: Vec<String>,
    pub port: Option<u16>,
    pub mode: Option<DevMode>,
    pub interactive: Option<bool>,
    pub jobs: Option<usize>,
    pub target_dir: Option<PathBuf>,
    pub app_args: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CheckArgs {
    pub manifest_path: Option<PathBuf>,
    pub lock_path: Option<PathBuf>,
    pub rune_manifest: Option<PathBuf>,
    pub wasm_bindgen_cli: Option<String>,
    pub pins_only: bool,
    pub cargo_args: Vec<String>,
}

/// Options for `rune pins sync`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SyncArgs {
    pub manifest_path: Option<PathBuf>,
    pub rev: Option<String>,
    pub rune_manifest: Option<PathBuf>,
    pub from_peer: Option<PathBuf>,
    pub peer_rev: Option<String>,
    pub dry_run: bool,
    pub no_lock: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DoctorArgs {
    pub manifest_path: Option<PathBuf>,
    pub rune_manifest: Option<PathBuf>,
}

pub use crate::android::{AndroidBuildArgs, AndroidCommand, AndroidRunArgs};
pub use crate::preview::PreviewArgs;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CaptureInspectArgs {
    pub path: PathBuf,
    pub json: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CaptureDiffArgs {
    pub base: PathBuf,
    pub other: PathBuf,
    pub json: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CaptureSaveArgs {
    pub socket: PathBuf,
    pub out: PathBuf,
    pub window: Option<String>,
    pub max_bytes: Option<usize>,
    pub build_id: Option<String>,
    pub json: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CaptureViewArgs {
    pub path: PathBuf,
    pub viewer_bin: Option<PathBuf>,
    pub manifest_path: Option<PathBuf>,
    pub dry_run: bool,
    pub json: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CaptureCommand {
    Inspect(CaptureInspectArgs),
    Diff(CaptureDiffArgs),
    Save(CaptureSaveArgs),
    View(CaptureViewArgs),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReplayArgs {
    pub plan: PathBuf,
    pub actual_revisions: Option<PathBuf>,
    pub validate_only: bool,
    pub json: bool,
}

pub use crate::inspect::{
    InspectActionArgs, InspectActionTarget, InspectCallArgs, InspectCaptureSaveArgs,
    InspectClockArgs, InspectCommand, InspectHelloArgs, InspectInputArgs, InspectJsonSource,
    InspectMcpArgs, InspectSnapArgs, InspectTreeArgs, InspectTreeDiffArgs, InspectWaitArgs,
    InspectWindowsArgs,
};

#[derive(Debug, Clone, PartialEq)]
pub enum Command {
    New(NewArgs),
    Dev(DevArgs),
    Check(CheckArgs),
    PinsSync(SyncArgs),
    Doctor(DoctorArgs),
    Preview(PreviewArgs),
    Capture(CaptureCommand),
    Replay(ReplayArgs),
    Inspect(InspectCommand),
    Android(AndroidCommand),
    Help(Option<String>),
    Version,
    List,
    External(ExternalArgs),
}

/// Parses command-line arguments (including `argv[0]`).
/// When invoked as a Cargo subcommand (`cargo rune ...`), strips the leading `"rune"` token.
pub fn parse(argv: &[String]) -> Result<Command, CliError> {
    parse_impl(argv, None)
}

/// Parses command-line arguments using explicit external-command search directories.
pub fn parse_with_dirs(argv: &[String], dirs: &[PathBuf]) -> Result<Command, CliError> {
    parse_impl(argv, Some(dirs))
}

fn parse_impl(argv: &[String], explicit_dirs: Option<&[PathBuf]>) -> Result<Command, CliError> {
    let mut slice = argv.get(1..).unwrap_or(&[]);
    if let Some(exe) = argv.first() {
        let stem = std::path::Path::new(exe)
            .file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or("");
        if stem == "cargo-rune" && slice.first().is_some_and(|a| a == "rune") {
            slice = &slice[1..];
        }
    }

    let Some(first) = slice.first().map(String::as_str) else {
        return Ok(Command::Help(None));
    };

    match first {
        "-h" | "--help" => Ok(Command::Help(None)),
        "help" => Ok(Command::Help(slice.get(1).cloned())),
        "-V" | "--version" | "version" => Ok(Command::Version),
        "--list" => match slice.get(1).map(String::as_str) {
            None => Ok(Command::List),
            Some("-h" | "--help") => Ok(Command::Help(None)),
            Some(extra) => Err(usage_fmt(format_args!(
                "unexpected argument for `rune --list`: {extra}"
            ))),
        },
        "new" => parse_new(&slice[1..]),
        "dev" => parse_dev(&slice[1..]),
        "check" => parse_check(&slice[1..]),
        "pins" => parse_pins(&slice[1..]),
        "doctor" => parse_doctor(&slice[1..]),
        "preview" => crate::preview::parse_preview(&slice[1..]),
        "capture" => parse_capture(&slice[1..]),
        "replay" => parse_replay(&slice[1..]),
        "inspect" => crate::inspect::parse_inspect(&slice[1..]),
        "android" => crate::android::parse_android(&slice[1..]),
        other => {
            if crate::external::is_valid_external_name(other) {
                let program = match explicit_dirs {
                    Some(dirs) => crate::external::find_in_dirs(other, dirs),
                    None => {
                        let dirs = crate::external::search_dirs();
                        crate::external::find_in_dirs(other, &dirs)
                    }
                };
                if let Some(program) = program {
                    return Ok(Command::External(ExternalArgs {
                        name: other.to_string(),
                        program,
                        args: slice[1..].to_vec(),
                    }));
                }
            }
            Err(usage_fmt(format_args!(
                "unknown command '{other}'. Run `rune --help` to see available commands."
            )))
        }
    }
}
