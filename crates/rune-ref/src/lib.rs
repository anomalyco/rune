//! Scalar oracle for Rune's device-pixel instance stream, not a vector rasterizer.
//! Basic operations use strict Rust f32 semantics (no mul_add or fast-math); all
//! transcendentals use `rune-libm`. The canonical output is sRGB RGBA8, quantized
//! after each source-over operation, including clear. See research/24.

#![forbid(unsafe_code)]

// Ignore closed-pipe stderr errors (EPIPE / ERROR_NO_DATA) so runtime diagnostics never panic.
#[allow(unused_macros)]
macro_rules! eprintln {
    ($($arg:tt)*) => { ::rune_core::eprintln_lossy!($($arg)*) };
}

mod blame;
#[cfg(test)]
mod blame_tests;
pub mod blend;
mod compare;
pub mod generate;
#[cfg(feature = "gpu")]
pub mod gpu;
#[cfg(all(test, feature = "gpu"))]
mod gpu_tests;
pub mod json;
mod layer;
mod shader;
mod validate;

pub use blame::{
    DEFAULT_MAX_CONTRIBUTORS, MAX_CONTRIBUTORS_LIMIT, MAX_UNSUPPORTED_HITS, PixelAttribution,
    PixelContribution, UnsupportedHit, UnsupportedReason, blame_pixel,
};
pub use compare::{Difference, PixelBlame, compare};

pub const NO_CLIP: [f32; 4] = [-1e6, -1e6, 1e6, 1e6];

/// Same payload as rune::render::Instance; independent so the CPU lane has no
/// window, GPU, system-font or platform dependency. Source metadata is a sidecar.
#[derive(Clone, Debug)]
pub struct Primitive {
    pub node: u32,
    pub source: String,
    pub rect: [f32; 4],
    pub radii: [f32; 4],
    pub fill: [f32; 4],
    /// Border paint; for a layer (kind 8), signed per-corner clip radii `[tl, tr, br, bl]`.
    pub border: [f32; 4],
    pub params: [f32; 4],
    pub uv: [f32; 4],
    pub clip: [f32; 4],
    pub fade: [f32; 4],
    pub fade_origin: Option<[f32; 4]>,
    /// For a layer (kind 8), `[turn, pivot_x, pivot_y]`: the composite turns `turn` radians
    /// clockwise about the pivot (device pixels).
    pub turn: Option<[f32; 3]>,
    /// Signed per-corner rounded-clip radii `[tl, tr, br, bl]` (`Instance::fade[3]`). Layers
    /// also carry theirs in `border` for saved replays.
    pub clip_radii: Option<[f32; 4]>,
}

#[derive(Clone, Debug)]
pub struct Atlas {
    pub width: u32,
    pub height: u32,
    pub data: Vec<u8>,
}
impl Atlas {
    pub(crate) fn load(&self, x: i32, y: i32) -> f32 {
        if x < 0 || y < 0 {
            return 0.0;
        }
        let (x, y) = (x as u32, y as u32);
        if x >= self.width || y >= self.height {
            return 0.0;
        }
        (y as usize)
            .checked_mul(self.width as usize)
            .and_then(|o| o.checked_add(x as usize))
            .and_then(|i| self.data.get(i))
            .map_or(0.0, |&v| v as f32 / 255.0)
    }
}

#[derive(Clone, Debug)]
pub struct Scene {
    pub width: u32,
    pub height: u32,
    pub clear: [f32; 4],
    pub primitives: Vec<Primitive>,
    pub atlas: Atlas,
}
/// The deepest nesting of layer scopes `validate` accepts.
const MAX_LAYER_DEPTH: usize = 16;
/// Maximum width or height (in device pixels) of a single offscreen layer target.
pub(crate) const MAX_LAYER_TARGET_DIM: u32 = 8192;
/// Maximum live offscreen layer pixels across the active recursion stack (`64 MiPx`, matching
/// one `MAX_LAYER_TARGET_DIM × MAX_LAYER_TARGET_DIM` target and `rune-svg`'s `DEFAULT_MAX_PIXELS`).
pub(crate) const MAX_LIVE_LAYER_PIXELS: u64 =
    (MAX_LAYER_TARGET_DIM as u64) * (MAX_LAYER_TARGET_DIM as u64);
