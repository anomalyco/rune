//! Conservative, bounded-`O(N)` front-to-back opaque-occluder culling for the GPU pass.
//!
//! Preserves the 1:1 index mapping between `Runtime::instances` and the GPU vertex buffer so
//! incremental block uploads, `write_patched`, `EffectSite::index`, native-surface
//! `before_instance` hooks, layer `begin..end` scopes, `draw_range`, and retained damage prefix
//! verification (`RetainedHazards`) stay untouched.

use crate::{Blend, Instance, Kind, LAYER_MASK_PARAM, LAYER_MOTION_BLUR_PARAM, LAYER_SCROLL_FADE_BLUR_PARAM, LAYER_SHADER_PARAM, corner_extent};

/// Sentinel stored in `Occlusion::occluded_by` when an instance is visible (not occluded).
pub const VISIBLE: u32 = u32::MAX;

/// Maximum active opaque occluders kept during the reverse scan.
pub const MAX_OCCLUDERS: usize = 16;

/// Maximum active `Kind::BackdropBlur` source-reach guards kept during the reverse scan.
/// Exceeding this cap clears both active occluders and guards so culling remains strictly `O(N)`
/// with zero heap allocation.
pub const MAX_BLUR_GUARDS: usize = 16;

/// Minimum inscribed opaque area (`px²`, equivalent to `64 × 64 px`) required for an opaque
/// `Kind::Rect` to enter the active occluder list.
pub const MIN_OCCLUDER_AREA: f32 = 4096.0;

/// Conservative anti-aliasing margin (`px`) subtracted from every occluder edge, corner reach,
/// and rectangular clip edge (strictly wider than the shader's `0.5 px` hard-edge AA ramp).
pub const AA_MARGIN: f32 = 1.0;

/// Maximum finite occluder edge coordinate magnitude (`px`). At `1e6`, `f32` ULP is `<= 0.0625 px`,
/// so `AA_MARGIN = 1.0` always shifts edges inward by at least 16 ULPs.
const MAX_OCCLUDER_COORD: f32 = 1e6;

#[derive(Clone, Copy)]
pub struct Occluder {
    pub index: u32,
    pub opaque: [f32; 4],
    pub area: f32,
}

impl Occluder {
    const EMPTY: Self = Self { index: VISIBLE, opaque: [0.0; 4], area: 0.0 };
}

#[derive(Clone, Copy)]
pub struct BlurGuard {
    pub index: u32,
    pub reach: [f32; 4],
}

impl BlurGuard {
    const EMPTY: Self = Self { index: VISIBLE, reach: [0.0; 4] };
}

/// Reusable per-renderer occlusion state stored on [`super::Uploads`].
#[derive(Default)]
pub struct Occlusion {
    /// Parallel to the uploaded instance slice: `VISIBLE` when the instance must draw, or the
    /// index `k > i` of a later opaque `Kind::Rect` whose inscribed opaque box strictly contains
    /// instance `i` with no intervening layer, effect, native-surface, or overlapping backdrop-blur
    /// fence. Left empty when zero instances are occluded so unoccluded frames skip per-instance
    /// checks during draw encoding.
    pub occluded_by: Vec<u32>,
    pub culled_count: u32,
    /// Sorted, deduplicated `SurfaceRenderer::before_instance` positions matching the last build.
    pub surface_fences: Vec<u32>,
    /// Reusable scratch buffer for sorting native-surface fences without per-frame allocation.
    pub scratch_fences: Vec<u32>,
    /// Reusable stack of open `Kind::LayerEnd` indices seen during the reverse scan.
    pub layer_ends: Vec<u32>,
    /// Instance count this occlusion map was built or validated for.
    pub built_len: usize,
    pub valid: bool,
    #[cfg(any(test, feature = "test-hooks"))]
    pub rebuilds: u64,
}

impl Occlusion {
    /// Returns `true` when zero instances are currently marked occluded.
    #[inline]
    pub fn is_empty(&self) -> bool {
        self.occluded_by.is_empty()
    }

