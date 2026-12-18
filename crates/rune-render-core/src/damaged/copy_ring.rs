//! Fail-closed ring-age dirty-rectangle copy planner for restoring the retained `"last frame"`
//! texture into a preserving swap chain.
//!
//! Swap chains rotate `N` back buffers (`DXGI_SWAP_EFFECT_FLIP_SEQUENTIAL` uses `2` or `3` on
//! Windows DX12). When a back buffer preserves its previous contents across sequential flips,
//! copying only the coalesced union of the last `N` frames' damage rectangles from `kept_texture`
//! into the acquired back buffer produces bit-identical output to copying the entire frame while
//! avoiding full-viewport memory bandwidth on small partial updates (such as a blinking caret or
//! spinner).
//!
//! Fail-closed invariants:
//! - Non-preserving targets (`CopyRingTarget::NonPreserving`), unknown/out-of-range buffer counts,
//!   or zero-sized viewports always reset the ring and return [`CopyPlan::Whole`].
//! - Any surface reconfigure (`generation` change), buffer-count change, resize, whole redraw,
//!   empty clamped rect list, or external reset clears prior history so all `N` back buffers are
//!   fully seeded before sub-rectangle copies resume.
//! - If the coalesced union of the last `N` frames covers `>= 60%` of the viewport area, the
//!   planner collapses cleanly to a single [`CopyPlan::Whole`] copy.

#![forbid(unsafe_code)]

use super::{MAX_RECTS, RectList};

/// Maximum swap-chain ring depth supported without heap allocation (`2..=4` back buffers).
pub const MAX_RING_BUFFERS: usize = 4;

/// Numerator of the strict sub-rect copy area threshold (`< 3 / 5` = `< 60%` of viewport area).
pub const SUBRECT_AREA_LIMIT_NUM: u64 = 3;

/// Denominator of the strict sub-rect copy area threshold (`< 3 / 5` = `< 60%` of viewport area).
pub const SUBRECT_AREA_LIMIT_DEN: u64 = 5;

const MAX_COMBINED_RECTS: usize = MAX_RING_BUFFERS * MAX_RECTS;

/// Whether the current frame's presentation target preserves back-buffer contents across
/// sequential swap-chain flips.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum CopyRingTarget {
    /// Swap chain does not guarantee back-buffer preservation (e.g. `FLIP_DISCARD`, Metal
    /// non-retained drawables, Vulkan/Wayland without buffer-age tracking, offscreen/alpha
    /// targets, legacy/WARP drivers, or unpatched HAL). Always copies `whole`.
    #[default]
    NonPreserving,
    /// Swap chain preserves each back buffer's contents across sequential flips (e.g. DX12
    /// `DXGI_SWAP_EFFECT_FLIP_SEQUENTIAL`) rotating through `buffer_count` buffers for surface
    /// configuration `generation`.
    Preserving {
        /// Monotonic swap-chain configuration generation (must be non-zero; changes on every
        /// configure, resize, or surface rebind).
        generation: u64,
        /// Exact number of back buffers in the swap-chain ring (`2..=MAX_RING_BUFFERS`).
        buffer_count: u8,
    },
}

/// Copy plan emitted by [`CopyRing::plan_copy`] for restoring `kept_texture` into `dst`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CopyPlan {
    /// Copy the entire `(width, height)` frame in one `copy_texture_to_texture` call.
    Whole,
    /// Copy only these clamped, non-empty, pairwise-disjoint `[x, y, width, height]` rectangles
    /// covering strictly `< 60%` of the viewport area.
    SubRects(RectList<[u32; 4]>),
}

