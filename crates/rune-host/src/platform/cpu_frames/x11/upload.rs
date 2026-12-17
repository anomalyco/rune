//! X11 CPU-frame dirty-rectangle planning, row packing, and `maximum_request_length` strip
//! splitting.
//!
//! Keeps disjoint dirty tiles (such as a blinking caret and a top-right status indicator) as
//! separate `PutImage` / `ShmPutImage` regions instead of collapsing them into a full-window
//! bounding box, while coalescing nearby or dense clusters to avoid per-request overhead and
//! splitting tall or wide regions so every socket `PutImage` fits strictly within the X server's
//! `maximum_request_length`.

/// Fixed X11 `PutImage` request header (24 bytes) plus the 4-byte `BIG-REQUESTS` extended length
/// word so computed strip sizes stay strictly within `maximum_request_bytes()` whether or not
/// `BIG-REQUESTS` is used.
#[doc(hidden)] pub const PUT_IMAGE_HEADER_BYTES: usize = 28;

/// Upper bound on disjoint upload rectangles emitted for a single frame.
#[doc(hidden)] pub const MAX_UPLOAD_RECTS: usize = 16;

/// Merge two rectangles when their union bounding box adds at most this many extra pixels
/// (equivalent to two 64x32 CPU painter tiles, or 16 KiB of 32-bpp BGRA pixels).
#[doc(hidden)] pub const COALESCE_WASTE_PIXELS: u64 = 4_096;

/// Hard cap on input rectangle count before falling back to a single bounding box so planning
/// stays strictly bounded in time even for pathological inputs.
const MAX_INPUT_RECTS_BEFORE_BBOX: usize = 64;

/// Collapse the remaining planned rectangles into their overall bounding box once their combined
/// area covers at least 3/4 (75%) of that bounding box.
const BBOX_DENSITY_NUM: u64 = 3;
const BBOX_DENSITY_DEN: u64 = 4;

/// One `PutImage` strip guaranteed to fit within `max_image_bytes` and X11 `i16`/`u16` coordinate
/// bounds.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)] pub struct UploadStrip {
    #[doc(hidden)] pub rect: [u32; 4],
    #[doc(hidden)] pub dst_x: i16,
    #[doc(hidden)] pub dst_y: i16,
    #[doc(hidden)] pub width: u16,
    #[doc(hidden)] pub height: u16,
}

/// Returns the maximum pixel payload bytes a single X11 `PutImage` request may carry given the
/// server's `maximum_request_bytes()`.
#[inline]
#[doc(hidden)] pub fn max_image_bytes(maximum_request_bytes: usize) -> usize {
    maximum_request_bytes.saturating_sub(PUT_IMAGE_HEADER_BYTES)
}

#[inline]
fn rect_area(r: [u32; 4]) -> u64 {
    u64::from(r[2].saturating_sub(r[0])) * u64::from(r[3].saturating_sub(r[1]))
}

#[inline]
fn rect_union(a: [u32; 4], b: [u32; 4]) -> [u32; 4] {
    [a[0].min(b[0]), a[1].min(b[1]), a[2].max(b[2]), a[3].max(b[3])]
}

#[inline]
fn rect_intersect_area(a: [u32; 4], b: [u32; 4]) -> u64 {
    let x0 = a[0].max(b[0]);
    let y0 = a[1].max(b[1]);
    let x1 = a[2].min(b[2]);
    let y1 = a[3].min(b[3]);
    if x1 > x0 && y1 > y0 {
        u64::from(x1 - x0) * u64::from(y1 - y0)
    } else {
        0
    }
}

/// Extra pixels added by replacing `a` and `b` with their bounding union.
#[inline]
fn merge_waste(a: [u32; 4], b: [u32; 4]) -> u64 {
    let u = rect_union(a, b);
    let covered = rect_area(a) + rect_area(b) - rect_intersect_area(a, b);
    rect_area(u).saturating_sub(covered)
}

