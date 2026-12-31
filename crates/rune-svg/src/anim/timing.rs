//! Declarative animation timing: SMIL clock values, CSS durations, easing functions,
//! O(1) iteration/repeat evaluation, and bounded [`SvgTimeline`] computation.

use std::time::Duration;

use super::{MAX_ANIM_BEGINS, MAX_REPEAT_COUNT, MAX_TIMELINE_CYCLE_MS, SvgTimeline};

/// Maximum finite duration accepted for a single parsed clock value (1 year in seconds).
const MAX_CLOCK_SECS: f64 = 31_536_000.0;

/// Step position for CSS `steps(n, <position>)`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum StepPos {
    JumpStart,
    JumpEnd,
    JumpNone,
    JumpBoth,
}

/// Segment easing function shared by SMIL `keySplines` and CSS `animation-timing-function`.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(crate) enum Easing {
    #[default]
    Linear,
    CubicBezier(f32, f32, f32, f32),
    Steps {
        count: u32,
        pos: StepPos,
    },
}

impl Easing {
    pub(crate) const EASE: Self = Self::CubicBezier(0.25, 0.1, 0.25, 1.0);
    pub(crate) const EASE_IN: Self = Self::CubicBezier(0.42, 0.0, 1.0, 1.0);
    pub(crate) const EASE_OUT: Self = Self::CubicBezier(0.0, 0.0, 0.58, 1.0);
    pub(crate) const EASE_IN_OUT: Self = Self::CubicBezier(0.42, 0.0, 0.58, 1.0);

    /// Evaluates the easing curve for normalized segment progress `t` in `0.0..=1.0`.
    pub(crate) fn eval(self, t: f64) -> f64 {
        if !t.is_finite() {
            return 0.0;
        }
        let t = t.clamp(0.0, 1.0);
        match self {
            Self::Linear => t,
            Self::CubicBezier(x1, y1, x2, y2) => {
                eval_cubic_bezier(t, f64::from(x1), f64::from(y1), f64::from(x2), f64::from(y2))
            }
            Self::Steps { count, pos } => eval_steps(t, count, pos),
        }
    }

    /// Parses a CSS `<easing-function>` token.
    pub(crate) fn parse_css(raw: &str) -> Option<Self> {
        let s = raw.trim();
        if s.eq_ignore_ascii_case("linear") {
            return Some(Self::Linear);
        }
        if s.eq_ignore_ascii_case("ease") {
            return Some(Self::EASE);
        }
        if s.eq_ignore_ascii_case("ease-in") {
            return Some(Self::EASE_IN);
        }
        if s.eq_ignore_ascii_case("ease-out") {
            return Some(Self::EASE_OUT);
        }
        if s.eq_ignore_ascii_case("ease-in-out") {
            return Some(Self::EASE_IN_OUT);
        }
        if s.eq_ignore_ascii_case("step-start") {
            return Some(Self::Steps {
                count: 1,
                pos: StepPos::JumpStart,
            });
        }
        if s.eq_ignore_ascii_case("step-end") {
            return Some(Self::Steps {
                count: 1,
                pos: StepPos::JumpEnd,
            });
        }
        let open = s.find('(')?;
        let close = s.strip_suffix(')')?;
        let name = s[..open].trim();
        let args = close[open + 1..].trim();
        if name.eq_ignore_ascii_case("cubic-bezier") {
            let mut it = args.split(',').map(str::trim);
            let x1: f32 = it.next()?.parse().ok()?;
            let y1: f32 = it.next()?.parse().ok()?;
            let x2: f32 = it.next()?.parse().ok()?;
            let y2: f32 = it.next()?.parse().ok()?;
            if it.next().is_some() {
                return None;
            }
            if !(x1.is_finite() && y1.is_finite() && x2.is_finite() && y2.is_finite()) {
                return None;
            }
            if !(0.0..=1.0).contains(&x1) || !(0.0..=1.0).contains(&x2) {
                return None;
            }
            return Some(Self::CubicBezier(
                x1,
                y1.clamp(-10.0, 10.0),
                x2,
                y2.clamp(-10.0, 10.0),
            ));
        }
        if name.eq_ignore_ascii_case("steps") {
            let mut it = args.split(',').map(str::trim);
            let count: u32 = it.next()?.parse().ok()?;
            let pos = match it.next() {
                None => StepPos::JumpEnd,
                Some(p) if p.eq_ignore_ascii_case("start") || p.eq_ignore_ascii_case("jump-start") => {
                    StepPos::JumpStart
                }
                Some(p) if p.eq_ignore_ascii_case("end") || p.eq_ignore_ascii_case("jump-end") => {
                    StepPos::JumpEnd
                }
                Some(p) if p.eq_ignore_ascii_case("jump-none") => StepPos::JumpNone,
                Some(p) if p.eq_ignore_ascii_case("jump-both") => StepPos::JumpBoth,
                Some(_) => return None,
            };
            if it.next().is_some() {
                return None;
            }
            let min_count = if pos == StepPos::JumpNone { 2 } else { 1 };
            if count < min_count {
                return None;
            }
            return Some(Self::Steps {
                count: count.min(10_000),
                pos,
            });
        }
        None
    }

