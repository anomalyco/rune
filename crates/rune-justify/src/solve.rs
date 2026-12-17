//! The fitting pass: each candidate line's spacing and cost, and the dynamic program over break
//! points that picks a paragraph's breaks together.

use crate::{Ending, Invalid, Layout, Line, LineCount, Mode, Options, Paragraph};

const CUBE_ROOT_2: f64 = 1.259_921_049_894_873_2;

#[inline]
fn cube(v: f64) -> f64 {
    v * v * v
}

/// `Math.sign`: zero stays zero.
#[inline]
fn sign(v: f64) -> f64 {
    if v > 0.0 { 1.0 } else if v < 0.0 { -1.0 } else { 0.0 }
}

#[inline]
fn max_line_cost(words: usize) -> f64 {
    f64::MAX / ((words.saturating_add(2) as f64) * 2.0)
}

fn overflow_cost(residual: f64, mode: Mode) -> f64 {
    match mode {
        Mode::Balanced => 1e6 + residual * residual * 1e4,
        Mode::Strict => 1e4 + residual * residual * 100.0,
    }
}

#[inline]
fn clamp_finite(v: f64) -> f64 {
    v.clamp(-f64::MAX, f64::MAX)
}

#[inline]
fn space_flex_budget(gaps: f64, space: f64, flex: f64) -> f64 {
    if gaps <= 0.0 || space <= 0.0 || flex <= 0.0 {
        return 0.0;
    }
    let total = gaps * (space * flex);
    if total == 0.0 { gaps * space * flex } else { total }
}

/// Non-negative real `m * 2^e` with `m == 0.0` (and `e == 0`) or `m` in `[1.0, 2.0)`, keeping
/// flexibility-budget ratios and spacing shares exact when raw `f64` products or sums overflow.
#[derive(Clone, Copy)]
struct Scaled {
    m: f64,
    e: i32,
}

impl Scaled {
    const ZERO: Self = Self { m: 0.0, e: 0 };

    #[inline]
    fn from_f64(v: f64) -> Self {
        debug_assert!(v.is_finite() && v >= 0.0);
        if v == 0.0 {
            return Self::ZERO;
        }
        let bits = v.to_bits();
        let raw_exp = ((bits >> 52) & 0x7ff) as i32;
        if raw_exp == 0 {
            // Subnormal: multiply by 2^54 (exact power of two) to normalize into normal range.
            let norm = (v * f64::from_bits(0x4350_0000_0000_0000)).to_bits();
            let e = ((norm >> 52) & 0x7ff) as i32 - 1023 - 54;
            let m = f64::from_bits((norm & 0x000f_ffff_ffff_ffff) | 0x3ff0_0000_0000_0000);
            Self { m, e }
        } else {
            let e = raw_exp - 1023;
            let m = f64::from_bits((bits & 0x000f_ffff_ffff_ffff) | 0x3ff0_0000_0000_0000);
            Self { m, e }
        }
    }

    #[inline]
    fn norm(mut m: f64, mut e: i32) -> Self {
        if m == 0.0 {
            return Self::ZERO;
        }
        if m >= 2.0 {
            m *= 0.5;
            e += 1;
        } else if m < 1.0 {
            m *= 2.0;
            e -= 1;
        }
        Self { m, e }
    }

    #[inline]
    fn times(self, rhs: Self) -> Self {
        if self.m == 0.0 || rhs.m == 0.0 {
            return Self::ZERO;
        }
        Self::norm(self.m * rhs.m, self.e + rhs.e)
    }

    #[inline]
    fn plus(self, rhs: Self) -> Self {
        if self.m == 0.0 {
            return rhs;
        }
        if rhs.m == 0.0 {
            return self;
        }
        let (hi, lo) = if self.e >= rhs.e { (self, rhs) } else { (rhs, self) };
        let shift = hi.e - lo.e;
        if shift > 60 {
            return hi;
        }
        let scale = f64::from_bits(((1023 - shift) as u64) << 52);
        Self::norm(hi.m + lo.m * scale, hi.e)
    }

