//! Native surface pipeline preparation, external texture import, and instance batching.

use crate::*;

impl Renderer {
    #[inline]
    pub(crate) fn has_active_surfaces(&self) -> bool {
        #[cfg(feature = "media")]
        { self.surfaces.as_ref().is_some_and(|s| !s.draws_nothing()) }
        #[cfg(not(feature = "media"))]
        { false }
    }

    #[inline]
    pub(crate) fn has_any_surfaces(&self) -> bool {
        #[cfg(feature = "media")]
        { self.surfaces.as_ref().is_some_and(|s| s.len() > 0) }
        #[cfg(not(feature = "media"))]
        { false }
    }

    /// A window's or overlay's first native surface: its renderer's pipelines (the window's own
    /// format and every other target format already registered in `self.extra`) compile on a
    /// thread of their own, and `done` runs once all of them are ready (the window's live wake,
    /// so the next frame draws it). Until then `prepare_surfaces` draws no surface: a clip that's
    /// opening has no picture yet anyway. Without this call, `prepare_surfaces` compiles in place.
    #[cfg(feature = "media")]
    pub fn build_surfaces(&mut self, device: &wgpu::Device, draws: &[rune_media::native_surface::SurfaceDraw], done: impl FnOnce() + Send + 'static) {
        if draws.is_empty() || self.surfaces.is_some() || self.surfaces_building.is_some() { return; }
        let mut extra = Vec::new();
        for &(format, _) in &self.extra {
            if format != self.format && !extra.contains(&format) {
                extra.push(format);
            }
        }
        self.surfaces_building = Some(rune_media::native_surface::SurfaceRenderer::build(
            device,
            self.format,
            &extra,
            Box::new(done),
        ));
    }

    /// Whether the native-surface pipeline is still compiling (`build_surfaces`), so the frame
    /// skipped drawing surfaces and must not be recorded as a presented resting frame.
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    pub fn surfaces_pending(&self) -> bool {
        #[cfg(feature = "media")]
        { self.surfaces.is_none() && self.surfaces_building.is_some() }
        #[cfg(not(feature = "media"))]
        { false }
    }

    /// Whether any custom `El::shader` pipeline for a visible element is still compiling off the
    /// UI thread, so the frame drew unshaded and must not settle `Presented` until the wake fires.
    #[cfg_attr(any(target_arch = "wasm32", target_os = "android", target_os = "ios"), allow(dead_code))]
    pub fn element_shaders_pending(&self) -> bool {
        self.layers.element_shaders.as_ref().is_some_and(crate::element_shader::Cache::checking)
    }

    /// Whether any background pipeline compilation (native surfaces or custom `El::shader`) caused
    /// this frame to draw a fallback and must keep `Presented` invalidated until redraw.
    #[cfg_attr(any(target_arch = "wasm32", target_os = "android", target_os = "ios"), allow(dead_code))]
    pub fn async_pipelines_pending(&self) -> bool {
        self.surfaces_pending() || self.element_shaders_pending()
    }

    /// Punches these native surfaces' places out of the window's pixels from the next
    /// `prepare_surfaces` on, for clips shown on their own layer underneath (Windows).
    #[cfg(target_os = "windows")]
    pub fn set_punched_surfaces(&mut self, keys: Vec<usize>) {
        #[cfg(feature = "media")]
        if let Some(s) = &mut self.surfaces { s.set_punched(keys); }
        #[cfg(not(feature = "media"))]
        let _ = keys;
    }

    /// The punch pipeline has compiled (`set_punched_surfaces`).
    #[cfg(all(target_os = "windows", feature = "media"))]
    pub fn surface_punch_ready(&mut self) -> bool {
        self.surfaces.as_mut().is_some_and(rune_media::native_surface::SurfaceRenderer::punch_ready)
    }

    /// Whether the last frame drew surface `key` inside an isolated layer; None when it didn't
    /// draw it.
    #[cfg(all(target_os = "windows", feature = "media"))]
    pub fn surface_drew_isolated(&self, key: usize) -> Option<bool> {
        self.surfaces.as_ref().and_then(|s| s.drew_isolated(key))
    }

