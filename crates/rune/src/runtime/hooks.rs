//! Lazy `OnceLock` function-pointer registration hooks for optional heavy subsystems (vector/shape
//! tessellation & splicing, video/native-surface media playback, and custom `ElementShader`
//! compilation/dispatch).
//!
//! Element constructors (`El::shape`, `ShapeBuilder`, `GridRow::shape`, `El::native_surface`,
//! `El::video`, `Runtime::surfaces` / `surfaces_mut`, `ElementShader::new`, `El::shader`, shader
//! status/prewarm APIs) register their subsystem's hook table once on first use. `RuntimeCore`,
//! paint, commit, and host frame steps dispatch exclusively through these slots instead of
//! referencing the concrete modules directly. When an application never constructs one of these
//! subsystems, LLVM LTO proves the slot is always `None` and dead-strips the hooked paths
//! automatically with zero feature-flag friction.

use std::rc::Rc;
#[cfg(all(target_os = "windows", feature = "media"))]
use std::sync::Arc;
use std::sync::OnceLock;
#[cfg(feature = "media")]
use std::sync::atomic::{AtomicBool, Ordering};

use super::*;

mod icon;

pub(crate) use icon::register_icon;
pub(crate) use paint::native_view::register_native_view_paint;
#[cfg(test)]
pub(crate) use paint::native_view::native_view_paint_hook_registered;
#[cfg(test)]
pub(in crate::runtime) use icon::icon;
pub(in crate::runtime) use icon::{
    draw_tip_icon, icon_kind, icon_kind_source, icon_slots_ready, node_has_live_animated_icon,
    paint_inline_icon, paint_leaf_icon, predict_icon_slots, sample_icon_slots,
};

/// Safe, lock-free one-way registration slot backed by [`OnceLock`] (zero `unsafe`).
pub(crate) struct HookSlot<T> {
    inner: OnceLock<T>,
}

impl<T> HookSlot<T> {
    /// Creates an empty, unregistered hook slot.
    pub(crate) const fn new() -> Self {
        Self { inner: OnceLock::new() }
    }

    /// Reads the registered hook table, or `None` if never registered.
    #[inline(always)]
    pub(crate) fn get(&self) -> Option<&T> {
        self.inner.get()
    }

    /// Registers `hooks` once; concurrent or duplicate registrations are no-ops.
    #[inline]
    pub(crate) fn register(&self, hooks: T) {
        self.inner.set(hooks).ok();
    }
}

/// Dispatch table for vector/Lottie/shape tessellation, stroke caching, and versioned shape
/// splicing (`El::shape`, `El::shape_with*`, `El::live_shape`, `canvas*`, `lottie*`,
/// `GridRow::shape`).
#[allow(clippy::type_complexity)]
pub(in crate::runtime) struct VectorHooks {
    pub(in crate::runtime) push_shape: fn(
        &mut Vec<Instance>,
        &crate::Shape,
        [f32; 2],
        [f32; 2],
        f32,
        f32,
        paint::shape::RectSnap,
        Option<(f32, [f32; 2])>,
        f32,
        bool,
        [f32; 4],
        [f32; 4],
        Option<&mut crate::text::outline::OutlineStore>,
    ) -> paint::shape::ShapeEmitFlags,
    pub(in crate::runtime) emit_shape_instances: fn(
        &mut Vec<Instance>,
        &crate::Shape,
        &paint::content::shape_patch::ShapeEmitArgs,
        f32,
        bool,
        Option<&mut crate::text::outline::OutlineStore>,
    ) -> paint::shape::ShapeEmitFlags,
    pub(in crate::runtime) begin_stroke_frame: fn(),
    pub(in crate::runtime) end_stroke_frame: fn(),
    pub(in crate::runtime) clear_stroke_cache: fn(),
    pub(in crate::runtime) trim_stroke_cache: fn(),
    pub(in crate::runtime) try_splice_active_shapes: fn(&mut RuntimeCore) -> bool,
    pub(in crate::runtime) try_splice_dirty_versioned_shapes: fn(&mut RuntimeCore) -> bool,
    pub(in crate::runtime) try_splice_passive_frame: fn(&mut RuntimeCore) -> bool,
    pub(in crate::runtime) plan_loop_shape_splices:
        fn(&mut RuntimeCore) -> Result<paint::content::shape_patch::LoopShapePlan, &'static str>,
    pub(in crate::runtime) predict_loop_shape_splices:
        fn(&mut RuntimeCore, paint::content::shape_patch::LoopShapePlan, &mut [Instance]),
    pub(in crate::runtime) apply_loop_shape_splices:
        fn(&mut RuntimeCore, paint::content::shape_patch::LoopShapePlan),
    pub(in crate::runtime) mount_shape_link:
        fn(&crate::el::ShapeBuilder) -> Option<Rc<crate::el::ShapeBuilder>>,
}

