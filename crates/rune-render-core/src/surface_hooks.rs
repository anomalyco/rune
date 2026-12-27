//! Zero-`unsafe` backend hook seam decoupling `rune-render` from concrete native-surface
//! implementations (such as `rune-media`, registered lazily by `rune`).
//!
//! `Renderer` stores only `Option<Box<dyn SurfaceRendererBackend>>`,
//! `Option<Box<dyn SurfaceImporterBackend>>`, and `Option<Box<dyn SurfaceBuildingBackend>>`,
//! leaving frames with no native surfaces on a single stack `Option` discriminant check.

#![forbid(unsafe_code)]

use std::any::Any;
use std::fmt;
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

    /// Waits for an in-flight pipeline build to finish (or compiles synchronously when no worker
    /// thread is running), for one-shot captures that have no follow-up frame.
    fn wait_finish(&self, device: &rune_gpu::Device) -> Option<Box<dyn SurfaceRendererBackend>> {
        self.try_finish(device)
    }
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

    fn set_target_format(&mut self, format: rune_gpu::TextureFormat) {
        let _ = format;
    }

    fn set_edr_headroom(&mut self, headroom: f32) {
        let _ = headroom;
    }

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

    fn set_collect_sampled_surfaces(&self, enabled: bool) {
        let _ = enabled;
    }

    fn collect_sampled_surfaces(
        &self,
        out: &mut Vec<rune_core::hosted_surface::SampledSurfaceFrame>,
    ) {
        out.clear();
    }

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

/// Returns the registered native-surface backend hook table, or `None` if no host has registered
/// one yet.
#[inline]
#[doc(hidden)]
pub fn surface_backend_hooks() -> Option<&'static SurfaceBackendHooks> {
    SURFACE_BACKEND_HOOKS.get()
}

/// Type-erased native-surface handle used as `rune-render`'s default `PaintSurfaceDraw` and
/// `ScaledPaint` surface parameter without depending on a concrete media crate.
///
/// Wraps [`rune_core::hosted_surface::HostedSurface`] with function-pointer projections for
/// [`SurfaceRevision`] so `rune-render` satisfies the trait locally under Rust's orphan rules and
/// observes live revision and frame-presence updates. Concrete hosts such as `rune` bind their
/// own `PaintSurfaceDraw` and `ScaledPaint` aliases directly to `NativeSurface`.
#[derive(Clone)]
pub struct HostedSurface {
    inner: rune_core::hosted_surface::HostedSurface,
    revision: fn(&(dyn Any + Send + Sync)) -> u64,
    has_frame: fn(&(dyn Any + Send + Sync)) -> bool,
}

impl HostedSurface {
    /// Wraps a concrete surface handle together with its stable identity `key`.
    #[inline]
    pub fn new<S: SurfaceRevision>(surface: S, key: usize) -> Self {
        fn revision_of<S: SurfaceRevision>(any: &(dyn Any + Send + Sync)) -> u64 {
            any.downcast_ref::<S>()
                .map_or(0, SurfaceRevision::surface_revision)
        }
        fn has_frame_of<S: SurfaceRevision>(any: &(dyn Any + Send + Sync)) -> bool {
            any.downcast_ref::<S>()
                .is_some_and(SurfaceRevision::has_latest_frame)
        }
        Self {
            inner: rune_core::hosted_surface::HostedSurface::new(surface, key),
            revision: revision_of::<S>,
            has_frame: has_frame_of::<S>,
        }
    }

    /// Borrows the underlying [`rune_core::hosted_surface::HostedSurface`].
    #[inline]
    #[must_use]
    pub const fn as_hosted(&self) -> &rune_core::hosted_surface::HostedSurface {
        &self.inner
    }

    /// Stable identity key of the underlying surface.
    #[inline]
    #[must_use]
    pub const fn key(&self) -> usize {
        self.inner.key()
    }

    /// Borrows the underlying concrete surface if it has type `T`.
    #[inline]
    pub fn downcast_ref<T: Any>(&self) -> Option<&T> {
        self.inner.downcast_ref::<T>()
    }
}

impl fmt::Debug for HostedSurface {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_tuple("HostedSurface")
            .field(&self.inner.key())
            .finish()
    }
}

impl SurfaceRevision for HostedSurface {
    #[inline]
    fn surface_revision(&self) -> u64 {
        (self.revision)(self.inner.as_any())
    }

    #[inline]
    fn has_latest_frame(&self) -> bool {
        (self.has_frame)(self.inner.as_any())
    }
}

const _: fn() = || {
    fn assert_send_sync<T: Clone + fmt::Debug + Send + Sync + 'static>() {}
    assert_send_sync::<HostedSurface>();
};

/// Default type-erased surface handle backing [`crate::PaintSurfaceDraw`] and
/// [`crate::ScaledPaint`] inside `rune-render`.
#[doc(hidden)]
pub type DefaultSurface = HostedSurface;