/// Classifies `d.drawn` after an armed draw completes. On [`CopyRingTarget::Preserving`] targets
/// (such as DX12 `FLIP_SEQUENTIAL`), a [`CopyPlan::Whole`] copy during initial ring seeding,
/// after resize/reset, or when merged history reaches the area threshold copies the entire kept
/// texture into a potentially uninitialized back buffer, so reporting
/// [`super::KeptDraw::PartialWholePresent`] when `partial` is true ensures `Present1` presents the
/// full frame instead of only the local dirty rect without mislabeling a current, partially
/// rasterized kept frame as [`super::KeptDraw::Whole`] (`"kept behind"`). Genuinely non-partial
/// draws (`partial == false`) return [`super::KeptDraw::Whole`]; `NonPreserving` and non-copy blit
/// paths keep [`super::KeptDraw::Partial`] whenever `partial` is true.
#[inline]
pub(super) const fn kept_draw_for(
    partial: bool,
    can_copy: bool,
    copy_target: CopyRingTarget,
    copy_plan: &CopyPlan,
) -> super::KeptDraw {
    if !partial {
        return super::KeptDraw::Whole;
    }
    let whole_present_needed = can_copy
        && matches!(copy_target, CopyRingTarget::Preserving { .. })
        && matches!(copy_plan, CopyPlan::Whole);
    if whole_present_needed {
        super::KeptDraw::PartialWholePresent
    } else {
        super::KeptDraw::Partial
    }
}

