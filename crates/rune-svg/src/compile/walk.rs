//! Pass 2: strictly iterative (`Vec<WalkFrame>`) SVG tree compiler with zero call-stack recursion.

use zeno::Transform;

use crate::css::Stylesheet;
use crate::limits::{CompileBudget, SvgError, SvgOptions};
use crate::xml::{
    Length, NodeId, NsKind, PreserveAspectRatio, XmlDoc, parse_view_box, view_box_transform,
};

use super::defs::{DefsTable, ancestor_chain};
use super::image::{ResolvedImage, resolve_image_href};
use super::resources::{
    ResourceGuard, build_clip_plan, build_mask_plan, charge_text_subtree_budgets,
    emit_shape, is_non_rendering_tag, record_bbox, transform_cmds_into, union_bbox,
};
#[cfg(feature = "text")]
use super::resources::resolve_paint_value;
use super::shapes::{build_shape, concat_tf, parse_transform, transform_rect_aabb};
use super::style::{InheritedStyle, LocalProps};
use super::{DrawCmd, compile_svg_at_depth};
#[cfg(feature = "text")]
use super::{FillStyle, StrokeStyle};

/// Pending isolated layer metadata finalized on `WalkFrame::ExitLayer`.
pub(super) struct PendingLayer {
    push_cmd_idx: usize,
    pub(super) owner_ctm: Transform,
    vp: [f32; 2],
    font_size: f32,
    current_color: [u8; 4],
    clip_id: Option<Box<str>>,
    mask_id: Option<Box<str>>,
    filter_raw: Option<Box<str>>,
    pub(super) bbox_root: Option<[f32; 4]>,
    pub(super) bbox_local: Option<[f32; 4]>,
}

/// Explicit heap worklist frame (eliminates all Rust call-stack recursion during tree walk).
enum WalkFrame {
    Enter {
        node: NodeId,
        ctm: Transform,
        vp: [f32; 2],
        style: InheritedStyle,
        parent_local: Option<LocalProps>,
        xml_depth: usize,
        /// Extra `<use>` node popped from `use_cycle` on exit if `Some`.
        use_target: Option<NodeId>,
        /// True when walking the root of a referenced element (`<use>` target, `<mask>` child, etc.)
        /// so non-rendering wrappers like `<symbol>` render when targeted by `<use>`.
        is_use_root: bool,
    },
    ExitElement {
        pop_ancestor: bool,
        pop_use_cycle: bool,
        finish_layer: bool,
    },
}

/// Compiles the full tree rooted at `root_node` iteratively into flat [`DrawCmd`]s.
pub(crate) fn compile_tree(
    doc: &XmlDoc,
    sheet: &Stylesheet,
    defs: &DefsTable,
    root_node: NodeId,
    initial_ctm: Transform,
    initial_vp: [f32; 2],
    sub_depth: usize,
    options: &SvgOptions,
    budget: &mut CompileBudget,
) -> Result<Vec<DrawCmd>, SvgError> {
    let mut guard = ResourceGuard::new();
    let mut cmds = Vec::new();
    walk_iterative(
        doc,
        sheet,
        defs,
        root_node,
        true,
        initial_ctm,
        initial_vp,
        InheritedStyle::root(options.current_color),
        sub_depth,
        options,
        budget,
        &mut guard,
        &mut cmds,
    )?;
    Ok(cmds)
}

/// Compiles a single referenced element (e.g. `<feImage href="#id">`) iteratively.
pub(crate) fn compile_single_element(
    doc: &XmlDoc,
    sheet: &Stylesheet,
    defs: &DefsTable,
    target: NodeId,
    initial_ctm: Transform,
    initial_vp: [f32; 2],
    sub_depth: usize,
    options: &SvgOptions,
    budget: &mut CompileBudget,
) -> Result<Vec<DrawCmd>, SvgError> {
    let mut guard = ResourceGuard::new();
    let mut cmds = Vec::new();
    walk_iterative(
        doc,
        sheet,
        defs,
        target,
        false,
        initial_ctm,
        initial_vp,
        InheritedStyle::root(options.current_color),
        sub_depth,
        options,
        budget,
        &mut guard,
        &mut cmds,
    )?;
    Ok(cmds)
}