    /// Returns `true` when the cached occlusion map matches the current uploaded instances.
    #[inline]
    pub fn is_valid(&self) -> bool {
        self.valid
    }

    /// Returns `true` when the cached occlusion map is valid for `prev_len` and has zero culled
    /// instances (`occluded_by` empty).
    #[inline]
    pub fn is_valid_empty_for(&self, prev_len: usize) -> bool {
        self.valid
            && self.culled_count == 0
            && self.occluded_by.is_empty()
            && self.built_len == prev_len
            && prev_len < VISIBLE as usize
    }

    /// Updates `built_len` after the caller proved that `[0..first_changed)` is unchanged and
    /// neither `prev[first_changed..]` nor `instances[first_changed..]` breaks empty occlusion.
    #[inline]
    pub fn keep_empty_for(&mut self, new_len: usize) {
        debug_assert!(self.valid && self.culled_count == 0 && self.occluded_by.is_empty());
        self.built_len = new_len;
    }

    /// Fast-path for streaming tail changes when `self` is a valid empty occlusion map for
    /// `prev.len()`: keeps `occluded_by` empty in `O(|tail|)` if no removed, modified, or
    /// appended instance in `prev[first_changed..]` or `new_instances[first_changed..]` can
    /// introduce an opaque occluder or alter layer-scope closing. Returns `true` when kept.
    #[cfg(any(test, feature = "test-hooks"))]
    pub fn try_keep_empty_tail(
        &mut self,
        prev: &[Instance],
        new_instances: &[Instance],
        first_changed: usize,
    ) -> bool {
        if !self.is_valid_empty_for(prev.len())
            || first_changed > prev.len()
            || first_changed > new_instances.len()
        {
            return false;
        }
        debug_assert!(super::same(&prev[..first_changed], &new_instances[..first_changed]));
        if prev[first_changed..].iter().any(tail_breaks_empty_occlusion)
            || new_instances[first_changed..]
                .iter()
                .any(tail_breaks_empty_occlusion)
        {
            return false;
        }
        self.built_len = new_instances.len();
        true
    }

    /// Drops the current occlusion map while retaining allocated capacities for reuse.
    #[inline]
    pub fn invalidate(&mut self) {
        self.valid = false;
        self.occluded_by.clear();
        self.culled_count = 0;
        self.built_len = 0;
    }

    /// Retained CPU heap bytes across `occluded_by`, `layer_ends`, `surface_fences`, and
    /// `scratch_fences`.
    #[inline]
    pub fn heap_bytes(&self) -> usize {
        (self.occluded_by.capacity()
            + self.layer_ends.capacity()
            + self.surface_fences.capacity()
            + self.scratch_fences.capacity())
            .saturating_mul(std::mem::size_of::<u32>())
    }

    /// Shrinks oversized occlusion vectors with 2× hysteresis during periodic soft trims
    /// (`Uploads::trim_unused_shadow` / `shrink_idle`) while preserving live entries.
    pub fn trim_unused(&mut self) {
        fn shrink_non_empty(v: &mut Vec<u32>, floor: usize) {
            let target = v.len().max(floor);
            if v.capacity() > target.saturating_mul(2) {
                v.shrink_to(target);
            }
        }
        if self.occluded_by.is_empty() {
            if self.occluded_by.capacity() > 0 {
                self.occluded_by = Vec::new();
            }
        } else {
            shrink_non_empty(&mut self.occluded_by, 1024);
        }
        shrink_non_empty(&mut self.layer_ends, 32);
        if self.surface_fences.is_empty() {
            if self.surface_fences.capacity() > 0 {
                self.surface_fences = Vec::new();
            }
        } else {
            shrink_non_empty(&mut self.surface_fences, 16);
        }
        if self.scratch_fences.is_empty() {
            if self.scratch_fences.capacity() > 0 {
                self.scratch_fences = Vec::new();
            }
        } else {
            shrink_non_empty(&mut self.scratch_fences, 16);
        }
    }

