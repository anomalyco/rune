//! Painting tiles: each thread takes the next tile, and draws its instances in painter order
//! straight into the 8-bit target, blending each as the GPU's
//! premultiplied source-over does on a `Bgra8Unorm` target: the destination read as stored, the
//! result rounded back to 8 bits after every instance. A layer drawn to its own target draws into
//! a scratch tile holding what an `Rgba16Float` texel holds, composited at its end.

mod cutout;
mod exec;
mod fp16;
mod glyph;
mod image;
mod layers;
mod scratch;
mod segments;
mod shadow_spans;
mod shapes;
mod surface;
mod turn;

use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};

use glyph::Pow;
use scratch::Scratch;
use segments::{Occluder, Segment, centres, row_segments};
use surface::Surface;

pub(super) use exec::{Exec, Spawn};
#[cfg(test)]
pub(super) use fp16::{f16, f32_to_f16_bits_rtz};
pub(super) use fp16::{F16_MAX, f16_bits_to_f32x4, f16x4, f32x4_to_f16_bits};
pub(super) use glyph::LCD_MEAN_ENTRIES;
#[cfg(test)]
pub(super) use glyph::lcd_mean_exact;
pub(super) use scratch::ScratchPool;
#[cfg(test)]
pub(super) use scratch::ScratchPoolStats;
pub(super) use shadow_spans::{safe_solid_radii, ulp_pad};

use super::backdrop;
use super::bin::{Barrier, Bins, Solid, TILE_H, TILE_W, interior};
use super::blend::{self, q};
use super::cache::LayerCache;
use super::effect::{self, CpuEffectHook, CpuEffectLayer, CpuEffectScratch};
use super::shade::{self, Clip};
use super::{Report, Scene, Target};
use rune_paint::{Instance, Kind, shader_consts};

const TILE_PX: usize = (TILE_W * TILE_H) as usize;

/// Optional persistent state and CPU effect hook shared with [`run_with_cache`] across frames.
pub(super) struct RunScratch<'a, 'h> {
    pub cached: Option<&'a LayerCache>,
    pub blur: Option<&'a mut backdrop::BlurScratch>,
    pub effect_scratch: Option<&'a mut CpuEffectScratch>,
    pub effect_hook: Option<&'a mut CpuEffectHook<'h>>,
}

impl Default for RunScratch<'_, '_> {
    fn default() -> Self {
        Self {
            cached: None,
            blur: None,
            effect_scratch: None,
            effect_hook: None,
        }
    }
}

/// Paints tiles on exec's threads; backdrop blurs, taken between phases, go on wide's.
pub(super) fn run(scene: &Scene<'_>, bins: &Bins, target: &mut Target<'_>, tiles: &[u32], exec: &dyn Exec, wide: &dyn Exec) -> Report {
    run_with_cache(scene, bins, target, tiles, exec, wide, RunScratch::default())
}

