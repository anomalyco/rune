//! [`Area`]: a [`Path`]'s subpaths filled together under a [`FillRule`], triangulated once when it
//! is made, and hit-tested under the same rule.

use std::sync::{Arc, OnceLock};

use super::planar::{is_filled, winding_number};
use super::{FillRule, Path, rounded_rect_points, triangulate, triangulate_compound};

/// Every subpath of a [`Path`] filled as one region under a [`FillRule`]: an outline with holes,
/// a group of islands, contours that cross. It is triangulated once, by [`Area::new`]; clones
/// share the triangles, so an area kept in state redraws (pans, zooms, repaints) without
/// triangulating again. [`Shape::fill_area`](super::Shape::fill_area) draws it, and
/// [`Area::contains`] hit-tests it under the same rule, so a point in a hole misses.
///
/// ```
/// use rune_core::Color;
/// use rune_shape::{Area, FillRule, Path, Shape};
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

/// Contour vertices stored without per-subpath heap allocations.
#[derive(Debug)]
enum Contours {
    /// Zero contours (kept distinct from [`Self::SameAsVerts`] so empty areas never alias `verts`).
    Empty,
    /// Single contour bit-identical to `Inner::verts`, avoiding a duplicate vertex buffer and
    /// duplicate transform pass.
    SameAsVerts,
    /// One or more contours in flat CSR layout: `pts` concatenates every contour's points and
    /// `ends[i]` is the exclusive end offset of contour `i` in `pts`.
    Flat {
        pts: Box<[[f32; 2]]>,
        ends: Arc<[u32]>,
        /// Lazily materialized only if a caller invokes [`Area::contours`].
        cached: OnceLock<Box<[Vec<[f32; 2]>]>>,
    },
}

impl Contours {
    fn from_single(points: &[[f32; 2]]) -> Self {
        let end = checked_contour_end(points.len());
        Self::Flat { pts: Box::from(points), ends: Arc::from([end]), cached: OnceLock::new() }
    }

    fn from_nested(contours: &[Vec<[f32; 2]>]) -> Self {
        if contours.is_empty() {
            return Self::Empty;
        }
        let total = contours
            .iter()
            .map(Vec::len)
            .try_fold(0usize, usize::checked_add)
            .expect("Area contour point count exceeds u32::MAX");
        assert!(u32::try_from(total).is_ok(), "Area contour point count exceeds u32::MAX");
        let mut pts = Vec::with_capacity(total);
        let mut ends = Vec::with_capacity(contours.len());
        for contour in contours {
            pts.extend_from_slice(contour);
            ends.push(checked_contour_end(pts.len()));
        }
        Self::Flat { pts: pts.into_boxed_slice(), ends: Arc::from(ends), cached: OnceLock::new() }
    }

    #[inline]
    fn count(&self) -> usize {
        match self {
            Self::Empty => 0,
            Self::SameAsVerts => 1,
            Self::Flat { ends, .. } => ends.len(),
        }
    }

    #[inline]
    fn all_points<'a>(&'a self, verts: &'a [[f32; 2]]) -> &'a [[f32; 2]] {
        match self {
            Self::Empty => &[],
            Self::SameAsVerts => verts,
            Self::Flat { pts, .. } => pts,
        }
    }

    #[inline]
    fn slice<'a>(&'a self, verts: &'a [[f32; 2]], index: usize) -> &'a [[f32; 2]] {
        match self {
            Self::Empty => &[],
            Self::SameAsVerts => verts,
            Self::Flat { pts, ends, .. } => {
                let start = if index == 0 { 0 } else { ends[index - 1] as usize };
                let end = ends[index] as usize;
                &pts[start..end]
            }
        }
    }

    fn for_each(&self, verts: &[[f32; 2]], mut f: impl FnMut(&[[f32; 2]])) {
        match self {
            Self::Empty => {}
            Self::SameAsVerts => f(verts),
            Self::Flat { pts, ends, .. } => {
                let mut start = 0usize;
                for &end in ends.iter() {
                    let end = end as usize;
                    f(&pts[start..end]);
                    start = end;
                }
            }
        }
    }

