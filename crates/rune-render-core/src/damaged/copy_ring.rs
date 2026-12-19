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
//! - If the coalesced union of the last `N` frames covers `> 60%` of the viewport area, the
//!   planner collapses cleanly to a single [`CopyPlan::Whole`] copy.

#![forbid(unsafe_code)]

use super::{MAX_RECTS, RectList};

/// Maximum swap-chain ring depth supported without heap allocation (`2..=4` back buffers).
pub const MAX_RING_BUFFERS: usize = 4;

/// Maximum distinct swap-chain image indices tracked individually by
/// [`CopyRingTarget::PreservingIndexed`].
pub const MAX_INDEXED_IMAGES: usize = 8;

/// Maximum number of prior partial-frame damage lists retained for indexed buffer-age catch-up.
pub const MAX_RING_HISTORY: usize = 8;

/// Numerator of the inclusive sub-rect copy area threshold (`<= 3 / 5` = `<= 60%` of viewport area).
pub const SUBRECT_AREA_LIMIT_NUM: u64 = 3;

/// Denominator of the inclusive sub-rect copy area threshold (`<= 3 / 5` = `<= 60%` of viewport area).
pub const SUBRECT_AREA_LIMIT_DEN: u64 = 5;

const MAX_COMBINED_RECTS: usize = MAX_RING_BUFFERS * MAX_RECTS;
const MAX_COMBINED_INDEXED_RECTS: usize = (MAX_RING_HISTORY + 1) * MAX_RECTS;

const _: () = assert!(MAX_RING_BUFFERS <= MAX_RING_HISTORY);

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
    /// Swap chain preserves each acquired back buffer's contents across arbitrary (including
    /// out-of-order) acquisition order when `image_preserved` is `true` (e.g. Linux Wayland
    /// Vulkan swapchains retaining `PRESENT_SRC_KHR` per image index).
    PreservingIndexed {
        /// Monotonic swap-chain configuration generation (must be non-zero; changes on every
        /// configure, resize, or surface rebind).
        generation: u64,
        /// Acquired swap-chain image index (`0..MAX_INDEXED_IMAGES`; larger indices fail closed to
        /// [`CopyPlan::Whole`]).
        image_index: u8,
        /// Whether this exact image completed a prior successful present on `generation` and kept
        /// `PRESENT_SRC_KHR` contents across acquire.
        image_preserved: bool,
    },
}

/// Copy plan emitted by [`CopyRing::plan_copy`] for restoring `kept_texture` into `dst`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CopyPlan {
    /// Copy the entire `(width, height)` frame in one `copy_texture_to_texture` call.
    Whole,
    /// Copy only these clamped, non-empty, pairwise-disjoint `[x, y, width, height]` rectangles
    /// covering at most `60%` (`<= 3 / 5`) of the viewport area.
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
        && matches!(
            copy_target,
            CopyRingTarget::Preserving { .. } | CopyRingTarget::PreservingIndexed { .. }
        )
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

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum RingKey {
    Sequential {
        generation: u64,
        buffer_count: u8,
        size: (u32, u32),
    },
    Indexed {
        generation: u64,
        size: (u32, u32),
    },
}

/// Pure, allocation-free ring-age state machine tracking back-buffer seeding, per-image sequence
/// numbers, and recent clamped damage rectangles.
#[derive(Clone, Debug, Default)]
pub struct CopyRing {
    key: Option<RingKey>,
    seeded: u8,
    history: [RectList<[u32; 4]>; MAX_RING_HISTORY],
    history_len: u8,
    history_head: u8,
    frame_seq: u64,
    image_seq: [u64; MAX_INDEXED_IMAGES],
}

impl CopyRing {
    /// Clears all seeding and history state so subsequent frames fail closed to [`CopyPlan::Whole`]
    /// until each back buffer has been re-seeded.
    #[inline]
    pub fn reset(&mut self) {
        self.key = None;
        self.seeded = 0;
        self.history_len = 0;
        self.history_head = 0;
        self.frame_seq = 0;
        self.image_seq = [0; MAX_INDEXED_IMAGES];
    }

    /// Number of consecutive back buffers currently seeded since the last reset or whole frame.
    #[cfg(any(test, feature = "test-hooks"))]
    #[inline]
    pub fn seeded_frames(&self) -> u8 {
        self.seeded
    }