/// Paints tiles on `exec`'s threads, compositing any resident `El::cache()` bitmaps, executing
/// `Kind::Effect` hooks at their painter-order barriers, and reusing persistent scratch when
/// provided in `ctx`.
pub(super) fn run_with_cache(
    scene: &Scene<'_>,
    bins: &Bins,
    target: &mut Target<'_>,
    tiles: &[u32],
    exec: &dyn Exec,
    wide: &dyn Exec,
    ctx: RunScratch<'_, '_>,
) -> Report {
    let RunScratch { cached, blur, effect_scratch, mut effect_hook } = ctx;
    let clear = scene.clear.map(|c| c.clamp(0.0, 1.0) * 255.0);
    let clear = [q(clear[2]), q(clear[1]), q(clear[0]), q(clear[3])];
    let mut report = Report { threads: exec.threads(), ..Report::default() };
    if tiles.is_empty() { return report; }
    let mut local_effect = CpuEffectScratch::default();
    let effect_scratch = effect_scratch.unwrap_or(&mut local_effect);
    let mut turned = turn::prerender(scene, bins, tiles, exec, wide, effect_scratch);
    let mut effect_layers: Vec<Option<CpuEffectLayer>> = Vec::new();
    let mut local_blur = backdrop::BlurScratch::default();
    let blur = blur.unwrap_or(&mut local_blur);
    // Scope multi-phase blur and effect barriers strictly to dirty tiles overlapping a barrier's
    // read/write region (`bins.quiet`); every other dirty tile paints `0..u32::MAX` in phase 0.
    let mut barrier_tiles = Vec::new();
    if !bins.barriers.is_empty() {
        for &t in tiles {
            if bins.quiet[t as usize] {
                barrier_tiles.push(t);
            }
        }
    }
    let active_barriers = !barrier_tiles.is_empty();
    let active_blurs = active_barriers && !bins.blurs.is_empty();
    if active_blurs {
        blur.begin_frame();
    }
    let phases = if active_barriers { bins.barriers.len() } else { 0 };
    let mut from = 0u32;
    let scratch_pool = exec.scratch_pool();
    for phase in 0..=phases {
        // Fresh `Surface` per phase for strict pointer provenance across worker join & mutable
        // barrier access to `target.pixels`.
        let surface = Surface { base: target.pixels.as_mut_ptr(), len: target.pixels.len(), stride: target.stride };
        let until = if active_barriers {
            bins.barriers.get(phase).map_or(u32::MAX, Barrier::at)
        } else {
            u32::MAX
        };
        let phase_tiles: &[u32] = if phase == 0 { tiles } else { &barrier_tiles };
        let next = AtomicUsize::new(0);
        let done = blur.current();
        let sum_span_px = AtomicU64::new(0);
        let sum_shaded_px = AtomicU64::new(0);
        let sum_glyph_px = AtomicU64::new(0);
        let sum_cleared = AtomicUsize::new(0);
        let sum_slowest_tile_ns = AtomicU64::new(0);
        let worker = |slot: usize| {
            let mut stats = Report::default();
            {
                let mut guard = match scratch_pool {
                    Some(bank) => bank.checkout(slot),
                    None => ScratchPool::checkout_detached(),
                };
                let scratch = &mut *guard;
                let mut painter = Painter {
                    scene,
                    bins,
                    surface,
                    stats: &mut stats,
                    pow: &mut scratch.pow,
                    layers: &mut scratch.layers,
                    depth: 0,
                    tile: [0; 4],
                    occ: &mut scratch.occ,
                    occ_row_mask: std::mem::take(&mut scratch.occ_row_mask),
                    occ_cursor: 0,
                    active_occ: std::mem::take(&mut scratch.active_occ),
                    n: 0,
                    breaks: std::mem::take(&mut scratch.breaks),
                    segs: std::mem::take(&mut scratch.segs),
                    blurred: done,
                    turned: &turned,
                    effect_layers: &effect_layers,
                    cached,
                };
                let chunk = if phase_tiles.len() > 512 && bins.len() <= phase_tiles.len().saturating_mul(64) { 16 } else { 1 };
                loop {
                    let at = next.fetch_add(chunk, Ordering::Relaxed);
                    if at >= phase_tiles.len() { break; }
                    for &t in &phase_tiles[at..(at + chunk).min(phase_tiles.len())] {
                        let t = t as usize;
                        #[cfg(not(target_arch = "wasm32"))]
                        let began = rune_core::time::now();
                        painter.tile = painter.tile_rect(t as u32 % bins.cols, t as u32 / bins.cols);
                        if phase == 0 && !bins.covered[t] {
                            painter.surface.fill(painter.tile, clear);
                            painter.stats.cleared += 1;
                        }
                        let list = bins.tile(t);
                        let tile_until = if phase == 0 && (!active_barriers || !bins.quiet[t]) {
                            u32::MAX
                        } else {
                            until
                        };
                        let a = if from == 0 { 0 } else { list.partition_point(|&n| n < from) };
                        let b = if tile_until == u32::MAX {
                            list.len()
                        } else {
                            list.partition_point(|&n| n < tile_until)
                        };
                        if a < b {
                            painter.occluders(&list[a..b]);
                            for &n in &list[a..b] {
                                let b = bins.bounds[n as usize];
                                let tile = painter.tile;
                                let r = [(b[0] as u32).max(tile[0]), (b[1] as u32).max(tile[1]), (b[2] as u32).min(tile[2]), (b[3] as u32).min(tile[3])];
                                if r[2] > r[0] && r[3] > r[1] { painter.draw(n, r); }
                            }
                            painter.depth = 0;
                        }
                        #[cfg(not(target_arch = "wasm32"))]
                        {
                            painter.stats.slowest_tile_ns = painter.stats.slowest_tile_ns.max(super::ns(began.elapsed()));
                        }
                    }
                }
                let Painter { occ_row_mask, active_occ, breaks, segs, .. } = painter;
                scratch.occ_row_mask = occ_row_mask;
                scratch.active_occ = active_occ;
                scratch.breaks = breaks;
                scratch.segs = segs;
            }
            sum_span_px.fetch_add(stats.span_px, Ordering::Relaxed);
            sum_shaded_px.fetch_add(stats.shaded_px, Ordering::Relaxed);
            sum_glyph_px.fetch_add(stats.glyph_px, Ordering::Relaxed);
            sum_cleared.fetch_add(stats.cleared, Ordering::Relaxed);
            sum_slowest_tile_ns.fetch_max(stats.slowest_tile_ns, Ordering::Relaxed);
        };
        if phase > 0 && phase_tiles.len() <= 8 {
            worker(0);
        } else {
            exec.run_indexed(&worker);
        }
        report.span_px += sum_span_px.into_inner();
        report.shaded_px += sum_shaded_px.into_inner();
        report.glyph_px += sum_glyph_px.into_inner();
        report.cleared += sum_cleared.into_inner();
        report.slowest_tile_ns = report.slowest_tile_ns.max(sum_slowest_tile_ns.into_inner());
        if active_barriers && let Some(barrier) = bins.barriers.get(phase) {
            match barrier {
                Barrier::Blur { at, blur_idx } => {
                    let (_, ref rec) = bins.blurs[*blur_idx];
                    let px: &[u8] = &*target.pixels;
                    let stride = target.stride;
                    let b = bins.bounds[*at as usize];
                    let shown = effect::tiles_overlap_bounds(&barrier_tiles, bins.cols, b);
                    let began = rune_core::time::now();
                    if shown {
                        blur.compute(*at, rec, scene.size, wide, |x, y| {
                            let off = y as usize * stride + x as usize * 4;
                            [
                                backdrop::BYTE_TO_UNORM[px[off + 2] as usize],
                                backdrop::BYTE_TO_UNORM[px[off + 1] as usize],
                                backdrop::BYTE_TO_UNORM[px[off] as usize],
                                backdrop::BYTE_TO_UNORM[px[off + 3] as usize],
                            ]
                        });
                    } else {
                        blur.clear_current();
                    }
                    report.blur_ns += super::ns(began.elapsed());
                    from = *at;
                }
                Barrier::Effect { at, members } => {
                    if let Some(hook) = effect_hook.as_deref_mut() {
                        effect::run_effect_batch(
                            scene,
                            &bins.effect_members[members.clone()],
                            &barrier_tiles,
                            bins.cols,
                            target,
                            effect_scratch,
                            hook,
                        );
                    }
                    from = at.saturating_add(1);
                }
                Barrier::EffectLayer { at, plan } => {
                    let p = *plan as usize;
                    let l = bins.layers[p];
                    let b = bins.bounds[*at as usize];
                    if effect::tiles_overlap_bounds(&barrier_tiles, bins.cols, b) {
                        if l.turn.is_some() {
                            if let Some(t) = turn::prerender_one(
                                scene,
                                l,
                                exec,
                                wide,
                                effect_scratch,
                                effect_hook.as_deref_mut(),
                            ) {
                                if turned.is_empty() {
                                    turned.resize_with(bins.layers.len(), || None);
                                }
                                turned[p] = Some(t);
                            }
                        } else if let Some(layer) = effect::prerender_one_effect_layer(
                            scene,
                            l,
                            exec,
                            wide,
                            effect_scratch,
                            effect_hook.as_deref_mut(),
                        ) {
                            if effect_layers.is_empty() {
                                effect_layers.resize_with(bins.layers.len(), || None);
                            }
                            effect_layers[p] = Some(layer);
                        }
                    }
                    from = *at;
                }
            }
        } else {
            from = until;
        }
    }
    if active_blurs {
        blur.end_frame();
    }
    if scene.cpu_effects {
        effect_scratch.end_frame();
    }
    report
}