static VECTOR_HOOK: HookSlot<VectorHooks> = HookSlot::new();

/// Registers the vector/shape/Lottie subsystem hooks on first element construction.
#[inline]
pub(crate) fn register_vector() {
    if VECTOR_HOOK.get().is_some() {
        return;
    }
    register_vector_cold();
}

#[cold]
#[inline(never)]
fn register_vector_cold() {
    VECTOR_HOOK.register(VectorHooks {
        push_shape: paint::shape::push_shape,
        emit_shape_instances: paint::content::shape_patch::emit_shape_instances,
        begin_stroke_frame: paint::shape::begin_stroke_frame,
        end_stroke_frame: paint::shape::end_stroke_frame,
        clear_stroke_cache: paint::shape::clear_stroke_cache,
        trim_stroke_cache: paint::shape::trim_stroke_cache,
        try_splice_active_shapes: RuntimeCore::try_splice_active_shapes_impl,
        try_splice_dirty_versioned_shapes: RuntimeCore::try_splice_dirty_versioned_shapes_impl,
        try_splice_passive_frame: RuntimeCore::try_splice_passive_frame_impl,
        plan_loop_shape_splices: RuntimeCore::plan_loop_shape_splices_impl,
        predict_loop_shape_splices: RuntimeCore::predict_loop_shape_splices_impl,
        apply_loop_shape_splices: RuntimeCore::apply_loop_shape_splices_impl,
        mount_shape_link: crate::el::ShapeBuilder::mount_link,
    });
}

/// Returns the registered vector/shape hooks, or `None` if no vector/shape element has been
/// constructed in this process.
#[inline(always)]
pub(in crate::runtime) fn vector() -> Option<&'static VectorHooks> {
    VECTOR_HOOK.get()
}

#[allow(clippy::too_many_arguments)]
#[inline]
pub(in crate::runtime) fn push_shape(
    out: &mut Vec<Instance>,
    shape: &crate::Shape,
    origin: [f32; 2],
    k: [f32; 2],
    k_px: f32,
    stroke_k_px: f32,
    rect_snap: paint::shape::RectSnap,
    direct_turn: Option<(f32, [f32; 2])>,
    opacity: f32,
    srgb: bool,
    clip: [f32; 4],
    fade: [f32; 4],
    outlines: Option<&mut crate::text::outline::OutlineStore>,
) -> paint::shape::ShapeEmitFlags {
    let Some(h) = vector() else {
        debug_assert!(false, "push_shape dispatched without vector hook registered");
        return paint::shape::ShapeEmitFlags::default();
    };
    (h.push_shape)(
        out,
        shape,
        origin,
        k,
        k_px,
        stroke_k_px,
        rect_snap,
        direct_turn,
        opacity,
        srgb,
        clip,
        fade,
        outlines,
    )
}

#[inline]
pub(in crate::runtime) fn emit_shape_instances(
    out: &mut Vec<Instance>,
    shape: &crate::Shape,
    args: &paint::content::shape_patch::ShapeEmitArgs,
    s: f32,
    srgb: bool,
    outlines: Option<&mut crate::text::outline::OutlineStore>,
) -> paint::shape::ShapeEmitFlags {
    let Some(h) = vector() else {
        debug_assert!(
            false,
            "emit_shape_instances dispatched without vector hook registered"
        );
        return paint::shape::ShapeEmitFlags::default();
    };
    (h.emit_shape_instances)(out, shape, args, s, srgb, outlines)
}