    #[inline]
    fn over(self, rhs: Self) -> Self {
        debug_assert!(rhs.m > 0.0);
        if self.m == 0.0 || rhs.m == 0.0 {
            return Self::ZERO;
        }
        Self::norm(self.m / rhs.m, self.e - rhs.e)
    }

    #[inline]
    fn at_most(self, rhs: Self) -> bool {
        if self.m == 0.0 {
            true
        } else if rhs.m == 0.0 {
            false
        } else {
            self.e < rhs.e || (self.e == rhs.e && self.m <= rhs.m)
        }
    }

    #[inline]
    fn min(self, rhs: Self) -> Self {
        if self.at_most(rhs) { self } else { rhs }
    }

    #[inline]
    fn max(self, rhs: Self) -> Self {
        if self.at_most(rhs) { rhs } else { self }
    }

    #[inline]
    fn to_f64(self) -> f64 {
        if self.m == 0.0 || self.e < -1075 {
            return 0.0;
        }
        if self.e > 1023 {
            return f64::MAX;
        }
        if self.e >= -1022 {
            let bits = (self.m.to_bits() & 0x000f_ffff_ffff_ffff) | (((self.e + 1023) as u64) << 52);
            f64::from_bits(bits)
        } else {
            // Subnormal range `-1075..=-1023`: scale by `2^(e + 54)` (normal) then `2^-54`.
            let scaled = self.m * f64::from_bits(((self.e + 1023 + 54) as u64) << 52);
            scaled * f64::from_bits(0x3c90_0000_0000_0000)
        }
    }
}

#[inline]
fn scaled_capacity(gaps: f64, space: f64, flex: f64, chars: f64, tracking: f64) -> Scaled {
    let sp = Scaled::from_f64(gaps).times(Scaled::from_f64(space)).times(Scaled::from_f64(flex));
    let tr = Scaled::from_f64(chars).times(Scaled::from_f64(tracking));
    sp.plus(tr)
}

/// Returns the finite value closest to `candidate` between `0.0` and `candidate` (inclusive)
/// satisfying a downward-monotone predicate `fits`, in at most 63 steps via IEEE-754 `u64`
/// bit-level binary search. Returns `0.0` immediately when `candidate == 0.0` or `!fits(0.0)`.
fn bisect_toward_zero(candidate: f64, fits: impl Fn(f64) -> bool) -> f64 {
    debug_assert!(candidate.is_finite());
    if candidate == 0.0 {
        return 0.0;
    }
    if fits(candidate) {
        return candidate;
    }
    if !fits(0.0) {
        return 0.0;
    }
    let dir = candidate.signum();
    let mut lo = 0u64;
    let mut hi = candidate.abs().to_bits();
    while lo < hi {
        let mid = lo + (hi - lo).div_ceil(2);
        if fits(dir * f64::from_bits(mid)) {
            lo = mid;
        } else {
            hi = mid - 1;
        }
    }
    if lo == 0 { 0.0 } else { dir * f64::from_bits(lo) }
}

/// Shrinks `val` toward zero until both `val * count` and `base + val * count` are finite.
fn cap_scaled_term(val: f64, count: f64, base: f64) -> f64 {
    if count <= 0.0 || val == 0.0 {
        return val;
    }
    bisect_toward_zero(val, |v| {
        let prod = v * count;
        prod.is_finite() && (base + prod).is_finite()
    })
}

fn span_bounds(s: &[f64]) -> (f64, f64) {
    let Some((&first, rest)) = s.split_first() else {
        return (0.0, 0.0);
    };
    let (mut lo, mut hi) = (first, first);
    for &v in rest {
        lo = lo.min(v);
        hi = hi.max(v);
    }
    (lo, hi)
}