    /// Parses one SMIL `keySplines` quadruple (`x1 y1 x2 y2`, comma/whitespace separated).
    pub(crate) fn parse_smil_spline(raw: &str) -> Option<Self> {
        let mut cur = crate::compile::shapes::NumCursor::new(raw);
        let x1 = cur.next_f32()?;
        let y1 = cur.next_f32()?;
        let x2 = cur.next_f32()?;
        let y2 = cur.next_f32()?;
        cur.skip_sep();
        if cur.peek().is_some() {
            return None;
        }
        if ![x1, y1, x2, y2]
            .iter()
            .all(|v| v.is_finite() && (0.0..=1.0).contains(v))
        {
            return None;
        }
        Some(Self::CubicBezier(x1, y1, x2, y2))
    }
}

fn eval_cubic_bezier(x: f64, x1: f64, y1: f64, x2: f64, y2: f64) -> f64 {
    if x <= 0.0 {
        return 0.0;
    }
    if x >= 1.0 {
        return 1.0;
    }
    let sample = |u: f64, p1: f64, p2: f64| -> f64 {
        let inv = 1.0 - u;
        3.0 * inv * inv * u * p1 + 3.0 * inv * u * u * p2 + u * u * u
    };
    let deriv = |u: f64, p1: f64, p2: f64| -> f64 {
        let inv = 1.0 - u;
        3.0 * inv * inv * p1 + 6.0 * inv * u * (p2 - p1) + 3.0 * u * u * (1.0 - p2)
    };
    let mut lo = 0.0;
    let mut hi = 1.0;
    let mut u = x;
    for _ in 0..8 {
        let err = sample(u, x1, x2) - x;
        if err.abs() < 1e-6 {
            let y = sample(u, y1, y2);
            return if y.is_finite() { y } else { x };
        }
        if err < 0.0 {
            lo = u;
        } else {
            hi = u;
        }
        let d = deriv(u, x1, x2);
        if d.abs() > 1e-6 {
            let next = u - err / d;
            if next > lo && next < hi {
                u = next;
                continue;
            }
        }
        u = 0.5 * (lo + hi);
    }
    for _ in 0..12 {
        let err = sample(u, x1, x2) - x;
        if err.abs() < 1e-6 {
            break;
        }
        if err < 0.0 {
            lo = u;
        } else {
            hi = u;
        }
        u = 0.5 * (lo + hi);
    }
    let y = sample(u, y1, y2);
    if y.is_finite() { y } else { x }
}

fn eval_steps(t: f64, count: u32, pos: StepPos) -> f64 {
    let n = f64::from(count.max(1));
    let mut step = (t * n).floor();
    if matches!(pos, StepPos::JumpStart | StepPos::JumpBoth) {
        step += 1.0;
    }
    let jumps = match pos {
        StepPos::JumpStart | StepPos::JumpEnd => n,
        StepPos::JumpNone => (n - 1.0).max(1.0),
        StepPos::JumpBoth => n + 1.0,
    };
    if t >= 1.0 {
        return 1.0;
    }
    (step.clamp(0.0, jumps) / jumps).clamp(0.0, 1.0)
}

/// SMIL `calcMode` interpolation mode.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum CalcMode {
    Discrete,
    #[default]
    Linear,
    Paced,
    Spline,
}

impl CalcMode {
    pub(crate) fn parse(raw: Option<&str>, default: Self) -> Self {
        match raw.map(str::trim) {
            Some("discrete") => Self::Discrete,
            Some("linear") => Self::Linear,
            Some("paced") => Self::Paced,
            Some("spline") => Self::Spline,
            _ => default,
        }
    }
}

/// Iteration count (SMIL `repeatCount` / CSS `animation-iteration-count`).
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum RepeatCount {
    Finite(f64),
    Indefinite,
}

