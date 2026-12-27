//! Surface-local logical region geometry for Wayland behind-window blur.
//!
//! Both `ext_background_effect_v1` and `org_kde_kwin_blur` accept a `wl_region` in
//! surface-local logical coordinates (`physical_size / window_scale`, unaffected by `Cx::zoom`).
//! - Whole-surface blur (`WindowBackdrop::Blur`): square surfaces emit `[0, 0, w, h]`; Wayland
//!   client-side decorated windows with rounded corners
//!   (`WindowExtWayland::content_corner_radius > 0`) decompose both top and bottom corner bands
//!   into symmetric 1-point horizontal span rectangles strictly inside all four corner arcs.
//! - Per-element shaped blur (`El::system_material` while `WindowBackdrop::None` is active):
//!   quantizes each element conservatively inward into surface-local logical coordinates,
//!   decomposes all four rounded corners into symmetric 1-point horizontal span rects strictly
//!   inside the quarter-circle arcs, intersects every span with the element's ancestor clip and
//!   surface bounds, and bounds total emitted rectangles per surface to `MAX_BLUR_REGION_RECTS`.

use rune_el::runtime_pods::system_material::{WAYLAND_BLUR_MIN_OPACITY, WaylandMaterialBlur};

/// Upper bound on rectangles emitted into a single `wl_region` per surface so per-frame wire
/// traffic stays compact even with many large-radius cards animating at 120 Hz.
#[doc(hidden)] pub const MAX_BLUR_REGION_RECTS: usize = 512;

/// Float-noise tolerance for conservative inward quantization of logical coordinates.
const INWARD_EPS: f64 = 1e-4;

/// One `wl_region.add(x, y, width, height)` rectangle in surface-local logical coordinates.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)] pub struct RegionRect {
    pub x: i32,
    pub y: i32,
    pub width: i32,
    pub height: i32,
}

/// Cached logical geometry key for a whole-surface blur region (`WindowBackdrop::Blur`).
///
/// Steady frames and monitor scale changes that preserve `logical_size` and
/// `corner_radius` produce an equal `RegionSpec` and emit zero Wayland requests.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)] pub struct RegionSpec {
    pub logical_size: (i32, i32),
    pub corner_radius: i32,
}

impl RegionSpec {
    /// Builds a normalized `RegionSpec` from physical drawable dimensions, the window/output
    /// backing scale factor (independent of `Cx::zoom`), and any CSD 4-corner radius in
    /// logical window points.
    #[doc(hidden)] pub fn from_surface(
        physical_size: (u32, u32),
        window_scale: f32,
        corner_radius_points: f32,
    ) -> Self {
        let logical_size = logical_surface_size(physical_size, window_scale);
        let corner_radius = normalize_corner_radius(corner_radius_points, logical_size);
        Self { logical_size, corner_radius }
    }

    /// True when either logical dimension is zero or negative (degenerate/unconfigured surface).
    #[inline]
    #[doc(hidden)] pub const fn is_empty(self) -> bool {
        self.logical_size.0 <= 0 || self.logical_size.1 <= 0
    }

    /// True when no corner rounding is active and a full-surface square region applies.
    #[inline]
    #[doc(hidden)] pub const fn is_square(self) -> bool {
        self.corner_radius <= 0
    }
}

/// Quantized circular hole (`El::cutout_circle` / `El::cutout_circles`) in surface-local logical
/// coordinates, padded outward so the integer disc always covers the true physical-pixel hole.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)] pub struct CutoutCircle {
    pub cx: i32,
    pub cy: i32,
    pub r: i32,
}

/// Quantized surface-local logical geometry for one `El::system_material` blur element.
#[derive(Clone, Debug, PartialEq, Eq)]
#[doc(hidden)] pub struct ElementRegion {
    pub x: i32,
    pub y: i32,
    pub width: i32,
    pub height: i32,
    pub radius: i32,
    /// Effective clip rectangle `[x0, y0, x1, y1]` in surface-local logical coordinates,
    /// intersected with the surface bounds and clamped to this element's own bounding box.
    pub clip: [i32; 4],
    /// Circular holes subtracted conservatively from this element's blur region.
    pub cutouts: Vec<CutoutCircle>,
}

