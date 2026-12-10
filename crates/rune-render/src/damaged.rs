//! Redrawing part of a frame: the renderer keeps the window's last frame in a texture of its own
//! (`Retained`), redraws only the rectangles that changed into it, and copies it to the
//! drawable (or blits it with a fullscreen triangle without filtering or blending when the
//! drawable lacks `COPY_DST`, such as WebGL2, or on Metal to avoid the AGX blit-encoder pool).
//! wgpu treats a drawable as holding nothing when
//! it's acquired (a `LoadOp::Load` into it loads zeros), so the frame can't be drawn over the
//! drawable itself; the copy or blit costs the GPU a few hundred microseconds where the whole
//! frame's raster costs milliseconds.
//!
//! The window arms the rectangles before the frame draws (`arm_damage`); `draw` (and so a
//! compositor's `Frame::draw_ui`) redraws only them when nothing but the instances draws there,
//! and the window reads back whether it did (`damage_drawn`), every frame: any frame drawn
//! another way leaves the kept texture behind, and the next armed one draws it whole. Every
//! instance still goes through the pass, each scissor kept inside the rectangle
//! (`ActivePass::borrowed_within`), so what lands there is exactly what a whole frame draws there.

pub mod cull;
pub mod hazards;
pub mod restore;
pub mod retained;
pub use cull::{Cull, CullScratch, Runs, cycle_cull, rect_to_u32, u32_rect_to_i32};
pub use hazards::{HazardScratch, RetainedHazards};
pub use retained::{APPLE_TBDR_RETAINED_MAX_BYTES, Blit, Clear, IS_APPLE_SILICON_TBDR, Retained, RetainedEffect, RetainedEvent, RetainedSpec, RetainedState};
pub use hazards::{EnclosingLayerSig, LayerContentSig, LayerHazard, LayerHazards, f32_bits, f32x4_bits, hash_instances, mix_words, padded_edges_to_i32};
#[cfg(not(target_arch = "wasm32"))]
pub use restore::restore_via_copy;
#[cfg(not(target_arch = "wasm32"))]
pub use cull::{PresentBaseline, Units, backdrop_effects_fit_present, gather_bounds, patched_bounds, units};

use super::*;

/// Rectangles a frame redraws at most.
pub const MAX_RECTS: usize = 8;

/// Fullscreen exact-texel blit shader used when the presentation drawable lacks `COPY_DST`
/// (for example WebGL2 canvas targets): copies every texel via `textureLoad` with no filtering
/// and no blending.
pub const BLIT_WGSL: &str = r#"
@group(0) @binding(0) var source: texture_2d<f32>;
@vertex fn vs(@builtin(vertex_index) index: u32) -> @builtin(position) vec4<f32> {
    let points = array(vec2(-1.0, -1.0), vec2(3.0, -1.0), vec2(-1.0, 3.0));
    return vec4(points[index], 0.0, 1.0);
}
@fragment fn fs(@builtin(position) point: vec4<f32>) -> @location(0) vec4<f32> {
    return textureLoad(source, vec2<i32>(point.xy), 0);
}
"#;

/// Whether a partial-damage pass can clear a scissored rectangle in the retained texture to
/// `clear`: opaque clears overwrite via the blended clear quad, and transparent black
/// (`[0.0; 4]`) overwrites via the non-blending `Clear` pipeline.
#[inline]
pub fn supports_clear(clear: [f32; 4]) -> bool {
    clear[3] == 1.0 || clear == [0.0; 4]
}

/// How `draw_armed` updated the kept frame.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum KeptDraw {
    /// The kept frame was already current, so only the armed rectangles were redrawn and the
    /// swap chain may present only those rectangles (`Present1` dirty rects on Windows).
    Partial,
    /// The kept frame was behind (first frame, or the previous frame drew whole — e.g. with a
    /// native surface, blur, effect or turned layer): the whole frame was drawn into the kept
    /// frame to bring it current, so the swap chain must present the whole window on this frame.
    Whole,
}

/// What the armed rectangles came to.
pub type Drawn = Result<KeptDraw, &'static str>;

/// Target metadata shared by partial-frame arming helpers.
#[derive(Clone, Copy)]
pub struct DamageTarget {
    pub clear: [f32; 4],
    pub size: (u32, u32),
    pub format: wgpu::TextureFormat,
    pub copy_dst: bool,
}

