//! Pure planning, dependency analysis, and atlas shelf packing for `backdrop_blur`.
//!
//! Multiple independent `KIND_BACKDROP_BLUR` records in the same render pass share one
//! `ActivePass::split` and one packed pyramid texture (with one render pass per mip level across
//! the whole batch) whenever no draw between the batch leader and the candidate record can write
//! to the candidate's copied blur region (`rect` plus `3σ + 2` reach).
use super::color::{BackdropPrefixSpec, ColorTransferPolicy, PainterPrefixKey, optical_reach};
use super::{MAX_BACKDROP_BLURS, MIPS, SIGMAS, SLOT, SLOTS, STEP};
use crate::render::{Instance, Kind};

/// Maximum records packed into one shared pyramid batch. Bounds shelf-packing work to O(1) per
/// record while eliminating up to 96.9% of splits and pyramid passes on blur-heavy screens.
pub(super) const MAX_BATCH_MEMBERS: usize = 32;

/// Computes the next uniform-slot capacity for `count` blur records without exceeding
/// `max_buffer_size` or the `u32` dynamic-offset range.
pub(in crate::render) fn target_capacity(current: usize, count: usize, max_buffer_size: u64) -> usize {
    if count <= current { return current; }
    let stride = SLOTS as u64 * SLOT;
    let max_cap = (max_buffer_size.min(u32::MAX as u64) / stride) as usize;
    count
        .checked_next_power_of_two()
        .unwrap_or(usize::MAX)
        .max(MAX_BACKDROP_BLURS)
        .min(max_cap)
        .max(current)
}

/// Picks the level-0 pyramid dimensions (in half-resolution texels, multiples of `STEP`) for a
/// frame needing `need` inside window cap `cap`. Keeps `have` (growing axes as needed up to `cap`)
/// while its area is at most four times `need`'s area, and shrinks directly to `need` once a large
/// transient blur (such as a full-window dropzone) closes and leaves only a small control.
pub(in crate::render) fn pyramid_target_size(have: Option<[u32; 2]>, need: [u32; 2], cap: [u32; 2]) -> [u32; 2] {
    let need = [need[0].max(STEP), need[1].max(STEP)];
    let area = |s: [u32; 2]| u64::from(s[0]) * u64::from(s[1]);
    let limit = area(need).saturating_mul(4);
    match have {
        Some(h) if area(h) <= limit => {
            let grown = [0, 1].map(|k| h[k].min(cap[k]).max(need[k]));
            if area(grown) <= limit { grown } else { need }
        }
        _ => need,
    }
}

/// Returns the hysteresis dimension cap passed to `pyramid_target_size`: keeps pooled packed
/// pyramids up to `max_dim` (subject to the 4× area shrink rule) so small batch-size oscillations
/// such as 17 ↔ 16 visible pills do not reallocate both 7-mip chains every frame.
pub(super) fn pyramid_cap(need: [u32; 2], max_dim: u32) -> [u32; 2] {
    [max_dim.max(need[0]), max_dim.max(need[1])]
}

/// Computes the per-batch packed pyramid dimension cap (`STEP`-aligned) and level-0 texel area
/// ceiling for a `(vw, vh)` viewport and adapter `max_texture_dimension_2d`.
pub(super) fn pack_area_limit(vw: u32, vh: u32, max_texture_dim: u32) -> (u32, u64) {
    let aligned_max = (max_texture_dim / STEP) * STEP;
    let base_cap = [vw, vh].map(|v| (v.div_ceil(2) + STEP).next_multiple_of(STEP));
    let window_area = u64::from(base_cap[0]).saturating_mul(u64::from(base_cap[1]));
    let floor_area = u64::from(STEP) * u64::from(STEP) * 16;
    let dim_area = u64::from(aligned_max).saturating_mul(u64::from(aligned_max));
    (aligned_max, window_area.saturating_mul(2).max(floor_area).min(dim_area))
}

