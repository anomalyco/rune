//! GPU-free subtree-capture container, element-shader draw descriptor, cached-layer tile-grid
//! geometry, unit-aligned image predicate, and premultiplied-to-straight RGBA conversion shared
//! between `rune-paint`, `rune-render`, and the CPU software rasterizer.

#![forbid(unsafe_code)]

use rune_core::HashMap;
use std::hash::Hasher;
use std::sync::OnceLock;

pub use crate::ResidentTileEntry;
use crate::{
    BackdropFilterDraw, EffectBackdropDraw, Instance, Kind, LayerDropShadowDraw,
    LayerMaskDraw, LayerMotionBlurDraw, LayerScrollFadeBlurDraw, MAX_SHADER_TEXTURES, NO_CLIP,
    ShaderPending, ShaderSpec, shader_consts,
};

/// Sentinel placed in `Instance::params[3]` on a `Kind::Layer` marker carrying a custom element
/// shader (distinct from `0.0` plain layers and `1.0` `El::cache` layers).
pub const LAYER_SHADER_PARAM: f32 = 2.0;

/// Resolved per-frame auxiliary `Pixels` texture slot on [`ElementShaderDraw`].
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct ElementShaderTexture {
    pub page: Option<u32>,
    pub atlas_uv: [f32; 4],
    pub place_rect: [f32; 4],
    pub size: [f32; 2],
    pub flags: u32,
    pub content_tag: (u64, u64),
}

/// Resolved per-frame draw descriptor emitted for one `El::shader` layer.
#[derive(Clone, Debug)]
pub struct ElementShaderDraw {
    pub layer_instance: u32,
    pub spec: ShaderSpec,
    pub logical_size: [f32; 2],
    pub element_rect: [f32; 4],
    pub scale: f32,
    pub time: f32,
    pub params: [[f32; 4]; 16],
    pub param_count: u32,
    pub pending: ShaderPending,
    pub textures: [ElementShaderTexture; MAX_SHADER_TEXTURES],
    pub state_hash: u64,
}

impl ElementShaderDraw {
    /// Builds a resolved `ElementShaderDraw` with default pending behaviour and unbound textures.
    pub fn new(
        layer_instance: u32,
        spec: ShaderSpec,
        logical_size: [f32; 2],
        element_rect: [f32; 4],
        scale: f32,
        time: f32,
        params: [[f32; 4]; 16],
        param_count: u32,
    ) -> Self {
        let mut draw = Self {
            layer_instance,
            spec,
            logical_size,
            element_rect,
            scale,
            time,
            params,
            param_count,
            pending: ShaderPending::Unshaded,
            textures: [ElementShaderTexture::default(); MAX_SHADER_TEXTURES],
            state_hash: 0,
        };
        draw.refresh_hash();
        draw
    }

    /// Sets how this layer behaves while its shader pipeline is compiling asynchronously.
    pub fn with_pending(mut self, pending: ShaderPending) -> Self {
        self.pending = pending;
        self.refresh_hash();
        self
    }

    /// Attaches resolved auxiliary `Pixels` texture slots and refreshes `state_hash`.
    pub fn with_textures(mut self, textures: [ElementShaderTexture; MAX_SHADER_TEXTURES]) -> Self {
        self.textures = textures;
        self.refresh_hash();
        self
    }

    /// Translates the element rect in device pixels (used by isolated subtree captures).
    pub fn translate(&mut self, dx: f32, dy: f32) {
        let mut changed = false;
        if dx.is_finite() {
            let next = self.element_rect[0] + dx;
            if next.is_finite() {
                self.element_rect[0] = next;
                changed = true;
            }
        }
        if dy.is_finite() {
            let next = self.element_rect[1] + dy;
            if next.is_finite() {
                self.element_rect[1] = next;
                changed = true;
            }
        }
        if changed {
            self.refresh_hash();
        }
    }

