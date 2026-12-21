//! Spinner, Loader, Progress, ProgressCircle and Skeleton (`@opencode/ui` components/spinner,
//! feedback/loader, components/progress, feedback/progress-circle, plus loading skeletons).
//!
//! Renderer-owned loops cool through presence on removal; the spinner's and skeleton's run on the
//! wall clock, so every instance on screen keeps one phase.

use rune::{Color, Cycle, DotCycle, El, Icon, LineCap, Shape, col, el, icon, row, spacer, text};

use crate::Kit;

mod radar;

/// Soft Radar, the activity spinner (`Spinner`, `spinner-radar.ts`): a 5×5 grid of 2-unit dots
/// on a 3-unit pitch in a 16-unit box, whose lit head sweeps clockwise around each square ring
/// every 1.8 s, leaving a fading trail, with the centre dot steady at 0.64. Unlit dots rest at
/// 0.2. Every spinner shares the wall clock's phase, so all of them on screen sweep together, and
/// under reduced motion each dot holds the pose a fifth of the way into its loop, unless the
/// spinner is [`Spinner::essential`]. Paced at 30 fps by default (`Spinner::fps` overrides it,
/// including `Cycle::DISPLAY_RATE` for full display-rate sampling). 18 points by default, at the
/// kit's text scale; Desktop's `ActivityRing` is 14 and its session progress indicator 16, both
/// in `icon_muted`.
pub struct Spinner {
    size: Option<f32>,
    color: Option<Color>,
    fps: f32,
    essential: bool,
}

impl Spinner {
    pub fn new() -> Spinner {
        Spinner { size: None, color: None, fps: radar::DEFAULT_FPS, essential: false }
    }
    /// Keeps the sweep running, at its own rate, while the window reduces motion
    /// ([`rune::DotCycle::essential`]). For a spinner that says work is going on, which reads as
    /// stalled when it holds still. Off by default: reduced motion holds the dots.
    pub fn essential(mut self, on: bool) -> Self {
        self.essential = on;
        self
    }
    pub fn size(mut self, s: f32) -> Self {
        self.size = Some(s);
        self
    }
    /// The dots' ink (CSS `currentColor`); `std_text` by default.
    pub fn color(mut self, c: Color) -> Self {
        self.color = Some(c);
        self
    }
    /// Sample rate in Hz for the radar sweep (`30.0` Hz by default). Follows
    /// [`rune_motion::AnimRate::from_fps`]: positive finite values clamp to `>= 1.0` Hz and wake
    /// on their own timer; `Cycle::DISPLAY_RATE` (`0.0`), non-positive, or non-finite values
    /// sample on every display frame.
    pub fn fps(mut self, fps: f32) -> Self {
        self.fps = rune_motion::AnimRate::from_fps(fps).fps();
        self
    }
    pub fn build(self, k: &Kit) -> El {
        let ink = self.color.unwrap_or(k.c.std_text);
        let size = self.size.unwrap_or_else(|| k.text_size(18.0));
        // Every dot draws antialiased at its exact sub-pixel place, the box's included, as
        // Desktop's dots do: each is an SVG on a composited layer, which the browser draws where
        // layout puts it without rounding to the device grid. Snapped, a 1.75 px dot on a
        // 2.625 px pitch (14 points at 1x) rounds to bars and gaps of 1 and 2 px.
        el().role("progressbar")
            .label(rune::labels::label(rune::Label::Loading))
            .size(size, size)
            .pixel_snap(false)
            .dot_cycle(DotCycle { view: radar::VIEW, color: ink, fps: self.fps, dots: radar::dots(), essential: self.essential })
    }
}

impl Default for Spinner {
    fn default() -> Self {
        Self::new()
    }
}

static RING: Icon = Icon {
    name: "kit-loader-ring",
    view: 16.0,
    body: r#"<circle cx="8" cy="8" r="6" stroke="currentColor" stroke-width="2" fill="none"/>"#,
};
/// A third of the ring, from 12 o'clock clockwise, round caps.
static ARC: Icon = Icon {
    name: "kit-loader-arc",
    view: 16.0,
    body: r#"<path d="M8 2A6 6 0 0 1 13.258 10.89" stroke="currentColor" stroke-width="2" stroke-linecap="round" fill="none"/>"#,
};

const LOADER_DEFAULT_PERIOD: f64 = 0.9;

