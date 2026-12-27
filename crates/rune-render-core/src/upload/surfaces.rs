//! Native surface pipeline preparation, external texture import, and instance batching.

use crate::*;

/// Frame-level native-surface damage summary computed after [`Renderer::prepare_surfaces`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SurfaceDamagePlan {
    /// Zero native surfaces changed, appeared, disappeared, or require hole punching.
    Unchanged,
    /// Non-punched native surface(s) changed within in-place scopes (`[x0, y0, x1, y1]` each).
    Rects(Vec<[u32; 4]>),
    /// Punched surface, pending surface pipeline build, global surface blend change, or a changed
    /// surface enclosed by a non-in-place (`blur`/`turn`/`shader`/`mask`/`El::cache`) layer.
    Whole,
}

#[cfg(feature = "media")]
#[inline]
fn layer_is_plain_in_place(inst: &Instance) -> bool {
    inst.params[2].is_finite()
        && inst.params[2] <= 0.0
        && inst.border[1].is_finite()
        && inst.border[1] == 0.0
        && inst.params[3] == 0.0
        && !inst.is_affine_layer()
        && !inst.is_perspective_layer()
        && inst.clip.iter().all(|v| !v.is_nan())
}

#[cfg(feature = "media")]
#[inline]
fn fnv1a_mix(mut h: u64, bytes: &[u8]) -> u64 {
    for &b in bytes {
        h ^= u64::from(b);
        h = h.wrapping_mul(0x100000001b3);
    }
    h
}

/// Inline capacity for per-frame native-surface scope sorting, output, and layer-stack scratch.
#[cfg(feature = "media")]
const INLINE_SURFACE_SCOPES: usize = 16;

/// Computes `(enclosing_layer_scope_sig, all_enclosing_layers_plain_in_place)` for each prepared
/// surface draw (`0..surface_befores.len()`) in a single pass over `instances`, returning `None`
/// if `Kind::Layer` / `Kind::LayerEnd` scopes are unbalanced or any `before_instance` is out of
/// bounds.
#[cfg(feature = "media")]
fn compute_surface_scopes(
    instances: &[Instance],
    surface_befores: &[u32],
) -> Option<rune_core::SmallVec<(u64, bool), INLINE_SURFACE_SCOPES>> {
    if surface_befores.is_empty() {
        return Some(rune_core::SmallVec::new());
    }
    let len_u32 = u32::try_from(instances.len()).ok()?;
    if surface_befores.iter().any(|&b| b > len_u32) {
        return None;
    }
    let mut order: rune_core::SmallVec<(u32, usize), INLINE_SURFACE_SCOPES> = surface_befores
        .iter()
        .copied()
        .enumerate()
        .map(|(i, b)| (b, i))
        .collect();
    rune_core::sort::small_sort_unstable_by(order.as_mut_slice(), |a, b| a.0 < b.0);

    let mut out: rune_core::SmallVec<(u64, bool), INLINE_SURFACE_SCOPES> =
        std::iter::repeat_n((0u64, true), surface_befores.len()).collect();
    let mut stack: rune_core::SmallVec<(u64, bool), INLINE_SURFACE_SCOPES> =
        rune_core::SmallVec::new();
    let mut cursor = 0usize;

    for (idx, inst) in instances.iter().enumerate() {
        let pos = idx as u32;
        let current = stack.last().copied().unwrap_or((0, true));
        while let Some(&(b, draw_idx)) = order.get(cursor) {
            if b > pos {
                break;
            }
            out[draw_idx] = current;
            cursor += 1;
        }
        match inst.kind() {
            Some(Kind::Layer) => {
                let (parent_sig, parent_plain) = current;
                let base = if parent_sig == 0 {
                    0xcbf29ce484222325
                } else {
                    parent_sig
                };
                let sig = fnv1a_mix(
                    fnv1a_mix(base, &pos.to_le_bytes()),
                    bytemuck::bytes_of(inst),
                ) | 1;
                let plain = parent_plain && layer_is_plain_in_place(inst);
                stack.push((sig, plain));
            }
            Some(Kind::LayerEnd) => {
                stack.pop()?;
            }
            _ => {}
        }
    }
    if !stack.is_empty() {
        return None;
    }
    while let Some(&(_, draw_idx)) = order.get(cursor) {
        out[draw_idx] = (0, true);
        cursor += 1;
    }
    Some(out)
}