struct Painter<'p, 's> {
    scene: &'p Scene<'s>,
    bins: &'p Bins,
    surface: Surface,
    stats: &'p mut Report,
    pow: &'p mut Pow,
    /// The thread's scratch tiles, reused; the first `depth` are open layers, innermost last.
    layers: &'p mut Vec<Scratch>,
    depth: usize,
    /// The tile being drawn, `[x0, y0, x1, y1)`.
    tile: [u32; 4],
    /// The opaque boxes in this tile that draw straight into the window: a pixel one of them
    /// paints whole needs nothing drawn under it.
    occ: &'p mut Vec<Occluder>,
    /// Suffix OR-mask of tile-relative rows covered by `occ[k..]` (`TILE_H == 32`).
    occ_row_mask: Vec<u32>,
    /// Monotonic cursor into `occ` (`occ[occ_cursor..]` are strictly after `n`).
    occ_cursor: usize,
    /// Reusable scratch of overlapping occluder indices for `segments`.
    active_occ: Vec<usize>,
    /// The instance being drawn.
    n: u32,
    /// Scratch for `segments`, kept between instances.
    breaks: Vec<u32>,
    segs: Vec<Segment>,
    /// The current phase's backdrop blur result (O(1) slot, valid only for its tagged instance).
    blurred: &'p backdrop::BlurredSlot,
    /// Each turned layer's upright contents, by plan (`turn::prerender`).
    turned: &'p [Option<turn::Turned>],
    /// Pre-rendered unturned isolated `Show::Render` layers containing `Kind::Effect`.
    effect_layers: &'p [Option<CpuEffectLayer>],
    /// Retained offscreen bitmaps for `El::cache()` layers (`cache::LayerCache`).
    cached: Option<&'p LayerCache>,
}

