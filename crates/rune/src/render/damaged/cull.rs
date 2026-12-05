//! Instance and layer culling and bounds helpers for retained partial-damage frames.

use super::{Instance, Kind, MAX_RECTS};

/// Per-rectangle instance draw runs for a partial frame.
pub(super) type Runs = Vec<Vec<std::ops::Range<u32>>>;

/// A partial frame's rectangles, the runs drawn in each, and whether a layer is among them.
pub(super) type Cull = (Vec<[u32; 4]>, std::sync::Arc<Runs>, bool);

/// Reusable per-renderer culling scratch shared across `arm_damage_culled` and `arm_loop`.
#[derive(Default)]
pub(super) struct CullScratch {
    pub(super) units: Units,
    pub(super) runs: Option<std::sync::Arc<Runs>>,
    pub(super) spare: Runs,
}

impl CullScratch {
    const UNITS_TRIM_CAP: usize = 16_384;

    pub(super) fn clear_and_shrink(&mut self) {
        self.units.clear();
        self.units.shrink_to_fit();
        self.runs = None;
        self.spare.clear();
        self.spare.shrink_to_fit();
    }

    pub(super) fn stash_runs(&mut self, runs: Option<std::sync::Arc<Runs>>) {
        if let Some(mut arc) = runs && std::sync::Arc::get_mut(&mut arc).is_some() {
            self.runs = Some(arc);
        }
    }

    pub(super) fn cull_into(
        &mut self,
        fallback: &mut Option<std::sync::Arc<Runs>>,
        instances: &[Instance],
        units: &[(std::ops::Range<u32>, [i32; 4])],
        rects: &[[i32; 4]],
        always: &[u32],
    ) -> (std::sync::Arc<Runs>, bool) {
        let mut arc = [&mut self.runs, fallback]
            .into_iter()
            .find_map(|slot| {
                let mut a = slot.take()?;
                std::sync::Arc::get_mut(&mut a).is_some().then_some(a)
            })
            .unwrap_or_else(|| std::sync::Arc::new(Vec::new()));
        let layers = if let Some(runs) = std::sync::Arc::get_mut(&mut arc) {
            cull_runs_into(instances, units, rects, always, runs, &mut self.spare)
        } else {
            let mut runs = Vec::with_capacity(rects.len());
            let layers = cull_runs_into(instances, units, rects, always, &mut runs, &mut self.spare);
            arc = std::sync::Arc::new(runs);
            layers
        };
        (arc, layers)
    }

    pub(super) fn cull_instances(
        &mut self,
        fallback: &mut Option<std::sync::Arc<Runs>>,
        instances: &[Instance],
        size: (u32, u32),
        rects: &[[i32; 4]],
    ) -> Option<(std::sync::Arc<Runs>, bool)> {
        let mut u = std::mem::take(&mut self.units);
        let out = units_into(instances, size, &mut u)
            .ok()
            .map(|()| self.cull_into(fallback, instances, &u, rects, &[]));
        u.clear();
        if u.capacity() > Self::UNITS_TRIM_CAP && u.capacity() > instances.len().saturating_mul(4) {
            u.shrink_to(instances.len().saturating_mul(2).max(1024));
        }
        self.units = u;
        out
    }
}

/// What a frame draws, in units: an instance, or a layer's whole scope (its own bounds and all it
/// holds), which `draw_layer_range` draws as one, each with its pixel bounds.
pub(super) type Units = Vec<(std::ops::Range<u32>, [i32; 4])>;

pub(super) fn rect_empty(b: &[i32; 4]) -> bool {
    b[2] <= b[0] || b[3] <= b[1]
}

