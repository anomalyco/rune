//! The tooling arguments: `Args` and its parser.

use super::*;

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
    pub(crate) inspect_background: bool,
    /// `--cpu-boot DIR`: also paint the `--snap` frame on the CPU (`render::cpu_boot`), on
    /// `--cpu-boot-threads N` threads (6 by default).
    pub(crate) cpu_boot: Option<PathBuf>,
    pub(crate) cpu_boot_threads: usize,
}

/// Accessibility preference overrides supplied via `--prefer` or a `{"prefer": {...}}` script
/// event. `None` leaves the runtime's current value (default `false`, or an active `RUNE_*`
/// capture preset) untouched.
#[derive(Clone, Copy, Default, Debug, PartialEq, Eq)]
pub(crate) struct PreferPrefs {
    pub(crate) reduce_motion: Option<bool>,
    pub(crate) reduce_transparency: Option<bool>,
    pub(crate) increase_contrast: Option<bool>,
}

impl PreferPrefs {
    /// Returns `self` with any unset fields filled from `fallback`.
    pub(crate) fn merge(self, fallback: Self) -> Self {
        Self {
            reduce_motion: self.reduce_motion.or(fallback.reduce_motion),
            reduce_transparency: self.reduce_transparency.or(fallback.reduce_transparency),
            increase_contrast: self.increase_contrast.or(fallback.increase_contrast),
        }
    }

    /// Applies each `Some` preference onto `rt` through its normal host setters.
    pub(crate) fn apply_to(self, rt: &mut RuntimeCore) {
        if let Some(v) = self.reduce_motion { rt.set_system_reduced_motion(v); }
        if let Some(v) = self.reduce_transparency { rt.set_system_reduced_transparency(v); }
        if let Some(v) = self.increase_contrast { rt.set_system_increased_contrast(v); }
    }
}

/// Live host accessibility overrides changed mid-run by script events so windows opened later in
/// the same headless run inherit them.
#[derive(Clone, Copy, Default, Debug, PartialEq)]
pub(crate) struct LivePrefs {
    pub(crate) prefer: PreferPrefs,
    pub(crate) text_scale: Option<f32>,
}

impl LivePrefs {
    pub(crate) fn from_prefer(prefer: PreferPrefs) -> Self {
        Self { prefer, text_scale: None }
    }

    pub(crate) fn from_text_scale(scale: f32) -> Self {
        Self { prefer: PreferPrefs::default(), text_scale: Some(scale) }
    }

    pub(crate) fn merge_from(&mut self, patch: Self) {
        self.prefer = patch.prefer.merge(self.prefer);
        if patch.text_scale.is_some() {
            self.text_scale = patch.text_scale;
        }
    }

