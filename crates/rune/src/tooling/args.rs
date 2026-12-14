//! The tooling arguments: `Args` and its parser.

use super::*;

#[path = "args/options.rs"]
mod options;
#[path = "args/values.rs"]
mod values;

pub use options::is_headless;
pub(crate) use values::{Length, PreferPrefs, TreeTime};
#[cfg(any(feature = "tooling", feature = "devtools", all(debug_assertions, feature = "json"), test))]
pub(crate) use values::LivePrefs;
#[cfg(any(
    not(all(target_arch = "wasm32", not(feature = "tooling"))),
    feature = "devtools",
    all(debug_assertions, feature = "json"),
    test,
))]
pub(crate) use values::{parse_prefer, parse_size, parse_stage};
#[cfg(not(all(target_arch = "wasm32", not(feature = "tooling"))))]
pub(crate) use values::{
    mark_time, parse_font_smoothing, parse_scale, parse_scroll_bars, parse_text_scale,
    parse_tree_at, try_num,
};

#[cfg_attr(
    not(any(feature = "tooling", feature = "devtools", all(debug_assertions, feature = "json"), test)),
    allow(dead_code)
)]
#[derive(Clone, Default, Debug)]
pub struct Args {
    #[cfg(feature = "hot")]
    pub(crate) snap_on_patch: Option<PathBuf>,
    #[cfg(feature = "hot")]
    pub(crate) hot_control: Option<PathBuf>,
    pub snap: Option<PathBuf>,
    /// `--plan FILE.json|-`: capture a JSON array of playground snapshot specs in one process
    /// (`-` reads from stdin), reusing one app, font set, GPU device, renderer, and compositor.
    pub(crate) plan: Option<PathBuf>,
    pub scene: Option<String>,
    pub at: Option<f64>,
    pub size: Option<(f32, f32)>,
    /// `--stage WxH`: playground stage size in points; sizes the window around its columns.
    pub(crate) stage: Option<(f32, f32)>,
    pub scale: Option<f32>,
    pub theme: Option<String>,
    /// `--prefer LIST`: comma-separated accessibility preferences (`reduce-motion`,
    /// `reduce-transparency`, `increase-contrast`).
    pub(crate) prefer: PreferPrefs,
    /// `--text-scale N`: system text-size scale factor override (sanitised to `0.25..=5.0`).
    pub(crate) text_scale: Option<f32>,
    pub scroll_bars: Option<crate::ScrollBars>,
    pub font_smoothing: Option<crate::FontSmoothing>,
    pub script: Option<PathBuf>,
    pub frames: Option<usize>,
    pub start: f64,
    pub fps: f64,
    pub(crate) shutter: Option<Shutter>,
    pub(crate) video_fps: Option<f64>,
    pub(crate) seekable: bool,
    pub(crate) until_idle: Option<f64>,
    pub(crate) max_duration: Option<f64>,
    pub(crate) clip_out: Option<PathBuf>,
    pub(crate) stage_only: bool,
    pub(crate) json: bool,
    pub(crate) list_stories: Option<Option<PathBuf>>,
    pub out: Option<PathBuf>,
    pub tree: Option<PathBuf>,
    /// `--tree-at T1,T2,...`: additional virtual times (seconds or `mark:NAME±S`) to write
    /// `<tree>.<i>.json` at in one run.
    pub(crate) tree_at: Vec<TreeTime>,
    pub trace: Option<PathBuf>,
    /// Trace the native window's submission clock instead of a virtual headless clock.
    pub native: bool,
    /// Trace every element, keyed or not (paths name the unkeyed ones).
    pub trace_all: bool,
    pub strip: Option<PathBuf>,
    pub crops: Vec<[f32; 4]>,
    pub every: usize,
    pub cols: usize,
    pub list_scenes: bool,
    pub first_pixels: bool,
    pub window: Option<String>,
    pub list_windows: bool,
    /// Draw where macOS will put the traffic lights over headless frames, and report elements
    /// that overlap them.
    pub chrome_overlay: bool,
    /// Stream the dumped frames into ffmpeg, which writes this video.
    pub(crate) video: Option<PathBuf>,
    /// `--codec`, `--prores`, `--crf`, `--bitrate`: `--video` encoder and quality overrides.
    pub(crate) video_codec: Option<record::VideoCodec>,
    pub(crate) prores: Option<record::ProResProfile>,
    pub(crate) crf: Option<u8>,
    pub(crate) bitrate: Option<String>,
    /// How long to dump frames for, when `frames` isn't given.
    pub(crate) duration: Option<Length>,
    /// `--at mark:NAME±S` and `--start mark:NAME±S`: a script mark's time plus an offset.
    pub(crate) at_mark: Option<String>,
    pub(crate) start_mark: Option<String>,
    /// `--keys [CORNER]`: keycaps for script keys and chords over dumped frames.
    pub(crate) keys: Option<crate::input::keycaps::Corner>,
    /// `--keys-theme light|dark`; None (`auto`) follows the app's theme.
    pub(crate) keys_theme: Option<bool>,
    /// `--pointer`: a ripple where the script presses.
    pub(crate) pointer: bool,
    /// `--desktop BACKDROP`: every visible window composited at its frame over this image.
    pub(crate) desktop: Option<PathBuf>,
    /// `--playground [NAME]`: open the playground at launch, at the story named.
    pub(crate) playground: Option<Option<String>>,
    /// `--variant N|NAME`: the variant `--playground` opens its story on.
    pub(crate) variant: Option<String>,
    /// `--crop KEY`: crop pixel outputs to the element with this key or path; with `--playground`,
    /// on the stage unless `whole_window`.
    pub(crate) crop_key: Option<String>,
    /// `--whole-window`: snapshots include the playground chrome; keyed crops search the whole window.
    pub(crate) whole_window: bool,
    /// `--settle`: run up to 3 zero-dt passes (and wait on `App::settle_ready` when installed)
    /// before each captured `--snap`, `--tree`, `--video`, `--out`, `--strip`, or `--frames`
    /// frame so layout callbacks (`on_layout`, `on_layout_tx`, `on_screen_layout`,
    /// `on_drawn_layout`, `drawn_rect_into`, `on_visible`) and async updates settle before capture.
    pub(crate) settle: bool,
    /// `--html OUT.html`: write the scene as a static page (`tooling::html`).
    pub(crate) html: Option<PathBuf>,
    /// `--html-widths 360,640,1000`: the widths `--html` lays the page out at, each the
    /// narrowest its `@media` rules apply to.
    pub(crate) html_widths: Vec<f32>,
    /// `--html-template FILE`: the page `--html` fills at `<!-- rune:css -->` and `<!-- rune:body -->`.
    pub(crate) html_template: Option<PathBuf>,
    /// `--realtime`: a headless run waits for the wall clock to reach each frame's time and
    /// prints `rune-mark NAME T` as the script passes each mark, so a live server's replies and a
    /// harness's actions keep pace with its script. It stands in for a window, so `App::on_ready`
    /// runs after its first frame.
    pub(crate) realtime: bool,
    /// `--window-script FILE`: a real window replays the script's input on the wall clock from
    /// its first drawn frame, through the same `script_input` a headless run uses, and drops the
    /// system's pointer events while it does (`window::host::window_script`). Tooling, like
    /// `--script`: only a command-line argument turns it on.
    pub(crate) window_script: Option<PathBuf>,
    /// `--inspect-socket PATH`: experimental newline-delimited JSON-RPC 2.0 live inspector/input
    /// socket (`tooling::inspect_socket`), targeting a live window or an offscreen GPU headless
    /// host when paired with `--realtime`, `--duration`, or `--max-duration`.
    pub(crate) inspect_socket: Option<PathBuf>,
    /// `--inspect-background`: keep driven real windows non-activating in the background.
    #[cfg_attr(all(target_arch = "wasm32", not(feature = "tooling")), allow(dead_code))]
    pub(crate) inspect_background: bool,
    /// `--cpu-boot DIR`: also paint the `--snap` frame on the CPU (`render::cpu_boot`), on
    /// `--cpu-boot-threads N` threads (6 by default).
    pub(crate) cpu_boot: Option<PathBuf>,
    pub(crate) cpu_boot_threads: usize,
}

