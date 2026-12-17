//! GPU scroll-blit transfer geometry, lazy ping-pong backing texture (`ScrollBack`), and
//! copy / render-pass shift emission for rigidly translating viewports and sliding panes.
//!
//! DX12, Vulkan, Metal, and WebGPU forbid reading and writing the same texture subresource in
//! place, so executing a GPU scroll shift without reading back from the swap chain uses a lazy
//! second viewport-sized render target (`ScrollBack`) ping-ponged against the retained
//! `"last frame"` texture:
//!
//! - **Copy path (non-Metal `COPY_DST` targets):** copy uncovered stationary complement strips
//!   (`viewport \ dst_rect`) and the shifted interior (`src_rect -> dst_rect`) via
//!   `copy_texture_to_texture`, clear and redraw only `dirty_rects` (`LoadOp::Load`), swap
//!   `Retained` with `ScrollBack`, and restore into the drawable via [`super::CopyRing`].
//! - **Render-pass path (Metal and non-`COPY_DST` targets with `BASE_VERTEX`):** open
//!   `frame (damage)` on `ScrollBack` with `LoadOp::Clear(TRANSPARENT)` (avoiding a TBDR tile
//!   load), emit at most 5 scissored fullscreen-triangle `textureLoad` draws reusing precompiled
//!   `BACKDROP_BLIT_WGSL` (uncovered complement strips at offset `(0, 0)` + shifted `dst_rect`),
//!   then clear and redraw only `dirty_rects` in the **same** render pass before restoring via
//!   `damage blit` and swapping the ping-pong textures, views, and bind groups.
//!
//! `ScrollBack` is allocated lazily only when a `Current` retained texture actually executes a
//! scroll-blit frame (within [`SCROLL_BACK_MAX_BYTES`]), survives transient catch-up whole draws
//! while `Retained` remains allocated at the same `(size, format, view_format, needs_blit)`, and
//! is retired after [`SCROLL_BACK_IDLE_FRAMES`] consecutive non-scroll frames or on any `Retained`
//! trim, resize, format change, or release.

#![forbid(unsafe_code)]

/// Maximum logical byte size (`width * height * bpp`) allowed for the lazy ping-pong `ScrollBack`
/// texture (`32 MiB`: covers 1080p SDR `7.9 MiB`, 1440p SDR `14 MiB`, and 4K SDR `31.6 MiB` while
/// capping out 5K/HDR viewports).
pub const SCROLL_BACK_MAX_BYTES: u64 = 32 << 20;

/// Consecutive non-scroll armed frames before an allocated `ScrollBack` texture is released
/// (`~0.38 s` at 120 Hz / `0.75 s` at 60 Hz; keeps active scroll bursts warm while reclaiming
/// ping-pong VRAM promptly after scrolling settles, and still released immediately on any
/// `Retained` active/idle trim, unfocused release, resize, or format change).
pub const SCROLL_BACK_IDLE_FRAMES: u32 = 45;
const _: () = assert!(SCROLL_BACK_IDLE_FRAMES >= 2);

/// Whether a `(width, height)` target of `format` fits within [`SCROLL_BACK_MAX_BYTES`] so the
/// renderer can allocate its lazy ping-pong `ScrollBack` texture.
#[inline]
pub fn scroll_blit_fits(size: (u32, u32), format: rune_gpu::TextureFormat) -> bool {
    size.0 > 0
        && size.1 > 0
        && super::RetainedSpec::logical_bytes_for(size, format) <= SCROLL_BACK_MAX_BYTES
}

/// One validated pixel shift on the retained damage surface: copies `width × height` texels from
/// `(src_x, src_y)` in the previous frame to `(dst_x, dst_y)` in the new frame.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ScrollBlit {
    pub src_x: u32,
    pub src_y: u32,
    pub dst_x: u32,
    pub dst_y: u32,
    pub width: u32,
    pub height: u32,
}