impl Painter<'_, '_> {
    /// Tile `tx`'s pixels `[x0, y0, x1, y1)` in the target.
    fn tile_rect(&self, tx: u32, ty: u32) -> [u32; 4] {
        let (w, h) = self.scene.size;
        [tx * TILE_W, ty * TILE_H, ((tx + 1) * TILE_W).min(w), ((ty + 1) * TILE_H).min(h)]
    }

    #[inline]
    fn dither_on(&self) -> bool { self.scene.dither && self.depth == 0 }

    #[inline]
    fn slot(&self, x: u32, y: u32) -> usize { ((y - self.tile[1]) * TILE_W + (x - self.tile[0])) as usize }

    /// Blends premultiplied `c` into pixel `(x, y)` of whatever is being drawn into.
    #[inline]
    fn put(&mut self, x: u32, y: u32, c: [f32; 4]) {
        if self.depth == 0 {
            // Under half a step in every channel it rounds to nothing and leaves the pixel as is:
            // a shadow's tail, a glyph's faintest edge.
            if c[0].max(c[1]).max(c[2]).max(c[3]) * 255.0 <= 0.5 { return; }
            return self.surface.blend(x, y, c);
        }
        let s = self.slot(x, y);
        let top = &mut self.layers[self.depth - 1];
        let d = &mut top.px[s];
        let c = f16x4(sanitize_layer_rgba(c));
        let k = if top.additive { 1.0 } else { 1.0 - c[3] };
        *d = f16x4(sanitize_layer_rgba(std::array::from_fn(|ch| c[ch] + d[ch] * k)));
    }

    /// Blends premultiplied `c` into pixel `(x, y)` using composite `mode`.
    #[inline]
    pub(super) fn put_mode(&mut self, x: u32, y: u32, c: [f32; 4], mode: rune_core::BlendMode) {
        if self.depth == 0 {
            if mode.preserves_transparent_source() && c[0].max(c[1]).max(c[2]).max(c[3]) * 255.0 <= 0.5 {
                return;
            }
            return self.surface.blend_mode(x, y, c, mode);
        }
        let s = self.slot(x, y);
        let top = &mut self.layers[self.depth - 1];
        let d = &mut top.px[s];
        let c = f16x4(sanitize_layer_rgba(c));
        *d = f16x4(sanitize_layer_rgba(mode.blend_premul_f32(c, *d)));
    }

    fn put_lerp(&mut self, x: u32, y: u32, col: [f32; 4], cov: f32) {
        let cov = unit_opacity(cov);
        if self.depth == 0 {
            if cov * 255.0 <= 0.5 { return; }
            return self.surface.lerp(x, y, col, cov);
        }
        if cov <= 0.0 { return; }
        let s = self.slot(x, y);
        let top = &mut self.layers[self.depth - 1];
        let d = &mut top.px[s];
        let src = f16x4(sanitize_layer_rgba(col.map(|v| v * cov)));
        let keep = 1.0 - cov;
        *d = f16x4(sanitize_layer_rgba(std::array::from_fn(|ch| src[ch] + d[ch] * keep)));
    }

    fn put_span(&mut self, x0: u32, x1: u32, y: u32, c: [f32; 4]) {
        if x1 <= x0 { return; }
        self.stats.span_px += u64::from(x1 - x0);
        if self.depth == 0 { return self.surface.span(x0, x1, y, c); }
        let c16 = f16x4(sanitize_layer_rgba(c));
        let top = &mut self.layers[self.depth - 1];
        let (row, x0t) = (((y - self.tile[1]) * TILE_W) as usize, self.tile[0]);
        let px = &mut top.px[row + (x0 - x0t) as usize..row + (x1 - x0t) as usize];
        // Opaque over anything is itself: `c + d × 0`.
        if c16[3] == 1.0 && !top.additive { return px.fill(c16); }
        let k = if top.additive { 1.0 } else { 1.0 - c16[3] };
        for d in px { *d = f16x4(sanitize_layer_rgba(std::array::from_fn(|ch| c16[ch] + d[ch] * k))); }
    }