/// Plans bounded, coalesced upload rectangles clipped to `size` into `out`.
///
/// - Clips out-of-bounds rectangles and discards empty ones.
/// - Greedily merges pairs whose union wastes at most [`COALESCE_WASTE_PIXELS`] (eliminating
///   contained/adjacent/nearby tiles), and continues merging lowest-waste pairs until at most
///   [`MAX_UPLOAD_RECTS`] remain.
/// - Collapses to a single bounding box when the planned set already fills >= 75% of its bounding
///   box or when the total wasted area is within the per-call threshold.
/// - Preserves disjoint distant rectangles (such as opposite-corner tiles or L-shaped chrome).
#[doc(hidden)] pub fn plan_rects(rects: &[[u32; 4]], size: (u32, u32), out: &mut Vec<[u32; 4]>) {
    out.clear();
    if size.0 == 0 || size.1 == 0 {
        return;
    }

    for &r in rects {
        let x0 = r[0].min(size.0);
        let y0 = r[1].min(size.1);
        let x1 = r[2].min(size.0);
        let y1 = r[3].min(size.1);
        if x1 > x0 && y1 > y0 {
            out.push([x0, y0, x1, y1]);
        }
    }

    if out.len() <= 1 {
        return;
    }

    if out.len() > MAX_INPUT_RECTS_BEFORE_BBOX {
        if let Some(bbox) = super::super::bounds(out, size) {
            out.clear();
            out.push(bbox);
        } else {
            out.clear();
        }
        return;
    }

    while out.len() > 1 {
        let mut best: Option<(usize, usize, u64)> = None;
        for i in 0..out.len() {
            for j in (i + 1)..out.len() {
                let waste = merge_waste(out[i], out[j]);
                if best.is_none_or(|(_, _, b)| waste < b) {
                    best = Some((i, j, waste));
                }
            }
        }
        let Some((i, j, waste)) = best else {
            break;
        };
        if waste <= COALESCE_WASTE_PIXELS || out.len() > MAX_UPLOAD_RECTS {
            out[i] = rect_union(out[i], out[j]);
            out.swap_remove(j);
        } else {
            break;
        }
    }

    if out.len() > 1 {
        if let Some(bbox) = super::super::bounds(out, size) {
            let bbox_area = rect_area(bbox);
            let sum_area: u64 = out.iter().map(|&r| rect_area(r)).sum();
            let call_budget = COALESCE_WASTE_PIXELS.saturating_mul((out.len() as u64) - 1);
            let dense = sum_area.saturating_mul(BBOX_DENSITY_DEN)
                >= bbox_area.saturating_mul(BBOX_DENSITY_NUM);
            let cheap_bbox = bbox_area.saturating_sub(sum_area) <= call_budget;
            if dense || cheap_bbox {
                out.clear();
                out.push(bbox);
            }
        } else {
            out.clear();
        }
    }

    rune_core::sort::small_sort_unstable_by(out, |a, b| {
        (a[1], a[0], a[3], a[2]) < (b[1], b[0], b[3], b[2])
    });
}

/// Splits `rect` into `PutImage` strips each strictly `<= max_image_bytes` and within X11
/// `i16`/`u16` coordinate bounds.
///
/// Normally splits only vertically (full rect width, maximal strip height); if a single row of
/// `rect` exceeds `max_image_bytes` (e.g. a very wide surface on a server with a small
/// `maximum_request_length`), splits horizontally into safe column spans as well.
///
/// Returns `false` if `max_image_bytes < 4` or any strip coordinate overflows X11's `i16`/`u16`
/// protocol limits.
#[doc(hidden)] pub fn split_rect_strips(
    rect: [u32; 4],
    max_image_bytes: usize,
    out: &mut Vec<UploadStrip>,
) -> bool {
    out.clear();
    if max_image_bytes < 4 {
        return false;
    }
    let [x0, y0, x1, y1] = rect;
    if x1 <= x0 || y1 <= y0 {
        return true;
    }

    let max_cols = (max_image_bytes / 4).min(usize::from(u16::MAX)) as u32;
    if max_cols == 0 {
        return false;
    }

    let mut cx = x0;
    while cx < x1 {
        let w = (x1 - cx).min(max_cols);
        let Some(row_bytes) = (w as usize).checked_mul(4) else {
            return false;
        };
        let max_rows = (max_image_bytes / row_bytes).min(usize::from(u16::MAX)) as u32;
        if max_rows == 0 {
            return false;
        }
        let Ok(dst_x) = i16::try_from(cx) else {
            return false;
        };
        let Ok(width) = u16::try_from(w) else {
            return false;
        };

        let mut y = y0;
        while y < y1 {
            let h = (y1 - y).min(max_rows);
            let Ok(dst_y) = i16::try_from(y) else {
                return false;
            };
            let Ok(height) = u16::try_from(h) else {
                return false;
            };
            out.push(UploadStrip {
                rect: [cx, y, cx + w, y + h],
                dst_x,
                dst_y,
                width,
                height,
            });
            y += h;
        }
        cx += w;
    }

    true
}

