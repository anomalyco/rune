//! Paints a [`VectorShape`] into a [`VectorSink`]: samples its geometry once, then emits its fill
//! and stroke in paint order.

use std::cell::{Cell, RefCell};

use rune_core::rest_hooks::{register_thread_rest_hook, register_thread_trim_hook};
use rune_shape::{Area, Path, Subpath};

use crate::morph::{
    MAX_POOLED_POINTS, MAX_POOLED_SUBPATHS, TrimScratch, clear_and_cap_vec, ellipse_path_into,
    recycle_path, rounded_rect_path_into, take_points, trim_path_into,
};
use crate::sink::VectorSink;
use crate::style::VectorStroke;
use crate::transform::Affine2;

use super::{VectorGeometry, VectorShape, clamp_alpha};

const ALPHA_EPS: f32 = 1e-4;

/// A shape's geometry sampled at one time.
enum Sampled<'a> {
    Path(&'a Path),
    Area(&'a Area),
    /// `[x, y, width, height]` and corner radii `[tl, tr, br, bl]`.
    Rect([f32; 4], [f32; 4]),
}

/// Per-thread pooled scratch paths and trim buffers reused across [`VectorShape::evaluate`] calls,
/// bounded in steady state and dropped to `0 B` retained capacity when trim or rest hooks fire.
#[derive(Default)]
struct EvalPathScratch {
    geom: Path,
    stroke_base: Path,
    trimmed: Path,
    lengths: Vec<f32>,
    ring: Vec<[f32; 2]>,
    spare_points: Vec<Vec<[f32; 2]>>,
}

/// Disjoint mutable borrow of the stroke-side buffers in [`EvalPathScratch`], keeping `geom` free
/// to stay immutably borrowed by [`Sampled::Path`].
struct StrokeScratch<'a> {
    base: &'a mut Path,
    trimmed: &'a mut Path,
    lengths: &'a mut Vec<f32>,
    ring: &'a mut Vec<[f32; 2]>,
    spare: &'a mut Vec<Vec<[f32; 2]>>,
}

rune_core::tls::thread_local! {
    static EVAL_SCRATCH: RefCell<Option<EvalPathScratch>> = const { RefCell::new(None) };
    static EVAL_REST_EPOCH: Cell<u64> = const { Cell::new(0) };
    static EVAL_HOOKS_REGISTERED: Cell<bool> = const { Cell::new(false) };
}

fn release_eval_scratch() {
    EVAL_REST_EPOCH
        .try_with(|epoch| epoch.set(epoch.get().wrapping_add(1)))
        .ok();
    let evicted = EVAL_SCRATCH
        .try_with(|cell| cell.try_borrow_mut().ok().and_then(|mut slot| slot.take()))
        .ok()
        .flatten();
    drop(evicted);
}

#[cold]
#[inline(never)]
fn register_hooks() {
    register_thread_trim_hook(release_eval_scratch);
    register_thread_rest_hook(release_eval_scratch);
}

fn clear_and_cap_scratch(scratch: &mut EvalPathScratch) {
    scratch.spare_points.retain_mut(|pts| {
        let cap = pts.capacity();
        if cap == 0 || cap > MAX_POOLED_POINTS {
            return false;
        }
        pts.clear();
        true
    });
    scratch.spare_points.truncate(MAX_POOLED_SUBPATHS);
    recycle_path(&mut scratch.geom, &mut scratch.spare_points);
    recycle_path(&mut scratch.stroke_base, &mut scratch.spare_points);
    recycle_path(&mut scratch.trimmed, &mut scratch.spare_points);
    clear_and_cap_vec(&mut scratch.geom.subpaths, MAX_POOLED_SUBPATHS);
    clear_and_cap_vec(&mut scratch.stroke_base.subpaths, MAX_POOLED_SUBPATHS);
    clear_and_cap_vec(&mut scratch.trimmed.subpaths, MAX_POOLED_SUBPATHS);
    if scratch.spare_points.capacity() > MAX_POOLED_SUBPATHS {
        scratch.spare_points.shrink_to(MAX_POOLED_SUBPATHS);
    }
    clear_and_cap_vec(&mut scratch.lengths, MAX_POOLED_SUBPATHS);
    clear_and_cap_vec(&mut scratch.ring, MAX_POOLED_POINTS);
}

