//! Concrete `rune-media-surface` implementation of [`rune_render_core::surface_hooks`], registered lazily on
//! first native-surface or video entry point so `rune-render` compiles without depending on
//! `rune-media-surface` and Thin LTO dead-strips the native-surface backend from apps without surfaces.

#![forbid(unsafe_code)]

use std::any::Any;

use rune_core::Blend;
use rune_image::place::ImportResidency;
use rune_render_core::surface_hooks::{
    HostedSurface, SurfaceBackendHooks, SurfaceBuildingBackend, SurfaceDrawList,
    SurfaceImporterBackend, SurfaceRendererBackend, register_surface_backend_hooks,
    surface_backend_hooks,
};

use crate::native_surface::{
    Building as MediaBuilding, ImportedSurface as MediaImportedSurface,
    NativeSurface as MediaNativeSurface, SurfaceDraw as MediaSurfaceDraw,
    SurfaceImporter as MediaSurfaceImporterInner, SurfaceRenderer as MediaSurfaceRendererInner,
};

#[inline]
#[doc(hidden)] pub fn downcast_imported_surface(
    imported: Option<Box<dyn Any>>,
) -> Result<Option<MediaImportedSurface>, String> {
    match imported {
        None => Ok(None),
        Some(boxed) => boxed
            .downcast::<MediaImportedSurface>()
            .map(|inner| Some(*inner))
            .map_err(|_| "unexpected imported surface payload".to_owned()),
    }
}

#[inline]
fn downcast_native_surface(surface: &(dyn Any + Send + Sync)) -> Option<&MediaNativeSurface> {
    surface
        .downcast_ref::<MediaNativeSurface>()
        .or_else(|| {
            surface
                .downcast_ref::<HostedSurface>()
                .and_then(HostedSurface::downcast_ref::<MediaNativeSurface>)
        })
        .or_else(|| {
            surface
                .downcast_ref::<rune_core::hosted_surface::HostedSurface>()
                .and_then(
                    rune_core::hosted_surface::HostedSurface::downcast_ref::<MediaNativeSurface>,
                )
        })
}

struct MediaSurfaceBuilding(MediaBuilding);

struct MediaSurfaceImporter(MediaSurfaceImporterInner);

struct MediaSurfaceRenderer {
    inner: MediaSurfaceRendererInner,
    scratch: Vec<MediaSurfaceDraw>,
    #[cfg(feature = "media")]
    grader: Option<std::sync::Mutex<Box<dyn crate::video::PlayerGraderBackend>>>,
}

impl SurfaceBuildingBackend for MediaSurfaceBuilding {
    fn try_finish(&self, device: &rune_gpu::Device) -> Option<Box<dyn SurfaceRendererBackend>> {
        MediaSurfaceRendererInner::finish(device, &self.0).map(|inner| {
            Box::new(MediaSurfaceRenderer {
                inner,
                scratch: Vec::new(),
                #[cfg(feature = "media")]
                grader: None,
            }) as Box<dyn SurfaceRendererBackend>
        })
    }

    #[cfg(not(target_arch = "wasm32"))]
    fn wait_finish(&self, device: &rune_gpu::Device) -> Option<Box<dyn SurfaceRendererBackend>> {
        MediaSurfaceRendererInner::wait_finish(device, &self.0).map(|inner| {
            Box::new(MediaSurfaceRenderer {
                inner,
                scratch: Vec::new(),
                #[cfg(feature = "media")]
                grader: None,
            }) as Box<dyn SurfaceRendererBackend>
        })
    }
}

impl SurfaceImporterBackend for MediaSurfaceImporter {
    fn import_erased(
        &mut self,
        queue: &rune_gpu::Queue,
        surface: &(dyn Any + Send + Sync),
    ) -> Result<Option<Box<dyn Any>>, String> {
        let Some(native) = downcast_native_surface(surface) else {
            return Err("unsupported native surface handle".to_owned());
        };
        Ok(self
            .0
            .import(queue, native)?
            .map(|imported| Box::new(imported) as Box<dyn Any>))
    }

