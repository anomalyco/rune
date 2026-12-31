//! `KIND_IMAGE` tile rasterization: hoisted instance invariants, verified-opaque 1:1 sRGB
//! `RGBA -> BGRA` span swizzling, and exact scalar fallback for edges, filters, tints, wraps,
//! Display P3, and scratch layers.

use super::Painter;
use super::segments::row_segments;
use super::super::bin::TILE_W;
use super::super::blend;
use super::super::shade::{
    Clip, ImageRow, PreparedImage, is_span_opaque, swizzle_opaque_rgba_to_bgra,
};
use rune_paint::Instance;

impl Painter<'_, '_> {
    /// A `KIND_IMAGE` from its image page.
    #[inline(never)]
    pub(super) fn image(&mut self, i: &Instance, r: [u32; 4], clip: &Clip) {
        let scene = self.scene;
        let Some(page) = scene.images.get(i.params[0] as usize) else {
            return;
        };
        let Some(prep) = PreparedImage::new(i, page) else {
            return;
        };
        let prep = prep.with_linear(scene.linear_target());
        let segs = self.segments(r, prep.interior(), clip);
        if self.depth == 0
            && !scene.sw_fx.root_additive
            && let Some(d1) = prep.direct_1to1()
        {
            for (y, seg) in row_segments(&segs, r[1]..r[3]) {
                let py = y as f32 + 0.5;
                let row_alpha = seg.row_alpha(clip, py);
                if row_alpha <= 0.0 {
                    continue;
                }
                let whole = seg.whole;
                let (ia, ib) = if row_alpha == 1.0 { seg.solid } else { (r[2], r[2]) };
                let mut edge_row: Option<Option<ImageRow<'_>>> = None;
                for (va, vb) in seg.vis.iter() {
                    let left_end = ia.clamp(va, vb);
                    if va < left_end {
                        let row = *edge_row.get_or_insert_with(|| prep.prepare_row(y));
                        if let Some(row) = row {
                            self.image_edge_run(&prep, &row, clip, whole, row_alpha, y, py, va..left_end);
                        }
                    }
                    let mid_a = ia.max(va);
                    let mid_b = ib.min(vb);
                    if mid_b > mid_a {
                        let src_bytes = prep.direct_src_span(d1, mid_a, mid_b, y);
                        let dst_bytes = self.surface.row(mid_a, y, mid_b - mid_a);
                        let src_px = src_bytes.as_chunks::<4>().0;
                        let dst_px = dst_bytes.as_chunks_mut::<4>().0;
                        if is_span_opaque(src_px) {
                            swizzle_opaque_rgba_to_bgra(dst_px, src_px);
                            self.stats.span_px += u64::from(mid_b - mid_a);
                        } else {
                            let (opaque_px, blended_px) =
                                blit_1to1_srgb_mixed(&prep, dst_px, src_px);
                            self.stats.span_px += opaque_px;
                            self.stats.shaded_px += blended_px;
                        }
                    }
                    let right_start = ib.clamp(va, vb);
                    if right_start < vb {
                        let row = *edge_row.get_or_insert_with(|| prep.prepare_row(y));
                        if let Some(row) = row {
                            self.image_edge_run(&prep, &row, clip, whole, row_alpha, y, py, right_start..vb);
                        }
                    }
                }
            }
            self.segs = segs;
            return;
        }
        let mut buf = [[0.0f32; 4]; TILE_W as usize];
        for (y, seg) in row_segments(&segs, r[1]..r[3]) {
            let py = y as f32 + 0.5;
            let row_alpha = seg.row_alpha(clip, py);
            if row_alpha <= 0.0 {
                continue;
            }
            let Some(row) = prep.prepare_row(y) else {
                continue;
            };
            let (whole, (ia, ib)) = (seg.whole, seg.solid);
            for (va, vb) in seg.vis.iter() {
                let left_end = ia.clamp(va, vb);
                if va < left_end {
                    self.image_edge_run(&prep, &row, clip, whole, row_alpha, y, py, va..left_end);
                }
                let mid_a = ia.max(va);
                let mid_b = ib.min(vb);
                let mut x = mid_a;
                while x < mid_b {
                    let n = (mid_b - x).min(TILE_W) as usize;
                    let non_zero = row.sample_interior_row(&prep, x, &mut buf[..n]);
                    if non_zero > 0 {
                        self.stats.shaded_px += non_zero;
                        self.put_row(x, y, &buf[..n], row_alpha);
                    }
                    x += n as u32;
                }
                let right_start = ib.clamp(va, vb);
                if right_start < vb {
                    self.image_edge_run(&prep, &row, clip, whole, row_alpha, y, py, right_start..vb);
                }
            }
        }
        self.segs = segs;
    }

    #[allow(clippy::too_many_arguments)]
    #[inline]
    fn image_edge_run(
        &mut self,
        prep: &PreparedImage<'_>,
        row: &ImageRow<'_>,
        clip: &Clip,
        whole: (f32, f32),
        row_alpha: f32,
        y: u32,
        py: f32,
        xs: std::ops::Range<u32>,
    ) {
        for x in xs {
            let px = x as f32 + 0.5;
            let c = row.sample_edge(prep, px);
            if c == [0.0; 4] {
                continue;
            }
            let a = if px >= whole.0 && px <= whole.1 {
                row_alpha
            } else {
                clip.alpha([px, py])
            };
            self.stats.shaded_px += 1;
            self.put(x, y, c.map(|v| v * a));
        }
    }
}

/// Blits a mixed-alpha 1:1 sRGB untinted full-opacity interior span into `dst_px`: clear pixels
/// are skipped, opaque pixels swizzle directly, and translucent pixels blend through the exact
/// sRGB premul/straight decoder. Returns `(opaque_px, blended_px)`.
#[inline]
fn blit_1to1_srgb_mixed(
    prep: &PreparedImage<'_>,
    dst_px: &mut [[u8; 4]],
    src_px: &[[u8; 4]],
) -> (u64, u64) {
    let mut opaque_px = 0u64;
    let mut blended_px = 0u64;
    for (d, s) in dst_px.iter_mut().zip(src_px.iter()) {
        match s[3] {
            0 => {}
            255 => {
                *d = [s[2], s[1], s[0], 255];
                opaque_px += 1;
            }
            _ => {
                let c = prep.decode_srgb_translucent(*s);
                blend::over_rgba(d, c);
                blended_px += 1;
            }
        }
    }
    (opaque_px, blended_px)
}
