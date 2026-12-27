//! COLR v0 and v1 colour glyphs (flat layers, gradients, transforms, compositing): Windows'
//! Segoe UI Emoji and Noto Color Emoji. Walks `rune_font`'s paint graph into premultiplied RGBA at
//! the glyph's pixel size, as Skia does for Chromium: each clip a coverage mask from `rune-svg`, each
//! fill a solid colour or gradient evaluated per pixel, layers composited on pop. A glyph is
//! drawn once per size; the image atlas keeps it.

use std::cell::{RefCell, RefMut};
use std::ops::{Deref, DerefMut};

use rune_core::rest_hooks::{register_thread_rest_hook, register_thread_trim_hook};
use rune_font::{
    Affine2D as Transform, Brush, ClipBox, ColorPainter, ColorStop, Colr, CompositeMode, Extend,
    F2Dot14, FOREGROUND_PALETTE_INDEX, FontRef, GlyphId, GlyphScratch, OutlineSink, Rect,
};
use rune_svg::aaa::{Mask, Scratch};
use rune_svg::{Command, Placement, Vector};

const MAX_GLYPH_SCRATCH_BYTES: usize = 512 << 10;
const MAX_RASTER_SCRATCH_BYTES: usize = 512 << 10;
const MAX_PATH_CAP: usize = 2_048;
const MAX_MASK_CAP: usize = 65_536;
const MAX_TS_CAP: usize = 1_024;
const MAX_LAYER_CAP: usize = 16_384;
const MAX_COORDS_CAP: usize = 32;

const ACTIVE_GLYPH_SCRATCH_BYTES: usize = 128 << 10;
const ACTIVE_RASTER_SCRATCH_BYTES: usize = 128 << 10;
const ACTIVE_PATH_CAP: usize = 512;
const ACTIVE_MASK_CAP: usize = 16_384;
const ACTIVE_TS_CAP: usize = 256;
const ACTIVE_LAYER_CAP: usize = 4_096;
const ACTIVE_COORDS_CAP: usize = 16;

/// Maximum simultaneous live layers (including the root layer) for one COLR glyph.
const MAX_COLR_LAYERS: usize = 16;
/// Maximum simultaneous live layer and clip buffer bytes for one COLR glyph (64 MiB).
const MAX_COLR_LIVE_BYTES: usize = 64 << 20;
/// Maximum cumulative layer and clip pixels allocated or cleared for one COLR glyph (16M px).
const MAX_COLR_PIXEL_BUDGET: usize = 16 << 20;

#[derive(Default)]
struct ColrScratch {
    glyph: GlyphScratch,
    raster: Scratch,
    path: Vec<Command>,
    mask: Vec<u8>,
    ts: Vec<f32>,
    layer: Vec<[f32; 4]>,
    coords: Vec<F2Dot14>,
    hooks_registered: bool,
}

fn shrink_vec<T>(v: &mut Vec<T>, max_cap: usize) {
    v.clear();
    if v.capacity() > max_cap {
        v.shrink_to(max_cap);
    }
}

impl ColrScratch {
    #[allow(clippy::too_many_arguments)]
    fn trim_to(
        &mut self,
        glyph_bytes: usize,
        raster_bytes: usize,
        path_cap: usize,
        mask_cap: usize,
        ts_cap: usize,
        layer_cap: usize,
        coords_cap: usize,
    ) {
        self.raster.clear();
        self.raster.shrink_to_cap(raster_bytes);
        shrink_vec(&mut self.path, path_cap);
        shrink_vec(&mut self.mask, mask_cap);
        shrink_vec(&mut self.ts, ts_cap);
        shrink_vec(&mut self.layer, layer_cap);
        shrink_vec(&mut self.coords, coords_cap);
        if !crate::fonts::WEB_PLATFORM_TEXT && self.glyph.allocated_bytes() > glyph_bytes {
            self.glyph = GlyphScratch::new();
        }
    }
}

struct ColrScratchGuard<'a>(RefMut<'a, ColrScratch>);

impl Drop for ColrScratchGuard<'_> {
    fn drop(&mut self) {
        self.0.trim_to(
            MAX_GLYPH_SCRATCH_BYTES,
            MAX_RASTER_SCRATCH_BYTES,
            MAX_PATH_CAP,
            MAX_MASK_CAP,
            MAX_TS_CAP,
            MAX_LAYER_CAP,
            MAX_COORDS_CAP,
        );
    }
}

rune_core::tls::thread_local! {
    static COLR_SCRATCH: RefCell<ColrScratch> = RefCell::new(ColrScratch::default());
}

