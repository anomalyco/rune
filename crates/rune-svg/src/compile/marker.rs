//! SVG `<marker>` vertex extraction, tangent orientation (`auto`, `auto-start-reverse`, `<angle>`),
//! `markerUnits`, and `viewBox` placement.

use crate::geom::{Point, Transform};

use crate::path_stroke::{PathBuf, Segment};
use crate::xml::{Length, NodeId, PreserveAspectRatio, ViewBox, XmlDoc, parse_view_box, view_box_transform};

use super::shapes::concat_tf;

/// Which vertex position a marker attaches to.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum MarkerPos {
    Start,
    Mid,
    End,
}

/// Parsed `<marker>` orient attribute.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum MarkerOrient {
    Auto,
    AutoStartReverse,
    AngleDeg(f32),
}

/// Resolved marker placement (one vertex on a path).
#[derive(Clone, Copy, Debug)]
pub(crate) struct MarkerPlacement {
    pub(crate) pos: MarkerPos,
    pub(crate) point: Point,
    pub(crate) angle_rad: f32,
}

/// Extracts start, mid, and end marker placements along `path`.
pub(crate) fn path_marker_placements(path: &PathBuf) -> Vec<MarkerPlacement> {
    // Flatten contours into vertex + incoming/outgoing tangent lists.
    let mut subpaths: Vec<(Vec<(Point, Point, Point)>, bool)> = Vec::new();
    let mut cur_pts: Vec<(Point, Point, Point)> = Vec::new();
    let mut start_pt = Point::ZERO;
    let mut last_pt = Point::ZERO;
    let mut closed = false;

    for seg in path.segments() {
        match seg {
            Segment::MoveTo(p) => {
                if !cur_pts.is_empty() {
                    subpaths.push((std::mem::take(&mut cur_pts), closed));
                }
                start_pt = p;
                last_pt = p;
                closed = false;
                cur_pts.push((p, Point::ZERO, Point::ZERO));
            }
            Segment::LineTo(p) => {
                let d = Point::new(p.x - last_pt.x, p.y - last_pt.y);
                if let Some(prev) = cur_pts.last_mut() {
                    prev.2 = d;
                }
                cur_pts.push((p, d, Point::ZERO));
                last_pt = p;
            }
            Segment::QuadTo(c, p) => {
                let d_out = non_zero_dir(c, last_pt, p);
                let d_in = non_zero_dir(p, c, last_pt);
                if let Some(prev) = cur_pts.last_mut() {
                    prev.2 = d_out;
                }
                cur_pts.push((p, d_in, Point::ZERO));
                last_pt = p;
            }
            Segment::CubicTo(c1, c2, p) => {
                let d_out = if dist_sq(c1, last_pt) > 1e-10 {
                    Point::new(c1.x - last_pt.x, c1.y - last_pt.y)
                } else if dist_sq(c2, last_pt) > 1e-10 {
                    Point::new(c2.x - last_pt.x, c2.y - last_pt.y)
                } else {
                    Point::new(p.x - last_pt.x, p.y - last_pt.y)
                };
                let d_in = if dist_sq(p, c2) > 1e-10 {
                    Point::new(p.x - c2.x, p.y - c2.y)
                } else if dist_sq(p, c1) > 1e-10 {
                    Point::new(p.x - c1.x, p.y - c1.y)
                } else {
                    Point::new(p.x - last_pt.x, p.y - last_pt.y)
                };
                if let Some(prev) = cur_pts.last_mut() {
                    prev.2 = d_out;
                }
                cur_pts.push((p, d_in, Point::ZERO));
                last_pt = p;
            }
            Segment::ConicTo(c, p, _) => {
                let d_out = non_zero_dir(c, last_pt, p);
                let d_in = non_zero_dir(p, c, last_pt);
                if let Some(prev) = cur_pts.last_mut() {
                    prev.2 = d_out;
                }
                cur_pts.push((p, d_in, Point::ZERO));
                last_pt = p;
            }
            Segment::Close => {
                if dist_sq(start_pt, last_pt) > 1e-10 {
                    let d = Point::new(start_pt.x - last_pt.x, start_pt.y - last_pt.y);
                    if let Some(prev) = cur_pts.last_mut() {
                        prev.2 = d;
                    }
                    cur_pts.push((start_pt, d, Point::ZERO));
                }
                closed = true;
                last_pt = start_pt;
            }
        }
    }
    if !cur_pts.is_empty() {
        subpaths.push((cur_pts, closed));
    }

    let mut out = Vec::new();
    let total_subs = subpaths.len();
    for (s_idx, (pts, is_closed)) in subpaths.into_iter().enumerate() {
        let n = pts.len();
        if n == 0 {
            continue;
        }
        let first_out = pts[0].2;
        for (i, &(pt, din, dout)) in pts.iter().enumerate() {
            let is_first = s_idx == 0 && i == 0;
            let is_last = s_idx + 1 == total_subs && i + 1 == n;
            let pos = if is_first {
                MarkerPos::Start
            } else if is_last {
                MarkerPos::End
            } else {
                MarkerPos::Mid
            };
            let angle = if i == 0 {
                dir_angle(dout)
            } else if i + 1 == n {
                if is_closed && dir_len_sq(first_out) > 1e-10 {
                    bisect_angle(din, first_out)
                } else {
                    dir_angle(din)
                }
            } else {
                bisect_angle(din, dout)
            };
            out.push(MarkerPlacement {
                pos,
                point: pt,
                angle_rad: angle,
            });
        }
    }
    out
}

