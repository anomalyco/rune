//! The tooling arguments: `Args` and its parser.

use super::*;

pub use crate::app::Args;

#[path = "args/values.rs"]
#[doc(hidden)] pub mod values;

#[cfg(any(not(all(target_arch = "wasm32", not(feature = "tooling"))), feature = "devtools", test, feature = "test-hooks"))]
#[doc(hidden)] pub use values::Length;
#[cfg(any(feature = "tooling", feature = "devtools", all(debug_assertions, feature = "json"), test, feature = "test-hooks"))]
#[doc(hidden)] pub use values::PreferPrefs;
#[allow(unused_imports)]
#[doc(hidden)] pub use values::PreferPrefsExt;
#[cfg(any(feature = "tooling", feature = "devtools", test, feature = "test-hooks"))]
#[doc(hidden)] pub use values::TreeTime;
#[cfg(any(feature = "tooling", feature = "devtools", test, feature = "test-hooks"))]
#[doc(hidden)] pub use values::LivePrefs;
#[cfg(any(
    not(all(target_arch = "wasm32", not(feature = "tooling"))),
    feature = "devtools",
    all(debug_assertions, feature = "json"),
    test, feature = "test-hooks",
))]
#[doc(hidden)] pub use values::{parse_prefer, parse_size, parse_stage};
#[cfg(not(all(target_arch = "wasm32", not(feature = "tooling"))))]
#[doc(hidden)] pub use values::{
    mark_time, parse_font_smoothing, parse_scale, parse_scroll_bars, parse_text_scale,
    parse_tree_at, try_num,
};

#[cfg_attr(target_arch = "wasm32", allow(unused_imports))]
#[doc(hidden)] pub use crate::app::flags::dev_tooling_enabled;

#[cfg(not(target_arch = "wasm32"))]
fn process_argv() -> Vec<String> {
    decode_argv(std::env::args_os().skip(1))
}

#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
#[doc(hidden)] pub fn decode_argv(args: impl IntoIterator<Item = std::ffi::OsString>) -> Vec<String> {
    args.into_iter().map(|a| a.to_string_lossy().into_owned()).collect()
}

#[doc(hidden)] pub fn parse_from(argv: Vec<String>) -> Args {
    <Args as ArgsParseExt>::parse_from_impl(argv)
}

#[doc(hidden)] pub fn try_parse_from(argv: Vec<String>) -> Result<(Args, Vec<String>), StartError> {
    <Args as ArgsParseExt>::try_parse_from_impl(argv)
}

#[doc(hidden)] pub fn try_parse_process_split() -> Result<(Args, Vec<String>), StartError> {
    <Args as ArgsParseExt>::try_parse_process_split_impl()
}

#[cfg(all(
    not(target_arch = "wasm32"),
    any(feature = "tooling", feature = "hot", all(debug_assertions, feature = "devtools"), test, feature = "test-hooks"),
))]
#[doc(hidden)] pub fn parse_process() -> Args {
    <Args as ArgsParseExt>::parse_process_impl()
}

/// Extension trait keeping CLI parsing inside `crate::tooling::args` without an inherent
/// `impl Args` block across the future `rune-devtools` crate boundary.
#[doc(hidden)] pub trait ArgsParseExt {
    fn parse_from_impl(argv: Vec<String>) -> Args;
    fn try_parse_from_impl(argv: Vec<String>) -> Result<(Args, Vec<String>), StartError>;
    fn try_parse_process_split_impl() -> Result<(Args, Vec<String>), StartError>;
    #[cfg(all(
        not(target_arch = "wasm32"),
        any(feature = "tooling", feature = "hot", all(debug_assertions, feature = "devtools"), test, feature = "test-hooks"),
    ))]
    fn parse_process_impl() -> Args {
        unreachable!("test-only hook")
    }
    #[cfg(all(any(test, feature = "test-hooks"), not(all(target_arch = "wasm32", not(feature = "tooling")))))]
    fn parse_process_argv(argv: Vec<String>, dev_tooling: bool) -> (Args, Vec<String>) {
        let _ = (argv, dev_tooling);
        unreachable!("test-only hook")
    }
    #[cfg(not(all(target_arch = "wasm32", not(feature = "tooling"))))]
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    fn try_parse_process_argv(argv: Vec<String>, dev_tooling: bool) -> Result<(Args, Vec<String>), StartError>;
    #[cfg(not(all(target_arch = "wasm32", not(feature = "tooling"))))]
    fn try_parse_split(argv: Vec<String>) -> Result<(Args, Vec<String>), StartError>;
}