fn trim_colr_scratch() {
    COLR_SCRATCH
        .try_with(|cell| {
            if let Ok(mut s) = cell.try_borrow_mut() {
                s.trim_to(
                    ACTIVE_GLYPH_SCRATCH_BYTES,
                    ACTIVE_RASTER_SCRATCH_BYTES,
                    ACTIVE_PATH_CAP,
                    ACTIVE_MASK_CAP,
                    ACTIVE_TS_CAP,
                    ACTIVE_LAYER_CAP,
                    ACTIVE_COORDS_CAP,
                );
            }
        })
        .ok();
}

/// Releases this thread's COLR rasterizer scratch buffers on idle rest.
fn shrink_idle_scratch() {
    COLR_SCRATCH
        .try_with(|cell| {
            if let Ok(mut s) = cell.try_borrow_mut() {
                let hooks_registered = s.hooks_registered;
                *s = ColrScratch::default();
                s.hooks_registered = hooks_registered;
            }
        })
        .ok();
}

fn with_colr_scratch<R>(f: impl FnOnce(&mut ColrScratch) -> R) -> R {
    let mut task = Some(f);
    let result = COLR_SCRATCH.try_with(|cell| {
        let run = task.take().expect("colr scratch closure invoked once");
        let Ok(mut borrowed) = cell.try_borrow_mut() else {
            let mut fallback = ColrScratch::default();
            return run(&mut fallback);
        };
        if !borrowed.hooks_registered {
            borrowed.hooks_registered = true;
            register_thread_trim_hook(trim_colr_scratch);
            register_thread_rest_hook(shrink_idle_scratch);
        }
        let mut guard = ColrScratchGuard(borrowed);
        run(&mut guard.0)
    });
    match result {
        Ok(out) => out,
        Err(_) => {
            let mut fallback = ColrScratch::default();
            task.expect("colr scratch closure retained on TLS error")(&mut fallback)
        }
    }
}

/// Glyph `glyph` of `font` as a COLR v1 or v0 image at `size` px, wrapped in `Pixels` with
/// its placement (left, top above the baseline, width, height): None when the font has no COLR
/// entry for it.
pub fn rasterize(
    font: &FontRef<'_>,
    glyph: u32,
    size: f32,
    coords: &[i16],
) -> Option<(rune_image::pixels::Pixels, Placement)> {
    let (rgba, at) = rasterize_rgba(font, glyph, size, coords)?;
    let pixels = rune_image::pixels::Pixels::new();
    pixels.set(at.width, at.height, rgba);
    Some((pixels, at))
}

/// Glyph `glyph` of `font` as COLR v1 or v0 RGBA8 bytes at `size` px.
pub fn rasterize_rgba(
    font: &FontRef<'_>,
    glyph: u32,
    size: f32,
    coords: &[i16],
) -> Option<(Vec<u8>, Placement)> {
    let gid = GlyphId::new(u16::try_from(glyph).ok()?);
    let colr = font.colr().ok()??;
    if colr.v1_paint_ref(gid).is_none() && colr.v0_layers(gid).is_none() {
        return None;
    }
    let upem = font.head().ok()?.units_per_em as f32;
    if upem <= 0.0 || !size.is_finite() || size <= 0.0 {
        return None;
    }
    with_colr_scratch(|scratch| {
        scratch.coords.clear();
        scratch.coords.extend(coords.iter().map(|&c| F2Dot14::from_raw(c)));
        let scale = size / upem;
        let bounds = Colr::glyph_bounds(font, gid, Some(size), &scratch.coords).or_else(|| {
            // No clip box and no outline layers: fall back to the em square across the advance.
            let advance = font.advance_width(gid, Some(size), &scratch.coords)?;
            Some(Rect { x_min: 0.0, y_min: -0.25 * size, x_max: advance, y_max: size })
        })?;
        let (left, top) = (bounds.x_min.floor() as i32, bounds.y_max.ceil() as i32);
        let (w, h) = (
            (bounds.x_max.ceil() as i32 - left).max(0) as u32,
            (top - bounds.y_min.floor() as i32).max(0) as u32,
        );
        if w == 0 || h == 0 || w > 1024 || h > 1024 {
            return None;
        }
        let palette = Palette {
            records: font.cpal().ok().flatten().and_then(|c| c.palette_slice(0)).unwrap_or(&[]),
        };
        // Font units, y up, to image pixels, y down.
        let base = Transform { xx: scale, yx: 0.0, xy: 0.0, yy: -scale, dx: -left as f32, dy: top as f32 };
        let len = (w as usize) * (h as usize);
        let coords: &[F2Dot14] = &scratch.coords;
        let mut painter = Painter {
            font: *font,
            coords,
            palette,
            w,
            h,
            transforms: vec![base],
            glyph_scratch: &mut scratch.glyph,
            clips: vec![Clip { cover: Vec::new(), bounds: [0, 0, w as usize, h as usize], full: true }],
            raster: &mut scratch.raster,
            path: &mut scratch.path,
            mask: &mut scratch.mask,
            ts: &mut scratch.ts,
            layers: LayerGuard::take_zeroed(&mut scratch.layer, len),
            layer_pool: Vec::new(),
            live_bytes: len * std::mem::size_of::<[f32; 4]>(),
            pixels_used: len,
            aborted: false,
        };
        if !matches!(colr.paint(gid, coords, &mut painter), Ok(true)) || painter.aborted {
            return None;
        }
        let rgba: Vec<u8> = painter
            .layers
            .last()?
            .0
            .iter()
            .flat_map(|p| p.map(|c| (c.clamp(0.0, 1.0) * 255.0 + 0.5) as u8))
            .collect();
        Some((rgba, Placement { left, top, width: w, height: h }))
    })
}