    /// Whether every back buffer in the active sequential preserving ring has been seeded.
    #[cfg(any(test, feature = "test-hooks"))]
    #[inline]
    pub fn is_seeded(&self) -> bool {
        matches!(self.key, Some(RingKey::Sequential { buffer_count, .. }) if self.seeded >= buffer_count)
    }

    /// Records a whole-frame draw directly to the presentation target (such as priming):
    /// resets prior damage history because every pixel may have changed, and marks this back
    /// buffer as current (`1` of `buffer_count` for sequential rings, or only `image_index` for
    /// indexed rings) when `target` is preserving and valid.
    pub fn note_whole(&mut self, target: CopyRingTarget, size: (u32, u32)) {
        if size.0 == 0 || size.1 == 0 {
            self.reset();
            return;
        }
        match target {
            CopyRingTarget::NonPreserving => self.reset(),
            CopyRingTarget::Preserving {
                generation,
                buffer_count,
            } => {
                let Some(key) = validated_sequential_key(generation, buffer_count, size) else {
                    self.reset();
                    return;
                };
                self.reset();
                self.key = Some(key);
                self.seeded = 1;
            }
            CopyRingTarget::PreservingIndexed {
                generation,
                image_index,
                ..
            } => {
                if generation == 0 {
                    self.reset();
                    return;
                }
                let key = RingKey::Indexed { generation, size };
                if self.key != Some(key) {
                    self.reset();
                    self.key = Some(key);
                }
                self.record_indexed_whole(image_index);
            }
        }
    }

    /// Plans the copy from `kept_texture` to `dst` for one frame and advances the ring state.
    pub fn plan_copy(
        &mut self,
        target: CopyRingTarget,
        size: (u32, u32),
        partial: bool,
        rects: &[[u32; 4]],
    ) -> CopyPlan {
        if size.0 == 0 || size.1 == 0 {
            self.reset();
            return CopyPlan::Whole;
        }
        match target {
            CopyRingTarget::NonPreserving => {
                self.reset();
                CopyPlan::Whole
            }
            CopyRingTarget::Preserving {
                generation,
                buffer_count,
            } => self.plan_copy_sequential(generation, buffer_count, size, partial, rects),
            CopyRingTarget::PreservingIndexed {
                generation,
                image_index,
                image_preserved,
            } => self.plan_copy_indexed(generation, image_index, image_preserved, size, partial, rects),
        }
    }

