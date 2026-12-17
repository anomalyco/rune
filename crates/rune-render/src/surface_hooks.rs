//! Zero-`unsafe` backend hook seam decoupling `rune-render` from concrete native-surface
//! implementations (`rune-media`).
//!
//! `Renderer` stores only `Option<Box<dyn SurfaceRendererBackend>>`,
//! `Option<Box<dyn SurfaceImporterBackend>>`, and `Option<Box<dyn SurfaceBuildingBackend>>`,
//! leaving frames with no native surfaces on a single stack `Option` discriminant check.
//!
//! During Step A (`W0-7C-A1`), the bottom of this module carries a temporary `rune-media`
//! bootstrap shim installed lazily via `OnceLock::get_or_init` so `crates/rune` and `rune-render`
//! callers keep compiling and running without edits. Step B (`W0-7C-B`) moves that implementation
//! into `crates/rune/src/render/surface_backend.rs` and deletes `dep:rune-media` from
//! `crates/rune-render/Cargo.toml`.

#![forbid(unsafe_code)]

use std::any::Any;
use std::sync::OnceLock;

use rune_core::Blend;
use rune_image::place::{
    ImageFilter, ImportResidency, SurfaceDraw, SurfaceFit, SurfacePlace, SurfaceRevision,
};

/// Borrowed, type-erased view of one [`SurfaceDraw`] entry passed into
/// [`SurfaceRendererBackend::prepare`].
#[derive(Clone, Copy)]
pub struct ErasedSurfaceDraw<'a> {
    pub surface: &'a (dyn Any + Send + Sync),
    pub fit: SurfaceFit,
    pub place: SurfacePlace,
    pub filter: ImageFilter,
    pub before_instance: u32,
    pub rect: [f32; 4],
    pub radii: [f32; 4],
    pub clip: [f32; 4],
    pub fade: [u32; 4],
    pub opacity: f32,
}

/// Zero-allocation slice abstraction yielding [`ErasedSurfaceDraw`] elements across the
/// `dyn SurfaceRendererBackend` boundary.
pub trait SurfaceDrawList {
    fn len(&self) -> usize;

    fn is_empty(&self) -> bool {
        self.len() == 0
    }

    fn get(&self, index: usize) -> ErasedSurfaceDraw<'_>;
}

impl<S: SurfaceRevision> SurfaceDrawList for &[SurfaceDraw<S>] {
    #[inline]
    fn len(&self) -> usize {
        <[SurfaceDraw<S>]>::len(self)
    }

    #[inline]
    fn get(&self, index: usize) -> ErasedSurfaceDraw<'_> {
        let d = &self[index];
        ErasedSurfaceDraw {
            surface: &d.surface,
            fit: d.fit,
            place: d.place,
            filter: d.filter,
            before_instance: d.before_instance,
            rect: d.rect,
            radii: d.radii,
            clip: d.clip,
            fade: d.fade,
            opacity: d.opacity,
        }
    }
}

/// In-flight native-surface pipeline build handle.
///
/// Must stay `Send` so [`crate::WarmRenderer`] (`warm.rs`) remains `Send` across prewarm worker
/// threads.
pub trait SurfaceBuildingBackend: Send {
    fn try_finish(&self, device: &rune_gpu::Device) -> Option<Box<dyn SurfaceRendererBackend>>;
}

/// Conditional `Send` bound matching `Renderer`'s cross-thread contract (`crates/rune/src/render/warmup.rs`):
/// required on non-Apple native targets (Linux, Windows, Android) and relaxed on Apple (where
/// `CVMetalTextureCache` is `!Send`) and `wasm32` (where WebGPU handles are single-threaded).
#[cfg(not(any(target_vendor = "apple", target_arch = "wasm32")))]
#[doc(hidden)]
pub trait MaybeSend: Send {}

#[cfg(not(any(target_vendor = "apple", target_arch = "wasm32")))]
impl<T: Send + ?Sized> MaybeSend for T {}

#[cfg(any(target_vendor = "apple", target_arch = "wasm32"))]
#[doc(hidden)]
pub trait MaybeSend {}

#[cfg(any(target_vendor = "apple", target_arch = "wasm32"))]
impl<T: ?Sized> MaybeSend for T {}

/// Per-device native-surface importer (`Send` on non-Apple native targets; `!Send` allowed on Apple
/// for `CVMetalTextureCache` and on `wasm32`; excluded from [`crate::WarmRenderer`]).
pub trait SurfaceImporterBackend: MaybeSend {
    fn import_erased(
        &mut self,
        queue: &rune_gpu::Queue,
        surface: &(dyn Any + Send + Sync),
    ) -> Result<Option<Box<dyn Any>>, String>;

    fn prune_stale(&mut self);

    fn trim_unused(&mut self);

    fn encode_waits(&self, encoder: &mut rune_gpu::CommandEncoder);

    fn submit(
        &self,
        queue: &rune_gpu::Queue,
        encoder: rune_gpu::CommandEncoder,
    ) -> rune_gpu::SubmissionIndex;

    fn has_pending_submit(&self) -> bool;

