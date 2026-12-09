#![forbid(unsafe_code)]

//! Argument parsing and help text for `rune preview`.

use std::path::PathBuf;

use crate::CliError;
use crate::args::{Command, parse_bool_flag, split_flag, value_or_next};

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PreviewArgs {
    pub story: Option<String>,
    pub title: Option<String>,
    pub scene: Option<String>,
    pub variant: Option<String>,
    pub head: Option<PathBuf>,
    pub baseline: Option<PathBuf>,
    pub widths: Vec<u32>,
    pub height: Option<u32>,
    pub scale: Option<String>,
    pub theme: Option<String>,
    pub out: Option<PathBuf>,
    pub interactive: Option<PathBuf>,
    pub requires_jspi: bool,
    pub no_webgpu: bool,
    pub webgl2: bool,
    pub font_pack: Option<String>,
    pub fixture: Option<String>,
    pub seed: u64,
    pub clock: Option<String>,
    pub script: Option<PathBuf>,
    pub base_rev: Option<String>,
    pub head_rev: Option<String>,
    pub base_ref: Option<String>,
    pub head_ref: Option<String>,
    pub no_git: bool,
    pub handoff_displacement: Option<String>,
    pub app_bin: Option<PathBuf>,
    pub manifest_path: Option<PathBuf>,
    pub package: Option<String>,
    pub bin: Option<String>,
    pub features: Vec<String>,
    pub verify: Option<PathBuf>,
    pub force: bool,
    pub json: bool,
}

pub const PREVIEW_HELP: &str = "Build or verify an offline, static-first, content-addressed story preview bundle.

Usage:
  rune preview --story <name> [options]
  rune preview --verify <bundle-dir> [--json]

Options:
  --story <name>                Story or seeded scenario name (required unless --verify)
  --title <text>                Display title (defaults to --story)
  --scene <name>                App scene name for --app-bin / Cargo --html capture (defaults to --story)
  --variant <name>              Recorded story variant label (with --head <dir>)
  --head <dir>                  Directory of pre-captured head HTML exports or an existing preview bundle
  --baseline <dir>              Optional baseline HTML exports or previous preview bundle
  --width <w>                   Logical viewport width in px (repeatable or comma-separated; max 16)
  --height <h>                  Logical viewport height in px (default: 720)
  --scale <s>                   Device pixel scale factor in (0, 16] (default: 2.0)
  --theme <dark|light>          Captured color theme (default: dark)
  --out <dir>                   Output bundle directory (default: target/rune-preview/<story-slug>)
  --interactive <wasm-dir>      Optional standalone story WASM directory (loaded only on click)
  --requires-jspi[=<bool>]      Declare WebAssembly JSPI requirement (default: false)
  --webgl2                      Declare WebGL2 fallback support alongside WebGPU
  --no-webgpu                   Do not require WebGPU when WebGL2 is supported
  --font-pack <id>              Font pack identifier recorded in manifest (default: builtin-inter)
  --fixture <id>                Fixture identifier recorded in manifest (default: story slug)
  --seed <u64>                  Deterministic fixture seed (default: 0)
  --clock <timestamp>           Virtual clock timestamp label (default: 1970-01-01T00:00:00Z)
  --script <file.json>          Shared Rune action script JSON recorded in the bundle
  --base-rev <sha>              Baseline git commit SHA (auto-inherited from baseline bundle if omitted)
  --head-rev <sha>              Head git commit SHA (auto-detected locally unless --no-git)
  --base-ref <name>             Baseline git ref label
  --head-ref <name>             Head git ref label
  --no-git                      Skip automatic local git HEAD lookup
  --handoff-displacement <px>   Optional measured visual handoff displacement (scoped to this story/viewport/font)
  --app-bin <exe>               Built Rune binary to invoke headlessly with --scene/--html
  --manifest-path <Cargo.toml>  Cargo manifest for headless `cargo run -- --scene/--html` capture
  -p, --package <name>          Cargo package name for headless capture
  --bin <name>                  Cargo binary target name for headless capture
  -F, --features <a,b>          Extra Cargo features for headless capture
  --verify <bundle-dir>         Validate manifest.json and verify blake3 digests of all hashed assets
  --force                       Allow writing into a non-empty non-bundle output directory
  --json                        Emit machine-readable JSON summary to stdout
  -h, --help                    Show this help message
