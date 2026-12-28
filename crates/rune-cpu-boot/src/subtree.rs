//! Isolated element-subtree pixel capture on the CPU painter.

use super::bin::Bins;
use super::pool::Pool;
use super::{Scene, Target, fill, raster};

struct PoolExec<'p> {
    pool: &'p Pool,
    extra: usize,
}

impl raster::Exec for PoolExec<'_> {
    fn threads(&self) -> usize {
        self.extra + 1
    }

    fn run(&self, job: &(dyn Fn() + Sync)) {
        self.pool.run(self.extra, job);
    }
}

/// Formats a rejected capture out of line: only a failed capture pays for it.
#[cold]
#[inline(never)]
fn subtree_err(args: std::fmt::Arguments<'_>) -> String {
    std::fmt::format(args)
}

/// Paints a prepared isolated [`SubtreeCapture`](rune_paint::SubtreeCapture) (labelled `key`
/// for diagnostics) into a transparent straight-alpha sRGB [`Pixels`](rune_image::Pixels) buffer.
///
/// When `pool` is `Some`, uses its workers without disturbing the caller's retained tile cache;
/// otherwise paints synchronously on the calling thread.
#[doc(hidden)]
pub fn paint_prepared_subtree_pixels(
    capture: &rune_paint::SubtreeCapture<rune_text::FontSmoothing>,
    key: &str,
    atlas: &mut rune_text::Atlas,
    images: &rune_image::pixels::ImageAtlas,
    pool: Option<&Pool>,
) -> Result<rune_image::Pixels, String> {
    let (w, h) = capture.size;
    if w == 0 || h == 0 {
        return Err(subtree_err(format_args!("element {key:?} has zero size")));
    }
    if atlas.has_pending_fills() {
        match pool {
            Some(pool) => {
                let _ = fill::fill_with(atlas, &|n| PoolExec {
                    pool,
                    extra: n.saturating_sub(1).min(pool.threads().saturating_sub(1)),
                });
            }
            None => {
                let _ = fill::fill_masks(atlas, 1);
            }
        }
    }

    let mut scene = Scene::new(&capture.instances, atlas, images, (w, h), [0.0; 4])
        .lcd(false)
        .srgb_blend(capture.srgb_blend)
        .native_surfaces(capture.has_surfaces)
        .fade_stops(capture.fade_stops)
        .backdrop_filters(&capture.backdrop_filters)
        .layer_render_effects(&capture.layer_render_effects)
        .font_smoothing(capture.font_smoothing);

    if let Some(why) = scene.needs_gpu() {
        if why.is_degradable() {
            scene = scene.degraded(true);
            if let Some(blocking) = scene.blocking_needs_gpu() {
                return Err(subtree_err(format_args!("subtree {key:?} requires GPU rendering ({blocking:?})")));
            }
        } else {
            return Err(subtree_err(format_args!("subtree {key:?} requires GPU rendering ({why:?})")));
        }
    }

    let Some(byte_len) = rune_paint::checked_capture_bytes(w, h, rune_paint::MAX_SUBTREE_CAPTURE_BYTES) else {
        return Err(subtree_err(format_args!("element {key:?} ({w}x{h}) exceeds capture size limit")));
    };
    let mut buf = rune_paint::try_alloc_capture_rgba(byte_len)?;
    let bins = Bins::of(&scene);
    let tiles: Vec<u32> = (0..bins.tile_count() as u32).collect();
    let mut target = Target::new(&mut buf, w, h);
    match pool {
        Some(pool) => {
            let extra = (tiles.len() / 24).min(pool.threads().saturating_sub(1));
            let exec = PoolExec { pool, extra };
            let wide = PoolExec { pool, extra: pool.threads().saturating_sub(1) };
            let _ = raster::run(&scene, &bins, &mut target, &tiles, &exec, &wide);
        }
        None => {
            let one = raster::Spawn(1);
            let _ = raster::run(&scene, &bins, &mut target, &tiles, &one, &one);
        }
    }

    rune_paint::premul_to_straight_rgba(&mut buf, true, false);
    let pixels = rune_image::Pixels::new();
    pixels.set(w, h, buf);
    Ok(pixels)
}