    /// Draws instance `n` over pixels `r` (inside its bounds and this tile).
    fn draw(&mut self, n: u32, r: [u32; 4]) {
        let raw = &self.scene.instances[n as usize];
        self.n = n;
        let Some(kind) = raw.kind() else { return };
        match kind {
            Kind::Layer => { self.open(n); return; }
            Kind::LayerEnd => {
                match self.bins.scope.get(&n).copied() {
                    Some(p) if self.bins.layers[p as usize].turn.is_some() => self.turned(p as usize, r),
                    Some(p) if self.bins.layers[p as usize].cpu_effect => self.cpu_effect_layer(p as usize, r),
                    Some(p) if self.bins.layers[p as usize].cache_ref.is_some() => self.cached_layer(p as usize, r),
                    Some(p) if matches!(self.bins.layers[p as usize].show, super::bin::Show::InlineCutout(_)) => self.inline_cutout(p as usize, r),
                    _ => self.close(raw, r),
                }
                return;
            }
            _ => {}
        }
        let sid = raw.spatial_id();
        let mut shifted;
        let i = if sid != 0 {
            let sn = self.scene.spatial_node(sid);
            if sn.opacity <= 0.0 || sn.opacity.is_nan() {
                return;
            }
            shifted = *raw;
            shifted.translate(sn.offset[0], sn.offset[1]);
            &shifted
        } else {
            raw
        };
        let clip = Clip::of_spatial(self.scene.spatial_nodes, sid, i, self.scene.fade_stops);
        match kind {
            Kind::Glyph => self.glyph(i, r, &clip),
            Kind::Image => self.image(i, r, &clip),
            kind @ (Kind::Rect | Kind::Gradient) => self.shaded(i, kind, r, &clip, (sid == 0).then(|| interior(i)).flatten()),
            Kind::Shadow => self.shadow(i, r, &clip),
            Kind::Radial => {
                let solid = (sid == 0 && (i.uv[2] != 0.0 || i.uv[3] == 0.0)).then(|| Solid {
                    edges: [i.rect[0], i.rect[1], i.rect[0] + i.rect[2], i.rect[1] + i.rect[3]],
                    radii: i.radii,
                    inset: i.params[2].max(shader_consts::SOFT_MIN),
                });
                self.shaded(i, Kind::Radial, r, &clip, solid);
            }
            Kind::Segment => self.segment(i, r, &clip),
            Kind::Triangle => self.triangle(i, r, &clip),
            Kind::Inset => {
                if i.params[2] >= shader_consts::INSET_SHARP_SIGMA
                    && i.params[2].is_finite()
                    && i.params[0].is_finite()
                    && i.uv[0].is_finite()
                    && i.uv[1].is_finite()
                {
                    self.inset_blurred(i, r, &clip);
                } else {
                    self.inset_sharp(i, r, &clip);
                }
            }
            Kind::Dashed => {
                if i.uv[3] > 0.5 {
                    self.shaded(i, Kind::Dashed, r, &clip, None);
                } else {
                    self.dashed(i, r, &clip);
                }
            }
            Kind::BackdropBlur => self.backdrop(i, r, &clip),
            Kind::Effect => {
                if !self.scene.cpu_effects && let Some(fb) = i.effect_fallback_rect() {
                    let fb_clip = Clip::of_spatial(self.scene.spatial_nodes, sid, &fb, self.scene.fade_stops);
                    self.shaded(&fb, Kind::Rect, r, &fb_clip, (sid == 0).then(|| interior(&fb)).flatten());
                }
            }
            Kind::Layer | Kind::LayerEnd => unreachable!(),
        }
    }