/// Computes the local-to-parent transform for a `<marker>` instance at `placement`, optional
/// viewport clip `((0, 0, mw, mh), vp_tf)` when `overflow != visible`, and inner marker viewport
/// dimensions for resolving percentage lengths on marker children.
pub(crate) fn marker_transform(
    doc: &XmlDoc,
    marker_node: NodeId,
    placement: MarkerPlacement,
    stroke_width: f32,
    vp: [f32; 2],
    font_size: f32,
) -> Option<(Transform, Option<([f32; 4], Transform)>, [f32; 2])> {
    let mw = doc
        .attr(marker_node, "markerWidth")
        .and_then(Length::parse)
        .map_or(3.0, |l| l.resolve(vp[0], font_size));
    let mh = doc
        .attr(marker_node, "markerHeight")
        .and_then(Length::parse)
        .map_or(3.0, |l| l.resolve(vp[1], font_size));
    if !mw.is_finite() || !mh.is_finite() || mw <= 0.0 || mh <= 0.0 {
        return None;
    }
    let units_user = doc
        .attr(marker_node, "markerUnits")
        .is_some_and(|u| u.trim() == "userSpaceOnUse");
    let scale = if units_user { 1.0 } else { stroke_width };
    if scale <= 0.0 || !scale.is_finite() {
        return None;
    }

    let orient = parse_orient(doc.attr(marker_node, "orient"));
    let angle = match orient {
        MarkerOrient::Auto => placement.angle_rad,
        MarkerOrient::AutoStartReverse => {
            if placement.pos == MarkerPos::Start {
                placement.angle_rad + std::f32::consts::PI
            } else {
                placement.angle_rad
            }
        }
        MarkerOrient::AngleDeg(deg) => deg.to_radians(),
    };
    let angle = if angle.is_finite() { angle } else { 0.0 };
    let (s, c) = angle.sin_cos();

    let vb: Option<ViewBox> = doc.attr(marker_node, "viewBox").and_then(parse_view_box);
    let par = doc
        .attr(marker_node, "preserveAspectRatio")
        .map(PreserveAspectRatio::parse)
        .unwrap_or_default();
    let ref_x = doc
        .attr(marker_node, "refX")
        .and_then(Length::parse)
        .map_or(0.0, |l| l.resolve(vb.map_or(mw, |v| v.w), font_size));
    let ref_y = doc
        .attr(marker_node, "refY")
        .and_then(Length::parse)
        .map_or(0.0, |l| l.resolve(vb.map_or(mh, |v| v.h), font_size));

    let vb_tf = match vb {
        Some(v) => view_box_transform(v, 0.0, 0.0, mw, mh, par),
        None => Transform::IDENTITY,
    };
    let (rx, ry) = super::shapes::map_pt(vb_tf, ref_x, ref_y);

    // Marker placement: vp_tf = translate(pt) * rotate(angle) * scale(scale) * translate(-rx, -ry);
    // child transform = vp_tf * vb_tf, while viewport clip (0, 0, mw, mh) lives in vp_tf space.
    let place = Transform::new(1.0, 0.0, 0.0, 1.0, placement.point.x, placement.point.y);
    let rot = Transform::new(c, s, -s, c, 0.0, 0.0);
    let sc = Transform::new(scale, 0.0, 0.0, scale, 0.0, 0.0);
    let ref_shift = Transform::new(1.0, 0.0, 0.0, 1.0, -rx, -ry);
    let vp_tf = concat_tf(concat_tf(concat_tf(place, rot), sc), ref_shift);
    let tf = concat_tf(vp_tf, vb_tf);

    let overflow_visible = doc
        .attr(marker_node, "overflow")
        .is_some_and(|o| o.trim() == "visible");
    let clip = if overflow_visible {
        None
    } else {
        Some(([0.0, 0.0, mw, mh], vp_tf))
    };
    let marker_vp = vb.map_or([mw, mh], |v| [v.w, v.h]);
    Some((tf, clip, marker_vp))
}