impl Default for RepeatCount {
    fn default() -> Self {
        Self::Finite(1.0)
    }
}

/// Fill behavior outside the active interval (SMIL `fill` / CSS `animation-fill-mode`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum FillMode {
    #[default]
    None,
    Forwards,
    Backwards,
    Both,
}

/// Playback direction (CSS `animation-direction`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum Direction {
    #[default]
    Normal,
    Reverse,
    Alternate,
    AlternateReverse,
}

/// Timing specification for one declarative animation track.
#[derive(Clone, Debug)]
pub(crate) struct TimingSpec {
    /// Sorted, non-empty start offsets in seconds (capped at [`MAX_ANIM_BEGINS`]).
    pub(crate) begins: Box<[f64]>,
    /// Simple duration in seconds; `None` represents an indefinite simple duration (e.g. `<set>`
    /// without `dur`).
    pub(crate) dur: Option<f64>,
    /// Optional explicit end offset in seconds (SMIL `end`).
    pub(crate) end: Option<f64>,
    pub(crate) repeat_count: RepeatCount,
    /// Optional total repeat duration cap in seconds (SMIL `repeatDur`).
    pub(crate) repeat_dur: Option<f64>,
    pub(crate) fill: FillMode,
    pub(crate) direction: Direction,
    pub(crate) paused: bool,
}

impl TimingSpec {
    /// Evaluates normalized local progress in `0.0..=1.0` at `t_secs` in O(log `begins.len()`)
    /// time (strictly O(1) with respect to `repeat_count` and `t_secs`).
    pub(crate) fn sample(&self, t_secs: f64) -> Option<f64> {
        if !t_secs.is_finite() || self.begins.is_empty() {
            return None;
        }
        let t = if self.paused { 0.0 } else { t_secs.max(0.0) };
        let idx = self.begins.partition_point(|&b| b <= t);
        if idx == 0 {
            return if matches!(self.fill, FillMode::Backwards | FillMode::Both) {
                Some(apply_direction(0.0, false, self.direction))
            } else {
                None
            };
        }
        let begin = self.begins[idx - 1];
        let Some(dur) = self.dur else {
            // Indefinite simple duration (e.g. `<set to="..." begin="1s"/>`).
            if let Some(end_t) = self.end
                && t >= end_t
            {
                return matches!(self.fill, FillMode::Forwards | FillMode::Both).then_some(0.0);
            }
            return Some(0.0);
        };
        if dur <= 0.0 {
            return if matches!(self.fill, FillMode::Forwards | FillMode::Both) {
                Some(apply_direction(1.0, false, self.direction))
            } else {
                None
            };
        }
        let mut active_dur = match self.repeat_count {
            RepeatCount::Finite(n) => {
                if n <= 0.0 {
                    0.0
                } else {
                    (dur * n).min(f64::MAX)
                }
            }
            RepeatCount::Indefinite => f64::INFINITY,
        };
        if let Some(rd) = self.repeat_dur {
            active_dur = active_dur.min(rd.max(0.0));
        }
        let mut active_end = if active_dur.is_infinite() {
            f64::INFINITY
        } else {
            begin + active_dur
        };
        if let Some(end_t) = self.end {
            active_end = active_end.min(end_t);
        }
        if active_end <= begin {
            return if matches!(self.fill, FillMode::Forwards | FillMode::Both) {
                Some(apply_direction(1.0, false, self.direction))
            } else {
                None
            };
        }
        if t >= active_end {
            if !matches!(self.fill, FillMode::Forwards | FillMode::Both) {
                return None;
            }
            let elapsed = active_end - begin;
            let total_iters = elapsed / dur;
            if !total_iters.is_finite() {
                return Some(apply_direction(1.0, false, self.direction));
            }
            let rounded = total_iters.round();
            let (iter_idx, local) = if rounded >= 1.0 && (total_iters - rounded).abs() < 1e-9 {
                (rounded - 1.0, 1.0)
            } else {
                let fl = total_iters.floor();
                (fl, (total_iters - fl).clamp(0.0, 1.0))
            };
            let is_odd = iter_idx.rem_euclid(2.0) >= 0.5;
            return Some(apply_direction(local, is_odd, self.direction));
        }
        let elapsed = (t - begin).max(0.0);
        let iter_f = (elapsed / dur).floor();
        let rem = elapsed.rem_euclid(dur);
        let local = (rem / dur).clamp(0.0, 1.0);
        let is_odd = iter_f.is_finite() && iter_f.rem_euclid(2.0) >= 0.5;
        Some(apply_direction(local, is_odd, self.direction))
    }