    /// A box kind pixel by pixel through `shade::boxes`, with `solid`'s interior in one colour per
    /// row where the clip is whole or vertically faded with constant row alpha.
    #[inline(never)]
    fn shaded(&mut self, i: &Instance, kind: Kind, r: [u32; 4], clip: &Clip, solid: Option<Solid>) {
        let gradient_row = kind == Kind::Gradient && i.params[0] <= 0.0;
        let (dither, srgb_blend) = (self.dither_on(), self.scene.srgb_blend);
        let dither_grad_span = gradient_row && dither && i.fill != i.uv;
        let radial_row = kind == Kind::Radial && !dither && i.uv[2] == 0.0 && i.uv[0] == 0.0 && (i.rect[0] + i.rect[2] * 0.5).is_finite();
        let segs = self.segments(r, solid, clip);
        for (y, seg) in row_segments(&segs, r[1]..r[3]) {
            if seg.vis.is_empty() { continue; }
            let py = y as f32 + 0.5;
            let row_alpha = seg.row_alpha(clip, py);
            if row_alpha <= 0.0 { continue; }
            if kind == Kind::Radial && shade::linear_row_outside(i, py, r[0] as f32 + 0.5, r[2] as f32 - 0.5) { continue; }
            let (whole, (ia, ib)) = (seg.whole, seg.solid);
            let radial_span = radial_row && ib > ia;
            let c = if gradient_row {
                let t = ((py - i.rect[1]) / i.rect[3].max(1.0)).clamp(0.0, 1.0);
                std::array::from_fn(|ch| i.fill[ch] * (1.0 - t) + i.uv[ch] * t)
            } else if radial_span {
                shade::radial(i, [ia as f32 + 0.5, py], true, false, srgb_blend)
            } else { i.fill };
            let span_c = if row_alpha == 1.0 { c } else { c.map(|v| v * row_alpha) };
            for (va, vb) in seg.vis.iter() {
                for x in va..ia.clamp(va, vb) { self.pixel(i, kind, clip, whole, row_alpha, x, y); }
                if kind == Kind::Radial && !radial_row {
                    // A gradient's colour moves along the span; only its coverage is whole there.
                    for x in ia.max(va)..ib.min(vb) {
                        let c = shade::radial(i, [x as f32 + 0.5, py], true, dither, srgb_blend);
                        if c != [0.0; 4] {
                            self.put(x, y, if row_alpha == 1.0 { c } else { c.map(|v| v * row_alpha) });
                        }
                    }
                } else if radial_span {
                    if c != [0.0; 4] { self.put_span(ia.max(va), ib.min(vb), y, span_c); }
                } else if dither_grad_span {
                    let (sa, sb) = (ia.max(va), ib.min(vb));
                    if sb > sa {
                        self.stats.span_px += u64::from(sb - sa);
                        let local_y = py - i.rect[1];
                        for x in sa..sb {
                            let d = rune_paint::dither::dither_gradient(c, i.fill, i.uv, [x as f32 + 0.5 - i.rect[0], local_y], srgb_blend);
                            if d != [0.0; 4] { self.put(x, y, if row_alpha == 1.0 { d } else { d.map(|v| v * row_alpha) }); }
                        }
                    }
                } else {
                    self.put_span(ia.max(va), ib.min(vb), y, span_c);
                }
                for x in ib.clamp(va, vb)..vb { self.pixel(i, kind, clip, whole, row_alpha, x, y); }
            }
        }
        self.segs = segs;
    }

    /// A `KIND_DASHED` border (`!(i.uv[3] > 0.5)`): skips the hollow interior strictly inside
    /// `soft + bw` where `ring == 0.0`, avoiding `sd_rounded` and `ring_arc` there. Text
    /// decorations (`i.uv[3] > 0.5`) never take this path.
    #[inline(never)]
    fn dashed(&mut self, i: &Instance, r: [u32; 4], clip: &Clip) {
        let bw = i.params[0];
        let soft = i.params[2].max(shader_consts::SOFT_MIN);
        let edges = [i.rect[0], i.rect[1], i.rect[0] + i.rect[2], i.rect[1] + i.rect[3]];
        if bw == 0.0 && soft.is_finite() && edges.iter().all(|v| v.is_finite()) && i.radii.iter().all(|v| v.is_finite()) {
            return;
        }
        let hole = (bw > 0.0
            && bw.is_finite()
            && soft.is_finite()
            && i.rect[2] > 0.0
            && i.rect[3] > 0.0
            && edges.iter().all(|v| v.is_finite())
            && i.radii.iter().all(|v| v.is_finite()))
        .then(|| Solid {
            edges,
            radii: shadow_spans::safe_solid_radii(i.radii, edges),
            inset: soft + bw + shadow_spans::ulp_pad(edges),
        });
        let segs = self.segments(r, None, clip);
        for (y, seg) in row_segments(&segs, r[1]..r[3]) {
            if seg.vis.is_empty() {
                continue;
            }
            let py = y as f32 + 0.5;
            let row_alpha = seg.row_alpha(clip, py);
            if row_alpha <= 0.0 {
                continue;
            }
            let whole = seg.whole;
            let (ha, hb) = match &hole {
                Some(h) => centres(h.span(py), r[0], r[2]),
                None => (r[2], r[2]),
            };
            for (va, vb) in seg.vis.iter() {
                for x in va..ha.clamp(va, vb) {
                    self.pixel(i, Kind::Dashed, clip, whole, row_alpha, x, y);
                }
                for x in hb.clamp(va, vb)..vb {
                    self.pixel(i, Kind::Dashed, clip, whole, row_alpha, x, y);
                }
            }
        }
        self.segs = segs;
    }

