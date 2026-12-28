//! Paint-internal lazy `OnceLock` dispatchers for optional heavy subsystems (vector/shape,
//! video/native-surface, inline icon, and custom element shader) whose callbacks take or return
//! paint-only types moving into `crates/rune-runtime-paint`.
//!
//! Each slot is gated strictly on `crate::el::used::USED_{VECTOR,VIDEO,ICON,SHADER}` (which the
//! element constructors and `runtime::hooks::register_{video,shader}` set on first use) so Thin
//! LTO continues to dead-strip unused subsystems whenever an application never constructs them.

#![forbid(unsafe_code)]

use std::sync::atomic::Ordering;

use crate::color::Color;
use crate::render::Instance;
use crate::runtime::RuntimeCore;
use crate::runtime::hooks::HookSlot;

use super::content::icon::IconPaint;
use super::content::shader::ShaderLayerArgs;
use super::content::shape_patch::{LoopShapePlan, PaintContentShapePatchCoreExt, ShapeEmitArgs};
#[cfg(feature = "media")]
use super::content::video::{SurfaceLeafArgs, SurfacePaintCtx};
use super::shape::{RectSnap, ShapeEmitFlags};

#[allow(clippy::type_complexity)]
struct VectorPaintOnlyHooks {
    push_shape: fn(
        &mut Vec<Instance>,
        &crate::Shape,
        [f32; 2],
        [f32; 2],
        f32,
        f32,
        RectSnap,
        Option<(f32, [f32; 2])>,
        f32,
        bool,
        [f32; 4],
        [f32; 4],
        Option<&mut crate::text::outline::OutlineStore>,
    ) -> ShapeEmitFlags,
    push_rotated_box: fn(
        &mut Vec<Instance>,
        [f32; 4],
        [f32; 4],
        [f32; 4],
        [f32; 4],
        f32,
        f32,
        (f32, [f32; 2]),
        [f32; 4],
        [f32; 4],
    ),
    emit_shape_instances: fn(
        &mut Vec<Instance>,
        &crate::Shape,
        &ShapeEmitArgs,
        f32,
        bool,
        Option<&mut crate::text::outline::OutlineStore>,
        Option<&mut crate::pixels::ImageAtlas>,
    ) -> ShapeEmitFlags,
    begin_stroke_frame: fn(),
    end_stroke_frame: fn(),
    plan_loop_shape_splices: fn(&mut RuntimeCore) -> Result<LoopShapePlan, &'static str>,
    predict_loop_shape_splices: fn(&mut RuntimeCore, LoopShapePlan, &mut [Instance]),
    apply_loop_shape_splices: fn(&mut RuntimeCore, LoopShapePlan),
}

static VECTOR_HOOK: HookSlot<VectorPaintOnlyHooks> = HookSlot::new();

#[cold]
#[inline(never)]
fn register_vector_cold() {
    VECTOR_HOOK.register(VectorPaintOnlyHooks {
        push_shape: super::shape::push_shape,
        push_rotated_box: super::shape::push_rotated_box,
        emit_shape_instances: super::content::shape_patch::emit_shape_instances,
        begin_stroke_frame: super::shape::begin_stroke_frame,
        end_stroke_frame: super::shape::end_stroke_frame,
        plan_loop_shape_splices: <RuntimeCore as PaintContentShapePatchCoreExt>::plan_loop_shape_splices_impl,
        predict_loop_shape_splices: <RuntimeCore as PaintContentShapePatchCoreExt>::predict_loop_shape_splices_impl,
        apply_loop_shape_splices: <RuntimeCore as PaintContentShapePatchCoreExt>::apply_loop_shape_splices_impl,
    });
}

#[inline(always)]
fn vector() -> Option<&'static VectorPaintOnlyHooks> {
    if let Some(h) = VECTOR_HOOK.get() {
        return Some(h);
    }
    if crate::el::used::USED_VECTOR.load(Ordering::Relaxed) {
        register_vector_cold();
        return VECTOR_HOOK.get();
    }
    None
}

#[allow(clippy::too_many_arguments)]
#[inline]
#[doc(hidden)]
pub fn push_shape(
    out: &mut Vec<Instance>,
    shape: &crate::Shape,
    origin: [f32; 2],
    k: [f32; 2],
    k_px: f32,
    stroke_k_px: f32,
    rect_snap: RectSnap,
    direct_turn: Option<(f32, [f32; 2])>,
    o: f32,
    srgb: bool,
    clip: [f32; 4],
    fade: [f32; 4],
    outlines: Option<&mut crate::text::outline::OutlineStore>,
) -> ShapeEmitFlags {
    let Some(h) = vector() else {
        debug_assert!(false, "push_shape dispatched without vector hook registered");
        return ShapeEmitFlags::default();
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
        o,
        srgb,
        clip,
        fade,
        outlines,
    )
}

