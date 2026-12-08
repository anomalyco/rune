//! Argument parser and help text for the `rune` CLI.

use std::path::PathBuf;

use crate::CliError;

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
            other => Err(CliError::usage(format!(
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
    Help(Option<String>),
    Version,
}

/// Parses command-line arguments (including `argv[0]`).
/// When invoked as a Cargo subcommand (`cargo rune ...`), strips the leading `"rune"` token.
pub fn parse(argv: &[String]) -> Result<Command, CliError> {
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
        "new" => parse_new(&slice[1..]),
        "dev" => parse_dev(&slice[1..]),
        "check" => parse_check(&slice[1..]),
        "pins" => parse_pins(&slice[1..]),
        "doctor" => parse_doctor(&slice[1..]),
        "preview" => crate::preview::parse_preview(&slice[1..]),
        "capture" => parse_capture(&slice[1..]),
        "replay" => parse_replay(&slice[1..]),
        "inspect" => crate::inspect::parse_inspect(&slice[1..]),
        other => Err(CliError::usage(format!(
            "unknown command '{other}'. Run `rune --help` to see available commands."
        ))),
    }
}

fn next_value<'a>(args: &'a [String], i: &mut usize, flag: &str) -> Result<&'a str, CliError> {
    *i += 1;
    args.get(*i)
        .map(String::as_str)
        .ok_or_else(|| CliError::usage(format!("{flag} requires a value")))
}

pub(crate) fn split_flag(arg: &str) -> (&str, Option<&str>) {
    match arg.split_once('=') {
        Some((k, v)) if k.starts_with("--") => (k, Some(v)),
        _ => (arg, None),
    }
}

pub(crate) fn value_or_next<'a>(
    args: &'a [String],
    i: &mut usize,
    flag: &str,
    inline: Option<&'a str>,
) -> Result<&'a str, CliError> {
    match inline {
        Some(v) => Ok(v),
        None => next_value(args, i, flag),
    }
}

fn parse_new(args: &[String]) -> Result<Command, CliError> {
    let mut target: Option<PathBuf> = None;
    let mut name = None;
    let mut rev = None;
    let mut git = None;
    let mut rune_path = None;
    let mut force = false;
    let mut no_git = false;
    let mut no_lockfile = false;

    let mut i = 0;
    while i < args.len() {
        let raw = args[i].as_str();
        let (flag, inline) = split_flag(raw);
        match flag {
            "-h" | "--help" => return Ok(Command::Help(Some("new".to_string()))),
            "--name" => name = Some(value_or_next(args, &mut i, "--name", inline)?.to_string()),
            "--rev" => rev = Some(value_or_next(args, &mut i, "--rev", inline)?.to_string()),
            "--git" => git = Some(value_or_next(args, &mut i, "--git", inline)?.to_string()),
            "--path" => {
                rune_path = Some(PathBuf::from(value_or_next(
                    args, &mut i, "--path", inline,
                )?))
            }
            "--force" => force = true,
            "--no-git" => no_git = true,
            "--no-lockfile" => no_lockfile = true,
            other if other.starts_with('-') => {
                return Err(CliError::usage(format!(
                    "unknown flag for `rune new`: {other}"
                )));
            }
            positional => {
                if target.is_some() {
                    return Err(CliError::usage(format!(
                        "unexpected extra argument for `rune new`: {positional}"
                    )));
                }
                target = Some(PathBuf::from(positional));
            }
        }
        i += 1;
    }

    if rune_path.is_some() && (rev.is_some() || git.is_some()) {
        return Err(CliError::usage(
            "--path cannot be combined with --rev or --git",
        ));
    }

    let Some(target) = target else {
        return Err(CliError::usage(
            "`rune new` requires a project path or name (for example: `rune new my-app`)",
        ));
    };

    Ok(Command::New(NewArgs {
        target,
        name,
        rev,
        git,
        rune_path,
        force,
        no_git,
        no_lockfile,
    }))
}

