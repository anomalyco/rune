//! Inline fixed-capacity same-offset clean spans (`UploadCleanSpan`, `UploadCleanSpans`),
//! layer-boundary validation, and fail-closed shadow sentinel guards for [`UploadPrefixProof`].

#![forbid(unsafe_code)]

use crate::{Instance, Kind};

use super::super::block_hash::same;
use super::{PrefixEnv, UploadPrefixProof};

/// Maximum inline interior same-offset clean spans stored on [`UploadPrefixProof`] (zero heap
/// allocations).
pub const MAX_UPLOAD_CLEAN_SPANS: usize = 16;

/// Maximum normalized clean spans combining optional leading prefix, up to
/// [`MAX_UPLOAD_CLEAN_SPANS`] interior spans, and optional trailing suffix.
pub const MAX_NORMALIZED_CLEAN_SPANS: usize = MAX_UPLOAD_CLEAN_SPANS + 2;

/// Maximum inline sorted, disjoint exclusion intervals (`[start, end)`) carried on the stack for
/// custom layer draws or baseline effect/backdrop scopes before failing closed to the hull.
pub const MAX_EXCLUSION_RANGES: usize = 16;

/// One certified unchanged same-offset instance range `[start..end)` (`start < end`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct UploadCleanSpan {
    pub start: u32,
    pub end: u32,
}

impl UploadCleanSpan {
    pub const EMPTY: Self = Self { start: 0, end: 0 };

    #[inline]
    pub const fn new(start: u32, end: u32) -> Self {
        Self { start, end }
    }

    #[inline]
    pub const fn len(self) -> usize {
        (self.end as usize).saturating_sub(self.start as usize)
    }

    #[inline]
    pub const fn is_empty(self) -> bool {
        self.start >= self.end
    }
}

/// Inline stack buffer of half-open `[start, end)` exclusion intervals (zero heap allocations).
/// Overflow fails closed (`as_exact_slice()` returns `None`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct PrefixExclusionRanges {
    ranges: [(u32, u32); MAX_EXCLUSION_RANGES],
    count: u8,
    overflow: bool,
}

impl PrefixExclusionRanges {
    pub const EMPTY: Self = Self {
        ranges: [(0, 0); MAX_EXCLUSION_RANGES],
        count: 0,
        overflow: false,
    };

    #[inline]
    pub fn mark_overflow(&mut self) {
        self.overflow = true;
    }

    #[inline]
    pub fn push(&mut self, start: usize, end: usize) {
        if self.overflow || start >= end {
            return;
        }
        let (Ok(s), Ok(e)) = (u32::try_from(start), u32::try_from(end)) else {
            self.overflow = true;
            return;
        };
        if (self.count as usize) == MAX_EXCLUSION_RANGES {
            self.finalize();
            if (self.count as usize) == MAX_EXCLUSION_RANGES {
                self.overflow = true;
                return;
            }
        }
        let c = self.count as usize;
        if c > 0 && self.ranges[c - 1].0 <= s && s <= self.ranges[c - 1].1 {
            self.ranges[c - 1].1 = self.ranges[c - 1].1.max(e);
            return;
        }
        self.ranges[c] = (s, e);
        self.count = (c + 1) as u8;
    }

    /// Sorts and coalesces overlapping or adjacent `[start, end)` intervals in place.
    #[inline]
    pub fn finalize(&mut self) {
        let n = (self.count as usize).min(MAX_EXCLUSION_RANGES);
        if self.overflow || n <= 1 {
            return;
        }
        let slice = &mut self.ranges[..n];
        rune_core::sort::sort_u32_pairs(slice);
        let mut write = 0usize;
        for read in 1..n {
            let (s, e) = slice[read];
            if s <= slice[write].1 {
                slice[write].1 = slice[write].1.max(e);
            } else {
                write += 1;
                slice[write] = (s, e);
            }
        }
        self.count = (write + 1) as u8;
    }

