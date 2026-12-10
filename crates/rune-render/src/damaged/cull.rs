//! Instance and layer culling and bounds helpers for retained partial-damage frames.

use super::{Instance, Kind, MAX_RECTS};

/// Per-rectangle instance draw runs for a partial frame.
pub type Runs = Vec<Vec<std::ops::Range<u32>>>;

/// A partial frame's rectangles, the runs drawn in each, and whether a layer is among them.
pub type Cull = (Vec<[u32; 4]>, std::sync::Arc<Runs>, bool);

/// Instances hashed together as one cached-units block (`64 * 128 B = 8 KiB`).
const UNIT_BLOCK: usize = 64;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct UnitBlock { digest: [u64; 2], has_layer: bool }

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct UnitsCacheKey { size: (u32, u32), len: usize, has_layers: bool }

/// Reusable per-renderer culling scratch shared across `arm_damage_culled` and `arm_loop`.
/// Retains computed [`Units`] keyed by `(size, instances.len())` with a per-[`UNIT_BLOCK`]
/// geometry digest so unchanged/colour-only blocks skip `pixel_bounds` and isolated non-layer
/// dirty blocks patch in place.
#[derive(Default)]
pub struct CullScratch {
    pub units: Units,
    pub unit_blocks: Vec<UnitBlock>,
    pub units_key: Option<UnitsCacheKey>,
    pub runs: Option<std::sync::Arc<Runs>>,
    pub spare: Runs,
    #[cfg(any(test, feature = "test-hooks"))] pub full_rebuilds: u64,
    #[cfg(any(test, feature = "test-hooks"))] pub patched_blocks: u64,
}

impl CullScratch {
    pub const UNITS_TRIM_CAP: usize = 16_384;

    pub fn clear_units_cache(&mut self) {
        self.units.clear(); self.units.shrink_to_fit();
        self.unit_blocks.clear(); self.unit_blocks.shrink_to_fit();
        self.units_key = None;
    }

    pub fn clear_and_shrink(&mut self) {
        self.clear_units_cache();
        self.runs = None;
        self.spare.clear(); self.spare.shrink_to_fit();
    }

    pub fn stash_runs(&mut self, runs: Option<std::sync::Arc<Runs>>) {
        if let Some(mut arc) = runs && std::sync::Arc::get_mut(&mut arc).is_some() { self.runs = Some(arc); }
    }

    #[cfg(not(target_arch = "wasm32"))]
    pub fn cull_into(
        &mut self, fallback: &mut Option<std::sync::Arc<Runs>>, instances: &[Instance],
        units: &[(std::ops::Range<u32>, [i32; 4])], rects: &[[i32; 4]], always: &[u32],
    ) -> (std::sync::Arc<Runs>, bool) {
        cull_into_slots(&mut self.runs, &mut self.spare, fallback, instances, units, rects, always)
    }

    fn patch_cached_units(&mut self, instances: &[Instance], size: (u32, u32), has_layers: bool) -> bool {
        let (total, w, h) = (self.unit_blocks.len(), size.0 as i32, size.1 as i32);
        let (max_dirty, mut dirty, mut last_layer_unit) = (total.max(4) / 4, 0usize, None);
        for (b, (block, slot)) in instances.chunks(UNIT_BLOCK).zip(self.unit_blocks.iter_mut()).enumerate() {
            let (start, meta) = (b * UNIT_BLOCK, *slot);
            let digest = hash_block_geom(block, meta.has_layer);
            if digest == meta.digest { continue; }
            dirty += 1;
            if meta.has_layer || dirty > max_dirty || block.iter().any(|i| matches!(i.kind(), Some(Kind::Layer | Kind::LayerEnd))) {
                return false;
            }
            if !has_layers {
                for (u, inst) in self.units[start..start + block.len()].iter_mut().zip(block) { u.1 = single_unit_bounds(inst, w, h); }
            } else {
                let u_idx = self.units.partition_point(|(r, _)| r.end <= start as u32);
                let range = self.units[u_idx].0.clone();
                if range.end - range.start > 1 {
                    debug_assert!(range.start <= start as u32 && ((start + block.len()) as u32) <= range.end);
                    if last_layer_unit != Some(u_idx) {
                        self.units[u_idx].1 = layer_scope_bounds(instances, range.start as usize, range.end as usize, w, h);
                        last_layer_unit = Some(u_idx);
                    }
                } else {
                    for (k, (u, inst)) in self.units[u_idx..u_idx + block.len()].iter_mut().zip(block).enumerate() {
                        debug_assert_eq!(u.0, (start + k) as u32..(start + k + 1) as u32);
                        u.1 = single_unit_bounds(inst, w, h);
                    }
                }
            }
            slot.digest = digest;
        }
        #[cfg(any(test, feature = "test-hooks"))] { self.patched_blocks += dirty as u64; }
        true
    }