fn validate<'a>(p: &Paragraph, measure: &'a [f64], o: &Options) -> Result<&'a [f64], Invalid> {
    if measure.is_empty() || measure.iter().any(|w| !w.is_finite() || *w <= 0.0) {
        return Err(Invalid::Measure);
    }
    let n = p.len();
    let gaps_ok = if n == 0 {
        p.gaps.is_empty() && p.opportunities.is_empty()
    } else {
        (p.gaps.len() == n || p.gaps.len() == n + 1) && p.opportunities.len() == p.gaps.len()
    };
    let lengths_ok = p.widths.len() == n + 1
        && p.characters.len() == n + 1
        && p.inner.len() == n + 1
        && p.end_hangs.len() == n
        && p.start_hangs.len() == n
        && gaps_ok;
    let all_finite = |s: &[f64]| s.iter().all(|v| v.is_finite());
    let non_negative = |s: &[f64]| s.iter().all(|v| v.is_finite() && *v >= 0.0);
    let protrusions_ok = |opt: &Option<Vec<f64>>| opt.as_ref().is_none_or(|v| v.len() == n && non_negative(v));
    if !lengths_ok
        || !all_finite(&p.widths)
        || !all_finite(&p.characters)
        || !all_finite(&p.inner)
        || !all_finite(&p.gaps)
        || !all_finite(&p.opportunities)
        || !p.characters.windows(2).all(|w| w[1] >= w[0])
        || !p.inner.windows(2).all(|w| w[1] >= w[0])
        || !p.opportunities.windows(2).all(|w| w[1] >= w[0])
        || !non_negative(&p.end_hangs)
        || !non_negative(&p.start_hangs)
        || !protrusions_ok(&p.start_protrusions)
        || !protrusions_ok(&p.end_protrusions)
    {
        return Err(Invalid::Measure);
    }
    let (width_lo, width_hi) = span_bounds(&p.widths);
    let (gap_lo, gap_hi) = span_bounds(&p.gaps);
    let width_span = width_hi - width_lo;
    let gap_span = gap_hi - gap_lo;
    let opp_lo = p.opportunities.first().copied().unwrap_or(0.0);
    let opp_hi = p.opportunities.last().copied().unwrap_or(0.0);
    let inner_lo = p.inner.first().copied().unwrap_or(0.0);
    let inner_hi = p.inner.last().copied().unwrap_or(0.0);
    let char_lo = p.characters.first().copied().unwrap_or(0.0);
    let char_hi = p.characters.last().copied().unwrap_or(0.0);
    if !width_span.is_finite()
        || !gap_span.is_finite()
        || !(width_span + gap_span).is_finite()
        || !(width_span + gap_hi - gap_lo).is_finite()
        || !(-width_span + gap_lo - gap_hi).is_finite()
        || !(opp_hi - opp_lo).is_finite()
        || !(opp_hi + inner_hi).is_finite()
        || !(opp_hi - opp_lo + inner_hi - inner_lo).is_finite()
        || !(char_hi - char_lo + n as f64).is_finite()
        || !(char_hi + n as f64).is_finite()
    {
        return Err(Invalid::Measure);
    }
    if o.lines == Some(LineCount::Exactly(0)) {
        return Err(Invalid::LineCount);
    }
    let numeric = [o.stretch, o.shrink, o.tracking, o.compression_penalty, o.emergency_stretch, o.hanging, o.opening, o.protrusion, o.adjacent_penalty, o.last_line, o.widow_penalty];
    if numeric.iter().any(|v| !v.is_finite() || *v < 0.0) || [o.shrink, o.last_line, o.hanging, o.opening, o.protrusion].iter().any(|v| *v > 1.0) {
        return Err(Invalid::Policy);
    }
    if !p.is_empty() && !(p.space > 0.0 && p.space.is_finite()) {
        return Err(Invalid::Space);
    }
    Ok(measure)
}

