//! Host-side KaTeX font rasteriser (`rune-font` + `rune-svg` on native, `rune-font` + browser
//! Canvas 2D on `wasm32`) for validated `RM01` display lists.
//!
//! - Zero work at startup: the deflated 20-font KaTeX pack (embedded on native, lazily fetched
//!   on browser `wasm32` via `web_worker`) inflates once on the first math rasterisation, and
//!   each individual TTF is parsed with `rune_font::FontRef` lazily on first use.
//! - Hard texture and memory bounds: `px_w <= 4096`, `px_h <= 4096` (safe on both `ImageAtlas`
//!   8192 and WebGL2 `max_texture_dimension_2d = 4096`), `px_w * px_h <= 1_048_576` (4 MiB max
//!   RGBA against an 8 MiB LRU cache, preventing self-eviction / whole-cache wipes).
//! - All geometry and dashes are clipped to canvas bounds with a hard dash cap (`MAX_DASHES`).

use std::sync::{Arc, Mutex, OnceLock};

use rune::{Color, Pixels};
use rune_font::{Cmap, FontRef, GlyphId, GlyphScratch};
#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
use rune_font::OutlineSink;
#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
use rune_svg::Pixmap;
#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
use rune_svg::aaa::{self, Rule};
#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
use rune_svg::path_stroke::{PathBuf, PathBuilder, PathStroker, Stroke};

pub(super) use super::fallback::PreparedFallbacks;
use super::wire::{DisplayItem, DisplayList, PathCmd};

/// Maximum bitmap width or height in physical pixels (safe on both native 8192 atlas and WebGL2 4096).
pub(super) const MAX_TEXTURE_DIM: u32 = 4096;
/// Maximum total pixels in one math bitmap (1 Mi px = 4 MiB RGBA <= half of the 8 MiB cache).
pub(super) const MAX_CANVAS_PIXELS: u64 = 1_048_576;
/// Maximum logical bounds in points before scaling.
const MAX_LOGICAL_WIDTH: f32 = 4096.0;
const MAX_LOGICAL_HEIGHT: f32 = 1024.0;
/// Maximum dashed segments drawn for any single `\hdashline` / proof-tree rule.
pub(super) const MAX_DASHES: usize = 2048;
/// Safety padding around rasterised outlines in logical points.
const RASTER_MARGIN_PT: f32 = 2.0;
/// KaTeX display math uses `1.21em` relative to surrounding body font (`katex.css`).
const KATEX_EM_RATIO: f32 = 1.21;
/// Hard ceiling on inflating `katex-fonts.pack.deflate` (actual pack is 514,049 bytes).
const MAX_FONT_PACK_BYTES: usize = 1024 * 1024;

#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
pub(super) static KATEX_FONTS_PACK_DEFLATE: &[u8] = include_bytes!("../../assets/math/katex-fonts.pack.deflate");

const FONT_NAMES: [&str; 20] = [
    "AMS-Regular",
    "Caligraphic-Bold",
    "Caligraphic-Regular",
    "Fraktur-Bold",
    "Fraktur-Regular",
    "Main-Bold",
    "Main-BoldItalic",
    "Main-Italic",
    "Main-Regular",
    "Math-BoldItalic",
    "Math-Italic",
    "SansSerif-Bold",
    "SansSerif-Italic",
    "SansSerif-Regular",
    "Script-Regular",
    "Size1-Regular",
    "Size2-Regular",
    "Size3-Regular",
    "Size4-Regular",
    "Typewriter-Regular",
];

pub(super) const MAIN_REGULAR_IDX: usize = 8;

pub(super) struct FontStore {
    pack: Vec<u8>,
    ranges: [Option<(usize, usize)>; 20],
    #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
    fallback: Mutex<super::fallback::FallbackCache>,
    _lease: procwatch::Lease,
}

static FONTS: Mutex<Option<Arc<FontStore>>> = Mutex::new(None);

fn font_index(name: &str) -> Option<usize> {
    let stripped = name.strip_prefix("KaTeX_").unwrap_or(name);
    let stripped = stripped.strip_suffix(".ttf").unwrap_or(stripped);
    FONT_NAMES.binary_search(&stripped).ok()
}