    fn sync_units(&mut self, instances: &[Instance], size: (u32, u32)) -> Result<(), &'static str> {
        if let Some(key) = self.units_key && key.size == size && key.len == instances.len() && self.patch_cached_units(instances, size, key.has_layers) {
            return Ok(());
        }
        self.units_key = None;
        if let Err(e) = units_into(instances, size, &mut self.units) {
            self.unit_blocks.clear();
            return Err(e);
        }
        let mut has_layers = false;
        self.unit_blocks.clear();
        self.unit_blocks.extend(instances.chunks(UNIT_BLOCK).map(|block| {
            let has_layer = block.iter().any(|i| matches!(i.kind(), Some(Kind::Layer | Kind::LayerEnd)));
            has_layers |= has_layer;
            UnitBlock { digest: hash_block_geom(block, has_layer), has_layer }
        }));
        self.units_key = Some(UnitsCacheKey { size, len: instances.len(), has_layers });
        #[cfg(any(test, feature = "test-hooks"))] { self.full_rebuilds += 1; }
        Ok(())
    }

    pub fn cull_instances(
        &mut self, fallback: &mut Option<std::sync::Arc<Runs>>, instances: &[Instance], size: (u32, u32), rects: &[[i32; 4]],
    ) -> Option<(std::sync::Arc<Runs>, bool)> {
        let out = self.sync_units(instances, size).ok().map(|()| {
            cull_into_slots(&mut self.runs, &mut self.spare, fallback, instances, &self.units, rects, &[])
        });
        if self.units.capacity() > Self::UNITS_TRIM_CAP && self.units.capacity() > instances.len().saturating_mul(4) {
            self.units.shrink_to(instances.len().saturating_mul(2).max(1024));
            self.unit_blocks.shrink_to(instances.len().div_ceil(UNIT_BLOCK).saturating_mul(2).max(16));
        }
        out
    }
}

fn cull_into_slots(
    runs_slot: &mut Option<std::sync::Arc<Runs>>, spare: &mut Runs, fallback: &mut Option<std::sync::Arc<Runs>>,
    instances: &[Instance], units: &[(std::ops::Range<u32>, [i32; 4])], rects: &[[i32; 4]], always: &[u32],
) -> (std::sync::Arc<Runs>, bool) {
    let mut arc = [runs_slot, fallback]
        .into_iter()
        .find_map(|slot| { let mut a = slot.take()?; std::sync::Arc::get_mut(&mut a).is_some().then_some(a) })
        .unwrap_or_else(|| std::sync::Arc::new(Vec::new()));
    let layers = if let Some(runs) = std::sync::Arc::get_mut(&mut arc) {
        cull_runs_into(instances, units, rects, always, runs, spare)
    } else {
        let mut runs = Vec::with_capacity(rects.len());
        let layers = cull_runs_into(instances, units, rects, always, &mut runs, spare);
        arc = std::sync::Arc::new(runs);
        layers
    };
    (arc, layers)
}

/// 128-bit digest of the `Instance` fields affecting `units_into` (`rect`, `params`, `uv`, `clip`,
/// plus `fill` and `border` on actual `Kind::Layer` markers). Four independent `u64` lanes avoid
/// serial loop-carried dependencies and are folded once at block end; colour, radii, or fade edits
/// on ordinary instances (even inside a layer block) leave the digest unchanged.
fn hash_block_geom(block: &[Instance], has_layer: bool) -> [u64; 2] {
    const K: [u64; 4] = [0x9E37_79B9_7F4A_7C15, 0xBF58_476D_1CE4_E5B9, 0x94D0_49BB_1331_11EB, 0xA076_1D64_78BD_642F];
    let mix = |mut x: u64, k: u64| { x = x.wrapping_mul(k); x ^ (x >> 31) };
    let lane = |h: &mut u64, q: [f32; 4], k: u64| {
        let a = u64::from(q[0].to_bits()) | (u64::from(q[1].to_bits()) << 32);
        let b = u64::from(q[2].to_bits()) | (u64::from(q[3].to_bits()) << 32);
        *h = (*h ^ a).wrapping_mul(k).rotate_left(27).wrapping_add(b);
    };
    let len = block.len() as u64;
    let (mut h0, mut h1) = (len.wrapping_mul(K[0]) ^ 0x243F_6A88_85A3_08D3, len.wrapping_mul(K[1]) ^ 0x1319_8A2E_0370_7344);
    let (mut h2, mut h3) = (len.wrapping_mul(K[2]) ^ 0xA409_3822_299F_31D0, len.wrapping_mul(K[3]) ^ 0x082E_FA98_EC4E_6C89);
    for inst in block {
        lane(&mut h0, inst.rect, K[0]);
        lane(&mut h1, inst.params, K[1]);
        lane(&mut h2, inst.uv, K[2]);
        lane(&mut h3, inst.clip, K[3]);
        if has_layer && inst.kind() == Some(Kind::Layer) {
            lane(&mut h0, inst.fill, K[2]);
            lane(&mut h1, inst.border, K[3]);
        }
    }
    let a = mix(h0 ^ h2.rotate_left(17), K[0]) ^ mix(h1.rotate_left(29) ^ h3, K[1]);
    let b = mix(h1 ^ h3.rotate_left(23), K[2]) ^ mix(h2.rotate_left(31) ^ h0, K[3]);
    [mix(a ^ b.rotate_left(29), K[2]), mix(b ^ a.rotate_left(33), K[3])]
}