    pub(crate) fn apply_to(self, rt: &mut RuntimeCore) {
        self.prefer.apply_to(rt);
        if let Some(scale) = self.text_scale {
            rt.set_system_text_scale(scale);
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum Length {
    Seconds(f64),
    /// To the script's `end` mark, or one second after its last event.
    Auto,
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) enum TreeTime {
    Seconds(f64),
    Mark(String),
}

/// Retain the whole expression until the script is loaded: a mark's name can end in `-1`.
pub(crate) fn mark_time(v: &str) -> Option<String> {
    v.strip_prefix("mark:").map(str::to_owned)
}

/// Whether this build reads Rune's developer flags from the process command line and starts
/// interaction timing from an ambient `OTEL_EXPORTER_OTLP_ENDPOINT`. Always on in debug builds,
/// and in release builds compiled with Rune's `tooling` (or `hot`) feature.
#[inline]
pub(crate) const fn dev_tooling_enabled() -> bool {
    cfg!(all(not(target_arch = "wasm32"), any(feature = "tooling", feature = "hot", debug_assertions)))
}

#[cfg(target_arch = "wasm32")]
pub(crate) fn set_extra_args(argv: Vec<String>) {
    EXTRA.set(argv).ok();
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
        let (args, extra) = unwrap_parsed(Args::try_parse_process_split());
        EXTRA.set(extra).ok();
        args
    }

    /// Parses `argv` (without the program name); unrecognised arguments become `extra_args`.
    pub fn parse_from(argv: Vec<String>) -> Args {
        let (args, extra) = unwrap_parsed(Args::try_parse_from(argv));
        EXTRA.set(extra).ok();
        args
    }

    /// Fallibly parses `argv` (without the program name), leaving `EXTRA` untouched.
    pub(crate) fn try_parse_from(argv: Vec<String>) -> Result<(Args, Vec<String>), StartError> {
        Args::try_parse_split(argv)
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
        unwrap_parsed(Args::try_parse_process_split()).0
    }

    /// Splits a process command line into Rune's flags and app arguments. When `dev_tooling` is
    /// false (a release build without Rune's `tooling` or `hot` feature), Rune parses no process
    /// flags and leaves every argument untouched for the app (`extra_args`).
    #[cfg(test)]
    pub(crate) fn parse_process_argv(argv: Vec<String>, dev_tooling: bool) -> (Args, Vec<String>) {
        unwrap_parsed(Args::try_parse_process_argv(argv, dev_tooling))
    }

    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    pub(crate) fn try_parse_process_argv(argv: Vec<String>, dev_tooling: bool) -> Result<(Args, Vec<String>), StartError> {
        if dev_tooling {
            Args::try_parse_split(argv)
        } else {
            Ok((Args::defaults(), argv))
        }
    }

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
                        .map(|w| positive(w).ok_or_else(|| StartError::Headless(format!("--html-widths is a list of widths above 0: {v}"))))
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
        #[cfg(any(feature = "tooling", feature = "hot", debug_assertions, test))]
        if a.window_script.is_some() {
            super::try_read_window_script(&a).map_err(StartError::Headless)?;
        }
        Ok((a, extra))
    }

    pub(crate) fn validate(&self) -> Result<(), &'static str> {
        if self.plan.as_ref().is_some_and(|p| p.as_os_str().is_empty()) {
            return Err("--plan needs a non-empty file path or - for stdin");
        }
        if self.plan.is_some() && (self.playground.is_some() || self.variant.is_some()) {
            return Err("--plan specifies story and variant per shot; drop --playground and --variant");
        }
        #[cfg(feature = "hot")]
        let plan_hot_conflict = self.snap_on_patch.is_some() || self.hot_control.is_some();
        #[cfg(not(feature = "hot"))]
        let plan_hot_conflict = false;
        if self.plan.is_some()
            && (self.snap.is_some() || self.video.is_some() || self.out.is_some() || self.strip.is_some()
                || self.tree.is_some() || self.trace.is_some() || self.html.is_some() || self.desktop.is_some()
                || self.script.is_some() || self.clip_out.is_some() || self.list_scenes || self.list_stories.is_some()
                || self.list_windows || self.first_pixels || self.frames.is_some() || self.duration.is_some()
                || self.until_idle.is_some() || self.max_duration.is_some() || self.at_mark.is_some() || self.start_mark.is_some()
                || self.native || self.realtime || self.inspect_socket.is_some() || self.shutter.is_some()
                || self.video_codec.is_some() || self.prores.is_some() || self.crf.is_some() || self.bitrate.is_some()
                || plan_hot_conflict)
        {
            return Err("--plan cannot be combined with single-run capture, script, or listing flags");
        }
        if self.plan.is_some() && self.at.is_some_and(|t| !t.is_finite() || t < 0.0) {
            return Err("--at must be finite and non-negative");
        }
        if self.plan.is_some() && self.theme.as_deref().is_some_and(|t| !matches!(t, "dark" | "light")) {
            return Err("--theme is dark or light");
        }
        if self.variant.is_some() && self.playground.is_none() { return Err("--variant needs --playground"); }
        if self.stage.is_some() && self.playground.is_none() && self.plan.is_none() { return Err("--stage needs --playground"); }
        if self.stage.is_some() && self.size.is_some() { return Err("--stage conflicts with --size"); }
        if self.stage.is_some_and(|(w, h)| !w.is_finite() || !h.is_finite() || w <= 0.0 || h <= 0.0) {
            return Err("--stage must be finite and above zero");
        }
        if self.text_scale.is_some_and(|v| !v.is_finite() || v <= 0.0) {
            return Err("--text-scale must be finite and above zero");
        }
        let pixels = self.snap.is_some() || self.video.is_some() || self.out.is_some() || self.strip.is_some() || self.plan.is_some();
        let frame_range = self.frames.is_some() || self.duration.is_some() || self.until_idle.is_some() || self.max_duration.is_some();
        let crop_target = pixels || frame_range;
        if self.crop_key.is_some() && !crop_target { return Err("--crop KEY needs --snap, --video, --out, --strip or a frame range"); }
        if self.whole_window && !crop_target { return Err("--whole-window needs --snap, --video, --out, --strip or a frame range"); }
        if self.stage_only && (self.playground.is_none() || !crop_target) { return Err("--stage-only needs --playground and pixel output"); }
        if self.stage_only && self.whole_window { return Err("--stage-only conflicts with --whole-window"); }
        if !self.fps.is_finite() || self.fps <= 0.0 { return Err("--fps must be finite and above zero"); }
        if self.shutter.is_some_and(|s| s.validate().is_err()) { return Err("--shutter expects N or N:ANGLE (samples in 1..=64, angle in (0, 360])"); }
        if self.video_fps.is_some_and(|v| !v.is_finite() || v <= 0.0) { return Err("--video-fps must be finite and above zero"); }
        if (self.seekable || self.video_fps.is_some()) && self.video.is_none() { return Err("--seekable and --video-fps need --video"); }
        if (self.video_codec.is_some() || self.prores.is_some() || self.crf.is_some() || self.bitrate.is_some()) && self.video.is_none() { return Err("--codec, --prores, --crf and --bitrate need --video"); }
        if self.crf.is_some() && self.bitrate.is_some() { return Err("--crf cannot be combined with --bitrate"); }
        if self.video_codec.is_some() && self.prores.is_some() { return Err("--codec cannot be combined with --prores"); }
        if self.until_idle.is_some_and(|v| !v.is_finite() || v < 0.0) { return Err("--until-idle must be finite and non-negative"); }
        if self.max_duration.is_some_and(|v| !v.is_finite() || v <= 0.0) { return Err("--max-duration must be finite and above zero"); }
        if self.native && (self.until_idle.is_some() || self.max_duration.is_some() || self.clip_out.is_some() || self.shutter.is_some()) { return Err("clip capture and shutter flags require a headless run"); }
        if self.desktop.is_some() && (self.crop_key.is_some() || self.stage_only || self.until_idle.is_some() || self.clip_out.is_some() || self.list_stories.is_some() || self.shutter.is_some()) { return Err("keyed crop, idle stop, clip metadata, shutter and story listing require a single-window capture; drop --desktop"); }
        let settle_target = pixels || self.tree.is_some() || self.frames.is_some();
        if self.settle && !settle_target { return Err("--settle needs --snap, --tree, --video, --out, --strip or --frames"); }
        if !self.tree_at.is_empty() && self.tree.is_none() { return Err("--tree-at needs --tree"); }
        if self.cpu_boot.is_some() && self.snap.is_none() { return Err("--cpu-boot needs --snap"); }
        if self.window_script.is_some() && self.headless() { return Err("--window-script replays in a real window: it does not combine with a headless run (--script, --snap, --tree, ...)"); }
        if self.inspect_background && self.inspect_socket.is_none() { return Err("--inspect-background requires --inspect-socket"); }
        if self.inspect_socket.as_ref().is_some_and(|p| p.as_os_str().is_empty()) { return Err("--inspect-socket needs a non-empty socket path"); }
        if self.inspect_socket.is_some() {
            #[cfg(feature = "hot")]
            let inspect_hot_conflict = self.snap_on_patch.is_some() || self.hot_control.is_some();
            #[cfg(not(feature = "hot"))]
            let inspect_hot_conflict = false;
            if self.realtime && self.native {
                return Err("--inspect-socket cannot combine --realtime with --native");
            }
            if self.duration == Some(Length::Auto) {
                return Err("--inspect-socket with --duration requires a numeric duration in seconds, not auto");
            }
            if let Some(Length::Seconds(d)) = self.duration
                && (!d.is_finite() || d <= 0.0)
            {
                return Err("--duration with --inspect-socket must be finite and above zero");
            }
            if self.desktop.is_some() {
                return Err("--inspect-socket cannot combine with --desktop backdrop capture (use --realtime --inspect-socket for multi-window headless inspect with cross-window input)");
            }
            if self.snap.is_some()
                || self.plan.is_some()
                || self.tree.is_some()
                || self.html.is_some()
                || (!self.native && (self.script.is_some() || self.trace.is_some() || self.frames.is_some() || self.out.is_some()))
                || self.video.is_some()
                || self.strip.is_some()
                || self.list_scenes
                || self.list_stories.is_some()
                || self.until_idle.is_some()
                || self.clip_out.is_some()
                || self.first_pixels
                || self.list_windows
                || self.shutter.is_some()
                || inspect_hot_conflict
            {
                return Err("--inspect-socket cannot combine with one-shot capture, script, export, or listing flags (use --realtime, --duration, or --max-duration for headless mode)");
            }
        }
        Ok(())
    }

