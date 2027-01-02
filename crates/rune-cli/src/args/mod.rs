//! Argument parser and help text for the `rune` CLI.

mod capture;
mod commands;
mod flags;
mod help;
#[cfg(test)]
mod tests;

use std::ffi::{OsStr, OsString};
use std::fmt;
use std::path::PathBuf;

use crate::CliError;

use capture::parse_capture;
use commands::{parse_check, parse_dev, parse_doctor, parse_new, parse_pins, parse_replay, parse_split, parse_strip_panics};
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
    Cdylib,
    Hot,
    Restart,
}

impl DevMode {
    pub fn parse(value: &str) -> Result<Self, CliError> {
        match value {
            "auto" => Ok(Self::Auto),
            "cdylib" => Ok(Self::Cdylib),
            "hot" => Ok(Self::Hot),
            "restart" => Ok(Self::Restart),
            other => Err(usage_fmt(format_args!(
                "invalid --mode '{other}'; expected one of: auto, cdylib, hot, restart"
            ))),
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Auto => "auto",
            Self::Cdylib => "cdylib",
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
    pub a11y: bool,
    pub base: Option<String>,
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
pub use crate::bundle::BundleArgs;
pub use crate::preview::PreviewArgs;
pub use crate::split::{SplitArgs, SplitMode};
pub use crate::strip_panics::{StripPanicsArgs, StripPanicsOptions};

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
    InspectA11yAuditArgs, InspectActionArgs, InspectActionTarget, InspectCallArgs,
    InspectCaptureSaveArgs, InspectClockArgs, InspectCommand, InspectHelloArgs, InspectInputArgs,
    InspectJsonSource, InspectMcpArgs, InspectSnapArgs, InspectTreeArgs, InspectTreeDiffArgs,
    InspectWaitArgs, InspectWindowsArgs,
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
    Bundle(BundleArgs),
    Split(SplitArgs),
    StripPanics(StripPanicsArgs),
    Help(Option<String>),
    Version,
    List,
    External(ExternalArgs),
}

/// Parses command-line arguments (including `argv[0]`).
/// When invoked as a Cargo subcommand (`cargo rune ...`), strips the leading `"rune"` token.
pub fn parse(argv: &[String]) -> Result<Command, CliError> {
    let os: Vec<OsString> = argv.iter().map(OsString::from).collect();
    parse_os_impl(&os, None)
}

/// Parses command-line arguments using explicit external-command search directories.
pub fn parse_with_dirs(argv: &[String], dirs: &[PathBuf]) -> Result<Command, CliError> {
    let os: Vec<OsString> = argv.iter().map(OsString::from).collect();
    parse_os_impl(&os, Some(dirs))
}

/// Parses OS-native command-line arguments (including `argv[0]`), preserving non-UTF-8
/// arguments verbatim when dispatching external `rune-<name>` subcommands.
pub fn parse_os(argv: &[OsString]) -> Result<Command, CliError> {
    parse_os_impl(argv, None)
}

/// Parses OS-native command-line arguments using explicit external-command search directories.
pub fn parse_os_with_dirs(argv: &[OsString], dirs: &[PathBuf]) -> Result<Command, CliError> {
    parse_os_impl(argv, Some(dirs))
}

#[cfg(test)]
pub(crate) fn parse_os_with_appimage(
    argv: &[OsString],
) -> Result<(Command, crate::bundle::AppImageArgs), CliError> {
    parse_os_impl_with_extras(argv, None).map(|(cmd, appimage, _)| (cmd, appimage))
}

pub(crate) fn parse_os_with_extras(
    argv: &[OsString],
) -> Result<
    (
        Command,
        crate::bundle::AppImageArgs,
        crate::bundle::MsixArgs,
    ),
    CliError,
> {
    parse_os_impl_with_extras(argv, None)
}

fn os_args_to_utf8(cmd: &str, args: &[OsString]) -> Result<Vec<String>, CliError> {
    let mut out = Vec::with_capacity(args.len());
    for arg in args {
        let Some(s) = arg.to_str() else {
            return Err(usage_fmt(format_args!(
                "non-UTF-8 argument for `rune {cmd}`: {}",
                arg.to_string_lossy()
            )));
        };
        out.push(s.to_string());
    }
    Ok(out)
}

fn parse_os_impl(
    argv: &[OsString],
    explicit_dirs: Option<&[PathBuf]>,
) -> Result<Command, CliError> {
    parse_os_impl_with_extras(argv, explicit_dirs).map(|(cmd, _, _)| cmd)
}

fn parse_os_impl_with_extras(
    argv: &[OsString],
    explicit_dirs: Option<&[PathBuf]>,
) -> Result<
    (
        Command,
        crate::bundle::AppImageArgs,
        crate::bundle::MsixArgs,
    ),
    CliError,
> {
    let mut slice = argv.get(1..).unwrap_or(&[]);
    if let Some(exe) = argv.first() {
        let stem = std::path::Path::new(exe).file_stem();
        if stem == Some(OsStr::new("cargo-rune"))
            && slice.first().is_some_and(|a| a.as_os_str() == OsStr::new("rune"))
        {
            slice = &slice[1..];
        }
    }

    let Some(first_os) = slice.first() else {
        return Ok((
            Command::Help(None),
            crate::bundle::AppImageArgs::default(),
            crate::bundle::MsixArgs::default(),
        ));
    };
    let Some(first) = first_os.to_str() else {
        return Err(usage_fmt(format_args!(
            "unknown command '{}'. Run `rune --help` to see available commands.",
            first_os.to_string_lossy()
        )));
    };

    let cmd = match first {
        "-h" | "--help" => Ok(Command::Help(None)),
        "help" => Ok(Command::Help(
            slice.get(1).and_then(|s| s.to_str()).map(ToString::to_string),
        )),
        "-V" | "--version" | "version" => Ok(Command::Version),
        "--list" => match slice.get(1) {
            None => Ok(Command::List),
            Some(arg)
                if arg.as_os_str() == OsStr::new("-h")
                    || arg.as_os_str() == OsStr::new("--help") =>
            {
                Ok(Command::Help(None))
            }
            Some(extra) => Err(usage_fmt(format_args!(
                "unexpected argument for `rune --list`: {}",
                extra.to_string_lossy()
            ))),
        },
        "new" => parse_new(&os_args_to_utf8("new", &slice[1..])?),
        "dev" => parse_dev(&os_args_to_utf8("dev", &slice[1..])?),
        "check" => parse_check(&os_args_to_utf8("check", &slice[1..])?),
        "pins" => parse_pins(&os_args_to_utf8("pins", &slice[1..])?),
        "doctor" => parse_doctor(&os_args_to_utf8("doctor", &slice[1..])?),
        "preview" => crate::preview::parse_preview(&os_args_to_utf8("preview", &slice[1..])?),
        "capture" => parse_capture(&os_args_to_utf8("capture", &slice[1..])?),
        "replay" => parse_replay(&os_args_to_utf8("replay", &slice[1..])?),
        "inspect" => crate::inspect::parse_inspect(&os_args_to_utf8("inspect", &slice[1..])?),
        "android" => crate::android::parse_android(&os_args_to_utf8("android", &slice[1..])?),
        "bundle" => {
            return crate::bundle::parse_bundle_with_extras(&os_args_to_utf8(
                "bundle",
                &slice[1..],
            )?);
        }
        "split" => parse_split(&os_args_to_utf8("split", &slice[1..])?),
        "strip-panics" => parse_strip_panics(&os_args_to_utf8("strip-panics", &slice[1..])?),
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
                    return Ok((
                        Command::External(ExternalArgs {
                            name: other.to_string(),
                            program,
                            args: slice[1..].to_vec(),
                        }),
                        crate::bundle::AppImageArgs::default(),
                        crate::bundle::MsixArgs::default(),
                    ));
                }
            }
            Err(usage_fmt(format_args!(
                "unknown command '{other}'. Run `rune --help` to see available commands."
            )))
        }
    }?;
    Ok((
        cmd,
        crate::bundle::AppImageArgs::default(),
        crate::bundle::MsixArgs::default(),
    ))
}