impl ElementRegion {
    /// Converts an element's physical rect, corner radius, and ancestor clip into a
    /// conservatively inward quantized logical `ElementRegion`, or `None` when empty or
    /// clipped completely outside `surface_logical`.
    #[doc(hidden)] pub fn from_physical(
        rect_px: [f32; 4],
        radius_px: f32,
        clip_px: [f32; 4],
        window_scale: f32,
        surface_logical: (i32, i32),
    ) -> Option<Self> {
        let (sw, sh) = surface_logical;
        if sw <= 0
            || sh <= 0
            || !window_scale.is_finite()
            || window_scale <= 0.0
            || !rect_px.iter().all(|v| v.is_finite())
            || rect_px[2] <= 0.0
            || rect_px[3] <= 0.0
        {
            return None;
        }
        let scale = f64::from(window_scale);
        let lx0 = f64::from(rect_px[0]) / scale;
        let ly0 = f64::from(rect_px[1]) / scale;
        let lx1 = f64::from(rect_px[0] + rect_px[2]) / scale;
        let ly1 = f64::from(rect_px[1] + rect_px[3]) / scale;

        let x0 = (lx0 - INWARD_EPS).ceil().clamp(f64::from(i32::MIN), f64::from(i32::MAX)) as i32;
        let y0 = (ly0 - INWARD_EPS).ceil().clamp(f64::from(i32::MIN), f64::from(i32::MAX)) as i32;
        let x1 = (lx1 + INWARD_EPS).floor().clamp(f64::from(i32::MIN), f64::from(i32::MAX)) as i32;
        let y1 = (ly1 + INWARD_EPS).floor().clamp(f64::from(i32::MIN), f64::from(i32::MAX)) as i32;
        let width = x1.saturating_sub(x0);
        let height = y1.saturating_sub(y0);
        if width <= 0 || height <= 0 {
            return None;
        }

        let max_r = (width / 2).min(height / 2);
        let radius = if radius_px.is_finite() && radius_px > 0.0 {
            ((f64::from(radius_px) / scale - INWARD_EPS).ceil().max(0.0) as i32).min(max_r)
        } else {
            0
        };

        let (cx0_f, cy0_f, cx1_f, cy1_f) = if clip_px.iter().all(|v| v.is_finite()) {
            if clip_px[2] <= clip_px[0] || clip_px[3] <= clip_px[1] {
                return None;
            }
            (
                (f64::from(clip_px[0]) / scale - INWARD_EPS).ceil(),
                (f64::from(clip_px[1]) / scale - INWARD_EPS).ceil(),
                (f64::from(clip_px[2]) / scale + INWARD_EPS).floor(),
                (f64::from(clip_px[3]) / scale + INWARD_EPS).floor(),
            )
        } else {
            (0.0, 0.0, f64::from(sw), f64::from(sh))
        };
        let clip_x0 = (cx0_f.clamp(0.0, f64::from(sw)) as i32).max(x0);
        let clip_y0 = (cy0_f.clamp(0.0, f64::from(sh)) as i32).max(y0);
        let clip_x1 = (cx1_f.clamp(0.0, f64::from(sw)) as i32).min(x1);
        let clip_y1 = (cy1_f.clamp(0.0, f64::from(sh)) as i32).min(y1);
        if clip_x1 <= clip_x0 || clip_y1 <= clip_y0 {
            return None;
        }

        Some(Self {
            x: x0,
            y: y0,
            width,
            height,
            radius,
            clip: [clip_x0, clip_y0, clip_x1, clip_y1],
            cutouts: Vec::new(),
        })
    }

    /// Attaches physical-pixel circular cutouts (`[cx, cy, outer_radius]`), quantized
    /// conservatively outward into surface-local logical coordinates and discarding holes that
    /// cannot intersect `self.clip`.
    #[doc(hidden)] pub fn with_physical_cutouts(
        mut self,
        cutouts_px: &[[f32; 3]],
        window_scale: f32,
    ) -> Self {
        if cutouts_px.is_empty() || !window_scale.is_finite() || window_scale <= 0.0 {
            return self;
        }
        let scale = f64::from(window_scale);
        let [kx0, ky0, kx1, ky1] = self.clip;
        for &[cx_px, cy_px, r_px] in cutouts_px {
            if !cx_px.is_finite() || !cy_px.is_finite() || !r_px.is_finite() || r_px <= 0.0 {
                continue;
            }
            let cx_f = f64::from(cx_px) / scale;
            let cy_f = f64::from(cy_px) / scale;
            let r_f = f64::from(r_px) / scale;
            let cx = cx_f.round().clamp(f64::from(i32::MIN), f64::from(i32::MAX)) as i32;
            let cy = cy_f.round().clamp(f64::from(i32::MIN), f64::from(i32::MAX)) as i32;
            // Expand by the center-rounding error so the integer disc strictly covers the true
            // cutout (zero expansion for integer-point centers).
            let err = (cx_f - f64::from(cx)).hypot(cy_f - f64::from(cy));
            let r = (r_f + err - INWARD_EPS)
                .ceil()
                .clamp(0.0, f64::from(i32::MAX)) as i32;
            if r <= 0 {
                continue;
            }
            if cx.saturating_add(r) <= kx0
                || cx.saturating_sub(r) >= kx1
                || cy.saturating_add(r) <= ky0
                || cy.saturating_sub(r) >= ky1
            {
                continue;
            }
            self.cutouts.push(CutoutCircle { cx, cy, r });
        }
        self
    }

    /// True when at least one clipped horizontal span inside this element's rounded corner arcs
    /// (and outside any circular cutouts) has positive area. False when `clip` touches only the
    /// exterior corner cutouts or cutouts cover the entire visible element.
    #[doc(hidden)] pub fn emits_any_rect(&self) -> bool {
        let [cx0, cy0, cx1, cy1] = self.clip;
        if self.width <= 0 || self.height <= 0 || cx1 <= cx0 || cy1 <= cy0 {
            return false;
        }
        if !self.cutouts.is_empty() {
            let mut probe = Vec::new();
            emit_element_rects(self, 1, &mut probe);
            return !probe.is_empty();
        }
        let r = self.radius.clamp(0, (self.width / 2).min(self.height / 2));
        if r == 0 {
            return true;
        }
        if self.height > r * 2 && cy0 < self.y + self.height - r && cy1 > self.y + r {
            return true;
        }
        let radius_f = f64::from(r);
        let radius_sq = radius_f * radius_f;
        let span_hits = |dy: f64| {
            let dx = (radius_sq - dy * dy).max(0.0).sqrt();
            let inset = ((radius_f - dx).ceil() as i32).clamp(0, self.width / 2);
            let span_w = self.width - inset * 2;
            span_w > 0 && (self.x + inset).max(cx0) < (self.x + inset + span_w).min(cx1)
        };
        let top_y0 = cy0.max(self.y);
        let top_y1 = cy1.min(self.y + r);
        if top_y1 > top_y0 {
            let widest_row = top_y1 - 1 - self.y;
            if span_hits(f64::from(r - widest_row)) {
                return true;
            }
        }
        let bottom_y = self.y + self.height - r;
        let bot_y0 = cy0.max(bottom_y);
        let bot_y1 = cy1.min(self.y + self.height);
        if bot_y1 > bot_y0 {
            let widest_row = bot_y0 - bottom_y;
            if span_hits(f64::from(widest_row + 1)) {
                return true;
            }
        }
        false
    }
}