    fn refresh_hash(&mut self) {
        let mut h = rune_motion::Fx::default();
        h.write_u64(self.spec.content_hash());
        for v in self.logical_size.into_iter().chain(self.element_rect) {
            h.write_u32(v.to_bits());
        }
        h.write_u32(self.scale.to_bits());
        h.write_u32(self.time.to_bits());
        h.write_u32(self.param_count);
        h.write_u8(self.pending as u8);
        let active_vecs = (self.param_count as usize).div_ceil(4).min(16);
        for v in &self.params[..active_vecs] {
            for lane in v {
                h.write_u32(lane.to_bits());
            }
        }
        for t in &self.textures {
            h.write_u32(t.page.unwrap_or(u32::MAX));
            if t.page.is_some() {
                for v in t.atlas_uv.into_iter().chain(t.place_rect).chain(t.size) {
                    h.write_u32(v.to_bits());
                }
                h.write_u32(t.flags);
                h.write_u64(t.content_tag.0);
                h.write_u64(t.content_tag.1);
            }
        }
        self.state_hash = h.finish();
    }
}

/// Isolated paint stream for a single keyed element subtree, translated so its top-left sits at
/// `(0, 0)` in a `size` (device pixels) transparent target.
#[derive(Clone)]
#[doc(hidden)]
pub struct SubtreeCapture<S = ()> {
    pub instances: Vec<Instance>,
    pub size: (u32, u32),
    pub srgb_blend: bool,
    pub fade_stops: [f32; 2],
    pub font_smoothing: S,
    pub has_surfaces: bool,
    pub element_shaders: Vec<ElementShaderDraw>,
    pub layer_masks: Vec<LayerMaskDraw>,
    pub layer_motion_blurs: Vec<LayerMotionBlurDraw>,
    pub layer_scroll_fade_blurs: Vec<LayerScrollFadeBlurDraw>,
    pub layer_drop_shadows: Vec<LayerDropShadowDraw>,
    pub backdrop_filters: Vec<BackdropFilterDraw>,
    pub effect_backdrops: Vec<EffectBackdropDraw>,
}

/// Hard ceiling (256 MiB) on raw straight-alpha RGBA8 bytes for a single subtree capture or
/// band-tiled export.
#[doc(hidden)]
pub const MAX_SUBTREE_CAPTURE_BYTES: u64 = 256 * 1024 * 1024;
/// Maximum number of GPU readback tiles produced for a single band-tiled subtree capture.
#[doc(hidden)]
pub const MAX_CAPTURE_TILES: usize = 256;

/// One device-pixel sub-rectangle inside a tiled subtree capture.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)]
pub struct CaptureTile {
    pub x: u32,
    pub y: u32,
    pub width: u32,
    pub height: u32,
}

impl<S: Clone> SubtreeCapture<S> {
    /// Returns a cloned capture shifted so device-pixel sub-rectangle `(x, y, width, height)`
    /// maps to `(0, 0, width, height)`, translating attached layer-effect draws and refreshing
    /// their packed opening-layer `state_hash` markers.
    #[doc(hidden)]
    pub fn shifted_tile(&self, x: u32, y: u32, width: u32, height: u32) -> Self {
        let mut out = self.clone();
        out.size = (width, height);
        if x == 0 && y == 0 {
            return out;
        }
        let (dx, dy) = (-(x as f32), -(y as f32));
        for inst in &mut out.instances {
            inst.translate(dx, dy);
        }
        macro_rules! shift_draws {
            ($draws:expr) => {
                for d in &mut $draws {
                    d.translate(dx, dy);
                    if let Some(inst) = out.instances.get_mut(d.layer_instance as usize) {
                        inst.uv = crate::pack_u64_f32(d.state_hash);
                    }
                }
            };
        }
        shift_draws!(out.element_shaders);
        shift_draws!(out.layer_masks);
        shift_draws!(out.layer_motion_blurs);
        shift_draws!(out.layer_scroll_fade_blurs);
        shift_draws!(out.layer_drop_shadows);
        for d in &mut out.effect_backdrops {
            d.translate(dx, dy);
        }
        out
    }
}

/// Computes `width * height * 4` without overflow, returning `None` when zero, overflowing
/// `u64` or `usize`, or exceeding `max_bytes`.
#[inline]
#[doc(hidden)]
pub fn checked_capture_bytes(width: u32, height: u32, max_bytes: u64) -> Option<usize> {
    if width == 0 || height == 0 {
        return None;
    }
    let bytes = u64::from(width)
        .checked_mul(u64::from(height))?
        .checked_mul(4)?;
    if bytes > max_bytes {
        return None;
    }
    usize::try_from(bytes).ok()
}