    /// Releases heap buffers when the renderer rests (`Renderer::give_back(true)`).
    #[cfg(not(target_arch = "wasm32"))]
    pub fn give_back(&mut self) {
        self.valid = false;
        self.culled_count = 0;
        self.built_len = 0;
        self.occluded_by = Vec::new();
        self.surface_fences = Vec::new();
        self.scratch_fences = Vec::new();
        self.layer_ends = Vec::new();
    }

    /// Updates cached native-surface fences and invalidates the map if any fence moved.
    pub fn sync_surfaces(&mut self, surfaces: Option<&rune_media::native_surface::SurfaceRenderer>) {
        let Some(s) = surfaces else {
            if !self.surface_fences.is_empty() {
                self.surface_fences.clear();
                self.invalidate();
            }
            return;
        };
        let count = s.len();
        if count == 0 {
            if !self.surface_fences.is_empty() {
                self.surface_fences.clear();
                self.invalidate();
            }
            return;
        }
        if self.surface_fences.len() == count
            && (0..count).all(|idx| self.surface_fences[idx] == s.before_instance(idx))
        {
            return;
        }
        self.scratch_fences.clear();
        self.scratch_fences.reserve(count);
        for idx in 0..count {
            self.scratch_fences.push(s.before_instance(idx));
        }
        self.scratch_fences.sort_unstable();
        self.scratch_fences.dedup();
        if self.scratch_fences != self.surface_fences {
            std::mem::swap(&mut self.surface_fences, &mut self.scratch_fences);
            self.invalidate();
        }
    }

    /// Rebuilds the occlusion map if instances or native-surface fences changed since the last
    /// `prepare`. Steady unchanged frames return immediately.
    pub fn ensure(
        &mut self,
        instances: &[Instance],
        surfaces: Option<&rune_media::native_surface::SurfaceRenderer>,
    ) {
        self.sync_surfaces(surfaces);
        if self.valid {
            return;
        }
        self.rebuild(instances);
        self.valid = true;
    }

    /// Rebuilds occlusion against caller-supplied `fences` (for deterministic unit testing).
    #[cfg(any(test, feature = "test-hooks"))]
    pub fn rebuild_with_fences(&mut self, instances: &[Instance], fences: &[u32]) {
        self.surface_fences.clear();
        self.surface_fences.extend_from_slice(fences);
        self.surface_fences.sort_unstable();
        self.surface_fences.dedup();
        self.rebuild(instances);
        self.valid = true;
    }

    #[cfg(any(test, feature = "test-hooks"))]
    pub fn culled_count(&self) -> u32 {
        self.culled_count
    }

    #[cfg(any(test, feature = "test-hooks"))]
    pub fn occluded_by(&self, index: usize) -> Option<u32> {
        let k = *self.occluded_by.get(index)?;
        (k != VISIBLE).then_some(k)
    }

    #[cfg(any(test, feature = "test-hooks"))]
    pub fn capacity(&self) -> usize {
        self.occluded_by.capacity()
    }

    /// Visits maximal contiguous visible sub-ranges of `span` when drawing a pass that runs
    /// through `cull_end` (exclusive), preserving exact painter order. An instance occluded by
    /// `k >= cull_end` stays visible so partial `draw_range` / `prepare_lists` calls never drop
    /// content whose occluder lies outside the drawn range.
    #[inline]
    pub fn for_each_visible(
        &self,
        span: std::ops::Range<u32>,
        cull_end: u32,
        mut emit: impl FnMut(std::ops::Range<u32>),
    ) {
        if span.is_empty() {
            return;
        }
        if self.occluded_by.is_empty() {
            emit(span);
            return;
        }
        let end = span.end as usize;
        let slice = &self.occluded_by[..end.min(self.occluded_by.len())];
        let mut at = span.start as usize;
        while at < slice.len() {
            while at < slice.len() && slice[at] < cull_end {
                at += 1;
            }
            if at >= slice.len() {
                break;
            }
            let start = at;
            at += 1;
            while at < slice.len() && slice[at] >= cull_end {
                at += 1;
            }
            emit(start as u32..at as u32);
        }
        if slice.len() < end {
            let tail_start = (span.start as usize).max(slice.len());
            if tail_start < end {
                emit(tail_start as u32..end as u32);
            }
        }
    }