/// Palette 0 raw BGRA bytes, read where a paint asks for a colour: Segoe UI Emoji's has thousands
/// of entries and a glyph uses a handful.
struct Palette<'a> {
    records: &'a [u8],
}

impl Palette<'_> {
    /// Straight RGBA in 0..1. 0xFFFF is the text's colour; an emoji's image takes none, so it's black.
    fn color(&self, index: u16, alpha: f32) -> [f32; 4] {
        if index == FOREGROUND_PALETTE_INDEX {
            return [0.0, 0.0, 0.0, alpha];
        }
        let base = index as usize * 4;
        let c = self.records.get(base..base + 4).map_or([0.0, 0.0, 0.0, 1.0], |bgra| {
            [bgra[2], bgra[1], bgra[0], bgra[3]].map(|v| v as f32 / 255.0)
        });
        [c[0], c[1], c[2], c[3] * alpha]
    }

    /// The colour line at `t`, premultiplied, interpolated premultiplied as Skia does so a
    /// stop going transparent doesn't darken.
    fn stop(&self, stops: &[ColorStop], extend: Extend, t: f32) -> [f32; 4] {
        let t = extend_t(extend, t);
        let at = |s: &ColorStop| premul(self.color(s.palette_index, s.alpha));
        let (Some(first), Some(last)) = (stops.first(), stops.last()) else { return [0.0; 4] };
        if t <= first.stop_offset { return at(first); }
        for pair in stops.windows(2) {
            let (a, b) = (&pair[0], &pair[1]);
            if t <= b.stop_offset {
                let k = (t - a.stop_offset) / (b.stop_offset - a.stop_offset).max(1e-6);
                let (pa, pb) = (at(a), at(b));
                return [0, 1, 2, 3].map(|i| pa[i] + (pb[i] - pa[i]) * k);
            }
        }
        at(last)
    }
}

/// Owns a glyph paint's layer stack and returns its root layer buffer (cleared and capped)
/// to `slot` on both normal exit and unwind.
struct LayerGuard<'s> {
    slot: &'s mut Vec<[f32; 4]>,
    layers: Vec<(Vec<[f32; 4]>, CompositeMode)>,
}

impl<'s> LayerGuard<'s> {
    fn take_zeroed(slot: &'s mut Vec<[f32; 4]>, len: usize) -> Self {
        let mut root = std::mem::take(slot);
        root.clear();
        root.resize(len, [0.0; 4]);
        Self { slot, layers: vec![(root, CompositeMode::SrcOver)] }
    }
}

impl Deref for LayerGuard<'_> {
    type Target = Vec<(Vec<[f32; 4]>, CompositeMode)>;

    fn deref(&self) -> &Self::Target {
        &self.layers
    }
}

impl DerefMut for LayerGuard<'_> {
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.layers
    }
}

impl Drop for LayerGuard<'_> {
    fn drop(&mut self) {
        if let Some((first, _)) = self.layers.first_mut() {
            let mut root = std::mem::take(first);
            shrink_vec(&mut root, MAX_LAYER_CAP);
            *self.slot = root;
        }
    }
}