/// Inflates a raw RFC 1951 math asset with strict output and block caps (matching the former
/// `rune_core::deflate::inflate_raw_stream` bounds for fetched `wasm32` payloads).
pub(super) fn inflate_raw_asset(src: &[u8], max_out_bytes: usize) -> Option<Vec<u8>> {
    let mut limits = rune_deflate::InflateLimits::new(max_out_bytes);
    limits.max_blocks = Some(4_096usize.saturating_add(max_out_bytes / 256));
    limits.max_consecutive_empty_blocks = Some(64);
    limits.max_total_empty_blocks = Some(64);
    let mut out = Vec::new();
    let mut scratch = rune_deflate::InflateScratch::new();
    rune_deflate::inflate_raw_stream_with_limits(src, 0, &mut out, limits, &mut scratch).ok()?;
    Some(out)
}

pub(super) fn load_font_store_from_deflate(deflated: &[u8]) -> Option<FontStore> {
    let mut pack = inflate_raw_asset(deflated, MAX_FONT_PACK_BYTES)?;
    if pack.len() < 8 || &pack[..4] != b"KF01" {
        return None;
    }
    let count = u32::from_le_bytes([pack[4], pack[5], pack[6], pack[7]]) as usize;
    if count != FONT_NAMES.len() {
        return None;
    }
    let mut pos = 8usize;
    let mut ranges = [None; 20];
    for _ in 0..count {
        let name_len = *pack.get(pos)? as usize;
        pos = pos.checked_add(1)?;
        let name_end = pos.checked_add(name_len)?;
        let name = std::str::from_utf8(pack.get(pos..name_end)?).ok()?;
        pos = name_end;
        let len_end = pos.checked_add(4)?;
        let lb = pack.get(pos..len_end)?;
        let data_len = u32::from_le_bytes([lb[0], lb[1], lb[2], lb[3]]) as usize;
        pos = len_end;
        let data_end = pos.checked_add(data_len)?;
        if data_end > pack.len() {
            return None;
        }
        if let Some(idx) = font_index(name) {
            ranges[idx] = Some((pos, data_end));
        }
        pos = data_end;
    }
    pack.shrink_to_fit();
    let lease = super::cache::MATH_GAUGE.track(pack.capacity());
    Some(FontStore {
        pack,
        ranges,
        #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
        fallback: Mutex::new(super::fallback::FallbackCache::default()),
        _lease: lease,
    })
}

fn load_font_store() -> Option<FontStore> {
    #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
    {
        load_font_store_from_deflate(KATEX_FONTS_PACK_DEFLATE)
    }
    #[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
    {
        let deflated = super::web_worker::fonts_pack_deflate()?;
        let store = load_font_store_from_deflate(&deflated);
        if store.is_none() {
            super::web_worker::note_fonts_decode_failed();
        }
        store
    }
}

fn font_store() -> Option<Arc<FontStore>> {
    {
        let guard = FONTS.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(store) = guard.as_ref() {
            return Some(Arc::clone(store));
        }
    }
    let loaded = Arc::new(load_font_store()?);
    let mut guard = FONTS.lock().unwrap_or_else(|e| e.into_inner());
    Some(Arc::clone(guard.get_or_insert_with(|| loaded)))
}

/// Detaches the cached inflated KaTeX font pack under `FONTS`'s lock and returns it so the
/// caller can drop the backing buffer and `MATH_GAUGE` lease outside any mutex.
pub(super) fn take_font_store() -> Option<Arc<FontStore>> {
    FONTS.lock().unwrap_or_else(|e| e.into_inner()).take()
}

/// Drops the cached inflated KaTeX font pack, returning its heap bytes and `MATH_GAUGE` lease.
/// Re-inflates lazily on the next math rasterisation.
pub(super) fn clear_font_store() {
    drop(take_font_store());
}

/// Serializes math unit tests that assert on process-wide `FONTS` load/clear state.
#[cfg(all(test, not(all(target_arch = "wasm32", target_os = "unknown"))))]
pub(crate) static FONT_TEST_LOCK: Mutex<()> = Mutex::new(());