/// Fallibly allocates a zero-initialized `byte_len`-byte RGBA buffer, returning `Err` instead of
/// aborting on allocation failure.
#[doc(hidden)]
pub fn try_alloc_capture_rgba(byte_len: usize) -> Result<Vec<u8>, String> {
    let mut buf = Vec::new();
    buf.try_reserve_exact(byte_len)
        .map_err(|_| format!("failed to allocate {byte_len} bytes for subtree capture"))?;
    buf.resize(byte_len, 0);
    Ok(buf)
}

/// Splits a `(width, height)` device-pixel target into row-major non-overlapping tiles whose
/// edges each fit in `1..=max_dim`, rejecting zero sizes, byte counts exceeding
/// `max_bytes.min(MAX_SUBTREE_CAPTURE_BYTES)`, `usize` overflow, or plans needing more than
/// [`MAX_CAPTURE_TILES`] tiles.
#[doc(hidden)]
pub fn plan_capture_tiles(
    width: u32,
    height: u32,
    max_dim: u32,
    max_bytes: u64,
) -> Result<(Vec<CaptureTile>, usize), String> {
    if width == 0 || height == 0 {
        return Err("subtree capture has zero size".into());
    }
    let tile_dim = max_dim.max(1);
    let cap = max_bytes.min(MAX_SUBTREE_CAPTURE_BYTES);
    let Some(total_bytes) = checked_capture_bytes(width, height, cap) else {
        return Err(format!(
            "subtree capture ({width}x{height}) exceeds capture byte limit {cap}"
        ));
    };
    let cols = width.div_ceil(tile_dim) as usize;
    let rows = height.div_ceil(tile_dim) as usize;
    let Some(count) = cols.checked_mul(rows).filter(|&n| n <= MAX_CAPTURE_TILES) else {
        return Err(format!(
            "subtree capture ({width}x{height}) requires too many tiles for GPU max texture size {tile_dim}"
        ));
    };
    let mut tiles = Vec::with_capacity(count);
    let mut y = 0u32;
    while y < height {
        let th = (height - y).min(tile_dim);
        let mut x = 0u32;
        while x < width {
            let tw = (width - x).min(tile_dim);
            tiles.push(CaptureTile {
                x,
                y,
                width: tw,
                height: th,
            });
            x += tw;
        }
        y += th;
    }
    Ok((tiles, total_bytes))
}

/// Copies one tightly packed RGBA8 tile into its destination rectangle inside a full
/// `(full_width, full_height)` RGBA8 buffer, returning `false` on any out-of-bounds or
/// length-mismatched input without panicking.
#[doc(hidden)]
pub fn blit_capture_tile(
    dst: &mut [u8],
    full_width: u32,
    full_height: u32,
    tile: CaptureTile,
    src: &[u8],
) -> bool {
    let Some(x_end) = tile.x.checked_add(tile.width) else {
        return false;
    };
    let Some(y_end) = tile.y.checked_add(tile.height) else {
        return false;
    };
    if x_end > full_width || y_end > full_height {
        return false;
    }
    let Some(dst_stride) = (full_width as usize).checked_mul(4) else {
        return false;
    };
    let Some(dst_need) = dst_stride.checked_mul(full_height as usize) else {
        return false;
    };
    if tile.width == 0 || tile.height == 0 {
        return dst.len() == dst_need && src.is_empty();
    }
    let Some(src_row) = (tile.width as usize).checked_mul(4) else {
        return false;
    };
    let Some(src_need) = src_row.checked_mul(tile.height as usize) else {
        return false;
    };
    if dst.len() != dst_need || src.len() != src_need {
        return false;
    }
    if tile.x == 0 && tile.width == full_width {
        let dst_start = (tile.y as usize) * dst_stride;
        dst[dst_start..dst_start + src_need].copy_from_slice(src);
        return true;
    }
    let dst_x_off = (tile.x as usize) * 4;
    for row in 0..tile.height as usize {
        let src_start = row * src_row;
        let dst_start = (tile.y as usize + row) * dst_stride + dst_x_off;
        dst[dst_start..dst_start + src_row].copy_from_slice(&src[src_start..src_start + src_row]);
    }
    true
}

