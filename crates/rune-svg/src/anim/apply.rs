//! Applies evaluated per-node [`NodeOverride`]s and CSS `transform` / `transform-origin` during
//! `CompileEngine`'s iterative tree walk.

use std::rc::Rc;

use crate::compile::shapes::{build_poly, build_shape, concat_tf, parse_transform};
use crate::compile::style::{InheritedStyle, LocalProps};
use crate::css::{PropId, ResolvedProps};
use crate::geom::{Point, Transform};
use crate::path_stroke::{PathBuf, PathBuilder, Rect};
use crate::xml::{Length, NodeId, XmlDoc};

use super::NodeOverride;
use super::value::{
    AnimTarget, AnimValue, ops_to_transform, parse_css_transform_ops, resolve_transform_origin,
    tf_is_finite,
};

/// Bitmask of CSS transform-related [`PropId`]s.
const TRANSFORM_PROP_MASK: u64 =
    PropId::Transform.bit() | PropId::TransformOrigin.bit() | PropId::TransformBox.bit();

/// Applies animated style overrides onto a shared `Rc<InheritedStyle>` (CoW) and `LocalProps`.
pub(crate) fn apply_style_override_cow(
    style: &mut Rc<InheritedStyle>,
    local: &mut LocalProps,
    ov: &NodeOverride,
) {
    if ov.values.is_empty() {
        return;
    }
    let mut needs_inherited = false;
    for &(target, ref val) in &ov.values {
        match (target, val) {
            (AnimTarget::Opacity, AnimValue::Scalar(v)) => local.opacity = v.clamp(0.0, 1.0),
            (AnimTarget::Display, AnimValue::Bool(shown)) => local.display_none = !*shown,
            (
                AnimTarget::FillOpacity
                | AnimTarget::StrokeOpacity
                | AnimTarget::Fill
                | AnimTarget::Stroke
                | AnimTarget::Color
                | AnimTarget::StrokeWidth
                | AnimTarget::StrokeDashoffset
                | AnimTarget::StrokeDasharray
                | AnimTarget::StrokeMiterlimit
                | AnimTarget::Visibility
                | AnimTarget::FontSize
                | AnimTarget::LetterSpacing,
                _,
            ) => needs_inherited = true,
            _ => {}
        }
    }
    if needs_inherited {
        apply_inherited_overrides(Rc::make_mut(style), ov);
    }
}

/// Applies animated style overrides onto the root `<svg>` element's owned style.
pub(crate) fn apply_root_style_override(
    style: &mut InheritedStyle,
    local: &mut LocalProps,
    ov: &NodeOverride,
) {
    for &(target, ref val) in &ov.values {
        match (target, val) {
            (AnimTarget::Opacity, AnimValue::Scalar(v)) => local.opacity = v.clamp(0.0, 1.0),
            (AnimTarget::Display, AnimValue::Bool(shown)) => local.display_none = !*shown,
            _ => {}
        }
    }
    apply_inherited_overrides(style, ov);
}

fn apply_inherited_overrides(style: &mut InheritedStyle, ov: &NodeOverride) {
    for &(target, ref val) in &ov.values {
        match (target, val) {
            (AnimTarget::Color, AnimValue::Color(c)) => {
                style.color = *c;
                style.color_is_root_default = false;
            }
            (AnimTarget::Fill, AnimValue::Paint(p)) => style.fill = p.clone(),
            (AnimTarget::FillOpacity, AnimValue::Scalar(v)) => style.fill_opacity = v.clamp(0.0, 1.0),
            (AnimTarget::Stroke, AnimValue::Paint(p)) => style.stroke = p.clone(),
            (AnimTarget::StrokeOpacity, AnimValue::Scalar(v)) => {
                style.stroke_opacity = v.clamp(0.0, 1.0);
            }
            (AnimTarget::StrokeWidth, AnimValue::Scalar(v)) => style.stroke_width = v.max(0.0),
            (AnimTarget::StrokeDashoffset, AnimValue::Scalar(v)) => style.stroke_dashoffset = *v,
            (AnimTarget::StrokeDasharray, AnimValue::NumList(nums)) => {
                if nums.iter().any(|&n| n > 0.0) {
                    style.stroke_dasharray = nums.iter().map(|&n| n.max(0.0)).collect();
                } else {
                    style.stroke_dasharray.clear();
                }
            }
            (AnimTarget::StrokeMiterlimit, AnimValue::Scalar(v)) => {
                style.stroke_miterlimit = v.max(1.0);
            }
            (AnimTarget::Visibility, AnimValue::Bool(vis)) => style.visible = *vis,
            (AnimTarget::FontSize, AnimValue::Scalar(v)) => style.font_size = v.max(0.0),
            (AnimTarget::LetterSpacing, AnimValue::Scalar(v)) => style.letter_spacing = *v,
            _ => {}
        }
    }
}

