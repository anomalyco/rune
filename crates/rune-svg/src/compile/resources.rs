//! Resource resolution helpers for Pass 2: shapes, markers, paint servers, clips, masks, and patterns.

use zeno::Transform;

use crate::css::Stylesheet;
use crate::css::color::{PaintValue, parse_url_ref};
use crate::limits::{CompileBudget, SvgError, SvgOptions};
use crate::path_stroke::PathBuf;
use crate::xml::{Length, NodeId, NsKind, XmlDoc, view_box_transform};

use super::defs::{DefsTable, MaskType, Units, ancestor_chain, bbox_to_user_tf};
use super::shapes::{build_shape, concat_tf, parse_transform, transform_rect_aabb};
use super::style::{InheritedStyle, LocalProps};
use super::walk::PendingLayer;
use super::{ClipPlan, ClipShape, DrawCmd, FillStyle, MaskPlan, Paint, PatternPlan, StrokeStyle};

/// Maximum resource nesting depth for iterative sub-scene compilation (matches `CompileBudget`).
pub(super) struct ResourceGuard {
    active: Vec<NodeId>,
    depth: usize,
}

impl ResourceGuard {
    pub(super) fn new() -> Self {
        Self {
            active: Vec::new(),
            depth: 0,
        }
    }

    pub(super) fn enter(&mut self, node: NodeId, budget: &CompileBudget) -> Result<bool, SvgError> {
        if self.active.contains(&node) {
            return Ok(false);
        }
        if self.depth >= budget.max_resource_depth {
            return Err(SvgError::new(format!(
                "SVG exceeds maximum resource nesting depth of {}",
                budget.max_resource_depth
            )));
        }
        self.active.push(node);
        self.depth += 1;
        Ok(true)
    }

    pub(super) fn exit(&mut self) {
        self.active.pop();
        self.depth = self.depth.saturating_sub(1);
    }
}


#[allow(clippy::too_many_arguments)]
pub(super) fn emit_shape(
    doc: &XmlDoc,
    sheet: &Stylesheet,
    defs: &DefsTable,
    path: PathBuf,
    ctm: Transform,
    vp: [f32; 2],
    style: &InheritedStyle,
    local: &LocalProps,
    sub_depth: usize,
    options: &SvgOptions,
    budget: &mut CompileBudget,
    guard: &mut ResourceGuard,
    out_cmds: &mut Vec<DrawCmd>,
    layer_stack: &mut [PendingLayer],
) -> Result<(), SvgError> {
    if !style.visible {
        return Ok(());
    }
    let pb = path.bounds();
    let bbox = [pb.left(), pb.top(), pb.right(), pb.bottom()];
    let fill = resolve_paint_value(
        &style.fill,
        doc,
        sheet,
        defs,
        bbox,
        style.color,
        vp,
        style.font_size,
        sub_depth,
        options,
        budget,
        guard,
    )?
    .map(|paint| FillStyle {
        paint,
        opacity: style.fill_opacity,
        rule: style.fill_rule,
    });
    let stroke = if style.stroke_width > 0.0 {
        resolve_paint_value(
            &style.stroke,
            doc,
            sheet,
            defs,
            bbox,
            style.color,
            vp,
            style.font_size,
            sub_depth,
            options,
            budget,
            guard,
        )?
        .map(|paint| StrokeStyle {
            paint,
            opacity: style.stroke_opacity,
            width: style.stroke_width,
            cap: style.stroke_linecap,
            join: style.stroke_linejoin,
            miter_limit: style.stroke_miterlimit,
            dasharray: style.stroke_dasharray.clone(),
            dashoffset: style.stroke_dashoffset,
            non_scaling: local.non_scaling_stroke,
        })
    } else {
        None
    };

    let has_markers =
        style.marker_start.is_some() || style.marker_mid.is_some() || style.marker_end.is_some();

    if fill.is_some() || stroke.is_some() {
        let mut draw_bbox = bbox;
        if let Some(ref st) = stroke {
            let pad = st.width * st.miter_limit.max(1.0) * 0.5;
            draw_bbox = [
                bbox[0] - pad,
                bbox[1] - pad,
                bbox[2] + pad,
                bbox[3] + pad,
            ];
        }
        record_bbox(layer_stack, ctm, draw_bbox);
        let path_for_markers = has_markers.then(|| path.clone());
        out_cmds.push(DrawCmd::DrawPath {
            path,
            ctm,
            fill,
            stroke,
            stroke_first: style.paint_order_stroke_first,
            crisp_edges: style.crisp_edges,
            object_bbox: bbox,
        });
        if let Some(mpath) = path_for_markers {
            super::marker::emit_markers(
                doc,
                sheet,
                defs,
                &mpath,
                ctm,
                vp,
                style,
                sub_depth,
                options,
                budget,
                guard,
                out_cmds,
                layer_stack,
            )?;
        }
    } else if has_markers {
        super::marker::emit_markers(
            doc,
            sheet,
            defs,
            &path,
            ctm,
            vp,
            style,
            sub_depth,
            options,
            budget,
            guard,
            out_cmds,
            layer_stack,
        )?;
    }
    Ok(())
}