struct Painter<'a, 's> {
    font: FontRef<'a>,
    coords: &'s [F2Dot14],
    palette: Palette<'a>,
    w: u32,
    h: u32,
    transforms: Vec<Transform>,
    glyph_scratch: &'s mut GlyphScratch,
    /// Each the intersection of the clips under it.
    clips: Vec<Clip>,
    /// Premultiplied RGBA layers, each with the mode it merges down with.
    layers: LayerGuard<'s>,
    /// Analytic mask rasterizer scratch buffers, reused across calls via `COLR_SCRATCH`.
    raster: &'s mut Scratch,
    /// Reused outline command buffer for clip and fill glyphs.
    path: &'s mut Vec<Command>,
    /// Reused 8-bit coverage buffer written by `Mask::render_into`.
    mask: &'s mut Vec<u8>,
    /// Reused per-row gradient parameter buffer.
    ts: &'s mut Vec<f32>,
    /// Pooled popped layer buffers, counted in `live_bytes` and evicted before aborting.
    layer_pool: Vec<Vec<[f32; 4]>>,
    /// Live bytes held by `layers`, `layer_pool`, and `clips`.
    live_bytes: usize,
    /// Cumulative layer and clip pixels charged against `MAX_COLR_PIXEL_BUDGET`.
    pixels_used: usize,
    /// Set once a depth, memory, or pixel budget is exceeded so remaining paint ops are skipped.
    aborted: bool,
}

/// Coverage 0..1 over the box (x0, y0, x1, y1) where it may be non-zero, row by row: a fill
/// visits that box alone, and a small clip costs its own size, not the glyph's. Left empty when
/// `full` is `true` (every pixel in `bounds` has coverage 1.0).
struct Clip {
    cover: Vec<f32>,
    bounds: [usize; 4],
    /// Every pixel in `bounds` is fully covered (`cover` stays empty).
    full: bool,
}

/// `a` after `b`: `b` applies first.
fn concat(a: &Transform, b: &Transform) -> Transform {
    Transform {
        xx: a.xx * b.xx + a.xy * b.yx,
        yx: a.yx * b.xx + a.yy * b.yx,
        xy: a.xx * b.xy + a.xy * b.yy,
        yy: a.yx * b.xy + a.yy * b.yy,
        dx: a.xx * b.dx + a.xy * b.dy + a.dx,
        dy: a.yx * b.dx + a.yy * b.dy + a.dy,
    }
}

fn apply(t: &Transform, x: f32, y: f32) -> (f32, f32) {
    (t.xx * x + t.xy * y + t.dx, t.yx * x + t.yy * y + t.dy)
}

fn invert(t: &Transform) -> Option<Transform> {
    let det = t.xx * t.yy - t.xy * t.yx;
    if det.abs() < 1e-12 { return None; }
    let (xx, xy, yx, yy) = (t.yy / det, -t.xy / det, -t.yx / det, t.xx / det);
    Some(Transform { xx, xy, yx, yy, dx: -(xx * t.dx + xy * t.dy), dy: -(yx * t.dx + yy * t.dy) })
}

/// An outline in image pixels, through the current transform.
struct Pen<'t, 'p> {
    t: &'t Transform,
    path: &'p mut Vec<Command>,
}

impl Pen<'_, '_> {
    fn v(&self, x: f32, y: f32) -> Vector {
        let (x, y) = apply(self.t, x, y);
        Vector::new(x, y)
    }
}

impl OutlineSink for Pen<'_, '_> {
    fn move_to(&mut self, x: f32, y: f32) { let v = self.v(x, y); self.path.push(Command::MoveTo(v)); }
    fn line_to(&mut self, x: f32, y: f32) { let v = self.v(x, y); self.path.push(Command::LineTo(v)); }
    fn quad_to(&mut self, cx: f32, cy: f32, x: f32, y: f32) { let (c, v) = (self.v(cx, cy), self.v(x, y)); self.path.push(Command::QuadTo(c, v)); }
    fn curve_to(&mut self, c0x: f32, c0y: f32, c1x: f32, c1y: f32, x: f32, y: f32) {
        let (a, b, v) = (self.v(c0x, c0y), self.v(c1x, c1y), self.v(x, y));
        self.path.push(Command::CurveTo(a, b, v));
    }
    fn close(&mut self) { self.path.push(Command::Close); }
}

impl Painter<'_, '_> {
    fn transform(&self) -> Transform { self.transforms.last().copied().unwrap_or_default() }

    /// Writes `glyph`'s outline in image pixels, through the current transform, into `self.path`.
    fn fill_glyph_path(&mut self, glyph: GlyphId) {
        let t = self.transform();
        self.path.clear();
        let mut pen = Pen { t: &t, path: self.path };
        self.font.outline_glyph(glyph, self.coords, self.glyph_scratch, &mut pen).ok();
    }