/// Zero-sized in non-test builds; records the last [`CopyPlan`] executed by `draw_armed_with`.
#[derive(Default)]
pub struct CopyPlanRecord(#[cfg(any(test, feature = "test-hooks"))] Option<CopyPlan>);

impl CopyPlanRecord {
    #[inline]
    #[cfg_attr(not(any(test, feature = "test-hooks")), allow(unused_variables))]
    pub fn record(&mut self, plan: CopyPlan) {
        #[cfg(any(test, feature = "test-hooks"))]
        {
            self.0 = Some(plan);
        }
    }

    #[cfg(any(test, feature = "test-hooks"))]
    #[inline]
    pub fn get(&self) -> Option<CopyPlan> {
        self.0
    }
}

/// Pure, allocation-free ring-age state machine tracking back-buffer seeding and the last `N`
/// frames' clamped damage rectangles.
#[derive(Clone, Debug, Default)]
pub struct CopyRing {
    key: Option<(u64, u8, (u32, u32))>,
    seeded: u8,
    history: [RectList<[u32; 4]>; MAX_RING_BUFFERS],
    history_len: u8,
    history_head: u8,
}

impl CopyRing {
    /// Clears all seeding and history state so subsequent frames fail closed to [`CopyPlan::Whole`]
    /// until every back buffer in the ring has been re-seeded.
    #[inline]
    pub fn reset(&mut self) {
        self.key = None;
        self.seeded = 0;
        self.history_len = 0;
        self.history_head = 0;
    }

    /// Number of consecutive back buffers currently seeded since the last reset or whole frame.
    #[cfg(any(test, feature = "test-hooks"))]
    #[inline]
    pub fn seeded_frames(&self) -> u8 {
        self.seeded
    }

    /// Whether every back buffer in the active preserving ring has been seeded.
    #[cfg(any(test, feature = "test-hooks"))]
    #[inline]
    pub fn is_seeded(&self) -> bool {
        self.key
            .is_some_and(|(_, buffers, _)| self.seeded >= buffers)
    }

    /// Records a whole-frame draw directly to the presentation target (such as priming):
    /// resets prior damage history because every pixel may have changed, and marks this back
    /// buffer as seeded (`1` of `buffer_count`) when `target` is preserving and valid.
    pub fn note_whole(&mut self, target: CopyRingTarget, size: (u32, u32)) {
        let Some(key) = validated_key(target, size) else {
            self.reset();
            return;
        };
        self.key = Some(key);
        self.seeded = 1;
        self.history_len = 0;
        self.history_head = 0;
    }

    /// Plans the copy from `kept_texture` to `dst` for one frame and advances the ring state.
    pub fn plan_copy(
        &mut self,
        target: CopyRingTarget,
        size: (u32, u32),
        partial: bool,
        rects: &[[u32; 4]],
    ) -> CopyPlan {
        let Some(key) = validated_key(target, size) else {
            self.reset();
            return CopyPlan::Whole;
        };
        let (_, buffer_count, _) = key;
        if self.key != Some(key) {
            self.key = Some(key);
            self.seeded = 0;
            self.history_len = 0;
            self.history_head = 0;
        }
        if !partial {
            // Whole catch-up overwrites the entire current back buffer, while every other buffer
            // in the ring now lags behind an arbitrary full-frame change.
            self.seeded = 1;
            self.history_len = 0;
            self.history_head = 0;
            return CopyPlan::Whole;
        }

        let clamped = clamp_rect_list(rects, size);
        if clamped.is_empty() {
            // Fail closed on empty or fully out-of-bounds damage input.
            self.seeded = 1;
            self.history_len = 0;
            self.history_head = 0;
            return CopyPlan::Whole;
        }

        let cap = usize::from(buffer_count);
        let slot = usize::from(self.history_head) % cap;
        self.history[slot] = clamped;
        self.history_head = ((slot + 1) % cap) as u8;
        if usize::from(self.history_len) < cap {
            self.history_len += 1;
        }

        if self.seeded < buffer_count {
            self.seeded += 1;
            return CopyPlan::Whole;
        }

        coalesce_history(&self.history[..usize::from(self.history_len)], size)
    }
}

#[inline]
fn validated_key(target: CopyRingTarget, size: (u32, u32)) -> Option<(u64, u8, (u32, u32))> {
    if size.0 == 0 || size.1 == 0 {
        return None;
    }
    match target {
        CopyRingTarget::NonPreserving => None,
        CopyRingTarget::Preserving {
            generation,
            buffer_count,
        } => {
            let buffers = usize::from(buffer_count);
            (generation != 0 && (2..=MAX_RING_BUFFERS).contains(&buffers))
                .then_some((generation, buffer_count, size))
        }
    }
}

/// Clamps `[x, y, w, h]` to `(width, height)`, returning `[x0, y0, x1, y1]` or `None` if empty.
#[inline]
fn clamp_to_x0y0x1y1([x, y, w, h]: [u32; 4], (width, height): (u32, u32)) -> Option<[u32; 4]> {
    if x >= width || y >= height || w == 0 || h == 0 {
        return None;
    }
    let cw = w.min(width - x);
    let ch = h.min(height - y);
    (cw > 0 && ch > 0).then_some([x, y, x + cw, y + ch])
}

#[inline]
fn rects_touch_or_overlap(a: [u32; 4], b: [u32; 4]) -> bool {
    a[0] <= b[2] && b[0] <= a[2] && a[1] <= b[3] && b[1] <= a[3]
}

#[inline]
fn rect_area_xy(r: [u32; 4]) -> u64 {
    u64::from(r[2] - r[0]).saturating_mul(u64::from(r[3] - r[1]))
}

/// Inserts `rect` (`[x0, y0, x1, y1]`) into `buf[..*len]`, merging any overlapping or edge-touching
/// rectangles to keep `buf[..*len]` pairwise disjoint.
fn insert_disjoint<const CAP: usize>(buf: &mut [[u32; 4]; CAP], len: &mut usize, mut r: [u32; 4]) {
    while let Some(k) = buf[..*len]
        .iter()
        .position(|&q| rects_touch_or_overlap(q, r))
    {
        *len -= 1;
        let q = buf[k];
        buf[k] = buf[*len];
        r = [r[0].min(q[0]), r[1].min(q[1]), r[2].max(q[2]), r[3].max(q[3])];
    }
    buf[*len] = r;
    *len += 1;
}

/// Merges the pair with minimum bounding-box waste while maintaining pairwise disjointness.
fn merge_min_waste_once<const CAP: usize>(buf: &mut [[u32; 4]; CAP], len: &mut usize) {
    let n = *len;
    debug_assert!(n >= 2);
    let mut areas = [0u64; CAP];
    for i in 0..n {
        areas[i] = rect_area_xy(buf[i]);
    }
    let (mut best_a, mut best_b) = (0usize, 1usize);
    let mut best_cost = (i128::MAX, u64::MAX);
    for a in 0..n {
        let (ra, area_a) = (buf[a], areas[a]);
        for b in a + 1..n {
            let rb = buf[b];
            let u = [
                ra[0].min(rb[0]),
                ra[1].min(rb[1]),
                ra[2].max(rb[2]),
                ra[3].max(rb[3]),
            ];
            let union_area = rect_area_xy(u);
            let waste = i128::from(union_area) - i128::from(area_a) - i128::from(areas[b]);
            let cost = (waste, union_area);
            if cost < best_cost {
                best_cost = cost;
                best_a = a;
                best_b = b;
            }
        }
    }
    let (ra, rb) = (buf[best_a], buf[best_b]);
    // `best_a < best_b`: swap-remove `best_b` before `best_a`.
    *len -= 1;
    buf[best_b] = buf[*len];
    *len -= 1;
    buf[best_a] = buf[*len];
    let merged = [
        ra[0].min(rb[0]),
        ra[1].min(rb[1]),
        ra[2].max(rb[2]),
        ra[3].max(rb[3]),
    ];
    insert_disjoint(buf, len, merged);
}

fn clamp_rect_list(rects: &[[u32; 4]], size: (u32, u32)) -> RectList<[u32; 4]> {
    let mut buf = [[0u32; 4]; MAX_RECTS + 1];
    let mut len = 0usize;
    for &rect in rects {
        let Some(r) = clamp_to_x0y0x1y1(rect, size) else {
            continue;
        };
        insert_disjoint(&mut buf, &mut len, r);
        while len > MAX_RECTS {
            merge_min_waste_once(&mut buf, &mut len);
        }
    }
    to_sorted_xywh(&buf[..len])
}

fn coalesce_history(history: &[RectList<[u32; 4]>], size: (u32, u32)) -> CopyPlan {
    let mut buf = [[0u32; 4]; MAX_COMBINED_RECTS];
    let mut len = 0usize;
    for frame_rects in history {
        for &rect in frame_rects.as_slice() {
            let Some(r) = clamp_to_x0y0x1y1(rect, size) else {
                continue;
            };
            insert_disjoint(&mut buf, &mut len, r);
        }
    }
    while len > MAX_RECTS {
        merge_min_waste_once(&mut buf, &mut len);
    }
    if len == 0 {
        return CopyPlan::Whole;
    }
    let viewport = u128::from(size.0) * u128::from(size.1);
    let covered: u128 = buf[..len]
        .iter()
        .map(|&r| u128::from(r[2] - r[0]) * u128::from(r[3] - r[1]))
        .sum();
    if viewport == 0
        || covered == 0
        || covered * u128::from(SUBRECT_AREA_LIMIT_DEN)
            >= viewport * u128::from(SUBRECT_AREA_LIMIT_NUM)
    {
        return CopyPlan::Whole;
    }
    CopyPlan::SubRects(to_sorted_xywh(&buf[..len]))
}

fn to_sorted_xywh(rects: &[[u32; 4]]) -> RectList<[u32; 4]> {
    let mut out = RectList::new();
    for &[x0, y0, x1, y1] in rects.iter().take(MAX_RECTS) {
        let pushed = out.try_push([x0, y0, x1 - x0, y1 - y0]);
        debug_assert!(pushed);
    }
    // Canonical top-to-bottom, left-to-right order regardless of ring-buffer slot rotation.
    rune_core::sort::small_sort_unstable_by(
        out.as_mut_slice(),
        |&[xa, ya, wa, ha], &[xb, yb, wb, hb]| (ya, xa, wa, ha) < (yb, xb, wb, hb),
    );
    out
}

#[cfg(test)]
#[path = "copy_ring_tests.rs"]
mod copy_ring_tests;