#[cfg(all(test, not(all(target_arch = "wasm32", target_os = "unknown"))))]
pub(super) fn font_store_bytes() -> usize {
    FONTS.lock().unwrap_or_else(|e| e.into_inner()).as_ref().map_or(0, |s| s.pack.capacity())
}

#[cfg(all(test, not(all(target_arch = "wasm32", target_os = "unknown"))))]
pub(super) fn fallback_face_count() -> usize {
    let store = FONTS.lock().unwrap_or_else(|e| e.into_inner()).clone();
    store.map_or(0, |s| s.fallback.lock().unwrap_or_else(|e| e.into_inner()).face_count())
}

#[cfg(all(test, not(all(target_arch = "wasm32", target_os = "unknown"))))]
pub(super) fn set_test_fallback_blobs(blobs: Vec<rune::text::fonts::blob::FontBlob>, allow_system: bool) {
    if let Some(store) = font_store() {
        store.fallback.lock().unwrap_or_else(|e| e.into_inner()).replace_for_test(blobs, allow_system);
    }
}

struct ParsedFace<'a> {
    font: FontRef<'a>,
    cmap: Cmap<'a>,
    units_per_em: f32,
}

impl ParsedFace<'_> {
    #[inline]
    fn map_glyph(&self, ch: char) -> Option<GlyphId> {
        self.cmap.map(ch).filter(|&g| g != GlyphId::NOTDEF)
    }
}

pub(super) struct FontFaces<'a> {
    store: &'a FontStore,
    parsed: [OnceLock<Option<ParsedFace<'a>>>; 20],
}

impl<'a> FontFaces<'a> {
    fn new(store: &'a FontStore) -> Self {
        Self { store, parsed: [const { OnceLock::new() }; 20] }
    }

    fn at(&self, idx: usize) -> Option<&ParsedFace<'a>> {
        self.parsed[idx]
            .get_or_init(|| {
                let (start, end) = self.store.ranges[idx]?;
                let font = FontRef::from_data(&self.store.pack[start..end]).ok()?;
                let head = font.head().ok()?;
                let cmap = font.cmap().ok()?;
                Some(ParsedFace { font, cmap, units_per_em: f32::from(head.units_per_em).max(1.0) })
            })
            .as_ref()
    }

    fn resolve(&self, name: &str) -> Option<&ParsedFace<'a>> {
        if let Some(idx) = font_index(name)
            && let Some(f) = self.at(idx)
        {
            return Some(f);
        }
        self.at(MAIN_REGULAR_IDX)
    }

    fn map_katex(&self, name: &str, ch: char) -> Option<(&ParsedFace<'a>, GlyphId)> {
        let primary = self.resolve(name)?;
        if let Some(g) = primary.map_glyph(ch) {
            return Some((primary, g));
        }
        let fallback = self.at(MAIN_REGULAR_IDX)?;
        fallback.map_glyph(ch).map(|g| (fallback, g))
    }
}

fn prepare_fallbacks(dl: &DisplayList<'_>, faces: &FontFaces<'_>) -> Option<PreparedFallbacks> {
    super::fallback::prepare(
        dl,
        |font, ch| faces.map_katex(font, ch).is_some(),
        #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
        &faces.store.fallback,
    )
}

/// Pre-populates the inflated KaTeX `FontStore` and, when `dl` contains any CJK glyph, its OS
/// fallback font cache so one-time cold font setup is excluded from the per-formula deadline.
#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
pub(super) fn warm_fonts(dl: &DisplayList<'_>) {
    let Some(store) = font_store() else {
        return;
    };
    if super::fallback::has_cjk_glyph(dl) {
        let _ = prepare_fallbacks(dl, &FontFaces::new(&store));
    }
}

#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
struct OutlinePathPen {
    builder: PathBuilder,
    ox: f32,
    oy: f32,
}

#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
impl OutlineSink for OutlinePathPen {
    fn move_to(&mut self, x: f32, y: f32) {
        self.builder.move_to(self.ox + x, self.oy - y);
    }
    fn line_to(&mut self, x: f32, y: f32) {
        self.builder.line_to(self.ox + x, self.oy - y);
    }
    fn quad_to(&mut self, cx0: f32, cy0: f32, x: f32, y: f32) {
        self.builder.quad_to(self.ox + cx0, self.oy - cy0, self.ox + x, self.oy - y);
    }
    fn curve_to(&mut self, cx0: f32, cy0: f32, cx1: f32, cy1: f32, x: f32, y: f32) {
        self.builder.cubic_to(self.ox + cx0, self.oy - cy0, self.ox + cx1, self.oy - cy1, self.ox + x, self.oy - y);
    }
    fn close(&mut self) {
        self.builder.close();
    }
}