    fn abort(&mut self) {
        self.aborted = true;
        self.layer_pool.clear();
    }

    fn charge_pixels(&mut self, px: usize) -> bool {
        let next = self.pixels_used.saturating_add(px);
        if next > MAX_COLR_PIXEL_BUDGET {
            self.abort();
            return false;
        }
        self.pixels_used = next;
        true
    }

    fn reserve_live_bytes(&mut self, bytes: usize) -> bool {
        while self.live_bytes.saturating_add(bytes) > MAX_COLR_LIVE_BYTES {
            let Some(buf) = self.layer_pool.pop() else {
                self.abort();
                return false;
            };
            self.live_bytes = self.live_bytes.saturating_sub(buf.len() * std::mem::size_of::<[f32; 4]>());
        }
        self.live_bytes += bytes;
        true
    }

    fn push_clip_from_path(&mut self) {
        let clip = mask_path(self.path, self.clips.last(), self.raster, self.mask);
        let px = clip.cover.len();
        if !self.charge_pixels(px) || !self.reserve_live_bytes(px * std::mem::size_of::<f32>()) {
            return;
        }
        self.clips.push(clip);
    }
}

/// `path`'s coverage inside `under`: only the box the path and that clip share is rasterised and
/// kept, writing into the caller-reused `mask` buffer.
fn mask_path(path: &[Command], under: Option<&Clip>, raster: &mut Scratch, mask: &mut Vec<u8>) -> Clip {
    let empty = Clip { cover: Vec::new(), bounds: [0; 4], full: false };
    let Some(under) = under else { return empty };
    let (mut lo, mut hi) = ([f32::MAX; 2], [f32::MIN; 2]);
    for v in path.iter().flat_map(|c| match *c {
        Command::MoveTo(a) | Command::LineTo(a) => [Some(a), None, None],
        Command::QuadTo(a, b) => [Some(a), Some(b), None],
        Command::CurveTo(a, b, d) => [Some(a), Some(b), Some(d)],
        Command::Close => [None, None, None],
    }).flatten() {
        lo = [lo[0].min(v.x), lo[1].min(v.y)];
        hi = [hi[0].max(v.x), hi[1].max(v.y)];
    }
    let [ux0, uy0, ux1, uy1] = under.bounds;
    let x0 = (lo[0].floor().max(0.0) as usize).max(ux0);
    let y0 = (lo[1].floor().max(0.0) as usize).max(uy0);
    let x1 = (hi[0].ceil().max(0.0) as usize).min(ux1);
    let y1 = (hi[1].ceil().max(0.0) as usize).min(uy1);
    if x1 <= x0 || y1 <= y0 { return empty; }
    let (bw, bh) = (x1 - x0, y1 - y0);
    mask.clear();
    mask.resize(bw * bh, 0);
    Mask::with_scratch(path, raster)
        .size(bw as u32, bh as u32)
        .offset(Vector::new(-(x0 as f32), -(y0 as f32)))
        .render_into(mask, None);
    let mut cover = Vec::with_capacity(bw * bh);
    if under.full {
        cover.extend(mask.iter().map(|&m| m as f32 * (1.0 / 255.0)));
    } else {
        let uw = ux1 - ux0;
        for y in 0..bh {
            let row = (y0 + y - uy0) * uw + (x0 - ux0);
            cover.extend(
                mask[y * bw..(y + 1) * bw]
                    .iter()
                    .zip(&under.cover[row..row + bw])
                    .map(|(&m, &u)| m as f32 * (1.0 / 255.0) * u),
            );
        }
    }
    Clip { cover, bounds: [x0, y0, x1, y1], full: false }
}

/// Paints `colour` at each pixel centre (x, y) under `clip` over `layer`, source over: one loop
/// per brush kind, the colour inlined.
fn shade(layer: &mut [[f32; 4]], w: usize, clip: &Clip, mut colour: impl FnMut(f32, f32) -> [f32; 4]) {
    let [x0, y0, x1, y1] = clip.bounds;
    if clip.full {
        for y in y0..y1 {
            let row = &mut layer[y * w + x0..y * w + x1];
            for (i, d) in row.iter_mut().enumerate() {
                blend(d, colour((x0 + i) as f32 + 0.5, y as f32 + 0.5), 1.0);
            }
        }
        return;
    }
    let bw = x1 - x0;
    for y in y0..y1 {
        let (row, cover) = (&mut layer[y * w + x0..y * w + x1], &clip.cover[(y - y0) * bw..(y - y0 + 1) * bw]);
        for (i, (d, &m)) in row.iter_mut().zip(cover).enumerate() {
            if m <= 0.0 { continue; }
            blend(d, colour((x0 + i) as f32 + 0.5, y as f32 + 0.5), m);
        }
    }
}