#[inline]
pub(in crate::runtime) fn begin_stroke_frame() {
    if let Some(h) = vector() {
        (h.begin_stroke_frame)();
    }
}

#[inline]
pub(in crate::runtime) fn end_stroke_frame() {
    if let Some(h) = vector() {
        (h.end_stroke_frame)();
    }
}

#[inline]
pub(in crate::runtime) fn clear_stroke_cache() {
    if let Some(h) = vector() {
        (h.clear_stroke_cache)();
    }
}

#[inline]
pub(in crate::runtime) fn trim_stroke_cache() {
    if let Some(h) = vector() {
        (h.trim_stroke_cache)();
    }
}

#[inline]
pub(in crate::runtime) fn mount_shape_link(
    builder: &crate::el::ShapeBuilder,
) -> Option<Rc<crate::el::ShapeBuilder>> {
    let Some(h) = vector() else {
        debug_assert!(
            false,
            "ShapeBuilder::mount_link dispatched without vector hook registered"
        );
        return None;
    };
    (h.mount_shape_link)(builder)
}

impl RuntimeCore {
    #[inline]
    pub(in crate::runtime) fn try_splice_active_shapes(&mut self) -> bool {
        let Some(h) = vector() else {
            debug_assert!(
                !self.tree.has_versioned_shapes(),
                "versioned shape mounted without vector hook registered"
            );
            return false;
        };
        (h.try_splice_active_shapes)(self)
    }

    #[inline]
    pub(in crate::runtime) fn try_splice_dirty_versioned_shapes(&mut self) -> bool {
        let Some(h) = vector() else {
            debug_assert!(
                !self.tree.has_versioned_shapes(),
                "versioned shape mounted without vector hook registered"
            );
            return false;
        };
        (h.try_splice_dirty_versioned_shapes)(self)
    }

    #[inline]
    pub(in crate::runtime) fn try_splice_passive_frame(&mut self) -> bool {
        let Some(h) = vector() else {
            debug_assert!(
                !self.tree.has_versioned_shapes(),
                "versioned shape mounted without vector hook registered"
            );
            return false;
        };
        (h.try_splice_passive_frame)(self)
    }

    #[inline]
    pub(in crate::runtime) fn plan_loop_shape_splices(
        &mut self,
    ) -> Result<paint::content::shape_patch::LoopShapePlan, &'static str> {
        let Some(h) = vector() else {
            debug_assert!(
                !self.tree.has_versioned_shapes(),
                "versioned shape mounted without vector hook registered"
            );
            return Err("versioned shape changed");
        };
        (h.plan_loop_shape_splices)(self)
    }

    #[inline]
    pub(in crate::runtime) fn predict_loop_shape_splices(
        &mut self,
        plan: paint::content::shape_patch::LoopShapePlan,
        predicted: &mut [Instance],
    ) {
        let Some(h) = vector() else {
            debug_assert!(
                false,
                "predict_loop_shape_splices dispatched without vector hook registered"
            );
            return;
        };
        (h.predict_loop_shape_splices)(self, plan, predicted);
    }

    #[inline]
    pub(in crate::runtime) fn apply_loop_shape_splices(
        &mut self,
        plan: paint::content::shape_patch::LoopShapePlan,
    ) {
        let Some(h) = vector() else {
            debug_assert!(
                false,
                "apply_loop_shape_splices dispatched without vector hook registered"
            );
            return;
        };
        (h.apply_loop_shape_splices)(self, plan);
    }
}