    pub fn rebuild(&mut self, instances: &[Instance]) {
        self.occluded_by.clear();
        self.culled_count = 0;
        self.layer_ends.clear();
        self.built_len = instances.len();
        #[cfg(any(test, feature = "test-hooks"))]
        {
            self.rebuilds += 1;
        }
        if instances.len() < 2 || instances.len() >= VISIBLE as usize {
            return;
        }

        let mut occluders = [Occluder::EMPTY; MAX_OCCLUDERS];
        let mut occ_len = 0usize;
        let mut blurs = [BlurGuard::EMPTY; MAX_BLUR_GUARDS];
        let mut blur_len = 0usize;
        let mut fence_idx = self.surface_fences.partition_point(|&b| (b as usize) < instances.len());

        for i in (0..instances.len()).rev() {
            // A native surface with `before_instance == b` draws before instance `b`, so stepping
            // to `i < b` crosses that fence and forbids culling across it.
            while fence_idx > 0 && self.surface_fences[fence_idx - 1] as usize > i {
                fence_idx -= 1;
                occ_len = 0;
                blur_len = 0;
            }

            let inst = &instances[i];
            match inst.kind() {
                Some(Kind::LayerEnd) => {
                    occ_len = 0;
                    blur_len = 0;
                    self.layer_ends.push(i as u32);
                    continue;
                }
                Some(Kind::Layer) => {
                    occ_len = 0;
                    blur_len = 0;
                    let end = self
                        .layer_ends
                        .pop()
                        .unwrap_or((instances.len() - 1) as u32) as usize;
                    let disable_inside = inst.layer_blend() == Blend::PlusLighter || !inst.layer_blend_mode().is_normal()
                        || inst.params[3] == LAYER_SHADER_PARAM
                        || inst.params[3] == LAYER_MASK_PARAM
                        || inst.params[3] == LAYER_MOTION_BLUR_PARAM
                        || inst.params[3] == LAYER_SCROLL_FADE_BLUR_PARAM;
                    if disable_inside && !self.occluded_by.is_empty() {
                        for slot in &mut self.occluded_by[i..=end] {
                            if *slot != VISIBLE {
                                *slot = VISIBLE;
                                self.culled_count -= 1;
                            }
                        }
                    }
                    continue;
                }
                Some(Kind::Effect) => {
                    occ_len = 0;
                    blur_len = 0;
                    continue;
                }
                Some(Kind::BackdropBlur) => {
                    if occ_len == 0 {
                        continue;
                    }
                    let Some(reach) = blur_source_reach(inst) else {
                        occ_len = 0;
                        blur_len = 0;
                        continue;
                    };
                    if !occluders[..occ_len].iter().any(|o| rects_overlap(o.opaque, reach)) {
                        continue;
                    }
                    if blur_len < MAX_BLUR_GUARDS {
                        blurs[blur_len] = BlurGuard { index: i as u32, reach };
                        blur_len += 1;
                    } else {
                        occ_len = 0;
                        blur_len = 0;
                    }
                    continue;
                }
                None => continue,
                Some(
                    Kind::Rect
                    | Kind::Shadow
                    | Kind::Glyph
                    | Kind::Inset
                    | Kind::Gradient
                    | Kind::Segment
                    | Kind::Triangle
                    | Kind::Image
                    | Kind::Dashed
                    | Kind::Radial,
                ) => {}
            }

            if occ_len > 0
                && let Some(bounds) = candidate_bounds(inst)
                && let Some(occ_index) = find_occluder(&occluders[..occ_len], &blurs[..blur_len], bounds)
            {
                if self.occluded_by.is_empty() {
                    self.occluded_by.resize(instances.len(), VISIBLE);
                }
                self.occluded_by[i] = occ_index;
                self.culled_count += 1;
            }

            if let Some(opaque) = occluder_opaque_box_max_area(inst) {
                let area = (opaque[2] - opaque[0]) * (opaque[3] - opaque[1]);
                insert_occluder(
                    &mut occluders,
                    &mut occ_len,
                    &blurs[..blur_len],
                    Occluder { index: i as u32, opaque, area },
                );
            }
        }

        if self.culled_count == 0 {
            self.occluded_by.clear();
        }
    }
}