pub(crate) fn parse_bool_flag(flag: &str, value: &str) -> Result<bool, CliError> {
    match value {
        "true" => Ok(true),
        "false" => Ok(false),
        other => Err(CliError::usage(format!(
            "invalid {flag} '{other}'; expected true or false"
        ))),
    }
}

fn parse_dev(args: &[String]) -> Result<Command, CliError> {
    let mut opts = DevArgs {
        manifest_path: None,
        package: None,
        bin: None,
        features: Vec::new(),
        patch: Vec::new(),
        port: None,
        mode: None,
        interactive: None,
        jobs: None,
        target_dir: None,
        app_args: Vec::new(),
    };

    let mut i = 0;
    while i < args.len() {
        let raw = args[i].as_str();
        if raw == "--" {
            opts.app_args.extend(args[i + 1..].iter().cloned());
            break;
        }
        let (flag, inline) = split_flag(raw);
        match flag {
            "-h" | "--help" => return Ok(Command::Help(Some("dev".to_string()))),
            "--manifest-path" => {
                let v = value_or_next(args, &mut i, "--manifest-path", inline)?;
                opts.manifest_path = Some(PathBuf::from(v));
            }
            "-p" | "--package" => {
                let v = value_or_next(args, &mut i, "--package", inline)?;
                opts.package = Some(v.to_string());
            }
            "--bin" => {
                let v = value_or_next(args, &mut i, "--bin", inline)?;
                opts.bin = Some(v.to_string());
            }
            "-F" | "--features" => {
                let v = value_or_next(args, &mut i, "--features", inline)?;
                for feat in v.split(',').map(str::trim).filter(|s| !s.is_empty()) {
                    opts.features.push(feat.to_string());
                }
            }
            "--patch" => {
                let v = value_or_next(args, &mut i, "--patch", inline)?;
                opts.patch.push(v.to_string());
            }
            "--port" => {
                let v = value_or_next(args, &mut i, "--port", inline)?;
                let port = v.parse::<u16>().map_err(|_| {
                    CliError::usage(format!("invalid --port '{v}': expected 1..=65535"))
                })?;
                if port == 0 {
                    return Err(CliError::usage("invalid --port '0': expected 1..=65535"));
                }
                opts.port = Some(port);
            }
            "--mode" => {
                let v = value_or_next(args, &mut i, "--mode", inline)?;
                opts.mode = Some(DevMode::parse(v)?);
            }
            "--interactive" => {
                if let Some(v) = inline {
                    opts.interactive = Some(parse_bool_flag("--interactive", v)?);
                } else if let Some(next) = args.get(i + 1).map(String::as_str)
                    && matches!(next, "true" | "false")
                {
                    i += 1;
                    opts.interactive = Some(next == "true");
                } else {
                    opts.interactive = Some(true);
                }
            }
            "--no-interactive" => {
                if inline.is_some() {
                    return Err(CliError::usage("--no-interactive does not take a value"));
                }
                opts.interactive = Some(false);
            }
            "-j" | "--jobs" => {
                let v = value_or_next(args, &mut i, "--jobs", inline)?;
                let jobs = v.parse::<usize>().map_err(|_| {
                    CliError::usage(format!("invalid --jobs '{v}': expected positive integer"))
                })?;
                if jobs == 0 {
                    return Err(CliError::usage(
                        "invalid --jobs '0': expected positive integer",
                    ));
                }
                opts.jobs = Some(jobs);
            }
            "--target-dir" => {
                let v = value_or_next(args, &mut i, "--target-dir", inline)?;
                opts.target_dir = Some(PathBuf::from(v));
            }
            other => {
                return Err(CliError::usage(format!(
                    "unknown argument for `rune dev`: {other} (pass app arguments after `--`)"
                )));
            }
        }
        i += 1;
    }

    Ok(Command::Dev(opts))
}