/// A gradient's fill: `line` writes each row's colour-line parameters (NaN where the gradient
/// draws nothing) for pixel centres x = x0 + 0.5.. at y, a whole row in one pass the compiler can
/// vectorise; then each is looked up in `lut` and painted, source over.
#[allow(clippy::too_many_arguments)]
fn shade_line(
    layer: &mut [[f32; 4]],
    w: usize,
    clip: &Clip,
    lut: &[[f32; 4]; 64],
    extend: Extend,
    ts: &mut Vec<f32>,
    mut line: impl FnMut(f32, f32, &mut [f32]),
) {
    let [x0, y0, x1, y1] = clip.bounds;
    let bw = x1 - x0;
    ts.clear();
    ts.resize(bw, 0.0);
    if clip.full {
        for y in y0..y1 {
            line(x0 as f32 + 0.5, y as f32 + 0.5, ts);
            let row = &mut layer[y * w + x0..y * w + x1];
            for (d, &t) in row.iter_mut().zip(ts.iter()) {
                if t.is_nan() { continue; }
                blend(d, lut[(extend_t(extend, t) * 63.0 + 0.5) as usize], 1.0);
            }
        }
        return;
    }
    for y in y0..y1 {
        line(x0 as f32 + 0.5, y as f32 + 0.5, ts);
        let (row, cover) = (&mut layer[y * w + x0..y * w + x1], &clip.cover[(y - y0) * bw..(y - y0 + 1) * bw]);
        for ((d, &m), &t) in row.iter_mut().zip(cover).zip(ts.iter()) {
            if m <= 0.0 || t.is_nan() { continue; }
            blend(d, lut[(extend_t(extend, t) * 63.0 + 0.5) as usize], m);
        }
    }
}

fn blend(d: &mut [f32; 4], c: [f32; 4], m: f32) {
    let a = c[3] * m;
    let k = 1.0 - a;
    *d = [c[0] * m + d[0] * k, c[1] * m + d[1] * k, c[2] * m + d[2] * k, a + d[3] * k];
}