#[cfg(feature = "media")]
fn changed_surfaces_in_plain_scopes(instances: &[Instance], changed_befores: &[u32]) -> bool {
    if changed_befores.is_empty() {
        return true;
    }
    let mut depth = 0usize;
    let mut unsafe_depth: Option<usize> = None;
    let mut cursor = 0usize;
    for (idx, inst) in instances.iter().enumerate() {
        let pos = idx as u32;
        while let Some(&b) = changed_befores.get(cursor) {
            if b > pos {
                break;
            }
            if b == pos && unsafe_depth.is_some() {
                return false;
            }
            cursor += 1;
        }
        match inst.kind() {
            Some(Kind::Layer) => {
                if unsafe_depth.is_none() && !layer_is_plain_in_place(inst) {
                    unsafe_depth = Some(depth);
                }
                depth += 1;
            }
            Some(Kind::LayerEnd) => {
                let Some(next_depth) = depth.checked_sub(1) else {
                    return false;
                };
                depth = next_depth;
                if unsafe_depth == Some(depth) {
                    unsafe_depth = None;
                }
            }
            _ => {}
        }
    }
    if depth != 0 {
        return false;
    }
    while let Some(&b) = changed_befores.get(cursor) {
        if b > instances.len() as u32 || unsafe_depth.is_some() {
            return false;
        }
        cursor += 1;
    }
    true
}

/// Clamps non-finite or `< 1.0` display EDR headroom multipliers to SDR (`1.0`).
#[inline]
pub(crate) fn sanitize_edr_headroom(h: f32) -> f32 {
    if h.is_finite() && h >= 1.0 { h } else { 1.0 }
}

/// Effective EDR headroom for `format`: sanitized `h` on linear float targets, else `1.0` (SDR).
#[cfg(feature = "media")]
#[inline]
pub(crate) fn edr_headroom_for_target(format: rune_gpu::TextureFormat, srgb_blend: bool, h: f32) -> f32 {
    if !srgb_blend && matches!(format, rune_gpu::TextureFormat::Rgba16Float | rune_gpu::TextureFormat::Rgba32Float) { sanitize_edr_headroom(h) } else { 1.0 }
}

impl Renderer {
    /// Sets the active display EDR headroom (`>= 1.0`; non-finite or `< 1.0` clamps to `1.0`).
    #[inline]
    pub fn set_edr_headroom(&mut self, headroom: f32) {
        let clean = sanitize_edr_headroom(headroom);
        self.uploads.edr_headroom = clean;
        #[cfg(feature = "media")]
        if let Some(s) = &mut self.surfaces { s.set_edr_headroom(clean); }
    }

    /// Configured display EDR headroom multiplier (`>= 1.0`, default `1.0`).
    #[inline]
    pub fn edr_headroom(&self) -> f32 { self.uploads.edr_headroom }

    /// Trims idle platform copy pools and standby `ByteFrame` ring slots on native-surface caches.
    pub fn trim_unused_surfaces(&mut self) {
        #[cfg(feature = "media")]
        {
            if let Some(s) = &mut self.surfaces {
                s.trim_unused();
            }
            if let Some(importer) = &mut self.surface_importer {
                importer.trim_unused();
            }
        }
    }
    /// Enables or disables recording visible `(surface_id, frame_id)` draws for the upcoming
    /// frame, clearing any previously recorded or uncommitted samples.
    #[inline]
    pub fn set_collect_sampled_surfaces(&mut self, enabled: bool) {
        #[cfg(feature = "media")]
        {
            self.uploads.collect_sampled_surfaces = enabled;
            if let Some(s) = &self.surfaces {
                s.set_collect_sampled_surfaces(enabled);
            }
        }
        #[cfg(not(feature = "media"))]
        let _ = enabled;
    }