/// Computes the element's combined local transform (XML/CSS `transform`, `transform-origin`,
/// SMIL `<animateTransform>`, CSS `@keyframes` `transform`, and SMIL `<animateMotion>`).
pub(crate) fn resolve_element_transform(
    doc: &XmlDoc,
    node: NodeId,
    tag: &str,
    props: &ResolvedProps<'_>,
    ov: Option<&NodeOverride>,
    vp: [f32; 2],
    font_size: f32,
) -> Option<Transform> {
    let has_css_tf_prop = props.mask() & TRANSFORM_PROP_MASK != 0;
    let has_anim_tf = ov.is_some_and(NodeOverride::has_transform);
    if !has_css_tf_prop && !has_anim_tf {
        return None;
    }

    let origin_raw = props.get(PropId::TransformOrigin);
    let is_fill_box = props
        .get(PropId::TransformBox)
        .is_some_and(|v| v.trim().eq_ignore_ascii_case("fill-box"));
    let origin = origin_raw.map(|raw| {
        let rbox = if is_fill_box {
            shape_ref_box(doc, node, tag, vp, font_size).unwrap_or([0.0, 0.0, vp[0], vp[1]])
        } else {
            [0.0, 0.0, vp[0], vp[1]]
        };
        resolve_transform_origin(raw, rbox, font_size)
    });

    let wrap_origin = |m: Transform| -> Transform {
        let Some((ox, oy)) = origin else { return m };
        if ox == 0.0 && oy == 0.0 {
            return m;
        }
        let pre = Transform::new(1.0, 0.0, 0.0, 1.0, ox, oy);
        let post = Transform::new(1.0, 0.0, 0.0, 1.0, -ox, -oy);
        concat_tf(concat_tf(pre, m), post)
    };

    // 1. Base transform (CSS `transform` cascades over XML `transform` attribute).
    let mut cur = if let Some(tf_str) = props.get(PropId::Transform) {
        let xml_attr = doc.attr(node, "transform");
        let base = if xml_attr == Some(tf_str) {
            parse_transform(tf_str)
        } else {
            parse_css_transform_ops(tf_str, vp, font_size)
                .map_or(Transform::IDENTITY, |ops| ops_to_transform(&ops))
        };
        wrap_origin(base)
    } else {
        Transform::IDENTITY
    };

    if let Some(ov) = ov {
        // 2. SMIL `<animateTransform>` entries in document order.
        for &(tf, additive) in &ov.smil_transforms {
            cur = if additive { concat_tf(cur, tf) } else { tf };
        }
        // 3. CSS `@keyframes` `transform` overrides base and SMIL `transform`.
        if let Some(css_tf) = ov.css_transform {
            cur = wrap_origin(css_tf);
        }
        // 4. SMIL `<animateMotion>` applies as a supplemental post-multiplied transform.
        for &mtf in &ov.motion_transforms {
            cur = concat_tf(cur, mtf);
        }
    }

    if tf_is_finite(cur) {
        Some(cur)
    } else {
        Some(Transform::IDENTITY)
    }
}

fn shape_ref_box(
    doc: &XmlDoc,
    node: NodeId,
    tag: &str,
    vp: [f32; 2],
    font_size: f32,
) -> Option<[f32; 4]> {
    let path = build_shape(doc, node, tag, vp, font_size)?;
    let b = path.bounds();
    let w = b.right() - b.left();
    let h = b.bottom() - b.top();
    (w.is_finite() && h.is_finite() && w >= 0.0 && h >= 0.0).then_some([b.left(), b.top(), w, h])
}