/// Dispatch table for `El::video` / `El::native_surface` media frame pulling, GPU surface
/// preparation, inspection, windowed playback activation, and Windows DirectComposition video
/// layers.
#[cfg(feature = "media")]
pub(crate) struct VideoHooks {
    pub(in crate::runtime) paint_surface: fn(
        paint::content::video::SurfacePaintCtx<'_>,
        &crate::NativeSurface,
        paint::content::video::SurfaceLeafArgs,
        crate::video::Clock,
        &mut u64,
    ),
    pub(in crate::runtime) snapshot_surface: fn(
        &mut RuntimeCore,
        usize,
        (f32, f32, f64),
        Option<&str>,
        crate::video::Clock,
        &mut u64,
    ),
    pub(in crate::runtime) fold_unpulled: fn(u64, &crate::NativeSurface) -> u64,
    pub(in crate::runtime) has_pull_video: fn(&[crate::native_surface::SurfaceDraw]) -> bool,
    pub(in crate::runtime) inspect_videos:
        fn(&[types::Node]) -> HashMap<String, crate::video::Snapshot>,
    pub(in crate::runtime) build_gpu_surfaces:
        fn(&mut crate::render::Renderer, &wgpu::Device, &RuntimeCore),
    pub(in crate::runtime) prepare_gpu_surfaces:
        fn(&mut crate::render::Renderer, &wgpu::Device, &wgpu::Queue, &RuntimeCore, (u32, u32)),
    pub(in crate::runtime) enable_playback: fn(),
    #[cfg(target_os = "windows")]
    pub(crate) video_layer:
        fn(&Arc<crate::video::Shared>, Option<(u32, u32)>) -> crate::video::LayerStatus,
    #[cfg(target_os = "windows")]
    pub(crate) video_layer_showing: fn(&Arc<crate::video::Shared>, (u32, u32)) -> bool,
    #[cfg(target_os = "windows")]
    pub(crate) video_unlayer: fn(&Arc<crate::video::Shared>, &crate::NativeSurface),
}

#[cfg(feature = "media")]
static VIDEO_HOOK: HookSlot<VideoHooks> = HookSlot::new();

/// Latched when a windowed shell (`window/host/init.rs` or `platform/web.rs`) enables live
/// playback before the first `El::video` / `El::native_surface` element is built.
#[cfg(feature = "media")]
static WINDOWED_PLAYBACK: AtomicBool = AtomicBool::new(false);

#[cfg(feature = "media")]
fn build_gpu_surfaces_impl(
    renderer: &mut crate::render::Renderer,
    device: &wgpu::Device,
    rt: &RuntimeCore,
) {
    renderer.build_surfaces(device, &rt.surfaces, rt.live_notifier());
}

#[cfg(feature = "media")]
fn prepare_gpu_surfaces_impl(
    renderer: &mut crate::render::Renderer,
    device: &wgpu::Device,
    queue: &wgpu::Queue,
    rt: &RuntimeCore,
    size: (u32, u32),
) {
    renderer.prepare_surfaces(device, queue, &rt.surfaces, size);
}

/// Registers the video/native-surface subsystem hooks on first `El::native_surface`, `El::video`,
/// or `Runtime::surfaces` / `Runtime::surfaces_mut` use.
#[cfg(feature = "media")]
#[inline]
pub(crate) fn register_video() {
    if VIDEO_HOOK.get().is_some() {
        return;
    }
    register_video_cold();
}

#[cfg(feature = "media")]
#[cold]
#[inline(never)]
fn register_video_cold() {
    VIDEO_HOOK.register(VideoHooks {
        paint_surface: paint::content::video::paint_surface_leaf,
        snapshot_surface: paint::content::video::snapshot_surface_leaf,
        fold_unpulled: paint::content::video::fold_unpulled,
        has_pull_video: paint::content::video::has_pull_video,
        inspect_videos: paint::content::video::inspect_videos,
        build_gpu_surfaces: build_gpu_surfaces_impl,
        prepare_gpu_surfaces: prepare_gpu_surfaces_impl,
        enable_playback: crate::video::enable_playback,
        #[cfg(target_os = "windows")]
        video_layer: crate::video::layer,
        #[cfg(target_os = "windows")]
        video_layer_showing: crate::video::layer_showing,
        #[cfg(target_os = "windows")]
        video_unlayer: crate::video::unlayer,
    });
    if WINDOWED_PLAYBACK.load(Ordering::Acquire) {
        crate::video::enable_playback();
    }
}

