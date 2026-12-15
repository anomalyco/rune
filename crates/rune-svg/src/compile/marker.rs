//! SVG `<marker>` vertex extraction, tangent orientation (`auto`, `auto-start-reverse`, `<angle>`),
//! `markerUnits`, and `viewBox` placement.

use zeno::{Point, Transform};

use crate::path_stroke::{PathBuf, Segment};
use crate::xml::{Length, NodeId, PreserveAspectRatio, ViewBox, XmlDoc, parse_view_box, view_box_transform};

use crate::css::Stylesheet;
use crate::limits::{CompileBudget, SvgError, SvgOptions};
use crate::xml::NsKind;
use super::defs::DefsTable;
use super::shapes::{concat_tf, transform_rect_aabb};
use super::style::InheritedStyle;
use super::DrawCmd;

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

/// Computes the local-to-parent transform for a `<marker>` instance at `placement`, plus optional
/// viewport clip rect `(0, 0, mw, mh)` when `overflow != visible`.
pub(crate) fn marker_transform(
    doc: &XmlDoc,
    marker_node: NodeId,
    placement: MarkerPlacement,
    stroke_width: f32,
    vp: [f32; 2],
    font_size: f32,
) -> Option<(Transform, Option<[f32; 4]>)> {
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

    // Marker placement: translate(pt) * rotate(angle) * scale(scale) * translate(-rx, -ry) * vb_tf
    let place = Transform::new(1.0, 0.0, 0.0, 1.0, placement.point.x, placement.point.y);
    let rot = Transform::new(c, s, -s, c, 0.0, 0.0);
    let sc = Transform::new(scale, 0.0, 0.0, scale, 0.0, 0.0);
    let ref_shift = Transform::new(1.0, 0.0, 0.0, 1.0, -rx, -ry);
    let tf = concat_tf(concat_tf(concat_tf(concat_tf(place, rot), sc), ref_shift), vb_tf);

    let overflow_visible = doc
        .attr(marker_node, "overflow")
        .is_some_and(|o| o.trim() == "visible");
    let clip = if overflow_visible {
        None
    } else {
        Some([0.0, 0.0, mw, mh])
    };
    Some((tf, clip))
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
    if let Some(n) = s.strip_suffix("rad") {
        if let Ok(v) = n.trim().parse::<f32>() {
            return MarkerOrient::AngleDeg(v.to_degrees());
        }
    } else if let Some(n) = s.strip_suffix("grad") {
        if let Ok(v) = n.trim().parse::<f32>() {
            return MarkerOrient::AngleDeg(v * 0.9);
        }
    } else if let Some(n) = s.strip_suffix("turn") {
        if let Ok(v) = n.trim().parse::<f32>() {
            return MarkerOrient::AngleDeg(v * 360.0);
        }
    } else if let Ok(v) = s.strip_suffix("deg").unwrap_or(s).trim().parse::<f32>() {
        return MarkerOrient::AngleDeg(v);
    }
    MarkerOrient::AngleDeg(0.0)
}

#[inline]
fn dist_sq(a: Point, b: Point) -> f32 {
    let dx = a.x - b.x;
    let dy = a.y - b.y;
    dx * dx + dy * dy
}

#[inline]
fn dir_len_sq(d: Point) -> f32 {
    d.x * d.x + d.y * d.y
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
    if dir_len_sq(d) <= 1e-12 {
        0.0
    } else {
        d.y.atan2(d.x)
    }
}

fn bisect_angle(din: Point, dout: Point) -> f32 {
    let li = dir_len_sq(din).sqrt();
    let lo = dir_len_sq(dout).sqrt();
    if li <= 1e-6 {
        return dir_angle(dout);
    }
    if lo <= 1e-6 {
        return dir_angle(din);
    }
    let nx = din.x / li + dout.x / lo;
    let ny = din.y / li + dout.y / lo;
    if nx * nx + ny * ny <= 1e-10 {
        dir_angle(dout)
    } else {
        ny.atan2(nx)
    }
}
#[allow(clippy::too_many_arguments)]
pub(super) fn emit_markers(
    doc: &XmlDoc,
    sheet: &Stylesheet,
    defs: &DefsTable,
    path: &PathBuf,
    ctm: Transform,
    vp: [f32; 2],
    style: &InheritedStyle,
    sub_depth: usize,
    options: &SvgOptions,
    budget: &mut CompileBudget,
    guard: &mut super::resources::ResourceGuard,
    out_cmds: &mut Vec<DrawCmd>,
    layer_stack: &mut [super::walk::PendingLayer],
) -> Result<(), SvgError> {
    let placements = path_marker_placements(path);
    for pl in placements {
        let mid = match pl.pos {
            MarkerPos::Start => style.marker_start.as_deref(),
            MarkerPos::Mid => style.marker_mid.as_deref(),
            MarkerPos::End => style.marker_end.as_deref(),
        };
        let Some(id) = mid else { continue };
        let Some(mnode) = defs.get(id) else { continue };
        if !matches!(doc.element_tag(mnode), Some((NsKind::Svg, "marker"))) {
            continue;
        }
        budget.charge_resource_ref(1)?;
        if !guard.enter(mnode, budget)? {
            continue;
        }
        if let Some((mtf, clip)) =
            marker_transform(doc, mnode, pl, style.stroke_width, vp, style.font_size)
        {
            let full_tf = concat_tf(ctm, mtf);
            let mut mcmds = Vec::new();
            let res = super::walk::walk_iterative(
                doc,
                sheet,
                defs,
                mnode,
                true,
                full_tf,
                vp,
                InheritedStyle::root(style.color),
                sub_depth,
                options,
                budget,
                guard,
                &mut mcmds,
            );
            guard.exit();
            res?;
            if let Some(c) = clip {
                super::resources::record_bbox(layer_stack, full_tf, c);
                out_cmds.push(DrawCmd::PushLayer {
                    opacity: 1.0,
                    blend_mode: crate::blit::pixmap::BlendMode::Normal,
                    rect_clip: Some((c, full_tf)),
                    clip: None,
                    mask: None,
                    filter: None,
                    layer_bbox_root: Some(transform_rect_aabb(full_tf, c)),
                });
                out_cmds.extend(mcmds);
                out_cmds.push(DrawCmd::PopLayer);
            } else {
                out_cmds.extend(mcmds);
            }
        } else {
            guard.exit();
        }
    }
    Ok(())
}
