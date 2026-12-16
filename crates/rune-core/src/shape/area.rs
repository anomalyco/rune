//! [`Area`]: a [`Path`]'s subpaths filled together under a [`FillRule`], triangulated once when it
//! is made, and hit-tested under the same rule.

use std::sync::Arc;

use super::planar::{is_filled, winding_number};
#[cfg(any(feature = "json", test))]
use super::{rounded_rect_points, triangulate};
use super::{FillRule, Path, triangulate_compound};

/// Every subpath of a [`Path`] filled as one region under a [`FillRule`]: an outline with holes,
/// a group of islands, contours that cross. It is triangulated once, by [`Area::new`]; clones
/// share the triangles, so an area kept in state redraws (pans, zooms, repaints) without
/// triangulating again. [`Shape::fill_area`](super::Shape::fill_area) draws it, and
/// [`Area::contains`] hit-tests it under the same rule, so a point in a hole misses.
///
/// ```
/// use rune_core::Color;
/// use rune_core::shape::{Area, FillRule, Path, Shape};
///
/// let land = Path::new()
///     .polygon([[0.0, 0.0], [100.0, 0.0], [100.0, 100.0], [0.0, 100.0]])
///     .polygon([[40.0, 40.0], [60.0, 40.0], [60.0, 60.0], [40.0, 60.0]]); // a lake
/// let area = Area::new(&land, FillRule::EvenOdd);
/// assert!(area.contains([10.0, 10.0]));
/// assert!(!area.contains([50.0, 50.0]));
/// let map = Shape::new().fill_area(&area, Color::WHITE);
/// assert!(!map.is_empty());
/// ```
#[derive(Clone, Debug)]
pub struct Area(Arc<Inner>);

/// Three vertex indices and the mask of which edges (bits 0, 1, 2) are antialiased.
type Triangle = ([usize; 3], u32);

#[derive(Debug)]
struct Inner {
    contours: Vec<Vec<[f32; 2]>>,
    rule: FillRule,
    /// `[min_x, min_y, max_x, max_y]` of the contours, if any.
    bounds: Option<[f32; 4]>,
    verts: Vec<[f32; 2]>,
    tris: Arc<[Triangle]>,
    /// Original local `[x, y, w, h]` and sanitized `[tl, tr, br, bl]` radii for rounded-rect
    /// areas, cleared on transformed copies so axis-aligned positive draws keep the SDF fast path.
    rect: Option<([f32; 4], [f32; 4])>,
}

fn contour_bounds(contours: &[Vec<[f32; 2]>]) -> Option<[f32; 4]> {
    contours
        .iter()
        .flatten()
        .filter(|p| p[0].is_finite() && p[1].is_finite())
        .fold(None, |b: Option<[f32; 4]>, p| {
            let [x0, y0, x1, y1] = b.unwrap_or([p[0], p[1], p[0], p[1]]);
            Some([x0.min(p[0]), y0.min(p[1]), x1.max(p[0]), y1.max(p[1])])
        })
}

impl Area {
    fn empty(rule: FillRule) -> Area {
        Area(Arc::new(Inner {
            contours: Vec::new(),
            rule,
            bounds: None,
            verts: Vec::new(),
            tris: Arc::from([]),
            rect: None,
        }))
    }

    /// Triangulates the closed and open subpaths of `path` (open ones close back to their start)
    /// together under `rule`. Subpaths of fewer than three points add nothing.
    pub fn new(path: &Path, rule: FillRule) -> Area {
        let contours: Vec<Vec<[f32; 2]>> = path
            .subpaths
            .iter()
            .filter(|sub| sub.points.len() >= 3)
            .map(|sub| sub.points.clone())
            .collect();
        let (verts, tris) = if contours.is_empty() { (Vec::new(), Vec::new()) } else { triangulate_compound(&contours, rule) };
        let bounds = contour_bounds(&contours);
        Area(Arc::new(Inner { contours, rule, bounds, verts, tris: Arc::from(tris), rect: None }))
    }