/// Scores the line of words `start..end` set to `width` into `out`.
fn fit(p: &Paragraph, start: usize, end: usize, width: f64, o: &Options, emergency: bool, out: &mut Line) {
    let gaps = p.opportunities(start, end);
    let chars = p.characters(start, end);
    let natural = p.natural(start, end);
    let last = end == p.len();
    let hanging = (p.end_hangs[end - 1] * o.hanging).max(p.end_protrusions.as_ref().map_or(0.0, |e| e[end - 1]) * o.protrusion);
    let opening = match &p.start_protrusions {
        Some(s) => s[start] * o.protrusion,
        None => p.start_hangs[start] * o.opening,
    };
    let target = clamp_finite(width + hanging + opening);
    let delta = if last && natural <= target { 0.0 } else { clamp_finite(target - natural) };
    let flex = if delta >= 0.0 { o.stretch } else { o.shrink };
    let space_budget = space_flex_budget(gaps, p.space, flex);
    let track_budget = chars * o.tracking;
    let capacity = space_budget + track_budget;
    let s = sign(delta);
    let (ratio, word_spacing, tracking, residual, unbounded) = if delta == 0.0 {
        (0.0, 0.0, 0.0, 0.0, 0.0)
    } else if capacity == 0.0 {
        (0.0, 0.0, 0.0, delta, s * f64::INFINITY)
    } else if capacity.is_finite() {
        let ratio = (delta.abs() / capacity).min(1.0);
        let word_spacing = if gaps > 0.0 { clamp_finite(s * ratio * space_budget / gaps) } else { 0.0 };
        let tracking = s * ratio * o.tracking;
        let residual = delta - s * ratio * capacity;
        (ratio, word_spacing, tracking, residual, delta / capacity)
    } else {
        let abs_delta_s = Scaled::from_f64(delta.abs());
        let per_gap_s = Scaled::from_f64(p.space).times(Scaled::from_f64(flex));
        let track_s = Scaled::from_f64(o.tracking);
        let cap_s = Scaled::from_f64(gaps).times(per_gap_s).plus(Scaled::from_f64(chars).times(track_s));
        let max_ws = clamp_finite(p.space * flex);
        if cap_s.m == 0.0 {
            (0.0, 0.0, 0.0, delta, s * f64::INFINITY)
        } else if abs_delta_s.at_most(cap_s) {
            let ratio_s = abs_delta_s.over(cap_s);
            let ratio = ratio_s.to_f64().min(1.0);
            let word_spacing = if gaps > 0.0 { (s * ratio_s.times(per_gap_s).to_f64()).clamp(-max_ws, max_ws) } else { 0.0 };
            let tracking = if chars > 0.0 { (s * ratio_s.times(track_s).to_f64()).clamp(-o.tracking, o.tracking) } else { 0.0 };
            (ratio, word_spacing, tracking, 0.0, s * ratio)
        } else {
            let raw_unbounded = abs_delta_s.over(cap_s);
            let unbounded = s * if raw_unbounded.e > 1023 { f64::INFINITY } else { raw_unbounded.to_f64() };
            let word_spacing = if gaps > 0.0 { s * max_ws } else { 0.0 };
            let tracking = if chars > 0.0 { s * o.tracking } else { 0.0 };
            let sp_term = if gaps > 0.0 { clamp_finite(word_spacing * gaps) } else { 0.0 };
            let tr_term = if chars > 0.0 { clamp_finite(tracking * chars) } else { 0.0 };
            (1.0, word_spacing, tracking, clamp_finite(delta - sp_term - tr_term), unbounded)
        }
    };
    // Keep `Line::set_width(&p)` and every intermediate term strictly finite, spilling any
    // excess (such as a 1-ULP rounding overflow at `f64::MAX`) into `residual`.
    let capped_ws = cap_scaled_term(word_spacing, gaps, natural);
    let capped_tr = cap_scaled_term(tracking, chars, natural + capped_ws * gaps);
    let (word_spacing, tracking, residual) = if capped_ws != word_spacing || capped_tr != tracking {
        (capped_ws, capped_tr, clamp_finite(delta - capped_ws * gaps - capped_tr * chars))
    } else {
        (word_spacing, tracking, residual)
    };
    // Price preferred-limit strain, but tell a fillable loose line from a real overflow, and
    // give emergency credit only as far as the line's own spaces can carry it.
    let strain = if emergency && delta > 0.0 {
        let extra = (width * o.emergency_stretch).min(gaps * p.space);
        let denom = p.space.max(capacity + extra);
        let r = if denom.is_finite() {
            delta / denom
        } else {
            let extra_s = Scaled::from_f64(width)
                .times(Scaled::from_f64(o.emergency_stretch))
                .min(Scaled::from_f64(gaps).times(Scaled::from_f64(p.space)));
            let denom_s = scaled_capacity(gaps, p.space, flex, chars, o.tracking).plus(extra_s).max(Scaled::from_f64(p.space));
            Scaled::from_f64(delta).over(denom_s).to_f64()
        };
        100.0 * cube(r)
    } else if o.mode == Mode::Balanced {
        let denom = capacity.max(gaps * p.space).max(p.space);
        let extra = if residual == 0.0 {
            0.0
        } else if denom.is_finite() {
            residual.abs() / denom
        } else {
            let denom_s = scaled_capacity(gaps, p.space, flex, chars, o.tracking)
                .max(Scaled::from_f64(gaps).times(Scaled::from_f64(p.space)))
                .max(Scaled::from_f64(p.space));
            Scaled::from_f64(residual.abs()).over(denom_s).to_f64()
        };
        100.0 * cube(ratio + extra)
    } else {
        cube(ratio) * 100.0
    };
    let missing = clamp_finite(o.last_line * width - natural).max(0.0);
    let ending = if last && start > 0 && o.widow_penalty > 0.0 && missing > 0.0 {
        match o.ending {
            Ending::Fit => {
                let stretch_budget = if delta >= 0.0 { space_budget } else { space_flex_budget(gaps, p.space, o.stretch) };
                let denom = p.space.max(stretch_budget + track_budget);
                let ratio = if denom.is_finite() {
                    missing / denom
                } else {
                    let denom_s = scaled_capacity(gaps, p.space, o.stretch, chars, o.tracking).max(Scaled::from_f64(p.space));
                    Scaled::from_f64(missing).over(denom_s).to_f64()
                };
                o.widow_penalty / 300.0 * (100.0 * cube(ratio)).min(10000.0)
            }
            Ending::Soft => {
                if width > 0.0 {
                    let ratio = missing / width;
                    o.widow_penalty * (ratio * ratio)
                } else {
                    0.0
                }
            }
        }
    } else {
        0.0
    };
    *out = Line {
        start,
        end,
        width,
        natural,
        word_spacing,
        tracking,
        hanging,
        opening,
        residual,
        relaxed: false,
        cost: 0.0,
        last,
        fitness: if unbounded < -0.5 { 0 } else if unbounded <= 0.5 { 1 } else if unbounded <= 1.0 { 2 } else { 3 },
    };
    finish(out, p, o);
    let remaining = out.residual;
    let failure = if remaining.abs() > 0.01 { overflow_cost(remaining, if remaining < 0.0 { o.mode } else { Mode::Strict }) } else { 0.0 };
    let max_cost = max_line_cost(p.len());
    let weighted_strain = if delta < 0.0 {
        if o.compression_penalty == 0.0 { 0.0 } else { strain * o.compression_penalty }
    } else {
        strain
    };
    out.cost = (1.0 + weighted_strain + failure + ending).min(max_cost);
    if o.mode == Mode::Balanced && o.emergency_stretch > 0.0 && !emergency && (delta > capacity * CUBE_ROOT_2 + 0.01 || remaining.abs() > 0.01) {
        out.cost = f64::INFINITY;
    }
}