    fn map_points(&self, f: impl FnMut([f32; 2]) -> [f32; 2]) -> Self {
        match self {
            Self::Empty => Self::Empty,
            Self::SameAsVerts => Self::SameAsVerts,
            Self::Flat { pts, ends, .. } => Self::Flat {
                pts: pts.iter().copied().map(f).collect(),
                ends: Arc::clone(ends),
                cached: OnceLock::new(),
            },
        }
    }

    fn retained_bytes(&self) -> usize {
        match self {
            Self::Empty | Self::SameAsVerts => 0,
            Self::Flat { pts, ends, cached } => {
                let nested = cached.get().map_or(0, |slices| {
                    let inner = slices
                        .iter()
                        .map(|c| c.capacity().saturating_mul(std::mem::size_of::<[f32; 2]>()))
                        .fold(0usize, usize::saturating_add);
                    slices
                        .len()
                        .saturating_mul(std::mem::size_of::<Vec<[f32; 2]>>())
                        .saturating_add(inner)
                });
                pts.len()
                    .saturating_mul(std::mem::size_of::<[f32; 2]>())
                    .saturating_add(ends.len().saturating_mul(std::mem::size_of::<u32>()))
                    .saturating_add(nested)
            }
        }
    }
}

#[derive(Debug)]
struct Inner {
    contours: Contours,
    rule: FillRule,
    /// `[min_x, min_y, max_x, max_y]` of the contours, if any.
    bounds: Option<[f32; 4]>,
    verts: Vec<[f32; 2]>,
    tris: Arc<[Triangle]>,
    /// Original local `[x, y, w, h]` and sanitized `[tl, tr, br, bl]` radii for rounded-rect
    /// areas, cleared on transformed copies so axis-aligned positive draws keep the SDF fast path.
    rect: Option<([f32; 4], [f32; 4])>,
}

#[inline]
fn checked_contour_end(len: usize) -> u32 {
    u32::try_from(len).expect("Area contour point count exceeds u32::MAX")
}

#[inline]
fn same_points(a: &[[f32; 2]], b: &[[f32; 2]]) -> bool {
    a.len() == b.len()
        && a.iter()
            .zip(b)
            .all(|(p, q)| p[0].to_bits() == q[0].to_bits() && p[1].to_bits() == q[1].to_bits())
}

#[cold]
#[inline(never)]
fn materialize_nested(pts: &[[f32; 2]], ends: &[u32]) -> Box<[Vec<[f32; 2]>]> {
    let mut out = Vec::with_capacity(ends.len());
    let mut start = 0usize;
    for &end in ends {
        let end = end as usize;
        out.push(pts[start..end].to_vec());
        start = end;
    }
    out.into_boxed_slice()
}

fn contour_bounds(pts: &[[f32; 2]]) -> Option<[f32; 4]> {
    pts.iter()
        .filter(|p| p[0].is_finite() && p[1].is_finite())
        .fold(None, |b: Option<[f32; 4]>, p| {
            let [x0, y0, x1, y1] = b.unwrap_or([p[0], p[1], p[0], p[1]]);
            Some([x0.min(p[0]), y0.min(p[1]), x1.max(p[0]), y1.max(p[1])])
        })
}