    /// Returns the finalized sorted, disjoint slice, or `None` if capacity overflowed (fail closed).
    #[inline]
    pub fn as_exact_slice(&self) -> Option<&[(u32, u32)]> {
        if self.overflow {
            None
        } else {
            Some(&self.ranges[..(self.count as usize).min(MAX_EXCLUSION_RANGES)])
        }
    }
}

/// Optional exact renderer-side exclusion ranges for admitting depth-0 clean spans strictly
/// outside disjoint custom layer draws and effectful top-level layer scopes.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct PrefixScopeContext<'a> {
    /// Sorted, disjoint half-open `[start, end)` custom layer draw intervals. `None` falls back to
    /// the conservative `[env.first_custom_layer_draw..env.last_custom_layer_draw_end)` hull.
    pub custom_ranges: Option<&'a [(u32, u32)]>,
    /// Sorted, disjoint half-open `[start, end)` baseline `Effect` / `BackdropBlur` intervals
    /// widened to any enclosing top-level `(begin, end + 1)` layer scope. `None` fails closed
    /// whenever `stamp.has_effect_or_backdrop || env.baseline_has_effect_or_backdrop`.
    pub effect_ranges: Option<&'a [(u32, u32)]>,
    /// True only when `effect_ranges` is exact and the baseline holds zero `Kind::Layer` scopes.
    pub baseline_layer_free: bool,
}

/// Normalized, sorted, strictly disjoint, coalesced same-offset clean spans within `0..shared_len`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct UploadCleanSpans {
    pub spans: [UploadCleanSpan; MAX_NORMALIZED_CLEAN_SPANS],
    pub count: u8,
}

impl UploadCleanSpans {
    pub const EMPTY: Self = Self {
        spans: [UploadCleanSpan::EMPTY; MAX_NORMALIZED_CLEAN_SPANS],
        count: 0,
    };

    #[inline]
    pub fn as_slice(&self) -> &[UploadCleanSpan] {
        let n = (self.count as usize).min(MAX_NORMALIZED_CLEAN_SPANS);
        &self.spans[..n]
    }

    #[inline]
    pub fn total_instances(&self) -> usize {
        self.as_slice().iter().map(|s| s.len()).sum()
    }

    /// Combines optional leading `[0..prefix_len)`, interior `clean_spans`, and optional trailing
    /// `[shared_len - suffix_len .. shared_len)` (when `same_len`) into sorted, coalesced spans.
    pub fn from_edges_and_spans(
        prefix_len: usize,
        clean_spans: &[UploadCleanSpan],
        suffix_len: usize,
        shared_len: usize,
        same_len: bool,
    ) -> Self {
        let mut out = Self::EMPTY;
        let mut push = |start: usize, end: usize| {
            let s = start.min(shared_len);
            let e = end.min(shared_len);
            if s >= e {
                return;
            }
            let (s32, e32) = (
                u32::try_from(s).unwrap_or(u32::MAX),
                u32::try_from(e).unwrap_or(u32::MAX),
            );
            if s32 >= e32 {
                return;
            }
            let c = out.count as usize;
            if c > 0 && out.spans[c - 1].end >= s32 {
                out.spans[c - 1].end = out.spans[c - 1].end.max(e32);
            } else if c < MAX_NORMALIZED_CLEAN_SPANS {
                out.spans[c] = UploadCleanSpan::new(s32, e32);
                out.count = (c + 1) as u8;
            }
        };
        if prefix_len > 0 {
            push(0, prefix_len);
        }
        for &span in clean_spans {
            if !span.is_empty() {
                push(span.start as usize, span.end as usize);
            }
        }
        if same_len && suffix_len > 0 {
            let start = shared_len.saturating_sub(suffix_len);
            push(start, shared_len);
        }
        out
    }
}