/// Maximum width or height of a cached subtree's offscreen texture in device pixels.
#[cfg(not(target_arch = "wasm32"))]
pub const MAX_CACHE_DIM: u32 = 4096;
/// Maximum width or height of a cached subtree's offscreen texture in device pixels on `wasm32`.
#[cfg(target_arch = "wasm32")]
pub const MAX_CACHE_DIM: u32 = 3072;

/// Whether a layer's clip can be applied as a hardware scissor without isolating into an
/// offscreen target: unclipped, or an integer-aligned square rectangle with no fade.
pub fn is_scissor_clip(clip: [f32; 4], fade: [u32; 4]) -> bool {
    clip == NO_CLIP || (fade == [0; 4] && clip.iter().all(|v| (v - v.round()).abs() < 1e-3))
}

/// Edge length of one square `El::cache` tile in device pixels (multiple of 64 px bucket).
pub const CACHE_TILE_SIZE: u32 = 512;
/// Maximum width or height (device pixels) eligible for tiled `El::cache` backing.
pub const MAX_TILED_CACHE_DIM: u32 = 1 << 18;
/// Maximum absolute coordinate (device pixels) eligible for tiled `El::cache` backing.
pub const MAX_TILED_COORD: f32 = (1u32 << 19) as f32;
/// Hard cap on visible tiles for a single layer in one frame.
pub const MAX_VISIBLE_TILES_PER_LAYER: usize = 256;
const TILE_BUCKET: u32 = 64;

/// Returns `true` when `edges` (`[x0, y0, x1, y1]`, device px) are finite, non-empty, within
/// [`MAX_TILED_COORD`], and within [`MAX_TILED_CACHE_DIM`] per axis.
#[inline]
pub fn can_tile_cache_bounds(edges: [f32; 4]) -> bool {
    if !edges
        .iter()
        .all(|v| v.is_finite() && v.abs() <= MAX_TILED_COORD)
    {
        return false;
    }
    let (w, h) = (edges[2] - edges[0], edges[3] - edges[1]);
    w > 0.0 && h > 0.0 && w <= MAX_TILED_CACHE_DIM as f32 && h <= MAX_TILED_CACHE_DIM as f32
}

/// Packs `(col, row)` into a sortable `u64` in row-major order (`row` in high 32 bits).
#[inline]
pub const fn pack_tile_coord(col: u32, row: u32) -> u64 {
    ((row as u64) << 32) | (col as u64)
}

/// Unique cache identity for one tile of a cached subtree.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct TileKey {
    pub node: u64,
    pub sig: u64,
    pub col: u32,
    pub row: u32,
}

/// Placement of one visible tile in window device pixels alongside its 64-px bucket size.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct TilePlacement {
    pub col: u32,
    pub row: u32,
    pub rect: [f32; 4],
    pub bucket: [u32; 2],
}

/// Whether [`TileGrid`] includes its test-only `cols` and `rows` fields in this build.
///
/// Downstream size assertions read this flag rather than their own `cfg(test)` or
/// `feature = "test-hooks"` predicate so Cargo feature unification on `rune-paint/test-hooks`
/// does not trip the non-test size bound in crates compiled without `test-hooks`.
#[doc(hidden)]
pub const TILE_GRID_HAS_TEST_FIELDS: bool = cfg!(any(test, feature = "test-hooks"));

/// Pure geometric layout of a tiled layer's grid and visible tile window.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct TileGrid {
    pub origin: [f32; 2],
    pub layer_size: [u32; 2],
    pub tile_size: u32,
    #[cfg(any(test, feature = "test-hooks"))]
    pub cols: u32,
    #[cfg(any(test, feature = "test-hooks"))]
    pub rows: u32,
    pub col_start: u32,
    pub col_end: u32,
    pub row_start: u32,
    pub row_end: u32,
}

impl TileGrid {
    /// Returns the tile edge length usable under `max_dim` (64-px aligned, up to [`CACHE_TILE_SIZE`]).
    #[inline]
    pub const fn effective_tile_size(max_dim: u32) -> Option<u32> {
        if max_dim < TILE_BUCKET {
            return None;
        }
        let aligned = (max_dim / TILE_BUCKET) * TILE_BUCKET;
        Some(if aligned < CACHE_TILE_SIZE {
            aligned
        } else {
            CACHE_TILE_SIZE
        })
    }