/// The v2 loader, for loading that isn't AI activity (`Loader`): a 2-unit ring at 0.2 with a
/// third of it, round-capped from 12 o'clock, turning once every 900 ms at 30 fps by default
/// (`Loader::fps` overrides it, including `Cycle::DISPLAY_RATE` for full display-rate sampling);
/// it stops at 12 o'clock under reduced motion, unless the loader is [`Loader::essential`]. 16
/// points by default, at the kit's text scale, in `icon_muted`.
pub struct Loader {
    size: Option<f32>,
    color: Option<Color>,
    period: f64,
    fps: f32,
    paused: bool,
    essential: bool,
}

impl Loader {
    pub fn new() -> Loader {
        Loader {
            size: None,
            color: None,
            period: LOADER_DEFAULT_PERIOD,
            fps: rune_motion::AnimRate::DEFAULT_ICON_FPS,
            paused: false,
            essential: false,
        }
    }
    /// Keeps the arc turning, at its own rate, while the window reduces motion
    /// ([`rune_motion::LoopSpec::essential`]). For a loader that says work is going on, which
    /// reads as stalled when it holds still. Off by default: reduced motion stops the arc.
    pub fn essential(mut self, on: bool) -> Self {
        self.essential = on;
        self
    }
    pub fn size(mut self, s: f32) -> Self {
        self.size = Some(s);
        self
    }
    /// The ring's ink (CSS `currentColor`); `icon_muted` by default.
    pub fn color(mut self, c: Color) -> Self {
        self.color = Some(c);
        self
    }
    /// Sample rate in Hz for the rotating arc (`30.0` Hz by default, matching
    /// [`rune_motion::AnimRate::DEFAULT_ICON_FPS`]). Follows
    /// [`rune_motion::AnimRate::from_fps`]: positive finite values clamp to `>= 1.0` Hz and wake
    /// on their own timer; `Cycle::DISPLAY_RATE` (`0.0`), non-positive, or non-finite values
    /// sample on every display frame.
    pub fn fps(mut self, fps: f32) -> Self {
        self.fps = rune_motion::AnimRate::from_fps(fps).fps();
        self
    }
    /// Full-turn period in seconds (`0.9` s by default). Non-positive or non-finite values fall
    /// back to `0.9` s.
    pub fn period(mut self, seconds: f64) -> Self {
        self.period = if seconds.is_finite() && seconds > 0.0 {
            seconds
        } else {
            LOADER_DEFAULT_PERIOD
        };
        self
    }
    /// Freeze the rotating arc in place when `true`, stopping frame requests and timer wakes
    /// until unpaused.
    pub fn paused(mut self, paused: bool) -> Self {
        self.paused = paused;
        self
    }
    pub fn build(self, k: &Kit) -> El {
        let ink = self.color.unwrap_or(k.c.icon_muted);
        let spec = rune_motion::LoopSpec::rotation(self.period).fps(self.fps).essential(self.essential);
        let size = self.size.unwrap_or_else(|| k.text_size(16.0));
        let mut arc = icon(&ARC, size).absolute(0.0, 0.0).color(ink).looping(spec);
        if self.paused {
            arc = arc.time_scale(0.0);
        }
        el().role("progressbar")
            .label(rune::labels::label(rune::Label::Loading))
            .size(size, size)
            .child(icon(&RING, size).absolute(0.0, 0.0).color(ink).opacity(0.2))
            .child(arc)
    }
}

impl Default for Loader {
    fn default() -> Self {
        Self::new()
    }
}

/// Clamps a progress fraction into `0.0..=1.0`, normalizing `NaN` to `0.0`.
fn unit_progress(v: f32) -> f32 {
    if v.is_nan() || v == 0.0 { 0.0 } else { v.clamp(0.0, 1.0) }
}

/// A progress indicator's value for assistive technology: the fraction done, read as a percentage
/// unless overridden by `value_text`.
fn report(e: El, value: Option<f32>, value_text: Option<String>) -> El {
    match value {
        Some(v) => {
            let v = unit_progress(v);
            let text = value_text.unwrap_or_else(|| format!("{}%", (v * 100.0).round()));
            e.range_value((f64::from(v) * 1e4).round() / 1e4, 0.0, 1.0).a11y_value(text)
        }
        None => match value_text {
            Some(text) => e.a11y_value(text),
            None => e,
        },
    }
}