/// Maximum cumulative offscreen layer pixels allocated across a single render (`4 ×` live cap,
/// matching `rune-svg`'s `CompileBudget::charge_bytes` anti-thrash rule).
pub(crate) const MAX_TOTAL_LAYER_PIXELS: u64 = MAX_LIVE_LAYER_PIXELS * 4;

#[derive(Clone, Copy, Debug)]
pub(crate) struct LayerBudget {
    live_pixels: u64,
    total_pixels: u64,
    max_live_pixels: u64,
    max_total_pixels: u64,
}

impl LayerBudget {
    pub(crate) const fn new() -> Self {
        Self::with_limits(MAX_LIVE_LAYER_PIXELS, MAX_TOTAL_LAYER_PIXELS)
    }

    pub(crate) const fn with_limits(max_live_pixels: u64, max_total_pixels: u64) -> Self {
        Self {
            live_pixels: 0,
            total_pixels: 0,
            max_live_pixels,
            max_total_pixels,
        }
    }

    /// Reserves `lw * lh` offscreen layer pixels if doing so stays within both the live peak and
    /// cumulative budgets. Returns the reserved pixel count to pass to [`Self::release`] once the
    /// layer's buffers are dropped.
    pub(crate) fn try_reserve(&mut self, lw: u32, lh: u32) -> Option<u64> {
        let pixels = u64::from(lw).checked_mul(u64::from(lh))?;
        usize::try_from(pixels).ok()?;
        let next_live = self.live_pixels.checked_add(pixels)?;
        if next_live > self.max_live_pixels {
            return None;
        }
        let next_total = self.total_pixels.checked_add(pixels)?;
        if next_total > self.max_total_pixels {
            return None;
        }
        self.live_pixels = next_live;
        self.total_pixels = next_total;
        Some(pixels)
    }

    pub(crate) fn release(&mut self, pixels: u64) {
        self.live_pixels = self.live_pixels.saturating_sub(pixels);
    }

    #[cfg(test)]
    pub(crate) fn live_pixels(&self) -> u64 {
        self.live_pixels
    }

    #[cfg(test)]
    pub(crate) fn total_pixels(&self) -> u64 {
        self.total_pixels
    }
}

pub struct Frame {
    pub width: u32,
    pub height: u32,
    pub rgba: Vec<u8>,
    /// Last contributing primitive index, not nearest geometry. None = clear.
    pub owners: Option<Vec<Option<usize>>>,
}
impl Frame {
    pub fn new(width: u32, height: u32, provenance: bool) -> Self {
        assert!(width > 0 && height > 0 && width <= 4096 && height <= 4096);
        let n = width as usize * height as usize;
        Self {
            width,
            height,
            rgba: vec![0; n * 4],
            owners: provenance.then(|| vec![None; n]),
        }
    }

    /// No allocations after Frame construction unless isolated/cached layers are present. Scene must pass validate().
    pub fn render(&mut self, scene: &Scene) {
        let mut budget = LayerBudget::new();
        self.render_with_budget(scene, &mut budget);
    }

    pub(crate) fn render_with_budget(&mut self, scene: &Scene, budget: &mut LayerBudget) {
        assert_eq!((self.width, self.height), (scene.width, scene.height));
        let clear = encode(scene.clear);
        for pixel in self.rgba.as_chunks_mut::<4>().0 {
            pixel.copy_from_slice(&clear);
        }
        if let Some(ids) = &mut self.owners {
            ids.fill(None);
        }
        Self::render_range(
            Target {
                origin: [0, 0],
                size: (self.width, self.height),
                scissor: [0, 0, self.width, self.height],
                pixels: TargetPixels::Srgb(&mut self.rgba),
            },
            self.owners.as_deref_mut(),
            scene,
            0..scene.primitives.len(),
            layer::LayerCtx::root((self.width, self.height)),
            0,
            false,
            budget,
        );
    }