impl ScrollBlit {
    /// Whether this shift is non-empty, moves by at least one pixel horizontally or vertically
    /// (`src_x != dst_x || src_y != dst_y`), and keeps both source and destination rectangles
    /// strictly inside `size`.
    #[inline]
    pub const fn is_valid_for(self, size: (u32, u32)) -> bool {
        match (
            self.src_x.checked_add(self.width),
            self.src_y.checked_add(self.height),
            self.dst_x.checked_add(self.width),
            self.dst_y.checked_add(self.height),
        ) {
            (Some(src_x1), Some(src_y1), Some(dst_x1), Some(dst_y1)) => {
                self.width > 0
                    && self.height > 0
                    && (self.src_x != self.dst_x || self.src_y != self.dst_y)
                    && src_x1 <= size.0
                    && src_y1 <= size.1
                    && dst_x1 <= size.0
                    && dst_y1 <= size.1
            }
            _ => false,
        }
    }

    /// Source rectangle `[x, y, width, height]`.
    #[inline]
    pub const fn src_xywh(self) -> [u32; 4] {
        [self.src_x, self.src_y, self.width, self.height]
    }

    /// Destination rectangle `[x, y, width, height]`.
    #[inline]
    pub const fn dst_xywh(self) -> [u32; 4] {
        [self.dst_x, self.dst_y, self.width, self.height]
    }

    /// Source rectangle `[x0, y0, x1, y1)` clamped to `i32::MAX`.
    #[inline]
    pub const fn src_rect_i32(self) -> [i32; 4] {
        rect_xywh_to_i32(self.src_x, self.src_y, self.width, self.height)
    }

    /// Destination rectangle `[x0, y0, x1, y1)` clamped to `i32::MAX`.
    #[inline]
    pub const fn dst_rect_i32(self) -> [i32; 4] {
        rect_xywh_to_i32(self.dst_x, self.dst_y, self.width, self.height)
    }

    /// Signed pixel translation `(dst_x - src_x, dst_y - src_y)` clamped to `i32`.
    #[inline]
    pub const fn delta(self) -> (i32, i32) {
        let dx = (self.dst_x as i64) - (self.src_x as i64);
        let dy = (self.dst_y as i64) - (self.src_y as i64);
        (clamp_i64_i32(dx), clamp_i64_i32(dy))
    }

    /// Packs signed `(src_x - dst_x, src_y - dst_y)` into `@builtin(instance_index)` for
    /// [`crate::pass::blit::BACKDROP_BLIT_WGSL`] (`textureLoad(source, dst_px + offset, 0)`).
    #[inline]
    pub const fn pack_render_pass_offset(self) -> Option<u32> {
        let dx = (self.src_x as i64) - (self.dst_x as i64);
        let dy = (self.src_y as i64) - (self.dst_y as i64);
        if dx < i32::MIN as i64
            || dx > i32::MAX as i64
            || dy < i32::MIN as i64
            || dy > i32::MAX as i64
        {
            return None;
        }
        crate::pass::blit::pack_texel_offset(dx as i32, dy as i32)
    }

    /// Computes up to four pairwise-disjoint `[x, y, width, height]` rectangles forming the exact
    /// complement `[0, 0, size.0, size.1] \ dst_rect`. The disjoint union of these strips and
    /// [`Self::dst_xywh`] partitions `[0, size.0) × [0, size.1)` with zero gaps and zero overlap.
    pub const fn complement_strips(self, size: (u32, u32)) -> ([[u32; 4]; 4], usize) {
        let mut out = [[0u32; 4]; 4];
        let mut len = 0usize;
        if !self.is_valid_for(size) {
            return (out, 0);
        }
        let (w, h) = size;
        let x0 = self.dst_x;
        let y0 = self.dst_y;
        let x1 = self.dst_x + self.width;
        let y1 = self.dst_y + self.height;
        if y0 > 0 {
            out[len] = [0, 0, w, y0];
            len += 1;
        }
        if y1 < h {
            out[len] = [0, y1, w, h - y1];
            len += 1;
        }
        if x0 > 0 {
            out[len] = [0, y0, x0, self.height];
            len += 1;
        }
        if x1 < w {
            out[len] = [x1, y0, w - x1, self.height];
            len += 1;
        }
        (out, len)
    }
}