    /// Computes a layer's tile grid and the subset of tiles intersecting `vis`.
    pub fn compute(edges: [f32; 4], vis: [f32; 4], tile_size: u32) -> Option<Self> {
        if tile_size < TILE_BUCKET
            || !tile_size.is_multiple_of(TILE_BUCKET)
            || !vis.iter().all(|v| v.is_finite())
        {
            return None;
        }
        let snapped = [
            edges[0].floor(),
            edges[1].floor(),
            edges[2].ceil(),
            edges[3].ceil(),
        ];
        if !can_tile_cache_bounds(snapped) {
            return None;
        }
        let (layer_w, layer_h) = (
            (snapped[2] - snapped[0]) as u32,
            (snapped[3] - snapped[1]) as u32,
        );
        if layer_w == 0 || layer_h == 0 {
            return None;
        }
        let (cols, rows) = (layer_w.div_ceil(tile_size), layer_h.div_ceil(tile_size));
        let (ix0, iy0) = (
            vis[0].clamp(snapped[0], snapped[2]),
            vis[1].clamp(snapped[1], snapped[3]),
        );
        let (ix1, iy1) = (
            vis[2].clamp(snapped[0], snapped[2]),
            vis[3].clamp(snapped[1], snapped[3]),
        );
        let (col_start, col_end, row_start, row_end) = if ix1 <= ix0 || iy1 <= iy0 {
            (0, 0, 0, 0)
        } else {
            let lx0 = (ix0 - snapped[0]).floor().max(0.0) as u32;
            let ly0 = (iy0 - snapped[1]).floor().max(0.0) as u32;
            let lx1 = (ix1 - snapped[0]).ceil().clamp(0.0, layer_w as f32) as u32;
            let ly1 = (iy1 - snapped[1]).ceil().clamp(0.0, layer_h as f32) as u32;
            if lx1 <= lx0 || ly1 <= ly0 {
                (0, 0, 0, 0)
            } else {
                (
                    lx0 / tile_size,
                    lx1.div_ceil(tile_size).min(cols),
                    ly0 / tile_size,
                    ly1.div_ceil(tile_size).min(rows),
                )
            }
        };
        Some(Self {
            origin: [snapped[0], snapped[1]],
            layer_size: [layer_w, layer_h],
            tile_size,
            #[cfg(any(test, feature = "test-hooks"))]
            cols,
            #[cfg(any(test, feature = "test-hooks"))]
            rows,
            col_start,
            col_end,
            row_start,
            row_end,
        })
    }

    /// Number of tiles intersecting `vis`.
    #[inline]
    pub fn visible_count(&self) -> usize {
        (self.col_end.saturating_sub(self.col_start) as usize)
            .saturating_mul(self.row_end.saturating_sub(self.row_start) as usize)
    }

    /// Window-space rect and 64-px bucket size for tile `(col, row)`.
    #[inline]
    pub fn placement(&self, col: u32, row: u32) -> TilePlacement {
        let (tx0, ty0) = (
            col.saturating_mul(self.tile_size),
            row.saturating_mul(self.tile_size),
        );
        let tw = tx0
            .saturating_add(self.tile_size)
            .min(self.layer_size[0])
            .saturating_sub(tx0);
        let th = ty0
            .saturating_add(self.tile_size)
            .min(self.layer_size[1])
            .saturating_sub(ty0);
        TilePlacement {
            col,
            row,
            rect: [
                self.origin[0] + tx0 as f32,
                self.origin[1] + ty0 as f32,
                tw as f32,
                th as f32,
            ],
            bucket: [
                tw.next_multiple_of(TILE_BUCKET),
                th.next_multiple_of(TILE_BUCKET),
            ],
        }
    }

    /// Iterates visible tiles in deterministic row-major order.
    pub fn visible_tiles(&self) -> impl Iterator<Item = TilePlacement> + '_ {
        (self.row_start..self.row_end).flat_map(move |row| {
            (self.col_start..self.col_end).map(move |col| self.placement(col, row))
        })
    }
}

/// Returns `true` when every visible tile in `grid` appears in sorted `sorted_coords`.
pub fn all_visible_tiles_resident(sorted_coords: &[u64], grid: &TileGrid) -> bool {
    if grid.visible_count() == 0 {
        return false;
    }
    let span = (grid.col_end - grid.col_start) as usize;
    for row in grid.row_start..grid.row_end {
        let first = pack_tile_coord(grid.col_start, row);
        let Ok(pos) = sorted_coords.binary_search(&first) else {
            return false;
        };
        if pos + span > sorted_coords.len() {
            return false;
        }
        for offset in 1..span {
            if sorted_coords[pos + offset] != first + offset as u64 {
                return false;
            }
        }
    }
    true
}