/// Fills `clip` on `layer` with `brush`, whose points are in the space `inv` maps pixels to.
fn fill_brush(
    palette: &Palette<'_>,
    layer: &mut [[f32; 4]],
    w: usize,
    clip: &Clip,
    inv: &Transform,
    brush: &Brush<'_>,
    ts: &mut Vec<f32>,
) {
    // A gradient's colour line, sampled once per fill in 64 steps: finer than one step a pixel
    // at emoji sizes (20-80 px across), and a quarter of 256's setup.
    let line = |stops: &[ColorStop]| std::array::from_fn::<[f32; 4], 64, _>(|i| palette.stop(stops, Extend::Pad, i as f32 / 63.0));
    match *brush {
        Brush::Solid { palette_index, alpha } => {
            let c = premul(palette.color(palette_index, alpha));
            shade(layer, w, clip, |_, _| c);
        }
        Brush::LinearGradient { p0, p1, color_stops, extend } => {
            // t is affine in the pixel's position: t = a x + b y + c.
            let (dx, dy) = (p1.x - p0.x, p1.y - p0.y);
            let len = (dx * dx + dy * dy).max(1e-12);
            let (a, b) = ((inv.xx * dx + inv.yx * dy) / len, (inv.xy * dx + inv.yy * dy) / len);
            let c = ((inv.dx - p0.x) * dx + (inv.dy - p0.y) * dy) / len;
            shade_line(layer, w, clip, &line(color_stops), extend, ts, |x0, y, row_ts| {
                for (i, t) in row_ts.iter_mut().enumerate() { *t = a * (x0 + i as f32) + b * y + c; }
            });
        }
        Brush::RadialGradient { c0, r0, c1, r1, color_stops, extend } => {
            // The two-point conical gradient's parameter at each pixel: the largest t with
            // |p - c(t)| = r(t) and r(t) >= 0, its constants hoisted and its divisions made products.
            let (cdx, cdy, dr) = (c1.x - c0.x, c1.y - c0.y, r1 - r0);
            let a = cdx * cdx + cdy * cdy - dr * dr;
            let (ox, oy) = (inv.dx - c0.x, inv.dy - c0.y);
            let (r0dr, r0r0) = (r0 * dr, r0 * r0);
            let lut = line(color_stops);
            if a.abs() < 1e-6 {
                shade_line(layer, w, clip, &lut, extend, ts, |x0, y, row_ts| for (i, t) in row_ts.iter_mut().enumerate() {
                    let x = x0 + i as f32;
                    let (px, py) = (inv.xx * x + inv.xy * y + ox, inv.yx * x + inv.yy * y + oy);
                    let b = px * cdx + py * cdy + r0dr;
                    let v = (px * px + py * py - r0r0) / (2.0 * b);
                    *t = if b.abs() < 1e-6 || r0 + v * dr < 0.0 { f32::NAN } else { v };
                });
                return;
            }
            let ia = 1.0 / a;
            shade_line(layer, w, clip, &lut, extend, ts, |x0, y, row_ts| for (i, t) in row_ts.iter_mut().enumerate() {
                let x = x0 + i as f32;
                let (px, py) = (inv.xx * x + inv.xy * y + ox, inv.yx * x + inv.yy * y + oy);
                let b = px * cdx + py * cdy + r0dr;
                let disc = b * b - a * (px * px + py * py - r0r0);
                let s = disc.max(0.0).sqrt();
                let (t1, t2) = ((b + s) * ia, (b - s) * ia);
                let (hi, lo) = (t1.max(t2), t1.min(t2));
                let v = if r0 + hi * dr >= 0.0 { hi } else if r0 + lo * dr >= 0.0 { lo } else { f32::NAN };
                *t = if disc < 0.0 { f32::NAN } else { v };
            });
        }
        Brush::SweepGradient { c0, start_angle, end_angle, color_stops, extend } => {
            let span = end_angle - start_angle;
            shade_line(layer, w, clip, &line(color_stops), extend, ts, |x0, y, row_ts| for (i, t) in row_ts.iter_mut().enumerate() {
                let p = apply(inv, x0 + i as f32, y);
                // Clockwise degrees in font space (y up), as `rune_font` hands them over.
                let angle = (-(p.1 - c0.y).atan2(p.0 - c0.x).to_degrees()).rem_euclid(360.0);
                *t = if span.abs() > 1e-6 { (angle - start_angle) / span } else { 0.0 };
            });
        }
    }
}
/// `t` on the colour line's 0..1 as `extend` carries it past the ends.
fn extend_t(extend: Extend, t: f32) -> f32 {
    match extend {
        Extend::Repeat => t - t.floor(),
        Extend::Reflect => { let m = t.rem_euclid(2.0); if m > 1.0 { 2.0 - m } else { m } }
        Extend::Pad => t.clamp(0.0, 1.0),
    }
}

fn premul(c: [f32; 4]) -> [f32; 4] { [c[0] * c[3], c[1] * c[3], c[2] * c[3], c[3]] }

fn composite(mode: CompositeMode, src: [f32; 4], dst: [f32; 4]) -> [f32; 4] {
    let (sa, da) = (src[3], dst[3]);
    let over = |i: usize| src[i] + dst[i] * (1.0 - sa);
    match mode {
        CompositeMode::Clear => [0.0; 4],
        CompositeMode::Src => src,
        CompositeMode::Dest => dst,
        CompositeMode::DestOver => [0, 1, 2, 3].map(|i| dst[i] + src[i] * (1.0 - da)),
        CompositeMode::SrcIn => src.map(|c| c * da),
        CompositeMode::DestIn => dst.map(|c| c * sa),
        CompositeMode::SrcOut => src.map(|c| c * (1.0 - da)),
        CompositeMode::DestOut => dst.map(|c| c * (1.0 - sa)),
        // Per pixel: the result is built on the stack (no heap `Vec` per composited pixel).
        CompositeMode::SrcAtop => {
            let c = |i: usize| src[i] * da + dst[i] * (1.0 - sa);
            [c(0), c(1), c(2), da]
        }
        CompositeMode::DestAtop => {
            let c = |i: usize| dst[i] * sa + src[i] * (1.0 - da);
            [c(0), c(1), c(2), sa]
        }
        CompositeMode::Xor => [0, 1, 2, 3].map(|i| src[i] * (1.0 - da) + dst[i] * (1.0 - sa)),
        CompositeMode::Plus => [0, 1, 2, 3].map(|i| (src[i] + dst[i]).min(1.0)),
        CompositeMode::Multiply => {
            let c = |i: usize| src[i] * dst[i] + src[i] * (1.0 - da) + dst[i] * (1.0 - sa);
            [c(0), c(1), c(2), sa + da - sa * da]
        }
        CompositeMode::Screen => [0, 1, 2, 3].map(|i| src[i] + dst[i] - src[i] * dst[i]),
        // The rest of the separable and non-separable blend modes are rare in emoji fonts:
        // drawn over, as a renderer that lacks one does.
        _ => [over(0), over(1), over(2), over(3)],
    }
}

