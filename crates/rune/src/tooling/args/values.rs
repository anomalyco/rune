//! Typed flag values and their command-line representations.

use crate::runtime::RuntimeCore;

/// Formats a rejected flag value out of line: only a bad command line pays for it.
#[cfg(any(
    not(all(target_arch = "wasm32", not(feature = "tooling"))),
    feature = "devtools",
    all(debug_assertions, feature = "json"),
    test,
))]
#[cold]
#[inline(never)]
fn flag_err(args: std::fmt::Arguments<'_>) -> String {
    std::fmt::format(args)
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
    #[cfg(any(feature = "tooling", feature = "devtools", all(debug_assertions, feature = "json"), test))]
    pub(crate) fn merge(self, fallback: Self) -> Self {
        Self {
            reduce_motion: self.reduce_motion.or(fallback.reduce_motion),
            reduce_transparency: self.reduce_transparency.or(fallback.reduce_transparency),
            increase_contrast: self.increase_contrast.or(fallback.increase_contrast),
        }
    }

    /// Applies each `Some` preference onto `rt` through its normal host setters.
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    pub(crate) fn apply_to(self, rt: &mut RuntimeCore) {
        if let Some(v) = self.reduce_motion { rt.set_system_reduced_motion(v); }
        if let Some(v) = self.reduce_transparency { rt.set_system_reduced_transparency(v); }
        if let Some(v) = self.increase_contrast { rt.set_system_increased_contrast(v); }
    }
}

/// Live host accessibility overrides changed mid-run by script events so windows opened later in
/// the same headless run inherit them.
#[cfg(any(feature = "tooling", feature = "devtools", all(debug_assertions, feature = "json"), test))]
#[derive(Clone, Copy, Default, Debug, PartialEq)]
pub(crate) struct LivePrefs {
    pub(crate) prefer: PreferPrefs,
    pub(crate) text_scale: Option<f32>,
}

#[cfg(any(feature = "tooling", feature = "devtools", all(debug_assertions, feature = "json"), test))]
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

#[cfg_attr(
    any(
        all(target_arch = "wasm32", not(feature = "tooling")),
        not(any(feature = "tooling", feature = "devtools", all(debug_assertions, feature = "json"), test)),
    ),
    allow(dead_code)
)]
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum Length {
    Seconds(f64),
    /// To the script's `end` mark, or one second after its last event.
    Auto,
}

#[cfg_attr(
    any(
        all(target_arch = "wasm32", not(feature = "tooling")),
        not(any(feature = "tooling", feature = "devtools", all(debug_assertions, feature = "json"), test)),
    ),
    allow(dead_code)
)]
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum TreeTime {
    Seconds(f64),
    Mark(String),
}

/// Retain the whole expression until the script is loaded: a mark's name can end in `-1`.
#[cfg(not(all(target_arch = "wasm32", not(feature = "tooling"))))]
pub(crate) fn mark_time(v: &str) -> Option<String> {
    v.strip_prefix("mark:").map(str::to_owned)
}

#[cfg(not(all(target_arch = "wasm32", not(feature = "tooling"))))]
pub(crate) fn try_num(s: &str) -> Result<f64, String> {
    s.trim().parse().map_err(|_| flag_err(format_args!("not a number: {s}")))
}

#[cfg(any(
    not(all(target_arch = "wasm32", not(feature = "tooling"))),
    feature = "devtools",
    all(debug_assertions, feature = "json"),
    test,
))]
pub(super) fn positive(s: &str) -> Option<f32> {
    s.trim().parse::<f32>().ok().filter(|v| v.is_finite() && *v > 0.0)
}

/// `--tree-at T1,T2,...`, non-negative seconds or `mark:NAME[+-S]`.
#[cfg(not(all(target_arch = "wasm32", not(feature = "tooling"))))]
pub(crate) fn parse_tree_at(v: &str) -> Result<Vec<TreeTime>, String> {
    let mut out = Vec::new();
    for raw in v.split(',') {
        let part = raw.trim();
        if part.is_empty() {
            return Err(flag_err(format_args!("--tree-at needs comma-separated times or mark:NAME[+-S]: {v}")));
        }
        if let Some(mark) = mark_time(part) {
            if mark.is_empty() {
                return Err(flag_err(format_args!("--tree-at mark needs a name: {v}")));
            }
            out.push(TreeTime::Mark(mark));
        } else {
            let t = part
                .parse::<f64>()
                .ok()
                .filter(|t| t.is_finite() && *t >= 0.0)
                .ok_or_else(|| flag_err(format_args!("--tree-at times must be non-negative seconds or mark:NAME[+-S]: {v}")))?;
            out.push(TreeTime::Seconds(t));
        }
    }
    Ok(out)
}