/// The up chain's start level `n` (1..=top) and the share of level `n` that gives `sigma`.
pub(in crate::render) fn levels(sigma: f32, top: usize) -> (usize, f32) {
    let top = top.clamp(1, SIGMAS.len() - 1);
    let sigma = sigma.clamp(SIGMAS[0], SIGMAS[top]);
    let n = (1..=top).find(|&n| sigma <= SIGMAS[n]).unwrap_or(top);
    let (a, b) = (SIGMAS[n - 1], SIGMAS[n]);
    (n, ((sigma * sigma - a * a) / (b * b - a * a)).clamp(0.0, 1.0))
}

/// Planned pyramid geometry for one `KIND_BACKDROP_BLUR` record, shared with `cpu_boot::backdrop`.
#[derive(Clone, Copy, Debug)]
pub(in crate::render) struct Plan {
    /// The up chain starts at this level (at least 1), mixing `share` of it with the finer level.
    pub levels: usize,
    pub share: f32,
    /// Optical sample reach (`3σ + 2` device pixels, clamped at `SIGMAS[levels]`).
    pub reach: f32,
    /// Window device pixels blurred: the rect plus the blur's reach, inside the viewport.
    pub region: [f32; 4],
    /// The pyramid's window origin, aligned to a texel of level `levels`.
    pub origin: [f32; 2],
    /// Minimum level-0 pyramid size in half-resolution texels (a positive multiple of `STEP`).
    pub size: [u32; 2],
}

/// Plans one backdrop blur record's region, aligned origin, start level and minimum pyramid size,
/// or returns `None` when its region is empty or non-finite.
pub(in crate::render) fn plan_region(i: &Instance, viewport: (u32, u32)) -> Option<Plan> {
    let sigma = i.params[0];
    if !sigma.is_finite() || !i.rect.iter().all(|v| v.is_finite()) { return None; }
    let (n, share) = levels(sigma, MIPS as usize - 1);
    let reach = optical_reach(sigma, SIGMAS[n]);
    let v = [viewport.0 as f32, viewport.1 as f32];
    let region = [
        (i.rect[0] - reach).max(0.0),
        (i.rect[1] - reach).max(0.0),
        (i.rect[0] + i.rect[2] + reach).min(v[0]),
        (i.rect[1] + i.rect[3] + reach).min(v[1]),
    ];
    if !(region[2] > region[0] && region[3] > region[1]) { return None; }
    // On level n's texel grid, so the blur stays put while content scrolls under it.
    let align = (2u32 << n) as f32;
    let origin = [(region[0] / align).floor() * align, (region[1] / align).floor() * align];
    let size = [0, 1].map(|k| ((((region[k + 2] - origin[k]) / 2.0).ceil() as u32).next_multiple_of(STEP)).max(STEP));
    Some(Plan { levels: n, share, reach, region, origin, size })
}

/// Finite, viewport-clamped clipped composite bounds `[x0, y0, x1, y1]` of `inst`.
pub(super) fn clip_bounds(inst: &Instance, viewport: (u32, u32)) -> [f32; 4] {
    let (r, c) = (inst.rect, inst.clip);
    if !r.iter().all(|v| v.is_finite()) || !c.iter().all(|v| v.is_finite()) {
        return [0.0; 4];
    }
    let (vw, vh) = (viewport.0 as f32, viewport.1 as f32);
    let x0 = r[0].max(c[0]).clamp(0.0, vw);
    let y0 = r[1].max(c[1]).clamp(0.0, vh);
    let x1 = (r[0] + r[2]).min(c[2]).clamp(x0, vw);
    let y1 = (r[1] + r[3]).min(c[3]).clamp(y0, vh);
    [x0, y0, x1, y1]
}

