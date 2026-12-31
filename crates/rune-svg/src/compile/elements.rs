//! Element dispatch, shape/marker/pattern enqueueing, and sub-SVG scheduling for `CompileEngine`.

use std::rc::Rc;

use crate::geom::Transform;

use crate::css::PropId;
use crate::filter::parse::PendingFeImage;
use crate::limits::{CompileBudget, SvgError, SvgOptions};
use crate::path_stroke::PathBuf;
use crate::xml::{
    Length, NodeId, NsKind, PreserveAspectRatio, ViewBox, parse_view_box, view_box_transform,
};

use super::defs::ancestor_chain;
use super::image::{ResolvedImage, resolve_image_href};
use super::marker::{MarkerPos, marker_transform, path_marker_placements};
use super::resources::{
    PendingPattern, charge_text_subtree_budgets, is_non_rendering_tag, record_bbox,
    resolve_paint_nonrecursive,
};
#[cfg(not(feature = "animated"))]
use super::shapes::parse_transform;
use super::shapes::{build_shape, concat_tf, transform_rect_aabb};
use super::style::{InheritedStyle, LocalProps, SvgTag};
use super::walk::{ChildCtx, CompileEngine, PendingLayer, WalkTask};
use super::{DrawCmd, FillStyle, StrokeStyle};

#[inline]
fn is_finite_rect(x: f32, y: f32, w: f32, h: f32) -> bool {
    x.is_finite() && y.is_finite() && w.is_finite() && h.is_finite() && (x + w).is_finite() && (y + h).is_finite() && w > 0.0 && h > 0.0
}

#[inline]
fn tf_is_finite(t: Transform) -> bool {
    [t.xx, t.xy, t.yx, t.yy, t.x, t.y].iter().all(|v| v.is_finite())
}