    fn pixel(&mut self, i: &Instance, kind: Kind, clip: &Clip, whole: (f32, f32), row_alpha: f32, x: u32, y: u32) {
        let p = [x as f32 + 0.5, y as f32 + 0.5];
        let c = shade::boxes_dithered(i, kind, p, self.dither_on(), self.scene.srgb_blend);
        if c == [0.0; 4] { return; }
        let a = if p[0] >= whole.0 && p[0] <= whole.1 { row_alpha } else { clip.alpha(p) };
        self.stats.shaded_px += 1;
        if a > 0.0 { self.put(x, y, c.map(|v| v * a)); }
    }

    /// A `KIND_BACKDROP_BLUR`'s composite, from the blur painted before it.
    #[inline(never)]
    fn backdrop(&mut self, i: &Instance, r: [u32; 4], clip: &Clip) {
        let Some(b) = self.blurred.valid_for(self.n) else { return };
        let opacity = unit_opacity(i.fill[3]);
        if opacity <= 0.0 || (self.depth == 0 && blend::steps(opacity) <= 0.0) { return; }
        let filter = (i.params[2] == rune_paint::BACKDROP_FILTER_PARAM)
            .then(|| self.scene.backdrop_filter_at(self.n))
            .flatten();
        let srgb_blend = self.scene.srgb_blend;
        let half = [i.rect[2] * 0.5, i.rect[3] * 0.5];
        let clip_guard = backdrop::ClipGuard::new(clip, i.fade == [0; 4]);
        let segs = self.segments(r, backdrop::interior(i), clip);
        for (y, seg) in row_segments(&segs, r[1]..r[3]) {
            if seg.vis.is_empty() { continue; }
            let py = y as f32 + 0.5;
            let row_alpha = seg.row_alpha(clip, py);
            if !(row_alpha > 0.0) { continue; }
            let cov = unit_opacity(opacity * row_alpha);
            if cov <= 0.0 { continue; }
            let (steps_cov, keep) = if self.depth == 0 {
                let sc = blend::steps(cov);
                if sc <= 0.0 { continue; }
                (sc, if sc == 255.0 { 0.0 } else { 1.0 - sc / 255.0 })
            } else {
                (0.0, 1.0 - cov)
            };
            let Some(mut row) = backdrop::BlurredRow::new(b, py) else { break };
            let qy = py - i.rect[1] - half[1];
            let (whole, (ia, ib)) = match clip_guard.narrow(seg.whole, py, seg.faded) {
                None => (seg.whole, seg.solid),
                Some(w) => {
                    let (ca, cb) = centres(w, r[0], r[2]);
                    let (sa, sb) = (seg.solid.0.max(ca), seg.solid.1.min(cb));
                    (w, if sa < sb { (sa, sb) } else { (r[2], r[2]) })
                }
            };
            for (va, vb) in seg.vis.iter() {
                let left_end = ia.clamp(va, vb);
                if va < left_end {
                    self.backdrop_edge(&mut row, i, half, qy, clip, whole, row_alpha, opacity, filter, srgb_blend, py, y, va..left_end);
                }
                let mid_a = ia.max(va);
                let mid_b = ib.min(vb);
                if mid_b > mid_a {
                    self.backdrop_interior(&mut row, mid_a, mid_b, y, cov, steps_cov, keep, filter, srgb_blend);
                }
                let right_start = ib.clamp(va, vb);
                if right_start < vb {
                    self.backdrop_edge(&mut row, i, half, qy, clip, whole, row_alpha, opacity, filter, srgb_blend, py, y, right_start..vb);
                }
            }
        }
        self.segs = segs;
    }

    fn backdrop_edge(
        &mut self,
        row: &mut backdrop::BlurredRow<'_>,
        i: &Instance,
        half: [f32; 2],
        qy: f32,
        clip: &Clip,
        whole: (f32, f32),
        row_alpha: f32,
        opacity: f32,
        filter: Option<rune_core::color_matrix::ColorMatrix>,
        srgb_blend: bool,
        py: f32,
        y: u32,
        xs: std::ops::Range<u32>,
    ) {
        for x in xs {
            let (col, cov) = row.composite_edge(
                x as f32 + 0.5, py, qy, i, half, clip, whole, row_alpha, opacity, filter, srgb_blend,
            );
            if cov > 0.0 {
                self.stats.shaded_px += 1;
                self.put_lerp(x, y, col, cov);
            }
        }
    }