impl ArgsParseExt for Args {
    fn parse_from_impl(argv: Vec<String>) -> Args {
        #[cfg(all(target_arch = "wasm32", not(feature = "tooling")))]
        {
            set_extra_args(argv);
            Args::defaults()
        }
        #[cfg(not(all(target_arch = "wasm32", not(feature = "tooling"))))]
        {
            let (args, extra) = unwrap_parsed(Self::try_parse_from_impl(argv));
            set_extra_args(extra);
            args
        }
    }

    fn try_parse_from_impl(argv: Vec<String>) -> Result<(Args, Vec<String>), StartError> {
        #[cfg(all(target_arch = "wasm32", not(feature = "tooling")))]
        {
            Ok((Args::defaults(), argv))
        }
        #[cfg(not(all(target_arch = "wasm32", not(feature = "tooling"))))]
        {
            Self::try_parse_split(argv)
        }
    }

    fn try_parse_process_split_impl() -> Result<(Args, Vec<String>), StartError> {
        #[cfg(target_arch = "wasm32")]
        { Ok((Args::defaults(), Vec::new())) }
        #[cfg(not(target_arch = "wasm32"))]
        {
            let dev = dev_tooling_enabled();
            let argv = process_argv();
            let (mut args, extra) = Self::try_parse_process_argv(argv.clone(), dev)?;
            apply_inspect_env(
                &mut args,
                dev,
                std::env::var_os("RUNE_INSPECT_SOCKET").as_deref(),
                std::env::var_os("RUNE_INSPECT_BACKGROUND").as_deref(),
            )?;
            if dev && args.headless() {
                note_unprefixed_headless_flag(&argv, &args);
            }
            Ok((args, extra))
        }
    }