/// Checks whether every tile of `(node, sig)` intersecting `vis` is currently resident on the GPU.
pub fn tiled_cache_resident(
    map: &HashMap<u64, ResidentTileEntry>,
    node: u64,
    sig: u64,
    edges: [f32; 4],
    vis: [f32; 4],
) -> bool {
    let Some((res_sig, tile_size, res_size, coords)) = map.get(&node) else {
        return false;
    };
    if *res_sig != sig {
        return false;
    }
    let Some(grid) = TileGrid::compute(edges, vis, *tile_size) else {
        return false;
    };
    grid.layer_size == *res_size
        && grid.visible_count() <= MAX_VISIBLE_TILES_PER_LAYER
        && all_visible_tiles_resident(coords, &grid)
}

/// Signed corner-curve extent in device pixels (`-radius * CONTINUOUS_K` for negative continuous
/// radii, `radius` otherwise).
#[inline]
pub fn corner_extent(radius: f32) -> f32 {
    if radius < 0.0 {
        -radius * shader_consts::CONTINUOUS_K
    } else {
        radius
    }
}

/// Mean subpixel coverage floor below which dual-source text emits zero (`DUAL_ENTRY`).
pub const LCD_MEAN_EPSILON: f32 = 1.0e-5;

/// Upper bound on promoted image width/height (device pixels / texels).
pub const MAX_UNIT_SPAN: f32 = 16_384.0;
/// Upper bound on `|origin|` for clamped (`wrap <= 1`) images and atlas origins.
pub const MAX_CLAMPED_ORIGIN: f32 = 1_048_576.0;
/// Upper bound on `|coord|` for wrapped (`wrap >= 2`) images.
pub const MAX_WRAPPED_COORD: f32 = 65_536.0;
/// Allowed `|uv.zw - rect.zw|` residual (`2^-12` px) on clamped 1:1 images.
pub const UNIT_SPAN_EPS: f32 = 1.0 / 4096.0;
const MAX_IMAGE_FLAGS: f32 = 255.0;
const MAX_WRAP_PARAM: f32 = 16.0;

#[inline]
fn is_whole_finite(v: f32) -> bool {
    v.is_finite() && v == v.floor()
}

/// Whether `inst` is a `Kind::Image` aligned 1:1 with the device-pixel grid so single-tap nearest
/// sampling yields the same colour as 4-tap bilinear sampling at every half-integer pixel centre.
#[inline]
pub fn is_unit_aligned_image(inst: &Instance) -> bool {
    // Spatial-tagged images may move by a fractional `SpatialNode::offset` without re-uploading
    // the wide instance buffer, so keep them on linear filtering rather than baking `NEAREST`.
    if inst.kind() != Some(Kind::Image) || inst.spatial_id() != 0
        || !(0.0..=MAX_IMAGE_FLAGS).contains(&inst.params[2])
        || !(0.0..=MAX_WRAP_PARAM).contains(&inst.params[3])
    {
        return false;
    }
    let wrap = (inst.params[3] + 0.5) as u32;
    let uv = inst.uv;
    if !is_whole_finite(uv[0])
        || !is_whole_finite(uv[1])
        || uv[0] < 0.0
        || uv[1] < 0.0
        || uv[0] > MAX_CLAMPED_ORIGIN
        || uv[1] > MAX_CLAMPED_ORIGIN
        || !uv[2].is_finite()
        || !uv[3].is_finite()
    {
        return false;
    }
    if wrap <= 1 {
        let r = inst.rect;
        is_whole_finite(r[0])
            && is_whole_finite(r[1])
            && is_whole_finite(r[2])
            && is_whole_finite(r[3])
            && r[0].abs() <= MAX_CLAMPED_ORIGIN
            && r[1].abs() <= MAX_CLAMPED_ORIGIN
            && (1.0..=MAX_UNIT_SPAN).contains(&r[2])
            && (1.0..=MAX_UNIT_SPAN).contains(&r[3])
            && (uv[2] - r[2]).abs() <= UNIT_SPAN_EPS
            && (uv[3] - r[3]).abs() <= UNIT_SPAN_EPS
    } else {
        let (b, r) = (inst.border, inst.rect);
        is_whole_finite(b[0])
            && is_whole_finite(b[1])
            && is_whole_finite(b[2])
            && is_whole_finite(b[3])
            && (1.0..=MAX_UNIT_SPAN).contains(&b[2])
            && (1.0..=MAX_UNIT_SPAN).contains(&b[3])
            && uv[2] == b[2]
            && uv[3] == b[3]
            && b[0].abs() <= MAX_WRAPPED_COORD
            && b[1].abs() <= MAX_WRAPPED_COORD
            && r.iter().all(|v| v.is_finite())
            && r[0].abs() <= MAX_WRAPPED_COORD
            && r[1].abs() <= MAX_WRAPPED_COORD
            && (r[0] + r[2]).abs() <= MAX_WRAPPED_COORD
            && (r[1] + r[3]).abs() <= MAX_WRAPPED_COORD
    }
}