    fn prune_stale(&mut self) {
        self.0.prune_stale();
    }

    fn trim_unused(&mut self) {
        self.0.trim_unused();
    }

    fn encode_waits(&self, encoder: &mut rune_gpu::CommandEncoder) {
        self.0.encode_waits(encoder);
    }

    fn submit(
        &self,
        queue: &rune_gpu::Queue,
        encoder: rune_gpu::CommandEncoder,
    ) -> rune_gpu::SubmissionIndex {
        self.0.submit(queue, encoder)
    }

    fn has_pending_submit(&self) -> bool {
        self.0.has_pending_submit()
    }

    fn note_frame_submitted(&self) {
        self.0.note_frame_submitted();
    }

    fn residency(&self) -> ImportResidency {
        self.0.residency()
    }

    fn into_any(self: Box<Self>) -> Box<dyn Any> {
        self
    }
}

impl SurfaceRendererBackend for MediaSurfaceRenderer {
    fn adopt_importer(&mut self, importer: Box<dyn Any>) {
        if let Ok(importer) = importer.downcast::<MediaSurfaceImporter>() {
            self.inner.adopt_importer(importer.0);
        } else {
            debug_assert!(
                false,
                "unexpected surface importer type in MediaSurfaceRenderer::adopt_importer"
            );
        }
    }

    fn set_srgb_blend(&mut self, enabled: bool) {
        self.inner.set_srgb_blend(enabled);
    }

    fn set_target_format(&mut self, format: rune_gpu::TextureFormat) {
        self.inner.set_target_format(format);
    }

    fn set_edr_headroom(&mut self, headroom: f32) {
        self.inner.set_edr_headroom(headroom);
    }

    fn set_staging(&mut self, staging: rune_staging::Staging) {
        self.inner.set_staging(staging);
    }

    fn ensure_format(&mut self, device: &rune_gpu::Device, format: rune_gpu::TextureFormat) {
        self.inner.ensure_format(device, format);
    }

    fn add_format(&mut self, device: &rune_gpu::Device, format: rune_gpu::TextureFormat) -> bool {
        self.inner.add_format(device, format)
    }

    fn add_plus_lighter(&mut self, device: &rune_gpu::Device, format: rune_gpu::TextureFormat) {
        self.inner.add_plus_lighter(device, format);
    }

    #[cfg(any(test, feature = "test-hooks"))]
    fn has_format(&self, format: rune_gpu::TextureFormat) -> bool {
        self.inner.has_format(format)
    }

    #[cfg(any(test, feature = "test-hooks"))]
    fn completion_spawned(&self) -> bool {
        self.inner.completion_spawned()
    }

    fn prepare(
        &mut self,
        device: &rune_gpu::Device,
        queue: &rune_gpu::Queue,
        draws: &dyn SurfaceDrawList,
        viewport: (u32, u32),
    ) {
        let len = draws.len();
        if len == 0 {
            #[cfg(feature = "media")]
            if let Some(grader) = &mut self.grader {
                grader.get_mut().unwrap_or_else(|e| e.into_inner()).clear_entries();
            }
            self.inner.prepare(device, queue, &[], viewport);
            return;
        }
        self.scratch.clear();
        self.scratch.reserve(len);
        for index in 0..len {
            let draw = draws.get(index);
            let Some(surface) = downcast_native_surface(draw.surface) else {
                debug_assert!(
                    false,
                    "unexpected surface handle in MediaSurfaceRenderer::prepare"
                );
                continue;
            };
            self.scratch.push(MediaSurfaceDraw {
                surface: surface.clone(),
                fit: draw.fit,
                place: draw.place,
                filter: draw.filter,
                before_instance: draw.before_instance,
                rect: draw.rect,
                radii: draw.radii,
                clip: draw.clip,
                fade: draw.fade,
                opacity: draw.opacity,
            });
        }
        #[cfg(feature = "media")]
        if crate::video::any_grade_active() {
            if self.grader.is_none()
                && let Some(grader) = crate::video::new_player_grader(device, queue)
            {
                self.grader = Some(std::sync::Mutex::new(grader));
            }
            if let Some(grader) = &mut self.grader {
                let grader = grader.get_mut().unwrap_or_else(|e| e.into_inner());
                grader.begin_prepare(device, queue);
                self.inner.prepare_with_overrides(
                    device,
                    queue,
                    &self.scratch,
                    viewport,
                    Some(&mut |surface, imported| grader.prepare_surface(surface, imported)),
                );
                grader.end_prepare();
            } else {
                self.inner.prepare(device, queue, &self.scratch, viewport);
            }
        } else {
            if let Some(grader) = &mut self.grader {
                grader.get_mut().unwrap_or_else(|e| e.into_inner()).clear_entries();
            }
            self.inner.prepare(device, queue, &self.scratch, viewport);
        }
        #[cfg(not(feature = "media"))]
        self.inner.prepare(device, queue, &self.scratch, viewport);
        self.scratch.clear();
    }