/// Builds a shape [`PathBuf`] incorporating any animated geometry overrides on `node`.
pub(crate) fn build_animated_shape(
    doc: &XmlDoc,
    node: NodeId,
    tag: &str,
    vp: [f32; 2],
    font_size: f32,
    ov: &NodeOverride,
) -> Option<PathBuf> {
    if !ov.has_geom {
        return build_shape(doc, node, tag, vp, font_size);
    }
    let scalar = |target: AnimTarget, attr: &str, ref_len: f32, default: f32| -> f32 {
        if let Some(AnimValue::Scalar(v)) = ov.get(target) {
            *v
        } else {
            doc.attr(node, attr)
                .and_then(Length::parse)
                .map_or(default, |l| l.resolve(ref_len, font_size))
        }
    };
    let opt_scalar = |target: AnimTarget, attr: &str, ref_len: f32| -> Option<f32> {
        if let Some(AnimValue::Scalar(v)) = ov.get(target) {
            Some(*v)
        } else {
            doc.attr(node, attr)
                .and_then(Length::parse)
                .map(|l| l.resolve(ref_len, font_size))
        }
    };
    match tag {
        "path" => {
            if let Some(AnimValue::Path(p)) = ov.get(AnimTarget::D) {
                Some(p.clone())
            } else {
                build_shape(doc, node, tag, vp, font_size)
            }
        }
        "rect" => {
            let x = scalar(AnimTarget::X, "x", vp[0], 0.0);
            let y = scalar(AnimTarget::Y, "y", vp[1], 0.0);
            let w = scalar(AnimTarget::Width, "width", vp[0], 0.0);
            let h = scalar(AnimTarget::Height, "height", vp[1], 0.0);
            if !(x.is_finite() && y.is_finite() && w.is_finite() && h.is_finite() && w > 0.0 && h > 0.0) {
                return None;
            }
            let rx_raw = opt_scalar(AnimTarget::Rx, "rx", vp[0]);
            let ry_raw = opt_scalar(AnimTarget::Ry, "ry", vp[1]);
            let (mut rx, mut ry) = match (rx_raw, ry_raw) {
                (Some(a), Some(b)) => (a, b),
                (Some(a), None) => (a, a),
                (None, Some(b)) => (b, b),
                (None, None) => (0.0, 0.0),
            };
            if !rx.is_finite() || !ry.is_finite() {
                return None;
            }
            if rx < 0.0 || ry < 0.0 {
                rx = 0.0;
                ry = 0.0;
            }
            rx = rx.min(w * 0.5);
            ry = ry.min(h * 0.5);
            let mut pb = PathBuilder::new();
            if rx <= 0.0 || ry <= 0.0 {
                pb.move_to(x, y);
                pb.line_to(x + w, y);
                pb.line_to(x + w, y + h);
                pb.line_to(x, y + h);
                pb.close();
            } else if (rx - ry).abs() < 1e-5 {
                pb.push_round_rect(Point::new(x, y), Point::new(x + w, y + h), rx);
            } else {
                const K: f32 = 0.552_284_8;
                let (kx, ky) = (rx * K, ry * K);
                let (x1, y1) = (x + w, y + h);
                pb.move_to(x + rx, y);
                pb.line_to(x1 - rx, y);
                pb.cubic_to(x1 - rx + kx, y, x1, y + ry - ky, x1, y + ry);
                pb.line_to(x1, y1 - ry);
                pb.cubic_to(x1, y1 - ry + ky, x1 - rx + kx, y1, x1 - rx, y1);
                pb.line_to(x + rx, y1);
                pb.cubic_to(x + rx - kx, y1, x, y1 - ry + ky, x, y1 - ry);
                pb.line_to(x, y + ry);
                pb.cubic_to(x, y + ry - ky, x + rx - kx, y, x + rx, y);
                pb.close();
            }
            pb.finish()
        }
        "circle" => {
            let diag = crate::compile::shapes::viewport_diag(vp);
            let cx = scalar(AnimTarget::Cx, "cx", vp[0], 0.0);
            let cy = scalar(AnimTarget::Cy, "cy", vp[1], 0.0);
            let r = scalar(AnimTarget::R, "r", diag, 0.0);
            if !(cx.is_finite() && cy.is_finite() && r.is_finite() && r > 0.0) {
                return None;
            }
            let mut pb = PathBuilder::new();
            pb.push_circle(cx, cy, r);
            pb.finish()
        }
        "ellipse" => {
            let cx = scalar(AnimTarget::Cx, "cx", vp[0], 0.0);
            let cy = scalar(AnimTarget::Cy, "cy", vp[1], 0.0);
            let rx = scalar(AnimTarget::Rx, "rx", vp[0], 0.0);
            let ry = scalar(AnimTarget::Ry, "ry", vp[1], 0.0);
            if !(cx.is_finite() && cy.is_finite() && rx.is_finite() && ry.is_finite() && rx > 0.0 && ry > 0.0) {
                return None;
            }
            let rect = Rect::from_xywh(cx - rx, cy - ry, rx * 2.0, ry * 2.0)?;
            let mut pb = PathBuilder::new();
            pb.push_oval(rect);
            pb.finish()
        }
        "line" => {
            let x1 = scalar(AnimTarget::X1, "x1", vp[0], 0.0);
            let y1 = scalar(AnimTarget::Y1, "y1", vp[1], 0.0);
            let x2 = scalar(AnimTarget::X2, "x2", vp[0], 0.0);
            let y2 = scalar(AnimTarget::Y2, "y2", vp[1], 0.0);
            if !(x1.is_finite() && y1.is_finite() && x2.is_finite() && y2.is_finite()) {
                return None;
            }
            let mut pb = PathBuilder::new();
            pb.move_to(x1, y1);
            pb.line_to(x2, y2);
            pb.finish()
        }
        "polyline" | "polygon" => {
            let close = tag == "polygon";
            if let Some(AnimValue::NumList(nums)) = ov.get(AnimTarget::Points) {
                if nums.len() < 4 {
                    return None;
                }
                let mut pb = PathBuilder::new();
                pb.move_to(nums[0], nums[1]);
                for pair in nums[2..].chunks_exact(2) {
                    pb.line_to(pair[0], pair[1]);
                }
                if close {
                    pb.close();
                }
                pb.finish()
            } else {
                doc.attr(node, "points").and_then(|p| build_poly(p, close))
            }
        }
        _ => build_shape(doc, node, tag, vp, font_size),
    }
}