/// Finishes a candidate before it's scored: spaces open to complete a line, or close only
/// within the shrink limit. Single words and unfit material keep their residual.
fn finish(line: &mut Line, p: &Paragraph, o: &Options) {
    let gaps = p.opportunities(line.start, line.end);
    if o.mode == Mode::Strict || gaps <= 0.0 || line.residual == 0.0 {
        return;
    }
    let min_spacing = clamp_finite(-p.space * o.shrink);
    let step = line.residual / gaps;
    let spacing = if step.is_finite() {
        (line.word_spacing + step).clamp(min_spacing, f64::MAX)
    } else if step > 0.0 {
        f64::MAX
    } else {
        min_spacing
    };
    let natural = line.natural;
    let tr_term = line.tracking * p.characters(line.start, line.end);
    let set_fits = |v: f64| {
        let prod = v * gaps;
        if !prod.is_finite() {
            return false;
        }
        let mid = natural + prod;
        mid.is_finite() && (mid + tr_term).is_finite()
    };
    let spacing = if set_fits(spacing) {
        spacing
    } else if set_fits(0.0) {
        bisect_toward_zero(spacing, set_fits)
    } else {
        line.word_spacing
    };
    let adjustment = spacing - line.word_spacing;
    line.relaxed = adjustment.abs() > 1e-9;
    let consumed = adjustment * gaps;
    line.residual = if consumed.is_finite() {
        clamp_finite(line.residual - consumed)
    } else {
        clamp_finite(line.residual - spacing * gaps + line.word_spacing * gaps)
    };
    if line.residual.abs() < 1e-9 {
        line.residual = 0.0;
    }
    line.word_spacing = spacing;
}

