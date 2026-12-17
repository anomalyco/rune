//! Parsed tooling arguments and their plain-data field types.
//!
//! Lives in `crate::app` so `app`, `window`, `overlay`, and platform hosts read [`Args`] without
//! importing `crate::tooling`; the CLI flag parser and validation stay in `crate::tooling::args`.

use std::path::PathBuf;

#[doc(hidden)] pub use rune_el::runtime_pods::app::PreferPrefs;

#[cfg_attr(
    any(
        all(target_arch = "wasm32", not(feature = "tooling")),
        not(any(feature = "tooling", feature = "devtools", test, feature = "test-hooks")),
    ),
    allow(dead_code)
)]
#[derive(Clone, Copy, Debug, PartialEq)]
#[doc(hidden)] pub enum Length {
    Seconds(f64),
    /// To the script's `end` mark, or one second after its last event.
    Auto,
}

#[cfg_attr(
    any(
        all(target_arch = "wasm32", not(feature = "tooling")),
        not(any(feature = "tooling", feature = "devtools", test, feature = "test-hooks")),
    ),
    allow(dead_code)
)]
#[derive(Clone, Debug, PartialEq)]
#[doc(hidden)] pub enum TreeTime {
    Seconds(f64),
    Mark(String),
}

/// Explicit video codec override passed via `--codec`.
#[cfg_attr(
    any(
        all(target_arch = "wasm32", not(feature = "tooling")),
        not(any(feature = "tooling", feature = "devtools", test, feature = "test-hooks")),
    ),
    allow(dead_code)
)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)] pub enum VideoCodec {
    /// H.264 (`libx264`).
    H264,
    /// HEVC / H.265 (`libx265`, Main 10 when source exceeds 8 bits, `-tag:v hvc1`).
    Hevc,
}

/// Apple ProRes profile override passed via `--prores` for `.mov` output.
#[cfg_attr(
    any(
        all(target_arch = "wasm32", not(feature = "tooling")),
        not(any(feature = "tooling", feature = "devtools", test, feature = "test-hooks")),
    ),
    allow(dead_code)
)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)] pub enum ProResProfile {
    /// ProRes 422 HQ (`-profile:v hq`, `yuv422p10le`).
    Hq422,
    /// ProRes 4444 (`-profile:v 4444`, `yuva444p10le`, 10-bit + alpha).
    ProRes4444,
    /// ProRes 4444 XQ (`-profile:v 5`, highest-depth 4:4:4:4 + alpha).
    ProRes4444Xq,
}

/// Maximum number of temporal subframes per captured frame for `--shutter` / [`Shutter`].
pub const MAX_SHUTTER_SAMPLES: u32 = 64;

/// Default film-style shutter angle in degrees (`180°`, half the frame interval).
pub const DEFAULT_SHUTTER_ANGLE: f64 = 180.0;

/// Temporal supersampling (motion blur) shutter configuration for headless capture and
/// [`crate::tooling::HeadlessStepper`].
///
/// When `samples == 1` (the default), headless capture takes the single-sample path with zero
/// overhead and identical output. When `samples > 1`, each captured frame renders `samples`
/// subframes spread across its exposure window `(angle / 360.0) / fps`, accumulates them in
/// linear light (`f32`), divides by `samples`, and delivers only the averaged frame.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Shutter {
    /// Number of temporal subframes rendered per captured frame (`1..=64`).
    pub samples: u32,
    /// Shutter angle in degrees (`(0.0, 360.0]`; default `180.0`, film-style half-frame exposure).
    pub angle: f64,
}

// `Shutter::parse` error messages, outlined off the parse path; `spec_shape_err` serves both
// malformed-shape branches.
#[cold]
#[inline(never)]
fn spec_shape_err(spec: &str) -> String {
    format!(
        "--shutter expects N or N:ANGLE (samples in 1..={MAX_SHUTTER_SAMPLES}, angle in (0, 360]): {spec}"
    )
}

#[cold]
#[inline(never)]
fn samples_parse_err(spec: &str) -> String {
    format!("--shutter expects an integer sample count in 1..={MAX_SHUTTER_SAMPLES}, got {spec:?}")
}