pub type PaintKey = (u64, (u32, u32));
pub type PaintCache<T> = Option<(PaintKey, T)>;
/// The renderer's side of a partial frame.
#[derive(Default)]
pub struct DamageState {
    pub retained: RetainedState,
    pub blit: Option<Blit>,
    pub clear_transparent: Option<Clear>,
    pub armed: Vec<[u32; 4]>,
    /// For each armed rectangle, the instances whose quads reach it (`arm_cycle`), when only
    /// those are drawn there; `None` or empty: every instance is.
    pub runs: Option<std::sync::Arc<Runs>>,
    /// Reusable unit/run buffers for `arm_damage_culled` and `arm_loop`.
    pub scratch: CullScratch,
    /// Reusable per-frame `BackdropBlur` hazard and prefix-comparison scratch.
    pub hazard_scratch: HazardScratch,
    /// The paint and target size `arm_cycle` last found its rectangles and runs for, and them.
    pub cycle: PaintCache<Result<std::sync::Arc<Cull>, &'static str>>,
    /// The paint and target size `arm_loop` last found the units of, and them.
    #[cfg(not(target_arch = "wasm32"))]
    pub loop_units: PaintCache<Result<std::sync::Arc<Units>, &'static str>>,
    pub layers_reached: bool,
    pub loop_armed: bool,
    pub use_copy: bool,
    pub clear: [f32; 4],
    pub drawn: Option<Drawn>,
    pub last_restore: restore::RestoreRecord,
    /// The armed rectangles are a loop-only frame's (`arm_loop`), for `RUNE_LOOP_CHECK=2`.
    #[cfg(not(target_arch = "wasm32"))]
    pub looped: bool,
    #[cfg(not(target_arch = "wasm32"))]
    pub pixel: Option<super::pixel_check::Check>,
    /// What a compositor that opted in to partial frames said of this frame.
    pub slots: Slots,
    /// Cleanliness of the previous presented frame and whether this frame ran a matching hooked draw.
    #[cfg(not(target_arch = "wasm32"))]
    pub present_baseline: PresentBaseline,
}

/// What a compositor that paints only through the renderer (`Compositor::partial_frames`) said of
/// this frame: none (`draw_with` draws whole), its frame (`draw_with` takes the armed rectangles;
/// effect slots draw it whole), or its frame with unchanged slots (`Frame::effects_unchanged`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Slots { #[default] Off, Armed, Unchanged }

impl DamageState {
    fn clear_retained(&mut self) -> Option<Retained> {
        let (_, retired) = self.retained.step(RetainedEvent::Release);
        (self.runs, self.drawn, self.cycle) = (None, None, None);
        self.armed.clear();
        self.armed.shrink_to_fit();
        self.scratch.clear_and_shrink();
        self.hazard_scratch.clear_and_shrink();
        (self.layers_reached, self.loop_armed, self.slots, self.use_copy, self.last_restore) = (false, false, Slots::Off, false, Default::default());
        #[cfg(not(target_arch = "wasm32"))]
        { (self.loop_units, self.pixel, self.looped, self.present_baseline) = (None, None, false, PresentBaseline::Stale); }
        retired
    }
}

/// The damage state. After a frame panicked holding it, the kept frame may not hold what the state
/// says: it's marked behind and nothing stays armed, so the next armed frame draws whole.
pub fn lock(damage: &std::sync::Mutex<DamageState>) -> std::sync::MutexGuard<'_, DamageState> {
    let mut retired = None;
    let guard = damage.lock().unwrap_or_else(|poisoned| {
        let mut d = poisoned.into_inner();
        retired = d.retained.step(RetainedEvent::DrawFailedOrUnarmed).1;
        d.armed.clear(); d.hazard_scratch.reset_armed();
        d.scratch.clear_units_cache();
        d.runs = None;
        (d.layers_reached, d.loop_armed, d.use_copy, d.drawn, d.last_restore) = (false, false, false, None, Default::default());
        #[cfg(not(target_arch = "wasm32"))]
        { d.present_baseline = PresentBaseline::Stale; }
        damage.clear_poison();
        d
    });
    if retired.is_some() {
        drop(guard);
        drop(retired);
        return lock(damage);
    }
    guard
}