/// Whether this build reads Rune's developer flags from the process command line and starts
/// interaction timing from an ambient `OTEL_EXPORTER_OTLP_ENDPOINT`. Always on in debug builds,
/// and in release builds compiled with Rune's `tooling` (or `hot`) feature.
#[inline]
pub(crate) const fn dev_tooling_enabled() -> bool {
    cfg!(all(not(target_arch = "wasm32"), any(feature = "tooling", feature = "hot", all(debug_assertions, feature = "json"), test)))
}

#[cfg(not(target_arch = "wasm32"))]
fn process_argv() -> Vec<String> {
    decode_argv(std::env::args_os().skip(1))
}

#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
pub(crate) fn decode_argv(args: impl IntoIterator<Item = std::ffi::OsString>) -> Vec<String> {
    args.into_iter().map(|a| a.to_string_lossy().into_owned()).collect()
}

impl Args {
    /// Static metadata for every command-line flag Rune's tooling parser accepts in this build.
    ///
    /// Alias of [`crate::tooling::flags`].
    ///
    /// ```
    /// use rune::tooling::{Args, flags};
    ///
    /// assert_eq!(Args::flags(), flags());
    /// ```
    pub const fn flags() -> &'static [super::flags::FlagSpec] {
        super::flags::flags()
    }

    /// Default tooling arguments, with no flags active.
    pub(crate) fn defaults() -> Args {
        Args { fps: 60.0, every: 1, cols: 10, cpu_boot_threads: 6, ..Default::default() }
    }

    pub fn parse() -> Args {
        #[cfg(all(target_arch = "wasm32", not(feature = "tooling")))]
        {
            set_extra_args(Vec::new());
            Args::defaults()
        }
        #[cfg(not(all(target_arch = "wasm32", not(feature = "tooling"))))]
        {
            let (args, extra) = unwrap_parsed(Args::try_parse_process_split());
            EXTRA.set(extra).ok();
            args
        }
    }

    /// Parses `argv` (without the program name); unrecognised arguments become `extra_args`.
    ///
    /// On `wasm32` builds without the `tooling` feature, no CLI flags are parsed: every argument
    /// is latched into `extra_args` unchanged and default `Args` are returned without linking the
    /// CLI flag table or help text.
    pub fn parse_from(argv: Vec<String>) -> Args {
        #[cfg(all(target_arch = "wasm32", not(feature = "tooling")))]
        {
            set_extra_args(argv);
            Args::defaults()
        }
        #[cfg(not(all(target_arch = "wasm32", not(feature = "tooling"))))]
        {
            let (args, extra) = unwrap_parsed(Args::try_parse_from(argv));
            EXTRA.set(extra).ok();
            args
        }
    }

    /// Fallibly parses `argv` (without the program name), leaving `EXTRA` untouched.
    pub(crate) fn try_parse_from(argv: Vec<String>) -> Result<(Args, Vec<String>), StartError> {
        #[cfg(all(target_arch = "wasm32", not(feature = "tooling")))]
        {
            Ok((Args::defaults(), argv))
        }
        #[cfg(not(all(target_arch = "wasm32", not(feature = "tooling"))))]
        {
            Args::try_parse_split(argv)
        }
    }

    /// Fallibly parses the process command line, leaving `EXTRA` untouched.
    pub(crate) fn try_parse_process_split() -> Result<(Args, Vec<String>), StartError> {
        #[cfg(target_arch = "wasm32")]
        { Ok((Args::defaults(), Vec::new())) }
        #[cfg(not(target_arch = "wasm32"))]
        {
            let dev = dev_tooling_enabled();
            let (mut args, extra) = Args::try_parse_process_argv(process_argv(), dev)?;
            apply_inspect_env(
                &mut args,
                dev,
                std::env::var_os("RUNE_INSPECT_SOCKET").as_deref(),
                std::env::var_os("RUNE_INSPECT_BACKGROUND").as_deref(),
            )?;
            Ok((args, extra))
        }
    }

    /// The process's arguments, leaving `extra_args` unset so an app's own `App::args` can still
    /// set it.
    fn parse_process() -> Args {
        #[cfg(all(target_arch = "wasm32", not(feature = "tooling")))]
        {
            Args::defaults()
        }
        #[cfg(not(all(target_arch = "wasm32", not(feature = "tooling"))))]
        {
            unwrap_parsed(Args::try_parse_process_split()).0
        }
    }

    /// Splits a process command line into Rune's flags and app arguments. When `dev_tooling` is
    /// false (a release build without Rune's `tooling` or `hot` feature), Rune parses no process
    /// flags and leaves every argument untouched for the app (`extra_args`).
    #[cfg(all(test, not(all(target_arch = "wasm32", not(feature = "tooling")))))]
    pub(crate) fn parse_process_argv(argv: Vec<String>, dev_tooling: bool) -> (Args, Vec<String>) {
        Args::try_parse_process_argv(argv, dev_tooling)
            .unwrap_or_else(|e| panic!("unexpected tooling args error: {}", e.message()))
    }

    #[cfg(not(all(target_arch = "wasm32", not(feature = "tooling"))))]
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    pub(crate) fn try_parse_process_argv(argv: Vec<String>, dev_tooling: bool) -> Result<(Args, Vec<String>), StartError> {
        if dev_tooling {
            Args::try_parse_split(argv)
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
        let val = |i: &mut usize| -> Result<String, StartError> {
            *i += 1;
            argv.get(*i)
                .cloned()
                .ok_or_else(|| StartError::Headless(format!("{} needs a value", argv[*i - 1])))
        };
        let num_val = |s: &str| -> Result<f64, StartError> {
            try_num(s).map_err(StartError::Headless)
        };
        use super::flags::{FlagId, lookup_flag};
        while i < argv.len() {
            match lookup_flag(argv[i].as_str()) {
                #[cfg(feature = "hot")]
                Some(FlagId::Hot) => crate::hot::enable(),
                #[cfg(feature = "hot")]
                Some(FlagId::SnapOnPatch) => a.snap_on_patch = Some(val(&mut i)?.into()),
                #[cfg(feature = "hot")]
                Some(FlagId::HotControl) => a.hot_control = Some(val(&mut i)?.into()),
                Some(FlagId::Snap) => a.snap = Some(val(&mut i)?.into()),
                Some(FlagId::Plan) => a.plan = Some(val(&mut i)?.into()),
                Some(FlagId::Scene) => a.scene = Some(val(&mut i)?),
                Some(FlagId::Playground) => a.playground = Some(crate::playground::arg(&argv, &mut i)),
                Some(FlagId::Variant) => a.variant = Some(val(&mut i)?),
                Some(FlagId::WholeWindow) => a.whole_window = true,
                Some(FlagId::Settle) => a.settle = true,
                Some(FlagId::At) => {
                    let v = val(&mut i)?;
                    a.at_mark = mark_time(&v);
                    a.at = if a.at_mark.is_none() { Some(num_val(&v)?) } else { None };
                }
                Some(FlagId::Size) => a.size = Some(parse_size(&val(&mut i)?).map_err(StartError::Headless)?),
                Some(FlagId::Stage) => a.stage = Some(parse_stage(&val(&mut i)?).map_err(StartError::Headless)?),
                Some(FlagId::Scale) => a.scale = Some(parse_scale(&val(&mut i)?).map_err(StartError::Headless)?),
                Some(FlagId::Theme) => a.theme = Some(val(&mut i)?),
                Some(FlagId::Prefer) => a.prefer = parse_prefer(&val(&mut i)?).map_err(StartError::Headless)?,
                Some(FlagId::TextScale) => a.text_scale = Some(parse_text_scale(&val(&mut i)?).map_err(StartError::Headless)?),
                Some(FlagId::ScrollBars) => a.scroll_bars = Some(parse_scroll_bars(&val(&mut i)?).map_err(StartError::Headless)?),
                Some(FlagId::FontSmoothing) => a.font_smoothing = Some(parse_font_smoothing(&val(&mut i)?).map_err(StartError::Headless)?),
                Some(FlagId::Script) => a.script = Some(val(&mut i)?.into()),
                Some(FlagId::Frames) => a.frames = Some(num_val(&val(&mut i)?)? as usize),
                Some(FlagId::Start) => {
                    let v = val(&mut i)?;
                    a.start_mark = mark_time(&v);
                    if a.start_mark.is_none() { a.start = num_val(&v)?; }
                }
                Some(FlagId::Fps) => a.fps = num_val(&val(&mut i)?)?,
                Some(FlagId::Shutter) => a.shutter = Some(Shutter::parse(&val(&mut i)?).map_err(StartError::Headless)?),
                Some(FlagId::VideoFps) => a.video_fps = Some(num_val(&val(&mut i)?)?),
                Some(FlagId::Seekable) => a.seekable = true,
                Some(FlagId::UntilIdle) => a.until_idle = Some(num_val(&val(&mut i)?)?),
                Some(FlagId::MaxDuration) => a.max_duration = Some(num_val(&val(&mut i)?)?),
                Some(FlagId::ClipOut) => a.clip_out = Some(val(&mut i)?.into()),
                Some(FlagId::StageOnly) => a.stage_only = true,
                Some(FlagId::Json) => a.json = true,
                Some(FlagId::ListStories) => a.list_stories = Some(crate::playground::arg(&argv, &mut i).map(Into::into)),
                Some(FlagId::Out) => a.out = Some(val(&mut i)?.into()),
                Some(FlagId::Video) => a.video = Some(val(&mut i)?.into()),
                Some(FlagId::Codec) => a.video_codec = Some(record::parse_video_codec(&val(&mut i)?).map_err(StartError::Headless)?),
                Some(FlagId::Prores) => a.prores = Some(record::parse_prores_profile(&val(&mut i)?).map_err(StartError::Headless)?),
                Some(FlagId::Crf) => a.crf = Some(record::parse_crf(&val(&mut i)?).map_err(StartError::Headless)?),
                Some(FlagId::Bitrate) => a.bitrate = Some(record::parse_bitrate(&val(&mut i)?).map_err(StartError::Headless)?),
                Some(FlagId::Duration) => {
                    let v = val(&mut i)?;
                    a.duration = Some(if v == "auto" { Length::Auto } else { Length::Seconds(num_val(&v)?) });
                }
                Some(FlagId::Keys) => {
                    let corner = argv.get(i + 1).and_then(|v| crate::input::keycaps::Corner::parse(v));
                    if corner.is_some() { i += 1; }
                    a.keys = Some(corner.unwrap_or_default());
                }
                Some(FlagId::KeysTheme) => {
                    let v = val(&mut i)?;
                    a.keys_theme = crate::input::keycaps::parse_theme(&v)
                        .ok_or_else(|| StartError::Headless("--keys-theme is auto, light or dark".into()))?;
                }
                Some(FlagId::Pointer) => a.pointer = true,
                Some(FlagId::Desktop) => a.desktop = Some(val(&mut i)?.into()),
                Some(FlagId::Tree) => a.tree = Some(val(&mut i)?.into()),
                Some(FlagId::TreeAt) => a.tree_at = parse_tree_at(&val(&mut i)?).map_err(StartError::Headless)?,
                Some(FlagId::Html) => a.html = Some(val(&mut i)?.into()),
                Some(FlagId::HtmlTemplate) => a.html_template = Some(val(&mut i)?.into()),
                Some(FlagId::HtmlWidths) => {
                    let v = val(&mut i)?;
                    a.html_widths = v.split(',')
                        .map(|w| values::positive(w).ok_or_else(|| StartError::Headless(format!("--html-widths is a list of widths above 0: {v}"))))
                        .collect::<Result<_, _>>()?;
                }
                Some(FlagId::Trace) => a.trace = Some(val(&mut i)?.into()),
                Some(FlagId::Native) => a.native = true,
                Some(FlagId::Realtime) => a.realtime = true,
                Some(FlagId::WindowScript) => a.window_script = Some(val(&mut i)?.into()),
                Some(FlagId::InspectSocket) => a.inspect_socket = Some(val(&mut i)?.into()),
                Some(FlagId::InspectBackground) => a.inspect_background = true,
                Some(FlagId::TraceAll) => a.trace_all = true,
                Some(FlagId::Strip) => a.strip = Some(val(&mut i)?.into()),
                Some(FlagId::Crop) => {
                    let v = val(&mut i)?;
                    match v.split(',').map(|s| s.trim().parse::<f32>()).collect::<Result<Vec<_>, _>>() {
                        Ok(r) if r.len() == 4 => a.crops.push([r[0], r[1], r[2], r[3]]),
                        _ if v.contains(',') => return Err(StartError::Headless("--crop is x,y,w,h in points, or an element's key or path".into())),
                        _ => a.crop_key = Some(v),
                    }
                }
                Some(FlagId::Cols) => a.cols = (num_val(&val(&mut i)?)? as usize).max(1),
                Some(FlagId::Every) => a.every = (num_val(&val(&mut i)?)? as usize).max(1),
                Some(FlagId::ListScenes) => a.list_scenes = true,
                Some(FlagId::FirstPixels) => a.first_pixels = true,
                Some(FlagId::Window) => a.window = Some(val(&mut i)?),
                Some(FlagId::ListWindows) => a.list_windows = true,
                Some(FlagId::Chrome) => a.chrome_overlay = true,
                Some(FlagId::CpuBoot) => a.cpu_boot = Some(val(&mut i)?.into()),
                Some(FlagId::CpuBootThreads) => a.cpu_boot_threads = (num_val(&val(&mut i)?)? as usize).max(1),
                Some(FlagId::Help) => return Err(StartError::Help),
                None => {
                    #[cfg(not(feature = "hot"))]
                    if matches!(argv[i].as_str(), "--hot" | "--snap-on-patch" | "--hot-control") {
                        return Err(StartError::Headless("live editing requires the rune/hot feature; use scripts/rune-dev".into()));
                    }
                    extra.push(argv[i].clone());
                }
            }
            i += 1;
        }
        a.validate().map_err(|e| StartError::Headless(e.into()))?;
        // Parsed here, before any window opens: an unreadable or malformed file ends the run now.
        #[cfg(any(feature = "tooling", feature = "hot", all(debug_assertions, feature = "json"), test))]
        if a.window_script.is_some() {
            super::try_read_window_script(&a).map_err(StartError::Headless)?;
        }
        Ok((a, extra))
    }
}