#[inline]
fn single_unit_bounds(inst: &Instance, w: i32, h: i32) -> [i32; 4] {
    match inst.kind() {
        Some(Kind::Effect | Kind::BackdropBlur) => effect_pixel_bounds(inst, w, h),
        Some(Kind::LayerEnd) => [0; 4],
        _ => inst.pixel_bounds(w, h),
    }
}

fn layer_scope_bounds(instances: &[Instance], start: usize, end: usize, w: i32, h: i32) -> [i32; 4] {
    let mut b = [0; 4];
    for inst in &instances[start..end] {
        if inst.kind() != Some(Kind::LayerEnd) { b = rect_union(b, single_unit_bounds(inst, w, h)); }
    }
    b
}

/// What a frame draws, in units: an instance, or a layer's whole scope (its own bounds and all it
/// holds), which `draw_layer_range` draws as one, each with its pixel bounds.
pub type Units = Vec<(std::ops::Range<u32>, [i32; 4])>;

pub fn rect_empty(b: &[i32; 4]) -> bool {
    b[2] <= b[0] || b[3] <= b[1]
}

pub fn rect_union(a: [i32; 4], b: [i32; 4]) -> [i32; 4] {
    if rect_empty(&a) {
        b
    } else if rect_empty(&b) {
        a
    } else {
        [a[0].min(b[0]), a[1].min(b[1]), a[2].max(b[2]), a[3].max(b[3])]
    }
}

/// Device-pixel bounds `[x0, y0, x1, y1)` for a non-uber `Kind::Effect` / `Kind::BackdropBlur`
/// record using `damage_quad_bounds()` intersected with `clip` (+1 px pad), clamped to `w × h`.
pub fn effect_pixel_bounds(i: &Instance, w: i32, h: i32) -> [i32; 4] {
    let Some((x0, y0, x1, y1)) = i.damage_quad_bounds() else { return [0; 4] };
    if x1 <= x0 || y1 <= y0 {
        return [0; 4];
    }
    let c = i.clip;
    let px0 = (x0.max(c[0]) - 1.0).floor().max(0.0).min(w as f32);
    let py0 = (y0.max(c[1]) - 1.0).floor().max(0.0).min(h as f32);
    let px1 = (x1.min(c[2]) + 1.0).ceil().max(0.0).min(w as f32);
    let py1 = (y1.min(c[3]) + 1.0).ceil().max(0.0).min(h as f32);
    if !(px1 > px0 && py1 > py0) {
        return [0; 4];
    }
    [px0 as i32, py0 as i32, px1 as i32, py1 as i32]
}

/// Pixel bounds `[x0, y0, x1, y1)` for culling units: uber instances use `pixel_bounds`, while
/// `Kind::Effect` / `Kind::BackdropBlur` (which have no uber quad and return `[0; 4]` from
/// `pixel_bounds`) use `effect_pixel_bounds`.
pub fn unit_bounds(i: &Instance, w: i32, h: i32) -> [i32; 4] {
    if matches!(i.kind(), Some(Kind::Effect | Kind::BackdropBlur)) {
        effect_pixel_bounds(i, w, h)
    } else {
        i.pixel_bounds(w, h)
    }
}