/// Inclusive-start, exclusive-end texel bounds `(x0, y0, x1, y1)` of pyramid level `m` covering
/// `region` plus two texels on each side (the reach of its taps into the next level), clamped to
/// the level's dimensions.
pub(in crate::render) fn level_scissor(region: [f32; 4], origin: [f32; 2], pyramid: [u32; 2], m: usize) -> (u32, u32, u32, u32) {
    let k = (2u32 << m) as f32;
    let (w, h) = ((pyramid[0] >> m).max(1), (pyramid[1] >> m).max(1));
    let x = (((region[0] - origin[0]) / k).floor() as u32).saturating_sub(2).min(w - 1);
    let y = (((region[1] - origin[1]) / k).floor() as u32).saturating_sub(2).min(h - 1);
    let r = (((region[2] - origin[0]) / k).ceil() as u32 + 2).min(w);
    let b = (((region[3] - origin[1]) / k).ceil() as u32 + 2).min(h);
    (x, y, r.max(x + 1), b.max(y + 1))
}

/// Scissor `(x, y, width, height)` in pyramid level `m` for a record placed at `tile_origin`
/// with tile dimensions `tile_size`. Singleton batches (`!batched`) clamp against the full
/// `pyramid_size`, preserving unbatched edge behavior verbatim; packed batches clamp strictly
/// inside their own `STEP`-aligned tile so sibling draws remain pairwise disjoint at every mip.
pub(super) fn tile_level_scissor(
    region: [f32; 4],
    origin: [f32; 2],
    tile_origin: [u32; 2],
    tile_size: [u32; 2],
    pyramid_size: [u32; 2],
    batched: bool,
    m: usize,
) -> (u32, u32, u32, u32) {
    if !batched {
        let (x, y, r, b) = level_scissor(region, origin, pyramid_size, m);
        return (x, y, r - x, b - y);
    }
    let (lx, ly, lr, lb) = level_scissor(region, origin, tile_size, m);
    let (gx, gy) = (tile_origin[0] >> m, tile_origin[1] >> m);
    (gx + lx, gy + ly, lr - lx, lb - ly)
}

/// Returns `true` when an isolated-layer `BackdropBlur` record's composite scissor stays within
/// `[0, vw] × [0, vh]`. Inside isolated rotated, blurred, or cached layers (`target.is_some()`),
/// fragments outside the viewport sample past `plan_region`'s viewport-clamped `align` guard
/// because `backdrop_composite.wgsl` does not clamp to `u.region`; keeping such records in
/// singleton batches (`tile_origin == [0, 0]`) avoids cross-tile bleed without modifying WGSL.
pub(super) fn composite_within_viewport(
    inst: &Instance,
    layer_origin: [f32; 2],
    layer_size: [u32; 2],
    viewport: (u32, u32),
) -> bool {
    let (r, c) = (inst.rect, inst.clip);
    if !r.iter().all(|v| v.is_finite())
        || !c.iter().all(|v| v.is_finite())
        || !layer_origin.iter().all(|v| v.is_finite())
    {
        return false;
    }
    let edge = |v: f32, o: f32, max: u32| (v - o).clamp(0.0, max as f32) as u32;
    let (x0, y0) = (
        edge(r[0].max(c[0]).floor(), layer_origin[0], layer_size[0]),
        edge(r[1].max(c[1]).floor(), layer_origin[1], layer_size[1]),
    );
    let (x1, y1) = (
        edge((r[0] + r[2]).min(c[2]).ceil(), layer_origin[0], layer_size[0]),
        edge((r[1] + r[3]).min(c[3]).ceil(), layer_origin[1], layer_size[1]),
    );
    if x1 <= x0 || y1 <= y0 { return true; }
    let (sx0, sy0) = (layer_origin[0] + x0 as f32, layer_origin[1] + y0 as f32);
    let (sx1, sy1) = (layer_origin[0] + x1 as f32, layer_origin[1] + y1 as f32);
    sx0 >= 0.0 && sy0 >= 0.0 && sx1 <= viewport.0 as f32 && sy1 <= viewport.1 as f32
}

/// One eligible `KIND_BACKDROP_BLUR` record entering batch planning.
#[derive(Clone, Copy, Debug)]
pub(super) struct PreparedInput {
    pub at: u32,
    /// `None` for the root frame pass, `Some(layer_idx)` for an isolated layer pass.
    pub target: Option<usize>,
    /// `false` when the record must stay in its own singleton batch (e.g. an isolated-layer
    /// composite extending outside the viewport).
    pub batchable: bool,
    /// Source color-space, transfer-encoding, range, and premultiplied-alpha contract.
    pub color: ColorTransferPolicy,
    /// Viewport-clamped clipped composite bounds `[x0, y0, x1, y1]` in window device pixels.
    pub clip_rect: [f32; 4],
    pub plan: Plan,
}