    /// Replaces `out` with the deduplicated `(surface_id, frame_id)` pairs actually encoded by
    /// visible `El::native_surface` draws on the most recently submitted frame, in first-drawn
    /// order across any intermediate surface preparations.
    ///
    /// Callers should invoke this only when an encoded-frame hook or active gated observation
    /// consumer is subscribed.
    #[inline]
    pub fn collect_sampled_surfaces(
        &self,
        out: &mut Vec<rune_core::hosted_surface::SampledSurfaceFrame>,
    ) {
        #[cfg(feature = "media")]
        if let Some(s) = &self.surfaces {
            s.collect_sampled_surfaces(out);
        } else {
            out.clear();
        }
        #[cfg(not(feature = "media"))]
        out.clear();
    }

    #[inline]
    pub(crate) fn has_active_surfaces(&self) -> bool {
        #[cfg(feature = "media")]
        {
            self.surfaces.as_ref().is_some_and(|s| !s.draws_nothing())
        }
        #[cfg(not(feature = "media"))]
        {
            false
        }
    }

    #[inline]
    pub(crate) fn has_any_surfaces(&self) -> bool {
        #[cfg(feature = "media")]
        {
            self.surfaces.as_ref().is_some_and(|s| s.len() > 0)
        }
        #[cfg(not(feature = "media"))]
        {
            false
        }
    }

    /// A window's or overlay's first native surface: its renderer's pipelines (the window's own
    /// format and every other target format already registered in `self.extra`) compile on a
    /// thread of their own, and `done` runs once all of them are ready (the window's live wake,
    /// so the next frame draws it). Until then `prepare_surfaces` draws no surface: a clip that's
    /// opening has no picture yet anyway. Without this call, `prepare_surfaces` compiles in place.
    #[cfg(feature = "media")]
    #[inline]
    pub fn build_surfaces(
        &mut self,
        device: &rune_gpu::Device,
        draws: &[crate::PaintSurfaceDraw],
        done: impl FnOnce() + Send + 'static,
    ) {
        self.build_surfaces_generic(device, draws, done);
    }

    /// Generic counterpart to [`Self::build_surfaces`] for callers supplying custom
    /// `SurfaceDraw<S>` handles.
    #[cfg(feature = "media")]
    #[doc(hidden)]
    pub fn build_surfaces_generic<S: rune_image::place::SurfaceRevision>(
        &mut self,
        device: &rune_gpu::Device,
        draws: &[rune_image::place::SurfaceDraw<S>],
        done: impl FnOnce() + Send + 'static,
    ) {
        if !draws.iter().any(|d| d.surface.has_latest_frame())
            || self.surfaces.is_some()
            || self.surfaces_building.is_some()
        {
            return;
        }
        let Some(hooks) = crate::surface_hooks::surface_backend_hooks() else {
            return;
        };
        let mut extra = Vec::new();
        for &(format, _) in &self.extra {
            if format != self.format && !extra.contains(&format) {
                extra.push(format);
            }
        }
        self.surfaces_building =
            Some((hooks.build_renderer)(device, self.format, &extra, Box::new(done)));
    }

    /// Whether the native-surface pipeline is still compiling (`build_surfaces`), so the frame
    /// skipped drawing surfaces and must not be recorded as a presented resting frame.
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    pub fn surfaces_pending(&self) -> bool {
        #[cfg(feature = "media")]
        {
            self.surfaces.is_none() && self.surfaces_building.is_some()
        }
        #[cfg(not(feature = "media"))]
        {
            false
        }
    }