/// Returns `true` when replacing `old` with `new` at the same index in a same-length instance
/// slice is guaranteed to leave [`Occlusion::rebuild`] with an identical `occluded_by` map,
/// allowing a valid occlusion map to be reused without rescanning all `N` instances.
#[inline]
pub fn preserves_occlusion(old: &Instance, new: &Instance) -> bool {
    let old_kind = old.kind();
    if old_kind != new.kind() {
        return false;
    }
    let Some(kind) = old_kind else {
        return true;
    };
    if matches!(kind, Kind::Layer | Kind::LayerEnd | Kind::Effect | Kind::BackdropBlur) {
        return false;
    }
    if candidate_bounds(old) != candidate_bounds(new) {
        return false;
    }
    kind != Kind::Rect || occluder_opaque_box_max_area(old) == occluder_opaque_box_max_area(new)
}

/// Returns `true` when `inst` in a changed/appended/removed tail can break an otherwise empty
/// occlusion map (either an opaque occluder passing `occluder_opaque_box_max_area` or a
/// `Kind::Layer` / `Kind::LayerEnd` marker that can shift layer-scope pairing during reverse scan).
#[inline]
pub fn tail_breaks_empty_occlusion(inst: &Instance) -> bool {
    match inst.kind() {
        Some(Kind::Layer | Kind::LayerEnd) => true,
        Some(Kind::Rect) => {
            inst.fill[3] == 1.0
                && inst.rect[2] > 0.0
                && inst.rect[3] > 0.0
                && inst.rect[2] * inst.rect[3] >= MIN_OCCLUDER_AREA
                && occluder_opaque_box_max_area(inst).is_some()
        }
        _ => false,
    }
}

#[derive(Clone, Copy)]
enum InscribedTrim {
    Both,
    Vertical,
    Horizontal,
}

/// Returns the conservative inscribed axis-aligned opaque box `[x0, y0, x1, y1]` (window device
/// pixels) where `inst` is guaranteed to shade with `alpha == 1.0` and overwrite the destination
/// under `Blend::SourceOver`, or `None` if `inst` cannot safely act as an occluder.
#[cfg(any(test, feature = "test-hooks"))]
pub fn occluder_opaque_box(inst: &Instance) -> Option<[f32; 4]> {
    occluder_opaque_box_with(inst, InscribedTrim::Both)
}

/// Returns the larger-area conservative axis-trimmed opaque core `[x0, y0, x1, y1]`
/// (full-width vertical trim vs full-height horizontal trim) so rounded bottom sheets and dialogs
/// keep their full horizontal interior clear of rounded corner insets.
pub fn occluder_opaque_box_max_area(inst: &Instance) -> Option<[f32; 4]> {
    if inst.radii == [0.0; 4] {
        return occluder_opaque_box_with(inst, InscribedTrim::Both);
    }
    let v = occluder_opaque_box_with(inst, InscribedTrim::Vertical);
    let h = occluder_opaque_box_with(inst, InscribedTrim::Horizontal);
    match (v, h) {
        (Some(vb), Some(hb)) => {
            let va = (vb[2] - vb[0]) * (vb[3] - vb[1]);
            let ha = (hb[2] - hb[0]) * (hb[3] - hb[1]);
            Some(if va >= ha { vb } else { hb })
        }
        (Some(b), None) | (None, Some(b)) => Some(b),
        (None, None) => None,
    }
}