/// Unified Wayland blur region specification cached per surface.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
#[doc(hidden)] pub enum BlurRegion {
    /// No blur region active and no `El::system_material` elements on the surface.
    #[default]
    Empty,
    /// Whole-surface blur (`WindowBackdrop::Blur`, taking precedence over `El::system_material`).
    WholeSurface(RegionSpec),
    /// Per-element shaped blur regions (`El::system_material` while `WindowBackdrop::None`).
    /// An empty `Vec` represents a surface that still has material elements, none currently
    /// eligible to blur (for example faded below `WAYLAND_BLUR_MIN_OPACITY`, fully transparent,
    /// opaque fill, or clipped outside the surface): `ext_background_effect_v1` keeps its effect
    /// object alive with an explicit empty `wl_region` so compositor blur rules never blur the
    /// whole surface.
    Elements(Vec<ElementRegion>),
}

impl BlurRegion {
    /// True when `org_kde_kwin_blur::set_region(None)` (whole square surface) applies.
    #[inline]
    #[doc(hidden)] pub fn is_kde_full_surface(&self) -> bool {
        matches!(self, Self::WholeSurface(spec) if !spec.is_empty() && spec.is_square())
    }
}

/// Builds a `BlurRegion` from the frame's eligible `El::system_material` blurs.
///
/// Returns `BlurRegion::Empty` only when `!has_materials && materials.is_empty()`. While the
/// surface has material elements (`has_materials == true`), returns `BlurRegion::Elements(elems)`
/// (with `elems` empty when no element is currently eligible or visible inside `surface_logical`)
/// so `ext_background_effect_v1` stays attached with an explicit empty `wl_region`.
#[doc(hidden)] pub fn build_elements_region(
    materials: &[WaylandMaterialBlur],
    has_materials: bool,
    window_scale: f32,
    surface_logical: (i32, i32),
) -> BlurRegion {
    if !has_materials && materials.is_empty() {
        return BlurRegion::Empty;
    }
    if materials.is_empty() || surface_logical.0 <= 0 || surface_logical.1 <= 0 {
        return BlurRegion::Elements(Vec::new());
    }
    let mut elems = Vec::with_capacity(materials.len());
    for m in materials {
        if m.opacity < WAYLAND_BLUR_MIN_OPACITY {
            continue;
        }
        if let Some(elem) = ElementRegion::from_physical(
            m.rect,
            m.radius,
            m.clip,
            window_scale,
            surface_logical,
        )
        .map(|e| e.with_physical_cutouts(&m.cutouts, window_scale))
            && elem.emits_any_rect()
        {
            elems.push(elem);
        }
    }
    BlurRegion::Elements(elems)
}