/// One record's placement inside its batch's packed pyramid atlas (level-0 half-res texels).
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct PackedTile {
    /// Window device-pixel origin aligned to `2 << levels`. Shifted left/up by `align` when
    /// `tile_origin` sits past `0` so bilinear taps at every mip stay strictly inside this tile.
    pub origin: [f32; 2],
    /// Level-0 offset inside the shared pyramid texture (multiples of `STEP`).
    pub tile_origin: [u32; 2],
    /// Level-0 dimensions of this tile (positive multiples of `STEP`).
    pub tile_size: [u32; 2],
}

/// Packed layout for a batch of one or more blur records.
#[derive(Clone, Debug, PartialEq)]
pub(super) struct PackedBatch {
    pub tiles: Vec<PackedTile>,
    pub total_size: [u32; 2],
}

/// A planned group of independent blur records drawn in the same pass that share one split.
#[derive(Clone, Debug)]
pub(super) struct BatchGroup {
    /// Indices into the caller's `inputs` slice, in ascending `at` order.
    pub members: Vec<usize>,
    /// Tile placement parallel to `members`.
    pub tiles: Vec<PackedTile>,
    /// Minimum level-0 pyramid dimensions required by this batch (multiples of `STEP`).
    pub total_size: [u32; 2],
    /// Exact painter-order prefix, color contract, clip, copy region, and optical sample reach.
    pub spec: BackdropPrefixSpec,
}

/// How a `Kind::Layer` record encountered between two blurs executes inside their pass.
#[derive(Clone, Copy, Debug)]
pub(in crate::render) enum LayerStep {
    /// Hidden, empty, or missing target: draws nothing through `end` inclusive.
    Skip { end: u32 },
    /// Draws its children directly into the enclosing pass.
    Inline,
    /// Rendered earlier into its own offscreen target; composites only `bounds` into this pass.
    Composite { end: u32, bounds: [f32; 4] },
    /// Non-finite or unresolvable layer scope: conservatively breaks the batch.
    Barrier,
}

/// Computes the shifted origin and padded `STEP`-aligned level-0 tile size for a record inside a
/// multi-record batch. Adding one level-`n` texel (`align = 2 << levels` window pixels) on every
/// interior side guarantees that `level_scissor` renders edge-clamped guard texels inside the tile
/// at every mip level `0..=levels`, so bilinear taps never read neighbouring tiles or cleared
/// hysteresis slack (preserving viewport-edge repeat without darkening).
fn padded_tile(plan: &Plan, pad_left: bool, pad_top: bool) -> ([f32; 2], [u32; 2]) {
    let align = (2u32 << plan.levels) as f32;
    let origin = [
        if pad_left { plan.origin[0] - align } else { plan.origin[0] },
        if pad_top { plan.origin[1] - align } else { plan.origin[1] },
    ];
    let size = [0, 1].map(|k| {
        let span_px = plan.region[k + 2] - origin[k] + align;
        let texels = (span_px / 2.0).ceil() as u32;
        texels.next_multiple_of(STEP).max(STEP)
    });
    (origin, size)
}