#[inline]
fn color_rgba8(c: Color) -> [u8; 4] {
    [
        (c.r.clamp(0.0, 1.0) * 255.0).round() as u8,
        (c.g.clamp(0.0, 1.0) * 255.0).round() as u8,
        (c.b.clamp(0.0, 1.0) * 255.0).round() as u8,
        (c.a.clamp(0.0, 1.0) * 255.0).round() as u8,
    ]
}

/// Validates and clamps math rasterization inputs to the KaTeX `1.21em` domain shared with the
/// cache key, returning `(em_pt, default_rgba, scale)` or `None` on non-finite or non-positive input.
#[inline]
pub(super) fn resolve_params(body_pt: f32, ink: Color, scale: f32) -> Option<(f32, [u8; 4], f32)> {
    if !body_pt.is_finite()
        || body_pt <= 0.0
        || !scale.is_finite()
        || scale <= 0.0
        || !ink.r.is_finite()
        || !ink.g.is_finite()
        || !ink.b.is_finite()
        || !ink.a.is_finite()
    {
        return None;
    }
    let em_pt = (body_pt * KATEX_EM_RATIO).clamp(8.0, 72.0);
    Some((em_pt, color_rgba8(ink), scale.clamp(0.5, 3.0)))
}

#[inline]
pub(super) fn resolve_color(item_color: [u8; 4], default_rgba: [u8; 4]) -> [u8; 4] {
    // RaTeX leaves unstyled items at opaque black (0, 0, 0, 255); recolour those to theme `ink`
    // while preserving explicit `\color{...}` colours.
    if item_color == [0, 0, 0, 255] { default_rgba } else { item_color }
}

#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
#[inline]
fn premul_cov(rgba: [u8; 4], cov: u8) -> [u8; 4] {
    let a = (u16::from(rgba[3]) * u16::from(cov) + 127) / 255;
    if a == 0 {
        return [0, 0, 0, 0];
    }
    if a == 255 {
        return [rgba[0], rgba[1], rgba[2], 255];
    }
    [
        ((u16::from(rgba[0]) * a + 127) / 255) as u8,
        ((u16::from(rgba[1]) * a + 127) / 255) as u8,
        ((u16::from(rgba[2]) * a + 127) / 255) as u8,
        a as u8,
    ]
}

#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
fn blend_mask_over_rect(pm: &mut Pixmap, mask: &[u8], [x0, y0, x1, y1]: [u32; 4], rgba: [u8; 4]) {
    if rgba[3] == 0 {
        return;
    }
    let w = pm.width() as usize;
    for y in y0..y1 {
        let row = (y as usize) * w;
        for x in x0..x1 {
            let cov = mask[row + x as usize];
            if cov == 0 {
                continue;
            }
            pm.blend_pixel_over(x, y, premul_cov(rgba, cov));
        }
    }
}

#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
fn fill_rect_aa(pm: &mut Pixmap, x0: f32, y0: f32, x1: f32, y1: f32, rgba: [u8; 4]) {
    if rgba[3] == 0 || x1 <= x0 || y1 <= y0 {
        return;
    }
    let px_w = pm.width();
    let px_h = pm.height();
    let ix0 = (x0.floor() as i32).clamp(0, px_w as i32) as u32;
    let iy0 = (y0.floor() as i32).clamp(0, px_h as i32) as u32;
    let ix1 = (x1.ceil() as i32).clamp(0, px_w as i32) as u32;
    let iy1 = (y1.ceil() as i32).clamp(0, px_h as i32) as u32;
    for y in iy0..iy1 {
        let cy = ((y as f32 + 1.0).min(y1) - (y as f32).max(y0)).clamp(0.0, 1.0);
        if cy <= 0.0 {
            continue;
        }
        for x in ix0..ix1 {
            let cx = ((x as f32 + 1.0).min(x1) - (x as f32).max(x0)).clamp(0.0, 1.0);
            let cov = (cx * cy * 255.0).round() as u8;
            if cov != 0 {
                pm.blend_pixel_over(x, y, premul_cov(rgba, cov));
            }
        }
    }
}