/// The rectangles a loop-only frame redraws (each slot's quad 2 px wider, merged with those it
/// comes within 8 px of, `MAX_RECTS` at most) and, for each, runs of what reaches it, a pixel
/// wider still: an instance, or a layer's whole scope (its own bounds and all it holds), which
/// `draw_layer_range` draws as one.
/// Device-pixel bounds `[x0, y0, x1, y1)` for a patched instance at `at`. For `Kind::Layer`,
/// unions the marker's bounds with every instance inside its balanced scope (clamped to the
/// layer's clip) so overflowing children inside a fading layer are covered by damage rects.
pub fn patched_bounds(instances: &[Instance], at: usize, w: i32, h: i32) -> [i32; 4] {
    let inst = &instances[at];
    let mut b = inst.pixel_bounds(w, h);
    if inst.kind() != Some(Kind::Layer) {
        return b;
    }
    let mut depth = 1u32;
    let mut n = at;
    while depth > 0 {
        n += 1;
        let Some(i) = instances.get(n) else { break };
        b = rect_union(b, unit_bounds(i, w, h));
        match i.kind() {
            Some(Kind::Layer) => depth += 1,
            Some(Kind::LayerEnd) => depth -= 1,
            _ => {}
        }
    }
    if inst.clip != super::NO_CLIP && !rect_empty(&b) {
        let c = inst.clip;
        let cx0 = c[0].floor().max(0.0).min(w as f32) as i32;
        let cy0 = c[1].floor().max(0.0).min(h as f32) as i32;
        let cx1 = c[2].ceil().max(0.0).min(w as f32) as i32;
        let cy1 = c[3].ceil().max(0.0).min(h as f32) as i32;
        b = [b[0].max(cx0), b[1].max(cy0), b[2].min(cx1), b[3].min(cy1)];
        if rect_empty(&b) {
            return [0; 4];
        }
    }
    b
}

pub fn cycle_cull(instances: &[Instance], slots: &[u32], size: (u32, u32)) -> Result<Cull, &'static str> {
    if slots.iter().any(|&s| (s as usize) >= instances.len()) {
        return Err("slot");
    }
    let (w, h) = (size.0 as i32, size.1 as i32);
    let rects = gather_bounds(slots.iter().map(|&s| patched_bounds(instances, s as usize, w, h)), size);
    if rects.is_empty() {
        return Err("nothing drawn");
    }
    let units = units(instances, size)?;
    Ok(cull_runs(instances, &units, &rects, &[]))
}

/// Whether two `[x0, y0, x1, y1)` rectangles overlap or lie within 8 px of each other.
/// Uses saturating addition so coordinates near `i32::MAX` never overflow.
#[inline]
fn rect_near(a: &[i32; 4], b: &[i32; 4]) -> bool {
    a[0] <= b[2].saturating_add(8)
        && b[0] <= a[2].saturating_add(8)
        && a[1] <= b[3].saturating_add(8)
        && b[1] <= a[3].saturating_add(8)
}

#[inline]
pub fn rect_contains(outer: &[i32; 4], inner: &[i32; 4]) -> bool {
    outer[0] <= inner[0] && outer[1] <= inner[1] && inner[2] <= outer[2] && inner[3] <= outer[3]
}

/// Inserts `r` into `rects`, transitively absorbing any existing rectangle within 8 px.
pub fn push_near_rect(rects: &mut Vec<[i32; 4]>, mut r: [i32; 4]) {
    while let Some(k) = rects.iter().position(|q| rect_near(q, &r)) {
        r = rect_union(r, rects.swap_remove(k));
    }
    rects.push(r);
}

/// Exact pixel area of `[x0, y0, x1, y1)` in `u64` (`0` for empty or inverted rectangles).
/// Uses `abs_diff` so full-range `[i32::MIN, i32::MAX]` spans never overflow `i32` or `u64`
/// (`(2^32 - 1)^2 < u64::MAX`).
#[inline]
pub fn rect_area(r: &[i32; 4]) -> u64 {
    if rect_empty(r) {
        return 0;
    }
    u64::from(r[2].abs_diff(r[0])) * u64::from(r[3].abs_diff(r[1]))
}

/// Exact merge cost `(waste, union_area)` for replacing `{a, b}` with `union(a, b)`, where
/// `waste = area(union(a, b)) - area(a) - area(b)` in signed `i128` pixels. Negative `waste`
/// prefers merging overlapping/duplicate rectangles first and never overflows even when
/// `area(a) + area(b) > u64::MAX`; ties break toward the smaller union box.
#[inline]
fn merge_cost(a: [i32; 4], b: [i32; 4], area_a: u64, area_b: u64) -> (i128, u64) {
    let union_area = rect_area(&rect_union(a, b));
    let waste = i128::from(union_area) - i128::from(area_a) - i128::from(area_b);
    (waste, union_area)
}

const PREBIN_GRID: usize = 8;
const PREBIN_CELLS: usize = PREBIN_GRID * PREBIN_GRID;