/// Whether `inst` is a 1:1 device-pixel-aligned `Kind::Image` whose `IMAGE_FLAG_NEAREST` bit is
/// currently unset and should be promoted on GPU upload.
#[inline]
pub fn is_promotable_unit_image(inst: &Instance) -> bool {
    is_unit_aligned_image(inst)
        && (((inst.params[2] + 0.5) as u32) & shader_consts::IMAGE_FLAG_NEAREST) == 0
}

// Heap-allocated 254x256 (63.5 KiB) table for `1 <= alpha <= 254` (full 256 columns because
// sRGB-encoded premultiplied bytes can exceed `alpha`), avoiding a 63.5 KiB stack frame.
#[cold]
#[inline(never)]
fn srgb_unpremul_lut() -> &'static [[u8; 256]] {
    static LUT: OnceLock<Box<[[u8; 256]]>> = OnceLock::new();
    LUT.get_or_init(|| {
        let decode: [f32; 256] =
            std::array::from_fn(|c| rune_core::color::srgb_decode(c as f32 / 255.0));
        let mut rows = vec![[0u8; 256]; 254];
        for (idx, row) in rows.iter_mut().enumerate() {
            let alpha = f32::from((idx + 1) as u8) / 255.0;
            for (c, out) in row.iter_mut().enumerate() {
                let linear = decode[c] / alpha;
                *out =
                    (rune_core::color::srgb_encode(linear.clamp(0.0, 1.0)) * 255.0).round() as u8;
            }
        }
        rows.into_boxed_slice()
    })
}

fn srgb_unpremul_in_place<const BGRA: bool>(pixels: &mut [u8]) {
    let mut lut: Option<&'static [[u8; 256]]> = None;
    for p in pixels.as_chunks_mut::<4>().0 {
        match p[3] {
            0 => p[..3].fill(0),
            255 if BGRA => p.swap(0, 2),
            255 => {}
            a => {
                let table = *lut.get_or_insert_with(srgb_unpremul_lut);
                let row = &table[usize::from(a - 1)];
                let (r, b) = if BGRA { (p[2], p[0]) } else { (p[0], p[2]) };
                p[0] = row[usize::from(r)];
                p[1] = row[usize::from(p[1])];
                p[2] = row[usize::from(b)];
            }
        }
    }
}

fn linear_unpremul_in_place<const BGRA: bool>(pixels: &mut [u8]) {
    for p in pixels.as_chunks_mut::<4>().0 {
        match p[3] {
            0 => p[..3].fill(0),
            255 if BGRA => p.swap(0, 2),
            255 => {}
            a => {
                let au = u32::from(a);
                let half = au / 2;
                let (r, b) = if BGRA { (p[2], p[0]) } else { (p[0], p[2]) };
                p[0] = ((u32::from(r) * 255 + half) / au).min(255) as u8;
                p[1] = ((u32::from(p[1]) * 255 + half) / au).min(255) as u8;
                p[2] = ((u32::from(b) * 255 + half) / au).min(255) as u8;
            }
        }
    }
}

/// Un-premultiplies `*Srgb` target RGBA8 pixels in linear light into straight sRGB bytes.
pub fn straight_alpha(pixels: &mut [u8]) {
    srgb_unpremul_in_place::<false>(pixels);
}