/// Returns `true` when the exclusive split boundary `prefix_len` lies outside every sorted,
/// disjoint inclusive `(begin, end)` top-level layer scope (top-level layer depth `0`).
#[inline]
pub fn prefix_at_layer_depth_zero(scopes: &[(u32, u32)], prefix_len: usize) -> bool {
    let p = u32::try_from(prefix_len).unwrap_or(u32::MAX);
    let pos = scopes.partition_point(|&(_, end)| end < p);
    scopes.get(pos).is_none_or(|&(begin, _)| begin >= p)
}

/// Returns `true` when `[start..end)` overlaps zero sorted, disjoint inclusive `(begin, end)`
/// top-level layer scopes.
#[inline]
pub fn span_has_no_layers(scopes: &[(u32, u32)], start: usize, end: usize) -> bool {
    if start >= end {
        return true;
    }
    let s = u32::try_from(start).unwrap_or(u32::MAX);
    let e = u32::try_from(end).unwrap_or(u32::MAX);
    let pos = scopes.partition_point(|&(_, sc_end)| sc_end < s);
    scopes.get(pos).is_none_or(|&(begin, _)| begin >= e)
}

/// Returns `true` when half-open `[start..end)` overlaps zero sorted, disjoint half-open
/// `(rs, re)` exclusion intervals.
#[inline]
pub fn span_disjoint_from_ranges(ranges: &[(u32, u32)], start: usize, end: usize) -> bool {
    if start >= end {
        return true;
    }
    let (Ok(s), Ok(e)) = (u32::try_from(start), u32::try_from(end)) else {
        return false;
    };
    let pos = ranges.partition_point(|&(_, re)| re <= s);
    ranges.get(pos).is_none_or(|&(rs, _)| rs >= e)
}

/// Returns `true` when `[start..end)` lies strictly inside one sorted, disjoint inclusive
/// `(begin, end)` top-level layer scope (`begin < start && end <= scope_end`), never straddling
/// its opening `Kind::Layer` or closing `Kind::LayerEnd`.
#[inline]
pub fn span_inside_top_scope(scopes: &[(u32, u32)], start: usize, end: usize) -> bool {
    if start >= end {
        return false;
    }
    let (Ok(s), Ok(e)) = (u32::try_from(start), u32::try_from(end)) else {
        return false;
    };
    let pos = scopes.partition_point(|&(_, sc_end)| sc_end < s);
    scopes
        .get(pos)
        .is_some_and(|&(begin, sc_end)| begin < s && e <= sc_end)
}

/// Steps layer nesting `depth` across `slice`, rejecting underflow and disallowed
/// `Effect`/`BackdropBlur` records while tracking whether an open scope encountered an effect.
#[inline]
fn step_gap_layers_with(
    slice: &[Instance],
    depth: &mut u32,
    open_scope_had_effect: &mut bool,
    span_inside_open_scope: &mut bool,
    allow_scoped_effects: bool,
    allow_depth0_effects: bool,
) -> bool {
    for inst in slice {
        match inst.kind() {
            Some(Kind::Layer) => *depth += 1,
            Some(Kind::LayerEnd) => {
                let Some(next) = depth.checked_sub(1) else {
                    return false;
                };
                *depth = next;
                if *depth == 0 {
                    *open_scope_had_effect = false;
                    *span_inside_open_scope = false;
                }
            }
            Some(Kind::Effect | Kind::BackdropBlur) => {
                if *depth > 0 && allow_scoped_effects && !*span_inside_open_scope {
                    *open_scope_had_effect = true;
                } else if !(*depth == 0 && allow_depth0_effects) {
                    return false;
                }
            }
            _ => {}
        }
    }
    true
}

/// Returns `true` when `slice` has no `Effect`/`BackdropBlur` and balanced `Layer`/`LayerEnd` pairs.
#[inline]
pub fn tail_layers_valid(slice: &[Instance]) -> bool {
    let mut depth = 0u32;
    let mut had_fx = false;
    let mut in_span = false;
    step_gap_layers_with(slice, &mut depth, &mut had_fx, &mut in_span, false, false) && depth == 0
}