fn parse_check(args: &[String]) -> Result<Command, CliError> {
    let mut opts = CheckArgs {
        manifest_path: None,
        lock_path: None,
        rune_manifest: None,
        wasm_bindgen_cli: None,
        pins_only: false,
        cargo_args: Vec::new(),
    };

    let mut i = 0;
    while i < args.len() {
        let raw = args[i].as_str();
        if raw == "--" {
            opts.cargo_args.extend(args[i + 1..].iter().cloned());
            break;
        }
        let (flag, inline) = split_flag(raw);
        match flag {
            "-h" | "--help" => return Ok(Command::Help(Some("check".to_string()))),
            "--manifest-path" => {
                let v = value_or_next(args, &mut i, "--manifest-path", inline)?;
                opts.manifest_path = Some(PathBuf::from(v));
            }
            "--lock" => {
                let v = value_or_next(args, &mut i, "--lock", inline)?;
                opts.lock_path = Some(PathBuf::from(v));
            }
            "--rune-manifest" => {
                let v = value_or_next(args, &mut i, "--rune-manifest", inline)?;
                opts.rune_manifest = Some(PathBuf::from(v));
            }
            "--wasm-bindgen-cli" => {
                let v = value_or_next(args, &mut i, "--wasm-bindgen-cli", inline)?;
                opts.wasm_bindgen_cli = Some(v.to_string());
            }
            "--pins-only" => opts.pins_only = true,
            other => {
                return Err(CliError::usage(format!(
                    "unknown argument for `rune check`: {other} (pass extra cargo flags after `--`)"
                )));
            }
        }
        i += 1;
    }

    Ok(Command::Check(opts))
}

fn parse_pins(args: &[String]) -> Result<Command, CliError> {
    let Some(sub) = args.first().map(String::as_str) else {
        return Ok(Command::Help(Some("pins".to_string())));
    };
    match sub {
        "-h" | "--help" => Ok(Command::Help(Some("pins".to_string()))),
        "sync" => parse_sync(&args[1..]),
        "check" => match parse_check(&args[1..])? {
            Command::Check(mut opts) => {
                opts.pins_only = true;
                Ok(Command::Check(opts))
            }
            other => Ok(other),
        },
        other => Err(CliError::usage(format!(
            "unknown `rune pins` subcommand '{other}'; expected `sync` or `check`"
        ))),
    }
}

fn parse_sync(args: &[String]) -> Result<Command, CliError> {
    let mut opts = SyncArgs {
        manifest_path: None,
        rev: None,
        rune_manifest: None,
        from_peer: None,
        peer_rev: None,
        dry_run: false,
        no_lock: false,
    };

    let mut i = 0;
    while i < args.len() {
        let raw = args[i].as_str();
        let (flag, inline) = split_flag(raw);
        match flag {
            "-h" | "--help" => return Ok(Command::Help(Some("pins".to_string()))),
            "--manifest-path" => {
                let v = value_or_next(args, &mut i, "--manifest-path", inline)?;
                opts.manifest_path = Some(PathBuf::from(v));
            }
            "--rev" => {
                let v = value_or_next(args, &mut i, "--rev", inline)?;
                opts.rev = Some(v.to_string());
            }
            "--rune-manifest" => {
                let v = value_or_next(args, &mut i, "--rune-manifest", inline)?;
                opts.rune_manifest = Some(PathBuf::from(v));
            }
            "--from-peer" => {
                let v = value_or_next(args, &mut i, "--from-peer", inline)?;
                opts.from_peer = Some(PathBuf::from(v));
            }
            "--peer-rev" => {
                let v = value_or_next(args, &mut i, "--peer-rev", inline)?;
                opts.peer_rev = Some(v.to_string());
            }
            "--dry-run" => opts.dry_run = true,
            "--no-lock" => opts.no_lock = true,
            other => {
                return Err(CliError::usage(format!(
                    "unknown argument for `rune pins sync`: {other}"
                )));
            }
        }
        i += 1;
    }

    if opts.rev.is_some() && opts.from_peer.is_some() {
        return Err(CliError::usage(
            "--rev and --from-peer both choose a target revision; pass only one",
        ));
    }
    if opts.peer_rev.is_some() && opts.from_peer.is_none() {
        return Err(CliError::usage(
            "--peer-rev names a revision for the peer repository and requires --from-peer",
        ));
    }

    Ok(Command::PinsSync(opts))
}