pub(super) fn rect_union(a: [i32; 4], b: [i32; 4]) -> [i32; 4] {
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
pub(super) fn effect_pixel_bounds(i: &Instance, w: i32, h: i32) -> [i32; 4] {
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
pub(super) fn unit_bounds(i: &Instance, w: i32, h: i32) -> [i32; 4] {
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
pub(super) fn patched_bounds(instances: &[Instance], at: usize, w: i32, h: i32) -> [i32; 4] {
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

pub(super) fn cycle_cull(instances: &[Instance], slots: &[u32], size: (u32, u32)) -> Result<Cull, &'static str> {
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

/// The pixels `bounds` draw on, each 2 px wider, merged with those it comes within 8 px of,
/// `MAX_RECTS` at most (x0, y0, x1, y1).
pub(super) fn gather_bounds(bounds: impl Iterator<Item = [i32; 4]>, size: (u32, u32)) -> Vec<[i32; 4]> {
    let (w, h) = (size.0 as i32, size.1 as i32);
    let near = |a: &[i32; 4], b: &[i32; 4]| a[0] <= b[2] + 8 && b[0] <= a[2] + 8 && a[1] <= b[3] + 8 && b[1] <= a[3] + 8;
    let mut rects: Vec<[i32; 4]> = Vec::new();
    for b in bounds {
        if rect_empty(&b) {
            continue;
        }
        let mut b = [(b[0] - 2).max(0), (b[1] - 2).max(0), (b[2] + 2).min(w), (b[3] + 2).min(h)];
        while let Some(k) = rects.iter().position(|r| near(r, &b)) {
            b = rect_union(b, rects.swap_remove(k));
        }
        rects.push(b);
    }
    while rects.len() > MAX_RECTS {
        let (Some(a), Some(b)) = (rects.pop(), rects.pop()) else { break };
        rects.push(rect_union(a, b));
    }
    rects
}

/// Populates `out` with the culling units of `instances` at target `size`, reusing `out`'s
/// capacity across partial-damage frames. Clears `out` on `Err("open layer")` while retaining its
/// allocation.
pub(super) fn units_into(instances: &[Instance], size: (u32, u32), out: &mut Units) -> Result<(), &'static str> {
    out.clear();
    let (w, h) = (size.0 as i32, size.1 as i32);
    let bounds = |i: &Instance| unit_bounds(i, w, h);
    let mut n = 0;
    while n < instances.len() {
        let start = n;
        let mut b = bounds(&instances[n]);
        if instances[n].kind() == Some(Kind::Layer) {
            let mut depth = 1;
            while depth > 0 {
                n += 1;
                let Some(i) = instances.get(n) else {
                    out.clear();
                    return Err("open layer");
                };
                b = rect_union(b, bounds(i));
                match i.kind() {
                    Some(Kind::Layer) => depth += 1,
                    Some(Kind::LayerEnd) => depth -= 1,
                    _ => {}
                }
            }
        }
        n += 1;
        out.push((start as u32..n as u32, b));
    }
    Ok(())
}

pub(super) fn units(instances: &[Instance], size: (u32, u32)) -> Result<Units, &'static str> {
    let mut out = Units::new();
    units_into(instances, size, &mut out)?;
    Ok(out)
}

#[inline]
pub(super) fn rect_to_u32(r: &[i32; 4]) -> [u32; 4] {
    [r[0] as u32, r[1] as u32, (r[2] - r[0]) as u32, (r[3] - r[1]) as u32]
}

/// Populates `runs` (one inner `Vec` per rectangle in `rects`, recycling excess inner buffers in
/// `spare`) with the unit ranges reaching each rectangle, a pixel wider still, plus any unit
/// holding one of `always` (ascending). Returns whether any emitted run contains a `Kind::Layer`.
pub(super) fn cull_runs_into(
    instances: &[Instance],
    units: &[(std::ops::Range<u32>, [i32; 4])],
    rects: &[[i32; 4]],
    always: &[u32],
    runs: &mut Runs,
    spare: &mut Runs,
) -> bool {
    let holds = |u: &std::ops::Range<u32>| always.get(always.partition_point(|&a| a < u.start)).is_some_and(|&a| a < u.end);
    while runs.len() > rects.len() && let Some(mut v) = runs.pop() {
        v.clear();
        if spare.len() < MAX_RECTS {
            spare.push(v);
        }
    }
    while runs.len() < rects.len() {
        runs.push(spare.pop().unwrap_or_default());
    }
    for (r, rect_runs) in rects.iter().zip(runs.iter_mut()) {
        rect_runs.clear();
        for (unit, b) in units {
            let reaches = !rect_empty(b) && b[0] - 1 < r[2] && r[0] < b[2] + 1 && b[1] - 1 < r[3] && r[1] < b[3] + 1;
            if !reaches && !holds(unit) {
                continue;
            }
            // A short gap is drawn through: what's in it doesn't reach the rectangle, and one
            // draw costs less than two.
            match rect_runs.last_mut() {
                Some(run) if unit.start - run.end <= 16 => run.end = unit.end,
                _ => rect_runs.push(unit.clone()),
            }
        }
    }
    units
        .iter()
        .any(|(u, _)| instances[u.start as usize].kind() == Some(Kind::Layer) && runs.iter().flatten().any(|r| r.start <= u.start && u.end <= r.end))
}

/// For each of `rects`, runs of the units that reach it, a pixel wider still, and of any unit
/// holding one of `always` (ascending): instances whose bounds were found before they moved.
pub(super) fn cull_runs(instances: &[Instance], units: &Units, rects: &[[i32; 4]], always: &[u32]) -> Cull {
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
pub(super) fn backdrop_effects_fit_present(effects: &[(u32, Instance)], present: &[[i32; 4]], size: (u32, u32)) -> bool {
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
pub(super) enum PresentBaseline {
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
    pub(super) fn begin_frame(&mut self) {
        *self = match *self {
            Self::Stale | Self::StaleHooked => Self::Stale,
            Self::Clean | Self::CleanHooked => Self::Clean,
        };
    }

    pub(super) fn mark_hooked(&mut self) {
        *self = match *self {
            Self::Stale | Self::StaleHooked => Self::StaleHooked,
            Self::Clean | Self::CleanHooked => Self::CleanHooked,
        };
    }

    pub(super) fn can_present_partial(self) -> bool {
        self == Self::CleanHooked
    }

    pub(super) fn finish_frame(&mut self, drawn_ok: bool, clean_effect: bool) {
        let hooked = matches!(*self, Self::StaleHooked | Self::CleanHooked);
        *self = if drawn_ok || (hooked && clean_effect) { Self::Clean } else { Self::Stale };
    }
}

#[cfg(test)]
#[path = "cull_tests.rs"]
mod tests;