    pub(crate) fn apply_accessibility_preferences(&self, rt: &mut RuntimeCore) {
        self.prefer.apply_to(rt);
        if let Some(scale) = self.text_scale {
            rt.set_system_text_scale(scale);
        }
    }

    pub(crate) fn apply_accessibility_preferences_with(&self, fallback: &Args, rt: &mut RuntimeCore) {
        self.prefer.merge(fallback.prefer).apply_to(rt);
        if let Some(scale) = self.text_scale.or(fallback.text_scale) {
            rt.set_system_text_scale(scale);
        }
    }

    pub(crate) fn video_rate(&self) -> f64 { self.video_fps.unwrap_or(self.fps) }

    pub(crate) fn capture_crop_requested(&self) -> bool { self.crop_key.is_some() || self.stage_only }

    /// Whether `--inspect-socket` runs against an offscreen GPU headless host rather than a live
    /// OS window.
    pub(crate) fn headless_inspect_socket(&self) -> bool {
        self.inspect_socket.is_some() && self.headless()
    }

    pub fn headless(&self) -> bool {
        #[cfg(feature = "hot")]
        if self.snap_on_patch.is_some() { return true; }
        self.snap.is_some()
            || self.plan.is_some()
            || self.tree.is_some()
            || self.html.is_some()
            || (!self.native
                && (self.script.is_some() || self.trace.is_some() || self.frames.is_some() || self.duration.is_some() || self.out.is_some()))
            || self.video.is_some()
            || self.strip.is_some()
            || self.list_scenes
            || self.list_stories.is_some()
            || self.until_idle.is_some()
            || self.max_duration.is_some()
            || self.clip_out.is_some()
            || self.first_pixels
            || self.list_windows
            || self.desktop.is_some()
            || (self.inspect_socket.is_some() && self.realtime && !self.native)
    }
}