    fn backdrop_interior(
        &mut self,
        row: &mut backdrop::BlurredRow<'_>,
        x0: u32,
        x1: u32,
        y: u32,
        cov: f32,
        steps_cov: f32,
        keep: f32,
        filter: Option<rune_core::color_matrix::ColorMatrix>,
        srgb_blend: bool,
    ) {
        self.stats.span_px += u64::from(x1 - x0);
        if self.depth == 0 {
            let dst = self.surface.row(x0, y, x1 - x0);
            row.composite_bgra_row(dst, x0, cov, steps_cov, keep, filter, srgb_blend);
            return;
        }
        let top = &mut self.layers[self.depth - 1];
        let row_off = ((y - self.tile[1]) * TILE_W) as usize;
        let x0t = self.tile[0];
        let dst = &mut top.px[row_off + (x0 - x0t) as usize..row_off + (x1 - x0t) as usize];
        row.composite_f16_row(dst, x0, cov, keep, filter, srgb_blend);
    }

}

/// Clamps a layer or backdrop opacity to `0.0..=1.0`, mapping `NaN` and `-0.0` to `+0.0`.
#[inline]
pub(super) fn unit_opacity(v: f32) -> f32 {
    if v.is_nan() || v <= 0.0 { 0.0 } else { v.min(1.0) }
}

/// Maps `NaN` channels to `0.0` and clamps magnitudes (including `±Inf`) to
/// `-F16_MAX..=F16_MAX` so non-finite values cannot poison `Rgba16Float` scratch layers.
#[inline]
pub(super) fn sanitize_layer_rgba(c: [f32; 4]) -> [f32; 4] {
    c.map(|v| if v.is_nan() { 0.0 } else { v.clamp(-F16_MAX, F16_MAX) })
}

/// `hole_alpha`: a layer composite's round hole (`El::cutout_circle`).
fn hole_alpha(p: [f32; 2], h: [f32; 4]) -> f32 {
    if h[3] <= 0.0 { return 1.0; }
    let (dx, dy) = (p[0] - h[0], p[1] - h[1]);
    (((dx * dx + dy * dy).sqrt() - (h[2] + h[3]) * 0.5) / (h[3] - h[2]).max(1.0) + 0.5).clamp(0.0, 1.0)
}

#[cfg(test)]
pub(super) fn run_backdrop_tile_test(
    scene: &Scene<'_>,
    bins: &Bins,
    blurred: &backdrop::BlurredSlot,
    inst_idx: u32,
    pixels: &mut [u8],
    mut layer: Option<&mut [[f32; 4]]>,
    segs_prealloc: usize,
) -> (Report, usize) {
    let (w, h) = scene.size;
    assert!(w <= TILE_W && h <= TILE_H);
    let stride = w as usize * 4;
    let surface = Surface { base: pixels.as_mut_ptr(), len: pixels.len(), stride };
    let mut stats = Report::default();
    let mut guard = ScratchPool::checkout_detached();
    let scratch = &mut *guard;
    scratch.segs.reserve(segs_prealloc);
    let depth = if let Some(src) = layer.as_deref() {
        scratch.layers.push(Scratch { px: vec![[0.0; 4]; TILE_PX], additive: false, plan: 0 });
        for y in 0..h as usize {
            let dst_row = &mut scratch.layers[0].px[y * TILE_W as usize..y * TILE_W as usize + w as usize];
            dst_row.copy_from_slice(&src[y * w as usize..(y + 1) * w as usize]);
        }
        1
    } else {
        0
    };
    let tile = [0, 0, w, h];
    let mut painter = Painter {
        scene,
        bins,
        surface,
        stats: &mut stats,
        pow: &mut scratch.pow,
        layers: &mut scratch.layers,
        depth,
        tile,
        occ: &mut scratch.occ,
        occ_row_mask: std::mem::take(&mut scratch.occ_row_mask),
        occ_cursor: 0,
        active_occ: std::mem::take(&mut scratch.active_occ),
        n: inst_idx,
        breaks: std::mem::take(&mut scratch.breaks),
        segs: std::mem::take(&mut scratch.segs),
        blurred,
        turned: &[],
        effect_layers: &[],
        cached: None,
    };
    let i = &scene.instances[inst_idx as usize];
    let clip = Clip::of_stops(i, scene.fade_stops);
    painter.backdrop(i, tile, &clip);
    let segs_cap = painter.segs.capacity();
    if let Some(dst) = layer.as_deref_mut() {
        for y in 0..h as usize {
            let src_row = &painter.layers[0].px[y * TILE_W as usize..y * TILE_W as usize + w as usize];
            dst[y * w as usize..(y + 1) * w as usize].copy_from_slice(src_row);
        }
    }
    drop(painter);
    (stats, segs_cap)
}