    #[expect(clippy::too_many_arguments)]
    fn render_range(
        mut target: Target<'_>,
        mut owners: Option<&mut [Option<usize>]>,
        scene: &Scene,
        range: std::ops::Range<usize>,
        ctx: layer::LayerCtx,
        depth: usize,
        additive: bool,
        budget: &mut LayerBudget,
    ) {
        let (mut cursor, end) = (range.start, range.end);
        let [ox, oy] = target.origin;
        let (tw, th) = target.size;
        let scissor = target.scissor;
        while cursor < end {
            let p = &scene.primitives[cursor];
            if p.params[1] == 8.0 {
                let close = layer::find_layer_close(&scene.primitives, cursor, end);
                if depth >= MAX_LAYER_DEPTH {
                    cursor = close + 1;
                    continue;
                }
                if layer::is_inline_layer(p, additive) {
                    let sub_scissor = if p.clip == NO_CLIP {
                        scissor
                    } else {
                        pixel_box(p.clip, [ox, oy], (tw, th), scissor)
                    };
                    if sub_scissor[2] > sub_scissor[0] && sub_scissor[3] > sub_scissor[1] {
                        Self::render_range(
                            target.reborrow(sub_scissor),
                            owners.as_deref_mut(),
                            scene,
                            cursor + 1..close,
                            ctx.inline_child(p.clip),
                            depth + 1,
                            false,
                            budget,
                        );
                    }
                } else if p.fill[3] > 0.0 {
                    if let Some(scope) =
                        layer::plan_scope(&scene.primitives, cursor, close, ctx, depth)
                        && let Some(([lx, ly, rx, ry], lw, lh)) = checked_layer_target(&scope)
                        && let Some(reserved) = budget.try_reserve(lw, lh)
                    {
                        let len = reserved as usize;
                        // Isolated layers accumulate in linear float (matching GPU Rgba16Float);
                        // PlusLighter blends children additively inside and saturates before compositing.
                        let layer_additive = p.params[0] == 1.0;
                        let mut layer_buf = vec![[0.0f32; 4]; len];
                        let mut layer_owners = owners.as_ref().map(|_| vec![None; len]);
                        Self::render_range(
                            Target {
                                origin: [lx, ly],
                                size: (lw, lh),
                                scissor: [0, 0, lw, lh],
                                pixels: TargetPixels::Linear(&mut layer_buf),
                            },
                            layer_owners.as_deref_mut(),
                            scene,
                            cursor + 1..close,
                            scope.child_ctx,
                            depth + 1,
                            layer_additive,
                            budget,
                        );
                        let perspective = layer::layer_perspective(p);
                        let persp_inv = perspective.and_then(layer::invert_homography);
                        let affine = (p.params[3] == 3.0)
                            .then_some([p.border[0], p.border[1], p.border[2], p.border[3], p.uv[0], p.uv[1]]);
                        let turn = if affine.is_some() || perspective.is_some() {
                            None
                        } else {
                            p.turn.filter(|t| t[0] != 0.0).map(|[a, px, py]| (a, rune_libm::sinf(a), rune_libm::cosf(a), [px, py]))
                        };
                        let [x0, y0, x1, y1] = match (perspective, affine, turn) {
                            (Some(h), _, _) => {
                                let quad = layer::perspective_bounds(
                                    [lx as f32 - 1.0, ly as f32 - 1.0, rx as f32 + 1.0, ry as f32 + 1.0],
                                    h,
                                );
                                pixel_box(quad, [ox, oy], (tw, th), scissor)
                            }
                            (None, Some(m), _) => {
                                let quad = layer::affine_bounds(
                                    [lx as f32 - 1.0, ly as f32 - 1.0, rx as f32 + 1.0, ry as f32 + 1.0],
                                    m,
                                );
                                pixel_box(quad, [ox, oy], (tw, th), scissor)
                            }
                            (None, None, Some((angle, _, _, pivot))) => {
                                let quad = layer::turned_bounds(
                                    [lx as f32 - 1.0, ly as f32 - 1.0, rx as f32 + 1.0, ry as f32 + 1.0],
                                    angle,
                                    pivot,
                                );
                                pixel_box(quad, [ox, oy], (tw, th), scissor)
                            }
                            (None, None, None) => [
                                ((i64::from(lx) - i64::from(ox)).clamp(0, i64::from(tw)) as u32).max(scissor[0]),
                                ((i64::from(ly) - i64::from(oy)).clamp(0, i64::from(th)) as u32).max(scissor[1]),
                                ((i64::from(rx) - i64::from(ox)).clamp(0, i64::from(tw)) as u32).min(scissor[2]),
                                ((i64::from(ry) - i64::from(oy)).clamp(0, i64::from(th)) as u32).min(scissor[3]),
                            ],
                        };
                        let alpha = p.fill[3].clamp(0.0, 1.0);
                        for y in y0..y1 {
                            let sy = (oy + y as i32) as f32 + 0.5;
                            for x in x0..x1 {
                                let sx = (ox + x as i32) as f32 + 0.5;
                                let cov = alpha * shader::layer_clip_coverage(p, [sx, sy]);
                                if cov <= 0.0 {
                                    continue;
                                }
                                let at = y as usize * tw as usize + x as usize;
                                let sample_uv = match (perspective, affine, turn) {
                                    (Some(_), _, _) => {
                                        let Some(inv) = persp_inv else { continue };
                                        let Some([ux, uy]) = layer::unturn_perspective(inv, [sx, sy]) else {
                                            continue;
                                        };
                                        Some((ux - lx as f32 - 0.5, uy - ly as f32 - 0.5))
                                    }
                                    (None, Some(m), _) => {
                                        let [a, b, c, d, tx, ty] = m.map(f64::from);
                                        let det = a * d - b * c;
                                        let norm_sq = a * a + b * b + c * c + d * d;
                                        if !det.is_finite() || det.abs() <= 1e-12 * norm_sq.max(1.0) {
                                            continue;
                                        }
                                        let (qx, qy) = (f64::from(sx) - tx, f64::from(sy) - ty);
                                        Some((
                                            ((d * qx - b * qy) / det) as f32 - lx as f32 - 0.5,
                                            ((-c * qx + a * qy) / det) as f32 - ly as f32 - 0.5,
                                        ))
                                    }
                                    (None, None, Some((_, sn, cs, pivot))) => {
                                        let (qx, qy) = (sx - pivot[0], sy - pivot[1]);
                                        Some((
                                            pivot[0] + cs * qx + sn * qy - lx as f32 - 0.5,
                                            pivot[1] + cs * qy - sn * qx - ly as f32 - 0.5,
                                        ))
                                    }
                                    (None, None, None) => None,
                                };
                                let (src, src_owner) = match sample_uv {
                                    Some((ux, uy)) => {
                                        let (bx, by) = (rune_libm::floorf(ux), rune_libm::floorf(uy));
                                        if !(bx >= -1.0 && by >= -1.0 && bx < lw as f32 && by < lh as f32) {
                                            ([0.0; 4], None)
                                        } else {
                                            let (fx, fy) = (ux - bx, uy - by);
                                            let texel = |tx: i32, ty: i32| -> [f32; 4] {
                                                if tx < 0 || ty < 0 || tx >= lw as i32 || ty >= lh as i32 {
                                                    return [0.0; 4];
                                                }
                                                let c = layer_buf[ty as usize * lw as usize + tx as usize];
                                                if layer_additive { c.map(|v| v.clamp(0.0, 1.0)) } else { c }
                                            };
                                            let (ix, iy) = (bx as i32, by as i32);
                                            let (a, b) = (texel(ix, iy), texel(ix + 1, iy));
                                            let (c, d) = (texel(ix, iy + 1), texel(ix + 1, iy + 1));
                                            let color = std::array::from_fn(|k| {
                                                let top = a[k] * (1.0 - fx) + b[k] * fx;
                                                let bottom = c[k] * (1.0 - fx) + d[k] * fx;
                                                top * (1.0 - fy) + bottom * fy
                                            });
                                            let owner = layer_owners.as_ref().and_then(|l_ids| {
                                                let pick = |tx: i32, ty: i32| -> Option<usize> {
                                                    if tx < 0 || ty < 0 || tx >= lw as i32 || ty >= lh as i32 {
                                                        return None;
                                                    }
                                                    l_ids[ty as usize * lw as usize + tx as usize]
                                                };
                                                let (nx, ny) = (rune_libm::roundf(ux) as i32, rune_libm::roundf(uy) as i32);
                                                pick(nx, ny)
                                                    .or_else(|| pick(ix, iy))
                                                    .or_else(|| pick(ix + 1, iy))
                                                    .or_else(|| pick(ix, iy + 1))
                                                    .or_else(|| pick(ix + 1, iy + 1))
                                            });
                                            (color, owner)
                                        }
                                    }
                                    None => {
                                        let l_at = (i64::from(oy) + i64::from(y) - i64::from(ly)) as usize * lw as usize
                                            + (i64::from(ox) + i64::from(x) - i64::from(lx)) as usize;
                                        let c = layer_buf[l_at];
                                        let color = if layer_additive { c.map(|v| v.clamp(0.0, 1.0)) } else { c };
                                        let owner = layer_owners.as_ref().and_then(|l_ids| l_ids[l_at]);
                                        (color, owner)
                                    }
                                };
                                let col = src.map(|c| c * cov);
                                if col[3] <= 0.0 {
                                    continue;
                                }
                                target.blend(at, col, additive);
                                if let Some(ids) = owners.as_deref_mut() {
                                    ids[at] = src_owner.or(Some(cursor));
                                }
                            }
                        }
                        drop(layer_buf);
                        drop(layer_owners);
                        budget.release(reserved);
                    }
                }
                cursor = close + 1;
                continue;
            }
            if p.params[1] == 9.0 {
                cursor += 1;
                continue;
            }
            for y in scissor[1]..scissor[3] {
                let sy = (oy + y as i32) as f32 + 0.5;
                for x in scissor[0]..scissor[2] {
                    let sx = (ox + x as i32) as f32 + 0.5;
                    let col = shader::fragment(p, &scene.atlas, [sx, sy]);
                    if col[3] <= 0.0 {
                        continue;
                    }
                    let at = y as usize * tw as usize + x as usize;
                    target.blend(at, col, additive);
                    if let Some(ids) = owners.as_deref_mut() {
                        ids[at] = Some(cursor);
                    }
                }
            }
            cursor += 1;
        }
    }