fn shelf_pack(
    plans: &[Plan],
    target_w: u32,
    frame_need: [u32; 2],
    max_dim: u32,
    max_area: u64,
) -> Option<PackedBatch> {
    let mut tiles = Vec::with_capacity(plans.len());
    let (mut cx, mut sy, mut sh, mut used_w) = (0u32, 0u32, 0u32, 0u32);
    for plan in plans {
        let (mut origin, mut size) = padded_tile(plan, cx > 0, sy > 0);
        if cx > 0 && cx.saturating_add(size[0]) > target_w {
            sy = sy.checked_add(sh)?;
            cx = 0;
            sh = 0;
            (origin, size) = padded_tile(plan, false, sy > 0);
        }
        let nx = cx.checked_add(size[0])?;
        let ny = sy.checked_add(size[1])?;
        if nx > max_dim || ny > max_dim { return None; }
        tiles.push(PackedTile { origin, tile_origin: [cx, sy], tile_size: size });
        cx = nx;
        used_w = used_w.max(cx);
        sh = sh.max(size[1]);
    }
    let total_h = sy.checked_add(sh)?;
    let combined_w = used_w.max(frame_need[0]);
    let combined_h = total_h.max(frame_need[1]);
    if total_h > max_dim || u64::from(combined_w).saturating_mul(u64::from(combined_h)) > max_area {
        return None;
    }
    Some(PackedBatch { tiles, total_size: [used_w, total_h] })
}

/// Packs `plans` into disjoint `STEP`-aligned level-0 pyramid tiles within `(max_dim, max_area)`,
/// accounting for the shared frame pyramid's existing `frame_need` per-axis envelope so mixed
/// aspect-ratio batches do not balloon `max_w * max_h`. A singleton batch keeps its exact
/// unpadded `Plan` geometry with zero guard expansion.
pub(super) fn pack_batch(
    plans: &[Plan],
    frame_need: [u32; 2],
    max_dim: u32,
    max_area: u64,
) -> Option<PackedBatch> {
    if plans.is_empty() { return None; }
    if plans.len() == 1 {
        let p = plans[0];
        return Some(PackedBatch {
            tiles: vec![PackedTile { origin: p.origin, tile_origin: [0, 0], tile_size: p.size }],
            total_size: p.size,
        });
    }
    let aligned_max = (max_dim / STEP) * STEP;
    if aligned_max < STEP { return None; }
    let mut max_w = STEP;
    let mut sum_w = 0u32;
    let mut sum_area = 0u64;
    for (idx, p) in plans.iter().enumerate() {
        let (_, s_left) = padded_tile(p, idx > 0, false);
        let (_, s_zero) = padded_tile(p, false, idx > 0);
        max_w = max_w.max(s_zero[0]);
        sum_w = sum_w.saturating_add(s_left[0]);
        sum_area = sum_area.saturating_add(u64::from(s_left[0]) * u64::from(s_left[1]));
    }
    if max_w > aligned_max { return None; }
    let raw_sqrt = ((sum_area as f64).sqrt().ceil() as u32).min(aligned_max);
    let sqrt_w = raw_sqrt.next_multiple_of(STEP).clamp(max_w, aligned_max);
    let frame_w = frame_need[0].clamp(max_w, aligned_max);
    let candidates = [max_w, sum_w.min(aligned_max), sqrt_w, frame_w];
    let mut best: Option<PackedBatch> = None;
    for (ci, &tw) in candidates.iter().enumerate() {
        if candidates[..ci].contains(&tw) { continue; }
        let Some(cand) = shelf_pack(plans, tw, frame_need, aligned_max, max_area) else { continue };
        if best.as_ref().is_none_or(|b| is_better_pack(&cand, b, frame_need)) {
            best = Some(cand);
        }
    }
    best
}

fn is_better_pack(cand: &PackedBatch, best: &PackedBatch, frame_need: [u32; 2]) -> bool {
    let metrics = |b: &PackedBatch| {
        let [w, h] = b.total_size;
        let cw = w.max(frame_need[0]);
        let ch = h.max(frame_need[1]);
        let combined = u64::from(cw).saturating_mul(u64::from(ch));
        let area = u64::from(w).saturating_mul(u64::from(h));
        let compact = cw <= ch.saturating_mul(4) && ch <= cw.saturating_mul(4);
        (combined, area, w.max(h), compact)
    };
    let (cc, ca, cm, c_ok) = metrics(cand);
    let (bc, ba, bm, b_ok) = metrics(best);
    // Prefer a compact (<= 4:1) layout over an extreme 1D strip when within 25% combined area,
    // avoiding prime-count orientation flips (e.g. 16 square <-> 17 vertical strip).
    if c_ok != b_ok {
        if c_ok && cc.saturating_mul(4) <= bc.saturating_mul(5) { return true; }
        if b_ok && bc.saturating_mul(4) <= cc.saturating_mul(5) { return false; }
    }
    (cc, ca, cm) < (bc, ba, bm)
}