/// The search state per break: which measure the next line takes (its index, clamped once the
/// widths repeat) times the finished line's fitness class.
struct Shape<'a> {
    widths: &'a [f64],
    fitnesses: usize,
    lines: usize,
    states: usize,
    origin: usize,
    open: usize,
    finals_from: usize,
    finals: usize,
    widest: f64,
}

impl<'a> Shape<'a> {
    fn new(widths: &'a [f64], o: &Options, target: usize) -> Self {
        let fitnesses = if o.adjacent_penalty != 0.0 { 4 } else { 1 };
        let lines = if target > 0 { target + 1 } else { widths.len() };
        Self {
            widths,
            fitnesses,
            lines,
            states: fitnesses * lines,
            origin: if fitnesses == 4 { 1 } else { 0 },
            open: if target > 0 { target } else { lines },
            finals_from: target * fitnesses,
            finals: if target > 0 { fitnesses } else { fitnesses * lines },
            widest: widths.iter().copied().fold(0.0, f64::max),
        }
    }

    #[inline]
    fn width(&self, l: usize) -> f64 {
        self.widths[l.min(self.widths.len() - 1)]
    }

    #[inline]
    fn next(&self, l: usize) -> usize {
        (l + 1).min(self.lines - 1)
    }
}

/// The requested line count, or 0 for none or one the paragraph's breaks can't fill.
fn target(p: &Paragraph, widths: &[f64], o: &Options) -> usize {
    let n = p.len();
    let lines = match o.lines {
        None => 0,
        Some(LineCount::Exactly(k)) => k,
        Some(LineCount::Ragged) => {
            let mut lines = 0;
            let mut start = 0;
            while start < n {
                let mut end = start + 1;
                while end < n && p.natural(start, end + 1) <= widths[lines.min(widths.len() - 1)] {
                    end += 1;
                }
                lines += 1;
                start = end;
            }
            lines
        }
    };
    if lines <= n { lines } else { 0 }
}

#[inline]
fn any_finite(costs: &[f64], from: usize, count: usize) -> bool {
    costs[from..from + count].iter().any(|c| *c != f64::INFINITY)
}

fn cheapest(costs: &[f64], from: usize, count: usize) -> usize {
    let mut best = from;
    for i in from + 1..from + count {
        if costs[i] < costs[best] {
            best = i;
        }
    }
    best
}