struct EvalPathScratchGuard {
    scratch: EvalPathScratch,
    rest_epoch: u64,
}

impl Drop for EvalPathScratchGuard {
    fn drop(&mut self) {
        let stale_epoch = self.rest_epoch.wrapping_add(1);
        if EVAL_REST_EPOCH.try_with(Cell::get).unwrap_or(stale_epoch) != self.rest_epoch {
            return;
        }
        let mut scratch = std::mem::take(&mut self.scratch);
        clear_and_cap_scratch(&mut scratch);
        let mut incoming = Some(scratch);
        EVAL_SCRATCH
            .try_with(|cell| {
                if let Ok(mut slot) = cell.try_borrow_mut() {
                    if slot.is_none()
                        && EVAL_REST_EPOCH.try_with(Cell::get).unwrap_or(stale_epoch)
                            == self.rest_epoch
                    {
                        *slot = incoming.take();
                    }
                }
            })
            .ok();
        drop(incoming);
    }
}

fn with_eval_scratch<R>(f: impl FnOnce(&mut EvalPathScratch) -> R) -> R {
    if !EVAL_HOOKS_REGISTERED
        .try_with(|flag| flag.replace(true))
        .unwrap_or(true)
    {
        register_hooks();
    }
    let rest_epoch = EVAL_REST_EPOCH.try_with(Cell::get).unwrap_or(0);
    let scratch = EVAL_SCRATCH
        .try_with(|cell| cell.try_borrow_mut().ok().and_then(|mut slot| slot.take()))
        .ok()
        .flatten()
        .unwrap_or_default();
    let mut guard = EvalPathScratchGuard { scratch, rest_epoch };
    let out = f(&mut guard.scratch);
    drop(guard);
    out
}

fn copy_contours_into(
    contours: &[Vec<[f32; 2]>],
    spare: &mut Vec<Vec<[f32; 2]>>,
    out: &mut Path,
) {
    recycle_path(out, spare);
    out.subpaths.reserve(contours.len());
    for contour in contours {
        let mut points = take_points(spare, contour.len());
        points.extend_from_slice(contour);
        out.subpaths.push(Subpath {
            points,
            closed: true,
        });
    }
}

fn trim_path_mode_into(
    path: &Path,
    ts: f32,
    te: f32,
    to: f32,
    simultaneous: bool,
    scratch: &mut TrimScratch<'_>,
    out: &mut Path,
) {
    if !simultaneous || path.subpaths.len() <= 1 {
        trim_path_into(path, ts, te, to, scratch, out);
        return;
    }
    recycle_path(out, scratch.spare);
    let mut single = Path::new();
    let mut piece = Path::new();
    for sub in &path.subpaths {
        single.subpaths.clear();
        single.subpaths.push(sub.clone());
        trim_path_into(&single, ts, te, to, scratch, &mut piece);
        out.subpaths.append(&mut piece.subpaths);
    }
}

fn sample_rect_path_into(
    rect: [f32; 4],
    radii: [f32; 4],
    world_scale: f32,
    top_right: bool,
    reverse: bool,
    spare: &mut Vec<Vec<[f32; 2]>>,
    out: &mut Path,
) {
    if world_scale > 1.05 && radii.iter().any(|&r| r.is_finite() && r > 0.0) {
        recycle_path(out, spare);
        let mut pts = crate::scene::ext::rounded_rect_points_scaled(rect, radii, world_scale);
        if top_right {
            crate::scene::ext::orient_lottie_rect_points(&mut pts, rect, radii[1], reverse);
        }
        if pts.len() >= 3 {
            out.subpaths.push(Subpath { points: pts, closed: true });
        }
        return;
    }
    rounded_rect_path_into(rect, radii, spare, out);
    if top_right && let Some(sub) = out.subpaths.first_mut() {
        crate::scene::ext::orient_lottie_rect_points(&mut sub.points, rect, radii[1], reverse);
    }
}