#[cold]
#[inline(never)]
fn angle_parse_err(spec: &str) -> String {
    format!("--shutter angle must be a number in (0, 360] degrees, got {spec:?}")
}

impl Default for Shutter {
    fn default() -> Self {
        Self {
            samples: 1,
            angle: DEFAULT_SHUTTER_ANGLE,
        }
    }
}

impl Shutter {
    /// Creates a [`Shutter`] with explicit `samples` (`1..=64`) and `angle` in degrees
    /// (`(0.0, 360.0]`).
    #[inline]
    pub const fn new(samples: u32, angle: f64) -> Self {
        Self { samples, angle }
    }

    /// Creates a [`Shutter`] with `samples` (`1..=64`) and the default `180°` film shutter angle.
    #[inline]
    pub const fn samples(samples: u32) -> Self {
        Self {
            samples,
            angle: DEFAULT_SHUTTER_ANGLE,
        }
    }

    /// Returns `true` when temporal supersampling is active (`samples > 1`).
    #[inline]
    pub const fn is_active(self) -> bool {
        self.samples > 1
    }

    /// Fraction of the frame interval during which the shutter stays open (`angle / 360.0`).
    #[inline]
    pub const fn exposure_fraction(self) -> f64 {
        self.angle / 360.0
    }

    /// Validates that `samples` is in `1..=MAX_SHUTTER_SAMPLES` and `angle` is finite in
    /// `(0.0, 360.0]`.
    pub fn validate(self) -> Result<(), String> {
        if self.samples == 0 || self.samples > MAX_SHUTTER_SAMPLES {
            return Err(format!(
                "--shutter samples must be an integer in 1..={MAX_SHUTTER_SAMPLES}, got {}",
                self.samples
            ));
        }
        if !self.angle.is_finite() || self.angle <= 0.0 || self.angle > 360.0 {
            return Err(format!(
                "--shutter angle must be finite in (0, 360] degrees, got {}",
                self.angle
            ));
        }
        Ok(())
    }

    /// Parses a `--shutter` CLI value in the form `N` or `N:ANGLE` (for example `8` or `8:360`).
    pub fn parse(spec: &str) -> Result<Self, String> {
        let trimmed = spec.trim();
        let (samples_str, angle_str) = match trimmed.split_once(':') {
            Some((n, a)) => (n.trim(), Some(a.trim())),
            None => (trimmed, None),
        };
        if samples_str.is_empty() {
            return Err(spec_shape_err(spec));
        }
        let samples = samples_str
            .parse::<u32>()
            .map_err(|_| samples_parse_err(spec))?;
        let angle = match angle_str {
            None => DEFAULT_SHUTTER_ANGLE,
            Some(a) if a.is_empty() || a.contains(':') => {
                return Err(spec_shape_err(spec));
            }
            Some(a) => a.parse::<f64>().map_err(|_| angle_parse_err(spec))?,
        };
        let shutter = Self { samples, angle };
        shutter.validate()?;
        Ok(shutter)
    }
}