    pub fn hash(&self) -> String {
        // The hex digest is already text: copy it out directly, not through `Display`.
        rune_core::blake3::hash(&self.rgba).to_hex().as_str().to_owned()
    }

    pub fn blame<'a>(&self, scene: &'a Scene, x: u32, y: u32) -> Option<&'a Primitive> {
        if x >= self.width || y >= self.height {
            return None;
        }
        let index = self.owners.as_ref()?[y as usize * self.width as usize + x as usize]?;
        scene.primitives.get(index)
    }
}

fn checked_layer_target(scope: &layer::PlannedScope) -> Option<([i32; 4], u32, u32)> {
    if !scope.visible {
        return None;
    }
    let [te_x0, te_y0, te_x1, te_y1] = scope.target_edges;
    let tw = f64::from(te_x1) - f64::from(te_x0);
    let th = f64::from(te_y1) - f64::from(te_y0);
    let max_f = f64::from(MAX_LAYER_TARGET_DIM);
    if !tw.is_finite() || !th.is_finite() || tw <= 0.0 || th <= 0.0 || tw > max_f || th > max_f {
        return None;
    }
    let [lx, ly, rx, ry] = scope.target;
    let lw = i64::from(rx) - i64::from(lx);
    let lh = i64::from(ry) - i64::from(ly);
    let max_dim = i64::from(MAX_LAYER_TARGET_DIM);
    if lw <= 0 || lh <= 0 || lw > max_dim || lh > max_dim {
        return None;
    }
    Some(([lx, ly, rx, ry], lw as u32, lh as u32))
}