#[cold]
#[inline(never)]
fn panic_range_shadow_mismatch(
    label: &str,
    instances: &[Instance],
    held: &[Instance],
    start: usize,
    end: usize,
) -> ! {
    let bad = (start..end)
        .find(|&idx| !same(&instances[idx..=idx], &held[idx..=idx]))
        .unwrap_or(start);
    panic!(
        "rune-render: verified upload {label} mismatch at instance {bad}/{end}: \
         live={:?} shadow={:?}",
        instances[bad], held[bad]
    );
}

/// Asserts `[0..prefix_len)` is bit-for-bit identical to `Baseline::Shadow`.
#[inline]
pub fn assert_prefix_matches_shadow(instances: &[Instance], held: &[Instance], prefix_len: usize) {
    if prefix_len > 0 && !same(&instances[..prefix_len], &held[..prefix_len]) {
        panic_range_shadow_mismatch("prefix", instances, held, 0, prefix_len);
    }
}

/// Asserts `[len - suffix_len .. len)` is bit-for-bit identical to `Baseline::Shadow`.
#[inline]
pub fn assert_suffix_matches_shadow(instances: &[Instance], held: &[Instance], suffix_len: usize) {
    let end = instances.len();
    let start = end.saturating_sub(suffix_len);
    if suffix_len > 0 && !same(&instances[start..end], &held[start..end]) {
        panic_range_shadow_mismatch("suffix", instances, held, start, end);
    }
}

/// Asserts `[span.start..span.end)` is bit-for-bit identical to `Baseline::Shadow`.
#[inline]
pub fn assert_span_matches_shadow(
    instances: &[Instance],
    held: &[Instance],
    span: UploadCleanSpan,
) {
    if span.is_empty() {
        return;
    }
    let (start, end) = (span.start as usize, span.end as usize);
    if !same(&instances[start..end], &held[start..end]) {
        panic_range_shadow_mismatch("clean_span", instances, held, start, end);
    }
}

#[inline]
pub(super) fn check_release_range_guard(
    instances: &[Instance],
    held: &[Instance],
    start: usize,
    len: usize,
) -> (bool, u64) {
    if len == 0 {
        return (true, 0);
    }
    let Some(end) = start.checked_add(len) else {
        return (false, 0);
    };
    if end > instances.len().min(held.len()) {
        return (false, 0);
    }
    let pts = [start, start + len / 2, end - 1];
    let mut compared = 0u64;
    for (k, &idx) in pts.iter().enumerate() {
        if pts[..k].contains(&idx) {
            continue;
        }
        compared += 1;
        if !same(&instances[idx..=idx], &held[idx..=idx]) {
            return (false, compared);
        }
    }
    (true, compared)
}

/// Cheap `O(1)` release boundary spot-check (`0`, `prefix_len / 2`, `prefix_len - 1`) returning
/// `(all_matched, instances_compared)`.
#[inline]
pub fn check_release_boundary_guard(
    instances: &[Instance],
    held: &[Instance],
    prefix_len: usize,
) -> (bool, u64) {
    if prefix_len == 0 {
        return (true, 0);
    }
    if prefix_len > instances.len().min(held.len()) {
        return (false, 0);
    }
    check_release_range_guard(instances, held, 0, prefix_len)
}

/// Cheap `O(1)` release suffix spot-check (`start`, `start + suffix_len / 2`, `len - 1`)
/// returning `(all_matched, instances_compared)`.
#[inline]
pub fn check_release_suffix_guard(
    instances: &[Instance],
    held: &[Instance],
    suffix_len: usize,
) -> (bool, u64) {
    if suffix_len == 0 {
        return (true, 0);
    }
    if instances.len() != held.len() || suffix_len > instances.len() {
        return (false, 0);
    }
    check_release_range_guard(instances, held, instances.len() - suffix_len, suffix_len)
}