/// Rasterised equation ready for GPU upload, with exact `1 / scale` logical dimensions.
#[derive(Clone)]
pub(super) struct Rasterized {
    pub(super) pixels: Pixels,
    pub(super) width_pt: f32,
    pub(super) height_pt: f32,
    /// The baseline below the bitmap's top edge, and the clear margin around the ink, in points.
    pub(super) baseline_pt: f32,
    pub(super) margin_pt: f32,
    pub(super) byte_len: usize,
}

/// Backend-specific drawing primitives driven by the shared native+web [`walk_display_list`]
/// walker (glyph lookup, bounds culling, line clipping, dash stepping, and color resolution live
/// once in `walk_display_list`).
pub(super) trait RasterBackend {
    fn draw_glyph(
        &mut self,
        font: &FontRef<'_>,
        gid: GlyphId,
        scale: f32,
        scratch: &mut GlyphScratch,
        ox: f32,
        oy: f32,
        rgba: [u8; 4],
    ) -> Option<()>;
    #[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
    fn draw_fallback_char(&mut self, ch: char, font_px: f32, ox: f32, oy: f32, rgba: [u8; 4]) -> Option<()>;
    fn fill_rect(&mut self, x0: f32, y0: f32, x1: f32, y1: f32, rgba: [u8; 4]);
    fn draw_path(
        &mut self,
        ox: f32,
        oy: f32,
        em_px: f32,
        fill: bool,
        rgba: [u8; 4],
        commands: &[PathCmd],
    ) -> Option<()>;
}

/// Shared native (`rune-svg`) and web (Canvas 2D) `RM01` display-list walker.
#[allow(clippy::too_many_arguments)]
pub(super) fn walk_display_list<B: RasterBackend>(
    backend: &mut B,
    dl: &DisplayList<'_>,
    faces: &FontFaces<'_>,
    fallbacks: &PreparedFallbacks,
    px_w: u32,
    px_h: u32,
    em_px: f32,
    margin_px: f32,
    top_px: f32,
    default_rgba: [u8; 4],
) -> Option<()> {
    // RaTeX's display list places every item from the box's top edge (`to_display_list` starts at
    // `baseline_y = root.height`), so `top_px` (margin plus any fallback ascender overhang) offsets it.
    let top = top_px;
    let canvas_w = px_w as f32;
    let canvas_h = px_h as f32;
    let mut scratch = GlyphScratch::new();

    for item in &dl.items {
        match item {
            DisplayItem::Glyph { x, y, scale: g_scale, char_code, color, font } => {
                let ch = char::from_u32(*char_code)?;
                // Skip whitespace codepoints; unmapped printable glyphs fall back to CJK system
                // fonts when resolved by `prepare_fallbacks`, or fail cleanly to TeX source.
                if ch.is_whitespace() {
                    continue;
                }
                let gx = margin_px + x * em_px;
                let gy = top + y * em_px;
                let offscreen = gx < -em_px * 4.0
                    || gx > canvas_w + em_px * 4.0
                    || gy < -em_px * 4.0
                    || gy > canvas_h + em_px * 4.0;
                let font_px = (g_scale * em_px).clamp(1.0, 512.0);
                let rgba = resolve_color(*color, default_rgba);
                if let Some((face, gid)) = faces.map_katex(font, ch) {
                    if offscreen {
                        continue;
                    }
                    backend.draw_glyph(&face.font, gid, font_px / face.units_per_em, &mut scratch, gx, gy, rgba)?;
                } else {
                    fallbacks.draw(backend, ch, font_px, &mut scratch, gx, gy, rgba, offscreen)?;
                }
            }
            DisplayItem::Line { x, y, width, thickness, color, dashed } => {
                let lx = margin_px + x * em_px;
                let lw = width * em_px;
                let lh = (thickness * em_px).max(1.0);
                let ly = top + y * em_px - lh * 0.5;
                // Clip strictly to canvas bounds before iterating dashes (prevents off-canvas
                // and f32-ULP infinite loops on huge `\hdashline` / `\rule` widths).
                let x0 = lx.max(0.0);
                let x1 = (lx + lw).min(canvas_w);
                let y0 = ly.max(0.0);
                let y1 = (ly + lh).min(canvas_h);
                if x1 <= x0 || y1 <= y0 {
                    continue;
                }
                let rgba = resolve_color(*color, default_rgba);
                if *dashed {
                    let dash = (0.18 * em_px).max(2.0);
                    let gap = (0.12 * em_px).max(1.5);
                    let period = dash + gap;
                    let start_k = ((x0 - lx) / period).floor().max(0.0);
                    let mut cx = lx + start_k * period;
                    for _ in 0..MAX_DASHES {
                        if cx >= x1 {
                            break;
                        }
                        let seg0 = cx.max(x0);
                        let seg1 = (cx + dash).min(x1);
                        if seg1 > seg0 {
                            backend.fill_rect(seg0, y0, seg1, y1, rgba);
                        }
                        cx += period;
                    }
                } else {
                    backend.fill_rect(x0, y0, x1, y1, rgba);
                }
            }
            DisplayItem::Rect { x, y, width, height, color } => {
                let rx = margin_px + x * em_px;
                let ry = top + y * em_px;
                let rw = width * em_px;
                let rh = height * em_px;
                let x0 = rx.max(0.0);
                let y0 = ry.max(0.0);
                let x1 = (rx + rw).min(canvas_w);
                let y1 = (ry + rh).min(canvas_h);
                if x1 > x0 && y1 > y0 {
                    backend.fill_rect(x0, y0, x1, y1, resolve_color(*color, default_rgba));
                }
            }
            DisplayItem::Path { x, y, fill, color, commands } => {
                if commands.is_empty() {
                    continue;
                }
                let ox = margin_px + x * em_px;
                let oy = top + y * em_px;
                backend.draw_path(ox, oy, em_px, *fill, resolve_color(*color, default_rgba), commands)?;
            }
        }
    }
    Some(())
}