/// Device-pixel bounds `[x0, y0, x1, y1]` of `quad` in a target at `origin` of `size`, floored
/// and ceiled outward, clamped to the target and then to `scissor`. One helper for the layer
/// clip and every transformed layer's bounds, rather than a copy of the closure per arm.
#[inline]
fn pixel_box(quad: [f32; 4], [ox, oy]: [i32; 2], (tw, th): (u32, u32), scissor: [u32; 4]) -> [u32; 4] {
    let edge = |v: f32, o: i32, max: u32| (v - o as f32).clamp(0.0, max as f32) as u32;
    [
        edge(rune_libm::floorf(quad[0]), ox, tw).max(scissor[0]),
        edge(rune_libm::floorf(quad[1]), oy, th).max(scissor[1]),
        edge(rune_libm::ceilf(quad[2]), ox, tw).min(scissor[2]),
        edge(rune_libm::ceilf(quad[3]), oy, th).min(scissor[3]),
    ]
}

struct Target<'a> {
    origin: [i32; 2],
    size: (u32, u32),
    scissor: [u32; 4],
    pixels: TargetPixels<'a>,
}

enum TargetPixels<'a> {
    Srgb(&'a mut [u8]),
    Linear(&'a mut [[f32; 4]]),
}

impl Target<'_> {
    fn reborrow(&mut self, scissor: [u32; 4]) -> Target<'_> {
        Target {
            origin: self.origin,
            size: self.size,
            scissor,
            pixels: match &mut self.pixels {
                TargetPixels::Srgb(s) => TargetPixels::Srgb(s),
                TargetPixels::Linear(l) => TargetPixels::Linear(l),
            },
        }
    }

    fn blend(&mut self, at: usize, col: [f32; 4], additive: bool) {
        let combine = |dst: [f32; 4]| -> [f32; 4] {
            if additive {
                std::array::from_fn(|c| col[c] + dst[c])
            } else {
                std::array::from_fn(|c| col[c] + dst[c] * (1.0 - col[3]))
            }
        };
        match &mut self.pixels {
            TargetPixels::Srgb(rgba) => {
                let dst = decode(rgba[at * 4..at * 4 + 4].try_into().unwrap());
                rgba[at * 4..at * 4 + 4].copy_from_slice(&encode(combine(dst)));
            }
            TargetPixels::Linear(buf) => {
                buf[at] = combine(buf[at]);
            }
        }
    }
}

pub(crate) fn encode(c: [f32; 4]) -> [u8; 4] {
    std::array::from_fn(|i| {
        let v = c[i].clamp(0.0, 1.0);
        let v = if i == 3 {
            v
        } else if v <= 0.0031308 {
            v * 12.92
        } else {
            1.055 * rune_libm::powf(v, 1.0 / 2.4) - 0.055
        };
        rune_libm::roundf(v * 255.0) as u8
    })
}
pub(crate) fn decode(c: [u8; 4]) -> [f32; 4] {
    std::array::from_fn(|i| {
        let v = c[i] as f32 / 255.0;
        if i == 3 {
            v
        } else if v <= 0.04045 {
            v / 12.92
        } else {
            rune_libm::powf((v + 0.055) / 1.055, 2.4)
        }
    })
}
