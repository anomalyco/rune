//! Native surface pipeline preparation, external texture import, and instance batching.

use crate::*;

impl Renderer {
    /// A window's or overlay's first native surface: its renderer's pipeline compiles on a thread
    /// of its own, and `done` runs once it's ready (the window's live wake, so the next frame
    /// draws it). Until then `prepare_surfaces` draws no surface: a clip that's opening has no
    /// picture yet anyway. Without this call, `prepare_surfaces` compiles in place.
    pub fn build_surfaces(&mut self, device: &wgpu::Device, draws: &[rune_media::native_surface::SurfaceDraw], done: impl FnOnce() + Send + 'static) {
        if draws.is_empty() || self.surfaces.is_some() || self.surfaces_building.is_some() { return; }
        self.surfaces_building = Some(rune_media::native_surface::SurfaceRenderer::build(device, self.format, Box::new(done)));
    }

    /// Whether the native-surface pipeline is still compiling (`build_surfaces`), so the frame
    /// skipped drawing surfaces and must not be recorded as a presented resting frame.
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    pub fn surfaces_pending(&self) -> bool {
        self.surfaces.is_none() && self.surfaces_building.is_some()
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
        if let Some(s) = &mut self.surfaces { s.set_punched(keys); }
    }

    /// The punch pipeline has compiled (`set_punched_surfaces`).
    #[cfg(target_os = "windows")]
    pub fn surface_punch_ready(&mut self) -> bool {
        self.surfaces.as_mut().is_some_and(rune_media::native_surface::SurfaceRenderer::punch_ready)
    }

    /// Whether the last frame drew surface `key` inside an isolated layer; None when it didn't
    /// draw it.
    #[cfg(target_os = "windows")]
    pub fn surface_drew_isolated(&self, key: usize) -> Option<bool> {
        self.surfaces.as_ref().and_then(|s| s.drew_isolated(key))
    }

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
            for (format, _) in &self.extra { surfaces.add_format(device, *format); }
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
        self.uploads.occlusion.sync_surfaces(self.surfaces.as_ref());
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
        self.image_batches.clear();
        self.kinds.clear();
        self.kinds.extend(instances.iter().map(RunKind::of));
        let (mut start, mut bind) = (0, BatchBind::Image(0));
        let mut has_layers = false;
        self.effects.clear();
        for (i, instance) in instances.iter().enumerate() {
            let Some(kind) = instance.kind() else { continue };
            let next_bind = match kind {
                Kind::Rect | Kind::Shadow | Kind::Inset | Kind::Gradient | Kind::Segment
                | Kind::Triangle | Kind::LayerEnd | Kind::Dashed | Kind::Radial => continue,
                Kind::Layer => { has_layers = true; continue; }
                Kind::Effect | Kind::BackdropBlur => { self.effects.push((i as u32, *instance)); continue; }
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
                if start < i as u32 { self.image_batches.push((start..i as u32, bind)); }
                start = i as u32;
                bind = next;
            }
        }
        if start < instances.len() as u32 { self.image_batches.push((start..instances.len() as u32, bind)); }
        self.uploads.has_layers = has_layers;
        self.uploads.batched = true;
        #[cfg(any(test, feature = "test-hooks"))] { self.uploads.batch_runs += 1; }
    }

}