/// Converts physical pixel size and display backing scale into surface-local logical coordinates.
///
/// Independent of `Cx::zoom`: UI zoom scales Rune's layout inside the window without changing
/// the Wayland surface's logical extent. Returns `(0, 0)` for zero or non-finite inputs.
#[doc(hidden)] pub fn logical_surface_size(physical_size: (u32, u32), window_scale: f32) -> (i32, i32) {
    if physical_size.0 == 0
        || physical_size.1 == 0
        || !window_scale.is_finite()
        || window_scale <= 0.0
    {
        return (0, 0);
    }
    let scale = f64::from(window_scale);
    let w = (f64::from(physical_size.0) / scale).round().clamp(1.0, i32::MAX as f64) as i32;
    let h = (f64::from(physical_size.1) / scale).round().clamp(1.0, i32::MAX as f64) as i32;
    (w, h)
}

/// Normalizes a Wayland CSD 4-corner radius (in logical points) against `logical_size`.
///
/// Rounds fractional radii up so horizontal spans stay conservatively inside the frame border,
/// and clamps to `min(w / 2, h / 2)`.
#[doc(hidden)] pub fn normalize_corner_radius(
    radius_points: f32,
    logical_size: (i32, i32),
) -> i32 {
    if !radius_points.is_finite()
        || radius_points <= 0.0
        || logical_size.0 <= 0
        || logical_size.1 <= 0
    {
        return 0;
    }
    let max_radius = (logical_size.0 / 2).min(logical_size.1 / 2);
    if max_radius <= 0 {
        return 0;
    }
    let rounded = radius_points.ceil().clamp(0.0, max_radius as f32) as i32;
    rounded.min(max_radius)
}