#[inline]
const fn clamp_i64_i32(v: i64) -> i32 {
    if v < i32::MIN as i64 {
        i32::MIN
    } else if v > i32::MAX as i64 {
        i32::MAX
    } else {
        v as i32
    }
}

#[inline]
const fn clamp_u32_i32(v: u32) -> i32 {
    if v > i32::MAX as u32 {
        i32::MAX
    } else {
        v as i32
    }
}

#[inline]
const fn rect_xywh_to_i32(x: u32, y: u32, w: u32, h: u32) -> [i32; 4] {
    [
        clamp_u32_i32(x),
        clamp_u32_i32(y),
        clamp_u32_i32(x.saturating_add(w)),
        clamp_u32_i32(y.saturating_add(h)),
    ]
}

/// Lazy ping-pong backing texture paired with [`super::Retained`] during active scroll-blit bursts.
pub struct ScrollBack {
    pub texture: rune_staging::OwnedTexture,
    pub view: rune_gpu::TextureView,
    pub view_format: rune_gpu::TextureFormat,
    /// Cached fullscreen exact-texel restore bind group (`Blit`) for `self.view` when `needs_blit`.
    pub blit_bind: Option<rune_gpu::BindGroup>,
    /// Cached offset-blit source bind group (`OffsetBlit`) for `self.view` when `needs_blit`.
    pub offset_blit_bind: Option<rune_gpu::BindGroup>,
    /// Cached offset-blit source bind group (`OffsetBlit`) for the paired `Retained::view` when
    /// `needs_blit`; swapped with `offset_blit_bind` whenever `Retained` and `ScrollBack` swap
    /// textures/views so steady-state ping-pong scrolling allocates zero bind groups per frame.
    pub kept_offset_blit_bind: Option<rune_gpu::BindGroup>,
    pub idle_frames: u32,
}

impl ScrollBack {
    /// Whether this backing texture matches `(size, format, view_format, needs_blit)` and holds
    /// the required usages and bind groups for its execution path.
    #[inline]
    pub fn matches(
        &self,
        size: (u32, u32),
        format: rune_gpu::TextureFormat,
        view_format: rune_gpu::TextureFormat,
        needs_blit: bool,
    ) -> bool {
        let required = rune_gpu::TextureUsages::RENDER_ATTACHMENT
            | rune_gpu::TextureUsages::COPY_SRC
            | if needs_blit {
                rune_gpu::TextureUsages::TEXTURE_BINDING
            } else {
                rune_gpu::TextureUsages::COPY_DST
            };
        (self.texture.width(), self.texture.height()) == size
            && self.texture.format() == format
            && self.view_format == view_format
            && self.texture.usage().contains(required)
            && (!needs_blit
                || (self.blit_bind.is_some()
                    && self.offset_blit_bind.is_some()
                    && self.kept_offset_blit_bind.is_some()))
    }