    fn note_frame_submitted(&self);

    fn residency(&self) -> ImportResidency;

    fn into_any(self: Box<Self>) -> Box<dyn Any>;
}

/// Full native-surface pass renderer and importer (`Send` on non-Apple native targets; `!Send`
/// allowed on Apple and `wasm32`; excluded from [`crate::WarmRenderer`]).
pub trait SurfaceRendererBackend: MaybeSend {
    fn adopt_importer(&mut self, importer: Box<dyn Any>);

    fn set_srgb_blend(&mut self, enabled: bool);

    fn set_staging(&mut self, staging: rune_staging::Staging);

    fn ensure_format(&mut self, device: &rune_gpu::Device, format: rune_gpu::TextureFormat);

    fn add_format(&mut self, device: &rune_gpu::Device, format: rune_gpu::TextureFormat) -> bool;

    fn add_plus_lighter(&mut self, device: &rune_gpu::Device, format: rune_gpu::TextureFormat);

    #[cfg(any(test, feature = "test-hooks"))]
    #[doc(hidden)]
    fn has_format(&self, format: rune_gpu::TextureFormat) -> bool {
        let _ = format;
        false
    }

    #[cfg(any(test, feature = "test-hooks"))]
    #[doc(hidden)]
    fn completion_spawned(&self) -> bool {
        false
    }

    fn prepare(
        &mut self,
        device: &rune_gpu::Device,
        queue: &rune_gpu::Queue,
        draws: &dyn SurfaceDrawList,
        viewport: (u32, u32),
    );

    fn target(&self, queue: &rune_gpu::Queue, index: usize, bounds: [f32; 4]);

    fn len(&self) -> usize;

    fn is_empty(&self) -> bool {
        self.len() == 0
    }

    fn before_instance(&self, index: usize) -> u32;

    fn draws_nothing(&self) -> bool;

    fn timestamp_writes(&self) -> Option<rune_gpu::RenderPassTimestampWrites<'_>>;

    fn draw_main(
        &self,
        pass: &mut rune_gpu::RenderPass<'_>,
        index: usize,
        format: rune_gpu::TextureFormat,
        blend: Blend,
    );

    fn draw_isolated(
        &self,
        pass: &mut rune_gpu::RenderPass<'_>,
        index: usize,
        format: rune_gpu::TextureFormat,
        blend: Blend,
    );

    fn encode_waits(&self, encoder: &mut rune_gpu::CommandEncoder);

    fn submit(
        &self,
        queue: &rune_gpu::Queue,
        encoder: rune_gpu::CommandEncoder,
    ) -> rune_gpu::SubmissionIndex;

    fn note_frame_submitted(&self);

    fn trim_unused(&mut self);

    fn residency(&self) -> ImportResidency;

    fn import_erased(
        &mut self,
        queue: &rune_gpu::Queue,
        surface: &(dyn Any + Send + Sync),
    ) -> Result<Option<Box<dyn Any>>, String>;

    fn blocks_in_place(&self) -> bool;

    fn active_damage_rects(&self) -> &[[u32; 4]];

    fn removed_damage_rects(&self) -> &[[u32; 4]];

    fn changed_before_instances(&self) -> &[u32];

    fn any_draw_overlaps_i32(&self, rects: &[[i32; 4]]) -> bool;

    fn sync_enclosing_scopes(&mut self, scopes: &[(u64, bool)]) -> bool;

    #[cfg(target_os = "windows")]
    fn set_punched(&mut self, keys: Vec<usize>);

    #[cfg(target_os = "windows")]
    fn punch_ready(&mut self) -> bool;

    #[cfg(target_os = "windows")]
    fn drew_isolated(&self, key: usize) -> Option<bool>;
}

/// Process-wide factory table for native-surface renderer, builder, and importer backends.
#[derive(Clone, Copy)]
pub struct SurfaceBackendHooks {
    pub new_renderer:
        fn(&rune_gpu::Device, rune_gpu::TextureFormat) -> Box<dyn SurfaceRendererBackend>,
    pub build_renderer: fn(
        &rune_gpu::Device,
        rune_gpu::TextureFormat,
        &[rune_gpu::TextureFormat],
        Box<dyn FnOnce() + Send>,
    ) -> Box<dyn SurfaceBuildingBackend>,
    pub new_importer: fn(&rune_gpu::Device) -> Box<dyn SurfaceImporterBackend>,
}

static SURFACE_BACKEND_HOOKS: OnceLock<SurfaceBackendHooks> = OnceLock::new();

/// Registers the process-wide native-surface backend hook table (first caller wins).
pub fn register_surface_backend_hooks(hooks: SurfaceBackendHooks) {
    SURFACE_BACKEND_HOOKS.set(hooks).ok();
}

/// Returns the registered native-surface backend hook table, lazily installing the temporary
/// `rune-media` bootstrap shim until `W0-7C-B` moves registration into `crates/rune`.
#[inline]
#[doc(hidden)]
pub fn surface_backend_hooks() -> Option<&'static SurfaceBackendHooks> {
    Some(SURFACE_BACKEND_HOOKS.get_or_init(default_media_hooks))
}