impl ColorPainter for Painter<'_, '_> {
    fn push_transform(&mut self, transform: Transform) {
        if self.aborted { return; }
        let t = concat(&self.transform(), &transform);
        self.transforms.push(t);
    }

    fn pop_transform(&mut self) {
        if !self.aborted && self.transforms.len() > 1 { self.transforms.pop(); }
    }

    fn push_clip_glyph(&mut self, glyph_id: GlyphId) {
        if self.aborted { return; }
        self.fill_glyph_path(glyph_id);
        self.push_clip_from_path();
    }

    fn push_clip_box(&mut self, b: ClipBox) {
        if self.aborted { return; }
        let t = self.transform();
        let corners = [(b.x_min, b.y_min), (b.x_max, b.y_min), (b.x_max, b.y_max), (b.x_min, b.y_max)];
        self.path.clear();
        for (i, &(x, y)) in corners.iter().enumerate() {
            let (x, y) = apply(&t, x, y);
            self.path.push(if i == 0 {
                Command::MoveTo(Vector::new(x, y))
            } else {
                Command::LineTo(Vector::new(x, y))
            });
        }
        self.path.push(Command::Close);
        self.push_clip_from_path();
    }

    fn pop_clip(&mut self) {
        if !self.aborted && self.clips.len() > 1
            && let Some(clip) = self.clips.pop()
        {
            self.live_bytes = self.live_bytes.saturating_sub(clip.cover.len() * std::mem::size_of::<f32>());
        }
    }

    fn fill(&mut self, brush: Brush<'_>) {
        if self.aborted { return; }
        let Some(inv) = invert(&self.transform()) else { return };
        let w = self.w as usize;
        let (Some(clip), Some((layer, _))) = (self.clips.last(), self.layers.last_mut()) else { return };
        fill_brush(&self.palette, layer, w, clip, &inv, &brush, self.ts);
    }

    /// Most of an emoji's paints: a glyph's shape filled, its mask used once and not kept as a clip.
    fn fill_glyph(&mut self, glyph_id: GlyphId, brush_transform: Option<Transform>, brush: Brush<'_>) {
        if self.aborted { return; }
        self.fill_glyph_path(glyph_id);
        let clip = mask_path(self.path, self.clips.last(), self.raster, self.mask);
        let t = brush_transform.map_or(self.transform(), |b| concat(&self.transform(), &b));
        let Some(inv) = invert(&t) else { return };
        let w = self.w as usize;
        let Some((layer, _)) = self.layers.last_mut() else { return };
        fill_brush(&self.palette, layer, w, &clip, &inv, &brush, self.ts);
    }

    fn push_layer(&mut self, composite_mode: CompositeMode) {
        if self.aborted { return; }
        let len = (self.w as usize) * (self.h as usize);
        if self.layers.len() >= MAX_COLR_LAYERS || !self.charge_pixels(len) {
            self.abort();
            return;
        }
        let buf = if let Some(mut reused) = self.layer_pool.pop() {
            reused.fill([0.0; 4]);
            reused
        } else {
            let bytes = len * std::mem::size_of::<[f32; 4]>();
            if !self.reserve_live_bytes(bytes) { return; }
            let mut fresh = Vec::new();
            if fresh.try_reserve_exact(len).is_err() {
                self.live_bytes = self.live_bytes.saturating_sub(bytes);
                self.abort();
                return;
            }
            fresh.resize(len, [0.0; 4]);
            fresh
        };
        self.layers.push((buf, composite_mode));
    }

    fn pop_layer(&mut self) {
        if self.aborted || self.layers.len() < 2 { return; }
        let Some((top, mode)) = self.layers.pop() else { return };
        let (w, h) = (self.w as usize, self.h as usize);
        let [x0, y0, x1, y1] = self.clips.last().map_or([0, 0, w, h], |c| c.bounds);
        if let Some((under, _)) = self.layers.last_mut() {
            for y in y0..y1 {
                let row = y * w;
                for (d, s) in under[row + x0..row + x1].iter_mut().zip(&top[row + x0..row + x1]) {
                    *d = composite(mode, *s, *d);
                }
            }
        }
        self.layer_pool.push(top);
    }
}

#[cfg(test)]
#[path = "colr_tests.rs"]
mod tests;