/// Pre-bins more than `PREBIN_CELLS` (64) non-empty rectangles into an `8 × 8` stack grid over
/// their overall bounding box by rectangle center, unioning each cell so the subsequent exact
/// pairwise minimum-waste merge always operates on `<= 64` boxes (`O(N)` pre-pass, zero heap
/// allocation, 100% input coverage). Uses `abs_diff` + `u128` doubled offsets so negative and
/// full-range `[i32::MIN, i32::MAX]` coordinates and degenerate zero-span axes never overflow.
fn prebin_grid(rects: &mut Vec<[i32; 4]>) {
    let Some(&first) = rects.first() else { return };
    let mut bounds = first;
    for &r in &rects[1..] {
        bounds = [
            bounds[0].min(r[0]),
            bounds[1].min(r[1]),
            bounds[2].max(r[2]),
            bounds[3].max(r[3]),
        ];
    }
    let span_x2 = u128::from(bounds[2].abs_diff(bounds[0])) * 2;
    let span_y2 = u128::from(bounds[3].abs_diff(bounds[1])) * 2;
    let bin = |lo: i32, hi: i32, min: i32, span2: u128| -> usize {
        if span2 == 0 {
            return 0;
        }
        let offset2 = u128::from(lo.abs_diff(min)) + u128::from(hi.abs_diff(min));
        ((offset2 * PREBIN_GRID as u128) / span2).min((PREBIN_GRID - 1) as u128) as usize
    };
    let mut buckets: [Option<[i32; 4]>; PREBIN_CELLS] = [None; PREBIN_CELLS];
    for &r in rects.iter() {
        let bx = bin(r[0], r[2], bounds[0], span_x2);
        let by = bin(r[1], r[3], bounds[1], span_y2);
        let slot = &mut buckets[by * PREBIN_GRID + bx];
        *slot = Some(slot.map_or(r, |b| rect_union(b, r)));
    }
    rects.clear();
    rects.extend(buckets.into_iter().flatten());
}

/// Coalesces `rects` down to at most `max` non-empty rectangles by repeatedly merging the pair
/// with the smallest wasted-area delta `area(union(a, b)) - area(a) - area(b)`. When more than
/// `64` rectangles must be reduced (`rects.len() > 64 && rects.len() > max`), `prebin_grid` first
/// bounds the pairwise loop to `<= 64` spatial buckets to prevent `O(K^3)` frame stalls. Any
/// remaining rectangle completely contained inside a newly merged union is absorbed at zero area
/// cost.
pub fn merge_min_waste(rects: &mut Vec<[i32; 4]>, max: usize) {
    rects.retain(|r| !rect_empty(r));
    if max == 0 {
        rects.clear();
        return;
    }
    if rects.len() > PREBIN_CELLS && rects.len() > max {
        prebin_grid(rects);
    }
    while rects.len() > max {
        // A pass holds at most `PREBIN_CELLS` rectangles (`prebin_grid` bounds larger inputs), so
        // each area is computed once per pass into a stack table instead of once per pair.
        let n = rects.len();
        debug_assert!(n <= PREBIN_CELLS);
        let mut areas = [0u64; PREBIN_CELLS];
        for (slot, r) in areas.iter_mut().zip(rects.iter()) {
            *slot = rect_area(r);
        }
        let mut best_a = 0usize;
        let mut best_b = 1usize;
        let mut best_cost = (i128::MAX, u64::MAX);
        for a in 0..n {
            let (ra, area_a) = (rects[a], areas[a]);
            for b in a + 1..n {
                let cost = merge_cost(ra, rects[b], area_a, areas[b]);
                if cost < best_cost {
                    best_cost = cost;
                    best_a = a;
                    best_b = b;
                }
            }
        }
        // `best_a < best_b`, so swap-removing `best_b` first leaves `best_a` valid.
        let rb = rects.swap_remove(best_b);
        let ra = rects.swap_remove(best_a);
        let merged = rect_union(ra, rb);
        rects.retain(|q| !rect_contains(&merged, q));
        rects.push(merged);
    }
}

/// The pixels `bounds` draw on, each 2 px wider (clamped to `size`), merged with those it comes
/// within 8 px of, then coalesced by minimum wasted area down to at most `MAX_RECTS` rectangles
/// `[x0, y0, x1, y1)`.
pub fn gather_bounds(bounds: impl Iterator<Item = [i32; 4]>, size: (u32, u32)) -> Vec<[i32; 4]> {
    let w = size.0.min(i32::MAX as u32) as i32;
    let h = size.1.min(i32::MAX as u32) as i32;
    if w == 0 || h == 0 {
        return Vec::new();
    }
    let mut rects: Vec<[i32; 4]> = Vec::new();
    for b in bounds {
        push_padded_bound(&mut rects, b, w, h);
    }
    merge_min_waste(&mut rects, MAX_RECTS);
    rects
}

/// Non-generic per-bound body of [`gather_bounds`], so each `bounds` iterator type only
/// instantiates the loop above: pads `b` by 2 px, clamps it to `w` × `h`, and merges it in.
fn push_padded_bound(rects: &mut Vec<[i32; 4]>, b: [i32; 4], w: i32, h: i32) {
    if rect_empty(&b) {
        return;
    }
    let padded = [
        b[0].saturating_sub(2).max(0),
        b[1].saturating_sub(2).max(0),
        b[2].saturating_add(2).min(w),
        b[3].saturating_add(2).min(h),
    ];
    if rect_empty(&padded) {
        return;
    }
    push_near_rect(rects, padded);
}