#[cfg(any(
    not(all(target_arch = "wasm32", not(feature = "tooling"))),
    feature = "devtools",
    all(debug_assertions, feature = "json"),
    test,
))]
fn parse_dimensions(flag: &str, v: &str) -> Result<(f32, f32), String> {
    v.split_once('x').and_then(|(w, h)| Some((positive(w)?, positive(h)?)))
        .ok_or_else(|| flag_err(format_args!("{flag} is WxH, both above 0: {v}")))
}

/// `--size WxH`, in points.
#[cfg(any(
    not(all(target_arch = "wasm32", not(feature = "tooling"))),
    feature = "devtools",
    all(debug_assertions, feature = "json"),
    test,
))]
pub(crate) fn parse_size(v: &str) -> Result<(f32, f32), String> {
    parse_dimensions("--size", v)
}

/// `--stage WxH`, in points.
#[cfg(any(
    not(all(target_arch = "wasm32", not(feature = "tooling"))),
    feature = "devtools",
    all(debug_assertions, feature = "json"),
    test,
))]
pub(crate) fn parse_stage(v: &str) -> Result<(f32, f32), String> {
    parse_dimensions("--stage", v)
}

#[cfg(not(all(target_arch = "wasm32", not(feature = "tooling"))))]
pub(crate) fn parse_scale(v: &str) -> Result<f32, String> {
    positive(v).ok_or_else(|| flag_err(format_args!("--scale is a number above 0: {v}")))
}

/// `--prefer reduce-motion,reduce-transparency,increase-contrast` (any non-empty comma-separated subset).
#[cfg(any(
    not(all(target_arch = "wasm32", not(feature = "tooling"))),
    feature = "devtools",
    all(debug_assertions, feature = "json"),
    test,
))]
pub(crate) fn parse_prefer(v: &str) -> Result<PreferPrefs, String> {
    let mut out = PreferPrefs::default();
    for raw in v.split(',') {
        match raw.trim() {
            "reduce-motion" => out.reduce_motion = Some(true),
            "reduce-transparency" => out.reduce_transparency = Some(true),
            "increase-contrast" => out.increase_contrast = Some(true),
            "" => return Err(flag_err(format_args!(
                "--prefer needs comma-separated preferences (reduce-motion, reduce-transparency, increase-contrast): {v:?}"
            ))),
            other => return Err(flag_err(format_args!(
                "unknown --prefer value {other:?}; expected reduce-motion, reduce-transparency, or increase-contrast"
            ))),
        }
    }
    Ok(out)
}

/// `--text-scale N`: finite positive factor, clamped to the host `0.25..=5.0` range.
#[cfg(not(all(target_arch = "wasm32", not(feature = "tooling"))))]
pub(crate) fn parse_text_scale(v: &str) -> Result<f32, String> {
    v.trim()
        .parse::<f32>()
        .ok()
        .and_then(crate::platform::text_scale::sanitize)
        .ok_or_else(|| flag_err(format_args!("--text-scale must be a finite number above 0: {v}")))
}

#[cfg(not(all(target_arch = "wasm32", not(feature = "tooling"))))]
pub(crate) fn parse_scroll_bars(v: &str) -> Result<crate::ScrollBars, String> {
    match v.trim() {
        "always" => Ok(crate::ScrollBars::Always),
        "when-scrolling" => Ok(crate::ScrollBars::WhenScrolling),
        "automatic" | "auto" => Ok(crate::ScrollBars::Automatic),
        _ => Err(flag_err(format_args!("--scroll-bars is when-scrolling, always or automatic: {v}"))),
    }
}

#[cfg(not(all(target_arch = "wasm32", not(feature = "tooling"))))]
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
            flag_err(format_args!(
                "--font-smoothing is on, off, windfoil, windfoil-chromium, windfoil-rgb, slug, hinted-gpu, hinted, direct-write or clear-type: {v}"
            ))
        })
}