    #[cfg(feature = "media")]
    pub fn prepare_surfaces(&mut self, device: &wgpu::Device, queue: &wgpu::Queue, draws: &[rune_media::native_surface::SurfaceDraw], viewport: (u32,u32)) {
        let built = match &self.surfaces_building {
            Some(building) => rune_media::native_surface::SurfaceRenderer::finish(device, building),
            None => None,
        };
        if built.is_some() { self.surfaces_building = None; }
        if self.surfaces.is_none() && self.surfaces_building.is_some() { return; }
        if (!draws.is_empty() || built.is_some()) && self.surfaces.is_none() {
            let mut surfaces = built.unwrap_or_else(|| rune_media::native_surface::SurfaceRenderer::new(device, self.format));
            if let Some(importer) = self.surface_importer.take() {
                surfaces.adopt_importer(importer);
            }
            surfaces.set_srgb_blend(self.srgb_blend);
            surfaces.set_staging(self.uploads.staging(device, queue));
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
        let layer_fmt = self.layer_format();
        if let Some(s) = &mut self.surfaces {
            s.set_srgb_blend(self.srgb_blend);
            if self.layers.additive.is_some() { s.add_plus_lighter(device, layer_fmt); }
            s.prepare(device,queue,draws,viewport);
        } else if let Some(importer) = &mut self.surface_importer {
            importer.prune_stale();
        }
        if !draws.is_empty() { self.layers.invalidate_all_render_reuse(); }
        let occ_before = self.uploads.occlusion.heap_bytes();
        self.uploads.occlusion.sync_surfaces(self.surfaces.as_ref());
        if self.uploads.occlusion.heap_bytes() != occ_before {
            self.uploads.sync_gauge();
        }
        if self.layers.targets.iter().any(Option::is_some) { self.position_layer_surfaces(queue); }
    }

    /// Imports `surface`'s current frame onto `device` as `wgpu::Texture` plane(s), reusing this
    /// renderer's per-device importer and texture cache across frames (and sharing it with
    /// `El::native_surface` draws when present).
    ///
    /// Returns `Ok(None)` when `surface` holds no frame, `Ok(Some(_))` with the imported plane
    /// texture(s) and colour/orientation metadata, or `Err` if importing failed (also stored on
    /// [`NativeSurface::last_error`](rune_media::native_surface::NativeSurface::last_error)).
    ///
    /// Samples the surface's already-pushed frame mailbox; it does not drive a
    /// `Player`-backed surface unless that surface is also drawn in the view tree.
    #[cfg(feature = "media")]
    pub fn surface_texture(
        &mut self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        surface: &rune_media::native_surface::NativeSurface,
    ) -> Result<Option<rune_media::native_surface::ImportedSurface>, String> {
        if let Some(s) = &mut self.surfaces {
            s.surface_texture(queue, surface)
        } else {
            self.surface_importer
                .get_or_insert_with(|| rune_media::native_surface::SurfaceImporter::new(device))
                .import(queue, surface)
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
        #[cfg(any(test, feature = "test-hooks"))] { self.uploads.batch_runs += 1; }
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
        #[cfg(any(test, feature = "test-hooks"))] { self.uploads.batch_runs += 1; }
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
    batch_tables_tail(kinds, image_batches, effects, first_layer, 0, instances, 0, BatchBind::Image(0));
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
        || image_batches.last().is_none_or(|(r, _)| r.end as usize != prev_len)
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
    batch_tables_tail(kinds, image_batches, effects, first_layer, first_changed, instances, start, bind);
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
    kinds.extend(instances[from..].iter().map(RunKind::of));
    for (offset, instance) in instances[from..].iter().enumerate() {
        let i = from + offset;
        let Some(kind) = instance.kind() else { continue };
        let next_bind = match kind {
            Kind::Rect | Kind::Shadow | Kind::Inset | Kind::Gradient | Kind::Segment
            | Kind::Triangle | Kind::LayerEnd | Kind::Dashed | Kind::Radial => continue,
            Kind::Layer => {
                if first_layer.is_none() {
                    *first_layer = Some(i as u32);
                }
                continue;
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
        if let Some(next) = next_bind && next != bind {
            if start < i as u32 { image_batches.push((start..i as u32, bind)); }
            start = i as u32;
            bind = next;
        }
    }
    if start < instances.len() as u32 {
        image_batches.push((start..instances.len() as u32, bind));
    }
}