pub(super) fn resolve_paint_value(
    pv: &PaintValue,
    doc: &XmlDoc,
    sheet: &Stylesheet,
    defs: &DefsTable,
    bbox: [f32; 4],
    current_color: [u8; 4],
    vp: [f32; 2],
    font_size: f32,
    sub_depth: usize,
    options: &SvgOptions,
    budget: &mut CompileBudget,
    guard: &mut ResourceGuard,
) -> Result<Option<Paint>, SvgError> {
    match pv {
        PaintValue::None => Ok(None),
        PaintValue::CurrentColor => Ok(Some(Paint::CurrentColor)),
        PaintValue::Color(c) => Ok(Some(Paint::Solid(*c))),
        PaintValue::Url(id, fallback) => {
            let Some(target) = defs.get(id) else {
                return Ok(fallback.map(Paint::Solid));
            };
            let Some((NsKind::Svg, tag)) = doc.element_tag(target) else {
                return Ok(fallback.map(Paint::Solid));
            };
            match tag {
                "linearGradient" | "radialGradient" => {
                    if let Some(g) = defs.resolve_gradient(doc, sheet, target, current_color, budget)? {
                        Ok(Some(Paint::Gradient(g)))
                    } else {
                        Ok(fallback.map(Paint::Solid))
                    }
                }
                "pattern" => {
                    budget.charge_resource_ref(1)?;
                    if !guard.enter(target, budget)? {
                        return Ok(fallback.map(Paint::Solid));
                    }
                    let pat_res = build_pattern_plan(
                        doc,
                        sheet,
                        defs,
                        target,
                        bbox,
                        vp,
                        font_size,
                        current_color,
                        sub_depth,
                        options,
                        budget,
                        guard,
                    );
                    guard.exit();
                    match pat_res? {
                        Some(p) => Ok(Some(Paint::Pattern(Box::new(p)))),
                        None => Ok(fallback.map(Paint::Solid)),
                    }
                }
                _ => Ok(fallback.map(Paint::Solid)),
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn build_pattern_plan(
    doc: &XmlDoc,
    sheet: &Stylesheet,
    defs: &DefsTable,
    node: NodeId,
    bbox: [f32; 4],
    vp: [f32; 2],
    font_size: f32,
    current_color: [u8; 4],
    sub_depth: usize,
    options: &SvgOptions,
    budget: &mut CompileBudget,
    guard: &mut ResourceGuard,
) -> Result<Option<PatternPlan>, SvgError> {
    let Some(meta) = defs.resolve_pattern_meta(doc, node, budget)? else {
        return Ok(None);
    };
    let bw = bbox[2] - bbox[0];
    let bh = bbox[3] - bbox[1];
    let (rx, ry, rw, rh) = match meta.units {
        Units::ObjectBoundingBox => {
            if bw <= 0.0 || bh <= 0.0 {
                return Ok(None);
            }
            (
                bbox[0] + meta.x.resolve(bw, font_size),
                bbox[1] + meta.y.resolve(bh, font_size),
                meta.w.resolve(bw, font_size),
                meta.h.resolve(bh, font_size),
            )
        }
        Units::UserSpaceOnUse => (
            meta.x.resolve(vp[0], font_size),
            meta.y.resolve(vp[1], font_size),
            meta.w.resolve(vp[0], font_size),
            meta.h.resolve(vp[1], font_size),
        ),
    };
    if !rw.is_finite() || !rh.is_finite() || rw <= 0.0 || rh <= 0.0 {
        return Ok(None);
    }

    let content_tf = if let Some(vb) = meta.view_box {
        view_box_transform(vb, 0.0, 0.0, rw, rh, meta.par)
    } else if meta.content_units == Units::ObjectBoundingBox {
        Transform::new(bw, 0.0, 0.0, bh, 0.0, 0.0)
    } else {
        Transform::IDENTITY
    };

    let mut cmds = Vec::new();
    super::walk::walk_iterative(
        doc,
        sheet,
        defs,
        meta.content_node,
        true,
        content_tf,
        [rw, rh],
        InheritedStyle::root(current_color),
        sub_depth,
        options,
        budget,
        guard,
        &mut cmds,
    )?;

    Ok(Some(PatternPlan {
        tile_rect: [rx, ry, rw, rh],
        pattern_tf: meta.transform,
        cmds,
    }))
}

#[allow(clippy::too_many_arguments)]
pub(super) fn build_clip_plan(
    doc: &XmlDoc,
    defs: &DefsTable,
    clip_id: &str,
    owner_ctm: Transform,
    owner_bbox: Option<[f32; 4]>,
    vp: [f32; 2],
    font_size: f32,
    budget: &mut CompileBudget,
    guard: &mut ResourceGuard,
) -> Result<Option<ClipPlan>, SvgError> {
    let Some(cnode) = defs.get(clip_id) else {
        return Ok(None);
    };
    if !matches!(doc.element_tag(cnode), Some((NsKind::Svg, "clipPath"))) {
        return Ok(None);
    }
    budget.charge_resource_ref(1)?;
    if !guard.enter(cnode, budget)? {
        return Ok(None);
    }

    let units = Units::parse(doc.attr(cnode, "clipPathUnits"), Units::UserSpaceOnUse);
    let clip_tf = doc
        .attr(cnode, "transform")
        .map(parse_transform)
        .unwrap_or(Transform::IDENTITY);

    let mut shapes = Vec::new();
    let mut stack: Vec<(NodeId, Transform, usize)> = Vec::new();
    let children: Vec<NodeId> = doc.children(cnode).collect();
    for cid in children.into_iter().rev() {
        stack.push((cid, Transform::IDENTITY, 0));
    }
    while let Some((nid, cur_tf, depth)) = stack.pop() {
        if depth > budget.max_xml_depth {
            guard.exit();
            return Err(SvgError::new("SVG clipPath nesting is too deep"));
        }
        let Some((NsKind::Svg, tag)) = doc.element_tag(nid) else {
            continue;
        };
        let mut ntf = cur_tf;
        if let Some(ts) = doc.attr(nid, "transform") {
            ntf = concat_tf(ntf, parse_transform(ts));
        }
        if tag == "use" {
            if let Some(href) = doc.href(nid)
                && let Some(tid) = href.trim().strip_prefix('#')
                && let Some(target) = defs.get(tid)
            {
                let ux = doc
                    .attr(nid, "x")
                    .and_then(Length::parse)
                    .map_or(0.0, |l| l.resolve(vp[0], font_size));
                let uy = doc
                    .attr(nid, "y")
                    .and_then(Length::parse)
                    .map_or(0.0, |l| l.resolve(vp[1], font_size));
                stack.push((
                    target,
                    concat_tf(ntf, Transform::new(1.0, 0.0, 0.0, 1.0, ux, uy)),
                    depth + 1,
                ));
            }
            continue;
        }
        if let Some(p) = build_shape(doc, nid, tag, vp, font_size) {
            let rule = match doc.attr(nid, "clip-rule").map(str::trim) {
                Some("evenodd") => crate::aaa::Rule::EvenOdd,
                _ => crate::aaa::Rule::NonZero,
            };
            shapes.push(ClipShape {
                path: p,
                ctm: ntf,
                rule,
            });
        }
    }

    let parent_clip_id = doc.attr(cnode, "clip-path").and_then(parse_url_ref);
    let parent_clip = match parent_clip_id {
        Some(pid) => build_clip_plan(
            doc, defs, pid, owner_ctm, owner_bbox, vp, font_size, budget, guard,
        )?
        .map(Box::new),
        None => None,
    };
    guard.exit();

    Ok(Some(ClipPlan {
        shapes,
        units,
        clip_tf,
        owner_ctm,
        owner_bbox,
        parent_clip,
    }))
}

#[allow(clippy::too_many_arguments)]
pub(super) fn build_mask_plan(
    doc: &XmlDoc,
    sheet: &Stylesheet,
    defs: &DefsTable,
    mask_id: &str,
    owner_ctm: Transform,
    owner_bbox: Option<[f32; 4]>,
    vp: [f32; 2],
    font_size: f32,
    current_color: [u8; 4],
    sub_depth: usize,
    options: &SvgOptions,
    budget: &mut CompileBudget,
    guard: &mut ResourceGuard,
) -> Result<Option<MaskPlan>, SvgError> {
    let Some(mnode) = defs.get(mask_id) else {
        return Ok(None);
    };
    if !matches!(doc.element_tag(mnode), Some((NsKind::Svg, "mask"))) {
        return Ok(None);
    }
    budget.charge_resource_ref(1)?;
    if !guard.enter(mnode, budget)? {
        return Ok(None);
    }

    let anc = ancestor_chain(doc, mnode);
    let mprops = sheet.resolve_props(doc, &anc, budget)?;
    let mask_type = match mprops.get("mask-type").map(|s| s.trim()) {
        Some(s) if s.eq_ignore_ascii_case("alpha") => MaskType::Alpha,
        _ => MaskType::Luminance,
    };
    let mask_units = Units::parse(doc.attr(mnode, "maskUnits"), Units::ObjectBoundingBox);
    let content_units = Units::parse(doc.attr(mnode, "maskContentUnits"), Units::UserSpaceOnUse);

    let mx = doc.attr(mnode, "x").and_then(Length::parse);
    let my = doc.attr(mnode, "y").and_then(Length::parse);
    let mw = doc.attr(mnode, "width").and_then(Length::parse);
    let mh = doc.attr(mnode, "height").and_then(Length::parse);

    let rect_user = match (mask_units, owner_bbox) {
        (Units::ObjectBoundingBox, Some(b)) => {
            let bw = b[2] - b[0];
            let bh = b[3] - b[1];
            let rx = mx.unwrap_or(Length::Percent(-0.1)).resolve(bw, font_size);
            let ry = my.unwrap_or(Length::Percent(-0.1)).resolve(bh, font_size);
            let rw = mw.unwrap_or(Length::Percent(1.2)).resolve(bw, font_size);
            let rh = mh.unwrap_or(Length::Percent(1.2)).resolve(bh, font_size);
            Some([b[0] + rx, b[1] + ry, rw, rh])
        }
        (Units::UserSpaceOnUse, _) => {
            let rx = mx.unwrap_or(Length::Percent(-0.1)).resolve(vp[0], font_size);
            let ry = my.unwrap_or(Length::Percent(-0.1)).resolve(vp[1], font_size);
            let rw = mw.unwrap_or(Length::Percent(1.2)).resolve(vp[0], font_size);
            let rh = mh.unwrap_or(Length::Percent(1.2)).resolve(vp[1], font_size);
            Some([rx, ry, rw, rh])
        }
        _ => None,
    };

    let content_ctm = match (content_units, owner_bbox) {
        (Units::ObjectBoundingBox, Some(b)) => concat_tf(owner_ctm, bbox_to_user_tf(b, Transform::IDENTITY)),
        _ => owner_ctm,
    };

    let mut cmds = Vec::new();
    let res = super::walk::walk_iterative(
        doc,
        sheet,
        defs,
        mnode,
        true,
        content_ctm,
        vp,
        InheritedStyle::root(current_color),
        sub_depth,
        options,
        budget,
        guard,
        &mut cmds,
    );
    let parent_mask_id = mprops.get("mask").and_then(|s| parse_url_ref(s));
    let parent_mask = if res.is_ok() {
        match parent_mask_id {
            Some(pid) => build_mask_plan(
                doc,
                sheet,
                defs,
                pid,
                owner_ctm,
                owner_bbox,
                vp,
                font_size,
                current_color,
                sub_depth,
                options,
                budget,
                guard,
            )?
            .map(Box::new),
            None => None,
        }
    } else {
        None
    };
    guard.exit();
    res?;

    Ok(Some(MaskPlan {
        mask_type,
        rect_user,
        owner_ctm,
        cmds,
        parent_mask,
    }))
}

pub(super) fn charge_text_subtree_budgets(
    doc: &XmlDoc,
    defs: &DefsTable,
    root: NodeId,
    budget: &mut CompileBudget,
) -> Result<(), SvgError> {
    let mut stack = vec![root];
    while let Some(id) = stack.pop() {
        match &doc.node(id).kind {
            crate::xml::NodeKind::Text(t) => {
                budget.charge_text_bytes(t.len())?;
            }
            crate::xml::NodeKind::Element { ns, tag, .. } => {
                if *ns == NsKind::Svg && tag.as_ref() == "tref" {
                    let bytes = if let Some(href) = doc.href(id)
                        && let Some(tid) = href.trim().strip_prefix('#')
                        && let Some(target) = defs.get(tid)
                    {
                        doc.collect_text(target, budget.max_tref_bytes)?.len()
                    } else {
                        0
                    };
                    budget.charge_tref(bytes)?;
                }
                for child in doc.children(id) {
                    stack.push(child);
                }
            }
        }
    }
    Ok(())
}

pub(super) fn transform_cmds_into(cmds: Vec<DrawCmd>, prefix_tf: Transform, out: &mut Vec<DrawCmd>) {
    for mut cmd in cmds {
        match &mut cmd {
            DrawCmd::DrawPath { ctm, .. } => {
                *ctm = concat_tf(prefix_tf, *ctm);
            }
            DrawCmd::DrawImage { ctm, .. } => {
                *ctm = concat_tf(prefix_tf, *ctm);
            }
            DrawCmd::PushLayer {
                rect_clip,
                clip,
                mask,
                filter,
                layer_bbox_root,
                ..
            } => {
                if let Some((_, ref mut rtf)) = *rect_clip {
                    *rtf = concat_tf(prefix_tf, *rtf);
                }
                if let Some(ref mut c) = *clip {
                    c.owner_ctm = concat_tf(prefix_tf, c.owner_ctm);
                }
                if let Some(ref mut m) = *mask {
                    m.owner_ctm = concat_tf(prefix_tf, m.owner_ctm);
                    let moved = std::mem::take(&mut m.cmds);
                    transform_cmds_into(moved, prefix_tf, &mut m.cmds);
                }
                if let Some(ref mut f) = *filter {
                    f.owner_ctm = concat_tf(prefix_tf, f.owner_ctm);
                }
                if let Some(b) = *layer_bbox_root {
                    *layer_bbox_root = Some(transform_rect_aabb(prefix_tf, b));
                }
            }
            DrawCmd::PopLayer => {}
        }
        out.push(cmd);
    }
}

pub(super) fn record_bbox(layers: &mut [PendingLayer], ctm: Transform, local_bbox: [f32; 4]) {
    if !local_bbox.iter().all(|v| v.is_finite()) {
        return;
    }
    let root_b = transform_rect_aabb(ctm, local_bbox);
    if !root_b.iter().all(|v| v.is_finite()) {
        return;
    }
    for layer in layers.iter_mut() {
        union_bbox(&mut layer.bbox_root, root_b);
        // Approximate local bbox inside this layer by mapping `root_b` back through `invert(layer.owner_ctm)`.
        let lb = super::shapes::invert_tf(layer.owner_ctm)
            .map(|inv| transform_rect_aabb(inv, root_b))
            .unwrap_or(root_b);
        union_bbox(&mut layer.bbox_local, lb);
    }
}

pub(super) fn union_bbox(dst: &mut Option<[f32; 4]>, add: [f32; 4]) {
    match dst {
        Some(b) => {
            b[0] = b[0].min(add[0]);
            b[1] = b[1].min(add[1]);
            b[2] = b[2].max(add[2]);
            b[3] = b[3].max(add[3]);
        }
        None => *dst = Some(add),
    }
}

pub(super) fn is_non_rendering_tag(tag: &str) -> bool {
    matches!(
        tag,
        "defs"
            | "clipPath"
            | "mask"
            | "pattern"
            | "marker"
            | "filter"
            | "linearGradient"
            | "radialGradient"
            | "stop"
            | "symbol"
            | "style"
            | "title"
            | "desc"
            | "metadata"
            | "script"
    )
}