/// Builds the list of surface-local logical rectangles covering a whole-surface `RegionSpec`.
#[doc(hidden)] pub fn build_blur_rects(spec: RegionSpec) -> Vec<RegionRect> {
    let (w, h) = spec.logical_size;
    if w <= 0 || h <= 0 {
        return Vec::new();
    }
    let r = spec.corner_radius.clamp(0, (w / 2).min(h / 2));
    if r == 0 {
        return vec![RegionRect { x: 0, y: 0, width: w, height: h }];
    }

    let mut rects = Vec::with_capacity(r as usize * 2 + 1);
    let radius_f = f64::from(r);
    let radius_sq = radius_f * radius_f;

    // Top rounded band: measure at the top edge of each 1-pt row (`dy = r - row`) so the
    // strip stays strictly inside the top-left and top-right quarter-circles.
    for row in 0..r {
        let dy = f64::from(r - row);
        let dx = (radius_sq - dy * dy).max(0.0).sqrt();
        let inset = ((radius_f - dx).ceil() as i32).clamp(0, w / 2);
        let span_w = w - inset * 2;
        if span_w > 0 {
            rects.push(RegionRect { x: inset, y: row, width: span_w, height: 1 });
        }
    }

    // Full-width interior band between top and bottom corner arcs.
    if h > r * 2 {
        rects.push(RegionRect { x: 0, y: r, width: w, height: h - r * 2 });
    }

    // Bottom rounded band: measure at the bottom edge of each 1-pt row (`dy = row + 1`).
    let y_start = h - r;
    for row in 0..r {
        let dy = f64::from(row + 1);
        let dx = (radius_sq - dy * dy).max(0.0).sqrt();
        let inset = ((radius_f - dx).ceil() as i32).clamp(0, w / 2);
        let span_w = w - inset * 2;
        if span_w > 0 {
            rects.push(RegionRect { x: inset, y: y_start + row, width: span_w, height: 1 });
        }
    }

    rects
}

fn push_clipped(out: &mut Vec<RegionRect>, x: i32, y: i32, w: i32, h: i32, clip: [i32; 4]) {
    if out.len() >= MAX_BLUR_REGION_RECTS || w <= 0 || h <= 0 {
        return;
    }
    let ix0 = x.max(clip[0]);
    let iy0 = y.max(clip[1]);
    let ix1 = x.saturating_add(w).min(clip[2]);
    let iy1 = y.saturating_add(h).min(clip[3]);
    if ix1 > ix0 && iy1 > iy0 {
        out.push(RegionRect { x: ix0, y: iy0, width: ix1 - ix0, height: iy1 - iy0 });
    }
}