/// NaN-safe half-open axis-aligned rectangle overlap test: returns `true` when any coordinate is
/// non-finite so degenerate records conservatively stay unbatched.
#[inline]
pub(super) fn rects_overlap(a: [f32; 4], b: [f32; 4]) -> bool {
    !(a[2] <= b[0] || a[0] >= b[2] || a[3] <= b[1] || a[1] >= b[3])
}

#[inline]
fn union_rect(cur: Option<[f32; 4]>, r: [f32; 4]) -> [f32; 4] {
    match cur {
        Some(c) => [c[0].min(r[0]), c[1].min(r[1]), c[2].max(r[2]), c[3].max(r[3])],
        None => r,
    }
}

enum WriteBounds {
    Empty,
    Rect([f32; 4]),
    Barrier,
}

/// Conservative device-pixel bounds written by a single non-`Layer` instance inside its pass.
fn instance_write_bounds(inst: &Instance) -> WriteBounds {
    match inst.kind() {
        Some(Kind::LayerEnd) => return WriteBounds::Empty,
        Some(Kind::Effect) => return WriteBounds::Barrier,
        _ => {}
    }
    let Some((x0, y0, x1, y1)) = inst.damage_quad_bounds() else {
        return WriteBounds::Empty;
    };
    let c = inst.clip;
    if !(x0.is_finite() && y0.is_finite() && x1.is_finite() && y1.is_finite()
        && c[0].is_finite() && c[1].is_finite() && c[2].is_finite() && c[3].is_finite())
    {
        return WriteBounds::Barrier;
    }
    // Pad by 1 px to cover rotated-glyph trig rounding and soft clip AA fringes.
    let pad = 1.0;
    let ix0 = (x0 - pad).max(c[0] - pad);
    let iy0 = (y0 - pad).max(c[1] - pad);
    let ix1 = (x1 + pad).min(c[2] + pad);
    let iy1 = (y1 + pad).min(c[3] + pad);
    if !(ix1 > ix0 && iy1 > iy0) {
        return WriteBounds::Empty;
    }
    WriteBounds::Rect([ix0, iy0, ix1, iy1])
}

#[derive(Clone, Copy)]
struct GapSummary {
    start: u32,
    end: u32,
    barrier: bool,
    bounds: Option<[f32; 4]>,
}

fn summarize_gap(
    start: u32,
    end: u32,
    instances: &[Instance],
    surfaces: &[u32],
    layer_at: &impl Fn(u32) -> Option<LayerStep>,
) -> GapSummary {
    if surfaces.iter().any(|&before| before > start && before <= end) {
        return GapSummary { start, end, barrier: true, bounds: None };
    }
    let mut bounds: Option<[f32; 4]> = None;
    let mut idx = start;
    while idx < end {
        let Some(inst) = instances.get(idx as usize) else {
            return GapSummary { start, end, barrier: true, bounds: None };
        };
        if inst.kind() == Some(Kind::Layer) {
            match layer_at(idx) {
                Some(LayerStep::Skip { end: layer_end }) if layer_end >= idx => {
                    idx = layer_end.saturating_add(1);
                }
                Some(LayerStep::Inline) => idx += 1,
                Some(LayerStep::Composite { end: layer_end, bounds: lb }) if layer_end >= idx => {
                    if lb[2] > lb[0] && lb[3] > lb[1] {
                        bounds = Some(union_rect(bounds, lb));
                    }
                    idx = layer_end.saturating_add(1);
                }
                _ => return GapSummary { start, end, barrier: true, bounds: None },
            }
            continue;
        }
        match instance_write_bounds(inst) {
            WriteBounds::Empty => {}
            WriteBounds::Rect(r) => bounds = Some(union_rect(bounds, r)),
            WriteBounds::Barrier => return GapSummary { start, end, barrier: true, bounds: None },
        }
        idx += 1;
    }
    GapSummary { start, end, barrier: false, bounds }
}