fn parse_orient(raw: Option<&str>) -> MarkerOrient {
    let Some(s) = raw.map(str::trim) else {
        return MarkerOrient::AngleDeg(0.0);
    };
    if s == "auto" {
        return MarkerOrient::Auto;
    }
    if s == "auto-start-reverse" {
        return MarkerOrient::AutoStartReverse;
    }
    let deg = if let Some(n) = s.strip_suffix("grad") {
        n.trim().parse::<f32>().ok().map(|v| v * 0.9)
    } else if let Some(n) = s.strip_suffix("rad") {
        n.trim().parse::<f32>().ok().map(f32::to_degrees)
    } else if let Some(n) = s.strip_suffix("turn") {
        n.trim().parse::<f32>().ok().map(|v| v * 360.0)
    } else {
        s.strip_suffix("deg").unwrap_or(s).trim().parse::<f32>().ok()
    };
    MarkerOrient::AngleDeg(deg.filter(|a| a.is_finite()).unwrap_or(0.0))
}

#[inline]
fn dist_sq(a: Point, b: Point) -> f64 {
    let d = f64::hypot(f64::from(a.x) - f64::from(b.x), f64::from(a.y) - f64::from(b.y));
    d * d
}

#[inline]
fn dir_len(d: Point) -> f64 {
    f64::hypot(f64::from(d.x), f64::from(d.y))
}

#[inline]
fn dir_len_sq(d: Point) -> f64 {
    let l = dir_len(d);
    l * l
}

#[inline]
fn non_zero_dir(a: Point, b: Point, fallback: Point) -> Point {
    if dist_sq(a, b) > 1e-10 {
        Point::new(a.x - b.x, a.y - b.y)
    } else {
        Point::new(fallback.x - b.x, fallback.y - b.y)
    }
}

#[inline]
fn dir_angle(d: Point) -> f32 {
    let len = dir_len(d);
    if !len.is_finite() || len <= 1e-6 {
        0.0
    } else {
        f64::from(d.y).atan2(f64::from(d.x)) as f32
    }
}

fn bisect_angle(din: Point, dout: Point) -> f32 {
    let li = dir_len(din);
    let lo = dir_len(dout);
    if !li.is_finite() || li <= 1e-6 {
        return dir_angle(dout);
    }
    if !lo.is_finite() || lo <= 1e-6 {
        return dir_angle(din);
    }
    let nx = f64::from(din.x) / li + f64::from(dout.x) / lo;
    let ny = f64::from(din.y) / li + f64::from(dout.y) / lo;
    let nl = f64::hypot(nx, ny);
    if !nl.is_finite() || nl <= 1e-5 {
        dir_angle(dout)
    } else {
        ny.atan2(nx) as f32
    }
}