#[allow(clippy::too_many_arguments)]
#[inline]
#[doc(hidden)]
pub fn push_rotated_box(
    out: &mut Vec<Instance>,
    rect: [f32; 4],
    radii: [f32; 4],
    fill: [f32; 4],
    border: [f32; 4],
    bw: f32,
    opacity: f32,
    direct_turn: (f32, [f32; 2]),
    clip: [f32; 4],
    fade: [f32; 4],
) {
    let Some(h) = vector() else {
        debug_assert!(false, "push_rotated_box dispatched without vector hook registered");
        return;
    };
    (h.push_rotated_box)(out, rect, radii, fill, border, bw, opacity, direct_turn, clip, fade);
}

#[inline]
#[doc(hidden)]
pub fn emit_shape_instances(
    out: &mut Vec<Instance>,
    shape: &crate::Shape,
    args: &ShapeEmitArgs,
    s: f32,
    srgb: bool,
    outlines: Option<&mut crate::text::outline::OutlineStore>,
    images: Option<&mut crate::pixels::ImageAtlas>,
) -> ShapeEmitFlags {
    let Some(h) = vector() else {
        debug_assert!(
            false,
            "emit_shape_instances dispatched without vector hook registered"
        );
        return ShapeEmitFlags::default();
    };
    (h.emit_shape_instances)(out, shape, args, s, srgb, outlines, images)
}

#[inline]
#[doc(hidden)]
pub fn begin_stroke_frame() {
    if let Some(h) = vector() {
        (h.begin_stroke_frame)();
    }
}

#[inline]
#[doc(hidden)]
pub fn end_stroke_frame() {
    if let Some(h) = vector() {
        (h.end_stroke_frame)();
    }
}

#[inline]
#[doc(hidden)]
pub fn plan_loop_shape_splices(rt: &mut RuntimeCore) -> Result<LoopShapePlan, &'static str> {
    let Some(h) = vector() else {
        debug_assert!(
            !rt.tree.has_versioned_shapes(),
            "versioned shape mounted without vector hook registered"
        );
        return Err("versioned shape changed");
    };
    (h.plan_loop_shape_splices)(rt)
}

#[inline]
#[doc(hidden)]
pub fn predict_loop_shape_splices(
    rt: &mut RuntimeCore,
    plan: LoopShapePlan,
    predicted: &mut [Instance],
) {
    let Some(h) = vector() else {
        debug_assert!(
            false,
            "predict_loop_shape_splices dispatched without vector hook registered"
        );
        return;
    };
    (h.predict_loop_shape_splices)(rt, plan, predicted);
}

#[inline]
#[doc(hidden)]
pub fn apply_loop_shape_splices(rt: &mut RuntimeCore, plan: LoopShapePlan) {
    let Some(h) = vector() else {
        debug_assert!(
            false,
            "apply_loop_shape_splices dispatched without vector hook registered"
        );
        return;
    };
    (h.apply_loop_shape_splices)(rt, plan);
}

#[cfg(feature = "media")]
#[allow(clippy::type_complexity)]
struct VideoPaintOnlyHooks {
    paint_surface: fn(
        SurfacePaintCtx<'_>,
        &rune_core::hosted_surface::HostedSurface,
        SurfaceLeafArgs,
        crate::native_surface::Clock,
        &mut u64,
    ),
    snapshot_surface: fn(
        &mut RuntimeCore,
        usize,
        (f32, f32, f64),
        Option<&str>,
        crate::native_surface::Clock,
        &mut u64,
    ),
    fold_unpulled: fn(u64, &rune_core::hosted_surface::HostedSurface) -> u64,
}

#[cfg(feature = "media")]
static VIDEO_HOOK: HookSlot<VideoPaintOnlyHooks> = HookSlot::new();

#[cfg(feature = "media")]
#[cold]
#[inline(never)]
fn register_video_cold() {
    VIDEO_HOOK.register(VideoPaintOnlyHooks {
        paint_surface: super::content::video::paint_surface_leaf,
        snapshot_surface: super::content::video::snapshot_surface_leaf,
        fold_unpulled: super::content::video::fold_unpulled,
    });
}

#[cfg(feature = "media")]
#[inline(always)]
fn video() -> Option<&'static VideoPaintOnlyHooks> {
    if let Some(h) = VIDEO_HOOK.get() {
        return Some(h);
    }
    if crate::el::used::USED_VIDEO.load(Ordering::Relaxed) {
        register_video_cold();
        return VIDEO_HOOK.get();
    }
    None
}