/// Populates `out` with the culling units of `instances` at target `size`, reusing `out`'s
/// capacity across partial-damage frames. Clears `out` on `Err("open layer")` while retaining its
/// allocation.
pub fn units_into(instances: &[Instance], size: (u32, u32), out: &mut Units) -> Result<(), &'static str> {
    out.clear();
    let (w, h) = (size.0 as i32, size.1 as i32);
    let mut n = 0;
    while n < instances.len() {
        let start = n;
        let inst = &instances[n];
        let kind = inst.kind();
        let mut b = match kind {
            Some(Kind::Effect | Kind::BackdropBlur) => effect_pixel_bounds(inst, w, h),
            Some(Kind::LayerEnd) => [0; 4],
            _ => inst.pixel_bounds(w, h),
        };
        if kind == Some(Kind::Layer) {
            let mut depth = 1u32;
            while depth > 0 {
                n += 1;
                let Some(i) = instances.get(n) else {
                    out.clear();
                    return Err("open layer");
                };
                match i.kind() {
                    Some(Kind::Layer) => {
                        depth += 1;
                        b = rect_union(b, i.pixel_bounds(w, h));
                    }
                    Some(Kind::LayerEnd) => depth -= 1,
                    Some(Kind::Effect | Kind::BackdropBlur) => b = rect_union(b, effect_pixel_bounds(i, w, h)),
                    _ => b = rect_union(b, i.pixel_bounds(w, h)),
                }
            }
        }
        n += 1;
        out.push((start as u32..n as u32, b));
    }
    Ok(())
}

pub fn units(instances: &[Instance], size: (u32, u32)) -> Result<Units, &'static str> {
    let mut out = Units::new();
    units_into(instances, size, &mut out)?;
    Ok(out)
}

#[inline]
pub fn rect_to_u32(r: &[i32; 4]) -> [u32; 4] {
    [r[0] as u32, r[1] as u32, (r[2] - r[0]) as u32, (r[3] - r[1]) as u32]
}

/// Converts `[x, y, width, height]` (`u32`) to half-open `[x0, y0, x1, y1)` (`i32`) without overflow.
#[inline]
pub fn u32_rect_to_i32([x, y, w, h]: [u32; 4]) -> [i32; 4] {
    [
        x.min(i32::MAX as u32) as i32,
        y.min(i32::MAX as u32) as i32,
        x.saturating_add(w).min(i32::MAX as u32) as i32,
        y.saturating_add(h).min(i32::MAX as u32) as i32,
    ]
}

const GAP_BRIDGE_MAX: u32 = 16;

const _: () = assert!(MAX_RECTS <= 64);

/// Whether non-empty bounds `b` intersect `r` expanded by 1 device pixel (`b[0] - 1 < r[2]`, etc.),
/// expressed with `<=` so extreme `i32` coordinates never overflow and each test avoids four adds.
#[inline(always)]
pub fn rect_reaches(b: &[i32; 4], r: &[i32; 4]) -> bool {
    b[0] <= r[2] && r[0] <= b[2] && b[1] <= r[3] && r[1] <= b[3]
}

#[inline(always)]
fn kind_is_gap_barrier(kind: Option<Kind>) -> bool {
    matches!(kind, Some(Kind::Layer | Kind::BackdropBlur | Kind::Effect))
}

/// Monotonic `O(1)`-amortized equivalent of
/// `always.get(always.partition_point(|&a| a < unit.start)).is_some_and(|&a| a < unit.end)`
/// for ascending `always` and non-decreasing `unit.start`.
#[inline(always)]
fn advance_always(always: &[u32], cursor: &mut usize, unit: &std::ops::Range<u32>) -> bool {
    while let Some(&a) = always.get(*cursor) {
        if a >= unit.start {
            return a < unit.end;
        }
        *cursor += 1;
    }
    false
}