fn occluder_opaque_box_with(inst: &Instance, trim: InscribedTrim) -> Option<[f32; 4]> {
    if inst.kind() != Some(Kind::Rect) || inst.fade != [0; 4] {
        return None;
    }
    if !all_finite(inst.rect)
        || !all_finite(inst.radii)
        || !all_finite(inst.fill)
        || !all_finite(inst.border)
        || !all_finite(inst.params)
        || !all_finite(inst.uv)
        || !all_finite(inst.clip)
    {
        return None;
    }
    // Exact unit alpha: `< 1.0` blends with dst; `> 1.0` produces negative `1.0 - src.a` on
    // unclamped floating-point layer targets (`Rgba16Float`).
    if inst.fill[3] != 1.0 {
        return None;
    }
    // Exact zero soft edge: `> 0.0` feathers edges; `< 0.0` shrinks `base_vs`'s quad expansion.
    if inst.params[2] != 0.0 {
        return None;
    }
    let [rx, ry, rw, rh] = inst.rect;
    if !(rw > 0.0 && rh > 0.0) {
        return None;
    }
    let outer = [rx, ry, rx + rw, ry + rh];
    if !outer.iter().all(|v| v.abs() <= MAX_OCCLUDER_COORD) {
        return None;
    }
    // Reject banded border rings (`uv[2] < 0`) and slanted rects (`uv[2] == 0 && uv[3] < 0`).
    if inst.uv[2] < 0.0 || (inst.uv[2] == 0.0 && inst.uv[3] < 0.0) {
        return None;
    }

    let bw = inst.params[0];
    let box_inner = if bw <= 0.0 {
        if inst.uv != [0.0; 4] {
            return None;
        }
        inscribed_rounded_box(outer, inst.radii, AA_MARGIN, trim)
    } else if inst.uv == [0.0; 4] {
        // Uniform border: `d <= -(bw + AA_MARGIN)` guarantees `ring == 0` and `under == 1` in
        // `shader.wgsl`'s `border_over`, emitting `fill` unchanged regardless of border alpha.
        inscribed_rounded_box(outer, inst.radii, bw + AA_MARGIN, trim)
    } else {
        // Per-side border widths `[top, right, bottom, left]` in `uv`. Intersect the outer and
        // inner inscribed boxes so both `d <= -AA_MARGIN` and `inner_d <= -AA_MARGIN` hold even
        // for asymmetric continuous corners.
        let [bt, br, bb, bl] = inst.uv;
        if !(bt >= 0.0 && br >= 0.0 && bb >= 0.0 && bl >= 0.0) {
            return None;
        }
        let inner = [outer[0] + bl, outer[1] + bt, outer[2] - br, outer[3] - bb];
        if !(inner[2] > inner[0] && inner[3] > inner[1]) {
            return None;
        }
        let cut = [bt.max(bl), bt.max(br), bb.max(br), bb.max(bl)];
        let inner_radii = std::array::from_fn(|n| {
            (inst.radii[n].abs() - cut[n]).max(0.0).copysign(inst.radii[n])
        });
        let a = inscribed_rounded_box(outer, inst.radii, AA_MARGIN, trim);
        let b = inscribed_rounded_box(inner, inner_radii, AA_MARGIN, trim);
        [a[0].max(b[0]), a[1].max(b[1]), a[2].min(b[2]), a[3].min(b[3])]
    };

    let ox0 = box_inner[0].max(inst.clip[0] + AA_MARGIN);
    let oy0 = box_inner[1].max(inst.clip[1] + AA_MARGIN);
    let ox1 = box_inner[2].min(inst.clip[2] - AA_MARGIN);
    let oy1 = box_inner[3].min(inst.clip[3] - AA_MARGIN);
    if !all_finite([ox0, oy0, ox1, oy1]) {
        return None;
    }
    // Guard against huge `clip` coordinates losing precision when adding/subtracting `AA_MARGIN`.
    if !(ox0 - inst.clip[0] >= 0.5
        && inst.clip[2] - ox1 >= 0.5
        && oy0 - inst.clip[1] >= 0.5
        && inst.clip[3] - oy1 >= 0.5)
    {
        return None;
    }
    let (ow, oh) = (ox1 - ox0, oy1 - oy0);
    if !(ow > 0.0 && oh > 0.0) {
        return None;
    }
    let area = ow * oh;
    (area.is_finite() && area >= MIN_OCCLUDER_AREA).then_some([ox0, oy0, ox1, oy1])
}

