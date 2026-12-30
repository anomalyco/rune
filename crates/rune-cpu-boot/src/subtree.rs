//! Isolated element-subtree pixel capture on the CPU painter.

use std::borrow::Cow;
use std::time::Duration;

use rune_paint::{Instance, Kind};

use super::bin::Bins;
use super::pool::Pool;
use super::{Image, Scene, SmallPages, Target, fill, raster};

/// Bounded wait for reloading released `with_gpu_only(true)` images sampled by a synchronous
/// one-shot CPU subtree capture.
const SUBTREE_IMAGE_RELOAD_TIMEOUT: Duration = Duration::from_secs(5);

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

    // Borrow resident CPU pages up front and leave GPU-backed empty pages unmaterialized until
    // `needs_gpu` and capture-size checks pass, so rejected captures and unrelated `gpu_only`
    // images never allocate or trigger reloads.
    let image_pages: SmallPages<Image<'_>, 4> = images
        .pages
        .iter()
        .map(|p| Image {
            width: p.width,
            data: if !p.data().is_empty() { Cow::Borrowed(p.data()) } else { Cow::Borrowed(&[][..]) },
            page_id: p.page_id(),
            content_gen: p.content_gen(),
        })
        .collect();
    let mut scene = Scene::from_image_pages(&capture.instances, atlas, image_pages, (w, h), [0.0; 4])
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

    let requests = collect_gpu_backed_image_requests(&capture.instances, images);
    if !requests.is_empty() {
        let materialized = images
            .read_pages_rgba_for_capture(&requests, SUBTREE_IMAGE_RELOAD_TIMEOUT)
            .map_err(|reason| subtree_err(format_args!("subtree {key:?} cannot capture image: {reason}")))?;
        for (index, rgba) in materialized {
            let width = images.pages.get(index).map_or(0, |p| p.width);
            let page = Image::untracked(width, Cow::Owned(rgba));
            match &mut scene.images {
                SmallPages::Inline { items, len } if index < *len => items[index] = page,
                SmallPages::Heap(v) if index < v.len() => v[index] = page,
                _ => {}
            }
        }
    }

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

/// Collects half-open `[x0, y0, x1, y1]` texel bounds for `Kind::Image` instances that sample
/// active GPU-backed atlas pages whose CPU `data` buffer was released.
fn collect_gpu_backed_image_requests(
    instances: &[Instance],
    images: &rune_image::pixels::ImageAtlas,
) -> Vec<(usize, Vec<[u32; 4]>)> {
    let mut requests: Vec<(usize, Vec<[u32; 4]>)> = Vec::new();
    for inst in instances {
        if inst.kind() != Some(Kind::Image) {
            continue;
        }
        if !(inst.rect[2] > 0.0 && inst.rect[3] > 0.0 && inst.uv[2] > 0.0 && inst.uv[3] > 0.0)
            || !inst.rect[2].is_finite()
            || !inst.rect[3].is_finite()
            || !inst.params[0].is_finite()
            || inst.params[0] < 0.0
            || !inst.uv[0].is_finite()
            || !inst.uv[1].is_finite()
            || !inst.uv[2].is_finite()
            || !inst.uv[3].is_finite()
        {
            continue;
        }
        let page_idx = inst.params[0] as usize;
        let Some(page) = images.pages.get(page_idx) else { continue };
        if !page.is_active() || !page.data().is_empty() || page.width == 0 || page.height == 0 {
            continue;
        }
        let lo_x = inst.uv[0] as i32;
        let lo_y = inst.uv[1] as i32;
        let hi_x = lo_x.saturating_add((inst.uv[2] as i32).saturating_sub(1).max(0));
        let hi_y = lo_y.saturating_add((inst.uv[3] as i32).saturating_sub(1).max(0));
        if hi_x < 0 || hi_y < 0 {
            continue;
        }
        let x0 = lo_x.max(0) as u32;
        let y0 = lo_y.max(0) as u32;
        let x1 = (hi_x as u32).saturating_add(1).min(page.width);
        let y1 = (hi_y as u32).saturating_add(1).min(page.height);
        if x0 >= x1 || y0 >= y1 {
            continue;
        }
        let rect = [x0, y0, x1, y1];
        if let Some((_, rects)) = requests.iter_mut().find(|(idx, _)| *idx == page_idx) {
            if !rects.contains(&rect) {
                rects.push(rect);
            }
        } else {
            requests.push((page_idx, vec![rect]));
        }
    }
    requests
}
