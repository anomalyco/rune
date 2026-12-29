//! Public structured subtitle cue types shared by ASS/SSA and WebVTT text tracks.

use rune_core::Color;

/// Anchor alignment for a subtitle cue, using the ASS numpad layout (`\an1`–`\an9`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum SubtitleAlign {
    /// Bottom-left (`\an1`).
    BottomLeft = 1,
    /// Bottom-center (`\an2`, default).
    #[default]
    BottomCenter = 2,
    /// Bottom-right (`\an3`).
    BottomRight = 3,
    /// Middle-left (`\an4`).
    MiddleLeft = 4,
    /// Middle-center (`\an5`).
    MiddleCenter = 5,
    /// Middle-right (`\an6`).
    MiddleRight = 6,
    /// Top-left (`\an7`).
    TopLeft = 7,
    /// Top-center (`\an8`).
    TopCenter = 8,
    /// Top-right (`\an9`).
    TopRight = 9,
}

impl SubtitleAlign {
    /// Converts an ASS v4+ numpad alignment code (`1..=9`) into [`SubtitleAlign`].
    pub const fn from_numpad(code: u8) -> Option<Self> {
        match code {
            1 => Some(Self::BottomLeft),
            2 => Some(Self::BottomCenter),
            3 => Some(Self::BottomRight),
            4 => Some(Self::MiddleLeft),
            5 => Some(Self::MiddleCenter),
            6 => Some(Self::MiddleRight),
            7 => Some(Self::TopLeft),
            8 => Some(Self::TopCenter),
            9 => Some(Self::TopRight),
            _ => None,
        }
    }

    /// Converts a legacy SSA v4 alignment code (`\a` / `[V4 Styles]`) into [`SubtitleAlign`].
    ///
    /// SSA v4 encodes bottom as `1..=3`, top as `5..=7`, and middle as `9..=11`.
    pub const fn from_ssa(code: u8) -> Option<Self> {
        match code {
            1 => Some(Self::BottomLeft),
            2 => Some(Self::BottomCenter),
            3 => Some(Self::BottomRight),
            5 => Some(Self::TopLeft),
            6 => Some(Self::TopCenter),
            7 => Some(Self::TopRight),
            9 => Some(Self::MiddleLeft),
            10 => Some(Self::MiddleCenter),
            11 => Some(Self::MiddleRight),
            _ => None,
        }
    }
}

/// Cue margins in script `play_res` coordinate units.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct SubtitleMargins {
    /// Left margin (`MarginL`).
    pub left: i32,
    /// Right margin (`MarginR`).
    pub right: i32,
    /// Vertical margin (`MarginV`).
    pub vertical: i32,
}

/// Border rendering mode for a subtitle style (ASS `BorderStyle`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum SubtitleBorderStyle {
    /// Text outline plus drop shadow (`BorderStyle = 1`).
    #[default]
    OutlineAndShadow,
    /// Opaque background box behind the text (`BorderStyle = 3`).
    OpaqueBox,
}

/// Explicit cue anchor position in script `play_res` coordinates (`\pos` or `\move`).
#[derive(Clone, Copy, Debug, PartialEq)]
#[non_exhaustive]
pub enum SubtitlePosition {
    /// Fixed anchor point (`\pos(x, y)`).
    Static {
        /// Horizontal coordinate in script `play_res` units.
        x: f32,
        /// Vertical coordinate in script `play_res` units.
        y: f32,
    },
    /// Linear movement (`\move(x1, y1, x2, y2[, t1, t2])`).
    ///
    /// `start_ms` and `end_ms` are offsets from the cue's start timestamp in milliseconds.
    /// When omitted (or both `0`), motion spans the full cue duration.
    ///
    /// [`Player`](super::Player) only wakes views on discrete cue start/end boundaries, so apps
    /// animating `\move` should sample [`SubtitlePosition::at`] on their own frame loop.
    Move {
        /// Starting horizontal coordinate in script `play_res` units.
        x1: f32,
        /// Starting vertical coordinate in script `play_res` units.
        y1: f32,
        /// Ending horizontal coordinate in script `play_res` units.
        x2: f32,
        /// Ending vertical coordinate in script `play_res` units.
        y2: f32,
        /// Optional motion start offset from cue start, in milliseconds.
        start_ms: Option<f32>,
        /// Optional motion end offset from cue start, in milliseconds.
        end_ms: Option<f32>,
    },
}