// ---------------------------------------------------------------------------
// Temporary Step-A (`W0-7C-A1`) bootstrap shim backed by `rune-media`.
// Removed in `W0-7C-B` when `dep:rune-media` is deleted from `rune-render`.
// ---------------------------------------------------------------------------

use rune_media::native_surface::{
    Building as MediaBuilding, ImportedSurface as MediaImportedSurface,
    NativeSurface as MediaNativeSurface, SurfaceDraw as MediaSurfaceDraw,
    SurfaceImporter as MediaSurfaceImporter, SurfaceRenderer as MediaSurfaceRendererInner,
};

/// Temporary Step-A default surface handle keeping `PaintSurfaceDraw` and `ScaledPaint` unified
/// with `rune_media::native_surface::NativeSurface` before `W0-7C-B` flips the default to
/// `rune_core::hosted_surface::HostedSurface`.
#[doc(hidden)]
pub type DefaultSurface = MediaNativeSurface;

/// Temporary Step-A imported surface payload returned by [`crate::Renderer::surface_texture`].
#[doc(hidden)]
pub type DefaultImportedSurface = MediaImportedSurface;

#[inline]
pub(crate) fn downcast_imported_surface(
    imported: Option<Box<dyn Any>>,
) -> Result<Option<DefaultImportedSurface>, String> {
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
    surface.downcast_ref::<MediaNativeSurface>().or_else(|| {
        surface
            .downcast_ref::<rune_core::hosted_surface::HostedSurface>()
            .and_then(|hosted| hosted.downcast_ref::<MediaNativeSurface>())
    })
}

struct MediaSurfaceRenderer {
    inner: MediaSurfaceRendererInner,
    scratch: Vec<MediaSurfaceDraw>,
}

impl SurfaceBuildingBackend for MediaBuilding {
    fn try_finish(&self, device: &rune_gpu::Device) -> Option<Box<dyn SurfaceRendererBackend>> {
        MediaSurfaceRendererInner::finish(device, self).map(|inner| {
            Box::new(MediaSurfaceRenderer {
                inner,
                scratch: Vec::new(),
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
            .import(queue, native)?
            .map(|imported| Box::new(imported) as Box<dyn Any>))
    }

    fn prune_stale(&mut self) {
        MediaSurfaceImporter::prune_stale(self);
    }

    fn trim_unused(&mut self) {
        MediaSurfaceImporter::trim_unused(self);
    }

    fn encode_waits(&self, encoder: &mut rune_gpu::CommandEncoder) {
        MediaSurfaceImporter::encode_waits(self, encoder);
    }

    fn submit(
        &self,
        queue: &rune_gpu::Queue,
        encoder: rune_gpu::CommandEncoder,
    ) -> rune_gpu::SubmissionIndex {
        MediaSurfaceImporter::submit(self, queue, encoder)
    }

    fn has_pending_submit(&self) -> bool {
        MediaSurfaceImporter::has_pending_submit(self)
    }

    fn note_frame_submitted(&self) {
        MediaSurfaceImporter::note_frame_submitted(self);
    }

    fn residency(&self) -> ImportResidency {
        MediaSurfaceImporter::residency(self)
    }

    fn into_any(self: Box<Self>) -> Box<dyn Any> {
        self
    }
}

impl SurfaceRendererBackend for MediaSurfaceRenderer {
    fn adopt_importer(&mut self, importer: Box<dyn Any>) {
        if let Ok(importer) = importer.downcast::<MediaSurfaceImporter>() {
            self.inner.adopt_importer(*importer);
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

    fn encode_waits(&self, encoder: &mut rune_gpu::CommandEncoder) {
        self.inner.encode_waits(encoder);
    }

    fn submit(
        &self,
        queue: &rune_gpu::Queue,
        encoder: rune_gpu::CommandEncoder,
    ) -> rune_gpu::SubmissionIndex {
        self.inner.submit(queue, encoder)
    }

    fn note_frame_submitted(&self) {
        self.inner.note_frame_submitted();
    }

    fn trim_unused(&mut self) {
        self.inner.trim_unused();
        self.scratch.shrink_to_fit();
    }

    fn residency(&self) -> ImportResidency {
        self.inner.residency()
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
    })
}

fn build_media_renderer(
    device: &rune_gpu::Device,
    format: rune_gpu::TextureFormat,
    extra: &[rune_gpu::TextureFormat],
    done: Box<dyn FnOnce() + Send>,
) -> Box<dyn SurfaceBuildingBackend> {
    Box::new(MediaSurfaceRendererInner::build(
        device, format, extra, done,
    ))
}

fn new_media_importer(device: &rune_gpu::Device) -> Box<dyn SurfaceImporterBackend> {
    Box::new(MediaSurfaceImporter::new(device))
}

#[cold]
#[inline(never)]
fn default_media_hooks() -> SurfaceBackendHooks {
    SurfaceBackendHooks {
        new_renderer: new_media_renderer,
        build_renderer: build_media_renderer,
        new_importer: new_media_importer,
    }
}