/// A linear progress bar with an optional label and value label (`Progress`).
pub struct Progress {
    label: Option<String>,
    value: Option<f32>,
    show_value: bool,
    value_text: Option<String>,
    height: Option<f32>,
    color: Option<Color>,
    track_color: Option<Color>,
    essential: bool,
}

impl Progress {
    /// `value` in 0..=1; `None` is indeterminate.
    pub fn new(value: Option<f32>) -> Progress {
        Progress {
            label: None,
            value,
            show_value: false,
            value_text: None,
            height: None,
            color: None,
            track_color: None,
            essential: false,
        }
    }
    /// Keeps an indeterminate bar's segment sweeping while the window reduces motion
    /// ([`rune_motion::LoopSpec::essential`]); a bar with a value has nothing to keep. Off by
    /// default: reduced motion holds the segment mid-track.
    pub fn essential(mut self, on: bool) -> Self {
        self.essential = on;
        self
    }
    pub fn label(mut self, l: impl Into<String>) -> Self {
        self.label = Some(l.into());
        self
    }
    pub fn show_value(mut self) -> Self {
        self.show_value = true;
        self
    }
    /// Sets the human-readable value text shown by [`Self::show_value`] and exposed to assistive
    /// technology (`aria-valuetext`), overriding the default `"{}%"` label (for example `"%50"`
    /// in Turkish or `"3 / 5"`).
    pub fn value_text(mut self, text: impl Into<String>) -> Self {
        self.value_text = Some(text.into());
        self
    }
    /// Track height in points (`ProgressMetrics::height`, 8 pt by default). Negative and
    /// non-finite values clamp to `0.0`.
    pub fn height(mut self, h: f32) -> Self {
        self.height = Some(non_neg(h));
        self
    }
    /// Indicator fill colour; `k.c.border_active` by default.
    pub fn color(mut self, c: Color) -> Self {
        self.color = Some(c);
        self
    }
    /// Background track colour; `k.c.surface_base` by default.
    pub fn track_color(mut self, c: Color) -> Self {
        self.track_color = Some(c);
        self
    }
    pub fn build(self, k: &Kit) -> El {
        let c = &k.c;
        let value = self.value.map(unit_progress);
        let mut root = col().role("progressbar").w_full().gap(4.0);
        if self.label.is_some() || self.show_value {
            let mut header = row().key("header").gap(8.0).center_y();
            if let Some(l) = &self.label {
                root = root.label(l.clone());
                header = header.child(text(l.clone()).key("label").font(k.ty.text_small).color(c.std_text));
            }
            header = header.child(spacer());
            if self.show_value {
                let shown = match (&self.value_text, value) {
                    (Some(vt), _) => Some(vt.clone()),
                    (None, Some(v)) => Some(format!("{}%", (v * 100.0).round())),
                    (None, None) => None,
                };
                if let Some(shown) = shown {
                    header = header.child(
                        text(shown).key("value").font(k.ty.text_small).color(c.text_weak),
                    );
                }
            }
            root = root.child(header.a11y_hidden());
        }
        root = report(root, value, self.value_text);
        let m = k.progress_metrics();
        let height = self.height.unwrap_or(m.height);
        let track_fill = self.track_color.unwrap_or(c.surface_base);
        let indicator_fill = self.color.unwrap_or(c.border_active);
        let (border_width, track_radius, fill_radius) =
            (m.border_width, m.track_radius, m.fill_radius);
        let mut track = row()
            .key("track")
            .w_full()
            .h(height)
            .radius(track_radius)
            .fill(track_fill);
        if border_width > 0.0 {
            track = track.border(border_width, c.border_weak);
        }
        // Keep the rectangular clip when the track is square or the fill is already at least as
        // rounded as the track's ends, so default pill bars and square bars emit no extra clip
        // mask; clip to the track's rounded corners whenever a sharper fill could poke past them.
        let eff_track_radius = track_radius.min(height * 0.5);
        track = if eff_track_radius > 0.0 && fill_radius < eff_track_radius {
            track.clip_rounded(track_radius)
        } else {
            track.clip_soft(0.0)
        };
        let fill = el().key("fill").h_full().radius(fill_radius).fill(indicator_fill);
        track = track.child(match value {
            Some(v) => fill.w_frac(v),
            // A quarter-width segment crosses the whole track, then wraps from the left.
            None => fill.w_frac(0.25).looping(
                rune_motion::LoopSpec::slide(1.4, [-1.0, 0.0], [4.0, 0.0])
                    .fps(rune_motion::AnimRate::DEFAULT_ICON_FPS)
                    .essential(self.essential),
            ),
        });
        root.child(track.key("track").a11y_hidden())
    }
}