    /// Builds a pre-triangulated rounded rectangle directly from `rect = [x, y, w, h]` and
    /// `radii = [tl, tr, br, bl]`, skipping compound intersection checks and preserving the exact
    /// rectangle for axis-aligned positive SDF fast paths.
    #[cfg(any(feature = "json", test))]
    pub(crate) fn from_rounded_rect(rect: [f32; 4], radii: [f32; 4], rule: FillRule) -> Area {
        let [x, y, w, h] = rect;
        if !(w > 0.0
            && h > 0.0
            && rect.iter().all(|v| v.is_finite())
            && (x + w).is_finite()
            && (y + h).is_finite())
        {
            return Self::empty(rule);
        }
        let clean_radii = radii.map(|r| if r.is_finite() { r.max(0.0) } else { 0.0 });
        let pts = rounded_rect_points(rect, clean_radii);
        Self::from_rounded_rect_points(rect, clean_radii, pts, rule)
    }

    /// Builds a pre-triangulated rounded rectangle from pre-flattened `pts` (produced by
    /// `rounded_rect_points(rect, radii)`), skipping duplicate flattening and compound
    /// intersection checks while preserving the exact rectangle for axis-aligned positive SDF fast
    /// paths.
    #[cfg(any(feature = "json", test))]
    pub(crate) fn from_rounded_rect_points(
        rect: [f32; 4],
        radii: [f32; 4],
        pts: Vec<[f32; 2]>,
        rule: FillRule,
    ) -> Area {
        let [x, y, w, h] = rect;
        if !(w > 0.0
            && h > 0.0
            && rect.iter().all(|v| v.is_finite())
            && (x + w).is_finite()
            && (y + h).is_finite())
            || pts.len() < 3
        {
            return Self::empty(rule);
        }
        let clean_radii = radii.map(|r| if r.is_finite() { r.max(0.0) } else { 0.0 });
        let tris = triangulate(&pts);
        if tris.is_empty() {
            return Self::empty(rule);
        }
        let bounds = contour_bounds(std::slice::from_ref(&pts));
        Area(Arc::new(Inner {
            contours: vec![pts.clone()],
            rule,
            bounds,
            verts: pts,
            tris: Arc::from(tris),
            rect: Some((rect, clean_radii)),
        }))
    }

    pub(crate) fn rounded_rect(&self) -> Option<([f32; 4], [f32; 4])> {
        self.0.rect
    }

    #[cfg(any(feature = "json", test))]
    pub(crate) fn vertex_count(&self) -> usize {
        self.0
            .contours
            .iter()
            .map(Vec::len)
            .fold(0usize, usize::saturating_add)
            .max(self.0.verts.len())
    }

    #[cfg(any(feature = "json", test))]
    pub(crate) fn ptr_id(&self) -> usize {
        Arc::as_ptr(&self.0).addr()
    }

    /// The rule it was filled under.
    pub fn rule(&self) -> FillRule {
        self.0.rule
    }

    /// Whether it fills nothing (no subpath of three or more points, or all of zero area).
    pub fn is_empty(&self) -> bool {
        self.0.tris.is_empty()
    }

    pub(crate) fn retained_bytes(&self) -> usize {
        let inner = &*self.0;
        let contours_inner: usize = inner
            .contours
            .iter()
            .map(|c| c.capacity().saturating_mul(std::mem::size_of::<[f32; 2]>()))
            .sum();
        std::mem::size_of::<Inner>()
            .saturating_add(inner.contours.capacity().saturating_mul(std::mem::size_of::<Vec<[f32; 2]>>()))
            .saturating_add(contours_inner)
            .saturating_add(inner.verts.capacity().saturating_mul(std::mem::size_of::<[f32; 2]>()))
            .saturating_add(inner.tris.len().saturating_mul(std::mem::size_of::<Triangle>()))
    }

    /// `[min_x, min_y, max_x, max_y]` of its contours, or `None` when it has none.
    pub fn bounds(&self) -> Option<[f32; 4]> {
        self.0.bounds
    }

    /// Whether `p` is inside under the area's rule: its winding number across all contours is
    /// non-zero ([`FillRule::NonZero`]) or odd ([`FillRule::EvenOdd`]), so a point in a hole
    /// misses. Points on an edge may land on either side.
    pub fn contains(&self, p: [f32; 2]) -> bool {
        let Some([x0, y0, x1, y1]) = self.0.bounds else { return false };
        if !(p[0] >= x0 && p[0] <= x1 && p[1] >= y0 && p[1] <= y1) {
            return false;
        }
        let q = [p[0] as f64, p[1] as f64];
        let wn: i32 = self
            .0
            .contours
            .iter()
            .map(|c| {
                let poly: Vec<[f64; 2]> = c.iter().filter(|p| p[0].is_finite() && p[1].is_finite()).map(|p| [p[0] as f64, p[1] as f64]).collect();
                winding_number(&poly, q)
            })
            .sum();
        is_filled(wn, self.0.rule)
    }