impl VectorShape {
    pub(in super::super) fn evaluate(
        &self,
        t: f64,
        parent_xform: Affine2,
        parent_opacity: f32,
        sink: &mut impl VectorSink,
    ) {
        let ext = self.ext.as_deref();
        let has_image = ext.is_some_and(|e| e.image.is_some());
        if !self.visible || (self.fill.is_none() && self.stroke.is_none() && !has_image) {
            return;
        }
        let node_opacity = parent_opacity * clamp_alpha(self.opacity.sample(t));
        if node_opacity <= ALPHA_EPS {
            return;
        }
        let world = parent_xform.concat(self.transform.sample(t).to_affine());
        if !world.is_finite() {
            return;
        }
        if let Some(img) = ext.and_then(|e| e.image.as_ref()) {
            sink.draw_image(&img.bytes, img.size, world, node_opacity);
            return;
        }
        let needs_ext_fill = ext.is_some_and(|e| e.fill_trim.is_some() || e.polystar.is_some());
        if self.stroke.is_none() && !needs_ext_fill {
            match &self.geometry {
                VectorGeometry::Path(path) => {
                    self.emit_fill(t, world, node_opacity, &Sampled::Path(path), sink);
                    return;
                }
                VectorGeometry::Area(area) => {
                    self.emit_fill(t, world, node_opacity, &Sampled::Area(area), sink);
                    return;
                }
                VectorGeometry::Rect {
                    origin,
                    size,
                    radii,
                } => {
                    let ([x, y], [w, h]) = (origin.sample(t), size.sample(t));
                    let geometry = Sampled::Rect([x, y, w, h], radii.sample(t));
                    self.emit_fill(t, world, node_opacity, &geometry, sink);
                    return;
                }
                VectorGeometry::Morph(_) | VectorGeometry::Ellipse { .. } => {}
            }
        }

        let world_scale = world.max_scale();
        with_eval_scratch(|scratch| {
            let geometry = if let Some(ps) = ext.and_then(|e| e.polystar.as_deref()) {
                scratch.geom = ps.sample_path(t, world_scale);
                Sampled::Path(&scratch.geom)
            } else { match &self.geometry {
                VectorGeometry::Path(path) => Sampled::Path(path),
                VectorGeometry::Area(area) => Sampled::Area(area),
                VectorGeometry::Morph(m) => {
                    m.sample_into(t, &mut scratch.spare_points, &mut scratch.geom);
                    Sampled::Path(&scratch.geom)
                }
                VectorGeometry::Rect {
                    origin,
                    size,
                    radii,
                } => {
                    let ([x, y], [w, h]) = (origin.sample(t), size.sample(t));
                    Sampled::Rect([x, y, w, h], radii.sample(t))
                }
                VectorGeometry::Ellipse { center, radius } => {
                    let (c, r) = (center.sample(t), radius.sample(t));
                    if world_scale > 1.05 {
                        scratch.geom = crate::scene::ext::ellipse_path_scaled(c, r, world_scale);
                    } else {
                        ellipse_path_into(c, r, &mut scratch.spare_points, &mut scratch.geom);
                    }
                    Sampled::Path(&scratch.geom)
                }
            } };
            let mut stroke_scratch = StrokeScratch {
                base: &mut scratch.stroke_base,
                trimmed: &mut scratch.trimmed,
                lengths: &mut scratch.lengths,
                ring: &mut scratch.ring,
                spare: &mut scratch.spare_points,
            };
            if self.stroke_first {
                self.emit_stroke(t, world, node_opacity, &geometry, &mut stroke_scratch, sink);
            }
            if let Some(ft) = ext.and_then(|e| e.fill_trim.as_ref()) {
                let (ts, te, to) = (ft.start.sample(t), ft.end.sample(t), ft.offset.sample(t));
                if VectorStroke::is_full_trim(ts, te) {
                    self.emit_fill(t, world, node_opacity, &geometry, sink);
                } else {
                    let base: &Path = match &geometry {
                        Sampled::Path(p) => p,
                        Sampled::Area(a) => {
                            copy_contours_into(a.contours(), stroke_scratch.spare, stroke_scratch.base);
                            stroke_scratch.base
                        }
                        Sampled::Rect(rect, radii) => {
                            let (tr, rev) = ext.map_or((false, false), |e| (e.rect_top_right, e.rect_reverse));
                            sample_rect_path_into(*rect, *radii, world_scale, tr, rev, stroke_scratch.spare, stroke_scratch.base);
                            stroke_scratch.base
                        }
                    };
                    let mut trim = TrimScratch { lengths: stroke_scratch.lengths, ring: stroke_scratch.ring, spare: stroke_scratch.spare };
                    trim_path_mode_into(base, ts, te, to, ft.simultaneous, &mut trim, stroke_scratch.trimmed);
                    if !stroke_scratch.trimmed.subpaths.is_empty() {
                        self.emit_fill(t, world, node_opacity, &Sampled::Path(stroke_scratch.trimmed), sink);
                    }
                }
            } else {
                self.emit_fill(t, world, node_opacity, &geometry, sink);
            }
            if !self.stroke_first {
                self.emit_stroke(t, world, node_opacity, &geometry, &mut stroke_scratch, sink);
            }
        });
    }