/// The flags an app started again never carries over, each with its value (the next argument, or
/// after `=`): they drive input or act for the person, so a relaunch (`Tx::relaunch`, an updater's
/// restart) takes the real pointer and keys instead of repeating them. Flags that isolate a run
/// (`--harness-writes`, `--dirs-root`) or trace it stay. A program that restarts the app itself
/// strips them with [`without_relaunch_drops`] rather than keeping its own list.
pub const RELAUNCH_DROPS: &[&str] = &["--window-script", "--inspect-socket"];

/// `args` without each [`RELAUNCH_DROPS`] flag and its value, given as `--flag VALUE` or
/// `--flag=VALUE`, wherever it stands (a bare `--` ends nothing, as Rune's parser reads it). Every
/// other argument stays, byte for byte and in order.
pub fn without_relaunch_drops(args: Vec<std::ffi::OsString>) -> Vec<std::ffi::OsString> {
    let mut out = Vec::with_capacity(args.len());
    let mut it = args.into_iter();
    while let Some(a) = it.next() {
        if RELAUNCH_DROPS.iter().any(|f| a == *f) { it.next(); continue; }
        if a == "--inspect-background" { continue; }
        if a.to_str().is_some_and(|a| RELAUNCH_DROPS.iter().any(|f| a.strip_prefix(f).is_some_and(|rest| rest.starts_with('=')))) { continue; }
        out.push(a);
    }
    out
}