    #[cfg(all(
        not(target_arch = "wasm32"),
        any(feature = "tooling", feature = "hot", all(debug_assertions, feature = "devtools"), test, feature = "test-hooks"),
    ))]
    fn parse_process_impl() -> Args {
        unwrap_parsed(Self::try_parse_process_split_impl()).0
    }

    #[cfg(all(any(test, feature = "test-hooks"), not(all(target_arch = "wasm32", not(feature = "tooling")))))]
    fn parse_process_argv(argv: Vec<String>, dev_tooling: bool) -> (Args, Vec<String>) {
        Self::try_parse_process_argv(argv, dev_tooling)
            .unwrap_or_else(|e| panic!("unexpected tooling args error: {}", e.message()))
    }

    #[cfg(not(all(target_arch = "wasm32", not(feature = "tooling"))))]
    fn try_parse_process_argv(argv: Vec<String>, dev_tooling: bool) -> Result<(Args, Vec<String>), StartError> {
        if dev_tooling {
            Self::try_parse_split(argv)
        } else {
            Ok((Args::defaults(), argv))
        }
    }

    #[cfg(not(all(target_arch = "wasm32", not(feature = "tooling"))))]
    fn try_parse_split(argv: Vec<String>) -> Result<(Args, Vec<String>), StartError> {
        #[cfg(feature = "hot")]
        crate::hot::enable_from_env();
        let mut a = Args::defaults();
        let mut extra = Vec::new();
        let mut i = 0;
        let num_val = |s: &str| -> Result<f64, StartError> {
            try_num(s).map_err(StartError::Headless)
        };
        use super::flags::{FlagId, lookup_flag};
        while i < argv.len() {
            if argv[i] == "--" {
                extra.extend_from_slice(&argv[i + 1..]);
                break;
            }
            let (flag, inline) = split_flag(argv[i].as_str());
            let val = |i: &mut usize| value_or_next(&argv, i, flag, inline);
            match lookup_flag(flag) {
                #[cfg(feature = "hot")]
                Some(FlagId::Hot) => {
                    reject_inline_value(flag, inline)?;
                    crate::hot::enable();
                }
                #[cfg(feature = "hot")]
                Some(FlagId::SnapOnPatch) => a.snap_on_patch = Some(val(&mut i)?.into()),
                #[cfg(feature = "hot")]
                Some(FlagId::HotControl) => a.hot_control = Some(val(&mut i)?.into()),
                Some(FlagId::Snap) => a.snap = Some(val(&mut i)?.into()),
                Some(FlagId::Plan) => a.plan = Some(val(&mut i)?.into()),
                Some(FlagId::Scene) => a.scene = Some(val(&mut i)?.to_owned()),
                Some(FlagId::Playground) => {
                    let name = match inline {
                        Some(v) => Some(v.to_owned()),
                        None => crate::playground::arg(&argv, &mut i),
                    };
                    a.playground = Some(name);
                }
                Some(FlagId::Variant) => a.variant = Some(val(&mut i)?.to_owned()),
                Some(FlagId::WholeWindow) => {
                    reject_inline_value(flag, inline)?;
                    a.whole_window = true;
                }
                Some(FlagId::Settle) => {
                    reject_inline_value(flag, inline)?;
                    a.settle = true;
                }
                Some(FlagId::At) => {
                    let v = val(&mut i)?;
                    a.at_mark = mark_time(v);
                    a.at = if a.at_mark.is_none() { Some(num_val(v)?) } else { None };
                }
                Some(FlagId::Size) => a.size = Some(parse_size(val(&mut i)?).map_err(StartError::Headless)?),
                Some(FlagId::Stage) => a.stage = Some(parse_stage(val(&mut i)?).map_err(StartError::Headless)?),
                Some(FlagId::Scale) => a.scale = Some(parse_scale(val(&mut i)?).map_err(StartError::Headless)?),
                Some(FlagId::Theme) => a.theme = Some(val(&mut i)?.to_owned()),
                Some(FlagId::Prefer) => a.prefer = parse_prefer(val(&mut i)?).map_err(StartError::Headless)?,
                Some(FlagId::TextScale) => a.text_scale = Some(parse_text_scale(val(&mut i)?).map_err(StartError::Headless)?),
                Some(FlagId::ScrollBars) => a.scroll_bars = Some(parse_scroll_bars(val(&mut i)?).map_err(StartError::Headless)?),
                Some(FlagId::FontSmoothing) => a.font_smoothing = Some(parse_font_smoothing(val(&mut i)?).map_err(StartError::Headless)?),
                Some(FlagId::Script) => a.script = Some(val(&mut i)?.into()),
                Some(FlagId::Frames) => a.frames = Some(values::parse_usize_flag("--frames", val(&mut i)?, 0).map_err(StartError::Headless)?),
                Some(FlagId::Start) => {
                    let v = val(&mut i)?;
                    a.start_mark = mark_time(v);
                    if a.start_mark.is_none() { a.start = num_val(v)?; }
                }
                Some(FlagId::Fps) => a.fps = num_val(val(&mut i)?)?,
                Some(FlagId::Shutter) => a.shutter = Some(Shutter::parse(val(&mut i)?).map_err(StartError::Headless)?),
                Some(FlagId::VideoFps) => a.video_fps = Some(num_val(val(&mut i)?)?),
                Some(FlagId::Seekable) => {
                    reject_inline_value(flag, inline)?;
                    a.seekable = true;
                }
                Some(FlagId::UntilIdle) => a.until_idle = Some(num_val(val(&mut i)?)?),
                Some(FlagId::MaxDuration) => a.max_duration = Some(num_val(val(&mut i)?)?),
                Some(FlagId::ClipOut) => a.clip_out = Some(val(&mut i)?.into()),
                Some(FlagId::StageOnly) => {
                    reject_inline_value(flag, inline)?;
                    a.stage_only = true;
                }
                Some(FlagId::Json) => {
                    reject_inline_value(flag, inline)?;
                    a.json = true;
                }
                Some(FlagId::ListStories) => {
                    let path = match inline {
                        Some(v) => Some(PathBuf::from(v)),
                        None => crate::playground::arg(&argv, &mut i).map(Into::into),
                    };
                    a.list_stories = Some(path);
                }
                Some(FlagId::Out) => a.out = Some(val(&mut i)?.into()),
                Some(FlagId::Video) => a.video = Some(val(&mut i)?.into()),
                Some(FlagId::Codec) => a.video_codec = Some(record::parse_video_codec(val(&mut i)?).map_err(StartError::Headless)?),
                Some(FlagId::Prores) => a.prores = Some(record::parse_prores_profile(val(&mut i)?).map_err(StartError::Headless)?),
                Some(FlagId::Crf) => a.crf = Some(record::parse_crf(val(&mut i)?).map_err(StartError::Headless)?),
                Some(FlagId::Bitrate) => a.bitrate = Some(record::parse_bitrate(val(&mut i)?).map_err(StartError::Headless)?),
                Some(FlagId::Duration) => {
                    let v = val(&mut i)?;
                    a.duration = Some(if v == "auto" { Length::Auto } else { Length::Seconds(num_val(v)?) });
                }
                Some(FlagId::Keys) => {
                    let corner = match inline {
                        Some(v) => crate::input::keycaps::Corner::parse(v).ok_or_else(|| {
                            StartError::Headless(
                                "--keys is bottom-left, bottom, bottom-right, top-left, top or top-right".into(),
                            )
                        })?,
                        None => {
                            let c = argv.get(i + 1).and_then(|v| crate::input::keycaps::Corner::parse(v));
                            if c.is_some() { i += 1; }
                            c.unwrap_or_default()
                        }
                    };
                    a.keys = Some(corner);
                }
                Some(FlagId::KeysTheme) => {
                    let v = val(&mut i)?;
                    a.keys_theme = crate::input::keycaps::parse_theme(v)
                        .ok_or_else(|| StartError::Headless("--keys-theme is auto, light or dark".into()))?;
                }
                Some(FlagId::Pointer) => {
                    reject_inline_value(flag, inline)?;
                    a.pointer = true;
                }
                Some(FlagId::Desktop) => a.desktop = Some(val(&mut i)?.into()),
                Some(FlagId::Tree) => a.tree = Some(val(&mut i)?.into()),
                Some(FlagId::TreeAt) => a.tree_at = parse_tree_at(val(&mut i)?).map_err(StartError::Headless)?,
                Some(FlagId::Html) => a.html = Some(val(&mut i)?.into()),
                Some(FlagId::HtmlTemplate) => a.html_template = Some(val(&mut i)?.into()),
                Some(FlagId::HtmlWidths) => {
                    let v = val(&mut i)?;
                    a.html_widths = v.split(',')
                        .map(|w| values::positive(w).ok_or_else(|| StartError::Headless(format!("--html-widths is a list of widths above 0: {v}"))))
                        .collect::<Result<_, _>>()?;
                }
                Some(FlagId::Trace) => a.trace = Some(val(&mut i)?.into()),
                Some(FlagId::Native) => {
                    reject_inline_value(flag, inline)?;
                    a.native = true;
                }
                Some(FlagId::Realtime) => {
                    reject_inline_value(flag, inline)?;
                    a.realtime = true;
                }
                Some(FlagId::WindowScript) => a.window_script = Some(val(&mut i)?.into()),
                Some(FlagId::InspectSocket) => a.inspect_socket = Some(val(&mut i)?.into()),
                Some(FlagId::InspectBackground) => {
                    reject_inline_value(flag, inline)?;
                    a.inspect_background = true;
                }
                Some(FlagId::TraceAll) => {
                    reject_inline_value(flag, inline)?;
                    a.trace_all = true;
                }
                Some(FlagId::Strip) => a.strip = Some(val(&mut i)?.into()),
                Some(FlagId::Crop) => {
                    let v = val(&mut i)?;
                    match v.split(',').map(|s| s.trim().parse::<f32>()).collect::<Result<Vec<_>, _>>() {
                        Ok(r) if r.len() == 4 => a.crops.push([r[0], r[1], r[2], r[3]]),
                        _ if v.contains(',') => return Err(StartError::Headless("--crop is x,y,w,h in points, or an element's key or path".into())),
                        _ => a.crop_key = Some(v.to_owned()),
                    }
                }
                Some(FlagId::Cols) => a.cols = values::parse_usize_flag("--cols", val(&mut i)?, 1).map_err(StartError::Headless)?,
                Some(FlagId::Every) => a.every = values::parse_usize_flag("--every", val(&mut i)?, 1).map_err(StartError::Headless)?,
                Some(FlagId::ListScenes) => {
                    reject_inline_value(flag, inline)?;
                    a.list_scenes = true;
                }
                Some(FlagId::FirstPixels) => {
                    reject_inline_value(flag, inline)?;
                    a.first_pixels = true;
                }
                Some(FlagId::Window) => a.window = Some(val(&mut i)?.to_owned()),
                Some(FlagId::ListWindows) => {
                    reject_inline_value(flag, inline)?;
                    a.list_windows = true;
                }
                Some(FlagId::Chrome) => {
                    reject_inline_value(flag, inline)?;
                    a.chrome_overlay = true;
                }
                Some(FlagId::CpuBoot) => a.cpu_boot = Some(val(&mut i)?.into()),
                Some(FlagId::CpuBootThreads) => a.cpu_boot_threads = values::parse_usize_flag("--cpu-boot-threads", val(&mut i)?, 1).map_err(StartError::Headless)?,
                Some(FlagId::Help) => {
                    reject_inline_value(flag, inline)?;
                    return Err(StartError::Help);
                }
                None => {
                    #[cfg(not(feature = "hot"))]
                    if matches!(
                        flag,
                        "--hot"
                            | "--snap-on-patch"
                            | "--hot-control"
                            | "--rune-hot"
                            | "--rune-snap-on-patch"
                            | "--rune-hot-control"
                    ) {
                        return Err(StartError::Headless("live editing requires the rune/hot feature; use scripts/rune-dev".into()));
                    }
                    extra.push(argv[i].clone());
                }
            }
            i += 1;
        }
        a.validate().map_err(|e| StartError::Headless(e.into()))?;
        // Parsed here, before any window opens: an unreadable or malformed file ends the run now.
        #[cfg(any(feature = "tooling", feature = "hot", all(debug_assertions, feature = "devtools"), test, feature = "test-hooks"))]
        if a.window_script.is_some() {
            super::try_read_window_script(&a).map_err(StartError::Headless)?;
        }
        Ok((a, extra))
    }
}