impl Renderer {
    /// The damage state, recovered when a frame panicked holding it: the kept frame may not hold
    /// what the state says, so it's marked behind and nothing stays armed (`lock`).
    #[cfg(not(target_arch = "wasm32"))]
    pub fn lock_damage(&self) -> std::sync::MutexGuard<'_, DamageState> {
        lock(&self.damage)
    }

    /// Drops the retained frame and blit pipeline after the renderer's target format changed
    /// (`Renderer::try_set_format`) so the next armed frame rebuilds them for the new format.
    pub fn invalidate_damage(&mut self) {
        let d = self.damage.get_mut().unwrap_or_else(|e| e.into_inner());
        drop(d.clear_retained());
        d.blit = None;
        d.clear_transparent = None;
    }

    /// Drops the retained full-window partial-damage `"last frame"` texture without rebuilding the
    /// renderer or its blit/clear pipelines. The next eligible partial-damage sequence recreates
    /// only the texture lazily on demand.
    pub fn release_damage_copy(&mut self) {
        let d = self.damage.get_mut().unwrap_or_else(|e| e.into_inner());
        drop(d.clear_retained());
    }

    /// Drops the retained full-window damage texture at rest (`give_back(true)`, macOS `give_back(false)`, `clear_for_park`).
    /// Keeps blit/clear pipelines so the next armed frame recreates only the texture (`KeptDraw::Whole`).
    #[cfg(not(target_arch = "wasm32"))]
    pub fn release_damage_retained(&mut self) {
        self.release_damage_copy();
    }

    /// Clears cached culling units when visible rest drops the UI instance shadow.
    #[cfg(not(target_arch = "wasm32"))]
    pub fn clear_damage_loop_units(&mut self) {
        let d = self.damage.get_mut().unwrap_or_else(|e| e.into_inner());
        d.loop_units = None;
        d.scratch.clear_units_cache();
    }

    #[cfg(any(test, feature = "test-hooks"))]
    #[cfg(not(target_arch = "wasm32"))]
    pub fn has_damage_loop_units(&self) -> bool { lock(&self.damage).loop_units.is_some() }

    /// Logical bytes and `current` validity of the retained damage texture (`None` while deferred).
    pub fn retained_damage_residency(&self) -> Option<(u64, bool)> {
        let d = lock(&self.damage);
        let r = d.retained.as_allocated()?;
        Some((super::residency::texture_logical_bytes(&r.texture), d.retained.as_current().is_some()))
    }

    #[cfg(all(any(test, feature = "test-hooks"), not(target_arch = "wasm32")))]
    pub fn has_retained_damage(&self) -> bool {
        lock(&self.damage).retained.is_allocated()
    }

    /// The next `draw` may redraw only `rects` (`[x, y, width, height]` each, target pixels, at
    /// most `MAX_RECTS`) of a `size` drawable of `format`, cleared to `clear`. `copy_dst` is
    /// whether the presentation target supports `COPY_DST`; when false, a fullscreen exact-texel
    /// blit pipeline is prepared instead.
    #[cfg(any(test, feature = "test-hooks"))]
    pub fn arm_damage(&mut self, device: &wgpu::Device, queue: &wgpu::Queue, rects: &[[u32; 4]], clear: [f32; 4], size: (u32, u32), format: wgpu::TextureFormat, copy_dst: bool) {
        self.arm_damage_target(device, queue, rects, DamageTarget { clear, size, format, copy_dst });
    }

    fn arm_damage_target(&mut self, device: &wgpu::Device, queue: &wgpu::Queue, rects: &[[u32; 4]], target: DamageTarget) {
        let DamageTarget { clear, size, format, copy_dst } = target;
        let mut d = lock(&self.damage);
        if !supports_clear(clear) {
            d.armed.clear(); d.loop_armed = false;
            d.drawn = Some(Err("clear"));
            return;
        }
        if size.0 == 0 || size.1 == 0 {
            d.armed.clear(); d.loop_armed = false;
            d.drawn = Some(Err("size"));
            return;
        }
        let clear_transparent = clear == [0.0; 4];
        let needs_blit = !copy_dst;
        let spec = RetainedSpec { size, format, view_format: self.format, needs_blit };
        let (effect, retired) = d.retained.step(RetainedEvent::Arm(spec));
        if effect == RetainedEffect::None {
            d.armed.clear(); d.loop_armed = false; d.hazard_scratch.reset_armed();
            let old_runs = d.runs.take(); d.scratch.stash_runs(old_runs);
            (d.layers_reached, d.use_copy, d.drawn) = (false, false, Some(Err("apple tbdr size")));
            #[cfg(not(target_arch = "wasm32"))]
            d.present_baseline.begin_frame();
            drop(d); drop(retired);
            return;
        }
        if effect != RetainedEffect::PrimeDirect {
            if clear_transparent && d.clear_transparent.as_ref().is_none_or(|c| c.format != self.format) {
                d.clear_transparent = Some(Clear::new(device, self.format));
            }
            if needs_blit && d.blit.as_ref().is_none_or(|b| b.format != self.format) {
                d.blit = Some(Blit::new(device, self.format));
            }
            if effect == RetainedEffect::Allocate {
                let view_formats = if self.format != format { &[self.format][..] } else { &[] };
                let usage = wgpu::TextureUsages::RENDER_ATTACHMENT
                    | wgpu::TextureUsages::COPY_SRC
                    | if needs_blit { wgpu::TextureUsages::TEXTURE_BINDING } else { wgpu::TextureUsages::empty() };
                let texture = device.create_texture(&wgpu::TextureDescriptor {
                    label: Some("last frame"),
                    size: wgpu::Extent3d { width: size.0, height: size.1, depth_or_array_layers: 1 },
                    mip_level_count: 1,
                    sample_count: 1,
                    dimension: wgpu::TextureDimension::D2,
                    format,
                    usage,
                    view_formats,
                });
                let view = texture.create_view(&wgpu::TextureViewDescriptor {
                    format: (self.format != format).then_some(self.format),
                    ..Default::default()
                });
                let blit_bind = needs_blit.then(|| d.blit.as_ref().expect("blit prepared").bind(device, &view));
                d.retained.install(Retained { texture, view, view_format: self.format, blit_bind, hazards: RetainedHazards::default() });
            }
            if !clear_transparent && d.retained.is_current() {
                let fill_count = rects.len().min(MAX_RECTS);
                let mut fills: [Instance; MAX_RECTS] = [bytemuck::Zeroable::zeroed(); MAX_RECTS];
                for (dst, &[x, y, w, h]) in fills[..fill_count].iter_mut().zip(rects) {
                    *dst = Instance {
                        rect: [x as f32, y as f32, w as f32, h as f32],
                        radii: [0.0; 4], fill: clear, border: [0.0; 4], params: [0.0; 4], uv: [0.0; 4],
                        clip: [x as f32, y as f32, (x + w) as f32, (y + h) as f32], fade: [0; 4],
                    };
                }
                let quads = self.clear_quad.get_or_init(|| device.create_buffer(&wgpu::BufferDescriptor {
                    label: Some("damage clear"),
                    size: (std::mem::size_of::<Instance>() * MAX_RECTS) as u64,
                    usage: wgpu::BufferUsages::VERTEX | wgpu::BufferUsages::COPY_DST,
                    mapped_at_creation: false,
                }));
                // Through the renderer's staging, as a layer's quad: `Queue::write_buffer` makes a buffer each call.
                if fill_count > 0 { self.uploads.staging(device, queue).write_buffer(quads, 0, bytemuck::cast_slice(&fills[..fill_count])); }
            }
        }
        d.armed.clear(); d.hazard_scratch.reset_armed();
        d.armed.extend(rects.iter().take(MAX_RECTS).copied());
        let old_runs = d.runs.take();
        d.scratch.stash_runs(old_runs);
        (d.layers_reached, d.loop_armed, d.use_copy, d.clear, d.last_restore) = (false, false, copy_dst, clear, Default::default());
        d.drawn = Some(Err("drawn by the compositor"));
        #[cfg(not(target_arch = "wasm32"))]
        d.present_baseline.begin_frame();
        drop(d);
        drop(retired);
    }

    /// Like [`Self::arm_damage`], additionally culling `instances` and isolated layers per armed
    /// rectangle (`units` + `cull_runs`) so untouched instances and offscreen layers are skipped
    /// during the partial pass. Falls back to unculled arming if layers are unbalanced.
    #[allow(clippy::too_many_arguments)]
    pub fn arm_damage_culled(
        &mut self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        instances: &[Instance],
        rects: &[[u32; 4]],
        clear: [f32; 4],
        size: (u32, u32),
        format: wgpu::TextureFormat,
        copy_dst: bool,
    ) {
        let target = DamageTarget { clear, size, format, copy_dst };
        if !supports_clear(clear) || size.0 == 0 || size.1 == 0 || (IS_APPLE_SILICON_TBDR && RetainedSpec::exceeds_apple_tbdr_cap_for(size, format)) {
            self.arm_damage_target(device, queue, rects, target);
            return;
        }
        let rect_count = rects.len().min(MAX_RECTS);
        let (mut i32_rects, mut draw) = ([[0i32; 4]; MAX_RECTS], [[0u32; 4]; MAX_RECTS]);
        for (k, &rect) in rects.iter().take(rect_count).enumerate() {
            let r = u32_rect_to_i32(rect);
            (i32_rects[k], draw[k]) = (r, rect_to_u32(&r));
        }
        let culled = {
            let mut guard = lock(&self.damage);
            let d = &mut *guard;
            d.scratch.cull_instances(&mut d.runs, instances, size, &i32_rects[..rect_count])
        };
        let armed_rects = if culled.is_some() { &draw[..rect_count] } else { rects };
        self.arm_damage_target(device, queue, armed_rects, target);
        let mut d = lock(&self.damage);
        if let Some((runs, layers)) = culled { (d.runs, d.layers_reached) = (Some(runs), layers); }
        d.record_armed_prefix(instances);
    }

    fn cached_by_paint<T: Clone>(
        &self,
        key: PaintKey,
        slot: fn(&mut DamageState) -> &mut PaintCache<T>,
        build: impl FnOnce() -> T,
    ) -> T {
        if let Some((_, value)) = slot(&mut lock(&self.damage)).as_ref().filter(|c| c.0 == key) {
            return value.clone();
        }
        let value = build();
        *slot(&mut lock(&self.damage)) = Some((key, value.clone()));
        value
    }

    fn arm_culled<C: std::borrow::Borrow<Cull>, R>(
        &mut self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        target: DamageTarget,
        plan: impl FnOnce(&Self) -> Result<(C, R), &'static str>,
    ) -> Result<R, &'static str> {
        if !supports_clear(target.clear) { return Err("clear"); }
        if IS_APPLE_SILICON_TBDR && RetainedSpec::exceeds_apple_tbdr_cap_for(target.size, target.format) { self.arm_damage_target(device, queue, &[], target); return Err("apple tbdr size"); }
        let (cull, out) = plan(self)?;
        let (draw, runs, layers) = cull.borrow();
        self.arm_damage_target(device, queue, draw, target);
        let mut d = lock(&self.damage);
        (d.runs, d.layers_reached, d.loop_armed) = (Some(std::sync::Arc::clone(runs)), *layers, true);
        Ok(out)
    }

    /// A loop-only frame (`runtime/paint/cycle.rs`): only the instances at `slots` changed since
    /// the frame the kept texture holds, and only in colour. Arms the rectangles they draw in,
    /// each with only the instances whose quads reach it (what the rest drew there stays as
    /// drawn). `Err` says why this frame draws whole.
    #[cfg_attr(not(target_arch = "wasm32"), allow(dead_code))]
    #[allow(clippy::too_many_arguments)]
    pub fn arm_cycle(&mut self, device: &wgpu::Device, queue: &wgpu::Queue, paint: u64, instances: &[Instance], slots: &[u32], clear: [f32; 4], size: (u32, u32), format: wgpu::TextureFormat, copy_dst: bool) -> Result<(), &'static str> {
        self.arm_culled(device, queue, DamageTarget { clear, size, format, copy_dst }, |this| {
            if slots.is_empty() { return Err("no slots"); }
            let compositor = this.armed_for_compositor();
            this.check_cycle_slots(compositor, slots, instances)?;
            let cull = this.cached_by_paint((paint, size), |d| &mut d.cycle, || cycle_cull(instances, slots, size).map(std::sync::Arc::new))?;
            this.check_u32_rects_in_place(compositor, &cull.0, size, hazards::min_slot(slots))?;
            Ok((cull, ()))
        })?;
        lock(&self.damage).record_armed_prefix(instances);
        Ok(())
    }

    /// A window's loop-only frame (`Runtime::loop_step`): only the instances at `patched`
    /// (ascending) changed since the frame the kept texture and the instance buffer hold, both
    /// paint `paint`'s. Arms the pixels they drew on and draw on now, each with only the instances
    /// that reach it (what the rest drew there stays as drawn). Returns those rectangles (x0, y0,
    /// x1, y1) to present, or why this frame draws whole.
    #[cfg(not(target_arch = "wasm32"))]
    #[allow(clippy::too_many_arguments)]
    pub fn arm_loop(&mut self, device: &wgpu::Device, queue: &wgpu::Queue, paint: u64, instances: &[Instance], patched: &[u32], clear: [f32; 4], size: (u32, u32), format: wgpu::TextureFormat, copy_dst: bool) -> Result<Vec<[i32; 4]>, &'static str> {
        let target = DamageTarget { clear, size, format, copy_dst };
        if !supports_clear(clear) { return Err("clear"); }
        if IS_APPLE_SILICON_TBDR && RetainedSpec::exceeds_apple_tbdr_cap_for(size, format) { self.arm_damage_target(device, queue, &[], target); return Err("apple tbdr size"); }
        let compositor = self.armed_for_compositor();
        self.non_spatial_in_place(compositor)?;
        let held = self.held_instances(paint, instances.len()).ok_or("buffer")?;
        // Only what differs from what the buffer holds, which is what the last frame drew (a
        // frame that missed its drawable uploaded nothing): a stepped spinner's dots between their
        // steps, while the shine drives frames, aren't redrawn; a dot a missed frame stepped is.
        let patched: Vec<u32> = patched.iter().copied()
            .filter(|&i| bytemuck::bytes_of(&held[i as usize]) != bytemuck::bytes_of(&instances[i as usize]))
            .collect();
        if patched.iter().any(|&i| { let (a, b) = (&held[i as usize], &instances[i as usize]); a.rect != b.rect || a.clip != b.clip }) {
            lock(&self.damage).loop_units = None;
        }
        hazards::check_patched_slots(&patched, instances, Some(held), &self.layers.hazards)?;
        let (w, h) = (size.0 as i32, size.1 as i32);
        let mut rects = gather_bounds(
            patched.iter().flat_map(|&i| [patched_bounds(held, i as usize, w, h), patched_bounds(instances, i as usize, w, h)]),
            size,
        );
        // Nothing on screen changed: one pixel keeps the present, which DWM composes again as is.
        if rects.is_empty() { rects.push([0, 0, 1, 1]); }
        let rect_count = rects.len().min(MAX_RECTS);
        self.check_i32_rects_in_place(compositor, &rects[..rect_count], size, Some(hazards::min_slot(&patched).unwrap_or(usize::MAX)))?;
        let units = self.cached_by_paint((paint, size), |d| &mut d.loop_units, || units(instances, size).map(std::sync::Arc::new))?;
        let mut draw = [[0u32; 4]; MAX_RECTS];
        for (dst, r) in draw[..rect_count].iter_mut().zip(&rects) { *dst = rect_to_u32(r); }
        let (runs, layers) = {
            let mut guard = lock(&self.damage);
            let d = &mut *guard;
            d.scratch.cull_into(&mut d.runs, instances, &units, &rects[..rect_count], &patched)
        };
        self.arm_damage_target(device, queue, &draw[..rect_count], target);
        { let mut d = lock(&self.damage); (d.runs, d.layers_reached, d.loop_armed) = (Some(runs), layers, true); d.record_armed_prefix(instances); }
        if super::pixel_check::on() { self.pixel_check_arm(device, size, format); }
        Ok(rects)
    }

    /// The armed frame redraws its rectangles over a current kept frame, and no layer is among
    /// what it draws there: `prepare` leaves the layers as the last frame planned and drew them.
    pub fn cycle_leaves_layers(&self) -> bool {
        let d = lock(&self.damage);
        d.loop_armed && !d.armed.is_empty() && d.runs.as_ref().is_some_and(|r| !r.is_empty()) && !d.layers_reached && d.retained.is_current()
    }

    /// After every frame: whether it redrew only the armed rectangles, or why not. A frame that
    /// drew any other way leaves the kept frame behind.
    pub fn damage_drawn(&self) -> Drawn {
        let mut d = lock(&self.damage);
        d.armed.clear(); d.loop_armed = false; d.hazard_scratch.reset_armed();
        #[cfg(not(target_arch = "wasm32"))]
        let stale = {
            d.looped = false;
            // The check may wait on the GPU to resolve: not while the damage state is locked.
            let pixel = d.pixel.take();
            drop(d);
            let pixel = pixel.map(|mut c| { c.frame_ended(); c });
            d = lock(&self.damage);
            match pixel {
                Some(c) if d.pixel.is_none() => { d.pixel = Some(c); None }
                other => other,
            }
        };
        let slots = std::mem::replace(&mut d.slots, Slots::Off);
        let drawn = d.drawn.take().unwrap_or(Err("not armed"));
        let retired = if drawn.is_err() {
            d.retained.step(RetainedEvent::DrawFailedOrUnarmed).1
        } else {
            None
        };
        #[cfg(not(target_arch = "wasm32"))]
        d.present_baseline.finish_frame(
            drawn.is_ok() && self.in_place_besides_effects().is_ok(),
            drawn == Err("effect") && slots != Slots::Off && self.in_place_besides_effects().is_ok(),
        );
        #[cfg(target_arch = "wasm32")]
        let _ = slots;
        drop(d);
        drop(retired);
        #[cfg(not(target_arch = "wasm32"))]
        drop(stale);
        drawn
    }

    /// Disarms any pending partial-damage rectangles before encoding a forced whole-frame draw
    /// (such as Win32 drag-resize into a shared target) without advancing `RetainedState::Behind`
    /// frame expiry — the completed frame still reports once via [`Self::damage_drawn`].
    #[cfg(any(target_os = "windows", any(test, feature = "test-hooks")))]
    pub fn disarm_damage(&self) {
        let mut d = lock(&self.damage);
        d.armed.clear();
        d.loop_armed = false;
        d.hazard_scratch.reset_armed();
        let old_runs = d.runs.take();
        d.scratch.stash_runs(old_runs);
        d.layers_reached = false;
        d.drawn = None;
        d.slots = Slots::Off;
        #[cfg(not(target_arch = "wasm32"))]
        {
            d.looped = false;
        }
    }

    /// Whether the frame about to be armed is an opted-in compositor's, set every frame before arming.
    #[cfg(any(any(test, feature = "test-hooks"), not(target_arch = "wasm32")))]
    pub fn arm_for_compositor(&self, on: bool) {
        lock(&self.damage).slots = if on { Slots::Armed } else { Slots::Off };
    }

    /// This frame's effect slots paint what they painted in the last (`Frame::effects_unchanged`);
    /// nothing unless it's an opted-in compositor's frame.
    pub fn effects_unchanged(&self) {
        let mut d = lock(&self.damage);
        if d.slots == Slots::Armed { d.slots = Slots::Unchanged; }
    }

    /// Whether the armed frame is an opted-in compositor's (`arm_for_compositor`).
    pub fn armed_for_compositor(&self) -> bool {
        lock(&self.damage).slots != Slots::Off
    }

    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    fn in_place_besides_effects(&self) -> Result<(), &'static str> {
        if self.has_backdrop_blur() { return Err("backdrop blur"); }
        if !self.layers.in_place() { return Err("layer"); }
        if self.surfaces.as_ref().is_some_and(|s| !s.draws_nothing()) { return Err("surface"); }
        Ok(())
    }

    /// Whether this frame can redraw only part of its target: nothing draws there but its own
    /// instances (no turned or blurred layer, effect slot, backdrop blur or native surface moves
    /// pixels the instances don't say). With `slots`, effect slots may draw there
    /// too: their hook paints what it painted in the last frame (`Compositor::partial_frames`),
    /// unless one asks for a backdrop, which needs the whole target up to it.
    pub fn redraws_in_place(&self, slots: bool) -> Result<(), &'static str> {
        let backdrop = |i: &Instance| i.kind() == Some(Kind::BackdropBlur) || i.params[0] != 0.0;
        if !self.effects.is_empty() && !(slots && !self.effects.iter().any(|(_, i)| backdrop(i))) { return Err("effect"); }
        self.in_place_besides_effects()
    }

    /// Whether a whole-frame GPU fallback (`Err("effect")`) caused solely by `El::effect_backdrop(true)`
    /// slots may still present only `present` dirty rects (`Present1` / `VK_KHR_incremental_present`)
    /// because every backdrop slot lies inside a `present` rect. Must be called before
    /// `damage_drawn()` clears per-frame slot state.
    #[cfg(not(target_arch = "wasm32"))]
    pub fn can_present_whole_as_partial(&self, present: &[[i32; 4]], size: (u32, u32)) -> bool {
        let d = lock(&self.damage);
        let ready = d.drawn == Some(Err("effect"))
            && d.slots == Slots::Unchanged
            && d.present_baseline.can_present_partial();
        drop(d);
        ready
            && self.in_place_besides_effects().is_ok()
            && backdrop_effects_fit_present(&self.effects, present, size)
    }

    /// Rectangles are armed for the next `draw` (asked before it looks up its target's texture).
    pub fn armed(&self) -> bool {
        !lock(&self.damage).armed.is_empty()
    }

    /// `draw`'s part, when armed: redraws the armed rectangles into the kept frame (all of it
    /// when it's behind) and copies or blits it to `dst_view`. False when `draw` should draw whole.
    pub fn draw_armed(&self, encoder: &mut wgpu::CommandEncoder, dst_view: &wgpu::TextureView) -> bool {
        self.draw_armed_with(encoder, dst_view, None)
    }

    /// `draw_armed` for `draw_with` (`hook`, cleared to `clear`): an opted-in compositor's
    /// effect slots that paint what they painted in the last frame are drawn by `hook` where they
    /// reach an armed rectangle, and left as kept elsewhere. The damage state isn't locked while
    /// anything is drawn: `hook` may use the renderer.
    pub fn draw_armed_with(&self, encoder: &mut wgpu::CommandEncoder, dst_view: &wgpu::TextureView, hook: Option<(&mut EffectBackdropHook<'_>, [f32; 4])>) -> bool {
        let (hook, asked) = match hook { Some((hook, clear)) => (Some(hook), Some(clear)), None => (None, None) };
        let mut none = |_: EffectPhase<'_, '_>, _: &EffectSite<'_>| {};
        let slots = hook.is_some();
        let hook: &mut EffectBackdropHook<'_> = match hook { Some(hook) => hook, None => &mut none };
        let dst = dst_view.texture();
        let mut guard = lock(&self.damage);
        let d = &mut *guard;
        #[cfg(not(target_arch = "wasm32"))]
        let looped = std::mem::take(&mut d.looped);
        if d.armed.is_empty() { return false; }
        if !supports_clear(d.clear) {
            d.armed.clear(); d.loop_armed = false;
            d.drawn = Some(Err("clear"));
            return false;
        }
        // A clear other than the armed one: the kept frame was drawn on another ground.
        if asked.is_some_and(|c| c != d.clear) {
            d.drawn = Some(Err("clear"));
            return false;
        }
        #[cfg(not(target_arch = "wasm32"))]
        if slots && d.retained.target_size() == Some((dst.width(), dst.height())) {
            d.present_baseline.mark_hooked();
        }
        if let Err(why) = self.check_armed_in_place(d, slots && d.slots == Slots::Unchanged, dst) {
            d.drawn = Some(Err(why));
            return false;
        }
        let rect_count = d.armed.len().min(MAX_RECTS);
        let mut rects_buf = [[0u32; 4]; MAX_RECTS];
        rects_buf[..rect_count].copy_from_slice(&d.armed[..rect_count]);
        d.armed.clear(); d.loop_armed = false;
        let rects = &rects_buf[..rect_count];
        let runs = d.runs.take();
        let layers_reached = d.layers_reached;
        let clear = d.clear;
        // First eligible partial-damage frame draws whole directly to `dst_view` without
        // allocating `"last frame"`, avoiding full-viewport VRAM on sparse boot/whole bursts.
        if let Some(spec) = d.retained.priming_spec() {
            if (dst.width(), dst.height()) != spec.size {
                d.scratch.stash_runs(runs);
                d.drawn = Some(Err("size"));
                return false;
            }
            drop(guard);
            if slots {
                self.encode_layers_with_backdrop(encoder, hook);
                let clear = wgpu::Color { r: clear[0] as f64, g: clear[1] as f64, b: clear[2] as f64, a: clear[3] as f64 };
                self.draw_target_range_with(encoder, dst_view, self.format, wgpu::LoadOp::Clear(clear), 0..self.count, hook);
            } else {
                self.draw_timed(encoder, dst_view, clear, None);
            }
            let mut d = lock(&self.damage);
            d.retained.step(RetainedEvent::FinishDraw);
            d.scratch.stash_runs(runs);
            d.drawn = Some(Ok(KeptDraw::Whole));
            return true;
        }
        let partial = d.retained.is_current();
        let clear_transparent = clear == [0.0; 4];
        let clear_pipeline = if partial && clear_transparent {
            let Some(clear) = d.clear_transparent.as_ref().filter(|c| c.format == self.format) else {
                d.scratch.stash_runs(runs);
                d.drawn = Some(Err("clear"));
                return false;
            };
            Some(clear.pipeline.clone())
        } else {
            None
        };
        let can_copy = d.use_copy && dst.usage().contains(wgpu::TextureUsages::COPY_DST)
            && d.retained.as_allocated().is_some_and(|k| k.texture.usage().contains(wgpu::TextureUsages::COPY_SRC));
        let can_blit = !can_copy
            && d.blit.as_ref().is_some_and(|b| b.format == self.format)
            && d.retained.as_allocated().is_some_and(|k| k.blit_bind.is_some());
        if !can_copy && !can_blit {
            d.scratch.stash_runs(runs);
            d.drawn = Some(Err("no copy or blit"));
            return false;
        }
        let blit_pipeline = can_blit.then(|| d.blit.as_ref().expect("checked").pipeline.clone());
        let quads = if !partial || clear_transparent {
            None
        } else {
            let Some(quads) = self.clear_quad.get() else { d.scratch.stash_runs(runs); return false };
            Some(quads)
        };
        let Some(kept) = d.retained.as_allocated() else { d.scratch.stash_runs(runs); return false };
        if (dst.width(), dst.height()) != (kept.texture.width(), kept.texture.height()) {
            d.scratch.stash_runs(runs);
            d.drawn = Some(Err("size"));
            return false;
        }
        let (kept_texture, kept_view, blit_bind) = (kept.texture.clone(), kept.view.clone(), kept.blit_bind.clone());
        let cached_blur_epoch = if partial { kept.hazards.pyramid_epoch } else { None };
        let blur_epoch_before = (!partial).then(|| self.backdrop_blur_pyramid_epoch());
        // Behind until it's drawn: a frame that panics drawing leaves the next to draw whole.
        d.retained.step(RetainedEvent::BeginDraw);
        #[cfg(not(target_arch = "wasm32"))]
        let mut pixel = if looped && partial { d.pixel.take() } else { None };
        drop(guard);
        if partial {
            // No layer reaches the rectangles: their targets aren't drawn from, nor made again.
            // The uploads go into this encoder ahead of the pass either way (`encode_layers_timed`
            // flushes them too), not in a submission of their own: a submit costs the CPU about as
            // much as the rest of a loop-only frame.
            if runs.as_ref().is_none_or(|r| r.is_empty()) || layers_reached || self.layers.has_pending_cache_renders() {
                self.encode_layers_timed(encoder, None, hook);
            } else {
                self.flush_uploads(encoder);
            }
            self.submit_uploads();
            let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("frame (damage)"),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: &kept_view,
                    depth_slice: None,
                    resolve_target: None,
                    ops: wgpu::Operations { load: wgpu::LoadOp::Load, store: wgpu::StoreOp::Store },
                })],
                depth_stencil_attachment: None,
                timestamp_writes: None,
                occlusion_query_set: None,
                multiview_mask: None,
            });
            let size = [dst.width(), dst.height()];
            // frame-profile, `RUNE_LOOP_CHECK_SPOIL=1`: a loop-only frame skips its redraw, so the kept
            // picture goes stale and `RUNE_LOOP_CHECK=2` must find it (its failing row).
            #[cfg(all(not(target_arch = "wasm32"), feature = "frame-profile"))]
            let spoil = looped && super::pixel_check::spoiled();
            #[cfg(not(all(not(target_arch = "wasm32"), feature = "frame-profile")))]
            let spoil = false;
            let opaque = clear[3] == 1.0 && !(slots && self.effects.iter().any(|(_, i)| i.kind() != Some(Kind::BackdropBlur)));
            for (n, &rect) in rects.iter().enumerate().filter(|_| !spoil) {
                let [x, y, w, h] = rect;
                pass.set_scissor_rect(x, y, w, h);
                if let Some(clear_pipeline) = &clear_pipeline {
                    pass.set_pipeline(clear_pipeline);
                    pass.draw(0..3, 0..1);
                } else {
                    pass.set_pipeline(self.draw_pipeline(self.format, None));
                    pass.set_bind_group(0, &self.bind_group, &[]);
                    pass.set_vertex_buffer(0, quads.expect("checked").slice(..));
                    pass.draw(0..4, n as u32..n as u32 + 1);
                }
                let mut active = ActivePass::borrowed_within(&mut pass, rect)
                    .with_opaque(opaque)
                    .with_cached_blur_epoch(cached_blur_epoch);
                active.set_scissor(None, size);
                match runs.as_deref().and_then(|r| r.get(n)) {
                    // Only what reaches the rectangle (`arm_cycle`): none of the rest draws there.
                    Some(runs) => for run in runs { self.draw_layer_range(&mut active, self.format, run.clone(), None, hook); },
                    None => self.draw_layer_range(&mut active, self.format, 0..self.count, None, hook),
                }
            }
        } else {
            // Behind: this frame draws whole, into the kept frame (a compositor's as its `draw_with` would).
            if slots {
                self.encode_layers_with_backdrop(encoder, hook);
                let clear = wgpu::Color { r: clear[0] as f64, g: clear[1] as f64, b: clear[2] as f64, a: clear[3] as f64 };
                self.draw_target_range_with(encoder, &kept_view, self.format, wgpu::LoadOp::Clear(clear), 0..self.count, hook);
            } else {
                self.draw_timed(encoder, &kept_view, clear, None);
            }
        }
        // `RUNE_LOOP_CHECK=2`: this loop-only frame's picture, and the whole frame's beside it.
        #[cfg(not(target_arch = "wasm32"))]
        if let Some(c) = pixel.as_mut() { self.pixel_check_encode(encoder, c, &kept_texture, clear, rects, slots.then_some(&mut *hook)); }
        if can_copy {
            let whole = wgpu::Extent3d { width: dst.width(), height: dst.height(), depth_or_array_layers: 1 };
            encoder.copy_texture_to_texture(kept_texture.as_image_copy(), dst.as_image_copy(), whole);
        } else {
            let pipeline = blit_pipeline.as_ref().expect("checked");
            let bind = blit_bind.as_ref().expect("checked");
            let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("damage blit"),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: dst_view,
                    depth_slice: None,
                    resolve_target: None,
                    ops: wgpu::Operations {
                        load: wgpu::LoadOp::Clear(wgpu::Color::TRANSPARENT),
                        store: wgpu::StoreOp::Store,
                    },
                })],
                depth_stencil_attachment: None,
                timestamp_writes: None,
                occlusion_query_set: None,
                multiview_mask: None,
            });
            pass.set_pipeline(pipeline);
            pass.set_bind_group(0, bind, &[]);
            pass.draw(0..3, 0..1);
        }
        let mut d = lock(&self.damage);
        d.retained.step(RetainedEvent::FinishDraw);
        if let Some(before) = blur_epoch_before
            && let Some((k, true)) = d.retained.as_allocated_mut()
        {
            let after = self.backdrop_blur_pyramid_epoch();
            k.hazards.pyramid_epoch = if after != before { after } else { None };
            k.hazards.pyramid_dirty_from = usize::MAX;
        }
        d.scratch.stash_runs(runs);
        #[cfg(not(target_arch = "wasm32"))]
        if pixel.is_some() { d.pixel = pixel; }
        d.last_restore.record(can_copy);
        d.drawn = Some(Ok(if partial { KeptDraw::Partial } else { KeptDraw::Whole }));
        true
    }
}