impl CompileEngine {
    #[allow(clippy::too_many_arguments)]
    pub(super) fn enter_element(
        &mut self,
        doc_idx: usize,
        node: NodeId,
        mut ctm: Transform,
        mut vp: [f32; 2],
        mut style: Rc<InheritedStyle>,
        parent_local: Option<Rc<LocalProps>>,
        xml_depth: usize,
        sub_depth: usize,
        use_target: Option<NodeId>,
        is_use_root: bool,
        options: &SvgOptions,
        budget: &mut CompileBudget,
    ) -> Result<(), SvgError> {
        let tag = match self.docs[doc_idx].doc.element_tag(node) {
            Some((NsKind::Svg, t)) => {
                if is_non_rendering_tag(t) && !(is_use_root && t == "symbol") {
                    return Ok(());
                }
                SvgTag::from_name(t)
            }
            _ => return Ok(()),
        };
        let is_container = matches!(
            tag,
            SvgTag::G | SvgTag::A | SvgTag::Svg | SvgTag::Symbol | SvgTag::Switch | SvgTag::Use
        );
        let max_depth = if sub_depth == 0 {
            budget.max_xml_depth
        } else {
            crate::limits::MAX_SUB_SVG_XML_DEPTH.min(budget.max_xml_depth)
        };
        let depth_limit = if is_container { max_depth } else { max_depth + 1 };
        if xml_depth > depth_limit {
            return Err(SvgError::new(format!(
                "SVG exceeds maximum nesting depth of {max_depth}"
            )));
        }
        budget.charge_nodes(1)?;

        self.ancestors.push(node);
        if let Some(t) = use_target {
            self.use_cycle.push(t);
        }

        if let Some(sp) = self.docs[doc_idx].doc.xml_attr(node, "space") {
            let preserve = sp == "preserve";
            if style.xml_space_preserve != preserve {
                Rc::make_mut(&mut style).xml_space_preserve = preserve;
            }
        }
        let props = self.docs[doc_idx].sheet.resolve_props_with(
            &self.docs[doc_idx].doc,
            &self.ancestors,
            budget,
            std::mem::take(&mut self.css_scratch),
        )?;
        #[cfg_attr(not(feature = "animated"), allow(unused_mut))]
        let mut local = InheritedStyle::apply_props_cow(&mut style, &props, parent_local.as_deref(), vp);
        #[cfg(feature = "animated")]
        let elem_tf = {
            let ov = (doc_idx == 0).then(|| self.anim_snap.as_ref().and_then(|s| s.get(node))).flatten();
            if let Some(ov) = ov {
                crate::anim::apply::apply_style_override_cow(&mut style, &mut local, ov);
            }
            crate::anim::apply::resolve_element_transform(
                &self.docs[doc_idx].doc, node, tag.as_str(), &props, ov, vp, style.font_size,
            )
        };
        let overflow_visible = props.get(PropId::Overflow).is_some_and(|v| v.trim() == "visible");
        self.css_scratch = props.into_scratch();
        if local.display_none {
            self.ancestors.pop();
            if use_target.is_some() {
                self.use_cycle.pop();
            }
            return Ok(());
        }

        #[cfg(feature = "animated")]
        if let Some(tf) = elem_tf {
            ctm = concat_tf(ctm, tf);
        }
        #[cfg(not(feature = "animated"))]
        if let Some(tf_str) = self.docs[doc_idx].doc.attr(node, "transform") {
            ctm = concat_tf(ctm, parse_transform(tf_str));
        }
        if !tf_is_finite(ctm) {
            self.ancestors.pop();
            if use_target.is_some() {
                self.use_cycle.pop();
            }
            return Ok(());
        }

        let mut rect_clip: Option<([f32; 4], Transform)> = None;
        if tag == SvgTag::Svg {
            let doc = &self.docs[doc_idx].doc;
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
            if !is_finite_rect(sx, sy, sw, sh) {
                self.ancestors.pop();
                if use_target.is_some() {
                    self.use_cycle.pop();
                }
                return Ok(());
            }
            ctm = concat_tf(ctm, Transform::new(1.0, 0.0, 0.0, 1.0, sx, sy));
            let clip_ok = tf_is_finite(ctm);
            if clip_ok && !overflow_visible {
                rect_clip = Some(([0.0, 0.0, sw, sh], ctm));
            }
            if clip_ok && let Some(vb) = doc.attr(node, "viewBox").and_then(parse_view_box) {
                let par = doc
                    .attr(node, "preserveAspectRatio")
                    .map(PreserveAspectRatio::parse)
                    .unwrap_or_default();
                ctm = concat_tf(ctm, view_box_transform(vb, 0.0, 0.0, sw, sh, par));
                vp = [vb.w, vb.h];
            } else {
                vp = [sw, sh];
            }
            if !clip_ok || !tf_is_finite(ctm) {
                self.ancestors.pop();
                if use_target.is_some() {
                    self.use_cycle.pop();
                }
                return Ok(());
            }
        }

        let needs_layer = local.opacity < 1.0
            || local.blend_mode != crate::blit::pixmap::BlendMode::Normal
            || local.clip_path_id.is_some()
            || local.mask_id.is_some()
            || local.filter_raw.is_some()
            || rect_clip.is_some();

        if needs_layer {
            let sink = self.sinks.last_mut().expect("active sink");
            let push_cmd_idx = sink.cmds.len();
            sink.cmds.push(DrawCmd::PushLayer {
                opacity: local.opacity,
                blend_mode: local.blend_mode,
                rect_clip,
                clip: None,
                mask: None,
                filter: None,
                layer_bbox_root: None,
            });
            sink.layer_stack.push(PendingLayer {
                push_cmd_idx,
                doc_idx,
                owner_ctm: ctm,
                vp,
                font_size: style.font_size,
                current_color: style.color,
                sub_depth,
                clip_id: local.clip_path_id.clone(),
                mask_id: local.mask_id.clone(),
                filter_raw: local.filter_raw.clone(),
                bbox_root: None,
                bbox_local: None,
            });
        }

        self.tasks.push(WalkTask::ExitElement {
            pop_ancestor: true,
            pop_use_cycle: use_target.is_some(),
            finish_layer: needs_layer,
        });

        match tag {
            SvgTag::G | SvgTag::A | SvgTag::Svg | SvgTag::Symbol => {
                if let Some(last_child) = self.docs[doc_idx].doc.node(node).last_child {
                    let ctx = ChildCtx {
                        doc_idx,
                        ctm,
                        vp,
                        xml_depth: xml_depth + 1,
                        sub_depth,
                    };
                    self.push_children(last_child, ctx, style, local.into_parent_rc());
                }
            }
            SvgTag::Switch => {
                if let Some(first) = self.docs[doc_idx]
                    .doc
                    .children(node)
                    .find(|&c| self.docs[doc_idx].doc.is_svg_element(c))
                {
                    self.tasks.push(WalkTask::Enter {
                        doc_idx,
                        node: first,
                        ctm,
                        vp,
                        style,
                        parent_local: local.into_parent_rc(),
                        xml_depth: xml_depth + 1,
                        sub_depth,
                        use_target: None,
                        is_use_root: false,
                    });
                }
            }
            SvgTag::Use => {
                let target_opt = self.docs[doc_idx]
                    .doc
                    .href(node)
                    .and_then(|h| h.trim().strip_prefix('#'))
                    .and_then(|tid| self.docs[doc_idx].defs.get(tid));
                if let Some(target) = target_opt
                    && !self.use_cycle.contains(&target)
                    && !self.ancestors.contains(&target)
                {
                    let doc = &self.docs[doc_idx].doc;
                    let ux = doc
                        .attr(node, "x")
                        .and_then(Length::parse)
                        .map_or(0.0, |l| l.resolve(vp[0], style.font_size));
                    let uy = doc
                        .attr(node, "y")
                        .and_then(Length::parse)
                        .map_or(0.0, |l| l.resolve(vp[1], style.font_size));
                    let mut use_ctm = concat_tf(ctm, Transform::new(1.0, 0.0, 0.0, 1.0, ux, uy));
                    let mut valid = ux.is_finite() && uy.is_finite() && tf_is_finite(use_ctm);
                    let mut use_vp = vp;
                    if valid && matches!(doc.element_tag(target), Some((NsKind::Svg, "symbol"))) {
                        let uw = doc
                            .attr(node, "width")
                            .and_then(Length::parse)
                            .map_or(vp[0], |l| l.resolve(vp[0], style.font_size));
                        let uh = doc
                            .attr(node, "height")
                            .and_then(Length::parse)
                            .map_or(vp[1], |l| l.resolve(vp[1], style.font_size));
                        if !is_finite_rect(ux, uy, uw, uh) {
                            valid = false;
                        } else if let Some(vb) = doc.attr(target, "viewBox").and_then(parse_view_box) {
                            let par = doc
                                .attr(target, "preserveAspectRatio")
                                .map(PreserveAspectRatio::parse)
                                .unwrap_or_default();
                            use_ctm =
                                concat_tf(use_ctm, view_box_transform(vb, 0.0, 0.0, uw, uh, par));
                            valid = tf_is_finite(use_ctm);
                            use_vp = [vb.w, vb.h];
                        }
                    }
                    if valid {
                        self.tasks.push(WalkTask::Enter {
                            doc_idx,
                            node: target,
                            ctm: use_ctm,
                            vp: use_vp,
                            style,
                            parent_local: local.into_parent_rc(),
                            xml_depth: xml_depth + 1,
                            sub_depth,
                            use_target: Some(target),
                            is_use_root: true,
                        });
                    }
                }
            }
            SvgTag::Path
            | SvgTag::Rect
            | SvgTag::Circle
            | SvgTag::Ellipse
            | SvgTag::Line
            | SvgTag::Polyline
            | SvgTag::Polygon => {
                if tag == SvgTag::Path && style.marker_mid.is_some() {
                    if let Some(d_str) = self.docs[doc_idx].doc.attr(node, "d") {
                        // Charge worst-case arc-to-cubic vertex amplification (4 cubics per arc)
                        // so packed-arc `marker-mid` floods cannot bypass MAX_SVG_RESOURCE_REFS.
                        let arc_cmds = d_str.bytes().filter(|&b| b == b'a' || b == b'A').count();
                        if arc_cmds > 0 {
                            budget.charge_resource_ref(arc_cmds.saturating_mul(3))?;
                        }
                    }
                }
                #[cfg(feature = "animated")]
                let built = match (doc_idx == 0).then(|| self.anim_snap.as_ref().and_then(|s| s.get(node))).flatten() {
                    Some(ov) => crate::anim::apply::build_animated_shape(&self.docs[doc_idx].doc, node, tag.as_str(), vp, style.font_size, ov),
                    None => build_shape(&self.docs[doc_idx].doc, node, tag.as_str(), vp, style.font_size),
                };
                #[cfg(not(feature = "animated"))]
                let built = build_shape(&self.docs[doc_idx].doc, node, tag.as_str(), vp, style.font_size);
                if let Some(path) = built {
                    if tag == SvgTag::Line
                        && !matches!(style.fill, crate::css::color::PaintValue::None)
                    {
                        Rc::make_mut(&mut style).fill = crate::css::color::PaintValue::None;
                    }
                    self.emit_shape_nonrecursive(
                        doc_idx, path, ctm, vp, &style, &local, sub_depth, budget,
                    )?;
                }
            }
            SvgTag::Image => {
                if style.visible {
                    let href_owned: Option<Box<str>> =
                        self.docs[doc_idx].doc.href(node).map(Into::into);
                    if let Some(href) = href_owned
                        && let Some(resolved) =
                            resolve_image_href(&href, sub_depth, options, budget)?
                    {
                        let doc = &self.docs[doc_idx].doc;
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
                                if is_finite_rect(ix, iy, iw, ih) {
                                    let sink = self.sinks.last_mut().expect("active sink");
                                    record_bbox(&mut sink.layer_stack, ctm, [ix, iy, ix + iw, iy + ih]);
                                    sink.cmds.push(DrawCmd::DrawImage {
                                        pixmap: pm,
                                        dst_rect: [ix, iy, iw, ih],
                                        ctm,
                                        opacity: 1.0,
                                        par,
                                    });
                                }
                            }
                            ResolvedImage::SubSvg(sub_bytes) => {
                                let (sub_doc, [sw, sh], sub_vb_tf, sub_vp) =
                                    self.parse_sub_svg(&sub_bytes, budget)?;
                                let iw = iw_opt.unwrap_or(sw);
                                let ih = ih_opt.unwrap_or(sh);
                                if is_finite_rect(ix, iy, iw, ih) {
                                    let new_doc_idx = self.docs.len();
                                    let sub_root = sub_doc.doc.root;
                                    self.docs.push(sub_doc);
                                    let vb = ViewBox {
                                        x: 0.0,
                                        y: 0.0,
                                        w: sw,
                                        h: sh,
                                    };
                                    let fit_tf = view_box_transform(vb, ix, iy, iw, ih, par);
                                    let sub_ctm = concat_tf(concat_tf(ctm, fit_tf), sub_vb_tf);
                                    if tf_is_finite(sub_ctm) {
                                        let sink = self.sinks.last_mut().expect("active sink");
                                        record_bbox(&mut sink.layer_stack, ctm, [ix, iy, ix + iw, iy + ih]);
                                        sink.cmds.push(DrawCmd::PushLayer {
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
                                        let saved_anc =
                                            std::mem::replace(&mut self.ancestors, vec![sub_root]);
                                        let saved_use = std::mem::take(&mut self.use_cycle);
                                        self.tasks.push(WalkTask::RestoreContext {
                                            ancestors: saved_anc,
                                            use_cycle: saved_use,
                                        });
                                        self.tasks.push(WalkTask::PushCmd(DrawCmd::PopLayer));
                                        self.enqueue_doc_root_children(
                                            new_doc_idx,
                                            sub_ctm,
                                            sub_vp,
                                            sub_depth + 1,
                                            options,
                                            budget,
                                        )?;
                                    }
                                } else {
                                    self.recycle_doc(sub_doc);
                                }
                            }
                            ResolvedImage::SkippedRaster => {}
                        }
                    }
                }
            }
            SvgTag::Text | SvgTag::ForeignObject => {
                charge_text_subtree_budgets(
                    &self.docs[doc_idx].doc,
                    &self.docs[doc_idx].defs,
                    node,
                    sub_depth,
                    budget,
                )?;
                #[cfg(feature = "text")]
                if style.visible {
                    if let Some(ref fonts) = options.fonts
                        && !fonts.is_empty()
                    {
                        let glyphs = crate::text::layout::compile_text_element(
                            &self.docs[doc_idx].doc,
                            &self.docs[doc_idx].sheet,
                            &self.docs[doc_idx].defs,
                            node,
                            &self.ancestors,
                            &style,
                            vp,
                            fonts,
                            &mut self.text_scratch,
                            budget,
                        )?;
                        for gp in glyphs {
                            self.emit_shape_nonrecursive(
                                doc_idx, gp.path, ctm, vp, &gp.style, &local, sub_depth, budget,
                            )?;
                        }
                    } else {
                        self.dropped_text = true;
                    }
                }
                #[cfg(not(feature = "text"))]
                if style.visible {
                    self.dropped_text = true;
                }
            }
            SvgTag::Other => {}
        }
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    fn emit_shape_nonrecursive(
        &mut self,
        doc_idx: usize,
        path: PathBuf,
        ctm: Transform,
        vp: [f32; 2],
        style: &InheritedStyle,
        local: &LocalProps,
        sub_depth: usize,
        budget: &mut CompileBudget,
    ) -> Result<(), SvgError> {
        if !style.visible {
            return Ok(());
        }
        let pb = path.bounds();
        let bbox = [pb.left(), pb.top(), pb.right(), pb.bottom()];
        let (fill_paint, fill_pat) = resolve_paint_nonrecursive(
            &style.fill,
            doc_idx,
            &mut self.docs[doc_idx],
            bbox,
            style.color,
            vp,
            style.font_size,
            budget,
            &self.guard,
        )?;
        let fill = fill_paint.map(|paint| FillStyle {
            paint,
            opacity: style.fill_opacity,
            rule: style.fill_rule,
        });
        let (stroke_paint, stroke_pat) = if style.stroke_width > 0.0 {
            resolve_paint_nonrecursive(
                &style.stroke,
                doc_idx,
                &mut self.docs[doc_idx],
                bbox,
                style.color,
                vp,
                style.font_size,
                budget,
                &self.guard,
            )?
        } else {
            (None, None)
        };
        let stroke = stroke_paint.map(|paint| StrokeStyle {
            paint,
            opacity: style.stroke_opacity,
            width: style.stroke_width,
            cap: style.stroke_linecap,
            join: style.stroke_linejoin,
            miter_limit: style.stroke_miterlimit,
            dasharray: style.stroke_dasharray.clone(),
            dashoffset: style.stroke_dashoffset,
            non_scaling: local.non_scaling_stroke,
        });

        let has_markers =
            style.marker_start.is_some() || style.marker_mid.is_some() || style.marker_end.is_some();

        // Schedule markers in reverse order so they execute AFTER the shape draw in document order.
        if has_markers {
            let placements = path_marker_placements(&path);
            let mut scheduled = Vec::new();
            for pl in placements {
                let mid = match pl.pos {
                    MarkerPos::Start => style.marker_start.as_deref(),
                    MarkerPos::Mid => style.marker_mid.as_deref(),
                    MarkerPos::End => style.marker_end.as_deref(),
                };
                let Some(id) = mid else { continue };
                let Some(mnode) = self.docs[doc_idx].defs.get(id) else {
                    continue;
                };
                if !matches!(
                    self.docs[doc_idx].doc.element_tag(mnode),
                    Some((NsKind::Svg, "marker"))
                ) {
                    continue;
                }
                budget.charge_resource_ref(1)?;
                if let Some((mtf, clip, marker_vp)) = marker_transform(
                    &self.docs[doc_idx].doc,
                    mnode,
                    pl,
                    style.stroke_width,
                    vp,
                    style.font_size,
                ) {
                    let full_tf = concat_tf(ctm, mtf);
                    let clip = clip.map(|(rect, vp_tf)| (rect, concat_tf(ctm, vp_tf)));
                    if tf_is_finite(full_tf) && clip.is_none_or(|(_, ctf)| tf_is_finite(ctf)) {
                        scheduled.push((mnode, full_tf, clip, marker_vp));
                    }
                }
            }
            for (mnode, full_tf, clip, marker_vp) in scheduled.into_iter().rev() {
                self.tasks.push(WalkTask::StartMarker {
                    doc_idx,
                    marker_node: mnode,
                    ctm: full_tf,
                    clip,
                    vp: marker_vp,
                    color: style.color,
                    sub_depth,
                });
            }
        }

        let sink_idx = self.sinks.len() - 1;
        let cmd_idx = self.sinks[sink_idx].cmds.len();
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
            record_bbox(&mut self.sinks[sink_idx].layer_stack, ctm, draw_bbox);
            self.sinks[sink_idx].cmds.push(DrawCmd::DrawPath {
                path,
                ctm,
                fill,
                stroke,
                stroke_first: style.paint_order_stroke_first,
                crisp_edges: style.crisp_edges,
                object_bbox: bbox,
            });

            // Defer pattern sub-scene entry until task pop so sibling guards stay strictly LIFO.
            for (is_stroke, pat_opt) in [(true, stroke_pat), (false, fill_pat)] {
                if let Some(pat) = pat_opt {
                    self.tasks.push(WalkTask::StartPattern {
                        target_sink_idx: sink_idx,
                        cmd_idx,
                        is_stroke,
                        doc_idx,
                        pat,
                        sub_depth,
                    });
                }
            }
        }
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn start_pattern(
        &mut self,
        target_sink_idx: usize,
        cmd_idx: usize,
        is_stroke: bool,
        doc_idx: usize,
        pat: PendingPattern,
        sub_depth: usize,
        budget: &mut CompileBudget,
    ) -> Result<(), SvgError> {
        if !self.guard.enter(doc_idx, pat.pattern_node, budget)? {
            return Ok(());
        }
        self.push_sink();
        let saved_anc = std::mem::replace(
            &mut self.ancestors,
            ancestor_chain(&self.docs[doc_idx].doc, pat.content_node),
        );
        let saved_use = std::mem::take(&mut self.use_cycle);
        self.tasks.push(WalkTask::RestoreContext {
            ancestors: saved_anc,
            use_cycle: saved_use,
        });
        self.tasks.push(WalkTask::FinishPattern {
            target_sink_idx,
            cmd_idx,
            is_stroke,
        });
        if let Some(last_child) = self.docs[doc_idx].doc.node(pat.content_node).last_child {
            let ctx = ChildCtx {
                doc_idx,
                ctm: pat.content_tf,
                vp: pat.tile_vp,
                xml_depth: 1,
                sub_depth,
            };
            self.push_children(
                last_child,
                ctx,
                Rc::new(InheritedStyle::root(pat.current_color)),
                None,
            );
        }
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn start_fe_image(
        &mut self,
        target_sink_idx: usize,
        push_cmd_idx: usize,
        doc_idx: usize,
        vp: [f32; 2],
        current_color: [u8; 4],
        sub_depth: usize,
        pending: PendingFeImage,
        options: &SvgOptions,
        budget: &mut CompileBudget,
    ) -> Result<(), SvgError> {
        match pending {
            PendingFeImage::ElementRef { prim_idx, target } => {
                if !self.guard.enter(doc_idx, target, budget)? {
                    return Ok(());
                }
                self.push_sink();
                let saved_anc = std::mem::replace(
                    &mut self.ancestors,
                    ancestor_chain(&self.docs[doc_idx].doc, target),
                );
                self.ancestors.pop();
                let saved_use = std::mem::take(&mut self.use_cycle);
                self.tasks.push(WalkTask::RestoreContext {
                    ancestors: saved_anc,
                    use_cycle: saved_use,
                });
                self.tasks.push(WalkTask::FinishFeImage {
                    target_sink_idx,
                    push_cmd_idx,
                    prim_idx,
                    pop_guard: true,
                });
                self.tasks.push(WalkTask::Enter {
                    doc_idx,
                    node: target,
                    ctm: Transform::IDENTITY,
                    vp,
                    style: Rc::new(InheritedStyle::root(current_color)),
                    parent_local: None,
                    xml_depth: 1,
                    sub_depth,
                    use_target: None,
                    is_use_root: true,
                });
            }
            PendingFeImage::SubSvg { prim_idx, bytes } => {
                let (sub_doc, _intrinsic, sub_vb_tf, sub_vp) = self.parse_sub_svg(&bytes, budget)?;
                let new_doc_idx = self.docs.len();
                let sub_root = sub_doc.doc.root;
                self.docs.push(sub_doc);
                self.push_sink();
                let saved_anc = std::mem::replace(&mut self.ancestors, vec![sub_root]);
                let saved_use = std::mem::take(&mut self.use_cycle);
                self.tasks.push(WalkTask::RestoreContext {
                    ancestors: saved_anc,
                    use_cycle: saved_use,
                });
                self.tasks.push(WalkTask::FinishFeImage {
                    target_sink_idx,
                    push_cmd_idx,
                    prim_idx,
                    pop_guard: false,
                });
                self.enqueue_doc_root_children(
                    new_doc_idx,
                    sub_vb_tf,
                    sub_vp,
                    sub_depth + 1,
                    options,
                    budget,
                )?;
            }
        }
        Ok(())
    }
}
