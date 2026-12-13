//! GPU scroll-blit transfer geometry, lazy ping-pong backing texture (`ScrollBack`), and
//! command-encoder copy emission for rigidly translating viewports and sliding panes.
//!
//! DX12, Vulkan, and WebGPU forbid copying a texture onto itself (`src == dst` on the same
//! subresource), so executing a GPU scroll shift without reading back from the swap chain uses a
//! lazy second viewport-sized render target (`ScrollBack`) ping-ponged against the retained
//! `"last frame"` texture:
//!
//! 1. Copy the stationary complement strips (`viewport \ dst_rect`, skipping any strip fully
//!    covered by `dirty_rects`) and the shifted interior (`src_rect -> dst_rect`) from the
//!    previous retained texture into `ScrollBack`.
//! 2. Clear and redraw only the narrow `dirty_rects` into `ScrollBack` (`LoadOp::Load`).
//! 3. Swap `Retained`'s primary surface with `ScrollBack`, then restore the updated retained
//!    texture into the presentation target via [`super::CopyRing`].
//!
//! `ScrollBack` is allocated lazily only when a `Current` retained texture actually executes a
//! scroll-blit frame (within [`SCROLL_BACK_MAX_BYTES`] and only on `COPY_DST` non-Metal targets),
//! survives transient catch-up whole draws while `Retained` remains allocated at the same
//! `(size, format)`, and is retired after [`SCROLL_BACK_IDLE_FRAMES`] consecutive non-scroll
//! frames or on any `Retained` trim, resize, format change, or release.

#![forbid(unsafe_code)]

/// Maximum logical byte size (`width * height * bpp`) allowed for the lazy ping-pong `ScrollBack`
/// texture (`32 MiB`: covers 1080p SDR `7.9 MiB`, 1440p SDR `14 MiB`, and 4K SDR `31.6 MiB` while
/// capping out 5K/HDR viewports).
pub const SCROLL_BACK_MAX_BYTES: u64 = 32 << 20;

/// Consecutive non-scroll armed frames before an allocated `ScrollBack` texture is released
/// (`~1.8 s` at 165 Hz / `2.5 s` at 120 Hz / `5.0 s` at 60 Hz; still released immediately on any
/// `Retained` active/idle trim, unfocused release, resize, or format change).
pub const SCROLL_BACK_IDLE_FRAMES: u32 = 300;
const _: () = assert!(SCROLL_BACK_IDLE_FRAMES >= 2);

/// Whether a `(width, height)` target of `format` fits within [`SCROLL_BACK_MAX_BYTES`] so the
/// renderer can allocate its lazy ping-pong `ScrollBack` texture.
#[inline]
pub fn scroll_blit_fits(size: (u32, u32), format: wgpu::TextureFormat) -> bool {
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
    pub view: wgpu::TextureView,
    pub idle_frames: u32,
}

impl ScrollBack {
    /// Whether this backing texture matches `size` and `format` and supports copy + render ops.
    #[inline]
    pub fn matches(&self, size: (u32, u32), format: wgpu::TextureFormat) -> bool {
        (self.texture.width(), self.texture.height()) == size
            && self.texture.format() == format
            && self.texture.usage().contains(
                wgpu::TextureUsages::RENDER_ATTACHMENT
                    | wgpu::TextureUsages::COPY_SRC
                    | wgpu::TextureUsages::COPY_DST,
            )
    }

    /// Allocates a viewport-sized ping-pong texture matching `Retained`'s geometry and format.
    pub fn allocate(
        device: &wgpu::Device,
        size: (u32, u32),
        format: wgpu::TextureFormat,
        view_format: wgpu::TextureFormat,
    ) -> Self {
        let view_formats = if view_format != format { &[view_format][..] } else { &[] };
        let texture = device.create_texture(&wgpu::TextureDescriptor {
            label: Some("last frame scroll"),
            size: wgpu::Extent3d {
                width: size.0,
                height: size.1,
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT
                | wgpu::TextureUsages::COPY_SRC
                | wgpu::TextureUsages::COPY_DST,
            view_formats,
        });
        let view = texture.create_view(&wgpu::TextureViewDescriptor {
            format: (view_format != format).then_some(view_format),
            ..Default::default()
        });
        Self { texture: texture.into(), view, idle_frames: 0 }
    }
}

/// Zero-sized in non-test builds; records the last [`ScrollBlit`] executed on the GPU by
/// `draw_armed_with_timed`.
#[derive(Default)]
pub struct ScrollBlitRecord(#[cfg(any(test, feature = "test-hooks"))] Option<ScrollBlit>);

impl ScrollBlitRecord {
    #[inline]
    #[cfg_attr(not(any(test, feature = "test-hooks")), allow(unused_variables))]
    pub fn record(&mut self, blit: ScrollBlit) {
        #[cfg(any(test, feature = "test-hooks"))]
        {
            self.0 = Some(blit);
        }
    }

    #[cfg(any(test, feature = "test-hooks"))]
    #[inline]
    pub fn get(&self) -> Option<ScrollBlit> {
        self.0
    }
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
    encoder: &mut wgpu::CommandEncoder,
    src: &wgpu::Texture,
    dst: &wgpu::Texture,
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
        let origin = wgpu::Origin3d { x, y, z: 0 };
        let mut src_copy = src.as_image_copy();
        src_copy.origin = origin;
        let mut dst_copy = dst.as_image_copy();
        dst_copy.origin = origin;
        encoder.copy_texture_to_texture(
            src_copy,
            dst_copy,
            wgpu::Extent3d { width, height, depth_or_array_layers: 1 },
        );
    }
    let mut src_copy = src.as_image_copy();
    src_copy.origin = wgpu::Origin3d { x: blit.src_x, y: blit.src_y, z: 0 };
    let mut dst_copy = dst.as_image_copy();
    dst_copy.origin = wgpu::Origin3d { x: blit.dst_x, y: blit.dst_y, z: 0 };
    encoder.copy_texture_to_texture(
        src_copy,
        dst_copy,
        wgpu::Extent3d {
            width: blit.width,
            height: blit.height,
            depth_or_array_layers: 1,
        },
    );
}

#[cfg(test)]
#[path = "scroll_blit_tests.rs"]
mod scroll_blit_tests;