#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
struct NativeBackend {
    pixmap: Pixmap,
    w_usize: usize,
    h_usize: usize,
    mask: Vec<u8>,
    stroker: PathStroker,
    stroked: PathBuf,
}

#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
impl RasterBackend for NativeBackend {
    fn draw_glyph(
        &mut self,
        font: &FontRef<'_>,
        gid: GlyphId,
        scale: f32,
        scratch: &mut GlyphScratch,
        ox: f32,
        oy: f32,
        rgba: [u8; 4],
    ) -> Option<()> {
        let mut pen = OutlinePathPen { builder: PathBuilder::new(), ox, oy };
        if font.outline_glyph_scaled(gid, &[], scale, scratch, &mut pen).is_err() {
            return Some(());
        }
        if let Some(path) = pen.builder.finish()
            && let Some(rect) = aaa::fill_bounded(&path, Rule::NonZero, self.w_usize, self.h_usize, &mut self.mask)
        {
            blend_mask_over_rect(&mut self.pixmap, &self.mask, rect, rgba);
        }
        Some(())
    }

    fn fill_rect(&mut self, x0: f32, y0: f32, x1: f32, y1: f32, rgba: [u8; 4]) {
        fill_rect_aa(&mut self.pixmap, x0, y0, x1, y1, rgba);
    }