    /// Returns `(is_indefinite, finite_end_secs, cycle_period_secs)` for timeline aggregation.
    fn summary(&self) -> (bool, f64, f64) {
        let last_begin = self.begins.last().copied().unwrap_or(0.0);
        let Some(dur) = self.dur else {
            return match self.end {
                Some(e) if e.is_finite() => (false, e.max(0.0), 0.0),
                _ => (true, 0.0, 0.0),
            };
        };
        if dur <= 0.0 {
            return (false, last_begin.max(0.0), 0.0);
        }
        let alt_mul = if matches!(self.direction, Direction::Alternate | Direction::AlternateReverse) {
            2.0
        } else {
            1.0
        };
        let period = (dur * alt_mul).min(MAX_CLOCK_SECS);
        let mut active_dur = match self.repeat_count {
            RepeatCount::Finite(n) => dur * n.clamp(0.0, MAX_REPEAT_COUNT),
            RepeatCount::Indefinite => f64::INFINITY,
        };
        if let Some(rd) = self.repeat_dur {
            active_dur = active_dur.min(rd.max(0.0));
        }
        if let Some(end_t) = self.end
            && end_t.is_finite()
        {
            let capped = (last_begin + active_dur).min(end_t).max(0.0);
            return (false, capped.min(MAX_CLOCK_SECS), period);
        }
        if active_dur.is_infinite() {
            (true, 0.0, period)
        } else {
            (false, (last_begin + active_dur).clamp(0.0, MAX_CLOCK_SECS), period)
        }
    }
}

#[inline]
fn apply_direction(local: f64, is_odd_iter: bool, dir: Direction) -> f64 {
    let rev = match dir {
        Direction::Normal => false,
        Direction::Reverse => true,
        Direction::Alternate => is_odd_iter,
        Direction::AlternateReverse => !is_odd_iter,
    };
    if rev { 1.0 - local } else { local }
}

/// Parses a SMIL clock value or CSS `<time>` into seconds.
///
/// Supports `ms`, `s`, `min`, `h`, full/partial clock values (`hh:mm:ss.f`, `mm:ss.f`), and
/// (when `allow_unitless` is true) bare numeric seconds. Rejects event triggers, syncbases,
/// `indefinite`, and non-finite values.
pub(crate) fn parse_clock_value(raw: &str, allow_negative: bool, allow_unitless: bool) -> Option<f64> {
    let s = raw.trim();
    if s.is_empty() {
        return None;
    }
    let (neg, rest) = if let Some(r) = s.strip_prefix('-') {
        if !allow_negative {
            return None;
        }
        (true, r.trim_start())
    } else if let Some(r) = s.strip_prefix('+') {
        (false, r.trim_start())
    } else {
        (false, s)
    };
    let val = if rest.contains(':') {
        let mut parts = rest.split(':');
        let a: f64 = parts.next()?.parse().ok()?;
        let b: f64 = parts.next()?.parse().ok()?;
        match (parts.next(), parts.next()) {
            (None, _) => {
                if a < 0.0 || b < 0.0 {
                    return None;
                }
                a * 60.0 + b
            }
            (Some(c_str), None) => {
                let c: f64 = c_str.parse().ok()?;
                if a < 0.0 || b < 0.0 || c < 0.0 {
                    return None;
                }
                a * 3600.0 + b * 60.0 + c
            }
            _ => return None,
        }
    } else if let Some(num) = strip_suffix_ci(rest, "ms") {
        num.trim().parse::<f64>().ok()? * 0.001
    } else if let Some(num) = strip_suffix_ci(rest, "min") {
        num.trim().parse::<f64>().ok()? * 60.0
    } else if let Some(num) = strip_suffix_ci(rest, "s") {
        num.trim().parse::<f64>().ok()?
    } else if let Some(num) = strip_suffix_ci(rest, "h") {
        num.trim().parse::<f64>().ok()? * 3600.0
    } else if allow_unitless {
        rest.parse::<f64>().ok()?
    } else {
        return None;
    };
    if !val.is_finite() || val < 0.0 {
        return None;
    }
    let clamped = val.min(MAX_CLOCK_SECS);
    Some(if neg { -clamped } else { clamped })
}