/// Single-rectangle fast path for `cull_runs_into`.
fn cull_runs_single(
    instances: &[Instance],
    units: &[(std::ops::Range<u32>, [i32; 4])],
    r: [i32; 4],
    always: &[u32],
    rect_runs: &mut Vec<std::ops::Range<u32>>,
) -> bool {
    rect_runs.clear();
    let mut always_idx = 0usize;
    let mut can_bridge = false;
    let mut bridge_until = 0u32;
    let mut has_layer = false;
    for (unit, b) in units {
        let in_always = advance_always(always, &mut always_idx, unit);
        let reaches = !rect_empty(b) && rect_reaches(b, &r);
        if !reaches && !in_always {
            if can_bridge
                && (unit.start > bridge_until || kind_is_gap_barrier(instances[unit.start as usize].kind()))
            {
                can_bridge = false;
            }
            continue;
        }
        if !has_layer && instances[unit.start as usize].kind() == Some(Kind::Layer) {
            has_layer = true;
        }
        // A short gap of plain instances is drawn through: what's in it doesn't reach the
        // rectangle, and one draw costs less than two. Never bridge across a skipped layer,
        // backdrop blur, or effect slot (which would force `layers_reached` / pass splits).
        if can_bridge && unit.start <= bridge_until {
            if let Some(run) = rect_runs.last_mut() {
                run.end = unit.end;
            }
        } else {
            rect_runs.push(unit.clone());
        }
        can_bridge = true;
        bridge_until = unit.end.saturating_add(GAP_BRIDGE_MAX);
    }
    has_layer
}

/// Single-pass unit-outer culling for `2..=MAX_RECTS` rectangles: rejects units outside the raw
/// min/max union AABB in one check, avoids touching the 128-byte `Instance` slice when no open run
/// is within `GAP_BRIDGE_MAX`, decodes `Instance::kind()` at most once per unit, and tracks
/// `layers_reached` live (valid because skipped `Kind::Layer` units always set a gap barrier).
fn cull_runs_chunk(
    instances: &[Instance],
    units: &[(std::ops::Range<u32>, [i32; 4])],
    rects: &[[i32; 4]],
    always: &[u32],
    runs: &mut [Vec<std::ops::Range<u32>>],
) -> bool {
    debug_assert!(rects.len() >= 2 && rects.len() <= MAX_RECTS && rects.len() == runs.len());
    // Raw min/max preserves soundness even for empty or inverted `r` under `rect_reaches`.
    let mut union = rects[0];
    for r in &rects[1..] {
        union[0] = union[0].min(r[0]);
        union[1] = union[1].min(r[1]);
        union[2] = union[2].max(r[2]);
        union[3] = union[3].max(r[3]);
    }
    for rect_runs in runs.iter_mut() {
        rect_runs.clear();
    }
    let mut bridge_mask = 0u64;
    let mut bridge_until = [0u32; MAX_RECTS];
    let mut max_bridge_until = 0u32;
    let mut always_idx = 0usize;
    let mut has_layer = false;

    for (unit, b) in units {
        let in_always = advance_always(always, &mut always_idx, unit);
        let in_union = !rect_empty(b) && rect_reaches(b, &union);
        if !in_union && !in_always {
            if bridge_mask != 0
                && (unit.start > max_bridge_until || kind_is_gap_barrier(instances[unit.start as usize].kind()))
            {
                bridge_mask = 0;
            }
            continue;
        }
        let mut any_hit = false;
        let mut kind_cached: Option<Option<Kind>> = None;
        for (k, (r, rect_runs)) in rects.iter().zip(runs.iter_mut()).enumerate() {
            let bit = 1u64 << k;
            if in_always || rect_reaches(b, r) {
                any_hit = true;
                if (bridge_mask & bit) != 0 && unit.start <= bridge_until[k] {
                    if let Some(run) = rect_runs.last_mut() {
                        run.end = unit.end;
                    }
                } else {
                    rect_runs.push(unit.clone());
                }
                bridge_mask |= bit;
                let until = unit.end.saturating_add(GAP_BRIDGE_MAX);
                bridge_until[k] = until;
                if until > max_bridge_until {
                    max_bridge_until = until;
                }
            } else if (bridge_mask & bit) != 0 {
                if unit.start > bridge_until[k] {
                    bridge_mask &= !bit;
                } else {
                    let kind = *kind_cached.get_or_insert_with(|| instances[unit.start as usize].kind());
                    if kind_is_gap_barrier(kind) {
                        bridge_mask &= !bit;
                    }
                }
            }
        }
        if any_hit && !has_layer {
            let kind = kind_cached.unwrap_or_else(|| instances[unit.start as usize].kind());
            if kind == Some(Kind::Layer) {
                has_layer = true;
            }
        }
    }
    has_layer
}