    /// The contours it was made from, each closed back to its start.
    #[doc(hidden)]
    pub fn contours(&self) -> &[Vec<[f32; 2]>] {
        &self.0.contours
    }

    /// The triangulation: vertices, and triangles of three vertex indices with a mask of which
    /// edges (bits 0, 1, 2) lie on the boundary and are antialiased.
    #[doc(hidden)]
    pub fn triangles(&self) -> (&[[f32; 2]], &[Triangle]) {
        (&self.0.verts, &self.0.tris)
    }

    /// Returns a copy rotated clockwise by `radians` about `pivot` in shape coordinates,
    /// reusing the existing triangulation without re-triangulating.
    pub fn rotated(&self, radians: f32, pivot: [f32; 2]) -> Area {
        if self.is_empty()
            || !radians.is_finite()
            || radians.abs() <= 1e-6
            || !pivot[0].is_finite()
            || !pivot[1].is_finite()
        {
            return self.clone();
        }
        let (sin, cos) = radians.sin_cos();
        let rot = |p: [f32; 2]| super::gradient::rotate_point(p, pivot, sin, cos);
        let contours: Vec<Vec<[f32; 2]>> = self.0.contours.iter().map(|c| c.iter().copied().map(rot).collect()).collect();
        let verts: Vec<[f32; 2]> = self.0.verts.iter().copied().map(rot).collect();
        let bounds = contour_bounds(&contours);
        Area(Arc::new(Inner {
            contours,
            rule: self.0.rule,
            bounds,
            verts,
            tris: Arc::clone(&self.0.tris),
            rect: None,
        }))
    }

    /// Returns a copy transformed by column-major 2×3 affine matrix `[a, b, c, d, tx, ty]`
    /// (`x' = a * x + c * y + tx`, `y' = b * x + d * y + ty`), reusing the existing
    /// triangulation without re-triangulating. Returns an empty `Area` for singular or
    /// non-finite matrices, and flips triangle winding and AA edge bits under reflections.
    pub fn transformed(&self, affine: [f32; 6]) -> Area {
        if self.is_empty() {
            return self.clone();
        }
        let [a, b, c, d, tx, ty] = affine;
        if !affine.iter().all(|v| v.is_finite()) {
            return Self::empty(self.0.rule);
        }
        if (a - 1.0).abs() <= 1e-6
            && b.abs() <= 1e-6
            && c.abs() <= 1e-6
            && (d - 1.0).abs() <= 1e-6
            && tx.abs() <= 1e-6
            && ty.abs() <= 1e-6
        {
            return self.clone();
        }
        let det = a * d - b * c;
        if !det.is_finite() || det.abs() <= 1e-12 {
            return Self::empty(self.0.rule);
        }
        let xform = |p: [f32; 2]| [a * p[0] + c * p[1] + tx, b * p[0] + d * p[1] + ty];
        let contours: Vec<Vec<[f32; 2]>> =
            self.0.contours.iter().map(|ctr| ctr.iter().copied().map(xform).collect()).collect();
        let verts: Vec<[f32; 2]> = self.0.verts.iter().copied().map(xform).collect();
        let bounds = contour_bounds(&contours);
        let tris: Arc<[Triangle]> = if det < 0.0 {
            self.0
                .tris
                .iter()
                .map(|&([ia, ib, ic], aa)| {
                    let flipped = (aa & 0b010) | ((aa & 0b001) << 2) | ((aa & 0b100) >> 2);
                    ([ia, ic, ib], flipped)
                })
                .collect()
        } else {
            Arc::clone(&self.0.tris)
        };
        Area(Arc::new(Inner { contours, rule: self.0.rule, bounds, verts, tris, rect: None }))
    }

    /// Whether `self` and `other` share one triangulation (one is a clone of the other).
    #[doc(hidden)]
    pub fn shares(&self, other: &Area) -> bool {
        Arc::ptr_eq(&self.0, &other.0)
    }
}

impl PartialEq for Area {
    fn eq(&self, other: &Area) -> bool {
        self.shares(other) || (self.0.rule == other.0.rule && self.0.contours == other.0.contours)
    }
}

#[cfg(test)]
#[path = "area_tests.rs"]
mod tests;