    fn emit_fill(
        &self,
        t: f64,
        world: Affine2,
        node_opacity: f32,
        geometry: &Sampled<'_>,
        sink: &mut impl VectorSink,
    ) {
        let Some(fill) = &self.fill else { return };
        let opacity = node_opacity * clamp_alpha(fill.opacity.sample(t));
        if opacity <= ALPHA_EPS {
            return;
        }
        let (aa, paint) = (fill.anti_alias, fill.paint.sample(t));
        match geometry {
            Sampled::Path(path) => sink.fill_path(path, fill.rule, aa, paint, world, opacity),
            Sampled::Area(area) => sink.fill_area(area, aa, paint, world, opacity),
            Sampled::Rect(rect, radii) => sink.fill_rect(*rect, *radii, aa, paint, world, opacity),
        }
    }

    fn emit_stroke(
        &self,
        t: f64,
        world: Affine2,
        node_opacity: f32,
        geometry: &Sampled<'_>,
        scratch: &mut StrokeScratch<'_>,
        sink: &mut impl VectorSink,
    ) {
        let Some(stroke) = &self.stroke else { return };
        let opacity = node_opacity * clamp_alpha(stroke.opacity.sample(t));
        if opacity <= ALPHA_EPS {
            return;
        }
        let width = stroke.width.sample(t);
        if !width.is_finite() || width <= 0.0 {
            return;
        }
        let color = stroke.color.sample(t);
        let ts = stroke.trim_start.sample(t);
        let te = stroke.trim_end.sample(t);
        let to = stroke.trim_offset.sample(t);
        let full = VectorStroke::is_full_trim(ts, te);

        let base_path: &Path = match geometry {
            Sampled::Path(path) => path,
            Sampled::Area(area) => {
                copy_contours_into(area.contours(), scratch.spare, scratch.base);
                scratch.base
            }
            Sampled::Rect(rect, radii) => {
                let (tr, rev) = self.ext.as_deref().map_or((false, false), |e| (e.rect_top_right, e.rect_reverse));
                sample_rect_path_into(*rect, *radii, world.max_scale(), tr, rev, scratch.spare, scratch.base);
                scratch.base
            }
        };

        let ext = self.ext.as_deref();
        let path: &Path = if full {
            base_path
        } else {
            let mut trim = TrimScratch {
                lengths: scratch.lengths,
                ring: scratch.ring,
                spare: scratch.spare,
            };
            let sim = ext.is_some_and(|e| e.stroke_trim_simultaneous);
            trim_path_mode_into(base_path, ts, te, to, sim, &mut trim, scratch.trimmed);
            if scratch.trimmed.subpaths.is_empty() {
                return;
            }
            scratch.trimmed
        };
        let scale = stroke.scale_width;
        let has_anim_dash = ext.is_some_and(|e| !e.dash_tracks.is_empty());
        let overlap_free = ext.is_some_and(|e| e.stroke_overlap_free)
            && path.subpaths.iter().any(|s| s.closed || s.points.len() > 2);
        let grad = ext.and_then(|e| e.stroke_gradient.as_ref());
        if grad.is_some() || has_anim_dash || overlap_free || stroke.is_styled() {
            let mut style = stroke.resolved_style(t);
            if overlap_free {
                style = style.with_overlap_free(true);
            }
            if let Some(e) = ext && !e.dash_tracks.is_empty() {
                let dashes: Vec<f32> = e.dash_tracks.iter().map(|d| d.sample(t).max(0.0)).collect();
                style = style.with_dash_array(dashes).with_dash_offset(stroke.dash_offset.sample(t));
            }
            if style.join() == rune_shape::LineJoin::Miter
                && scale
                && let Some(ct) = ext.and_then(|e| e.corner_tangents.as_deref())
            {
                let corners = ct.sample_at(t);
                if crate::scene::ext::needs_exact_miter(path, &corners, style.miter_limit()) {
                    let mut expanded = Path::new();
                    for sub in &path.subpaths {
                        if sub.points.len() < 2 { continue; }
                        for ring in rune_shape::expand_stroke_contours_with_tangents(&sub.points, sub.closed, width, &style, &corners) {
                            if ring.len() >= 3 {
                                expanded.subpaths.push(Subpath { points: ring, closed: true });
                            }
                        }
                    }
                    if !expanded.subpaths.is_empty() {
                        let paint = match grad {
                            Some(g) => crate::sink::ResolvedPaint::Gradient(g.sample(t)),
                            None => crate::sink::ResolvedPaint::Solid(color),
                        };
                        sink.fill_path(&expanded, rune_shape::FillRule::NonZero, true, paint, world, opacity);
                    }
                    return;
                }
            }
            if let Some(g) = grad {
                let sampled_g = g.sample(t);
                sink.stroke_path_gradient(path, width, &style, &sampled_g, scale, world, opacity);
            } else {
                sink.stroke_path_styled(path, width, &style, color, scale, world, opacity);
            }
        } else {
            sink.stroke_path(path, width, stroke.cap, color, scale, world, opacity);
        }
    }