/// Applies opt-in `RUNE_INSPECT_SOCKET` and `RUNE_INSPECT_BACKGROUND` environment variables when
/// `dev_tooling` is enabled. Strictly a no-op in non-tooling release builds.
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

/// Whether this process runs headless: its arguments ask for an offscreen render, a scripted
/// run, a trace or a listing rather than a window, as `Args::headless` decides. Parsed from the
/// process's arguments once, so it answers before `run` (to skip a tray, global shortcuts or
/// network work in a scripted run, say), with `--help` and a malformed flag handled as `run`
/// handles them. In a release build without Rune's `tooling` feature, process arguments are not
/// parsed and this returns `false`. An app that passes `App::args` asks
/// `Args::parse_from(..).headless()` instead.
pub fn is_headless() -> bool {
    static HEADLESS: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    let headless = *HEADLESS.get_or_init(|| Args::parse_process().headless());
    if headless {
        crate::audio::set_headless_audio(true);
    }
    headless
}

/// The tooling help, generated from the same flag table the parser reads
/// ([`super::flags::help_text`]), so help and flags can't drift.
pub(super) static HELP: std::sync::LazyLock<String> = std::sync::LazyLock::new(super::flags::help_text);

pub(super) fn unwrap_parsed<T>(result: Result<T, StartError>) -> T {
    match result {
        Ok(value) => value,
        Err(StartError::Help) => {
            eprintln!("{}", *HELP);
            std::process::exit(0);
        }
        Err(error) => die(&error.message()),
    }
}

pub(crate) fn die(msg: &str) -> ! {
    eprintln!("{msg}");
    std::process::exit(2)
}

pub(crate) fn try_num(s: &str) -> Result<f64, String> {
    s.trim().parse().map_err(|_| format!("not a number: {s}"))
}

fn positive(s: &str) -> Option<f32> {
    s.trim().parse::<f32>().ok().filter(|v| v.is_finite() && *v > 0.0)
}

/// `--tree-at T1,T2,...`, non-negative seconds or `mark:NAME[+-S]`.
pub(crate) fn parse_tree_at(v: &str) -> Result<Vec<TreeTime>, String> {
    let mut out = Vec::new();
    for raw in v.split(',') {
        let part = raw.trim();
        if part.is_empty() {
            return Err(format!("--tree-at needs comma-separated times or mark:NAME[+-S]: {v}"));
        }
        if let Some(mark) = mark_time(part) {
            if mark.is_empty() {
                return Err(format!("--tree-at mark needs a name: {v}"));
            }
            out.push(TreeTime::Mark(mark));
        } else {
            let t = part
                .parse::<f64>()
                .ok()
                .filter(|t| t.is_finite() && *t >= 0.0)
                .ok_or_else(|| format!("--tree-at times must be non-negative seconds or mark:NAME[+-S]: {v}"))?;
            out.push(TreeTime::Seconds(t));
        }
    }
    Ok(out)
}