#[cfg_attr(
    not(any(feature = "tooling", feature = "devtools", test, feature = "test-hooks")),
    allow(dead_code)
)]
#[derive(Clone, Debug)]
pub struct Args {
    #[cfg(feature = "hot")]
    #[doc(hidden)] pub snap_on_patch: Option<PathBuf>,
    #[cfg(feature = "hot")]
    #[doc(hidden)] pub hot_control: Option<PathBuf>,
    pub snap: Option<PathBuf>,
    /// `--plan FILE.json|-`: capture a JSON array of playground snapshot specs in one process
    /// (`-` reads from stdin), reusing one app, font set, GPU device, renderer, and compositor.
    #[doc(hidden)] pub plan: Option<PathBuf>,
    pub scene: Option<String>,
    pub at: Option<f64>,
    pub size: Option<(f32, f32)>,
    /// `--stage WxH`: playground stage size in points; sizes the window around its columns.
    #[doc(hidden)] pub stage: Option<(f32, f32)>,
    pub scale: Option<f32>,
    pub theme: Option<String>,
    /// `--prefer LIST`: comma-separated accessibility preferences (`reduce-motion`,
    /// `reduce-transparency`, `increase-contrast`).
    #[doc(hidden)] pub prefer: PreferPrefs,
    /// `--text-scale N`: system text-size scale factor override (sanitised to `0.25..=5.0`).
    #[doc(hidden)] pub text_scale: Option<f32>,
    pub scroll_bars: Option<crate::ScrollBars>,
    pub font_smoothing: Option<crate::FontSmoothing>,
    pub script: Option<PathBuf>,
    pub frames: Option<usize>,
    pub start: f64,
    pub fps: f64,
    #[doc(hidden)] pub shutter: Option<Shutter>,
    #[doc(hidden)] pub video_fps: Option<f64>,
    #[doc(hidden)] pub seekable: bool,
    #[doc(hidden)] pub until_idle: Option<f64>,
    #[doc(hidden)] pub max_duration: Option<f64>,
    #[doc(hidden)] pub clip_out: Option<PathBuf>,
    #[doc(hidden)] pub stage_only: bool,
    #[doc(hidden)] pub json: bool,
    #[doc(hidden)] pub list_stories: Option<Option<PathBuf>>,
    pub out: Option<PathBuf>,
    pub tree: Option<PathBuf>,
    /// `--tree-at T1,T2,...`: additional virtual times (seconds or `mark:NAME±S`) to write
    /// `<tree>.<i>.json` at in one run.
    #[doc(hidden)] pub tree_at: Vec<TreeTime>,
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
    #[doc(hidden)] pub video: Option<PathBuf>,
    /// `--codec`, `--prores`, `--crf`, `--bitrate`: `--video` encoder and quality overrides.
    #[doc(hidden)] pub video_codec: Option<VideoCodec>,
    #[doc(hidden)] pub prores: Option<ProResProfile>,
    #[doc(hidden)] pub crf: Option<u8>,
    #[doc(hidden)] pub bitrate: Option<String>,
    /// How long to dump frames for, when `frames` isn't given.
    #[doc(hidden)] pub duration: Option<Length>,
    /// `--at mark:NAME±S` and `--start mark:NAME±S`: a script mark's time plus an offset.
    #[doc(hidden)] pub at_mark: Option<String>,
    #[doc(hidden)] pub start_mark: Option<String>,
    /// `--keys [CORNER]`: keycaps for script keys and chords over dumped frames.
    #[doc(hidden)] pub keys: Option<crate::input::keycaps::Corner>,
    /// `--keys-theme light|dark`; None (`auto`) follows the app's theme.
    #[doc(hidden)] pub keys_theme: Option<bool>,
    /// `--pointer`: a ripple where the script presses.
    #[doc(hidden)] pub pointer: bool,
    /// `--desktop BACKDROP`: every visible window composited at its frame over this image.
    #[doc(hidden)] pub desktop: Option<PathBuf>,
    /// `--playground [NAME]`: open the playground at launch, at the story named.
    #[doc(hidden)] pub playground: Option<Option<String>>,
    /// `--variant N|NAME`: the variant `--playground` opens its story on.
    #[doc(hidden)] pub variant: Option<String>,
    /// `--crop KEY`: crop pixel outputs to the element with this key or path; with `--playground`,
    /// on the stage unless `whole_window`.
    #[doc(hidden)] pub crop_key: Option<String>,
    /// `--whole-window`: snapshots include the playground chrome; keyed crops search the whole window.
    #[doc(hidden)] pub whole_window: bool,
    /// `--settle`: run up to 3 zero-dt passes (and wait on `App::settle_ready` when installed)
    /// before each captured `--snap`, `--tree`, `--video`, `--out`, `--strip`, or `--frames`
    /// frame so layout callbacks (`on_layout`, `on_layout_tx`, `on_screen_layout`,
    /// `on_drawn_layout`, `drawn_rect_into`, `on_visible`) and async updates settle before capture.
    #[doc(hidden)] pub settle: bool,
    /// `--html OUT.html`: write the scene as a static page (`tooling::html`).
    #[doc(hidden)] pub html: Option<PathBuf>,
    /// `--html-widths 360,640,1000`: the widths `--html` lays the page out at, each the
    /// narrowest its `@media` rules apply to.
    #[doc(hidden)] pub html_widths: Vec<f32>,
    /// `--html-template FILE`: the page `--html` fills at `<!-- rune:css -->` and `<!-- rune:body -->`.
    #[doc(hidden)] pub html_template: Option<PathBuf>,
    /// `--realtime`: a headless run waits for the wall clock to reach each frame's time and
    /// prints `rune-mark NAME T` as the script passes each mark, so a live server's replies and a
    /// harness's actions keep pace with its script. It stands in for a window, so `App::on_ready`
    /// runs after its first frame.
    #[doc(hidden)] pub realtime: bool,
    /// `--window-script FILE`: a real window replays the script's input on the wall clock from
    /// its first drawn frame, through the same `script_input` a headless run uses, and drops the
    /// system's pointer events while it does (`window::host::window_script`). Tooling, like
    /// `--script`: only a command-line argument turns it on.
    #[doc(hidden)] pub window_script: Option<PathBuf>,
    /// `--inspect-socket PATH`: experimental newline-delimited JSON-RPC 2.0 live inspector/input
    /// socket (`tooling::inspect_socket`), targeting a live window or an offscreen GPU headless
    /// host when paired with `--realtime`, `--duration`, or `--max-duration`.
    #[doc(hidden)] pub inspect_socket: Option<PathBuf>,
    /// `--inspect-background`: keep driven real windows non-activating in the background.
    #[cfg_attr(
        all(target_arch = "wasm32", not(feature = "tooling")),
        allow(dead_code)
    )]
    #[doc(hidden)] pub inspect_background: bool,
    /// `--cpu-boot DIR`: also paint the `--snap` frame on the CPU (`render::cpu_boot`), on
    /// `--cpu-boot-threads N` threads (6 by default).
    #[doc(hidden)] pub cpu_boot: Option<PathBuf>,
    #[doc(hidden)] pub cpu_boot_threads: usize,
}