impl Area {
    fn empty(rule: FillRule) -> Area {
        Area(Arc::new(Inner {
            contours: Contours::Empty,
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
        let mut valid = path.subpaths.iter().filter(|sub| sub.points.len() >= 3);
        let Some(first) = valid.next() else {
            return Self::empty(rule);
        };
        let Some(second) = valid.next() else {
            let (verts, tris) = triangulate_compound(std::slice::from_ref(&first.points), rule);
            let bounds = contour_bounds(&first.points);
            let contours = if same_points(&first.points, &verts) {
                Contours::SameAsVerts
            } else {
                Contours::from_single(&first.points)
            };
            return Area(Arc::new(Inner {
                contours,
                rule,
                bounds,
                verts,
                tris: Arc::from(tris),
                rect: None,
            }));
        };
        let raw: Vec<Vec<[f32; 2]>> = [first, second]
            .into_iter()
            .chain(valid)
            .map(|sub| sub.points.clone())
            .collect();
        let (verts, tris) = triangulate_compound(&raw, rule);
        let contours = Contours::from_nested(&raw);
        let bounds = contour_bounds(contours.all_points(&verts));
        Area(Arc::new(Inner { contours, rule, bounds, verts, tris: Arc::from(tris), rect: None }))
    }

    /// Builds a pre-triangulated rounded rectangle directly from `rect = [x, y, w, h]` and
    /// `radii = [tl, tr, br, bl]`, skipping compound intersection checks and preserving the exact
    /// rectangle for axis-aligned positive SDF fast paths.
    #[doc(hidden)]
    pub fn from_rounded_rect(rect: [f32; 4], radii: [f32; 4], rule: FillRule) -> Area {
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
    #[doc(hidden)]
    pub fn from_rounded_rect_points(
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
        let bounds = contour_bounds(&pts);
        Area(Arc::new(Inner {
            contours: Contours::SameAsVerts,
            rule,
            bounds,
            verts: pts,
            tris: Arc::from(tris),
            rect: Some((rect, clean_radii)),
        }))
    }

    #[doc(hidden)]
    pub fn rounded_rect(&self) -> Option<([f32; 4], [f32; 4])> {
        self.0.rect
    }

    #[doc(hidden)]
    pub fn vertex_count(&self) -> usize {
        self.0.contours.all_points(&self.0.verts).len().max(self.0.verts.len())
    }

    #[doc(hidden)]
    pub fn ptr_id(&self) -> usize {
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

    #[doc(hidden)]
    pub fn retained_bytes(&self) -> usize {
        let inner = &*self.0;
        std::mem::size_of::<Inner>()
            .saturating_add(inner.contours.retained_bytes())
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
        if !p[0].is_finite() || !p[1].is_finite() {
            return false;
        }
        let Some([x0, y0, x1, y1]) = self.0.bounds else { return self.0.rule.is_inverse() };
        if !(p[0] >= x0 && p[0] <= x1 && p[1] >= y0 && p[1] <= y1) {
            return self.0.rule.is_inverse();
        }
        let q = [p[0] as f64, p[1] as f64];
        let mut poly = Vec::new();
        let mut wn = 0i32;
        self.0.contours.for_each(&self.0.verts, |c| {
            poly.clear();
            poly.extend(
                c.iter()
                    .filter(|pt| pt[0].is_finite() && pt[1].is_finite())
                    .map(|pt| [pt[0] as f64, pt[1] as f64]),
            );
            wn += winding_number(&poly, q);
        });
        is_filled(wn, self.0.rule)
    }

    /// The contours it was made from, each closed back to its start.
    #[doc(hidden)]
    pub fn contours(&self) -> &[Vec<[f32; 2]>] {
        match &self.0.contours {
            Contours::Empty => &[],
            Contours::SameAsVerts => std::slice::from_ref(&self.0.verts),
            Contours::Flat { pts, ends, cached } => {
                cached.get_or_init(|| materialize_nested(pts, ends))
            }
        }
    }

    /// Calls `f` with each contour this area was made from, each closed back to its start, without
    /// allocating or initializing the nested slice cache returned by [`Self::contours`].
    #[doc(hidden)]
    #[inline]
    pub fn for_each_contour(&self, f: impl FnMut(&[[f32; 2]])) {
        self.0.contours.for_each(&self.0.verts, f);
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
        let verts: Vec<[f32; 2]> = self.0.verts.iter().copied().map(rot).collect();
        let contours = self.0.contours.map_points(rot);
        let bounds = contour_bounds(contours.all_points(&verts));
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
        let verts: Vec<[f32; 2]> = self.0.verts.iter().copied().map(xform).collect();
        let contours = self.0.contours.map_points(xform);
        let bounds = contour_bounds(contours.all_points(&verts));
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
        if self.shares(other) {
            return true;
        }
        if self.0.rule != other.0.rule {
            return false;
        }
        let count = self.0.contours.count();
        count == other.0.contours.count()
            && (0..count).all(|i| {
                self.0.contours.slice(&self.0.verts, i)
                    == other.0.contours.slice(&other.0.verts, i)
            })
    }
}

#[cfg(test)]
#[path = "area_tests.rs"]
mod tests;