/// Returns the registered video/native-surface hooks, or `None` if no video/surface element or
/// `Runtime::surfaces` API has been used in this process.
#[cfg(feature = "media")]
#[inline(always)]
pub(crate) fn video() -> Option<&'static VideoHooks> {
    VIDEO_HOOK.get()
}

/// Notes that a windowed shell is running and enables `crate::video` playback immediately if the
/// video hook is already registered (otherwise `register_video_cold` enables it on first use).
#[cfg(feature = "media")]
#[cfg_attr(all(target_arch = "wasm32", not(feature = "web-video")), allow(dead_code))]
#[inline]
pub(crate) fn enable_video_playback() {
    WINDOWED_PLAYBACK.store(true, Ordering::Release);
    if let Some(h) = video() {
        (h.enable_playback)();
    }
}

#[cfg(feature = "media")]
#[inline]
pub(in crate::runtime) fn paint_surface_leaf(
    ctx: paint::content::video::SurfacePaintCtx<'_>,
    surface: &crate::NativeSurface,
    args: paint::content::video::SurfaceLeafArgs,
    video_clock: crate::video::Clock,
    video_signature: &mut u64,
) {
    let Some(h) = video() else {
        debug_assert!(
            false,
            "NativeSurface leaf painted without video hook registered"
        );
        return;
    };
    (h.paint_surface)(ctx, surface, args, video_clock, video_signature);
}

#[cfg(feature = "media")]
#[inline]
pub(in crate::runtime) fn snapshot_surface_leaf(
    rt: &mut RuntimeCore,
    i: usize,
    dims: (f32, f32, f64),
    key: Option<&str>,
    video_clock: crate::video::Clock,
    video_signature: &mut u64,
) {
    let Some(h) = video() else {
        debug_assert!(
            false,
            "NativeSurface snapshot painted without video hook registered"
        );
        return;
    };
    (h.snapshot_surface)(rt, i, dims, key, video_clock, video_signature);
}

#[cfg(feature = "media")]
#[inline]
pub(in crate::runtime) fn fold_unpulled_video(
    signature: u64,
    surface: &crate::NativeSurface,
) -> u64 {
    let Some(h) = video() else {
        debug_assert!(
            false,
            "unpulled NativeSurface folded without video hook registered"
        );
        return signature;
    };
    (h.fold_unpulled)(signature, surface)
}

#[cfg(feature = "media")]
#[inline]
pub(in crate::runtime) fn has_pull_video(surfaces: &[crate::native_surface::SurfaceDraw]) -> bool {
    let Some(h) = video() else {
        debug_assert!(
            surfaces.is_empty(),
            "SurfaceDraw present without video hook registered"
        );
        return false;
    };
    (h.has_pull_video)(surfaces)
}

#[cfg(feature = "media")]
#[inline]
pub(in crate::runtime) fn inspect_videos(
    nodes: &[types::Node],
) -> HashMap<String, crate::video::Snapshot> {
    let Some(h) = video() else {
        return HashMap::default();
    };
    (h.inspect_videos)(nodes)
}

#[cfg(feature = "media")]
#[inline]
pub(crate) fn build_gpu_surfaces(
    renderer: &mut crate::render::Renderer,
    device: &wgpu::Device,
    rt: &RuntimeCore,
) {
    let Some(h) = video() else {
        debug_assert!(
            rt.surfaces.is_empty(),
            "GPU surfaces queued without video hook registered"
        );
        return;
    };
    (h.build_gpu_surfaces)(renderer, device, rt);
}

#[cfg(feature = "media")]
#[inline]
pub(crate) fn prepare_gpu_surfaces(
    renderer: &mut crate::render::Renderer,
    device: &wgpu::Device,
    queue: &wgpu::Queue,
    rt: &RuntimeCore,
    size: (u32, u32),
) {
    let Some(h) = video() else {
        debug_assert!(
            rt.surfaces.is_empty(),
            "GPU surfaces prepared without video hook registered"
        );
        return;
    };
    (h.prepare_gpu_surfaces)(renderer, device, queue, rt, size);
}