    /// Whether any custom `El::shader` pipeline for a visible element is still compiling off the
    /// UI thread, so the frame drew unshaded and must not settle `Presented` until the wake fires.
    #[cfg_attr(
        any(target_arch = "wasm32", target_os = "android", target_os = "ios"),
        allow(dead_code)
    )]
    pub fn element_shaders_pending(&self) -> bool {
        self.layers
            .element_shaders
            .as_ref()
            .is_some_and(crate::element_shader::Cache::checking)
    }

    /// Whether any background pipeline compilation (surfaces, `El::shader`, or LCD) caused
    /// this frame to draw a fallback and must keep `Presented` invalidated until redraw.
    #[cfg_attr(
        any(target_arch = "wasm32", target_os = "android", target_os = "ios"),
        allow(dead_code)
    )]
    pub fn async_pipelines_pending(&self) -> bool {
        self.surfaces_pending() || self.element_shaders_pending() || self.lcd.is_building()
    }

    /// Punches these native surfaces' places out of the window's pixels from the next
    /// `prepare_surfaces` on, for clips shown on their own layer underneath (Windows).
    #[cfg(target_os = "windows")]
    pub fn set_punched_surfaces(&mut self, keys: Vec<usize>) {
        #[cfg(feature = "media")]
        {
            self.surface_content_gen = self.surface_content_gen.wrapping_add(1);
            if let Some(blur) = &mut self.backdrop_blur {
                blur.invalidate_prefix_sig();
            }
            if let Some(s) = &mut self.surfaces {
                s.set_punched(keys);
            }
        }
        #[cfg(not(feature = "media"))]
        let _ = keys;
    }

    /// The punch pipeline has compiled (`set_punched_surfaces`).
    #[cfg(all(target_os = "windows", feature = "media"))]
    pub fn surface_punch_ready(&mut self) -> bool {
        let format = self.format; self.surfaces.as_mut().is_some_and(|s| { s.set_target_format(format); s.punch_ready() })
    }

    /// Whether the last frame drew surface `key` inside an isolated layer; None when it didn't
    /// draw it.
    #[cfg(all(target_os = "windows", feature = "media"))]
    pub fn surface_drew_isolated(&self, key: usize) -> Option<bool> {
        self.surfaces.as_ref().and_then(|s| s.drew_isolated(key))
    }

    #[cfg(feature = "media")]
    #[inline]
    pub fn prepare_surfaces(
        &mut self,
        device: &rune_gpu::Device,
        queue: &rune_gpu::Queue,
        draws: &[crate::PaintSurfaceDraw],
        viewport: (u32, u32),
    ) {
        self.prepare_surfaces_generic(device, queue, draws, viewport);
    }

    /// Generic counterpart to [`Self::prepare_surfaces`] for callers supplying custom
    /// `SurfaceDraw<S>` handles (such as [`crate::ScaledPaint`]).
    #[cfg(feature = "media")]
    #[doc(hidden)]
    pub fn prepare_surfaces_generic<S: rune_image::place::SurfaceRevision>(
        &mut self, device: &rune_gpu::Device, queue: &rune_gpu::Queue,
        draws: &[rune_image::place::SurfaceDraw<S>], viewport: (u32, u32),
    ) {
        self.prepare_surfaces_for_format_generic(device, queue, draws, viewport, self.format, self.srgb_blend, self.uploads.edr_headroom, false);
    }

    /// Prepares native-surface draws targeting `target_format`, `target_srgb_blend`, and `headroom`.
    #[cfg(feature = "media")]
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn prepare_surfaces_for_format_generic<S: rune_image::place::SurfaceRevision>(
        &mut self, device: &rune_gpu::Device, queue: &rune_gpu::Queue,
        draws: &[rune_image::place::SurfaceDraw<S>], viewport: (u32, u32),
        target_format: rune_gpu::TextureFormat, target_srgb_blend: bool, headroom: f32, wait: bool,
    ) {
        let headroom = edr_headroom_for_target(target_format, target_srgb_blend, headroom);
        let built = self.surfaces_building.as_ref().and_then(|b| {
            if wait && self.surfaces.is_none() { b.wait_finish(device) } else { b.try_finish(device) }
        });
        if built.is_some() {
            self.surfaces_building = None;
            self.surface_content_gen = self.surface_content_gen.wrapping_add(1);
            if let Some(blur) = &mut self.backdrop_blur {
                blur.invalidate_prefix_sig();
            }
        }
        if self.surfaces.is_none() && self.surfaces_building.is_some() {
            return;
        }
        let any_frame = draws.iter().any(|d| d.surface.has_latest_frame());
        if (any_frame || built.is_some()) && self.surfaces.is_none() {
            let surfaces = match built {
                Some(surfaces) => Some(surfaces),
                None => crate::surface_hooks::surface_backend_hooks()
                    .map(|hooks| (hooks.new_renderer)(device, self.format)),
            };
            if let Some(mut surfaces) = surfaces {
                if let Some(importer) = self.surface_importer.take() {
                    surfaces.adopt_importer(importer.into_any());
                }
                surfaces.set_srgb_blend(target_srgb_blend);
                surfaces.set_target_format(target_format);
                surfaces.set_edr_headroom(headroom);
                surfaces.set_staging(self.uploads.staging(device, queue));
                surfaces.set_collect_sampled_surfaces(self.uploads.collect_sampled_surfaces);
                #[cfg(any(test, feature = "test-hooks"))]
                {
                    let mut compiled = u64::from(surfaces.add_format(device, self.format));
                    for &(format, _) in &self.extra {
                        compiled += u64::from(surfaces.add_format(device, format));
                    }
                    self.uploads.surface_format_compiles += compiled;
                }
                #[cfg(not(any(test, feature = "test-hooks")))]
                {
                    surfaces.ensure_format(device, self.format);
                    for &(format, _) in &self.extra {
                        surfaces.ensure_format(device, format);
                    }
                }
                self.surfaces = Some(surfaces);
            }
        }
        let layer_fmt = self.layer_format();
        if let Some(s) = &mut self.surfaces {
            s.set_srgb_blend(target_srgb_blend);
            s.set_target_format(target_format);
            s.set_edr_headroom(headroom);
            #[cfg(any(test, feature = "test-hooks"))]
            if !draws.is_empty() && s.add_format(device, target_format) { self.uploads.surface_format_compiles += 1; }
            #[cfg(not(any(test, feature = "test-hooks")))]
            if !draws.is_empty() { s.ensure_format(device, target_format); }
            if self.layers.additive.is_some() {
                s.add_plus_lighter(device, layer_fmt);
            }
            s.prepare(device, queue, &draws, viewport);
            if !s.changed_before_instances().is_empty() {
                self.surface_content_gen = self.surface_content_gen.wrapping_add(1);
                if let Some(blur) = &mut self.backdrop_blur {
                    blur.invalidate_prefix_sig();
                }
            }
            self.invalidate_layers_for_changed_surfaces();
        } else if let Some(importer) = &mut self.surface_importer {
            importer.prune_stale();
        }
        let occ_before = self.uploads.occlusion.heap_bytes();
        self.uploads.occlusion.sync_surfaces(self.surfaces.as_deref());
        if self.uploads.occlusion.heap_bytes() != occ_before {
            self.uploads.sync_gauge();
        }
        if self.layers.has_materialized_targets() {
            self.position_layer_surfaces(queue);
        }
    }

    #[cfg(feature = "media")]
    fn invalidate_layers_for_changed_surfaces(&mut self) {
        let Some(s) = &self.surfaces else {
            return;
        };
        let changed = s.changed_before_instances();
        if changed.is_empty() {
            return;
        }
        self.layers.invalidate_for_changed_surfaces(changed);
    }

    /// Earliest `before_instance` anchor among any native surfaces that changed, moved, reordered,
    /// changed enclosing layer membership, or disappeared on this frame.
    #[inline]
    pub fn first_changed_surface_before(&self) -> Option<usize> {
        #[cfg(feature = "media")]
        {
            self.surfaces
                .as_ref()
                .and_then(|s| s.changed_before_instances().first().copied())
                .map(|b| b as usize)
        }
        #[cfg(not(feature = "media"))]
        {
            None
        }
    }

    /// Computes localized screen-space damage rectangles for any native surfaces that changed on
    /// this frame, returning [`SurfaceDamagePlan::Unchanged`] when all surfaces are stationary.
    pub fn plan_surface_damage(
        &mut self,
        instances: &[Instance],
        size: (u32, u32),
    ) -> SurfaceDamagePlan {
        #[cfg(not(feature = "media"))]
        {
            let _ = (instances, size);
            SurfaceDamagePlan::Unchanged
        }
        #[cfg(feature = "media")]
        {
            if self.surfaces_pending() {
                return SurfaceDamagePlan::Whole;
            }
            let scope_synced = if let Some(s) = &mut self.surfaces {
                let befores: rune_core::SmallVec<u32, INLINE_SURFACE_SCOPES> =
                    (0..s.len()).map(|i| s.before_instance(i)).collect();
                let Some(scopes) = compute_surface_scopes(instances, &befores) else {
                    return SurfaceDamagePlan::Whole;
                };
                s.sync_enclosing_scopes(&scopes);
                true
            } else {
                false
            };
            if !scope_synced {
                return SurfaceDamagePlan::Unchanged;
            }
            self.invalidate_layers_for_changed_surfaces();
            let Some(s) = &self.surfaces else {
                return SurfaceDamagePlan::Unchanged;
            };
            if s.blocks_in_place() {
                return SurfaceDamagePlan::Whole;
            }
            let active = s.active_damage_rects();
            let removed = s.removed_damage_rects();
            let changed = s.changed_before_instances();
            if active.is_empty() && removed.is_empty() && changed.is_empty() {
                return SurfaceDamagePlan::Unchanged;
            }
            if self.uploads.has_layers && !changed_surfaces_in_plain_scopes(instances, changed) {
                return SurfaceDamagePlan::Whole;
            }
            let mut rects = Vec::with_capacity(active.len() + removed.len());
            for &r in active.iter().chain(removed.iter()) {
                let x0 = r[0].min(size.0);
                let y0 = r[1].min(size.1);
                let x1 = r[2].min(size.0);
                let y1 = r[3].min(size.1);
                if x1 > x0 && y1 > y0 {
                    rects.push([x0, y0, x1, y1]);
                }
            }
            if rects.is_empty() {
                SurfaceDamagePlan::Unchanged
            } else {
                SurfaceDamagePlan::Rects(rects)
            }
        }
    }

    /// Type-erased native-surface import dispatched through [`crate::surface_hooks`].
    #[cfg(feature = "media")]
    #[doc(hidden)]
    pub fn import_surface_erased(
        &mut self,
        device: &rune_gpu::Device,
        queue: &rune_gpu::Queue,
        surface: &(dyn std::any::Any + Send + Sync),
    ) -> Result<Option<Box<dyn std::any::Any>>, String> {
        if let Some(s) = &mut self.surfaces {
            s.import_erased(queue, surface)
        } else if let Some(importer) = &mut self.surface_importer {
            importer.import_erased(queue, surface)
        } else {
            let Some(hooks) = crate::surface_hooks::surface_backend_hooks() else {
                return Ok(None);
            };
            self.surface_importer
                .insert((hooks.new_importer)(device))
                .import_erased(queue, surface)
        }
    }

    /// Splits the instances into runs that bind the same atlas pages, and notes their effects
    /// and whether they hold a layer.
    pub fn batch(&mut self, instances: &[Instance]) {
        batch_tables(
            &mut self.kinds,
            &mut self.image_batches,
            &mut self.effects,
            &mut self.uploads.first_layer,
            instances,
        );
        self.uploads.has_layers = self.uploads.first_layer.is_some();
        self.uploads.batched = true;
        #[cfg(any(test, feature = "test-hooks"))]
        {
            self.uploads.batch_runs += 1;
        }
    }

    /// Incrementally rebatches `instances[first_changed..]` while preserving `kinds`, `effects`,
    /// `image_batches`, and `has_layers` over the unchanged prefix `[0..first_changed)` when the
    /// prior batch tables are valid for `prev_len`. Falls back to [`Self::batch`] otherwise.
    pub fn batch_from(&mut self, first_changed: usize, prev_len: usize, instances: &[Instance]) {
        batch_tables_from(
            &mut self.kinds,
            &mut self.image_batches,
            &mut self.effects,
            &mut self.uploads.first_layer,
            first_changed,
            prev_len,
            instances,
        );
        self.uploads.has_layers = self.uploads.first_layer.is_some();
        self.uploads.batched = true;
        #[cfg(any(test, feature = "test-hooks"))]
        {
            self.uploads.batch_runs += 1;
        }
    }
}