/// Cheap `O(1)` release interior-span spot-check (`start`, `start + len / 2`, `end - 1`)
/// returning `(all_matched, instances_compared)`.
#[inline]
pub fn check_release_span_guard(
    instances: &[Instance],
    held: &[Instance],
    span: UploadCleanSpan,
) -> (bool, u64) {
    if span.is_empty() {
        return (true, 0);
    }
    let (start, end) = (span.start as usize, span.end as usize);
    if end > instances.len().min(held.len()) {
        return (false, 0);
    }
    check_release_range_guard(instances, held, start, end - start)
}

/// Validates prefix, sorted disjoint interior spans, and suffix bounds against `instances_len`
/// and `held_len`, returning `suffix_start` on success.
pub(super) fn validate_clean_spans_bounds(
    proof: &UploadPrefixProof,
    instances_len: usize,
    held_len: usize,
) -> Option<usize> {
    let shared = instances_len.min(held_len);
    let span_count = proof.span_count as usize;
    if span_count > MAX_UPLOAD_CLEAN_SPANS || proof.prefix_len > shared {
        return None;
    }
    if proof.suffix_len > 0
        && (instances_len != held_len
            || proof.prefix_len.saturating_add(proof.suffix_len) > instances_len)
    {
        return None;
    }
    let suffix_start = instances_len - proof.suffix_len;
    let interior_limit = suffix_start.min(shared);
    let mut prev_end = proof.prefix_len;
    for &span in &proof.clean_spans[..span_count] {
        let (s, e) = (span.start as usize, span.end as usize);
        if s >= e || s < prev_end || e > interior_limit {
            return None;
        }
        prev_end = e;
    }
    Some(suffix_start)
}

/// Returns `true` when custom layer draws are strictly disjoint from prefix, every clean span,
/// and suffix (using exact per-draw intervals when available, else the conservative hull).
pub(super) fn clean_spans_clear_of_custom_draws(
    proof: &UploadPrefixProof,
    env: &PrefixEnv,
    suffix_start: usize,
    instances_len: usize,
    custom_ranges: Option<&[(u32, u32)]>,
) -> bool {
    let env_has_custom =
        env.first_custom_layer_draw < usize::MAX || env.last_custom_layer_draw_end > 0;
    if let Some(ranges) = custom_ranges
        && !(ranges.is_empty() && env_has_custom)
    {
        if !span_disjoint_from_ranges(ranges, 0, proof.prefix_len)
            || (proof.suffix_len > 0
                && !span_disjoint_from_ranges(ranges, suffix_start, instances_len))
        {
            return false;
        }
        for &span in proof.clean_spans() {
            if !span_disjoint_from_ranges(ranges, span.start as usize, span.end as usize) {
                return false;
            }
        }
        return true;
    }
    if env.first_custom_layer_draw < proof.prefix_len
        || (proof.suffix_len > 0 && env.last_custom_layer_draw_end > suffix_start)
    {
        return false;
    }
    if env.first_custom_layer_draw < env.last_custom_layer_draw_end {
        for &span in proof.clean_spans() {
            let (s, e) = (span.start as usize, span.end as usize);
            if e > env.first_custom_layer_draw && s < env.last_custom_layer_draw_end {
                return false;
            }
        }
    }
    true
}

