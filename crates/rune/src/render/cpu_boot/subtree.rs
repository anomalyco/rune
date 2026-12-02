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

/// Extracts and paints only the mounted element subtree named `key` into a transparent
/// straight-alpha sRGB [`Pixels`](crate::Pixels) buffer at `rt`'s physical scale.
///
/// When `pool` is `Some`, uses its workers without disturbing the caller's retained tile cache;
/// otherwise paints synchronously on the calling thread.
pub(crate) fn paint_subtree_pixels(
    rt: &mut crate::runtime::RuntimeCore,
    key: &str,
    pool: Option<&Pool>,
) -> Result<crate::Pixels, String> {
    let capture = rt.prepare_subtree_capture(key)?;
    if rt.text.atlas.has_pending_fills() {
        match pool {
            Some(pool) => {
                let _ = fill::fill_with(&mut rt.text.atlas, &|n| PoolExec {
                    pool,
                    extra: n.saturating_sub(1).min(pool.threads().saturating_sub(1)),
                });
            }
            None => {
                let _ = fill::fill_masks(&mut rt.text.atlas, 1);
            }
        }
    }

    let (w, h) = capture.size;
    let mut scene = Scene::new(&capture.instances, &rt.text.atlas, &rt.images, (w, h), [0.0; 4])
        .lcd(false)
        .srgb_blend(capture.srgb_blend)
        .native_surfaces(capture.has_surfaces)
        .fade_stops(capture.fade_stops)
        .font_smoothing(capture.font_smoothing);

    if let Some(why) = scene.needs_gpu() {
        if why.is_degradable() {
            scene = scene.degraded(true);
            if let Some(blocking) = scene.blocking_needs_gpu() {
                return Err(format!("subtree {key:?} requires GPU rendering ({blocking:?})"));
            }
        } else {
            return Err(format!("subtree {key:?} requires GPU rendering ({why:?})"));
        }
    }

    let bins = Bins::of(&scene);
    let tiles: Vec<u32> = (0..bins.tile_count() as u32).collect();
    let mut buf = vec![0u8; (w as usize) * (h as usize) * 4];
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

    crate::render::surface_alpha::premul_to_straight_rgba(&mut buf, true, false);
    let pixels = crate::Pixels::new();
    pixels.set(w, h, buf);
    Ok(pixels)
}
