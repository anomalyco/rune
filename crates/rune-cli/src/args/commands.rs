//! Parsers for `rune new`, `dev`, `check`, `pins`, `doctor`, and `replay`.

use std::path::PathBuf;

use super::{
    CheckArgs, Command, DevArgs, DevMode, DoctorArgs, NewArgs, ReplayArgs, SplitArgs, SplitMode,
    SyncArgs, parse_bool_flag, split_flag, usage_fmt, value_or_next,
};
use crate::CliError;

pub(super) fn parse_new(args: &[String]) -> Result<Command, CliError> {
    let mut target: Option<PathBuf> = None;
    let mut name = None;
    let mut rev = None;
    let mut git = None;
    let mut rune_path = None;
    let mut android = false;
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
            "--android" => {
                if inline.is_some() {
                    return Err(CliError::usage("--android does not take a value"));
                }
                android = true;
            }
            "--force" => force = true,
            "--no-git" => no_git = true,
            "--no-lockfile" => no_lockfile = true,
            other if other.starts_with('-') => {
                return Err(usage_fmt(format_args!(
                    "unknown flag for `rune new`: {other}"
                )));
            }
            positional => {
                if target.is_some() {
                    return Err(usage_fmt(format_args!(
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
        android,
        force,
        no_git,
        no_lockfile,
    }))
}

pub(super) fn parse_dev(args: &[String]) -> Result<Command, CliError> {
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
            opts.app_args.extend_from_slice(&args[i + 1..]);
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
                let feats = v.split(',').map(str::trim).filter(|s| !s.is_empty());
                opts.features.extend(feats.map(str::to_owned));
            }
            "--patch" => {
                let v = value_or_next(args, &mut i, "--patch", inline)?;
                opts.patch.push(v.to_string());
            }
            "--port" => {
                let v = value_or_next(args, &mut i, "--port", inline)?;
                let port = v.parse::<u16>().map_err(|_| {
                    usage_fmt(format_args!("invalid --port '{v}': expected 1..=65535"))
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
            "--cdylib" => {
                if inline.is_some() {
                    return Err(CliError::usage("--cdylib does not take a value"));
                }
                opts.mode = Some(DevMode::Cdylib);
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
                    usage_fmt(format_args!(
                        "invalid --jobs '{v}': expected positive integer"
                    ))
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
                return Err(usage_fmt(format_args!(
                    "unknown argument for `rune dev`: {other} (pass app arguments after `--`)"
                )));
            }
        }
        i += 1;
    }

    Ok(Command::Dev(opts))
}

pub(super) fn parse_check(args: &[String]) -> Result<Command, CliError> {
    let mut opts = CheckArgs {
        manifest_path: None,
        lock_path: None,
        rune_manifest: None,
        wasm_bindgen_cli: None,
        pins_only: false,
        a11y: false,
        base: None,
        cargo_args: Vec::new(),
    };

    let mut i = 0;
    while i < args.len() {
        let raw = args[i].as_str();
        if raw == "--" {
            opts.cargo_args.extend_from_slice(&args[i + 1..]);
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
            "--a11y" => opts.a11y = true,
            "--base" => {
                let v = value_or_next(args, &mut i, "--base", inline)?;
                let trimmed = v.trim();
                if trimmed.is_empty() || trimmed.starts_with('-') {
                    return Err(CliError::usage("--base requires a valid git revision"));
                }
                opts.base = Some(trimmed.to_string());
            }
            other => {
                return Err(usage_fmt(format_args!(
                    "unknown argument for `rune check`: {other} (pass extra cargo flags after `--`)"
                )));
            }
        }
        i += 1;
    }

    if opts.base.is_some() && !opts.a11y {
        return Err(CliError::usage("--base requires --a11y"));
    }
    Ok(Command::Check(opts))
}

pub(super) fn parse_pins(args: &[String]) -> Result<Command, CliError> {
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
        other => Err(usage_fmt(format_args!(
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
                return Err(usage_fmt(format_args!(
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

pub(super) fn parse_doctor(args: &[String]) -> Result<Command, CliError> {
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
                return Err(usage_fmt(format_args!(
                    "unknown argument for `rune doctor`: {other}"
                )));
            }
        }
        i += 1;
    }

    Ok(Command::Doctor(opts))
}

pub(super) fn parse_replay(args: &[String]) -> Result<Command, CliError> {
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
                return Err(usage_fmt(format_args!(
                    "unknown flag for `rune replay`: {other}"
                )));
            }
            pos => {
                if plan.is_some() {
                    return Err(usage_fmt(format_args!(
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

pub(super) fn parse_split(args: &[String]) -> Result<Command, CliError> {
    let mut input: Option<PathBuf> = None;
    let mut out_short: Option<PathBuf> = None;
    let mut out_dir: Option<PathBuf> = None;
    let mut out_file: Option<PathBuf> = None;
    let mut pre_opt = false;
    let mut stable_names = false;
    let mut instrument = false;
    let mut profiles: Vec<PathBuf> = Vec::new();
    let mut keep: Vec<String> = Vec::new();
    let mut no_default_keep = false;
    let mut max_chunk_bytes: Option<u64> = None;
    let mut previous_layout: Option<PathBuf> = None;
    let mut layout_out: Option<PathBuf> = None;
    let mut slots_out: Option<PathBuf> = None;
    let mut manifest: Option<PathBuf> = None;
    let mut chunk_tag: Option<String> = None;
    let mut finalize_dir: Option<PathBuf> = None;

    let mut i = 0;
    while i < args.len() {
        let (flag, inline) = split_flag(args[i].as_str());
        match flag {
            "-h" | "--help" => return Ok(Command::Help(Some("split".to_string()))),
            "-o" => {
                out_short = Some(PathBuf::from(value_or_next(args, &mut i, flag, inline)?));
            }
            "--out-dir" => {
                out_dir = Some(PathBuf::from(value_or_next(args, &mut i, flag, inline)?));
            }
            "--out" => {
                out_file = Some(PathBuf::from(value_or_next(args, &mut i, flag, inline)?));
            }
            "--instrument" => {
                if inline.is_some() {
                    return Err(CliError::usage("--instrument does not take a value"));
                }
                instrument = true;
            }
            "--profile" => {
                profiles.push(PathBuf::from(value_or_next(args, &mut i, "--profile", inline)?));
            }
            "--keep" => {
                keep.push(value_or_next(args, &mut i, "--keep", inline)?.to_owned());
            }
            "--no-default-keep" => {
                if inline.is_some() {
                    return Err(CliError::usage("--no-default-keep does not take a value"));
                }
                no_default_keep = true;
            }
            "--max-chunk-bytes" => {
                let raw = value_or_next(args, &mut i, "--max-chunk-bytes", inline)?;
                let parsed: u64 = raw.parse().ok().filter(|&n| n > 0).ok_or_else(|| {
                    usage_fmt(format_args!("invalid --max-chunk-bytes `{raw}`: expected positive integer"))
                })?;
                max_chunk_bytes = Some(parsed);
            }
            "--previous-layout" => {
                previous_layout = Some(PathBuf::from(value_or_next(
                    args, &mut i, "--previous-layout", inline,
                )?));
            }
            "--layout-out" => {
                layout_out = Some(PathBuf::from(value_or_next(
                    args, &mut i, "--layout-out", inline,
                )?));
            }
            "--slots-out" => {
                slots_out = Some(PathBuf::from(value_or_next(
                    args, &mut i, "--slots-out", inline,
                )?));
            }
            "--stable-names" => {
                if inline.is_some() {
                    return Err(CliError::usage("--stable-names does not take a value"));
                }
                stable_names = true;
            }
            "--pre-opt" => {
                if inline.is_some() {
                    return Err(CliError::usage("--pre-opt does not take a value"));
                }
                pre_opt = true;
            }
            "--manifest" => {
                manifest = Some(PathBuf::from(value_or_next(args, &mut i, "--manifest", inline)?));
            }
            "--chunk-tag" => {
                let raw = value_or_next(args, &mut i, "--chunk-tag", inline)?;
                crate::split::manifest::validate_chunk_tag(raw)
                    .map_err(|err| CliError::usage(err.message))?;
                chunk_tag = Some(raw.to_owned());
            }
            "--finalize-manifest" => {
                finalize_dir = Some(PathBuf::from(value_or_next(
                    args, &mut i, "--finalize-manifest", inline,
                )?));
            }
            other if other.starts_with('-') => {
                return Err(usage_fmt(format_args!(
                    "unknown flag for `rune split`: {other}"
                )));
            }
            positional => {
                if input.is_some() {
                    return Err(usage_fmt(format_args!(
                        "unexpected extra argument for `rune split`: {positional}"
                    )));
                }
                input = Some(PathBuf::from(positional));
            }
        }
        i += 1;
    }

    let has_profile_opts = !profiles.is_empty()
        || !keep.is_empty()
        || no_default_keep
        || max_chunk_bytes.is_some()
        || previous_layout.is_some()
        || layout_out.is_some()
        || slots_out.is_some();

    if let Some(dir) = finalize_dir {
        if input.is_some()
            || out_dir.is_some()
            || out_short.is_some()
            || out_file.is_some()
            || pre_opt
            || stable_names
            || instrument
            || has_profile_opts
        {
            return Err(CliError::usage(
                "--finalize-manifest cannot be combined with <input.wasm>, --out-dir, --pre-opt, --stable-names, --instrument, or --profile options",
            ));
        }
        let mode = match chunk_tag {
            Some(chunk_tag) => SplitMode::FinalizeManifestTagged { dir, chunk_tag },
            None => SplitMode::FinalizeManifest { dir },
        };
        return Ok(Command::Split(SplitArgs { mode, manifest, stable_names: false }));
    }

    if instrument {
        if out_dir.is_some() || pre_opt || stable_names || manifest.is_some() || chunk_tag.is_some() || has_profile_opts {
            return Err(CliError::usage(
                "--instrument cannot be combined with --out-dir, --pre-opt, --stable-names, --manifest, --chunk-tag, or --profile options",
            ));
        }
        let input = input.ok_or_else(|| {
            CliError::usage("`rune split --instrument` requires <input.wasm> -o <out.wasm>")
        })?;
        let output = out_file.or(out_short).ok_or_else(|| {
            CliError::usage("`rune split --instrument` requires -o <out.wasm> (or --out <out.wasm>)")
        })?;
        return Ok(Command::Split(SplitArgs {
            mode: SplitMode::Instrument { input, output },
            manifest: None,
            stable_names: false,
        }));
    }

    if out_file.is_some() {
        return Err(CliError::usage("--out is only valid with --instrument; use --out-dir <dir>"));
    }
    if profiles.is_empty() && has_profile_opts {
        return Err(CliError::usage(
            "--keep, --no-default-keep, --max-chunk-bytes, --previous-layout, --layout-out, and --slots-out require --profile <path>",
        ));
    }

    let input = input.ok_or_else(|| {
        CliError::usage("`rune split` requires <input.wasm> --out-dir <dir> (or --finalize-manifest <dir>)")
    })?;
    let out_dir = out_dir.or(out_short).ok_or_else(|| {
        CliError::usage("`rune split` requires --out-dir <dir>")
    })?;
    let mode = if !profiles.is_empty() {
        SplitMode::SplitProfile {
            input,
            out_dir,
            pre_opt,
            chunk_tag,
            profile: crate::split::profile::ProfileOptions {
                profiles,
                keep,
                default_keep: !no_default_keep,
                max_chunk_bytes: max_chunk_bytes
                    .unwrap_or(crate::split::profile::DEFAULT_MAX_CHUNK_BYTES),
                previous_layout,
                layout_out,
                slots_out,
            },
        }
    } else {
        match chunk_tag {
            Some(chunk_tag) => SplitMode::SplitTagged { input, out_dir, pre_opt, chunk_tag },
            None => SplitMode::Split { input, out_dir, pre_opt },
        }
    };
    Ok(Command::Split(SplitArgs { mode, manifest, stable_names }))
}

pub(super) fn parse_strip_panics(args: &[String]) -> Result<Command, CliError> {
    let mut input: Option<PathBuf> = None;
    let mut output: Option<PathBuf> = None;
    let mut options = crate::strip_panics::StripPanicsOptions::default();
    let mut json = false;

    let mut i = 0;
    while i < args.len() {
        let raw = args[i].as_str();
        let (flag, inline) = split_flag(raw);
        match flag {
            "-h" | "--help" => return Ok(Command::Help(Some("strip-panics".to_string()))),
            "-o" | "--out" => {
                output = Some(PathBuf::from(value_or_next(args, &mut i, flag, inline)?));
            }
            "--no-hook" => options.use_hook = false,
            "--keep-paths" => options.scrub_paths = false,
            "--strip-debug-fmt" => options.strip_debug_fmt = true,
            "--no-dce" => options.dce = false,
            "--allow-unnamed" => options.allow_unnamed = true,
            "--json" => json = true,
            other if other.starts_with('-') => {
                return Err(usage_fmt(format_args!(
                    "unknown flag for `rune strip-panics`: {other}"
                )));
            }
            positional => {
                if input.is_some() {
                    return Err(usage_fmt(format_args!(
                        "unexpected extra argument for `rune strip-panics`: {positional}"
                    )));
                }
                input = Some(PathBuf::from(positional));
            }
        }
        i += 1;
    }

    let input = input.ok_or_else(|| {
        CliError::usage("`rune strip-panics` requires <input.wasm> -o <out.wasm>")
    })?;
    let output = output.ok_or_else(|| {
        CliError::usage("`rune strip-panics` requires -o <out.wasm> (or --out <out.wasm>)")
    })?;
    Ok(Command::StripPanics(crate::strip_panics::StripPanicsArgs {
        input,
        output,
        options,
        json,
    }))
}