/// Dispatch table for custom [`ElementShader`](crate::ElementShader) layer emission, status
/// polling/watching, and shader prewarming.
pub(in crate::runtime) struct ShaderHooks {
    pub(in crate::runtime) emit_layer: fn(
        &mut RuntimeCore,
        &crate::el::ElementShader,
        paint::content::shader::ShaderLayerArgs,
        &mut Instance,
    ),
    pub(in crate::runtime) flush_statuses:
        fn(&mut crate::render::Renderer, &crate::render::Gpu, &mut RuntimeCore) -> bool,
    pub(in crate::runtime) watch_shaders:
        fn(&mut crate::render::Renderer, &crate::render::Gpu, &mut RuntimeCore),
    pub(in crate::runtime) set_sync: fn(&mut crate::render::Renderer, bool),
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    pub(in crate::runtime) set_prewarm_shaders:
        fn(&mut crate::render::Renderer, &[crate::ShaderSpec]),
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    pub(in crate::runtime) apply_prewarm_shaders: fn(
        &mut Vec<crate::ShaderSpec>,
        &[crate::ShaderSpec],
        Option<(&crate::render::Gpu, &mut crate::render::Renderer)>,
        &mut RuntimeCore,
    ),
    #[cfg_attr(not(target_os = "windows"), allow(dead_code))]
    pub(in crate::runtime) set_element_shaders:
        fn(&mut crate::render::Renderer, &[crate::render::ElementShaderDraw]),
}

static SHADER_HOOK: HookSlot<ShaderHooks> = HookSlot::new();

fn flush_element_shader_statuses_impl(
    renderer: &mut crate::render::Renderer,
    gpu: &crate::render::Gpu,
    rt: &mut RuntimeCore,
) -> bool {
    rt.sync_shader_statuses_from(|watched, report| {
        renderer.sync_element_shader_statuses(&gpu.device, watched, report);
    })
}

fn watch_element_shaders_impl(
    renderer: &mut crate::render::Renderer,
    gpu: &crate::render::Gpu,
    rt: &mut RuntimeCore,
) {
    let changed = rt.sync_shader_statuses_from(|watched, report| {
        renderer.watch_element_shaders(&gpu.device, watched, report);
    });
    if changed {
        rt.live_wake().notify();
    }
}

fn set_sync_element_shaders_impl(renderer: &mut crate::render::Renderer, sync: bool) {
    renderer.set_sync_element_shaders(sync);
}

fn set_prewarm_shaders_impl(renderer: &mut crate::render::Renderer, specs: &[crate::ShaderSpec]) {
    renderer.set_prewarm_shaders(specs.iter().cloned());
}

fn apply_prewarm_shaders_impl(
    retained: &mut Vec<crate::ShaderSpec>,
    incoming: &[crate::ShaderSpec],
    gpu_and_renderer: Option<(&crate::render::Gpu, &mut crate::render::Renderer)>,
    rt: &mut RuntimeCore,
) {
    let changed =
        rune_render::element_shader::merge_prewarm_specs(retained, incoming.iter().cloned());
    if let Some((gpu, renderer)) = gpu_and_renderer {
        renderer.set_frame_wake(rt.live_wake());
        if changed {
            renderer.set_prewarm_shaders(retained.iter().cloned());
        }
        for spec in incoming {
            renderer.prewarm_shader(&gpu.device, spec);
        }
        watch_element_shaders_impl(renderer, gpu, rt);
    }
}

fn set_element_shaders_impl(
    renderer: &mut crate::render::Renderer,
    shaders: &[crate::render::ElementShaderDraw],
) {
    renderer.set_element_shaders(shaders);
}

/// Registers the custom element-shader subsystem hooks on first shader construction, status query,
/// or prewarm request.
#[inline]
pub(crate) fn register_shader() {
    if SHADER_HOOK.get().is_some() {
        return;
    }
    register_shader_cold();
}