    fn draw_path(
        &mut self,
        ox: f32,
        oy: f32,
        em_px: f32,
        fill: bool,
        rgba: [u8; 4],
        commands: &[PathCmd],
    ) -> Option<()> {
        let mut pb = PathBuilder::new();
        for &cmd in commands {
            match cmd {
                PathCmd::MoveTo(px, py) => pb.move_to(ox + px * em_px, oy + py * em_px),
                PathCmd::LineTo(px, py) => pb.line_to(ox + px * em_px, oy + py * em_px),
                PathCmd::QuadTo(x1, y1, px, py) => {
                    pb.quad_to(ox + x1 * em_px, oy + y1 * em_px, ox + px * em_px, oy + py * em_px)
                }
                PathCmd::CubicTo(x1, y1, x2, y2, px, py) => pb.cubic_to(
                    ox + x1 * em_px,
                    oy + y1 * em_px,
                    ox + x2 * em_px,
                    oy + y2 * em_px,
                    ox + px * em_px,
                    oy + py * em_px,
                ),
                PathCmd::Close => pb.close(),
            }
        }
        if let Some(path) = pb.finish() {
            if fill {
                if let Some(rect) = aaa::fill_bounded(&path, Rule::NonZero, self.w_usize, self.h_usize, &mut self.mask) {
                    blend_mask_over_rect(&mut self.pixmap, &self.mask, rect, rgba);
                }
            } else {
                let stroke = Stroke { width: (0.04 * em_px).max(1.0), ..Stroke::default() };
                if self.stroker.stroke_into(&path, &stroke, 1.0, &mut self.stroked)
                    && let Some(rect) =
                        aaa::fill_bounded(&self.stroked, Rule::NonZero, self.w_usize, self.h_usize, &mut self.mask)
                {
                    blend_mask_over_rect(&mut self.pixmap, &self.mask, rect, rgba);
                }
            }
        }
        Some(())
    }
}

#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
#[allow(clippy::too_many_arguments)]
fn rasterize_native(
    dl: &DisplayList<'_>,
    faces: &FontFaces<'_>,
    fallbacks: &PreparedFallbacks,
    px_w: u32,
    px_h: u32,
    em_px: f32,
    margin_px: f32,
    top_px: f32,
    default_rgba: [u8; 4],
) -> Option<Vec<u8>> {
    let pixmap = Pixmap::new(px_w, px_h)?;
    let w_usize = px_w as usize;
    let h_usize = px_h as usize;
    let mask = vec![0u8; w_usize.checked_mul(h_usize)?];
    let mut backend = NativeBackend {
        pixmap,
        w_usize,
        h_usize,
        mask,
        stroker: PathStroker::new(),
        stroked: PathBuf::new(),
    };
    walk_display_list(&mut backend, dl, faces, fallbacks, px_w, px_h, em_px, margin_px, top_px, default_rgba)?;
    Some(backend.pixmap.into_straight_rgba())
}

struct RenderedRgba {
    px_w: u32,
    px_h: u32,
    rgba: Vec<u8>,
    scale: f32,
    baseline_pt: f32,
}

impl RenderedRgba {
    fn into_rasterized(self, make_pixels: impl FnOnce(u32, u32, Vec<u8>) -> Pixels) -> Rasterized {
        let byte_len = self.rgba.len();
        // Exact `1 / scale` logical dimensions guarantee a 1:1 texel-to-device-pixel draw at 1x/1.5x/2x/3x.
        Rasterized {
            pixels: make_pixels(self.px_w, self.px_h, self.rgba),
            width_pt: self.px_w as f32 / self.scale,
            height_pt: self.px_h as f32 / self.scale,
            baseline_pt: self.baseline_pt,
            margin_pt: RASTER_MARGIN_PT,
            byte_len,
        }
    }
}