const PROGRESS_CIRCLE_TRACK_ALPHA: f32 = 0.2;
const PROGRESS_CIRCLE_MIN_SEGMENTS: usize = 32;
const PROGRESS_CIRCLE_MAX_SEGMENTS: usize = 128;
const PROGRESS_CIRCLE_SAGITTA_TOL: f32 = 0.05;

/// A determinate ring that fills clockwise from 12 o'clock (`ProgressCircle`): `value` in `0..=1`.
///
/// Drawn as a continuous vector [`Shape`] stroke with round caps and exact angle (`2π * value`),
/// 16 points by default at the kit's text scale, with a proportional stroke (`size / 8`, matching
/// a 2-unit stroke in a 16-unit box) in `icon_muted` over a 0.2-opacity track.
pub struct ProgressCircle {
    value: f32,
    size: Option<f32>,
    thickness: Option<f32>,
    color: Option<Color>,
    track_color: Option<Color>,
    label: Option<String>,
    value_text: Option<String>,
}

impl ProgressCircle {
    pub fn new(value: f32) -> ProgressCircle {
        ProgressCircle {
            value,
            size: None,
            thickness: None,
            color: None,
            track_color: None,
            label: None,
            value_text: None,
        }
    }
    /// Outer box size in points (`k.text_size(16.0)` by default).
    pub fn size(mut self, s: f32) -> Self {
        self.size = Some(non_neg(s));
        self
    }
    /// Stroke thickness in points, independent of [`Self::size`]. Defaults to `size / 8`
    /// (2 points at the default 16-point size). Non-finite or negative values clamp to `0.0`;
    /// values wider than the ring's outer radius (`size * 7 / 16`) clamp to that radius so the
    /// stroke never crosses the centre or overflows the element box.
    pub fn thickness(mut self, width: f32) -> Self {
        self.thickness = Some(non_neg(width));
        self
    }
    /// Indicator arc colour; `k.c.icon_muted` by default.
    pub fn color(mut self, c: Color) -> Self {
        self.color = Some(c);
        self
    }
    /// Background track ring colour; defaults to the indicator colour at 0.2 opacity.
    pub fn track_color(mut self, c: Color) -> Self {
        self.track_color = Some(c);
        self
    }
    /// The accessible name: what is progressing ("Upload").
    pub fn label(mut self, l: impl Into<String>) -> Self {
        self.label = Some(l.into());
        self
    }
    /// Sets the human-readable value text exposed to assistive technology (`aria-valuetext`),
    /// overriding the default `"{}%"` label (for example `"%50"` in Turkish or `"3 / 5"`).
    pub fn value_text(mut self, text: impl Into<String>) -> Self {
        self.value_text = Some(text.into());
        self
    }
    pub fn build(self, k: &Kit) -> El {
        let value = unit_progress(self.value);
        let ink = self.color.unwrap_or(k.c.icon_muted);
        let track = self
            .track_color
            .unwrap_or_else(|| ink.alpha(ink.a * PROGRESS_CIRCLE_TRACK_ALPHA));
        let size = non_neg(self.size.unwrap_or_else(|| k.text_size(16.0)));
        let shape = progress_circle_shape(size, self.thickness, value, ink, track);
        let e = report(el().role("progressbar"), Some(value), self.value_text);
        let e = match self.label {
            Some(l) => e.label(l),
            None => e,
        };
        e.size(size, size).shape(shape)
    }
}

fn circle_segment_count(radius: f32) -> usize {
    if !radius.is_finite() || radius <= 0.0 {
        return PROGRESS_CIRCLE_MIN_SEGMENTS;
    }
    let cos_half = (1.0 - PROGRESS_CIRCLE_SAGITTA_TOL / radius).clamp(-1.0, 1.0);
    let step_angle = 2.0 * cos_half.acos();
    if !step_angle.is_finite() || step_angle <= 0.0 {
        return PROGRESS_CIRCLE_MAX_SEGMENTS;
    }
    let n = (std::f32::consts::TAU / step_angle).ceil() as usize;
    n.clamp(PROGRESS_CIRCLE_MIN_SEGMENTS, PROGRESS_CIRCLE_MAX_SEGMENTS)
}