impl SubtitlePosition {
    /// Evaluates the anchor `(x, y)` in script `play_res` units at `elapsed_secs` after cue start,
    /// given the cue's total `duration_secs`.
    pub fn at(&self, elapsed_secs: f64, duration_secs: f64) -> (f32, f32) {
        match *self {
            Self::Static { x, y } => (x, y),
            Self::Move { x1, y1, x2, y2, start_ms, end_ms } => {
                let dur_ms = if duration_secs.is_finite() && duration_secs > 0.0 {
                    duration_secs * 1000.0
                } else {
                    0.0
                };
                let (t1, t2) = match (start_ms, end_ms) {
                    (Some(a), Some(b))
                        if (a != 0.0 || b != 0.0) && a.is_finite() && b.is_finite() =>
                    {
                        (f64::from(a), f64::from(b))
                    }
                    _ => (0.0, dur_ms),
                };
                let now_ms = if elapsed_secs.is_finite() { elapsed_secs * 1000.0 } else { 0.0 };
                if t2 <= t1 {
                    return if now_ms < t1 { (x1, y1) } else { (x2, y2) };
                }
                let u = ((now_ms - t1) / (t2 - t1)).clamp(0.0, 1.0) as f32;
                (x1 + (x2 - x1) * u, y1 + (y2 - y1) * u)
            }
        }
    }
}

/// Simple fade-in and fade-out durations in milliseconds (`\fad(t1, t2)`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct SubtitleFade {
    /// Fade-in duration from cue start, in milliseconds.
    pub in_ms: u32,
    /// Fade-out duration before cue end, in milliseconds.
    pub out_ms: u32,
}

impl SubtitleFade {
    /// Evaluates the normalized opacity in `0.0..=1.0` at `elapsed_secs` after cue start, given
    /// the cue's total `duration_secs`.
    pub fn opacity_at(&self, elapsed_secs: f64, duration_secs: f64) -> f32 {
        if !duration_secs.is_finite() || duration_secs <= 0.0 {
            return 1.0;
        }
        let dur_ms = duration_secs * 1000.0;
        let now_ms =
            if elapsed_secs.is_finite() { (elapsed_secs * 1000.0).clamp(0.0, dur_ms) } else { 0.0 };
        let mut alpha = 1.0_f64;
        if self.in_ms > 0 {
            alpha = alpha.min(now_ms / f64::from(self.in_ms));
        }
        if self.out_ms > 0 {
            alpha = alpha.min((dur_ms - now_ms) / f64::from(self.out_ms));
        }
        alpha.clamp(0.0, 1.0) as f32
    }
}

/// Resolved visual styling for a subtitle cue or inline [`SubtitleRun`].
///
/// Colors are stored in Rune's linear sRGB [`Color`] with straight alpha (ASS `&HAABBGGRR`
/// transparency is already inverted so `a = 1.0` is opaque and `a = 0.0` is transparent).
#[derive(Clone, Debug, PartialEq)]
#[non_exhaustive]
pub struct SubtitleStyle {
    /// Font family name (`Fontname` / `\fn`), or empty when unspecified (for example WebVTT).
    pub font_name: String,
    /// Font size in script `play_res` units (`Fontsize` / `\fs`), or `None` when unspecified.
    pub font_size: Option<f32>,
    /// Primary fill color (`PrimaryColour`, `\c` / `\1c`, `\alpha` / `\1a`).
    pub primary_color: Color,
    /// Secondary fill color for karaoke pre-fill (`SecondaryColour`, `\2c`, `\2a`).
    pub secondary_color: Color,
    /// Outline / border color (`OutlineColour`, `\3c`, `\3a`).
    pub outline_color: Color,
    /// Drop-shadow or opaque-box color (`BackColour`, `\4c`, `\4a`).
    pub back_color: Color,
    /// Bold flag (`Bold`, `\b0` / `\b1`, or `true` when `font_weight >= 600`).
    pub bold: bool,
    /// Optional explicit font weight from `\b<weight>` (for example `400` or `700`).
    pub font_weight: Option<u16>,
    /// Italic flag (`Italic`, `\i`).
    pub italic: bool,
    /// Underline flag (`Underline`, `\u`).
    pub underline: bool,
    /// Strikethrough flag (`StrikeOut`, `\s`).
    pub strikeout: bool,
    /// Horizontal scale in percent (`ScaleX`, `\fscx`; `100.0` is unscaled).
    pub scale_x: f32,
    /// Vertical scale in percent (`ScaleY`, `\fscy`; `100.0` is unscaled).
    pub scale_y: f32,
    /// Extra inter-character spacing in script `play_res` units (`Spacing`, `\fsp`).
    pub spacing: f32,
    /// Z-axis rotation angle in degrees (`Angle`, `\frz` / `\fr`).
    pub angle: f32,
    /// Border mode (`BorderStyle`).
    pub border_style: SubtitleBorderStyle,
    /// Outline thickness in script `play_res` units (`Outline`, `\bord`).
    pub outline: f32,
    /// Drop-shadow depth in script `play_res` units (`Shadow`, `\shad`).
    pub shadow: f32,
    /// Soft-edge blur strength (`\blur` / `\be`); `0.0` when unset.
    pub blur: f32,
}