fn gap_touches_region(
    gap: GapSummary,
    region_px: [f32; 4],
    instances: &[Instance],
    layer_at: &impl Fn(u32) -> Option<LayerStep>,
) -> bool {
    if gap.barrier { return true; }
    let Some(union) = gap.bounds else { return false; };
    if !rects_overlap(union, region_px) { return false; }
    // Fast-reject box overlapped: check exact individual draws to avoid diagonal false positives.
    let mut idx = gap.start;
    while idx < gap.end {
        let Some(inst) = instances.get(idx as usize) else { return true; };
        if inst.kind() == Some(Kind::Layer) {
            match layer_at(idx) {
                Some(LayerStep::Skip { end: layer_end }) if layer_end >= idx => {
                    idx = layer_end.saturating_add(1);
                }
                Some(LayerStep::Inline) => idx += 1,
                Some(LayerStep::Composite { end: layer_end, bounds: lb }) if layer_end >= idx => {
                    if lb[2] > lb[0] && lb[3] > lb[1] && rects_overlap(lb, region_px) {
                        return true;
                    }
                    idx = layer_end.saturating_add(1);
                }
                _ => return true,
            }
            continue;
        }
        match instance_write_bounds(inst) {
            WriteBounds::Empty => {}
            WriteBounds::Rect(r) if rects_overlap(r, region_px) => return true,
            WriteBounds::Rect(_) => {}
            WriteBounds::Barrier => return true,
        }
        idx += 1;
    }
    false
}

fn build_prefix_spec(inputs: &[PreparedInput], members: &[usize]) -> BackdropPrefixSpec {
    let first = inputs[members[0]];
    let last = inputs[members[members.len() - 1]];
    let mut clip: Option<[f32; 4]> = None;
    let mut copy: Option<[f32; 4]> = None;
    let mut max_reach = 0.0f32;
    for &idx in members {
        let inp = inputs[idx];
        let c = inp.clip_rect;
        if c[2] > c[0] && c[3] > c[1] {
            clip = Some(union_rect(clip, c));
        }
        copy = Some(union_rect(copy, inp.plan.region));
        max_reach = max_reach.max(inp.plan.reach);
    }
    BackdropPrefixSpec {
        prefix: PainterPrefixKey {
            target: first.target.map(|t| t as u32),
            split_at: first.at,
            last_at: last.at,
            member_count: members.len() as u32,
        },
        color: first.color,
        clip_rect: clip.unwrap_or(first.clip_rect),
        copy_region: copy.unwrap_or(first.plan.region),
        max_sample_reach: max_reach,
    }
}