impl Default for Args {
    fn default() -> Self {
        Self {
            #[cfg(feature = "hot")]
            snap_on_patch: None,
            #[cfg(feature = "hot")]
            hot_control: None,
            snap: None,
            plan: None,
            scene: None,
            at: None,
            size: None,
            stage: None,
            scale: None,
            theme: None,
            prefer: PreferPrefs::default(),
            text_scale: None,
            scroll_bars: None,
            font_smoothing: None,
            script: None,
            frames: None,
            start: 0.0,
            fps: 60.0,
            shutter: None,
            video_fps: None,
            seekable: false,
            until_idle: None,
            max_duration: None,
            clip_out: None,
            stage_only: false,
            json: false,
            list_stories: None,
            out: None,
            tree: None,
            tree_at: Vec::new(),
            trace: None,
            native: false,
            trace_all: false,
            strip: None,
            crops: Vec::new(),
            every: 1,
            cols: 10,
            list_scenes: false,
            first_pixels: false,
            window: None,
            list_windows: false,
            chrome_overlay: false,
            video: None,
            video_codec: None,
            prores: None,
            crf: None,
            bitrate: None,
            duration: None,
            at_mark: None,
            start_mark: None,
            keys: None,
            keys_theme: None,
            pointer: false,
            desktop: None,
            playground: None,
            variant: None,
            crop_key: None,
            whole_window: false,
            settle: false,
            html: None,
            html_widths: Vec::new(),
            html_template: None,
            realtime: false,
            window_script: None,
            inspect_socket: None,
            inspect_background: false,
            cpu_boot: None,
            cpu_boot_threads: 6,
        }
    }
}

impl Args {
    /// Default tooling arguments, with no flags active.
    #[doc(hidden)] pub fn defaults() -> Args {
        Self::default()
    }
}

#[cfg(test)]
mod tests {
    use super::Args;

    #[test]
    fn default_matches_defaults_and_validates() {
        let a = Args::default();
        let b = Args::defaults();
        assert_eq!((a.fps, a.every, a.cols, a.cpu_boot_threads), (60.0, 1, 10, 6));
        assert_eq!((b.fps, b.every, b.cols, b.cpu_boot_threads), (60.0, 1, 10, 6));
        assert_eq!((a.start, a.at, a.frames), (0.0, None, None));
        assert!(a.validate().is_ok());
    }
}