/// Parses a CSS `<time>` (`s` or `ms` required).
pub(crate) fn parse_css_time(raw: &str, allow_negative: bool) -> Option<f64> {
    let s = raw.trim();
    if strip_suffix_ci(s, "ms").is_none() && strip_suffix_ci(s, "s").is_none() {
        return None;
    }
    parse_clock_value(s, allow_negative, false)
}

/// Parses a SMIL `begin` semicolon-separated list, skipping interactive/event/syncbase triggers
/// and `indefinite`. Returns `None` if `begin` was explicitly provided with zero clock offsets
/// (so an event-only `begin="click"` animation stays dormant rather than starting at `0s`).
pub(crate) fn parse_smil_begins(raw: Option<&str>) -> Option<Box<[f64]>> {
    let Some(raw) = raw else {
        return Some(Box::new([0.0]));
    };
    let mut out = Vec::new();
    for part in raw.split(';') {
        if out.len() >= MAX_ANIM_BEGINS {
            break;
        }
        if let Some(t) = parse_clock_value(part, true, true) {
            out.push(t);
        }
    }
    if out.is_empty() {
        return None;
    }
    out.sort_unstable_by(f64::total_cmp);
    out.dedup_by(|a, b| (*a - *b).abs() < 1e-9);
    Some(out.into_boxed_slice())
}

/// Parses a SMIL `repeatCount` or CSS `animation-iteration-count`.
pub(crate) fn parse_repeat_count(raw: &str, allow_infinite_kw: bool) -> Option<RepeatCount> {
    let s = raw.trim();
    if s.eq_ignore_ascii_case("indefinite")
        || (allow_infinite_kw && s.eq_ignore_ascii_case("infinite"))
    {
        return Some(RepeatCount::Indefinite);
    }
    let v: f64 = s.parse().ok()?;
    if !v.is_finite() || v < 0.0 {
        return None;
    }
    Some(RepeatCount::Finite(v.min(MAX_REPEAT_COUNT)))
}

fn strip_suffix_ci<'a>(s: &'a str, suffix: &str) -> Option<&'a str> {
    if s.len() < suffix.len() {
        return None;
    }
    let split = s.len() - suffix.len();
    if !s.is_char_boundary(split) {
        return None;
    }
    s[split..].eq_ignore_ascii_case(suffix).then_some(&s[..split])
}

fn gcd_u64(mut a: u64, mut b: u64) -> u64 {
    while b != 0 {
        let r = a % b;
        a = b;
        b = r;
    }
    a
}

fn secs_to_duration(secs: f64) -> Duration {
    if !secs.is_finite() || secs <= 0.0 {
        return Duration::ZERO;
    }
    Duration::from_secs_f64(secs.min(MAX_CLOCK_SECS))
}

/// Aggregates timing metadata across all tracks into a public [`SvgTimeline`].
pub(crate) fn compute_timeline<'a>(timings: impl Iterator<Item = &'a TimingSpec>) -> SvgTimeline {
    let mut track_count = 0usize;
    let mut is_indefinite = false;
    let mut finite_max = 0.0f64;
    let mut max_period = 0.0f64;
    let mut lcm_ms: Option<u64> = None;
    let mut lcm_overflow = false;

    for t in timings {
        track_count = track_count.saturating_add(1);
        if t.paused {
            continue;
        }
        let (indef, fin_end, period) = t.summary();
        if period > max_period {
            max_period = period;
        }
        if indef {
            is_indefinite = true;
            if period > 0.0 && !lcm_overflow {
                let ms_f = (period * 1000.0).round();
                if !ms_f.is_finite() || ms_f < 1.0 || ms_f > MAX_TIMELINE_CYCLE_MS as f64 {
                    lcm_overflow = true;
                    lcm_ms = None;
                } else {
                    let ms = ms_f as u64;
                    lcm_ms = match lcm_ms {
                        None => Some(ms),
                        Some(cur) => {
                            let g = gcd_u64(cur, ms).max(1);
                            match (cur / g).checked_mul(ms) {
                                Some(next) if next <= MAX_TIMELINE_CYCLE_MS => Some(next),
                                _ => {
                                    lcm_overflow = true;
                                    None
                                }
                            }
                        }
                    };
                }
            }
        } else if fin_end > finite_max {
            finite_max = fin_end;
        }
    }

    SvgTimeline {
        track_count,
        is_indefinite,
        finite_duration: secs_to_duration(finite_max),
        cycle_duration: if is_indefinite && !lcm_overflow {
            lcm_ms.map(Duration::from_millis)
        } else {
            None
        },
        max_period: secs_to_duration(max_period),
    }
}