/// Returns `true` when baseline top-level layer scopes never straddle any clean range boundary
/// (admitting balanced clean spans at depth `0` outside any modified/effectful top-level
/// `(begin, end)` layer scope or strictly inside one non-effectful balanced top-level scope) and
/// dirty gaps across `[prefix_len..suffix_start)` maintain balanced layer depth.
pub(super) fn clean_spans_layers_valid(
    proof: &UploadPrefixProof,
    instances: &[Instance],
    baseline_layered: bool,
    baseline_top_scopes: Option<&[(u32, u32)]>,
    suffix_start: usize,
    ctx: &PrefixScopeContext<'_>,
) -> bool {
    let scopes = if baseline_layered {
        if let Some(scopes) = baseline_top_scopes.filter(|s| !s.is_empty()) {
            Some(scopes)
        } else if ctx.baseline_layer_free && ctx.effect_ranges.is_some() {
            None
        } else {
            return false;
        }
    } else {
        None
    };
    if let Some(scopes) = scopes {
        if !prefix_at_layer_depth_zero(scopes, proof.prefix_len)
            || (proof.suffix_len > 0 && !prefix_at_layer_depth_zero(scopes, suffix_start))
        {
            return false;
        }
        if !proof.prefix_has_layers
            && (!span_has_no_layers(scopes, 0, proof.prefix_len)
                || (proof.suffix_len > 0
                    && !span_has_no_layers(scopes, suffix_start, instances.len())))
        {
            return false;
        }
    }
    if let Some(fx_ranges) = ctx.effect_ranges {
        if !span_disjoint_from_ranges(fx_ranges, 0, proof.prefix_len)
            || (proof.suffix_len > 0
                && !span_disjoint_from_ranges(fx_ranges, suffix_start, instances.len()))
        {
            return false;
        }
        for &span in proof.clean_spans() {
            if !span_disjoint_from_ranges(fx_ranges, span.start as usize, span.end as usize) {
                return false;
            }
        }
    }
    let allow_depth0_effects = ctx.effect_ranges.is_some();
    let mut cursor = proof.prefix_len;
    let mut depth = 0u32;
    let mut open_scope_had_effect = false;
    let mut span_inside_open_scope = false;
    for &span in proof.clean_spans() {
        let (s, e) = (span.start as usize, span.end as usize);
        if !step_gap_layers_with(
            &instances[cursor..s],
            &mut depth,
            &mut open_scope_had_effect,
            &mut span_inside_open_scope,
            true,
            allow_depth0_effects,
        ) {
            return false;
        }
        if let Some(scopes) = scopes {
            let at_zero =
                prefix_at_layer_depth_zero(scopes, s) && prefix_at_layer_depth_zero(scopes, e);
            if at_zero {
                if depth != 0 || (!proof.prefix_has_layers && !span_has_no_layers(scopes, s, e)) {
                    return false;
                }
            } else if open_scope_had_effect
                || !proof.prefix_has_layers
                || depth == 0
                || !span_inside_top_scope(scopes, s, e)
                || !tail_layers_valid(&instances[s..e])
            {
                return false;
            } else {
                span_inside_open_scope = true;
            }
        } else if depth != 0 {
            return false;
        }
        cursor = e;
    }
    step_gap_layers_with(
        &instances[cursor..suffix_start],
        &mut depth,
        &mut open_scope_had_effect,
        &mut span_inside_open_scope,
        true,
        allow_depth0_effects,
    ) && depth == 0
}

/// Verifies prefix, interior clean spans, and suffix against `held`: bit-exact assertions when
/// `full_assert` is set, or `O(1)` 3-point sentinel guards per range in release mode.
pub(super) fn verify_clean_spans_against_shadow(
    proof: &UploadPrefixProof,
    instances: &[Instance],
    held: &[Instance],
    full_assert: bool,
) -> Result<u64, u64> {
    if full_assert {
        assert_prefix_matches_shadow(instances, held, proof.prefix_len);
        for &span in proof.clean_spans() {
            assert_span_matches_shadow(instances, held, span);
        }
        assert_suffix_matches_shadow(instances, held, proof.suffix_len);
        return Ok(0);
    }
    let (p_ok, mut total_cmp) = check_release_boundary_guard(instances, held, proof.prefix_len);
    if !p_ok {
        return Err(total_cmp);
    }
    for &span in proof.clean_spans() {
        let (ok, cmp) = check_release_span_guard(instances, held, span);
        total_cmp += cmp;
        if !ok {
            return Err(total_cmp);
        }
    }
    let (s_ok, s_cmp) = check_release_suffix_guard(instances, held, proof.suffix_len);
    total_cmp += s_cmp;
    if !s_ok {
        return Err(total_cmp);
    }
    Ok(total_cmp)
}

#[cfg(test)]
#[path = "spans_tests.rs"]
mod tests;