impl Default for SubtitleStyle {
    fn default() -> Self {
        Self {
            font_name: String::new(),
            font_size: None,
            primary_color: Color::srgba_u8(255, 255, 255, 255),
            secondary_color: Color::srgba_u8(255, 0, 0, 255),
            outline_color: Color::srgba_u8(0, 0, 0, 255),
            back_color: Color::srgba_u8(0, 0, 0, 255),
            bold: false,
            font_weight: None,
            italic: false,
            underline: false,
            strikeout: false,
            scale_x: 100.0,
            scale_y: 100.0,
            spacing: 0.0,
            angle: 0.0,
            border_style: SubtitleBorderStyle::OutlineAndShadow,
            outline: 0.0,
            shadow: 0.0,
            blur: 0.0,
        }
    }
}

impl SubtitleStyle {
    /// Standard ASS fallback style when a `Dialogue` line references an undefined style and no
    /// `Default` style is declared.
    #[cfg_attr(
        all(target_arch = "wasm32", target_os = "unknown", not(feature = "web-video")),
        allow(dead_code)
    )]
    pub(super) fn ass_default() -> Self {
        Self {
            font_name: String::from("Arial"),
            font_size: Some(20.0),
            outline: 2.0,
            shadow: 2.0,
            ..Self::default()
        }
    }
}

/// A contiguous span of subtitle text sharing one resolved [`SubtitleStyle`].
#[derive(Clone, Debug, Default, PartialEq)]
#[non_exhaustive]
pub struct SubtitleRun {
    /// Run text with ASS escapes (`\N`, `\n`, `\h`) resolved.
    pub text: String,
    /// Resolved style for this run (cue base style plus active inline overrides).
    pub style: SubtitleStyle,
    /// Optional karaoke syllable duration in milliseconds from `\k`, `\K`, `\kf`, or `\ko`
    /// immediately preceding this run.
    ///
    /// [`Player`](super::Player) does not wake per syllable; apps animating karaoke timing
    /// accumulate `karaoke_ms` across `runs` against playback time.
    pub karaoke_ms: Option<u32>,
}

/// A structured, styled subtitle cue returned by
/// [`Player::active_styled_cues`](super::Player::active_styled_cues).
///
/// For ASS/SSA tracks, all styling, positioning, layer, margin, and inline-run fields are
/// populated. For WebVTT tracks, each active cue is wrapped as a single default-styled run with
/// `play_res: None`, `layer: 0`, and [`SubtitleAlign::BottomCenter`] so callers can render both
/// formats through one code path.
#[derive(Clone, Debug, Default, PartialEq)]
#[non_exhaustive]
pub struct SubtitleCue {
    /// Cue start timestamp in seconds (inclusive). `0.0` for browser-timed WebVTT cues on web.
    pub start: f64,
    /// Cue end timestamp in seconds (exclusive). `0.0` for browser-timed WebVTT cues on web.
    pub end: f64,
    /// Stacking layer (higher layers draw on top; `0` for WebVTT and SSA v4).
    pub layer: i32,
    /// Zero-based order of the cue in the source track (tie-breaker within a layer).
    pub order: u32,
    /// Script coordinate canvas `(PlayResX, PlayResY)` for ASS/SSA tracks, or `None` for WebVTT.
    pub play_res: Option<(u32, u32)>,
    /// Style name referenced by the cue (empty for WebVTT).
    pub style_name: String,
    /// Optional speaker/actor field from an ASS/SSA `Dialogue` line (empty when unset).
    pub actor: String,
    /// Resolved margins in script `play_res` units.
    pub margins: SubtitleMargins,
    /// Anchor alignment (numpad `1..=9`).
    pub alignment: SubtitleAlign,
    /// Optional absolute position (`\pos`) or linear movement (`\move`) in script `play_res` units.
    pub position: Option<SubtitlePosition>,
    /// Optional fade-in / fade-out durations (`\fad`).
    pub fade: Option<SubtitleFade>,
    /// Base style resolved from the cue's style entry before inline override tags.
    pub style: SubtitleStyle,
    /// Plain text with override tags stripped (matches
    /// [`Player::active_text_cues`](super::Player::active_text_cues)).
    pub text: String,
    /// Ordered styled text runs.
    pub runs: Vec<SubtitleRun>,
}

impl SubtitleCue {
    /// Wraps a plain-text cue (such as WebVTT) as a single default-styled [`SubtitleCue`].
    #[cfg_attr(
        all(target_arch = "wasm32", target_os = "unknown", not(feature = "web-video")),
        allow(dead_code)
    )]
    pub(in crate::video) fn plain(text: String, start: f64, end: f64, order: u32) -> Self {
        let style = SubtitleStyle::default();
        let runs = vec![SubtitleRun { text: text.clone(), style: style.clone(), karaoke_ms: None }];
        Self {
            start,
            end,
            layer: 0,
            order,
            play_res: None,
            style_name: String::new(),
            actor: String::new(),
            margins: SubtitleMargins::default(),
            alignment: SubtitleAlign::BottomCenter,
            position: None,
            fade: None,
            style,
            text,
            runs,
        }
    }
}