    fn target(&self, queue: &rune_gpu::Queue, index: usize, bounds: [f32; 4]) {
        self.inner.target(queue, index, bounds);
    }

    fn len(&self) -> usize {
        self.inner.len()
    }

    fn is_empty(&self) -> bool {
        self.inner.is_empty()
    }

    fn before_instance(&self, index: usize) -> u32 {
        self.inner.before_instance(index)
    }

    fn draws_nothing(&self) -> bool {
        self.inner.draws_nothing()
    }

    fn timestamp_writes(&self) -> Option<rune_gpu::RenderPassTimestampWrites<'_>> {
        self.inner.timestamp_writes()
    }

    fn draw_main(
        &self,
        pass: &mut rune_gpu::RenderPass<'_>,
        index: usize,
        format: rune_gpu::TextureFormat,
        blend: Blend,
    ) {
        self.inner.draw_main(pass, index, format, blend);
    }

    fn draw_isolated(
        &self,
        pass: &mut rune_gpu::RenderPass<'_>,
        index: usize,
        format: rune_gpu::TextureFormat,
        blend: Blend,
    ) {
        self.inner.draw_isolated(pass, index, format, blend);
    }

    fn set_collect_sampled_surfaces(&self, enabled: bool) {
        self.inner.set_collect_sampled_surfaces(enabled);
    }

    fn collect_sampled_surfaces(
        &self,
        out: &mut Vec<rune_core::hosted_surface::SampledSurfaceFrame>,
    ) {
        self.inner.collect_sampled_surfaces(out);
    }

    fn encode_waits(&self, encoder: &mut rune_gpu::CommandEncoder) {
        self.inner.encode_waits(encoder);
        #[cfg(feature = "media")]
        if let Some(grader) = &self.grader {
            grader.lock().unwrap_or_else(|e| e.into_inner()).encode(encoder);
        }
    }

    fn submit(
        &self,
        queue: &rune_gpu::Queue,
        encoder: rune_gpu::CommandEncoder,
    ) -> rune_gpu::SubmissionIndex {
        let index = self.inner.submit(queue, encoder);
        #[cfg(feature = "media")]
        if let Some(grader) = &self.grader {
            grader.lock().unwrap_or_else(|e| e.into_inner()).note_submitted();
        }
        index
    }

    fn note_frame_submitted(&self) {
        self.inner.note_frame_submitted();
        #[cfg(feature = "media")]
        if let Some(grader) = &self.grader {
            grader.lock().unwrap_or_else(|e| e.into_inner()).note_submitted();
        }
    }

    fn trim_unused(&mut self) {
        self.inner.trim_unused();
        #[cfg(feature = "media")]
        if let Some(grader) = &mut self.grader {
            grader.get_mut().unwrap_or_else(|e| e.into_inner()).trim_unused();
        }
        self.scratch.shrink_to_fit();
    }

    fn residency(&self) -> ImportResidency {
        #[cfg_attr(not(feature = "media"), allow(unused_mut))]
        let mut out = self.inner.residency();
        #[cfg(feature = "media")]
        if let Some(grader) = &self.grader {
            let (used, evictable, allocs) =
                grader.lock().unwrap_or_else(|e| e.into_inner()).residency();
            out.allocated_bytes = out.allocated_bytes.saturating_add(used).saturating_add(evictable);
            out.used_bytes = out.used_bytes.saturating_add(used);
            out.pinned_bytes = out.pinned_bytes.saturating_add(used);
            out.evictable_bytes = out.evictable_bytes.saturating_add(evictable);
            out.allocations = out.allocations.saturating_add(allocs);
        }
        out
    }

    fn import_erased(
        &mut self,
        queue: &rune_gpu::Queue,
        surface: &(dyn Any + Send + Sync),
    ) -> Result<Option<Box<dyn Any>>, String> {
        let Some(native) = downcast_native_surface(surface) else {
            return Err("unsupported native surface handle".to_owned());
        };
        Ok(self
            .inner
            .surface_texture(queue, native)?
            .map(|imported| Box::new(imported) as Box<dyn Any>))
    }

    fn blocks_in_place(&self) -> bool {
        self.inner.blocks_in_place()
    }

    fn active_damage_rects(&self) -> &[[u32; 4]] {
        self.inner.active_damage_rects()
    }

    fn removed_damage_rects(&self) -> &[[u32; 4]] {
        self.inner.removed_damage_rects()
    }

    fn changed_before_instances(&self) -> &[u32] {
        self.inner.changed_before_instances()
    }

    fn any_draw_overlaps_i32(&self, rects: &[[i32; 4]]) -> bool {
        self.inner.any_draw_overlaps_i32(rects)
    }

    fn sync_enclosing_scopes(&mut self, scopes: &[(u64, bool)]) -> bool {
        self.inner.sync_enclosing_scopes(scopes)
    }

    #[cfg(target_os = "windows")]
    fn set_punched(&mut self, keys: Vec<usize>) {
        self.inner.set_punched(keys);
    }

    #[cfg(target_os = "windows")]
    fn punch_ready(&mut self) -> bool {
        self.inner.punch_ready()
    }

    #[cfg(target_os = "windows")]
    fn drew_isolated(&self, key: usize) -> Option<bool> {
        self.inner.drew_isolated(key)
    }
}