#[cfg(not(all(target_arch = "wasm32", not(feature = "tooling"))))]
fn split_flag(arg: &str) -> (&str, Option<&str>) {
    match arg.split_once('=') {
        Some((k, v)) if k.starts_with("--") => (k, Some(v)),
        _ => (arg, None),
    }
}

#[cfg(not(all(target_arch = "wasm32", not(feature = "tooling"))))]
fn value_or_next<'a>(
    argv: &'a [String],
    i: &mut usize,
    flag: &str,
    inline: Option<&'a str>,
) -> Result<&'a str, StartError> {
    if let Some(v) = inline {
        return Ok(v);
    }
    *i += 1;
    argv.get(*i)
        .map(String::as_str)
        .filter(|v| !is_flag_token(v))
        .ok_or_else(|| missing_value_err(flag))
}

/// Rejects `--`, any `--*` flag, and known short tooling flags (such as `-h`) as a separate-arg
/// value so an omitted value cannot swallow the next flag. Use `--flag=value` for literal values
/// that start with `--` or match a short tooling flag.
#[cfg(not(all(target_arch = "wasm32", not(feature = "tooling"))))]
fn is_flag_token(arg: &str) -> bool {
    arg.starts_with("--") || super::flags::lookup_flag(arg).is_some()
}