/// Emits `[x, x + w) × [y, y + h)` clipped to `clip`, subtracting every circle in `cutouts`
/// conservatively so no emitted rectangle touches the interior of any cutout disc.
#[allow(clippy::too_many_arguments)]
fn push_clipped_minus_cutouts(
    out: &mut Vec<RegionRect>,
    x: i32,
    y: i32,
    w: i32,
    h: i32,
    clip: [i32; 4],
    cutouts: &[CutoutCircle],
    step: i32,
) {
    if cutouts.is_empty() {
        push_clipped(out, x, y, w, h, clip);
        return;
    }
    if out.len() >= MAX_BLUR_REGION_RECTS || w <= 0 || h <= 0 {
        return;
    }
    let ix0 = x.max(clip[0]);
    let iy0 = y.max(clip[1]);
    let ix1 = x.saturating_add(w).min(clip[2]);
    let iy1 = y.saturating_add(h).min(clip[3]);
    if ix1 <= ix0 || iy1 <= iy0 {
        return;
    }
    let step = step.max(1);
    let mut spans: Vec<(i32, i32)> = Vec::new();
    let mut next_spans: Vec<(i32, i32)> = Vec::new();
    let mut ry = iy0;
    while ry < iy1 && out.len() < MAX_BLUR_REGION_RECTS {
        // Fast-forward over vertical bands that do not intersect any cutout's y-range.
        let mut next_hit = iy1;
        let mut hits_here = false;
        for c in cutouts {
            let cy0 = c.cy.saturating_sub(c.r);
            let cy1 = c.cy.saturating_add(c.r);
            if cy1 <= ry || c.cx.saturating_add(c.r) <= ix0 || c.cx.saturating_sub(c.r) >= ix1 {
                continue;
            }
            if cy0 <= ry {
                hits_here = true;
                break;
            }
            next_hit = next_hit.min(cy0);
        }
        if !hits_here {
            out.push(RegionRect { x: ix0, y: ry, width: ix1 - ix0, height: next_hit - ry });
            ry = next_hit;
            continue;
        }
        let sh = (iy1 - ry).min(step);
        let ry1 = ry + sh;
        spans.clear();
        spans.push((ix0, ix1));
        for c in cutouts {
            // Closest vertical distance from `c.cy` to the closed strip `[ry, ry1]` yields the
            // widest horizontal chord, keeping every emitted pixel strictly outside the disc.
            let dy = if c.cy < ry {
                i64::from(ry) - i64::from(c.cy)
            } else if c.cy > ry1 {
                i64::from(c.cy) - i64::from(ry1)
            } else {
                0
            };
            let r64 = i64::from(c.r);
            if dy >= r64 {
                continue;
            }
            let r_f = r64 as f64;
            let dy_f = dy as f64;
            let dx = (r_f * r_f - dy_f * dy_f).max(0.0).sqrt().ceil() as i64;
            let hx0 = (i64::from(c.cx) - dx).clamp(i64::from(i32::MIN), i64::from(i32::MAX)) as i32;
            let hx1 = (i64::from(c.cx) + dx).clamp(i64::from(i32::MIN), i64::from(i32::MAX)) as i32;
            if hx1 <= hx0 {
                continue;
            }
            next_spans.clear();
            for &(a, b) in &spans {
                if hx1 <= a || hx0 >= b {
                    next_spans.push((a, b));
                } else {
                    if a < hx0 {
                        next_spans.push((a, hx0));
                    }
                    if hx1 < b {
                        next_spans.push((hx1, b));
                    }
                }
            }
            std::mem::swap(&mut spans, &mut next_spans);
            if spans.is_empty() {
                break;
            }
        }
        for &(a, b) in &spans {
            if out.len() >= MAX_BLUR_REGION_RECTS {
                break;
            }
            if b > a {
                out.push(RegionRect { x: a, y: ry, width: b - a, height: sh });
            }
        }
        ry = ry1;
    }
}

