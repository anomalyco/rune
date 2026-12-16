//! Native surface and video leaf pulling, snapshot warning, and inspection helpers, dispatched
//! lazily through [`crate::runtime::hooks`] so apps without `El::video` / `El::native_surface`
//! dead-strip the media paint and GPU surface pipeline under LTO.

use std::sync::Arc;

use super::*;

/// Disjoint runtime fields required to pull and record one `NativeSurface` leaf without borrowing
/// `RuntimeCore::tree` (which remains immutably borrowed across node paint in `primitives.rs`).
pub(in crate::runtime) struct SurfacePaintCtx<'a> {
    pub(in crate::runtime) surfaces: &'a mut Vec<crate::native_surface::SurfaceDraw>,
    pub(in crate::runtime) paint: &'a mut paint_state::PaintState,
    pub(in crate::runtime) motion: &'a mut crate::runtime::tracks::MotionState,
    pub(in crate::runtime) waker: &'a Arc<crate::live::Wake>,
    pub(in crate::runtime) clock: f64,
    pub(in crate::runtime) time_scale: f32,
}

/// Geometry and clipping parameters for painting one `El::native_surface` / `El::video` leaf.
#[derive(Clone, Copy)]
pub(in crate::runtime) struct SurfaceLeafArgs {
    pub(in crate::runtime) fit: crate::SurfaceFit,
    pub(in crate::runtime) place: crate::SurfacePlace,
    pub(in crate::runtime) filter: crate::ImageFilter,
    pub(in crate::runtime) before_instance: u32,
    pub(in crate::runtime) invert_surface: bool,
    pub(in crate::runtime) rect: [f32; 4],
    pub(in crate::runtime) radii: [f32; 4],
    pub(in crate::runtime) clip: [f32; 4],
    pub(in crate::runtime) fade: [f32; 4],
    pub(in crate::runtime) fade_origin: [f32; 4],
    pub(in crate::runtime) opacity: f32,
    pub(in crate::runtime) now: f64,
}

/// Physical drawn pixel bounds for a video/native surface, or `None` when empty or non-finite.
#[inline]
fn drawn_pixel_size(w: f32, h: f32) -> Option<(u32, u32)> {
    (w.is_finite() && h.is_finite() && w > 0.0 && h > 0.0).then(|| {
        (
            w.ceil().clamp(1.0, 16384.0) as u32,
            h.ceil().clamp(1.0, 16384.0) as u32,
        )
    })
}

/// Pulls the latest video frame (if any) for `surface` and pushes its
/// [`crate::native_surface::SurfaceDraw`] onto `ctx.surfaces`.
pub(in crate::runtime) fn paint_surface_leaf(
    ctx: SurfacePaintCtx<'_>,
    surface: &rune_core::hosted_surface::HostedSurface,
    args: SurfaceLeafArgs,
    video_clock: crate::video::Clock,
    video_signature: &mut u64,
) {
    let Some(surface) = surface.downcast_ref::<crate::NativeSurface>() else {
        debug_assert!(false, "HostedSurface did not contain rune_media::NativeSurface");
        return;
    };
    let [rx, ry, w, h] = args.rect;
    let drawn_px = drawn_pixel_size(w, h);
    if let Some(pulled) = surface.pull_video(video_clock, ctx.waker, drawn_px) {
        ctx.paint
            .add_video_decode_ms(pulled.decode.as_secs_f64() * 1000.0);
        // A clip whose next picture isn't due for a while wakes the window
        // then, instead of drawing every refresh in between.
        let wait = pulled
            .due
            .map(|due| due.saturating_duration_since(crate::time::now()).as_secs_f64());
        match wait {
            Some(wait) if pulled.active && wait > crate::video::WAKE_MIN => {
                let wake = ctx.clock + wait;
                ctx.paint.keep.cycles.other_deadline();
                ctx.motion
                    .arm_loop_wake(wake, args.now + wait * ctx.time_scale as f64);
            }
            _ => ctx.paint.videos_active |= pulled.active,
        }
        *video_signature = crate::video::fold(*video_signature, pulled.generation, surface.key());
    }
    ctx.surfaces.push(
        crate::native_surface::SurfaceDraw {
            surface: surface.clone(),
            fit: args.fit,
            place: args.place,
            filter: args.filter,
            before_instance: args.before_instance,
            rect: [rx, ry, w, h],
            radii: args.radii,
            clip: args.clip,
            fade: crate::render::pack_fade(args.fade, args.fade_origin, args.clip),
            opacity: args.opacity,
        }
        .with_invert_colors(args.invert_surface),
    );
}

/// Pulls video frames and records an unsupported-feature warning during static HTML snapshot
/// painting for node `i`'s `NativeSurface`.
pub(in crate::runtime) fn snapshot_surface_leaf(
    rt: &mut RuntimeCore,
    i: usize,
    dims: (f32, f32, f64),
    key: Option<&str>,
    video_clock: crate::video::Clock,
    video_signature: &mut u64,
) {
    let Some((surface, _)) = &rt.tree.nodes[i].vis.surface else {
        return;
    };
    let Some(surface) = surface.downcast_ref::<crate::NativeSurface>() else {
        debug_assert!(false, "HostedSurface did not contain rune_media::NativeSurface");
        return;
    };
    let (w, h, now) = dims;
    let drawn_px = drawn_pixel_size(w, h);
    if let Some(pulled) = surface.pull_video(video_clock, rt.frame.live.waker(), drawn_px) {
        rt.paint
            .add_video_decode_ms(pulled.decode.as_secs_f64() * 1000.0);
        let wait = pulled
            .due
            .map(|due| due.saturating_duration_since(crate::time::now()).as_secs_f64());
        match wait {
            Some(wait) if pulled.active && wait > crate::video::WAKE_MIN => {
                let wake = rt.clock + wait;
                rt.paint.keep.cycles.other_deadline();
                rt.motion
                    .arm_loop_wake(wake, now + wait * rt.time_scale as f64);
            }
            _ => rt.paint.videos_active |= pulled.active,
        }
        *video_signature = crate::video::fold(*video_signature, pulled.generation, surface.key());
    }
    rt.paint.snapshot_warn("native_surface", key);
}

/// Folds an unpulled (off-screen/culled) video surface into the frame's video signature.
#[inline]
pub(in crate::runtime) fn fold_unpulled(
    signature: u64,
    surface: &rune_core::hosted_surface::HostedSurface,
) -> u64 {
    let Some(surface) = surface.downcast_ref::<crate::NativeSurface>() else {
        debug_assert!(false, "HostedSurface did not contain rune_media::NativeSurface");
        return signature;
    };
    crate::video::fold_unpulled(signature, surface)
}

/// Whether any surface draw in `surfaces` carries a pull-driven video player.
#[inline]
pub(in crate::runtime) fn has_pull_video(surfaces: &[crate::native_surface::SurfaceDraw]) -> bool {
    surfaces.iter().any(|s| s.surface.video().is_some())
}

/// Collects mounted video elements' playback state by element path, for `--tree`.
pub(in crate::runtime) fn inspect_videos(
    nodes: &[types::Node],
) -> HashMap<String, crate::video::Snapshot> {
    nodes
        .iter()
        .filter_map(|n| {
            Some((
                n.path.to_string(),
                n.vis.surface.as_ref()?.0.downcast_ref::<crate::NativeSurface>()?.video()?.snapshot(),
            ))
        })
        .collect()
}