fn ring_points(
    center: [f32; 2],
    radius: f32,
    fraction: f32,
    full_segments: usize,
    closed: bool,
) -> Vec<[f32; 2]> {
    let steps = if closed {
        full_segments
    } else {
        (fraction * full_segments as f32)
            .ceil()
            .clamp(1.0, full_segments as f32) as usize
    };
    let sweep = if closed {
        std::f32::consts::TAU
    } else {
        fraction * std::f32::consts::TAU
    };
    let count = if closed { steps } else { steps + 1 };
    let mut pts = Vec::with_capacity(count);
    for i in 0..count {
        let angle = -std::f32::consts::FRAC_PI_2 + sweep * (i as f32 / steps as f32);
        let (sin, cos) = angle.sin_cos();
        pts.push([center[0] + radius * cos, center[1] + radius * sin]);
    }
    pts
}

fn progress_circle_shape(
    size: f32,
    thickness: Option<f32>,
    value: f32,
    color: Color,
    track_color: Color,
) -> Shape {
    let size = non_neg(size);
    let outer = size * (7.0 / 16.0);
    let stroke = thickness.map(non_neg).unwrap_or(size / 8.0).min(outer);
    if size <= 0.0 || stroke <= 0.0 {
        return Shape::new();
    }
    let radius = outer - stroke * 0.5;
    if radius <= 0.0 {
        return Shape::new();
    }
    let center = [size * 0.5, size * 0.5];
    let full_segments = circle_segment_count(radius);
    let v = unit_progress(value);
    let mut shape = Shape::with_capacity(2);
    if track_color.a > 0.0 {
        let track_pts = ring_points(center, radius, 1.0, full_segments, true);
        shape = shape.stroke_with(track_pts, true, stroke, LineCap::Round, track_color);
    }
    if v > 0.0 && color.a > 0.0 {
        let closed = v >= 1.0;
        let arc_pts = ring_points(center, radius, v, full_segments, closed);
        shape = shape.stroke_with(arc_pts, closed, stroke, LineCap::Round, color);
    }
    shape
}

/// Smooth ease-in-out opacity curve (1.0 -> 0.5 -> 1.0 over 2 s), sampled symmetrically from a
/// cosine wave to match CSS `animate-pulse` (2 s ease-in-out) while staying in phase across the
/// window on the wall clock.
const SKELETON_PULSE_STOPS: &[(f32, f32)] = &[
    (0.0, 1.0),
    (0.0625, 0.981),
    (0.125, 0.927),
    (0.1875, 0.846),
    (0.25, 0.75),
    (0.3125, 0.654),
    (0.375, 0.573),
    (0.4375, 0.519),
    (0.5, 0.5),
    (0.5625, 0.519),
    (0.625, 0.573),
    (0.6875, 0.654),
    (0.75, 0.75),
    (0.8125, 0.846),
    (0.875, 0.927),
    (0.9375, 0.981),
    (1.0, 1.0),
];

const SKELETON_PULSE: Cycle = Cycle {
    period: 2.0,
    phase: 0.0,
    stops: SKELETON_PULSE_STOPS,
    still: 1.0,
    fps: rune_motion::AnimRate::DEFAULT_ICON_FPS,
};

const SKELETON_DEFAULT_HEIGHT: f32 = 14.0;
const SKELETON_LINE_GAP: f32 = 8.0;
const SKELETON_LAST_LINE_FRAC: f32 = 0.6;

fn non_neg(v: f32) -> f32 {
    if v.is_finite() { v.max(0.0) } else { 0.0 }
}

/// A pulsing loading placeholder for blocks, circles and multi-line text (`Skeleton`).
///
/// Fills with `k.c.surface_base` at `k.radius.sm` by default and pulses on a shared wall-clock
/// opacity [`Cycle`] (1.0 → 0.5 → 1.0 over 2 s at 30 fps by default; [`Self::fps`] overrides it,
/// including [`Cycle::DISPLAY_RATE`]), so every skeleton on screen stays in phase and rides the
/// runtime's loop-only step without repainting. Offscreen placeholders cost no frames, reduced
/// motion holds opacity `1.0`, and every bar is hidden from assistive technology
/// (`.a11y_hidden()`).
pub struct Skeleton {
    width: Option<f32>,
    height: f32,
    radius: Option<f32>,
    color: Option<Color>,
    lines: Option<usize>,
    fps: f32,
}