    #[cfg(test)]
    pub(crate) fn eval_scratch_stats() -> Option<crate::morph::EvalScratchStats> {
        EVAL_SCRATCH
            .try_with(|cell| {
                let slot = cell.borrow();
                let p = slot.as_ref()?;
                Some(crate::morph::EvalScratchStats {
                    geom_len: p.geom.subpaths.len(),
                    geom_cap: p.geom.subpaths.capacity(),
                    stroke_base_len: p.stroke_base.subpaths.len(),
                    stroke_base_cap: p.stroke_base.subpaths.capacity(),
                    trimmed_len: p.trimmed.subpaths.len(),
                    trimmed_cap: p.trimmed.subpaths.capacity(),
                    lengths_len: p.lengths.len(),
                    lengths_cap: p.lengths.capacity(),
                    ring_len: p.ring.len(),
                    ring_cap: p.ring.capacity(),
                    spare_len: p.spare_points.len(),
                    spare_cap: p.spare_points.capacity(),
                    spare_min_cap: p.spare_points.iter().map(Vec::capacity).min().unwrap_or(0),
                    spare_max_cap: p.spare_points.iter().map(Vec::capacity).max().unwrap_or(0),
                    spare_total_len: p.spare_points.iter().map(Vec::len).sum(),
                })
            })
            .ok()
            .flatten()
    }

    #[cfg(test)]
    pub(crate) fn eval_scratch_rest_epoch() -> u64 {
        EVAL_REST_EPOCH.try_with(Cell::get).unwrap_or(0)
    }
}
