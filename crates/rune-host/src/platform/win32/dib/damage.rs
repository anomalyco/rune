//! Bounded disjoint dirty-rectangle planner for single-`BitBlt` clipped GDI presentation.
//!
//! `Dib::present` must never issue multiple independent visible `BitBlt` calls because DWM can
//! compose between them and produce torn frames. Instead, when a frame's dirty rectangles are
//! sparse relative to their union bounding box, we coalesce overlapping and exact-edge-adjacent
//! rectangles into a bounded set of pairwise-disjoint rectangles (`<= MAX_CLIP_RECTS`), build one
//! GDI clip region (`HRGN`), and execute a single atomic clipped `BitBlt` over the union bounds.
//!
//! When the input is empty, reduces to one rectangle, exceeds `MAX_CLIP_RECTS` disjoint regions,
//! or exceeds the clipped-area threshold (60% on small bounding boxes, raised to 85% whenever
//! clipping skips at least 256 KiB / 65,536 clean pixels), presentation falls back cleanly to a
//! plain single bounding-box `BitBlt`.

/// Maximum number of pairwise-disjoint clip rectangles used for a single clipped GDI `BitBlt`.
///
/// Matches `CpuPainter`'s `MAX_RECTS` (8). Inputs that still exceed this cap after clamping and
/// coalescing fall back to a plain single bounding-box `BitBlt`.
#[doc(hidden)] pub const MAX_CLIP_RECTS: usize = 8;

/// Clipped presentation activates on small bounding boxes when the disjoint dirty area is strictly
/// less than `CLIP_AREA_NUM / CLIP_AREA_DEN` (60%) of the union bounding-box area.
#[doc(hidden)] pub const CLIP_AREA_NUM: u64 = 3;
/// Denominator for [`CLIP_AREA_NUM`].
#[doc(hidden)] pub const CLIP_AREA_DEN: u64 = 5;

/// Raised clipped-area cutoff (`LARGE_SKIP_CLIP_AREA_NUM / LARGE_SKIP_CLIP_AREA_DEN` = 85%) used
/// whenever clipping skips at least [`LARGE_SKIP_MIN_PIXELS`] (256 KiB of BGRA8 pixels), keeping
/// L-shaped or multi-region scroll/sidebar updates clipped instead of reverting to a full-window
/// `BitBlt`.
#[doc(hidden)] pub const LARGE_SKIP_CLIP_AREA_NUM: u64 = 17;
/// Denominator for [`LARGE_SKIP_CLIP_AREA_NUM`].
#[doc(hidden)] pub const LARGE_SKIP_CLIP_AREA_DEN: u64 = 20;

/// Minimum clean pixel area skipped by clipping (`65,536` px = `256 KiB` at 4 B/px) required to
/// raise the clipped-area cutoff from 60% to 85%.
#[doc(hidden)] pub const LARGE_SKIP_MIN_PIXELS: u64 = 65_536;

/// Half-open pixel rectangle `[x0, x1) x [y0, y1)` clamped to client/DIB bounds and guaranteed
/// non-empty (`x1 > x0 && y1 > y0`) and representable as Win32 `i32` coordinates.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)] pub struct PixelRect {
    #[doc(hidden)] pub x0: u32,
    #[doc(hidden)] pub y0: u32,
    #[doc(hidden)] pub x1: u32,
    #[doc(hidden)] pub y1: u32,
}

impl PixelRect {
    const ZERO: Self = Self { x0: 0, y0: 0, x1: 0, y1: 0 };

    /// Clamps a raw `[x0, y0, x1, y1]` rectangle to `(width, height)` (and `i32::MAX` for GDI),
    /// returning `None` when empty or out of bounds.
    #[inline]
    #[doc(hidden)] pub fn clamp(raw: [u32; 4], width: u32, height: u32) -> Option<Self> {
        let max_w = width.min(i32::MAX as u32);
        let max_h = height.min(i32::MAX as u32);
        let x0 = raw[0].min(max_w);
        let y0 = raw[1].min(max_h);
        let x1 = raw[2].min(max_w);
        let y1 = raw[3].min(max_h);
        (x1 > x0 && y1 > y0).then_some(Self { x0, y0, x1, y1 })
    }

    #[inline]
    #[doc(hidden)] pub const fn width(self) -> u32 {
        self.x1 - self.x0
    }

    #[inline]
    #[doc(hidden)] pub const fn height(self) -> u32 {
        self.y1 - self.y0
    }

    #[inline]
    #[doc(hidden)] pub const fn area(self) -> u64 {
        self.width() as u64 * self.height() as u64
    }

    #[inline]
    #[doc(hidden)] pub const fn union(self, other: Self) -> Self {
        Self {
            x0: if self.x0 < other.x0 { self.x0 } else { other.x0 },
            y0: if self.y0 < other.y0 { self.y0 } else { other.y0 },
            x1: if self.x1 > other.x1 { self.x1 } else { other.x1 },
            y1: if self.y1 > other.y1 { self.y1 } else { other.y1 },
        }
    }
}

/// Plan for a single atomic GDI `BitBlt` in `Dib::present`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)] pub enum BlitPlan {
    /// No non-empty damage inside the client bounds; skip `GetDC` and `BitBlt`.
    Empty,
    /// One unclipped `BitBlt` over `bounds`.
    Bounds(PixelRect),
    /// One clipped `BitBlt` over `bounds` constrained by the union of the `len` pairwise-disjoint
    /// rectangles in `rects[..len]` (`2 <= len <= MAX_CLIP_RECTS`), below the area threshold (60%
    /// on small bounds, or 85% when clipping skips at least 256 KiB / 65,536 clean pixels).
    Clipped {
        bounds: PixelRect,
        rects: [PixelRect; MAX_CLIP_RECTS],
        len: usize,
    },
}