fn new_media_renderer(
    device: &rune_gpu::Device,
    format: rune_gpu::TextureFormat,
) -> Box<dyn SurfaceRendererBackend> {
    Box::new(MediaSurfaceRenderer {
        inner: MediaSurfaceRendererInner::new(device, format),
        scratch: Vec::new(),
        #[cfg(feature = "media")]
        grader: None,
    })
}

fn build_media_renderer(
    device: &rune_gpu::Device,
    format: rune_gpu::TextureFormat,
    extra: &[rune_gpu::TextureFormat],
    done: Box<dyn FnOnce() + Send>,
) -> Box<dyn SurfaceBuildingBackend> {
    Box::new(MediaSurfaceBuilding(MediaSurfaceRendererInner::build(
        device, format, extra, done,
    )))
}

fn new_media_importer(device: &rune_gpu::Device) -> Box<dyn SurfaceImporterBackend> {
    Box::new(MediaSurfaceImporter(MediaSurfaceImporterInner::new(device)))
}

#[cold]
#[inline(never)]
fn register_surface_backend_hooks_cold() {
    register_surface_backend_hooks(SurfaceBackendHooks {
        new_renderer: new_media_renderer,
        build_renderer: build_media_renderer,
        new_importer: new_media_importer,
    });
}

/// Registers the `rune-media-surface` native-surface backend hook table once per process.
#[inline(always)]
#[doc(hidden)] pub fn ensure_surface_backend_hooks() {
    if surface_backend_hooks().is_none() {
        register_surface_backend_hooks_cold();
    }
}