fn parse_doctor(args: &[String]) -> Result<Command, CliError> {
    let mut opts = DoctorArgs {
        manifest_path: None,
        rune_manifest: None,
    };

    let mut i = 0;
    while i < args.len() {
        let raw = args[i].as_str();
        let (flag, inline) = split_flag(raw);
        match flag {
            "-h" | "--help" => return Ok(Command::Help(Some("doctor".to_string()))),
            "--manifest-path" => {
                let v = value_or_next(args, &mut i, "--manifest-path", inline)?;
                opts.manifest_path = Some(PathBuf::from(v));
            }
            "--rune-manifest" => {
                let v = value_or_next(args, &mut i, "--rune-manifest", inline)?;
                opts.rune_manifest = Some(PathBuf::from(v));
            }
            other => {
                return Err(CliError::usage(format!(
                    "unknown argument for `rune doctor`: {other}"
                )));
            }
        }
        i += 1;
    }

    Ok(Command::Doctor(opts))
}

fn parse_capture(args: &[String]) -> Result<Command, CliError> {
    let Some(sub) = args.first().map(String::as_str) else {
        return Ok(Command::Help(Some("capture".to_string())));
    };
    match sub {
        "-h" | "--help" => Ok(Command::Help(Some("capture".to_string()))),
        "inspect" => {
            let mut path: Option<PathBuf> = None;
            let mut json = false;
            for raw in &args[1..] {
                match raw.as_str() {
                    "-h" | "--help" => return Ok(Command::Help(Some("capture".to_string()))),
                    "--json" => json = true,
                    other if other.starts_with('-') => {
                        return Err(CliError::usage(format!(
                            "unknown flag for `rune capture inspect`: {other}"
                        )));
                    }
                    pos => {
                        if path.is_some() {
                            return Err(CliError::usage(format!(
                                "unexpected extra argument for `rune capture inspect`: {pos}"
                            )));
                        }
                        path = Some(PathBuf::from(pos));
                    }
                }
            }
            let path = path.ok_or_else(|| {
                CliError::usage("`rune capture inspect` requires a <file.runecap> path")
            })?;
            Ok(Command::Capture(CaptureCommand::Inspect(
                CaptureInspectArgs { path, json },
            )))
        }
        "diff" => {
            let mut base: Option<PathBuf> = None;
            let mut other: Option<PathBuf> = None;
            let mut json = false;
            for raw in &args[1..] {
                match raw.as_str() {
                    "-h" | "--help" => return Ok(Command::Help(Some("capture".to_string()))),
                    "--json" => json = true,
                    flag if flag.starts_with('-') => {
                        return Err(CliError::usage(format!(
                            "unknown flag for `rune capture diff`: {flag}"
                        )));
                    }
                    pos => {
                        if base.is_none() {
                            base = Some(PathBuf::from(pos));
                        } else if other.is_none() {
                            other = Some(PathBuf::from(pos));
                        } else {
                            return Err(CliError::usage(format!(
                                "unexpected extra argument for `rune capture diff`: {pos}"
                            )));
                        }
                    }
                }
            }
            let (Some(base), Some(other)) = (base, other) else {
                return Err(CliError::usage(
                    "`rune capture diff` requires <base.runecap> <other.runecap>",
                ));
            };
            Ok(Command::Capture(CaptureCommand::Diff(CaptureDiffArgs {
                base,
                other,
                json,
            })))
        }
        "save" => {
            let mut socket: Option<PathBuf> = None;
            let mut out: Option<PathBuf> = None;
            let mut window: Option<String> = None;
            let mut max_bytes: Option<usize> = None;
            let mut build_id: Option<String> = None;
            let mut json = false;
            let tail = &args[1..];
            let mut i = 0;
            while i < tail.len() {
                let (flag, inline) = split_flag(tail[i].as_str());
                match flag {
                    "-h" | "--help" => return Ok(Command::Help(Some("capture".to_string()))),
                    "--socket" => {
                        socket = Some(PathBuf::from(value_or_next(
                            tail, &mut i, "--socket", inline,
                        )?));
                    }
                    "--out" => {
                        out = Some(PathBuf::from(value_or_next(tail, &mut i, "--out", inline)?));
                    }
                    "--window" => {
                        window = Some(value_or_next(tail, &mut i, "--window", inline)?.to_owned());
                    }
                    "--max-bytes" => {
                        let v = value_or_next(tail, &mut i, "--max-bytes", inline)?;
                        max_bytes = Some(v.parse::<usize>().map_err(|_| {
                            CliError::usage(format!("invalid --max-bytes '{v}': expected integer"))
                        })?);
                    }
                    "--build-id" => {
                        build_id =
                            Some(value_or_next(tail, &mut i, "--build-id", inline)?.to_owned());
                    }
                    "--json" => json = true,
                    other => {
                        return Err(CliError::usage(format!(
                            "unknown argument for `rune capture save`: {other}"
                        )));
                    }
                }
                i += 1;
            }
            let socket = socket
                .ok_or_else(|| CliError::usage("`rune capture save` requires --socket <path>"))?;
            let out = out.ok_or_else(|| {
                CliError::usage("`rune capture save` requires --out <file.runecap>")
            })?;
            Ok(Command::Capture(CaptureCommand::Save(CaptureSaveArgs {
                socket,
                out,
                window,
                max_bytes,
                build_id,
                json,
            })))
        }
        "view" => crate::capture::view::parse_view(&args[1..]),
        other => Err(CliError::usage(format!(
            "unknown `rune capture` subcommand '{other}'; expected: inspect, diff, save, view"
        ))),
    }
}