/// Converts premultiplied RGBA8/BGRA8 target pixels in place into straight-alpha sRGB RGBA8
/// pixels suitable for `Pixels::set`.
pub fn premul_to_straight_rgba(pixels: &mut [u8], bgra: bool, srgb_target: bool) {
    match (bgra, srgb_target) {
        (false, true) => srgb_unpremul_in_place::<false>(pixels),
        (true, true) => srgb_unpremul_in_place::<true>(pixels),
        (false, false) => linear_unpremul_in_place::<false>(pixels),
        (true, false) => linear_unpremul_in_place::<true>(pixels),
    }
}

#[cfg(test)]
mod tests {
    use super::{premul_to_straight_rgba, straight_alpha};

    fn ref_srgb(decode: &[f32; 256], c: u8, a: u8) -> u8 {
        let alpha = f32::from(a) / 255.0;
        if alpha == 0.0 {
            0
        } else if alpha < 1.0 {
            let linear = decode[usize::from(c)] / alpha;
            (rune_core::color::srgb_encode(linear.clamp(0.0, 1.0)) * 255.0).round() as u8
        } else {
            c
        }
    }

    #[test]
    fn straight_alpha_lut_matches_scalar_for_all_byte_pairs() {
        let decode: [f32; 256] =
            std::array::from_fn(|c| rune_core::color::srgb_decode(c as f32 / 255.0));
        for a in 0u8..=255 {
            for c in 0u8..=255 {
                let g = c.wrapping_add(85);
                let b = c.wrapping_add(170);
                let mut px = [c, g, b, a];
                straight_alpha(&mut px);
                assert_eq!(
                    px,
                    [ref_srgb(&decode, c, a), ref_srgb(&decode, g, a), ref_srgb(&decode, b, a), a],
                    "mismatch for c={c}, a={a}"
                );
            }
        }
        // Explicit `c > a` clamp, `a == 0` zeroing, `a == 255` passthrough, and empty/short slices.
        let mut edge = [188, 255, 0, 128, 255, 128, 64, 0, 12, 34, 56, 255, 0xAA, 0xBB];
        straight_alpha(&mut edge);
        assert_eq!(edge, [255, 255, 0, 128, 0, 0, 0, 0, 12, 34, 56, 255, 0xAA, 0xBB]);
        let mut empty: [u8; 0] = [];
        straight_alpha(&mut empty);
    }

    #[test]
    fn premul_to_straight_rgba_matches_reference_all_modes() {
        let decode: [f32; 256] =
            std::array::from_fn(|c| rune_core::color::srgb_decode(c as f32 / 255.0));
        const SAMPLES: &[u8] = &[
            17, 99, 240, 0,   // fully transparent
            0, 1, 255, 1,     // minimum nonzero alpha with c > a clamp
            188, 64, 12, 128, // mid alpha with sRGB c > a clamp and asymmetric RGB
            250, 128, 3, 254, // near-opaque alpha
            12, 34, 56, 255,  // fully opaque
        ];
        const TAIL: &[u8] = &[0xDE, 0xAD, 0xBE];

        for bgra in [false, true] {
            for srgb_target in [false, true] {
                let mut empty: [u8; 0] = [];
                premul_to_straight_rgba(&mut empty, bgra, srgb_target);
                for tail_len in 0..=TAIL.len() {
                    let mut actual = SAMPLES.to_vec();
                    actual.extend_from_slice(&TAIL[..tail_len]);
                    let mut expected = actual.clone();
                    for p in expected.as_chunks_mut::<4>().0 {
                        if bgra {
                            p.swap(0, 2);
                        }
                        let a = p[3];
                        if srgb_target {
                            for c in &mut p[..3] {
                                *c = ref_srgb(&decode, *c, a);
                            }
                        } else if a == 0 {
                            p[..3].fill(0);
                        } else if a != 255 {
                            for c in &mut p[..3] {
                                *c = ((u32::from(*c) * 255 + u32::from(a) / 2) / u32::from(a))
                                    .min(255) as u8;
                            }
                        }
                    }
                    premul_to_straight_rgba(&mut actual, bgra, srgb_target);
                    assert_eq!(
                        actual, expected,
                        "mismatch for bgra={bgra}, srgb_target={srgb_target}, tail_len={tail_len}"
                    );
                }
            }
        }
    }
}