";

pub fn parse_preview(args: &[String]) -> Result<Command, CliError> {
    let mut opts = PreviewArgs::default();
    let mut i = 0;
    while i < args.len() {
        let raw = args[i].as_str();
        let (flag, inline) = split_flag(raw);
        match flag {
            "-h" | "--help" => return Ok(Command::Help(Some("preview".to_string()))),
            "--story" => {
                opts.story = Some(value_or_next(args, &mut i, "--story", inline)?.to_string());
            }
            "--title" => {
                opts.title = Some(value_or_next(args, &mut i, "--title", inline)?.to_string());
            }
            "--scene" => {
                opts.scene = Some(value_or_next(args, &mut i, "--scene", inline)?.to_string());
            }
            "--variant" => {
                opts.variant = Some(value_or_next(args, &mut i, "--variant", inline)?.to_string());
            }
            "--head" => {
                opts.head = Some(PathBuf::from(value_or_next(
                    args, &mut i, "--head", inline,
                )?));
            }
            "--baseline" => {
                opts.baseline = Some(PathBuf::from(value_or_next(
                    args,
                    &mut i,
                    "--baseline",
                    inline,
                )?));
            }
            "--width" => {
                let raw_widths = value_or_next(args, &mut i, "--width", inline)?;
                let mut parsed_any = false;
                for part in raw_widths
                    .split(',')
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                {
                    let w = part.parse::<u32>().map_err(|_| {
                        CliError::usage(format!(
                            "invalid --width '{part}': expected positive integer"
                        ))
                    })?;
                    if w == 0 {
                        return Err(CliError::usage(
                            "invalid --width '0': expected positive integer",
                        ));
                    }
                    opts.widths.push(w);
                    parsed_any = true;
                }
                if !parsed_any {
                    return Err(CliError::usage(
                        "--width requires at least one positive integer",
                    ));
                }
            }
            "--height" => {
                let v = value_or_next(args, &mut i, "--height", inline)?;
                let h = v.parse::<u32>().map_err(|_| {
                    CliError::usage(format!("invalid --height '{v}': expected positive integer"))
                })?;
                if h == 0 {
                    return Err(CliError::usage(
                        "invalid --height '0': expected positive integer",
                    ));
                }
                opts.height = Some(h);
            }
            "--scale" => {
                let v = value_or_next(args, &mut i, "--scale", inline)?;
                let s = v.parse::<f32>().map_err(|_| {
                    CliError::usage(format!(
                        "invalid --scale '{v}': expected finite number in (0, 16]"
                    ))
                })?;
                if !(s.is_finite() && s > 0.0 && s <= 16.0) {
                    return Err(CliError::usage(format!(
                        "invalid --scale '{v}': expected finite number in (0, 16]"
                    )));
                }
                opts.scale = Some(v.to_string());
            }
            "--theme" => {
                let v = value_or_next(args, &mut i, "--theme", inline)?;
                if !matches!(v, "dark" | "light") {
                    return Err(CliError::usage(format!(
                        "invalid --theme '{v}': expected 'dark' or 'light'"
                    )));
                }
                opts.theme = Some(v.to_string());
            }
            "--out" => {
                opts.out = Some(PathBuf::from(value_or_next(args, &mut i, "--out", inline)?));
            }
            "--interactive" => {
                opts.interactive = Some(PathBuf::from(value_or_next(
                    args,
                    &mut i,
                    "--interactive",
                    inline,
                )?));
            }
            "--requires-jspi" => {
                if let Some(v) = inline {
                    opts.requires_jspi = parse_bool_flag("--requires-jspi", v)?;
                } else if let Some(next) = args.get(i + 1).map(String::as_str)
                    && matches!(next, "true" | "false")
                {
                    i += 1;
                    opts.requires_jspi = next == "true";
                } else {
                    opts.requires_jspi = true;
                }
            }
            "--no-webgpu" => opts.no_webgpu = true,
            "--webgl2" => opts.webgl2 = true,
            "--font-pack" => {
                opts.font_pack =
                    Some(value_or_next(args, &mut i, "--font-pack", inline)?.to_string());
            }
            "--fixture" => {
                opts.fixture = Some(value_or_next(args, &mut i, "--fixture", inline)?.to_string());
            }
            "--seed" => {
                let v = value_or_next(args, &mut i, "--seed", inline)?;
                opts.seed = v.parse::<u64>().map_err(|_| {
                    CliError::usage(format!("invalid --seed '{v}': expected unsigned integer"))
                })?;
            }
            "--clock" => {
                opts.clock = Some(value_or_next(args, &mut i, "--clock", inline)?.to_string());
            }
            "--script" => {
                opts.script = Some(PathBuf::from(value_or_next(
                    args, &mut i, "--script", inline,
                )?));
            }
            "--base-rev" => {
                opts.base_rev =
                    Some(value_or_next(args, &mut i, "--base-rev", inline)?.to_string());
            }
            "--head-rev" => {
                opts.head_rev =
                    Some(value_or_next(args, &mut i, "--head-rev", inline)?.to_string());
            }
            "--base-ref" => {
                opts.base_ref =
                    Some(value_or_next(args, &mut i, "--base-ref", inline)?.to_string());
            }
            "--head-ref" => {
                opts.head_ref =
                    Some(value_or_next(args, &mut i, "--head-ref", inline)?.to_string());
            }
            "--no-git" => opts.no_git = true,
            "--handoff-displacement" => {
                let v = value_or_next(args, &mut i, "--handoff-displacement", inline)?;
                let d = v.parse::<f64>().map_err(|_| {
                    CliError::usage(format!(
                        "invalid --handoff-displacement '{v}': expected finite number >= 0"
                    ))
                })?;
                if !(d.is_finite() && d >= 0.0) {
                    return Err(CliError::usage(format!(
                        "invalid --handoff-displacement '{v}': expected finite number >= 0"
                    )));
                }
                opts.handoff_displacement = Some(v.to_string());
            }
            "--app-bin" => {
                opts.app_bin = Some(PathBuf::from(value_or_next(
                    args,
                    &mut i,
                    "--app-bin",
                    inline,
                )?));
            }
            "--manifest-path" => {
                opts.manifest_path = Some(PathBuf::from(value_or_next(
                    args,
                    &mut i,
                    "--manifest-path",
                    inline,
                )?));
            }
            "-p" | "--package" => {
                opts.package = Some(value_or_next(args, &mut i, "--package", inline)?.to_string());
            }
            "--bin" => {
                opts.bin = Some(value_or_next(args, &mut i, "--bin", inline)?.to_string());
            }
            "-F" | "--features" => {
                let v = value_or_next(args, &mut i, "--features", inline)?;
                for feat in v.split(',').map(str::trim).filter(|s| !s.is_empty()) {
                    opts.features.push(feat.to_string());
                }
            }
            "--verify" => {
                opts.verify = Some(PathBuf::from(value_or_next(
                    args, &mut i, "--verify", inline,
                )?));
            }
            "--force" => opts.force = true,
            "--json" => opts.json = true,
            other => {
                return Err(CliError::usage(format!(
                    "unknown argument for `rune preview`: {other}"
                )));
            }
        }
        i += 1;
    }

    if opts.verify.is_some() {
        if opts.story.is_some()
            || opts.head.is_some()
            || opts.baseline.is_some()
            || opts.interactive.is_some()
            || opts.out.is_some()
            || opts.app_bin.is_some()
            || opts.manifest_path.is_some()
        {
            return Err(CliError::usage(
                "--verify cannot be combined with preview bundle build flags",
            ));
        }
        return Ok(Command::Preview(opts));
    }

    match opts.story.as_deref().map(str::trim) {
        Some(s) if !s.is_empty() => Ok(Command::Preview(opts)),
        Some(_) => Err(CliError::usage("--story must not be empty")),
        None => Err(CliError::usage(
            "`rune preview` requires --story <name> (or --verify <bundle-dir>)",
        )),
    }
}