impl BlitPlan {
    /// The disjoint rectangles covered by this plan (empty for `Empty`, single `bounds` for
    /// `Bounds`, sorted pairwise-disjoint rects for `Clipped`).
    #[inline]
    #[doc(hidden)] pub fn rects(&self) -> &[PixelRect] {
        match self {
            Self::Empty => &[],
            Self::Bounds(bounds) => std::slice::from_ref(bounds),
            Self::Clipped { rects, len, .. } => &rects[..*len],
        }
    }

    /// Union bounding box of the planned blit, or `None` when empty.
    #[cfg(any(test, feature = "test-hooks"))]
    #[inline]
    #[doc(hidden)] pub const fn bounds(&self) -> Option<PixelRect> {
        match self {
            Self::Empty => None,
            Self::Bounds(bounds) | Self::Clipped { bounds, .. } => Some(*bounds),
        }
    }

    /// Total pixel area blitted by this plan (exact because `Clipped` rects are pairwise disjoint).
    #[cfg(any(test, feature = "test-hooks"))]
    #[inline]
    #[doc(hidden)] pub fn covered_area(&self) -> u64 {
        self.rects().iter().map(|r| r.area()).sum()
    }
}

/// Plans a whole-surface unclipped `BitBlt` (`Blit::All`).
#[doc(hidden)] pub fn plan_all(size: (u32, u32)) -> BlitPlan {
    match PixelRect::clamp([0, 0, size.0, size.1], size.0, size.1) {
        Some(bounds) => BlitPlan::Bounds(bounds),
        None => BlitPlan::Empty,
    }
}

/// Whether two non-empty rectangles should coalesce into their bounding box:
/// - Any positive-area overlap must coalesce so the clip set stays strictly pairwise disjoint.
/// - Exact shared-edge adjacency coalesces with zero wasted pixels.
#[inline]
const fn should_coalesce(a: PixelRect, b: PixelRect) -> bool {
    let overlaps = a.x0 < b.x1 && b.x0 < a.x1 && a.y0 < b.y1 && b.y0 < a.y1;
    let touch_h = a.y0 == b.y0 && a.y1 == b.y1 && (a.x1 == b.x0 || b.x1 == a.x0);
    let touch_v = a.x0 == b.x0 && a.x1 == b.x1 && (a.y1 == b.y0 || b.y1 == a.y0);
    overlaps || touch_h || touch_v
}

/// Plans one atomic `BitBlt` over `rects` clamped to `size`.
///
/// Uses stack storage only (zero heap allocations). Returns `BlitPlan::Clipped` only when
/// `2..=MAX_CLIP_RECTS` pairwise-disjoint rectangles remain after clamping and coalescing and
/// their total area is strictly below the area cutoff (60%, or 85% when clipping skips at least
/// `LARGE_SKIP_MIN_PIXELS` clean pixels); otherwise returns `BlitPlan::Empty` or
/// `BlitPlan::Bounds`.
#[doc(hidden)] pub fn plan_damage(rects: &[[u32; 4]], size: (u32, u32)) -> BlitPlan {
    let (width, height) = size;
    if rects.is_empty() || width == 0 || height == 0 {
        return BlitPlan::Empty;
    }

    let mut bounds: Option<PixelRect> = None;
    let mut disjoint = [PixelRect::ZERO; MAX_CLIP_RECTS];
    let mut len = 0usize;
    let mut cap_exceeded = false;

    for &raw in rects {
        let Some(mut rect) = PixelRect::clamp(raw, width, height) else {
            continue;
        };
        bounds = Some(match bounds {
            Some(existing) => existing.union(rect),
            None => rect,
        });
        if cap_exceeded {
            continue;
        }
        loop {
            let mut merged = false;
            let mut i = 0;
            while i < len {
                if should_coalesce(rect, disjoint[i]) {
                    rect = rect.union(disjoint[i]);
                    len -= 1;
                    disjoint[i] = disjoint[len];
                    merged = true;
                } else {
                    i += 1;
                }
            }
            if !merged {
                break;
            }
        }
        if len < MAX_CLIP_RECTS {
            disjoint[len] = rect;
            len += 1;
        } else {
            cap_exceeded = true;
        }
    }

    let Some(bounds) = bounds else {
        return BlitPlan::Empty;
    };
    if cap_exceeded || len <= 1 {
        return BlitPlan::Bounds(bounds);
    }

    let disjoint_area: u64 = disjoint[..len].iter().map(|r| r.area()).sum();
    let bbox_area = bounds.area();
    let skipped_pixels = bbox_area.saturating_sub(disjoint_area);
    let (num, den) = if skipped_pixels >= LARGE_SKIP_MIN_PIXELS {
        (LARGE_SKIP_CLIP_AREA_NUM, LARGE_SKIP_CLIP_AREA_DEN)
    } else {
        (CLIP_AREA_NUM, CLIP_AREA_DEN)
    };
    if u128::from(disjoint_area) * u128::from(den) >= u128::from(bbox_area) * u128::from(num) {
        return BlitPlan::Bounds(bounds);
    }

    rune_core::sort::small_sort_unstable_by(&mut disjoint[..len], |a, b| {
        (a.y0, a.x0, a.y1, a.x1) < (b.y0, b.x0, b.y1, b.x1)
    });
    BlitPlan::Clipped { bounds, rects: disjoint, len }
}