/// Groups eligible `BackdropBlur` records by render pass (`target`) and merges consecutive
/// records into shared split batches whenever they share the exact same `ColorTransferPolicy`,
/// no intervening draw in that pass touches the candidate's copied optical region (`3σ + 2`),
/// and the packed tiles fit within `(max_dim, max_area)`.
pub(super) fn plan_batches(
    inputs: &[PreparedInput],
    instances: &[Instance],
    surfaces: &[u32],
    allow_batching: bool,
    max_dim: u32,
    max_area: u64,
    layer_at: impl Fn(u32) -> Option<LayerStep>,
) -> Vec<BatchGroup> {
    if inputs.is_empty() { return Vec::new(); }
    if !allow_batching || inputs.len() == 1 {
        return inputs
            .iter()
            .enumerate()
            .map(|(idx, inp)| BatchGroup {
                members: vec![idx],
                tiles: vec![PackedTile {
                    origin: inp.plan.origin,
                    tile_origin: [0, 0],
                    tile_size: inp.plan.size,
                }],
                total_size: inp.plan.size,
                spec: build_prefix_spec(inputs, &[idx]),
            })
            .collect();
    }
    // Preserve ascending `at` order within each distinct target pass.
    let mut by_target: Vec<(Option<usize>, Vec<usize>)> = Vec::new();
    for (idx, inp) in inputs.iter().enumerate() {
        if let Some((_, list)) = by_target.iter_mut().find(|(t, _)| *t == inp.target) {
            list.push(idx);
        } else {
            by_target.push((inp.target, vec![idx]));
        }
    }
    // Seed the shared pyramid envelope with every record's unavoidable unpadded dimensions so
    // an earlier narrow batch prefers filling width already required by a later wide record.
    let mut frame_need = [STEP; 2];
    for inp in inputs {
        frame_need[0] = frame_need[0].max(inp.plan.size[0]);
        frame_need[1] = frame_need[1].max(inp.plan.size[1]);
    }
    let mut out = Vec::new();
    let mut cand_plans: Vec<Plan> = Vec::new();
    for (_, list) in by_target {
        if list.len() == 1 {
            let idx = list[0];
            let p = inputs[idx].plan;
            out.push(BatchGroup {
                members: vec![idx],
                tiles: vec![PackedTile { origin: p.origin, tile_origin: [0, 0], tile_size: p.size }],
                total_size: p.size,
                spec: build_prefix_spec(inputs, &[idx]),
            });
            continue;
        }
        let gaps: Vec<GapSummary> = list
            .windows(2)
            .map(|w| summarize_gap(inputs[w[0]].at, inputs[w[1]].at, instances, surfaces, &layer_at))
            .collect();
        let mut batch_start = 0usize;
        let first_plan = inputs[list[0]].plan;
        let mut cur_pack = PackedBatch {
            tiles: vec![PackedTile {
                origin: first_plan.origin,
                tile_origin: [0, 0],
                tile_size: first_plan.size,
            }],
            total_size: first_plan.size,
        };
        for pos in 1..list.len() {
            let r = inputs[list[pos]].plan.region;
            let region_px = [r[0].floor(), r[1].floor(), r[2].ceil(), r[3].ceil()];
            let leader = inputs[list[batch_start]];
            let cand = inputs[list[pos]];
            let independent = leader.batchable
                && cand.batchable
                && leader.color.can_share_snapshot(cand.color)
                && (pos - batch_start) < MAX_BATCH_MEMBERS
                && (batch_start..pos).all(|g| !gap_touches_region(gaps[g], region_px, instances, &layer_at));
            let next_pack = if independent {
                cand_plans.clear();
                cand_plans.extend(list[batch_start..=pos].iter().map(|&i| inputs[i].plan));
                pack_batch(&cand_plans, frame_need, max_dim, max_area)
            } else {
                None
            };
            if let Some(packed) = next_pack {
                cur_pack = packed;
            } else {
                frame_need[0] = frame_need[0].max(cur_pack.total_size[0]);
                frame_need[1] = frame_need[1].max(cur_pack.total_size[1]);
                let slice = &list[batch_start..pos];
                out.push(BatchGroup {
                    members: slice.to_vec(),
                    tiles: cur_pack.tiles,
                    total_size: cur_pack.total_size,
                    spec: build_prefix_spec(inputs, slice),
                });
                batch_start = pos;
                let p = inputs[list[pos]].plan;
                cur_pack = PackedBatch {
                    tiles: vec![PackedTile { origin: p.origin, tile_origin: [0, 0], tile_size: p.size }],
                    total_size: p.size,
                };
            }
        }
        frame_need[0] = frame_need[0].max(cur_pack.total_size[0]);
        frame_need[1] = frame_need[1].max(cur_pack.total_size[1]);
        let slice = &list[batch_start..];
        out.push(BatchGroup {
            members: slice.to_vec(),
            tiles: cur_pack.tiles,
            total_size: cur_pack.total_size,
            spec: build_prefix_spec(inputs, slice),
        });
    }
    out.sort_by_key(|g| inputs[g.members[0]].at);
    out
}

/// Number of pyramid render passes (`down` + `up`) required for a batch whose deepest member
/// uses `max_levels` (`levels + 1` down passes and `levels` up passes).
#[cfg(test)]
pub(super) fn batch_pyramid_passes(max_levels: usize) -> usize {
    max_levels * 2 + 1
}