#[allow(clippy::too_many_arguments)]
pub(super) fn walk_iterative(
    doc: &XmlDoc,
    sheet: &Stylesheet,
    defs: &DefsTable,
    start_node: NodeId,
    walk_children_of_start: bool,
    initial_ctm: Transform,
    initial_vp: [f32; 2],
    initial_style: InheritedStyle,
    sub_depth: usize,
    options: &SvgOptions,
    budget: &mut CompileBudget,
    guard: &mut ResourceGuard,
    out_cmds: &mut Vec<DrawCmd>,
) -> Result<(), SvgError> {
    let mut stack: Vec<WalkFrame> = Vec::with_capacity(64);
    let mut ancestors: Vec<NodeId> = ancestor_chain(doc, start_node);
    let mut use_cycle: Vec<NodeId> = Vec::new();
    let mut layer_stack: Vec<PendingLayer> = Vec::new();

    if walk_children_of_start {
        // Resolve style on `start_node` itself (e.g. root `<svg fill="red">`), then push its children.
        let mut root_style = initial_style;
        if doc.xml_attr(start_node, "space") == Some("preserve") {
            root_style.xml_space_preserve = true;
        }
        let root_props = sheet.resolve_props(doc, &ancestors, budget)?;
        let root_local = root_style.apply_props(&root_props, None, initial_vp);
        if root_local.display_none {
            return Ok(());
        }
        let children: Vec<NodeId> = doc.children(start_node).collect();
        for cid in children.into_iter().rev() {
            stack.push(WalkFrame::Enter {
                node: cid,
                ctm: initial_ctm,
                vp: initial_vp,
                style: root_style.clone(),
                parent_local: Some(root_local.clone()),
                xml_depth: 1,
                use_target: None,
                is_use_root: false,
            });
        }
    } else {
        // Pop `start_node` itself from `ancestors` since `Enter` will push it.
        ancestors.pop();
        stack.push(WalkFrame::Enter {
            node: start_node,
            ctm: initial_ctm,
            vp: initial_vp,
            style: initial_style,
            parent_local: None,
            xml_depth: 1,
            use_target: None,
            is_use_root: true,
        });
    }

    while let Some(frame) = stack.pop() {
        match frame {
            WalkFrame::ExitElement {
                pop_ancestor,
                pop_use_cycle,
                finish_layer,
            } => {
                if pop_ancestor {
                    ancestors.pop();
                }
                if pop_use_cycle {
                    use_cycle.pop();
                }
                if finish_layer
                    && let Some(layer) = layer_stack.pop()
                {
                    let clip = match layer.clip_id.as_deref() {
                        Some(id) => build_clip_plan(
                            doc,
                            defs,
                            id,
                            layer.owner_ctm,
                            layer.bbox_local,
                            layer.vp,
                            layer.font_size,
                            budget,
                            guard,
                        )?,
                        None => None,
                    };
                    let mask = match layer.mask_id.as_deref() {
                        Some(id) => build_mask_plan(
                            doc,
                            sheet,
                            defs,
                            id,
                            layer.owner_ctm,
                            layer.bbox_local,
                            layer.vp,
                            layer.font_size,
                            layer.current_color,
                            sub_depth,
                            options,
                            budget,
                            guard,
                        )?,
                        None => None,
                    };
                    let filter = match layer.filter_raw.as_deref() {
                        Some(raw) => crate::filter::parse::parse_filter_attr(
                            raw,
                            doc,
                            sheet,
                            defs,
                            layer.owner_ctm,
                            layer.bbox_local,
                            layer.vp,
                            layer.font_size,
                            layer.current_color,
                            sub_depth,
                            options,
                            budget,
                        )?,
                        None => None,
                    };

                    if let DrawCmd::PushLayer {
                        clip: ref mut c_slot,
                        mask: ref mut m_slot,
                        filter: ref mut f_slot,
                        layer_bbox_root: ref mut b_slot,
                        ..
                    } = out_cmds[layer.push_cmd_idx]
                    {
                        *c_slot = clip.map(Box::new);
                        *m_slot = mask.map(Box::new);
                        *f_slot = filter.map(Box::new);
                        *b_slot = layer.bbox_root;
                    }
                    out_cmds.push(DrawCmd::PopLayer);

                    // Propagate this layer's bbox up to parent layer if any.
                    if let (Some(parent), Some(child_b)) = (layer_stack.last_mut(), layer.bbox_root) {
                        union_bbox(&mut parent.bbox_root, child_b);
                    }
                }
            }
            WalkFrame::Enter {
                node,
                mut ctm,
                mut vp,
                mut style,
                parent_local,
                xml_depth,
                use_target,
                is_use_root,
            } => {
                let Some((NsKind::Svg, tag)) = doc.element_tag(node) else {
                    continue;
                };
                if is_non_rendering_tag(tag) && !(is_use_root && tag == "symbol") {
                    continue;
                }
                let is_container = matches!(tag, "g" | "a" | "svg" | "symbol" | "switch" | "use");
                let depth_limit = if is_container {
                    budget.max_xml_depth
                } else {
                    budget.max_xml_depth + 1
                };
                if xml_depth > depth_limit {
                    return Err(SvgError::new(format!(
                        "SVG exceeds maximum nesting depth of {}",
                        budget.max_xml_depth
                    )));
                }
                budget.charge_nodes(1)?;

                ancestors.push(node);
                if let Some(t) = use_target {
                    use_cycle.push(t);
                }

                if let Some(sp) = doc.xml_attr(node, "space") {
                    style.xml_space_preserve = sp == "preserve";
                }
                let props = sheet.resolve_props(doc, &ancestors, budget)?;
                let local = style.apply_props(&props, parent_local.as_ref(), vp);
                if local.display_none {
                    ancestors.pop();
                    if use_target.is_some() {
                        use_cycle.pop();
                    }
                    continue;
                }

                if let Some(tf_str) = doc.attr(node, "transform") {
                    let t = parse_transform(tf_str);
                    ctm = concat_tf(ctm, t);
                }

                // Nested `<svg>` viewport & overflow clip.
                let mut rect_clip: Option<([f32; 4], Transform)> = None;
                if tag == "svg" {
                    let sx = doc
                        .attr(node, "x")
                        .and_then(Length::parse)
                        .map_or(0.0, |l| l.resolve(vp[0], style.font_size));
                    let sy = doc
                        .attr(node, "y")
                        .and_then(Length::parse)
                        .map_or(0.0, |l| l.resolve(vp[1], style.font_size));
                    let sw = doc
                        .attr(node, "width")
                        .and_then(Length::parse)
                        .map_or(vp[0], |l| l.resolve(vp[0], style.font_size));
                    let sh = doc
                        .attr(node, "height")
                        .and_then(Length::parse)
                        .map_or(vp[1], |l| l.resolve(vp[1], style.font_size));
                    if sw <= 0.0 || sh <= 0.0 || !sw.is_finite() || !sh.is_finite() {
                        ancestors.pop();
                        if use_target.is_some() {
                            use_cycle.pop();
                        }
                        continue;
                    }
                    ctm = concat_tf(ctm, Transform::new(1.0, 0.0, 0.0, 1.0, sx, sy));
                    let overflow_visible = props
                        .get("overflow")
                        .is_some_and(|v| v.trim() == "visible");
                    if !overflow_visible {
                        rect_clip = Some(([0.0, 0.0, sw, sh], ctm));
                    }
                    if let Some(vb) = doc.attr(node, "viewBox").and_then(parse_view_box) {
                        let par = doc
                            .attr(node, "preserveAspectRatio")
                            .map(PreserveAspectRatio::parse)
                            .unwrap_or_default();
                        let vbt = view_box_transform(vb, 0.0, 0.0, sw, sh, par);
                        ctm = concat_tf(ctm, vbt);
                        vp = [vb.w, vb.h];
                    } else {
                        vp = [sw, sh];
                    }
                }

                // Determine whether this element requires an isolated compositing layer.
                let needs_layer = local.opacity < 1.0
                    || local.blend_mode != crate::blit::pixmap::BlendMode::Normal
                    || local.clip_path_id.is_some()
                    || local.mask_id.is_some()
                    || local.filter_raw.is_some()
                    || rect_clip.is_some();

                if needs_layer {
                    let push_cmd_idx = out_cmds.len();
                    out_cmds.push(DrawCmd::PushLayer {
                        opacity: local.opacity,
                        blend_mode: local.blend_mode,
                        rect_clip,
                        clip: None,
                        mask: None,
                        filter: None,
                        layer_bbox_root: None,
                    });
                    layer_stack.push(PendingLayer {
                        push_cmd_idx,
                        owner_ctm: ctm,
                        vp,
                        font_size: style.font_size,
                        current_color: style.color,
                        clip_id: local.clip_path_id.clone(),
                        mask_id: local.mask_id.clone(),
                        filter_raw: local.filter_raw.clone(),
                        bbox_root: None,
                        bbox_local: None,
                    });
                }

                // Always push matching ExitElement BEFORE children/leaf work so LIFO matches Enter.
                stack.push(WalkFrame::ExitElement {
                    pop_ancestor: true,
                    pop_use_cycle: use_target.is_some(),
                    finish_layer: needs_layer,
                });

                match tag {
                    "g" | "a" | "svg" | "symbol" => {
                        let children: Vec<NodeId> = doc.children(node).collect();
                        for cid in children.into_iter().rev() {
                            stack.push(WalkFrame::Enter {
                                node: cid,
                                ctm,
                                vp,
                                style: style.clone(),
                                parent_local: Some(local.clone()),
                                xml_depth: xml_depth + 1,
                                use_target: None,
                                is_use_root: false,
                            });
                        }
                    }
                    "switch" => {
                        // Render first SVG element child of `<switch>`.
                        if let Some(first) = doc
                            .children(node)
                            .find(|&c| doc.is_svg_element(c))
                        {
                            stack.push(WalkFrame::Enter {
                                node: first,
                                ctm,
                                vp,
                                style,
                                parent_local: Some(local),
                                xml_depth: xml_depth + 1,
                                use_target: None,
                                is_use_root: false,
                            });
                        }
                    }
                    "use" => {
                        if let Some(href) = doc.href(node)
                            && let Some(target_id) = href.trim().strip_prefix('#')
                            && let Some(target) = defs.get(target_id)
                            && !use_cycle.contains(&target)
                        {
                            let ux = doc
                                .attr(node, "x")
                                .and_then(Length::parse)
                                .map_or(0.0, |l| l.resolve(vp[0], style.font_size));
                            let uy = doc
                                .attr(node, "y")
                                .and_then(Length::parse)
                                .map_or(0.0, |l| l.resolve(vp[1], style.font_size));
                            let mut use_ctm = concat_tf(ctm, Transform::new(1.0, 0.0, 0.0, 1.0, ux, uy));
                            let mut use_vp = vp;

                            if matches!(doc.element_tag(target), Some((NsKind::Svg, "symbol"))) {
                                let uw = doc
                                    .attr(node, "width")
                                    .and_then(Length::parse)
                                    .map_or(vp[0], |l| l.resolve(vp[0], style.font_size));
                                let uh = doc
                                    .attr(node, "height")
                                    .and_then(Length::parse)
                                    .map_or(vp[1], |l| l.resolve(vp[1], style.font_size));
                                if let Some(vb) = doc.attr(target, "viewBox").and_then(parse_view_box) {
                                    let par = doc
                                        .attr(target, "preserveAspectRatio")
                                        .map(PreserveAspectRatio::parse)
                                        .unwrap_or_default();
                                    use_ctm = concat_tf(
                                        use_ctm,
                                        view_box_transform(vb, 0.0, 0.0, uw, uh, par),
                                    );
                                    use_vp = [vb.w, vb.h];
                                }
                            }

                            stack.push(WalkFrame::Enter {
                                node: target,
                                ctm: use_ctm,
                                vp: use_vp,
                                style,
                                parent_local: Some(local),
                                xml_depth: xml_depth + 1,
                                use_target: Some(target),
                                is_use_root: true,
                            });
                        }
                    }
                    "path" | "rect" | "circle" | "ellipse" | "line" | "polyline" | "polygon" => {
                        if let Some(path) = build_shape(doc, node, tag, vp, style.font_size) {
                            emit_shape(
                                doc,
                                sheet,
                                defs,
                                path,
                                ctm,
                                vp,
                                &style,
                                &local,
                                sub_depth,
                                options,
                                budget,
                                guard,
                                out_cmds,
                                &mut layer_stack,
                            )?;
                        }
                    }
                    "image" => {
                        if style.visible
                            && let Some(href) = doc.href(node)
                            && let Some(resolved) = resolve_image_href(href, sub_depth, options, budget)?
                        {
                            let ix = doc
                                .attr(node, "x")
                                .and_then(Length::parse)
                                .map_or(0.0, |l| l.resolve(vp[0], style.font_size));
                            let iy = doc
                                .attr(node, "y")
                                .and_then(Length::parse)
                                .map_or(0.0, |l| l.resolve(vp[1], style.font_size));
                            let iw_opt = doc
                                .attr(node, "width")
                                .and_then(Length::parse)
                                .map(|l| l.resolve(vp[0], style.font_size));
                            let ih_opt = doc
                                .attr(node, "height")
                                .and_then(Length::parse)
                                .map(|l| l.resolve(vp[1], style.font_size));
                            let par = doc
                                .attr(node, "preserveAspectRatio")
                                .map(PreserveAspectRatio::parse)
                                .unwrap_or_default();

                            match resolved {
                                ResolvedImage::Raster(pm) => {
                                    let iw = iw_opt.unwrap_or(pm.width() as f32);
                                    let ih = ih_opt.unwrap_or(pm.height() as f32);
                                    if iw > 0.0 && ih > 0.0 {
                                        record_bbox(&mut layer_stack, ctm, [ix, iy, ix + iw, iy + ih]);
                                        out_cmds.push(DrawCmd::DrawImage {
                                            pixmap: pm,
                                            dst_rect: [ix, iy, iw, ih],
                                            ctm,
                                            opacity: 1.0,
                                            par,
                                        });
                                    }
                                }
                                ResolvedImage::SubSvg(sub_bytes) => {
                                    let mut sub_budget = budget.for_sub_svg();
                                    let sub = compile_svg_at_depth(
                                        &sub_bytes,
                                        sub_depth + 1,
                                        options,
                                        &mut sub_budget,
                                    )?;
                                    budget.nodes_used += sub_budget.nodes_used;
                                    budget.resource_refs_used += sub_budget.resource_refs_used;
                                    budget.tref_count_used += sub_budget.tref_count_used;
                                    budget.tref_bytes_used += sub_budget.tref_bytes_used;
                                    budget.text_bytes_used += sub_budget.text_bytes_used;
                                    budget.css_match_work_used += sub_budget.css_match_work_used;
                                    budget.sub_svg_count_used = sub_budget.sub_svg_count_used;

                                    let [sw, sh] = sub.intrinsic;
                                    let iw = iw_opt.unwrap_or(sw);
                                    let ih = ih_opt.unwrap_or(sh);
                                    if iw > 0.0 && ih > 0.0 {
                                        let vb = crate::xml::ViewBox {
                                            x: 0.0,
                                            y: 0.0,
                                            w: sw,
                                            h: sh,
                                        };
                                        let fit_tf = view_box_transform(vb, ix, iy, iw, ih, par);
                                        let sub_ctm = concat_tf(concat_tf(ctm, fit_tf), sub.root_vb_tf);
                                        record_bbox(&mut layer_stack, ctm, [ix, iy, ix + iw, iy + ih]);
                                        out_cmds.push(DrawCmd::PushLayer {
                                            opacity: 1.0,
                                            blend_mode: crate::blit::pixmap::BlendMode::Normal,
                                            rect_clip: Some(([ix, iy, ix + iw, iy + ih], ctm)),
                                            clip: None,
                                            mask: None,
                                            filter: None,
                                            layer_bbox_root: Some(transform_rect_aabb(
                                                ctm,
                                                [ix, iy, ix + iw, iy + ih],
                                            )),
                                        });
                                        transform_cmds_into(sub.cmds, sub_ctm, out_cmds);
                                        out_cmds.push(DrawCmd::PopLayer);
                                    }
                                }
                                ResolvedImage::SkippedRaster => {}
                            }
                        }
                    }
                    "text" | "foreignObject" => {
                        // Always enforce text & `<tref>` budgets even when `text` feature is off.
                        charge_text_subtree_budgets(doc, defs, node, budget)?;
                        #[cfg(feature = "text")]
                        if style.visible
                            && let Some(ref fonts) = options.fonts
                        {
                            let glyphs = crate::text::layout::compile_text_element(
                                doc,
                                sheet,
                                defs,
                                node,
                                &ancestors,
                                &style,
                                vp,
                                fonts,
                                budget,
                            )?;
                            for gp in glyphs {
                                let pb = gp.path.bounds();
                                let bbox = [pb.left(), pb.top(), pb.right(), pb.bottom()];
                                let fill = resolve_paint_value(
                                    &gp.style.fill,
                                    doc,
                                    sheet,
                                    defs,
                                    bbox,
                                    gp.style.color,
                                    vp,
                                    gp.style.font_size,
                                    sub_depth,
                                    options,
                                    budget,
                                    guard,
                                )?
                                .map(|paint| FillStyle {
                                    paint,
                                    opacity: gp.style.fill_opacity,
                                    rule: gp.style.fill_rule,
                                });
                                let stroke = if gp.style.stroke_width > 0.0 {
                                    resolve_paint_value(
                                        &gp.style.stroke,
                                        doc,
                                        sheet,
                                        defs,
                                        bbox,
                                        gp.style.color,
                                        vp,
                                        gp.style.font_size,
                                        sub_depth,
                                        options,
                                        budget,
                                        guard,
                                    )?
                                    .map(|paint| StrokeStyle {
                                        paint,
                                        opacity: gp.style.stroke_opacity,
                                        width: gp.style.stroke_width,
                                        cap: gp.style.stroke_linecap,
                                        join: gp.style.stroke_linejoin,
                                        miter_limit: gp.style.stroke_miterlimit,
                                        dasharray: gp.style.stroke_dasharray.clone(),
                                        dashoffset: gp.style.stroke_dashoffset,
                                        non_scaling: local.non_scaling_stroke,
                                    })
                                } else {
                                    None
                                };
                                if fill.is_some() || stroke.is_some() {
                                    record_bbox(&mut layer_stack, ctm, bbox);
                                    out_cmds.push(DrawCmd::DrawPath {
                                        path: gp.path,
                                        ctm,
                                        fill,
                                        stroke,
                                        stroke_first: gp.style.paint_order_stroke_first,
                                        crisp_edges: gp.style.crisp_edges,
                                        object_bbox: bbox,
                                    });
                                }
                            }
                        }
                    }
                    _ => {}
                }
            }
        }
    }

    Ok(())
}