    /// Allocates a viewport-sized ping-pong texture matching `Retained`'s geometry, format,
    /// `view_format`, and `needs_blit` usage (`TEXTURE_BINDING` + bind groups vs `COPY_DST`).
    #[allow(clippy::too_many_arguments)]
    pub fn allocate(
        device: &rune_gpu::Device,
        size: (u32, u32),
        format: rune_gpu::TextureFormat,
        view_format: rune_gpu::TextureFormat,
        needs_blit: bool,
        blit: Option<&super::Blit>,
        offset_blit: Option<&super::OffsetBlit>,
        kept_view: Option<&rune_gpu::TextureView>,
    ) -> Self {
        let view_formats = if view_format != format { &[view_format][..] } else { &[] };
        let usage = rune_gpu::TextureUsages::RENDER_ATTACHMENT
            | rune_gpu::TextureUsages::COPY_SRC
            | if needs_blit {
                rune_gpu::TextureUsages::TEXTURE_BINDING
            } else {
                rune_gpu::TextureUsages::COPY_DST
            };
        let texture = device.create_texture(&rune_gpu::TextureDescriptor {
            label: Some("last frame scroll"),
            size: rune_gpu::Extent3d {
                width: size.0,
                height: size.1,
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: rune_gpu::TextureDimension::D2,
            format,
            usage,
            view_formats,
        });
        let view = texture.create_view(&rune_gpu::TextureViewDescriptor {
            format: (view_format != format).then_some(view_format),
            ..Default::default()
        });
        let blit_bind = needs_blit
            .then(|| blit.map(|b| b.bind(device, &view)))
            .flatten();
        let offset_blit_bind = needs_blit
            .then(|| offset_blit.map(|b| b.bind(device, &view)))
            .flatten();
        let kept_offset_blit_bind = needs_blit
            .then(|| offset_blit.zip(kept_view).map(|(b, v)| b.bind(device, v)))
            .flatten();
        Self {
            texture: texture.into(),
            view,
            view_format,
            blit_bind,
            offset_blit_bind,
            kept_offset_blit_bind,
            idle_frames: 0,
        }
    }
}

/// Which GPU encoding path executed the last [`ScrollBlit`] shift.
#[cfg(any(test, feature = "test-hooks"))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ScrollBlitPath {
    /// Non-Metal `COPY_DST` path using `CommandEncoder::copy_texture_to_texture`.
    Copy,
    /// Single-pass `textureLoad` render-pass shift (`BACKDROP_BLIT_WGSL`) on `LoadOp::Clear`.
    RenderPass,
}

/// Zero-sized in non-test builds; records the last [`ScrollBlit`] and execution path executed on
/// the GPU by `draw_armed_with_timed`.
#[derive(Default)]
pub struct ScrollBlitRecord(
    #[cfg(any(test, feature = "test-hooks"))] Option<(ScrollBlit, ScrollBlitPath)>,
);

impl ScrollBlitRecord {
    #[inline]
    #[cfg_attr(not(any(test, feature = "test-hooks")), allow(unused_variables))]
    pub fn record(&mut self, blit: ScrollBlit, render_pass: bool) {
        #[cfg(any(test, feature = "test-hooks"))]
        {
            self.0 = Some((
                blit,
                if render_pass {
                    ScrollBlitPath::RenderPass
                } else {
                    ScrollBlitPath::Copy
                },
            ));
        }
    }

    #[cfg(any(test, feature = "test-hooks"))]
    #[inline]
    pub fn get(&self) -> Option<ScrollBlit> {
        self.0.map(|(blit, _)| blit)
    }

    #[cfg(any(test, feature = "test-hooks"))]
    #[inline]
    pub fn path(&self) -> Option<ScrollBlitPath> {
        self.0.map(|(_, path)| path)
    }
}

/// Lazily ensures `d.offset_blit` (when `needs_blit`) and a matching [`ScrollBack`] on a
/// `Current` retained texture, returning any replaced backing texture to drop outside the mutex.
pub(super) fn ensure_scroll_back(
    d: &mut super::DamageState,
    device: &rune_gpu::Device,
    size: (u32, u32),
    format: rune_gpu::TextureFormat,
    view_format: rune_gpu::TextureFormat,
    needs_blit: bool,
) -> Option<ScrollBack> {
    if !d.retained.is_current() {
        return None;
    }
    if needs_blit
        && d.offset_blit
            .as_ref()
            .is_none_or(|b| b.format != view_format)
    {
        d.offset_blit = Some(super::OffsetBlit::new(device, view_format));
    }
    let blit_pipe = d.blit.as_ref();
    let offset_pipe = d.offset_blit.as_ref();
    let Some((r, true)) = d.retained.as_allocated_mut() else {
        return None;
    };
    if r.scroll_back
        .as_ref()
        .is_some_and(|b| b.matches(size, format, view_format, needs_blit))
    {
        return None;
    }
    r.scroll_back.replace(ScrollBack::allocate(
        device,
        size,
        format,
        view_format,
        needs_blit,
        blit_pipe,
        offset_pipe,
        Some(&r.view),
    ))
}