fn emit_element_rects(elem: &ElementRegion, step: i32, out: &mut Vec<RegionRect>) {
    let step = step.max(1);
    let (x0, y0, w, h) = (elem.x, elem.y, elem.width, elem.height);
    if w <= 0 || h <= 0 {
        return;
    }
    let r = elem.radius.clamp(0, (w / 2).min(h / 2));
    if r == 0 {
        push_clipped_minus_cutouts(out, x0, y0, w, h, elem.clip, &elem.cutouts, step);
        return;
    }

    let radius_f = f64::from(r);
    let radius_sq = radius_f * radius_f;

    // Top rounded band: measure at the top edge of each horizontal strip (`dy = r - row`) so
    // the entire strip stays strictly inside the top-left and top-right quarter-circles.
    let mut row = 0;
    while row < r {
        let strip_h = (r - row).min(step);
        let dy = f64::from(r - row);
        let dx = (radius_sq - dy * dy).max(0.0).sqrt();
        let inset = ((radius_f - dx).ceil() as i32).clamp(0, w / 2);
        let span_w = w - inset * 2;
        if span_w > 0 {
            push_clipped_minus_cutouts(
                out, x0 + inset, y0 + row, span_w, strip_h, elem.clip, &elem.cutouts, step,
            );
        }
        row += strip_h;
    }

    // Full-width middle band between top and bottom corner arcs.
    if h > r * 2 {
        push_clipped_minus_cutouts(out, x0, y0 + r, w, h - r * 2, elem.clip, &elem.cutouts, step);
    }

    // Bottom rounded band: measure at the bottom edge of each strip (`dy = row + strip_h`).
    let bottom_y = y0 + h - r;
    let mut row = 0;
    while row < r {
        let strip_h = (r - row).min(step);
        let dy = f64::from(row + strip_h);
        let dx = (radius_sq - dy * dy).max(0.0).sqrt();
        let inset = ((radius_f - dx).ceil() as i32).clamp(0, w / 2);
        let span_w = w - inset * 2;
        if span_w > 0 {
            push_clipped_minus_cutouts(
                out, x0 + inset, bottom_y + row, span_w, strip_h, elem.clip, &elem.cutouts, step,
            );
        }
        row += strip_h;
    }
}

fn element_curved_rows(elem: &ElementRegion) -> usize {
    let r = elem.radius.clamp(0, (elem.width / 2).min(elem.height / 2));
    let mut rows = 2 * r as usize;
    let [_, cy0, _, cy1] = elem.clip;
    for c in &elem.cutouts {
        let lo = c.cy.saturating_sub(c.r).max(cy0);
        let hi = c.cy.saturating_add(c.r).min(cy1);
        if hi > lo {
            rows = rows.saturating_add((hi - lo) as usize * 2);
        }
    }
    rows
}

/// Builds the `wl_region` rectangle union for `region`, capped at `MAX_BLUR_REGION_RECTS`.
#[doc(hidden)] pub fn build_blur_region_rects(region: &BlurRegion) -> Vec<RegionRect> {
    match region {
        BlurRegion::Empty => Vec::new(),
        BlurRegion::WholeSurface(spec) => {
            let mut rects = build_blur_rects(*spec);
            rects.truncate(MAX_BLUR_REGION_RECTS);
            rects
        }
        BlurRegion::Elements(elems) => {
            if elems.is_empty() {
                return Vec::new();
            }
            let mut worst_total = 0usize;
            let mut curved_count = 0usize;
            for elem in elems {
                let curved = element_curved_rows(elem);
                if curved > 0 {
                    worst_total = worst_total.saturating_add(curved.saturating_add(1));
                    curved_count += 1;
                } else {
                    worst_total = worst_total.saturating_add(1);
                }
            }
            let over_budget = worst_total > MAX_BLUR_REGION_RECTS;
            let per_elem_budget = if over_budget && curved_count > 0 {
                (MAX_BLUR_REGION_RECTS.saturating_sub(elems.len()) / curved_count).max(2)
            } else {
                usize::MAX
            };
            let mut out = Vec::with_capacity(worst_total.min(MAX_BLUR_REGION_RECTS));
            for elem in elems {
                if out.len() >= MAX_BLUR_REGION_RECTS {
                    break;
                }
                let curved = element_curved_rows(elem);
                let step = if over_budget && curved > 0 {
                    let max_step = if elem.cutouts.is_empty() {
                        elem.radius.clamp(1, (elem.width / 2).min(elem.height / 2).max(1)) as usize
                    } else {
                        elem.height.max(1) as usize
                    };
                    curved.div_ceil(per_elem_budget).clamp(1, max_step) as i32
                } else {
                    1
                };
                emit_element_rects(elem, step, &mut out);
            }
            out
        }
    }
}