fn parse_dimensions(flag: &str, v: &str) -> Result<(f32, f32), String> {
    v.split_once('x').and_then(|(w, h)| Some((positive(w)?, positive(h)?)))
        .ok_or_else(|| format!("{flag} is WxH, both above 0: {v}"))
}

/// `--size WxH`, in points.
pub(crate) fn parse_size(v: &str) -> Result<(f32, f32), String> {
    parse_dimensions("--size", v)
}

/// `--stage WxH`, in points.
pub(crate) fn parse_stage(v: &str) -> Result<(f32, f32), String> {
    parse_dimensions("--stage", v)
}

pub(crate) fn parse_scale(v: &str) -> Result<f32, String> {
    positive(v).ok_or_else(|| format!("--scale is a number above 0: {v}"))
}

/// `--prefer reduce-motion,reduce-transparency,increase-contrast` (any non-empty comma-separated subset).
pub(crate) fn parse_prefer(v: &str) -> Result<PreferPrefs, String> {
    let mut out = PreferPrefs::default();
    for raw in v.split(',') {
        match raw.trim() {
            "reduce-motion" => out.reduce_motion = Some(true),
            "reduce-transparency" => out.reduce_transparency = Some(true),
            "increase-contrast" => out.increase_contrast = Some(true),
            "" => return Err(format!(
                "--prefer needs comma-separated preferences (reduce-motion, reduce-transparency, increase-contrast): {v:?}"
            )),
            other => return Err(format!(
                "unknown --prefer value {other:?}; expected reduce-motion, reduce-transparency, or increase-contrast"
            )),
        }
    }
    Ok(out)
}

/// `--text-scale N`: finite positive factor, clamped to the host `0.25..=5.0` range.
pub(crate) fn parse_text_scale(v: &str) -> Result<f32, String> {
    v.trim()
        .parse::<f32>()
        .ok()
        .and_then(crate::platform::text_scale::sanitize)
        .ok_or_else(|| format!("--text-scale must be a finite number above 0: {v}"))
}

pub(crate) fn parse_scroll_bars(v: &str) -> Result<crate::ScrollBars, String> {
    match v.trim() {
        "always" => Ok(crate::ScrollBars::Always),
        "when-scrolling" => Ok(crate::ScrollBars::WhenScrolling),
        "automatic" | "auto" => Ok(crate::ScrollBars::Automatic),
        _ => Err(format!("--scroll-bars is when-scrolling, always or automatic: {v}")),
    }
}

pub(crate) fn parse_font_smoothing(v: &str) -> Result<crate::FontSmoothing, String> {
    use crate::FontSmoothing as Fs;
    const TABLE: &[(&str, Fs)] = &[
        ("on", Fs::On), ("off", Fs::Off), ("windfoil", Fs::Windfoil),
        ("windfoil-chromium", Fs::WindfoilChromium), ("windfoilchromium", Fs::WindfoilChromium),
        ("windfoil-rgb", Fs::WindfoilRgb), ("windfoilrgb", Fs::WindfoilRgb),
        ("slug", Fs::Slug), ("hinted-gpu", Fs::HintedGpu), ("hintedgpu", Fs::HintedGpu),
        ("hinted", Fs::Hinted), ("direct-write", Fs::DirectWrite), ("directwrite", Fs::DirectWrite),
        ("clear-type", Fs::ClearType), ("cleartype", Fs::ClearType),
    ];
    let s = v.trim();
    TABLE
        .iter()
        .find_map(|&(name, mode)| s.eq_ignore_ascii_case(name).then_some(mode))
        .ok_or_else(|| {
            format!(
                "--font-smoothing is on, off, windfoil, windfoil-chromium, windfoil-rgb, slug, hinted-gpu, hinted, direct-write or clear-type: {v}"
            )
        })
}