#[cfg(not(all(target_arch = "wasm32", not(feature = "tooling"))))]
fn reject_inline_value(flag: &str, inline: Option<&str>) -> Result<(), StartError> {
    if inline.is_some() {
        return Err(no_value_err(flag));
    }
    Ok(())
}

#[cfg(not(all(target_arch = "wasm32", not(feature = "tooling"))))]
#[cold]
#[inline(never)]
fn missing_value_err(flag: &str) -> StartError {
    StartError::Headless(format!("{flag} needs a value"))
}

#[cfg(not(all(target_arch = "wasm32", not(feature = "tooling"))))]
#[cold]
#[inline(never)]
fn no_value_err(flag: &str) -> StartError {
    StartError::Headless(format!("{flag} does not take a value"))
}

#[cfg(any(test, feature = "test-hooks"))]
#[cfg_attr(all(target_arch = "wasm32", not(feature = "tooling")), allow(unused_imports))]
#[doc(hidden)] pub use crate::app::{RELAUNCH_DROPS, without_relaunch_drops};

/// Applies opt-in `RUNE_INSPECT_SOCKET` and `RUNE_INSPECT_BACKGROUND` environment variables when
/// `dev_tooling` is enabled. Strictly a no-op in non-tooling release builds.
#[cfg(not(all(target_arch = "wasm32", not(feature = "tooling"))))]
#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
#[doc(hidden)] pub fn apply_inspect_env(
    args: &mut Args,
    dev_tooling: bool,
    env_socket: Option<&std::ffi::OsStr>,
    env_background: Option<&std::ffi::OsStr>,
) -> Result<(), StartError> {
    if !dev_tooling {
        return Ok(());
    }
    if args.inspect_socket.is_none()
        && let Some(raw) = env_socket.filter(|s| !s.is_empty())
    {
        args.inspect_socket = Some(PathBuf::from(raw));
    }
    if !args.inspect_background
        && args.inspect_socket.is_some()
        && env_background.and_then(|v| v.to_str()).is_some_and(|v| {
            let s = v.trim();
            ["1", "true", "yes", "on"].iter().any(|tok| s.eq_ignore_ascii_case(tok))
        })
    {
        args.inspect_background = true;
    }
    args.validate().map_err(|e| StartError::Headless(e.into()))
}