#[cold]
#[inline(never)]
fn register_shader_cold() {
    crate::gpu::register_metal_wgsl_compiler();
    SHADER_HOOK.register(ShaderHooks {
        emit_layer: paint::content::shader::emit_element_shader_layer,
        flush_statuses: flush_element_shader_statuses_impl,
        watch_shaders: watch_element_shaders_impl,
        set_sync: set_sync_element_shaders_impl,
        set_prewarm_shaders: set_prewarm_shaders_impl,
        apply_prewarm_shaders: apply_prewarm_shaders_impl,
        set_element_shaders: set_element_shaders_impl,
    });
}

/// Returns the registered custom element-shader hooks, or `None` if no shader API has been used
/// in this process.
#[inline(always)]
pub(in crate::runtime) fn shader() -> Option<&'static ShaderHooks> {
    SHADER_HOOK.get()
}

#[inline]
pub(in crate::runtime) fn emit_element_shader_layer(
    rt: &mut RuntimeCore,
    shader_spec: &crate::el::ElementShader,
    args: paint::content::shader::ShaderLayerArgs,
    marker: &mut Instance,
) {
    let Some(h) = shader() else {
        debug_assert!(
            false,
            "ElementShader layer emitted without shader hook registered"
        );
        return;
    };
    (h.emit_layer)(rt, shader_spec, args, marker);
}

#[inline]
pub(crate) fn flush_element_shader_statuses(
    renderer: &mut crate::render::Renderer,
    gpu: &crate::render::Gpu,
    rt: &mut RuntimeCore,
) -> bool {
    let Some(h) = shader() else {
        return false;
    };
    (h.flush_statuses)(renderer, gpu, rt)
}

#[inline]
pub(crate) fn watch_element_shaders(
    renderer: &mut crate::render::Renderer,
    gpu: &crate::render::Gpu,
    rt: &mut RuntimeCore,
) {
    if let Some(h) = shader() {
        (h.watch_shaders)(renderer, gpu, rt);
    }
}

#[inline]
pub(crate) fn set_sync_element_shaders(renderer: &mut crate::render::Renderer, sync: bool) {
    if let Some(h) = shader() {
        (h.set_sync)(renderer, sync);
    }
}

/// Forwards `specs` to `renderer.set_prewarm_shaders(...)` whenever the shader hook is registered
/// (including empty slices so reused renderers clear previously registered specs cleanly), and
/// skips when no shader API has been registered in this process.
#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
#[inline]
pub(crate) fn set_prewarm_shaders(
    renderer: &mut crate::render::Renderer,
    specs: &[crate::ShaderSpec],
) {
    let Some(h) = shader() else {
        debug_assert!(
            specs.is_empty(),
            "prewarm shaders set without shader hook registered"
        );
        return;
    };
    (h.set_prewarm_shaders)(renderer, specs);
}

#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
#[inline]
pub(crate) fn apply_prewarm_shaders(
    retained: &mut Vec<crate::ShaderSpec>,
    incoming: &[crate::ShaderSpec],
    gpu_and_renderer: Option<(&crate::render::Gpu, &mut crate::render::Renderer)>,
    rt: &mut RuntimeCore,
) {
    let Some(h) = shader() else {
        debug_assert!(
            incoming.is_empty(),
            "prewarm shaders applied without shader hook registered"
        );
        return;
    };
    (h.apply_prewarm_shaders)(retained, incoming, gpu_and_renderer, rt);
}

#[cfg_attr(not(target_os = "windows"), allow(dead_code))]
#[inline]
pub(crate) fn set_element_shaders(
    renderer: &mut crate::render::Renderer,
    shaders: &[crate::render::ElementShaderDraw],
) {
    let Some(h) = shader() else {
        debug_assert!(
            shaders.is_empty(),
            "element shaders uploaded without shader hook registered"
        );
        return;
    };
    (h.set_element_shaders)(renderer, shaders);
}

#[cfg(test)]
#[path = "hooks_tests.rs"]
mod tests;