pub use rune_core::handoff::{RELAUNCH_DROPS, without_relaunch_drops};

/// Applies opt-in `RUNE_INSPECT_SOCKET` and `RUNE_INSPECT_BACKGROUND` environment variables when
/// `dev_tooling` is enabled. Strictly a no-op in non-tooling release builds.
#[cfg(not(all(target_arch = "wasm32", not(feature = "tooling"))))]
#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
pub(crate) fn apply_inspect_env(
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
pub(super) static HELP: std::sync::LazyLock<String> = std::sync::LazyLock::new(super::flags::help_text);

#[cfg(not(all(target_arch = "wasm32", not(feature = "tooling"))))]
pub(super) fn unwrap_parsed<T>(result: Result<T, StartError>) -> T {
    match result {
        Ok(value) => value,
        Err(StartError::Help) => {
            eprintln!("{}", *HELP);
            exit_process(0, "--help")
        }
        Err(error) => die(&error.message()),
    }
}

pub(crate) fn die(msg: &str) -> ! {
    eprintln!("{msg}");
    exit_process(2, msg)
}

#[cfg(test)]
thread_local! {
    static ALLOW_PROCESS_EXIT: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// Temporarily lets [`exit_process`] call `std::process::exit` on the current test thread.
///
/// Only explicit child-process exit-code test entry points enter this guard so an inherited
/// environment variable can never cause unrelated in-process unit tests to terminate the runner.
#[cfg(test)]
#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
pub(crate) fn with_process_exit_allowed<R>(f: impl FnOnce() -> R) -> R {
    struct Guard(bool);
    impl Drop for Guard {
        fn drop(&mut self) {
            ALLOW_PROCESS_EXIT.with(|flag| flag.set(self.0));
        }
    }
    let prev = ALLOW_PROCESS_EXIT.with(|flag| flag.replace(true));
    let _guard = Guard(prev);
    f()
}

#[cfg(test)]
fn exit_process(code: i32, msg: &str) -> ! {
    if ALLOW_PROCESS_EXIT.with(std::cell::Cell::get) {
        std::process::exit(code);
    }
    panic!("tooling args exit({code}): {msg}")
}

#[cfg(not(test))]
fn exit_process(code: i32, _msg: &str) -> ! {
    std::process::exit(code)
}