fn parse_replay(args: &[String]) -> Result<Command, CliError> {
    let mut plan: Option<PathBuf> = None;
    let mut actual_revisions: Option<PathBuf> = None;
    let mut validate_only = false;
    let mut json = false;
    let mut i = 0;
    while i < args.len() {
        let (flag, inline) = split_flag(args[i].as_str());
        match flag {
            "-h" | "--help" => return Ok(Command::Help(Some("replay".to_string()))),
            "--actual-revisions" => {
                actual_revisions = Some(PathBuf::from(value_or_next(
                    args,
                    &mut i,
                    "--actual-revisions",
                    inline,
                )?));
            }
            "--validate-only" => validate_only = true,
            "--json" => json = true,
            other if other.starts_with('-') => {
                return Err(CliError::usage(format!(
                    "unknown flag for `rune replay`: {other}"
                )));
            }
            pos => {
                if plan.is_some() {
                    return Err(CliError::usage(format!(
                        "unexpected extra argument for `rune replay`: {pos}"
                    )));
                }
                plan = Some(PathBuf::from(pos));
            }
        }
        i += 1;
    }
    let plan =
        plan.ok_or_else(|| CliError::usage("`rune replay` requires a fixture <plan.json> path"))?;
    Ok(Command::Replay(ReplayArgs {
        plan,
        actual_revisions,
        validate_only,
        json,
    }))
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
  --mode <auto|hot|restart>     Dev loop mode (default: auto)
  --interactive[=<bool>]        Enable or disable dx interactive TUI (default: auto on TTY)
  --no-interactive              Disable dx interactive TUI (alias for --interactive=false)
  -j, --jobs <n>                Cargo build jobs (default: RUNE_DEV_JOBS / CARGO_BUILD_JOBS / 2)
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
  help [cmd]   Show help for a command

Flags:
  -h, --help     Show help
  -V, --version  Show version and pinned Rune revision
",
    }
}