/// Whether `[sx, sy, sw, sh]` is completely contained inside at least one `[dx, dy, dw, dh]` rect
/// in `dirty_rects`, making a stationary copy of that strip redundant before the partial redraw.
#[inline]
pub(super) fn strip_covered_by_dirty(strip: [u32; 4], dirty_rects: &[[u32; 4]]) -> bool {
    let [sx, sy, sw, sh] = strip;
    let sx1 = sx.saturating_add(sw);
    let sy1 = sy.saturating_add(sh);
    dirty_rects.iter().any(|&[dx, dy, dw, dh]| {
        dx <= sx && dy <= sy && dx.saturating_add(dw) >= sx1 && dy.saturating_add(dh) >= sy1
    })
}

/// Encodes the non-overlapping `src -> dst` texture copies for one scroll-blit frame:
/// 1. Each stationary complement strip not completely covered by a dirty rect (1:1 same origin).
/// 2. The shifted interior `blit.src -> blit.dst`.
pub(super) fn encode_scroll_blit_copy(
    encoder: &mut rune_gpu::CommandEncoder,
    src: &rune_gpu::Texture,
    dst: &rune_gpu::Texture,
    blit: ScrollBlit,
    size: (u32, u32),
    dirty_rects: &[[u32; 4]],
) {
    let (strips, strip_count) = blit.complement_strips(size);
    for &strip in &strips[..strip_count] {
        if strip_covered_by_dirty(strip, dirty_rects) {
            continue;
        }
        let [x, y, width, height] = strip;
        let origin = rune_gpu::Origin3d { x, y, z: 0 };
        let mut src_copy = src.as_image_copy();
        src_copy.origin = origin;
        let mut dst_copy = dst.as_image_copy();
        dst_copy.origin = origin;
        encoder.copy_texture_to_texture(
            src_copy,
            dst_copy,
            rune_gpu::Extent3d { width, height, depth_or_array_layers: 1 },
        );
    }
    let mut src_copy = src.as_image_copy();
    src_copy.origin = rune_gpu::Origin3d { x: blit.src_x, y: blit.src_y, z: 0 };
    let mut dst_copy = dst.as_image_copy();
    dst_copy.origin = rune_gpu::Origin3d { x: blit.dst_x, y: blit.dst_y, z: 0 };
    encoder.copy_texture_to_texture(
        src_copy,
        dst_copy,
        rune_gpu::Extent3d {
            width: blit.width,
            height: blit.height,
            depth_or_array_layers: 1,
        },
    );
}

/// Encodes the single-pass exact-texel `textureLoad` scroll shift at the top of
/// `frame (damage)` (`LoadOp::Clear(TRANSPARENT)` on `ScrollBack`), emitting at most 5 scissored
/// fullscreen-triangle draws (`<= 4` uncovered stationary complement strips at offset `(0, 0)` +
/// `1` shifted interior `blit.dst_xywh()` at `shift_packed`) and returning the draw count.
pub(super) fn encode_scroll_blit_pass(
    pass: &mut rune_gpu::RenderPass<'_>,
    pipeline: &rune_gpu::RenderPipeline,
    kept_offset_blit_bind: &rune_gpu::BindGroup,
    blit: ScrollBlit,
    shift_packed: u32,
    size: (u32, u32),
    dirty_rects: &[[u32; 4]],
) -> u32 {
    let Some(zero_packed) = crate::pass::blit::pack_texel_offset(0, 0) else {
        unreachable!("(0, 0) offset is always packable");
    };
    pass.set_pipeline(pipeline);
    pass.set_bind_group(0, kept_offset_blit_bind, &[]);
    let mut draws = 0u32;
    let (strips, strip_count) = blit.complement_strips(size);
    for &strip in &strips[..strip_count] {
        if strip_covered_by_dirty(strip, dirty_rects) {
            continue;
        }
        let [x, y, width, height] = strip;
        pass.set_scissor_rect(x, y, width, height);
        pass.draw(0..3, zero_packed..zero_packed + 1);
        draws += 1;
    }
    let [x, y, width, height] = blit.dst_xywh();
    pass.set_scissor_rect(x, y, width, height);
    pass.draw(0..3, shift_packed..shift_packed + 1);
    draws += 1;
    draws
}

#[cfg(test)]
#[path = "scroll_blit_tests.rs"]
mod scroll_blit_tests;