/// Populates `kinds`, `image_batches`, `effects`, and `first_layer` for all of `instances`.
pub(crate) fn batch_tables(
    kinds: &mut Vec<RunKind>,
    image_batches: &mut Vec<(std::ops::Range<u32>, BatchBind)>,
    effects: &mut Vec<(u32, Instance)>,
    first_layer: &mut Option<u32>,
    instances: &[Instance],
) {
    image_batches.clear();
    kinds.clear();
    effects.clear();
    *first_layer = None;
    batch_tables_tail(
        kinds,
        image_batches,
        effects,
        first_layer,
        0,
        instances,
        0,
        BatchBind::Image(0),
    );
}

/// Incrementally updates `kinds`, `image_batches`, `effects`, and `first_layer` from
/// `first_changed..instances.len()`, reusing the unchanged prefix `[0..first_changed)` when prior
/// tables are valid for `prev_len`. Returns `true` when the incremental path ran and `false` on
/// full fallback.
#[allow(clippy::too_many_arguments)]
pub(crate) fn batch_tables_from(
    kinds: &mut Vec<RunKind>,
    image_batches: &mut Vec<(std::ops::Range<u32>, BatchBind)>,
    effects: &mut Vec<(u32, Instance)>,
    first_layer: &mut Option<u32>,
    first_changed: usize,
    prev_len: usize,
    instances: &[Instance],
) -> bool {
    if first_changed == 0
        || first_changed > prev_len
        || first_changed > instances.len()
        || kinds.len() != prev_len
        || image_batches
            .last()
            .is_none_or(|(r, _)| r.end as usize != prev_len)
    {
        batch_tables(kinds, image_batches, effects, first_layer, instances);
        return false;
    }
    let fc_u32 = first_changed as u32;
    let keep_batches = image_batches.partition_point(|(r, _)| r.start < fc_u32);
    if keep_batches == 0 {
        batch_tables(kinds, image_batches, effects, first_layer, instances);
        return false;
    }
    let (start, bind) = {
        let (r, b) = &image_batches[keep_batches - 1];
        (r.start, *b)
    };
    image_batches.truncate(keep_batches - 1);
    kinds.truncate(first_changed);
    let keep_effects = effects.partition_point(|&(at, _)| (at as usize) < first_changed);
    effects.truncate(keep_effects);
    *first_layer = first_layer.filter(|&at| (at as usize) < first_changed);
    batch_tables_tail(
        kinds,
        image_batches,
        effects,
        first_layer,
        first_changed,
        instances,
        start,
        bind,
    );
    true
}