#[cfg(feature = "media")]
#[inline]
#[doc(hidden)]
pub fn paint_surface_leaf(
    ctx: SurfacePaintCtx<'_>,
    surface: &rune_core::hosted_surface::HostedSurface,
    args: SurfaceLeafArgs,
    video_clock: crate::native_surface::Clock,
    video_signature: &mut u64,
) {
    let Some(h) = video() else {
        debug_assert!(false, "NativeSurface leaf painted without video hook registered");
        return;
    };
    (h.paint_surface)(ctx, surface, args, video_clock, video_signature);
}

#[cfg(feature = "media")]
#[inline]
#[doc(hidden)]
pub fn snapshot_surface_leaf(
    rt: &mut RuntimeCore,
    i: usize,
    dims: (f32, f32, f64),
    key: Option<&str>,
    video_clock: crate::native_surface::Clock,
    video_signature: &mut u64,
) {
    let Some(h) = video() else {
        debug_assert!(false, "NativeSurface snapshot painted without video hook registered");
        return;
    };
    (h.snapshot_surface)(rt, i, dims, key, video_clock, video_signature);
}

#[cfg(feature = "media")]
#[inline]
#[doc(hidden)]
pub fn fold_unpulled_video(
    signature: u64,
    surface: &rune_core::hosted_surface::HostedSurface,
) -> u64 {
    let Some(h) = video() else {
        debug_assert!(false, "unpulled NativeSurface folded without video hook registered");
        return signature;
    };
    (h.fold_unpulled)(signature, surface)
}

#[allow(clippy::type_complexity)]
struct IconPaintOnlyHooks {
    paint_inline_icon: fn(
        IconPaint<'_>,
        &'static crate::text::Icon,
        u32,
        f32,
        [f32; 2],
        Color,
        crate::AnimRate,
        crate::AnimPlayback,
        u64,
    ),
}

static ICON_HOOK: HookSlot<IconPaintOnlyHooks> = HookSlot::new();

#[allow(clippy::too_many_arguments)]
fn paint_inline_icon_impl(
    mut target: IconPaint<'_>,
    icon: &'static crate::text::Icon,
    px: u32,
    drawn: f32,
    at: [f32; 2],
    fg: Color,
    rate: crate::AnimRate,
    playback: crate::AnimPlayback,
    scope_id: u64,
) {
    target.inline(icon, px, drawn, at, fg, rate, playback, scope_id);
}

#[cold]
#[inline(never)]
fn register_icon_cold() {
    ICON_HOOK.register(IconPaintOnlyHooks {
        paint_inline_icon: paint_inline_icon_impl,
    });
}

#[inline(always)]
fn icon() -> Option<&'static IconPaintOnlyHooks> {
    if let Some(h) = ICON_HOOK.get() {
        return Some(h);
    }
    if crate::el::used::USED_ICON.load(Ordering::Relaxed) {
        register_icon_cold();
        return ICON_HOOK.get();
    }
    None
}

#[allow(clippy::too_many_arguments)]
#[inline]
#[doc(hidden)]
pub fn paint_inline_icon(
    paint: IconPaint<'_>,
    ic: &'static crate::text::Icon,
    px: u32,
    drawn: f32,
    at: [f32; 2],
    fg: Color,
    rate: crate::AnimRate,
    playback: crate::AnimPlayback,
    scope_id: u64,
) {
    let Some(h) = icon() else {
        debug_assert!(false, "paint_inline_icon dispatched without icon hook registered");
        return;
    };
    (h.paint_inline_icon)(paint, ic, px, drawn, at, fg, rate, playback, scope_id);
}

struct ShaderPaintOnlyHooks {
    emit_layer: fn(&mut RuntimeCore, &crate::el::ElementShader, ShaderLayerArgs, &mut Instance),
}

static SHADER_HOOK: HookSlot<ShaderPaintOnlyHooks> = HookSlot::new();

#[cold]
#[inline(never)]
fn register_shader_cold() {
    SHADER_HOOK.register(ShaderPaintOnlyHooks {
        emit_layer: super::content::shader::emit_element_shader_layer,
    });
}

#[inline(always)]
fn shader() -> Option<&'static ShaderPaintOnlyHooks> {
    if let Some(h) = SHADER_HOOK.get() {
        return Some(h);
    }
    if crate::el::used::USED_SHADER.load(Ordering::Relaxed) {
        register_shader_cold();
        return SHADER_HOOK.get();
    }
    None
}

#[inline]
#[doc(hidden)]
pub fn emit_element_shader_layer(
    rt: &mut RuntimeCore,
    shader_spec: &crate::el::ElementShader,
    args: ShaderLayerArgs,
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