/// Shrinks `edges = [x0, y0, x1, y1]` past corner arcs (circular and negative Apple continuous
/// corners) plus `margin`. Both `Vertical` and `Horizontal` trims lie strictly inside
/// `sd_rounded <= -margin` because past a corner's extent along either axis both circular and
/// continuous SDFs reduce to straight-edge distance.
#[inline]
fn inscribed_rounded_box(edges: [f32; 4], radii: [f32; 4], margin: f32, trim: InscribedTrim) -> [f32; 4] {
    let max_r = ((edges[2] - edges[0]) * 0.5).min((edges[3] - edges[1]) * 0.5);
    let reach = |r: f32| {
        if r < 0.0 {
            corner_extent(-(-r).min(max_r))
        } else {
            r.min(max_r)
        }
    };
    let [r_tl, r_tr, r_br, r_bl] = radii.map(reach);
    match trim {
        InscribedTrim::Both => [
            edges[0] + r_tl.max(r_bl) + margin,
            edges[1] + r_tl.max(r_tr) + margin,
            edges[2] - r_tr.max(r_br) - margin,
            edges[3] - r_bl.max(r_br) - margin,
        ],
        InscribedTrim::Vertical => [
            edges[0] + margin,
            edges[1] + r_tl.max(r_tr) + margin,
            edges[2] - margin,
            edges[3] - r_bl.max(r_br) - margin,
        ],
        InscribedTrim::Horizontal => [
            edges[0] + r_tl.max(r_bl) + margin,
            edges[1] + margin,
            edges[2] - r_tr.max(r_br) - margin,
            edges[3] - margin,
        ],
    }
}

/// Conservative source-pixel reach `[x0, y0, x1, y1]` sampled by a `Kind::BackdropBlur` (`+3σ + 2`
/// expanded to integer pixel edges plus a `1 px` bilinear-clamp guard), without clamping to the
/// window viewport so isolated offscreen layers stay sound.
fn blur_source_reach(inst: &Instance) -> Option<[f32; 4]> {
    let sigma = inst.params[0];
    let r = inst.rect;
    if !sigma.is_finite() || !all_finite(r) {
        return None;
    }
    let reach = sigma.max(0.0) * 3.0 + 2.0;
    let rx0 = r[0].min(r[0] + r[2]);
    let rx1 = r[0].max(r[0] + r[2]);
    let ry0 = r[1].min(r[1] + r[3]);
    let ry1 = r[1].max(r[1] + r[3]);
    let out = [
        (rx0 - reach).floor() - 1.0,
        (ry0 - reach).floor() - 1.0,
        (rx1 + reach).ceil() + 1.0,
        (ry1 + reach).ceil() + 1.0,
    ];
    all_finite(out).then_some(out)
}