impl Skeleton {
    pub fn new() -> Skeleton {
        Skeleton {
            width: None,
            height: SKELETON_DEFAULT_HEIGHT,
            radius: None,
            color: None,
            lines: None,
            fps: rune_motion::AnimRate::DEFAULT_ICON_FPS,
        }
    }

    /// Fixed width in points (stretches to fill its container width when unset).
    pub fn width(mut self, w: f32) -> Self {
        self.width = Some(non_neg(w));
        self
    }

    /// Bar height in points (14 pt by default; applied to each bar when [`Self::lines`] is set).
    pub fn height(mut self, h: f32) -> Self {
        self.height = non_neg(h);
        self
    }

    /// Fixed width and height in points.
    pub fn size(mut self, w: f32, h: f32) -> Self {
        self.width = Some(non_neg(w));
        self.height = non_neg(h);
        self
    }

    /// A circular placeholder of `diameter` points (`d × d` with radius `d / 2`).
    pub fn circle(mut self, diameter: f32) -> Self {
        let d = non_neg(diameter);
        self.width = Some(d);
        self.height = d;
        self.radius = Some(d * 0.5);
        self.lines = None;
        self
    }

    /// Corner radius in points (`k.radius.sm` by default).
    pub fn radius(mut self, r: f32) -> Self {
        self.radius = Some(non_neg(r));
        self
    }

    /// Fill colour (`k.c.surface_base` by default).
    pub fn color(mut self, c: Color) -> Self {
        self.color = Some(c);
        self
    }

    /// Stack `count` keyed bars vertically, with the final bar at 60% width when `count > 1` so
    /// it reads as a paragraph of text.
    pub fn lines(mut self, count: usize) -> Self {
        self.lines = Some(count);
        self
    }

    /// Sample rate in Hz for the opacity pulse (`30.0` Hz by default). Follows
    /// [`rune_motion::AnimRate::from_fps`]: positive finite values clamp to `>= 1.0` Hz and wake
    /// on their own timer; `Cycle::DISPLAY_RATE` (`0.0`), non-positive, or non-finite values
    /// sample on every display frame.
    pub fn fps(mut self, fps: f32) -> Self {
        self.fps = rune_motion::AnimRate::from_fps(fps).fps();
        self
    }

    pub fn build(self, k: &Kit) -> El {
        let fill = self.color.unwrap_or(k.c.surface_base);
        let radius = self.radius.unwrap_or(k.radius.sm);
        let cycle = Cycle { fps: self.fps, ..SKELETON_PULSE };
        // Put `.a11y_hidden()` and `.cycle(...)` on every leaf bar so `CyclePaint` records each
        // bar for zero-repaint `loop_step` ticks (containers with children cannot take a cycle).
        let bar = |base: El| base.h(self.height).radius(radius).fill(fill).a11y_hidden().cycle(cycle);

        match self.lines {
            None => {
                let e = match self.width {
                    Some(w) => el().w(w),
                    None => el().w_full(),
                };
                bar(e)
            }
            Some(n) => {
                let mut stack = col().gap(SKELETON_LINE_GAP).a11y_hidden();
                stack = match self.width {
                    Some(w) => stack.w(w),
                    None => stack.w_full(),
                };
                for i in 0..n {
                    let line = el().key(format!("line-{i}"));
                    let line = if n > 1 && i + 1 == n {
                        line.w_frac(SKELETON_LAST_LINE_FRAC)
                    } else {
                        line.w_full()
                    };
                    stack = stack.child(bar(line));
                }
                stack
            }
        }
    }
}

impl Default for Skeleton {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod progress_tests {
    use rune::{Cx, El, Env, Runtime, col};

    use super::{Progress, ProgressCircle};
    use crate::Kit;