#[allow(clippy::too_many_arguments)]
fn batch_tables_tail(
    kinds: &mut Vec<RunKind>,
    image_batches: &mut Vec<(std::ops::Range<u32>, BatchBind)>,
    effects: &mut Vec<(u32, Instance)>,
    first_layer: &mut Option<u32>,
    from: usize,
    instances: &[Instance],
    mut start: u32,
    mut bind: BatchBind,
) {
    let tail = &instances[from..];
    kinds.reserve(tail.len());
    for (offset, instance) in tail.iter().enumerate() {
        kinds.push(RunKind::of(instance));
        let i = from + offset;
        let Some(kind) = instance.kind() else {
            continue;
        };
        let next_bind = match kind {
            Kind::Rect
            | Kind::Shadow
            | Kind::Inset
            | Kind::Gradient
            | Kind::Segment
            | Kind::Triangle
            | Kind::Dashed
            | Kind::Radial => continue,
            Kind::LayerEnd => match bind {
                BatchBind::Glyph(_) => Some(BatchBind::Image(0)),
                BatchBind::Image(_) => continue,
            },
            Kind::Layer => {
                if first_layer.is_none() {
                    *first_layer = Some(i as u32);
                }
                match bind {
                    BatchBind::Glyph(_) => Some(BatchBind::Image(0)),
                    BatchBind::Image(_) => continue,
                }
            }
            Kind::Effect | Kind::BackdropBlur => {
                effects.push((i as u32, *instance));
                continue;
            }
            Kind::Image => Some(BatchBind::Image(instance.params[0] as usize)),
            Kind::Glyph => {
                let g = instance.params[2] as usize;
                if g == 0 {
                    match bind {
                        BatchBind::Image(_) => None,
                        BatchBind::Glyph(_) => Some(BatchBind::Image(0)),
                    }
                } else {
                    Some(BatchBind::Glyph(g - 1))
                }
            }
        };
        if let Some(next) = next_bind
            && next != bind
        {
            if start < i as u32 {
                image_batches.push((start..i as u32, bind));
            }
            start = i as u32;
            bind = next;
        }
    }
    if start < instances.len() as u32 {
        image_batches.push((start..instances.len() as u32, bind));
    }
}

#[cfg(all(test, not(target_arch = "wasm32"), feature = "media"))]
#[path = "surfaces_tests.rs"]
mod tests;