fn rasterize_rgba_resolved(
    dl: &DisplayList<'_>,
    em_pt: f32,
    default_rgba: [u8; 4],
    scale: f32,
) -> Option<RenderedRgba> {
    let base_w = dl.width * em_pt + 2.0 * RASTER_MARGIN_PT;
    let base_h = (dl.height + dl.depth) * em_pt + 2.0 * RASTER_MARGIN_PT;
    if !base_w.is_finite()
        || !base_h.is_finite()
        || base_w <= 0.0
        || base_h <= 0.0
        || base_w > MAX_LOGICAL_WIDTH
        || base_h > MAX_LOGICAL_HEIGHT
    {
        return None;
    }

    let store = font_store()?;
    let faces = FontFaces::new(&store);
    let fallbacks = prepare_fallbacks(dl, &faces)?;
    let eff_w = dl.width + fallbacks.extra_right_em;
    let eff_h = dl.height + fallbacks.extra_top_em;
    let eff_d = dl.depth + fallbacks.extra_bottom_em;
    let logical_w = eff_w * em_pt + 2.0 * RASTER_MARGIN_PT;
    let logical_h = (eff_h + eff_d) * em_pt + 2.0 * RASTER_MARGIN_PT;
    if !logical_w.is_finite()
        || !logical_h.is_finite()
        || logical_w > MAX_LOGICAL_WIDTH
        || logical_h > MAX_LOGICAL_HEIGHT
    {
        return None;
    }
    let px_w = (logical_w * scale).ceil() as u32;
    let px_h = (logical_h * scale).ceil() as u32;
    if px_w == 0
        || px_h == 0
        || px_w > MAX_TEXTURE_DIM
        || px_h > MAX_TEXTURE_DIM
        || (px_w as u64).saturating_mul(px_h as u64) > MAX_CANVAS_PIXELS
    {
        return None;
    }

    let em_px = em_pt * scale;
    let margin_px = RASTER_MARGIN_PT * scale;
    let top_px = margin_px + fallbacks.extra_top_em * em_px;

    #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
    let rgba = rasterize_native(dl, &faces, &fallbacks, px_w, px_h, em_px, margin_px, top_px, default_rgba)?;
    #[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
    let rgba =
        super::raster_web::rasterize_rgba(dl, &faces, &fallbacks, px_w, px_h, em_px, margin_px, top_px, default_rgba)?;

    Some(RenderedRgba { px_w, px_h, rgba, scale, baseline_pt: RASTER_MARGIN_PT + eff_h * em_pt })
}

/// Conservative CPU bytes retained by an `on_reload` closure capturing `key` (`Arc` refcounts +
/// `MathKey` + UTF-8 TeX source), even after `key` is evicted from `MathCache`.
#[inline]
pub(super) fn reload_retained_bytes(key: &super::MathKey) -> usize {
    std::mem::size_of::<super::MathKey>()
        .saturating_add(2 * std::mem::size_of::<usize>())
        .saturating_add(key.src.len())
}

/// Rasterises a validated `DisplayList` into straight-alpha RGBA `Pixels`, using GPU-only backing
/// with a lazy off-thread `on_reload` callback whenever the retained key and TeX source are
/// strictly smaller than the RGBA8 bitmap.
pub(super) fn rasterize_with_reload(
    dl: &DisplayList<'_>,
    body_pt: f32,
    ink: Color,
    scale: f32,
    key: &super::MathKey,
) -> Option<Rasterized> {
    let (em_pt, default_rgba, scale) = resolve_params(body_pt, ink, scale)?;
    let rendered = rasterize_rgba_resolved(dl, em_pt, default_rgba, scale)?;
    let use_gpu_only = reload_retained_bytes(key) < rendered.rgba.len();
    Some(rendered.into_rasterized(|w, h, rgba| {
        if !use_gpu_only {
            return Pixels::from_rgba(w, h, rgba);
        }
        let pixels = Pixels::from_rgba_gpu_only(w, h, rgba);
        let reload_key = key.clone();
        pixels.on_reload(move |target| super::cache::request_reload(&reload_key, target));
        pixels
    }))
}

/// Re-rasterises `dl` into straight-alpha RGBA8 bytes using the exact clamped parameters stored in
/// `key` (avoiding `1.21` round-trip drift during lazy GPU-only reload).
pub(super) fn rasterize_bytes_for_key(dl: &DisplayList<'_>, key: &super::MathKey) -> Option<(u32, u32, Vec<u8>)> {
    let rendered = rasterize_rgba_resolved(dl, f32::from_bits(key.em_bits), key.ink, f32::from_bits(key.scale_bits))?;
    Some((rendered.px_w, rendered.px_h, rendered.rgba))
}

/// Rasterises a validated `DisplayList` into CPU-backed straight-alpha RGBA `Pixels` for tests.
#[cfg(all(test, not(all(target_arch = "wasm32", target_os = "unknown"))))]
pub(super) fn rasterize(dl: &DisplayList<'_>, body_pt: f32, ink: Color, scale: f32) -> Option<Rasterized> {
    let (em_pt, default_rgba, scale) = resolve_params(body_pt, ink, scale)?;
    Some(rasterize_rgba_resolved(dl, em_pt, default_rgba, scale)?.into_rasterized(Pixels::from_rgba))
}