    fn find_a11y<'a>(v: &'a rune::rune_json::Value, key: &str) -> Option<&'a rune::rune_json::Value> {
        if v["key"] == key {
            return Some(v);
        }
        v["children"].as_array()?.iter().find_map(|c| find_a11y(c, key))
    }

    fn text_at<S: 'static>(rt: &Runtime<S>, suffix: &str) -> Option<String> {
        rt.elements()
            .into_iter()
            .find(|e| e.path.ends_with(suffix))
            .and_then(|e| e.text)
    }

    #[test]
    fn progress_and_circle_value_text_override_defaults() {
        fn view(_: &(), _: &mut Cx<()>) -> El {
            let k = Kit::neutral(true);
            col()
                .w(240.0)
                .gap(8.0)
                .child(Progress::new(Some(0.5)).label("Upload").show_value().build(&k).key("def"))
                .child(
                    Progress::new(Some(0.5))
                        .label("Yükleme")
                        .show_value()
                        .value_text("%50")
                        .build(&k)
                        .key("tr"),
                )
                .child(
                    Progress::new(Some(0.5))
                        .label("Hidden")
                        .value_text("%50")
                        .build(&k)
                        .key("a11y-only"),
                )
                .child(
                    Progress::new(None)
                        .label("Steps")
                        .show_value()
                        .value_text("3 / 5")
                        .build(&k)
                        .key("indet-text"),
                )
                .child(
                    Progress::new(None).label("Busy").show_value().build(&k).key("indet-default"),
                )
                .child(ProgressCircle::new(0.25).label("Sync").build(&k).key("ring-def"))
                .child(
                    ProgressCircle::new(0.5)
                        .label("Eşitleme")
                        .value_text("%50")
                        .build(&k)
                        .key("ring-tr"),
                )
        }

        let mut rt = Runtime::new((), view, (280.0, 240.0), Env::new(true, 1.0));
        rt.frame(0.0);

        let tree = rt.accessibility_json();

        // Default Progress keeps "{}%" in both visible text and a11y value.
        assert_eq!(text_at(&rt, "def/header/value").as_deref(), Some("50%"));
        let def = find_a11y(&tree, "def").expect("def node");
        assert_eq!(def["value"], "50%");
        assert_eq!(def["range"], rune::rune_json::json!([0.5, 0.0, 1.0, null]));

        // Custom value_text overrides both visible show_value text and a11y value.
        assert_eq!(text_at(&rt, "tr/header/value").as_deref(), Some("%50"));
        let tr = find_a11y(&tree, "tr").expect("tr node");
        assert_eq!(tr["value"], "%50");
        assert_eq!(tr["range"], rune::rune_json::json!([0.5, 0.0, 1.0, null]));

        // Without show_value(), value_text updates a11y without inserting a visible value label.
        assert_eq!(text_at(&rt, "a11y-only/header/value"), None);
        let a11y_only = find_a11y(&tree, "a11y-only").expect("a11y-only node");
        assert_eq!(a11y_only["value"], "%50");
        assert_eq!(a11y_only["range"], rune::rune_json::json!([0.5, 0.0, 1.0, null]));

        // Indeterminate Progress supports custom value_text without emitting numeric range.
        assert_eq!(text_at(&rt, "indet-text/header/value").as_deref(), Some("3 / 5"));
        let indet_text = find_a11y(&tree, "indet-text").expect("indet-text node");
        assert_eq!(indet_text["value"], "3 / 5");
        assert!(indet_text["range"].is_null());

        // Indeterminate Progress without value_text keeps empty value and range.
        assert_eq!(text_at(&rt, "indet-default/header/value"), None);
        let indet_def = find_a11y(&tree, "indet-default").expect("indet-default node");
        assert!(indet_def["value"].is_null());
        assert!(indet_def["range"].is_null());

        // ProgressCircle defaults to "{}%" and accepts custom value_text matching Slider.
        let ring_def = find_a11y(&tree, "ring-def").expect("ring-def node");
        assert_eq!(ring_def["value"], "25%");
        assert_eq!(ring_def["range"], rune::rune_json::json!([0.25, 0.0, 1.0, null]));

        let ring_tr = find_a11y(&tree, "ring-tr").expect("ring-tr node");
        assert_eq!(ring_tr["value"], "%50");
        assert_eq!(ring_tr["range"], rune::rune_json::json!([0.5, 0.0, 1.0, null]));
    }
}

#[cfg(test)]
#[path = "feedback/progress_circle_tests.rs"]
mod progress_circle_tests;

#[cfg(test)]
#[path = "feedback/progress_overrides_tests.rs"]
mod progress_overrides_tests;