/// Conservative window device-pixel bounds `[x0, y0, x1, y1]` enclosing every pixel centre `inst`
/// may rasterize, or `None` if `inst` must never be culled.
pub fn candidate_bounds(inst: &Instance) -> Option<[f32; 4]> {
    let kind = inst.kind()?;
    if kind == Kind::Glyph && inst.params[3] < 0.0 {
        return None;
    }
    if !all_finite(inst.rect) || !all_finite(inst.clip) || !all_finite(inst.params) {
        return None;
    }
    if matches!(kind, Kind::Rect | Kind::Shadow) && !all_finite(inst.uv) {
        return None;
    }
    if inst.rect[2] < 0.0 || inst.rect[3] < 0.0 {
        return None;
    }
    let [mut x0, mut y0, mut x1, mut y1] = inst.quad_bounds()?;
    if !all_finite([x0, y0, x1, y1]) || x1 < x0 || y1 < y0 {
        return None;
    }
    if kind == Kind::Glyph && inst.params[0] != 0.0 {
        x0 -= 1.0;
        y0 -= 1.0;
        x1 += 1.0;
        y1 += 1.0;
    }
    // Expand `clip` by `1.0 px`, strictly enclosing `clip_alpha_stops`'s `0.5 px` hard-edge AA ramp.
    let cx0 = x0.max(inst.clip[0] - 1.0);
    let cy0 = y0.max(inst.clip[1] - 1.0);
    let cx1 = x1.min(inst.clip[2] + 1.0);
    let cy1 = y1.min(inst.clip[3] + 1.0);
    (all_finite([cx0, cy0, cx1, cy1]) && cx1 > cx0 && cy1 > cy0).then_some([cx0, cy0, cx1, cy1])
}

#[inline]
fn find_occluder(occluders: &[Occluder], blurs: &[BlurGuard], bounds: [f32; 4]) -> Option<u32> {
    for o in occluders {
        if !rect_contains(o.opaque, bounds) {
            continue;
        }
        let blocked = !blurs.is_empty()
            && blurs.iter().any(|b| b.index < o.index && rects_overlap(bounds, b.reach));
        if !blocked {
            return Some(o.index);
        }
    }
    None
}

fn insert_occluder(
    occluders: &mut [Occluder; MAX_OCCLUDERS],
    occ_len: &mut usize,
    blurs: &[BlurGuard],
    candidate: Occluder,
) {
    // Drop existing occluders strictly contained in `candidate`: because `candidate` has a smaller
    // painter index, it covers a superset of pixels with strictly fewer intervening blurs and a
    // tighter `draw_range` endpoint.
    let mut write = 0;
    for read in 0..*occ_len {
        let existing = occluders[read];
        if !rect_contains(candidate.opaque, existing.opaque) {
            occluders[write] = existing;
            write += 1;
        }
    }
    *occ_len = write;

    let slot = if *occ_len < MAX_OCCLUDERS {
        let s = *occ_len;
        *occ_len += 1;
        s
    } else {
        // When full, skip a candidate already contained in an existing occluder with no
        // intervening blur over its area so disjoint occluders keep their slots.
        let redundant = occluders[..*occ_len].iter().any(|o| {
            rect_contains(o.opaque, candidate.opaque)
                && !blurs.iter().any(|b| b.index < o.index && rects_overlap(candidate.opaque, b.reach))
        });
        if redundant {
            return;
        }
        let mut min_idx = 0;
        let mut min_area = occluders[0].area;
        for (k, occ) in occluders[..*occ_len].iter().enumerate().skip(1) {
            if occ.area < min_area {
                min_area = occ.area;
                min_idx = k;
            }
        }
        if candidate.area < min_area {
            return;
        }
        min_idx
    };
    occluders[slot] = candidate;
    if slot > 0 && occluders[slot].area > occluders[0].area {
        occluders.swap(0, slot);
    }
}

#[inline]
fn all_finite(v: [f32; 4]) -> bool {
    v[0].is_finite() && v[1].is_finite() && v[2].is_finite() && v[3].is_finite()
}

#[inline]
fn rect_contains(outer: [f32; 4], inner: [f32; 4]) -> bool {
    outer[0] <= inner[0] && outer[1] <= inner[1] && outer[2] >= inner[2] && outer[3] >= inner[3]
}

#[inline]
fn rects_overlap(a: [f32; 4], b: [f32; 4]) -> bool {
    a[0] <= b[2] && a[2] >= b[0] && a[1] <= b[3] && a[3] >= b[1]
}