/// Returns tightly packed 32-bpp BGRA bytes for `strip` from a tightly packed `size` frame
/// buffer.
///
/// Borrows `buffer` directly with zero copy when `strip` spans the full frame width; otherwise
/// packs the sub-width rows into `scratch`, reusing its allocation across strips and frames.
#[doc(hidden)] pub fn pack_strip<'a>(
    buffer: &'a [u8],
    size: (u32, u32),
    strip: UploadStrip,
    scratch: &'a mut Vec<u8>,
) -> Option<&'a [u8]> {
    let [x0, y0, x1, y1] = strip.rect;
    if x1 <= x0 || y1 <= y0 || x1 > size.0 || y1 > size.1 {
        return None;
    }
    let stride = (size.0 as usize).checked_mul(4)?;
    let frame_bytes = stride.checked_mul(size.1 as usize)?;
    if buffer.len() < frame_bytes {
        return None;
    }

    if x0 == 0 && x1 == size.0 {
        let start = (y0 as usize).checked_mul(stride)?;
        let end = (y1 as usize).checked_mul(stride)?;
        return buffer.get(start..end);
    }

    let row_bytes = ((x1 - x0) as usize).checked_mul(4)?;
    let total_bytes = row_bytes.checked_mul((y1 - y0) as usize)?;
    let x_off = (x0 as usize).checked_mul(4)?;

    scratch.clear();
    if scratch.capacity() < total_bytes {
        scratch.try_reserve(total_bytes - scratch.len()).ok()?;
    }
    for line in y0..y1 {
        let at = (line as usize).checked_mul(stride)?.checked_add(x_off)?;
        scratch.extend_from_slice(buffer.get(at..at + row_bytes)?);
    }
    Some(scratch.as_slice())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn opposite_corner_tiles_stay_disjoint_instead_of_full_bbox() {
        let size = (1920, 1080);
        let caret = [16, 1024, 80, 1056];
        let status = [1856, 0, 1920, 32];
        let mut out = Vec::new();

        plan_rects(&[caret, status], size, &mut out);

        assert_eq!(out, vec![status, caret]);
        let uploaded_pixels: u64 = out.iter().map(|&r| rect_area(r)).sum();
        assert_eq!(uploaded_pixels, 64 * 32 * 2);
    }

    #[test]
    fn l_shaped_overlapping_bars_stay_disjoint() {
        let size = (1920, 1080);
        let top = [0, 0, 1920, 32];
        let left = [0, 0, 32, 1080];
        let mut out = Vec::new();

        plan_rects(&[top, left], size, &mut out);

        assert_eq!(out.len(), 2);
        assert!(out.contains(&top));
        assert!(out.contains(&left));
    }

    #[test]
    fn adjacent_contained_and_nearby_tiles_coalesce() {
        let size = (1920, 1080);
        let a = [0, 0, 64, 32];
        let b = [64, 0, 128, 32]; // adjacent (0 waste)
        let inside = [16, 8, 48, 24]; // contained (0 waste)
        let nearby = [144, 0, 208, 32]; // 16x32 = 512 px gap <= COALESCE_WASTE_PIXELS
        let mut out = Vec::new();

        plan_rects(&[a, b, inside, nearby], size, &mut out);

        assert_eq!(out, vec![[0, 0, 208, 32]]);
    }

    #[test]
    fn dense_cluster_falls_back_to_single_bounding_box() {
        let size = (1920, 1080);
        // Three 200x200 quadrants of a 400x400 square cover 75% of the bbox -> 1 rect.
        let r0 = [100, 100, 300, 300];
        let r1 = [300, 100, 500, 300];
        let r2 = [100, 300, 300, 500];
        let mut out = Vec::new();

        plan_rects(&[r0, r1, r2], size, &mut out);

        assert_eq!(out, vec![[100, 100, 500, 500]]);
    }

    #[test]
    fn clips_empty_and_out_of_bounds_rects_and_bounds_rect_count() {
        let size = (1000, 1000);
        let mut out = Vec::new();

        plan_rects(&[[1000, 0, 1100, 50], [50, 50, 50, 90], [980, 980, 1200, 1200]], size, &mut out);
        assert_eq!(out, vec![[980, 980, 1000, 1000]]);

        // 25 widely spaced tiles must be reduced to <= MAX_UPLOAD_RECTS.
        let mut scattered = Vec::new();
        for gy in 0..5u32 {
            for gx in 0..5u32 {
                let x = gx * 200;
                let y = gy * 200;
                scattered.push([x, y, x + 32, y + 32]);
            }
        }
        plan_rects(&scattered, size, &mut out);
        assert!(!out.is_empty());
        assert!(out.len() <= MAX_UPLOAD_RECTS);
    }

    #[test]
    fn strip_splitting_respects_maximum_request_length_vertically_and_horizontally() {
        // Classic 64 KiB X11 max request length (no BIG-REQUESTS).
        let max_bytes = max_image_bytes(65_536);
        assert_eq!(max_bytes, 65_536 - PUT_IMAGE_HEADER_BYTES);

        let mut strips = Vec::new();
        assert!(split_rect_strips([0, 0, 1920, 1080], max_bytes, &mut strips));
        assert!(strips.len() > 1);
        let mut covered_rows = 0u32;
        for strip in &strips {
            let bytes = usize::from(strip.width) * usize::from(strip.height) * 4;
            assert!(bytes + PUT_IMAGE_HEADER_BYTES <= 65_536);
            assert_eq!(strip.width, 1920);
            covered_rows += u32::from(strip.height);
        }
        assert_eq!(covered_rows, 1080);

        // Pathological narrow request limit where one row alone exceeds max_image_bytes:
        // splits horizontally into safe column chunks.
        assert!(split_rect_strips([10, 20, 110, 23], 128, &mut strips));
        assert!(!strips.is_empty());
        let mut total_pixels = 0u32;
        for strip in &strips {
            let bytes = usize::from(strip.width) * usize::from(strip.height) * 4;
            assert!(bytes <= 128);
            total_pixels += u32::from(strip.width) * u32::from(strip.height);
        }
        assert_eq!(total_pixels, 100 * 3);

        // Unusable tiny limit (< 1 pixel) and > i16::MAX coordinates fail cleanly.
        assert!(!split_rect_strips([0, 0, 10, 10], 3, &mut strips));
        assert!(!split_rect_strips([40_000, 0, 40_010, 10], 65_500, &mut strips));
    }

    #[test]
    fn pack_strip_borrows_full_width_and_tightly_packs_sub_width() {
        let size = (4, 3);
        // Each pixel encodes [x, y, 0xaa, 0xff].
        let mut frame = Vec::with_capacity(4 * 3 * 4);
        for y in 0..3u8 {
            for x in 0..4u8 {
                frame.extend_from_slice(&[x, y, 0xaa, 0xff]);
            }
        }
        let mut scratch = Vec::new();

        // Full-width strip borrows directly without touching scratch.
        let full = UploadStrip { rect: [0, 1, 4, 3], dst_x: 0, dst_y: 1, width: 4, height: 2 };
        let packed = pack_strip(&frame, size, full, &mut scratch).unwrap();
        assert_eq!(packed, &frame[16..48]);
        assert!(scratch.is_empty());

        // Sub-width strip packs tightly row by row into scratch.
        let sub = UploadStrip { rect: [1, 1, 3, 3], dst_x: 1, dst_y: 1, width: 2, height: 2 };
        let packed = pack_strip(&frame, size, sub, &mut scratch).unwrap();
        assert_eq!(
            packed,
            &[
                1, 1, 0xaa, 0xff, 2, 1, 0xaa, 0xff,
                1, 2, 0xaa, 0xff, 2, 2, 0xaa, 0xff,
            ]
        );

        // Out-of-bounds strip is rejected cleanly.
        let bad = UploadStrip { rect: [2, 0, 5, 1], dst_x: 2, dst_y: 0, width: 3, height: 1 };
        assert!(pack_strip(&frame, size, bad, &mut scratch).is_none());
    }
}
