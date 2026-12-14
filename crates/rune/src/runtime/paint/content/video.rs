//! Native surface and video leaf pulling, snapshot warning, and inspection helpers, dispatched
//! lazily through [`crate::runtime::hooks`] so apps without `El::video` / `El::native_surface`
//! dead-strip the media paint and GPU surface pipeline under LTO.

use super::*;

/// Geometry and clipping parameters for painting one `El::native_surface` / `El::video` leaf.
#[derive(Clone, Copy)]
pub(in crate::runtime) struct SurfaceLeafArgs {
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

/// Pulls the latest video frame (if any) for node `i`'s `NativeSurface` and pushes its
/// [`crate::native_surface::SurfaceDraw`] onto `rt.surfaces`.
pub(in crate::runtime) fn paint_surface_leaf(
    rt: &mut RuntimeCore,
    i: usize,
    args: SurfaceLeafArgs,
    video_clock: crate::video::Clock,
    video_signature: &mut u64,
) {
    let n = &rt.tree.nodes[i];
    let Some((surface, fit)) = &n.vis.surface else {
        return;
    };
    let [rx, ry, w, h] = args.rect;
    let drawn_px = drawn_pixel_size(w, h);
    if let Some(pulled) = surface.pull_video(video_clock, rt.frame.live.waker(), drawn_px) {
        rt.paint
            .add_video_decode_ms(pulled.decode.as_secs_f64() * 1000.0);
        // A clip whose next picture isn't due for a while wakes the window
        // then, instead of drawing every refresh in between.
        let wait = pulled
            .due
            .map(|due| due.saturating_duration_since(crate::time::now()).as_secs_f64());
        match wait {
            Some(wait) if pulled.active && wait > crate::video::WAKE_MIN => {
                let wake = rt.clock + wait;
                rt.paint.keep.cycles.other_deadline();
                rt.motion
                    .arm_loop_wake(wake, args.now + wait * rt.time_scale as f64);
            }
            _ => rt.paint.videos_active |= pulled.active,
        }
        *video_signature = crate::video::fold(*video_signature, pulled.generation, surface.key());
    }
    let invert_surface = rt.host.system_invert_colors && n.ignores_invert_colors();
    rt.surfaces.push(
        crate::native_surface::SurfaceDraw {
            surface: surface.clone(),
            fit: *fit,
            place: n.vis.surface_place,
            filter: n.vis.image_filter,
            before_instance: rt.instances.len() as u32,
            rect: [rx, ry, w, h],
            radii: args.radii,
            clip: args.clip,
            fade: crate::render::pack_fade(args.fade, args.fade_origin, args.clip),
            opacity: args.opacity,
        }
        .with_invert_colors(invert_surface),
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
pub(in crate::runtime) fn fold_unpulled(signature: u64, surface: &crate::NativeSurface) -> u64 {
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
                n.vis.surface.as_ref()?.0.video()?.snapshot(),
            ))
        })
        .collect()
}