/// The tooling help, generated from the same flag table the parser reads
/// ([`super::flags::help_text`]), so help and flags can't drift.
#[cfg(not(all(target_arch = "wasm32", not(feature = "tooling"))))]
#[doc(hidden)] pub static HELP: std::sync::LazyLock<String> = std::sync::LazyLock::new(super::flags::help_text);

#[cfg(not(all(target_arch = "wasm32", not(feature = "tooling"))))]
#[doc(hidden)] pub fn unwrap_parsed<T>(result: Result<T, StartError>) -> T {
    match result {
        Ok(value) => value,
        Err(StartError::Help) => {
            eprintln!("{}", *HELP);
            crate::app::exit_process(0, "--help")
        }
        Err(error) => die(&error.message()),
    }
}

#[cfg(any(
    not(all(target_arch = "wasm32", not(feature = "tooling"))),
    feature = "devtools",
    all(debug_assertions, feature = "json"),
    test, feature = "test-hooks",
))]
#[doc(hidden)] pub use crate::app::die;
#[cfg(any(test, feature = "test-hooks"))]
#[doc(hidden)] pub use crate::app::with_process_exit_allowed;

#[cfg(not(target_arch = "wasm32"))]
fn unprefixed_headless_trigger<'a>(argv: &'a [String], args: &Args) -> Option<&'a str> {
    for raw in argv {
        if raw == "--" {
            break;
        }
        let (flag, _) = split_flag(raw.as_str());
        if flag.starts_with("--rune-") {
            continue;
        }
        let triggered = match flag {
            "--snap" => args.snap.is_some(),
            "--plan" => args.plan.is_some(),
            "--tree" => args.tree.is_some(),
            "--html" => args.html.is_some(),
            "--script" => !args.native && args.script.is_some(),
            "--trace" => !args.native && args.trace.is_some(),
            "--frames" => !args.native && args.frames.is_some(),
            "--duration" => !args.native && args.duration.is_some(),
            "--out" => !args.native && args.out.is_some(),
            "--video" => args.video.is_some(),
            "--strip" => args.strip.is_some(),
            "--list-scenes" => args.list_scenes,
            "--list-stories" => args.list_stories.is_some(),
            "--until-idle" => args.until_idle.is_some(),
            "--max-duration" => args.max_duration.is_some(),
            "--clip-out" => args.clip_out.is_some(),
            "--first-pixels" => args.first_pixels,
            "--list-windows" => args.list_windows,
            "--desktop" => args.desktop.is_some(),
            "--realtime" => args.inspect_socket.is_some() && args.realtime && !args.native,
            #[cfg(feature = "hot")]
            "--snap-on-patch" => args.snap_on_patch.is_some(),
            _ => false,
        };
        if triggered {
            return Some(flag);
        }
    }
    None
}

#[cfg(not(target_arch = "wasm32"))]
#[cold]
#[inline(never)]
fn note_unprefixed_headless_flag(argv: &[String], args: &Args) {
    static NOTED: std::sync::Once = std::sync::Once::new();
    let Some(flag) = unprefixed_headless_trigger(argv, args) else {
        return;
    };
    let stem = flag.strip_prefix("--").unwrap_or(flag);
    NOTED.call_once(|| {
        eprintln!(
            "rune: running headless because tooling flag {flag} was consumed (pass app flags after --, or use --rune-{stem})"
        );
    });
}

#[cfg(all(test, not(all(target_arch = "wasm32", not(feature = "tooling")))))]
#[path = "args/tests.rs"]
mod tests;