    fn plan_copy_sequential(
        &mut self,
        generation: u64,
        buffer_count: u8,
        size: (u32, u32),
        partial: bool,
        rects: &[[u32; 4]],
    ) -> CopyPlan {
        let Some(key) = validated_sequential_key(generation, buffer_count, size) else {
            self.reset();
            return CopyPlan::Whole;
        };
        if self.key != Some(key) {
            self.reset();
            self.key = Some(key);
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

        coalesce_frames::<MAX_COMBINED_RECTS>(&self.history[..usize::from(self.history_len)], size)
    }

    fn record_indexed_whole(&mut self, image_index: u8) {
        let next_seq = self.frame_seq.checked_add(1).unwrap_or(1);
        self.frame_seq = next_seq;
        // Every other swap-chain image now lags behind an arbitrary full-frame change.
        self.image_seq = [0; MAX_INDEXED_IMAGES];
        if let Some(slot) = self.image_seq.get_mut(usize::from(image_index)) {
            *slot = next_seq;
        }
    }

    fn plan_copy_indexed(
        &mut self,
        generation: u64,
        image_index: u8,
        image_preserved: bool,
        size: (u32, u32),
        partial: bool,
        rects: &[[u32; 4]],
    ) -> CopyPlan {
        if generation == 0 {
            self.reset();
            return CopyPlan::Whole;
        }
        let key = RingKey::Indexed { generation, size };
        if self.key != Some(key) {
            self.reset();
            self.key = Some(key);
        }
        if !partial {
            self.record_indexed_whole(image_index);
            return CopyPlan::Whole;
        }

        let clamped = clamp_rect_list(rects, size);
        if clamped.is_empty() {
            // Fail closed on empty or fully out-of-bounds damage input.
            self.record_indexed_whole(image_index);
            return CopyPlan::Whole;
        }

        let idx = usize::from(image_index);
        let Some(next_seq) = self.frame_seq.checked_add(1) else {
            self.image_seq = [0; MAX_INDEXED_IMAGES];
            self.frame_seq = 1;
            self.history[1 % MAX_RING_HISTORY] = clamped;
            if let Some(slot) = self.image_seq.get_mut(idx) {
                *slot = 1;
            }
            return CopyPlan::Whole;
        };

        // Read prior history strictly before overwriting `next_seq % MAX_RING_HISTORY` so an exact
        // `MAX_RING_HISTORY`-frame gap retains all `MAX_RING_HISTORY` prior frames plus `clamped`.
        let prev_seq = self.frame_seq;
        let plan = match self.image_seq.get(idx).copied() {
            Some(last_seq)
                if image_preserved
                    && last_seq != 0
                    && prev_seq >= last_seq
                    && prev_seq - last_seq <= MAX_RING_HISTORY as u64 =>
            {
                let start = last_seq + 1;
                let prior =
                    (start..=prev_seq).map(|seq| &self.history[(seq as usize) % MAX_RING_HISTORY]);
                coalesce_frames::<MAX_COMBINED_INDEXED_RECTS>(
                    prior.chain(core::iter::once(&clamped)),
                    size,
                )
            }
            _ => CopyPlan::Whole,
        };

        self.frame_seq = next_seq;
        self.history[(next_seq as usize) % MAX_RING_HISTORY] = clamped;
        if let Some(slot) = self.image_seq.get_mut(idx) {
            *slot = next_seq;
        }
        plan
    }
}

#[inline]
fn validated_sequential_key(generation: u64, buffer_count: u8, size: (u32, u32)) -> Option<RingKey> {
    let buffers = usize::from(buffer_count);
    (generation != 0 && (2..=MAX_RING_BUFFERS).contains(&buffers)).then_some(RingKey::Sequential {
        generation,
        buffer_count,
        size,
    })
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

/// Coalesces up to `CAP` clamped rectangles (`32` sequential, `72` indexed) into at most
/// `MAX_RECTS` pairwise-disjoint rectangles via minimum-waste merging, falling back to
/// [`CopyPlan::Whole`] if a `(CAP + 1)`-th rectangle arrives (`> CAP`), the result is empty, or
/// the merged area exceeds `60%` of the viewport.
fn coalesce_frames<'a, const CAP: usize>(
    frames: impl IntoIterator<Item = &'a RectList<[u32; 4]>>,
    size: (u32, u32),
) -> CopyPlan {
    let mut buf = [[0u32; 4]; CAP];
    let mut len = 0usize;
    for frame_rects in frames {
        for &rect in frame_rects.as_slice() {
            let Some(r) = clamp_to_x0y0x1y1(rect, size) else {
                continue;
            };
            if len == CAP {
                return CopyPlan::Whole;
            }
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
            > viewport * u128::from(SUBRECT_AREA_LIMIT_NUM)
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

#[cfg(test)]
mod indexed_tests {
    use super::super::KeptDraw;
    use super::*;

    fn indexed(generation: u64, image_index: u8, image_preserved: bool) -> CopyRingTarget {
        CopyRingTarget::PreservingIndexed {
            generation,
            image_index,
            image_preserved,
        }
    }

    fn rects_of(plan: CopyPlan) -> Vec<[u32; 4]> {
        match plan {
            CopyPlan::Whole => panic!("expected CopyPlan::SubRects, got CopyPlan::Whole"),
            CopyPlan::SubRects(list) => list.to_vec(),
        }
    }

    #[test]
    fn out_of_order_sequence_unions_exact_age_and_escalates_unseen_image() {
        let mut ring = CopyRing::default();
        let size = (1000, 1000);
        let r1 = [10, 10, 20, 20];
        let r2 = [10, 100, 20, 20];
        let r3 = [10, 200, 20, 20];
        let r4 = [10, 300, 20, 20];
        let r5 = [10, 400, 20, 20];
        let r6 = [10, 500, 20, 20];

        // Sequence: 0, 1, 0, 1, 2, 0
        let t1 = indexed(1, 0, false);
        let p1 = ring.plan_copy(t1, size, true, &[r1]);
        assert_eq!(p1, CopyPlan::Whole);
        assert_eq!(kept_draw_for(true, true, t1, &p1), KeptDraw::PartialWholePresent);

        let t2 = indexed(1, 1, false);
        let p2 = ring.plan_copy(t2, size, true, &[r2]);
        assert_eq!(p2, CopyPlan::Whole);
        assert_eq!(kept_draw_for(true, true, t2, &p2), KeptDraw::PartialWholePresent);

        let t3 = indexed(1, 0, true);
        let p3 = ring.plan_copy(t3, size, true, &[r3]);
        assert_eq!(rects_of(p3), vec![r2, r3]);
        assert_eq!(kept_draw_for(true, true, t3, &p3), KeptDraw::Partial);

        let t4 = indexed(1, 1, true);
        let p4 = ring.plan_copy(t4, size, true, &[r4]);
        assert_eq!(rects_of(p4), vec![r3, r4]);
        assert_eq!(kept_draw_for(true, true, t4, &p4), KeptDraw::Partial);

        // First visit to image 2 copies whole and reports `PartialWholePresent`.
        let t5 = indexed(1, 2, false);
        let p5 = ring.plan_copy(t5, size, true, &[r5]);
        assert_eq!(p5, CopyPlan::Whole);
        assert_eq!(kept_draw_for(true, true, t5, &p5), KeptDraw::PartialWholePresent);

        // Returning to image 0 catches up across frames 4, 5, and 6 (including unseen image 2's r5).
        let t6 = indexed(1, 0, true);
        let p6 = ring.plan_copy(t6, size, true, &[r6]);
        assert_eq!(rects_of(p6), vec![r4, r5, r6]);
        assert_eq!(kept_draw_for(true, true, t6, &p6), KeptDraw::Partial);
        assert_eq!(kept_draw_for(false, true, t6, &CopyPlan::Whole), KeptDraw::Whole);
        assert_eq!(kept_draw_for(true, false, t5, &CopyPlan::Whole), KeptDraw::Partial);
    }

    #[test]
    fn unpreserved_whole_sibling_invalidation_and_generation_resets() {
        let mut ring = CopyRing::default();
        let size = (1000, 1000);
        let r1 = [10, 10, 10, 10];
        let r2 = [10, 50, 10, 10];
        let r3 = [10, 90, 10, 10];
        let r4 = [10, 130, 10, 10];

        assert_eq!(ring.plan_copy(indexed(1, 0, false), size, true, &[r1]), CopyPlan::Whole);
        assert_eq!(ring.plan_copy(indexed(1, 1, false), size, true, &[r2]), CopyPlan::Whole);

        // `image_preserved == false` forces `Whole` on image 0 while keeping sibling image 1 valid
        // and recording `r3` in history for image 1's catch-up.
        assert_eq!(ring.plan_copy(indexed(1, 0, false), size, true, &[r3]), CopyPlan::Whole);
        assert_eq!(rects_of(ring.plan_copy(indexed(1, 1, true), size, true, &[r4])), vec![r3, r4]);

        // Whole redraw (`partial == false`) invalidates sibling image 0, leaving image 1 current.
        assert_eq!(ring.plan_copy(indexed(1, 1, true), size, false, &[r1]), CopyPlan::Whole);
        assert_eq!(ring.plan_copy(indexed(1, 0, true), size, true, &[r2]), CopyPlan::Whole);
        assert_eq!(rects_of(ring.plan_copy(indexed(1, 1, true), size, true, &[r3])), vec![r2, r3]);

        // `note_whole` invalidates sibling image 1 while keeping image 0 current.
        ring.note_whole(indexed(1, 0, false), size);
        assert_eq!(ring.plan_copy(indexed(1, 1, true), size, true, &[r1]), CopyPlan::Whole);
        assert_eq!(rects_of(ring.plan_copy(indexed(1, 0, true), size, true, &[r2])), vec![r1, r2]);

        // Generation change resets every tracked slot.
        assert_eq!(ring.plan_copy(indexed(2, 0, true), size, true, &[r1]), CopyPlan::Whole);
        assert_eq!(ring.plan_copy(indexed(2, 1, true), size, true, &[r2]), CopyPlan::Whole);

        // Invalid generation `0` or zero viewport fails closed and resets.
        assert_eq!(ring.plan_copy(indexed(0, 0, true), size, true, &[r1]), CopyPlan::Whole);
        assert_eq!(ring.plan_copy(indexed(2, 0, true), size, true, &[r1]), CopyPlan::Whole);
        assert_eq!(ring.plan_copy(indexed(2, 0, true), (0, 100), true, &[r1]), CopyPlan::Whole);
        assert_eq!(ring.plan_copy(indexed(2, 0, true), size, true, &[r1]), CopyPlan::Whole);
    }

    #[test]
    fn indexed_bounds_history_window_area_cap_and_seq_rollover() {
        let mut ring = CopyRing::default();
        let size = (1000, 1000);
        let r0 = [0, 0, 10, 10];
        let r_oob = [10, 40, 10, 10];
        let r_after = [10, 80, 10, 10];

        assert_eq!(ring.plan_copy(indexed(1, 0, false), size, true, &[r0]), CopyPlan::Whole);
        // `>= MAX_INDEXED_IMAGES` fails closed to `Whole` yet records its rect for siblings.
        for oob in [MAX_INDEXED_IMAGES as u8, u8::MAX] {
            assert_eq!(
                ring.plan_copy(indexed(1, oob, true), size, true, &[r_oob]),
                CopyPlan::Whole,
            );
        }
        assert_eq!(
            rects_of(ring.plan_copy(indexed(1, 0, true), size, true, &[r_after])),
            vec![r_oob, r_after],
        );

        // Exact `MAX_RING_HISTORY` gap retains the oldest prior entry before overwriting its slot.
        let mut hist = CopyRing::default();
        let oldest = [0, 100, 10, 10];
        let mid = [50, 100, 10, 10];
        let cur = [100, 100, 10, 10];
        assert_eq!(hist.plan_copy(indexed(1, 0, false), size, true, &[r0]), CopyPlan::Whole);
        assert_eq!(hist.plan_copy(indexed(1, 1, false), size, true, &[oldest]), CopyPlan::Whole);
        for _ in 1..MAX_RING_HISTORY {
            assert!(matches!(
                hist.plan_copy(indexed(1, 1, true), size, true, &[mid]),
                CopyPlan::SubRects(_),
            ));
        }
        assert_eq!(
            rects_of(hist.plan_copy(indexed(1, 0, true), size, true, &[cur])),
            vec![oldest, mid, cur],
        );

        // Gap of `MAX_RING_HISTORY + 1` fails closed to `Whole`.
        for _ in 0..=MAX_RING_HISTORY {
            let _ = hist.plan_copy(indexed(1, 1, true), size, true, &[mid]);
        }
        assert_eq!(hist.plan_copy(indexed(1, 0, true), size, true, &[cur]), CopyPlan::Whole);

        // `> 60%` viewport area collapses to `Whole` for affected images (`<= 60%` stays `SubRects`).
        let mut area = CopyRing::default();
        assert_eq!(area.plan_copy(indexed(1, 0, false), (100, 100), true, &[r0]), CopyPlan::Whole);
        assert_eq!(area.plan_copy(indexed(1, 1, false), (100, 100), true, &[r0]), CopyPlan::Whole);
        assert_eq!(
            rects_of(area.plan_copy(indexed(1, 0, true), (100, 100), true, &[[0, 0, 100, 60]])),
            vec![[0, 0, 100, 60]],
        );
        assert_eq!(
            area.plan_copy(indexed(1, 0, true), (100, 100), true, &[[0, 0, 100, 61]]),
            CopyPlan::Whole,
        );
        assert_eq!(area.plan_copy(indexed(1, 1, true), (100, 100), true, &[r0]), CopyPlan::Whole);

        // `frame_seq == u64::MAX` rolls over cleanly without panicking.
        let mut wrap = CopyRing {
            key: Some(RingKey::Indexed { generation: 1, size: (100, 100) }),
            frame_seq: u64::MAX,
            image_seq: [u64::MAX; MAX_INDEXED_IMAGES],
            ..CopyRing::default()
        };
        assert_eq!(wrap.plan_copy(indexed(1, 0, true), (100, 100), true, &[r0]), CopyPlan::Whole);
        assert_eq!((wrap.frame_seq, wrap.image_seq[0], wrap.image_seq[1]), (1, 1, 0));
    }
}