/// The paragraph's best breaks at `measure`: one width, or one per line with the last
/// repeating. Exact within the first viable pass (ordinary fitting, then emergency stretch
/// scoring); both passes prune only candidates that provably overflow.
pub fn solve(p: &Paragraph, measure: &[f64], o: &Options) -> Result<Layout, Invalid> {
    let widths = validate(p, measure, o)?;
    let n = p.len();
    let cap_lines = match o.lines {
        Some(LineCount::Exactly(k)) if k <= n => k,
        _ => n,
    };
    let widths = &widths[..widths.len().min(cap_lines.max(1))];
    let s = Shape::new(widths, o, target(p, widths, o));
    let cells = (n + 1).checked_mul(s.states).ok_or(Invalid::Measure)?;
    let max_cost = max_line_cost(n);
    let adjacent_penalty = o.adjacent_penalty.min(max_cost);
    let mut costs = Vec::new();
    costs.try_reserve_exact(cells).map_err(|_| Invalid::Measure)?;
    costs.resize(cells, f64::INFINITY);
    let mut previous = Vec::new();
    previous.try_reserve_exact(cells).map_err(|_| Invalid::Measure)?;
    previous.resize(cells, 0usize);
    let mut reachable = vec![0usize; n + 1];
    let mut candidates = 0;
    let mut scratch = Line::default();
    let mut emergency = false;
    let max_opening = match &p.start_protrusions {
        Some(v) => v.iter().fold(0.0f64, |m, x| m.max(x * o.protrusion)),
        None => p.start_hangs.iter().fold(0.0f64, |m, x| m.max(x * o.opening)),
    };
    // A longer candidate must never be narrower at maximum compression; exotic policies
    // (tracking wider than glyphs) search everything.
    let compressed = |width: f64, spaces: f64, chars: f64| width - space_flex_budget(spaces, p.space, o.shrink) >= chars * o.tracking;
    let monotone = (0..n).all(|i| compressed(p.widths[i + 1] - p.widths[i], p.inner[i + 1] - p.inner[i], p.characters[i + 1] - p.characters[i]))
        && (1..n).all(|i| compressed(p.gaps[i] - p.gaps[i - 1], p.opportunities[i] - p.opportunities[i - 1], 1.0));
    let balanced_first = o.mode == Mode::Balanced && o.emergency_stretch > 0.0;
    for pass in 0..2 {
        emergency = pass == 1;
        if pass > 0 {
            costs.fill(f64::INFINITY);
        }
        costs[s.origin] = 0.0;
        let mut count = 1;
        reachable[0] = 0;
        for end in 1..=n {
            for index in (0..count).rev() {
                let start = reachable[index];
                let mut fitted = false;
                for l in 0..s.open {
                    let base = start * s.states + l * s.fitnesses;
                    if !any_finite(&costs, base, s.fitnesses) {
                        continue;
                    }
                    fit(p, start, end, s.width(l), o, emergency, &mut scratch);
                    fitted = true;
                    candidates += 1;
                    let target = end * s.states + s.next(l) * s.fitnesses + if s.fitnesses == 4 { scratch.fitness as usize } else { 0 };
                    for fitness in 0..s.fitnesses {
                        let source = base + fitness;
                        let jump = start > 0 && (fitness as i32 - scratch.fitness as i32).abs() > 1;
                        let cost = costs[source] + scratch.cost + if jump { adjacent_penalty } else { 0.0 };
                        if cost < costs[target] {
                            costs[target] = cost;
                            previous[target] = source;
                        }
                    }
                }
                if !fitted {
                    continue;
                }
                // Prefix costs are nonnegative: allow the widest measure and the largest
                // opening before ruling out every earlier start. Compare only the tight state
                // at each line index, which future lines may still need.
                let bound = scratch.residual + (s.widest - scratch.width) + max_opening - scratch.opening;
                let mut tight = 0.0f64;
                let mut l = 1.min(s.lines - 1);
                while l < s.lines && l <= end {
                    tight = tight.max(costs[end * s.states + l * s.fitnesses]);
                    l += 1;
                }
                if monotone && bound < -0.01 && ((!emergency && balanced_first) || (1.0 + overflow_cost(bound, o.mode)).min(max_cost) >= tight) {
                    break;
                }
            }
            if any_finite(&costs, end * s.states, s.states) {
                reachable[count] = end;
                count += 1;
            }
        }
        if any_finite(&costs, n * s.states + s.finals_from, s.finals) {
            break;
        }
    }
    let terminal = cheapest(&costs, n * s.states + s.finals_from, s.finals);
    // Walk the break chain once so `lines` is allocated at its exact length.
    let mut breaks = 0;
    let mut slot = terminal;
    while slot >= s.states {
        breaks += 1;
        slot = previous[slot];
    }
    let mut lines = Vec::with_capacity(breaks);
    let mut slot = terminal;
    while slot >= s.states {
        let source = previous[slot];
        let (start, end) = (source / s.states, slot / s.states);
        let mut line = Line::default();
        fit(p, start, end, s.width(source % s.states / s.fitnesses), o, emergency, &mut line);
        if start > 0 && ((source % s.fitnesses) as i32 - line.fitness as i32).abs() > 1 {
            line.cost += adjacent_penalty;
        }
        lines.push(line);
        slot = source;
    }
    lines.reverse();
    Ok(Layout { lines, cost: costs[terminal], candidates })
}