/// Populates `runs` (one inner `Vec` per rectangle in `rects`, recycling excess inner buffers in
/// `spare`) with the unit ranges reaching each rectangle, a pixel wider still, plus any unit
/// holding one of `always` (ascending). Returns whether any emitted run contains a `Kind::Layer`.
/// `units` must hold non-overlapping ranges in ascending order (as produced by `units_into`).
pub fn cull_runs_into(
    instances: &[Instance],
    units: &[(std::ops::Range<u32>, [i32; 4])],
    rects: &[[i32; 4]],
    always: &[u32],
    runs: &mut Runs,
    spare: &mut Runs,
) -> bool {
    debug_assert!(units.windows(2).all(|w| w[0].0.end <= w[1].0.start));
    debug_assert!(units.iter().all(|(u, _)| u.start < u.end));
    debug_assert!(always.windows(2).all(|w| w[0] <= w[1]));
    while runs.len() > rects.len() && let Some(mut v) = runs.pop() {
        v.clear();
        if spare.len() < MAX_RECTS {
            spare.push(v);
        }
    }
    while runs.len() < rects.len() {
        runs.push(spare.pop().unwrap_or_default());
    }
    match rects {
        [] => false,
        [only] => cull_runs_single(instances, units, *only, always, &mut runs[0]),
        _ => {
            let mut has_layer = false;
            for (rc, runc) in rects.chunks(MAX_RECTS).zip(runs.chunks_mut(MAX_RECTS)) {
                has_layer |= if rc.len() == 1 {
                    cull_runs_single(instances, units, rc[0], always, &mut runc[0])
                } else {
                    cull_runs_chunk(instances, units, rc, always, runc)
                };
            }
            has_layer
        }
    }
}

/// For each of `rects`, runs of the units that reach it, a pixel wider still, and of any unit
/// holding one of `always` (ascending): instances whose bounds were found before they moved.
pub fn cull_runs(instances: &[Instance], units: &Units, rects: &[[i32; 4]], always: &[u32]) -> Cull {
    let mut runs = Vec::with_capacity(rects.len());
    let mut spare = Vec::new();
    let layers = cull_runs_into(instances, units, rects, always, &mut runs, &mut spare);
    (rects.iter().map(rect_to_u32).collect(), std::sync::Arc::new(runs), layers)
}

/// Whether `effects` contains at least one `El::effect_backdrop(true)` slot (`Kind::Effect` with
/// `params[0] != 0.0`) and every such slot's bounds are either empty or completely contained within
/// at least one `present` rect. Disjoint slots are rejected because `EffectSite::backdrop` exposes
/// a viewport-sized copy that shaders (such as frosted glass blur) may sample outside the slot's
/// own bleed bounds.
#[cfg(not(target_arch = "wasm32"))]
pub fn backdrop_effects_fit_present(effects: &[(u32, Instance)], present: &[[i32; 4]], size: (u32, u32)) -> bool {
    if present.is_empty() || size.0 == 0 || size.1 == 0 {
        return false;
    }
    let (w, h) = (size.0 as i32, size.1 as i32);
    let mut has_backdrop_effect = false;
    for (_, inst) in effects {
        if inst.kind() != Some(Kind::Effect) || inst.params[0] == 0.0 {
            continue;
        }
        has_backdrop_effect = true;
        let b = effect_pixel_bounds(inst, w, h);
        if rect_empty(&b) {
            continue;
        }
        let contained = present.iter().any(|r| r[0] <= b[0] && r[1] <= b[1] && b[2] <= r[2] && b[3] <= r[3]);
        if !contained {
            return false;
        }
    }
    has_backdrop_effect
}

/// Whether the previous presented frame's pixels are a clean baseline for dirty-rect present on
/// whole-drawn `El::effect_backdrop(true)` fallbacks, paired with whether the current frame took
/// a matching hooked draw (`draw_with` / `draw_with_backdrop`).
#[cfg(not(target_arch = "wasm32"))]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum PresentBaseline {
    /// Previous frame was not a clean Rune-only baseline; this frame must present whole.
    #[default]
    Stale,
    /// Previous frame was stale, and this frame took a matching hooked draw (may promote to `Clean`).
    StaleHooked,
    /// Previous frame was a clean baseline; this frame has not yet taken a matching hooked draw.
    Clean,
    /// Previous frame was a clean baseline and this frame took a matching hooked draw.
    CleanHooked,
}

#[cfg(not(target_arch = "wasm32"))]
impl PresentBaseline {
    pub fn begin_frame(&mut self) {
        *self = match *self {
            Self::Stale | Self::StaleHooked => Self::Stale,
            Self::Clean | Self::CleanHooked => Self::Clean,
        };
    }

    pub fn mark_hooked(&mut self) {
        *self = match *self {
            Self::Stale | Self::StaleHooked => Self::StaleHooked,
            Self::Clean | Self::CleanHooked => Self::CleanHooked,
        };
    }

    pub fn can_present_partial(self) -> bool {
        self == Self::CleanHooked
    }

    pub fn finish_frame(&mut self, drawn_ok: bool, clean_effect: bool) {
        let hooked = matches!(*self, Self::StaleHooked | Self::CleanHooked);
        *self = if drawn_ok || (hooked && clean_effect) { Self::Clean } else { Self::Stale };
    }
}
