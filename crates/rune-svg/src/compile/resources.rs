//! Strictly iterative resource resolution helpers for Pass 2: `ResourceGuard`, sub-SVG parsing,
//! `<clipPath>`, `<pattern>`, `<mask>` setup, and shape/paint preparation (zero call-stack recursion).

use crate::geom::Transform;

use crate::css::{PropId, Stylesheet};
use crate::css::color::{PaintValue, parse_url_ref};
use crate::limits::{
    CompileBudget, MAX_SUB_SVG_BYTES, MAX_SUB_SVG_XML_DEPTH, SvgError, decompress_svgz,
};
use crate::xml::{
    Length, NodeId, NsKind, XmlDoc, XmlParseScratch, resolve_root_viewport, view_box_transform,
};

use super::defs::{DefsTable, MaskType, Units, ancestor_chain};
use super::scratch::{MAX_SPARE_ID_KEYS, cap_vec};
use super::shapes::{
    concat_tf, invert_tf, parse_transform, transform_rect_aabb,
};
use super::walk::PendingLayer;
use super::{ClipPlan, ClipShape, Paint, PatternPlan};

/// Parsed document bundle stored in `CompileEngine::docs` for root & embedded sub-SVGs.
#[derive(Default)]
pub(crate) struct OwnedDoc {
    pub(crate) doc: XmlDoc,
    pub(crate) sheet: Stylesheet,
    pub(crate) defs: DefsTable,
    pub(crate) root_vp: [f32; 2],
}

impl OwnedDoc {
    pub(crate) fn clear(&mut self, spare_id_keys: &mut Vec<String>, max_spare_keys: usize) {
        self.doc.clear();
        self.sheet = Stylesheet::default();
        self.defs.clear(spare_id_keys, max_spare_keys);
        self.root_vp = [0.0, 0.0];
    }

    pub(crate) fn clear_and_cap(
        &mut self,
        spare_id_keys: &mut Vec<String>,
        max_spare_keys: usize,
        max_bytes: usize,
        max_entries: usize,
        max_map_entries: usize,
    ) -> bool {
        self.sheet = Stylesheet::default();
        self.root_vp = [0.0, 0.0];
        let kept_doc = self.doc.clear_and_cap(max_bytes, max_entries);
        let kept_defs = self
            .defs
            .clear_and_cap(spare_id_keys, max_spare_keys, max_map_entries);
        kept_doc || kept_defs
    }
}

/// Shared active resource cycle & depth guard across `<mask>`, `<clipPath>`, `<pattern>`,
/// `<marker>`, `<filter>`, and `<feImage>` (keyed by `(doc_idx, NodeId)`).
#[derive(Default)]
pub(crate) struct ResourceGuard {
    active: Vec<(usize, NodeId)>,
    depth: usize,
}

impl ResourceGuard {
    #[cfg(test)]
    pub(crate) fn new() -> Self {
        Self::default()
    }

    pub(crate) fn clear(&mut self) {
        self.active.clear();
        self.depth = 0;
    }

    pub(crate) fn clear_and_cap(&mut self, max_entries: usize) -> usize {
        self.depth = 0;
        cap_vec(&mut self.active, max_entries)
    }

    #[cfg(test)]
    pub(crate) fn test_state(&self) -> (usize, usize, usize) {
        (self.active.len(), self.active.capacity(), self.depth)
    }

    #[cfg(test)]
    pub(crate) fn test_reserve(&mut self, n: usize) {
        self.active.reserve(n);
    }

    pub(crate) fn can_enter(
        &self,
        doc_idx: usize,
        node: NodeId,
        budget: &CompileBudget,
    ) -> Result<bool, SvgError> {
        if self.active.contains(&(doc_idx, node)) {
            return Ok(false);
        }
        if self.depth >= budget.max_resource_depth {
            return Err(SvgError::new(format!(
                "SVG exceeds maximum resource nesting depth of {}",
                budget.max_resource_depth
            )));
        }
        Ok(true)
    }

    pub(crate) fn enter(
        &mut self,
        doc_idx: usize,
        node: NodeId,
        budget: &CompileBudget,
    ) -> Result<bool, SvgError> {
        if !self.can_enter(doc_idx, node, budget)? {
            return Ok(false);
        }
        self.active.push((doc_idx, node));
        self.depth += 1;
        Ok(true)
    }

    pub(crate) fn exit(&mut self) {
        self.active.pop();
        self.depth = self.depth.saturating_sub(1);
    }
}

/// Deferred `<pattern>` tile compilation scheduled on `CompileEngine`'s explicit worklist.
pub(crate) struct PendingPattern {
    pub(crate) pattern_node: NodeId,
    pub(crate) content_node: NodeId,
    pub(crate) content_tf: Transform,
    pub(crate) tile_vp: [f32; 2],
}

/// Prepared `<mask>` level metadata scheduled on `CompileEngine`'s explicit worklist.
pub(crate) struct PreparedMask {
    pub(crate) mask_node: NodeId,
    pub(crate) mask_type: MaskType,
    pub(crate) rect_user: Option<[f32; 4]>,
    pub(crate) content_ctm: Transform,
    pub(crate) parent_mask_id: Option<Box<str>>,
}

/// Parses an embedded `data:image/svg+xml` sub-SVG iteratively into `dst` (reusing its arenas
/// and `xml_scratch`/`spare_id_keys`) while charging the single shared `budget` directly.
pub(crate) fn parse_sub_svg_doc(
    bytes: &[u8],
    budget: &mut CompileBudget,
    xml_scratch: &mut XmlParseScratch,
    spare_id_keys: &mut Vec<String>,
    dst: &mut OwnedDoc,
) -> Result<([f32; 2], Transform, [f32; 2]), SvgError> {
    dst.clear(spare_id_keys, MAX_SPARE_ID_KEYS);
    let saved_max_bytes = budget.max_bytes;
    let saved_max_depth = budget.max_xml_depth;
    let saved_max_text = budget.max_text_bytes;
    let saved_max_tref = budget.max_tref_bytes;

    let sub_max_bytes = MAX_SUB_SVG_BYTES.min(saved_max_bytes);
    budget.max_bytes = sub_max_bytes;
    budget.max_xml_depth = MAX_SUB_SVG_XML_DEPTH.min(saved_max_depth);
    budget.max_text_bytes = budget.max_text_bytes.min(budget.text_bytes_used.saturating_add(sub_max_bytes));
    budget.max_tref_bytes = budget.max_tref_bytes.min(budget.tref_bytes_used.saturating_add(sub_max_bytes));

    let res = (|| -> Result<([f32; 2], Transform, [f32; 2]), SvgError> {
        if bytes.len() > sub_max_bytes {
            return Err(SvgError::new("SVG is too large"));
        }
        let unzipped;
        let raw = if bytes.starts_with(&[0x1f, 0x8b]) {
            unzipped = decompress_svgz(bytes, sub_max_bytes)?;
            unzipped.as_slice()
        } else {
            bytes
        };
        let text = std::str::from_utf8(raw).map_err(|_| SvgError::new("SVG is not UTF-8"))?;
        dst.doc.parse_into_reused(text, budget, false, xml_scratch)?;
        let (intrinsic, vb, par) = resolve_root_viewport(&dst.doc)?;
        let root_vb_tf = match vb {
            Some(v) => view_box_transform(v, 0.0, 0.0, intrinsic[0], intrinsic[1], par),
            None => Transform::IDENTITY,
        };
        dst.sheet = Stylesheet::from_doc(&dst.doc, budget)?;
        dst.defs
            .populate_from(&dst.doc, spare_id_keys, MAX_SPARE_ID_KEYS);
        let vp = vb.map_or(intrinsic, |v| [v.w, v.h]);
        dst.root_vp = vp;
        Ok((intrinsic, root_vb_tf, vp))
    })();

    budget.max_bytes = saved_max_bytes;
    budget.max_xml_depth = saved_max_depth;
    budget.max_text_bytes = saved_max_text;
    budget.max_tref_bytes = saved_max_tref;
    if res.is_err() {
        dst.clear(spare_id_keys, MAX_SPARE_ID_KEYS);
    }
    res
}

/// Resolves a paint value without recursing: patterns return a placeholder [`PatternPlan`] plus
/// a [`PendingPattern`] task queued onto `CompileEngine`.
#[allow(clippy::too_many_arguments)]
pub(crate) fn resolve_paint_nonrecursive(
    pv: &PaintValue,
    doc_idx: usize,
    owned: &mut OwnedDoc,
    bbox: [f32; 4],
    current_color: [u8; 4],
    vp: [f32; 2],
    font_size: f32,
    budget: &mut CompileBudget,
    guard: &ResourceGuard,
) -> Result<(Option<Paint>, Option<PendingPattern>), SvgError> {
    match pv {
        PaintValue::None => Ok((None, None)),
        PaintValue::CurrentColor => Ok((Some(Paint::CurrentColor), None)),
        PaintValue::Color(c) => Ok((Some(Paint::Solid(*c)), None)),
        PaintValue::Url(id, fallback) => {
            let Some(target) = owned.defs.get(id) else {
                return Ok((fallback.map(Paint::Solid), None));
            };
            let Some((NsKind::Svg, tag)) = owned.doc.element_tag(target) else {
                return Ok((fallback.map(Paint::Solid), None));
            };
            match tag {
                "linearGradient" | "radialGradient" => {
                    if let Some(g) = owned.defs.resolve_gradient(
                        &owned.doc,
                        &owned.sheet,
                        target,
                        current_color,
                        budget,
                    )? {
                        Ok((Some(Paint::Gradient(g)), None))
                    } else {
                        Ok((fallback.map(Paint::Solid), None))
                    }
                }
                "pattern" => {
                    budget.charge_resource_ref(1)?;
                    if !guard.can_enter(doc_idx, target, budget)? {
                        return Ok((fallback.map(Paint::Solid), None));
                    }
                    let Some(meta) = owned.defs.resolve_pattern_meta(&owned.doc, target, budget)?
                    else {
                        return Ok((fallback.map(Paint::Solid), None));
                    };
                    let bw = bbox[2] - bbox[0];
                    let bh = bbox[3] - bbox[1];
                    let (rx, ry, rw, rh) = match meta.units {
                        Units::ObjectBoundingBox => {
                            if !bw.is_finite() || !bh.is_finite() || bw <= 0.0 || bh <= 0.0 {
                                return Ok((fallback.map(Paint::Solid), None));
                            }
                            (
                                bbox[0] + meta.x.resolve_bbox(bw, font_size),
                                bbox[1] + meta.y.resolve_bbox(bh, font_size),
                                meta.w.resolve_bbox(bw, font_size),
                                meta.h.resolve_bbox(bh, font_size),
                            )
                        }
                        Units::UserSpaceOnUse => (
                            meta.x.resolve(vp[0], font_size),
                            meta.y.resolve(vp[1], font_size),
                            meta.w.resolve(vp[0], font_size),
                            meta.h.resolve(vp[1], font_size),
                        ),
                    };
                    if !rx.is_finite()
                        || !ry.is_finite()
                        || !rw.is_finite()
                        || !rh.is_finite()
                        || rw <= 0.0
                        || rh <= 0.0
                    {
                        return Ok((fallback.map(Paint::Solid), None));
                    }
                    let content_tf = if let Some(vb) = meta.view_box {
                        view_box_transform(vb, 0.0, 0.0, rw, rh, meta.par)
                    } else if meta.content_units == Units::ObjectBoundingBox {
                        Transform::new(bw, 0.0, 0.0, bh, 0.0, 0.0)
                    } else {
                        Transform::IDENTITY
                    };
                    let plan = PatternPlan {
                        tile_rect: [rx, ry, rw, rh],
                        pattern_tf: meta.transform,
                        cmds: Vec::new(),
                    };
                    let pending = PendingPattern {
                        pattern_node: target,
                        content_node: meta.content_node,
                        content_tf,
                        tile_vp: [rw, rh],
                    };
                    Ok((Some(Paint::Pattern(Box::new(plan))), Some(pending)))
                }
                _ => Ok((fallback.map(Paint::Solid), None)),
            }
        }
    }
}

/// Strictly iterative `<clipPath>` builder preserving both chained `<clipPath clip-path="...">`
/// intersections (`parent_clip`) and per-child `clip-path="url(#...)"` intersections (`child_clip`).
#[allow(clippy::too_many_arguments)]
pub(crate) fn build_clip_plan(
    doc_idx: usize,
    owned: &OwnedDoc,
    clip_id: &str,
    owner_ctm: Transform,
    owner_bbox: Option<[f32; 4]>,
    vp: [f32; 2],
    font_size: f32,
    budget: &mut CompileBudget,
    guard: &mut ResourceGuard,
) -> Result<Option<ClipPlan>, SvgError> {
    enum ClipAttach {
        Root,
        ParentClip,
        ShapeChildClip { shape_idx: usize },
    }
    enum ClipTask {
        Node {
            nid: NodeId,
            cur_tf: Transform,
            depth: usize,
        },
        PopUse,
    }
    struct ClipBuildFrame {
        owner_ctm: Transform,
        owner_bbox: Option<[f32; 4]>,
        units: Units,
        clip_tf: Transform,
        content_base_ctm: Transform,
        shapes: Vec<ClipShape>,
        pending_nodes: Vec<ClipTask>,
        use_cycle: Vec<NodeId>,
        parent_clip_id: Option<Box<str>>,
        parent_clip: Option<Box<ClipPlan>>,
        parent_done: bool,
        attach: ClipAttach,
    }

    let make_frame = |id: &str,
                      o_ctm: Transform,
                      o_bbox: Option<[f32; 4]>,
                      attach: ClipAttach,
                      budget: &mut CompileBudget,
                      guard: &mut ResourceGuard|
     -> Result<Option<ClipBuildFrame>, SvgError> {
        let Some(cnode) = owned.defs.get(id) else {
            return Ok(None);
        };
        if !matches!(owned.doc.element_tag(cnode), Some((NsKind::Svg, "clipPath"))) {
            return Ok(None);
        }
        budget.charge_resource_ref(1)?;
        if !guard.enter(doc_idx, cnode, budget)? {
            return Ok(None);
        }
        let units = Units::parse(owned.doc.attr(cnode, "clipPathUnits"), Units::UserSpaceOnUse);
        let clip_tf = owned
            .doc
            .attr(cnode, "transform")
            .map(parse_transform)
            .unwrap_or(Transform::IDENTITY);
        let unit_tf = match (units, o_bbox) {
            (Units::ObjectBoundingBox, Some(b)) => super::defs::bbox_to_user_tf(b, Transform::IDENTITY),
            _ => Transform::IDENTITY,
        };
        let content_base_ctm = concat_tf(o_ctm, concat_tf(clip_tf, unit_tf));
        let children: Vec<NodeId> = owned.doc.children(cnode).collect();
        let mut pending_nodes = Vec::with_capacity(children.len());
        for cid in children.into_iter().rev() {
            pending_nodes.push(ClipTask::Node {
                nid: cid,
                cur_tf: Transform::IDENTITY,
                depth: 0,
            });
        }
        let parent_clip_id = owned
            .doc
            .attr(cnode, "clip-path")
            .and_then(parse_url_ref)
            .map(Into::into);
        Ok(Some(ClipBuildFrame {
            owner_ctm: o_ctm,
            owner_bbox: o_bbox,
            units,
            clip_tf,
            content_base_ctm,
            shapes: Vec::new(),
            pending_nodes,
            use_cycle: Vec::new(),
            parent_clip_id,
            parent_clip: None,
            parent_done: false,
            attach,
        }))
    };

    let Some(root_frame) = make_frame(clip_id, owner_ctm, owner_bbox, ClipAttach::Root, budget, guard)? else {
        return Ok(None);
    };
    let mut frames: Vec<ClipBuildFrame> = vec![root_frame];

    let unwind_err = |frames: &Vec<ClipBuildFrame>, guard: &mut ResourceGuard, err: SvgError| -> Result<Option<ClipPlan>, SvgError> {
        for _ in 0..frames.len() {
            guard.exit();
        }
        Err(err)
    };

    while let Some(top) = frames.last_mut() {
        if let Some(task) = top.pending_nodes.pop() {
            let (nid, cur_tf, depth) = match task {
                ClipTask::PopUse => {
                    top.use_cycle.pop();
                    continue;
                }
                ClipTask::Node { nid, cur_tf, depth } => (nid, cur_tf, depth),
            };
            if let Err(e) = budget.charge_nodes(1) {
                return unwind_err(&frames, guard, e);
            }
            if depth > budget.max_xml_depth {
                return unwind_err(&frames, guard, SvgError::new("SVG clipPath nesting is too deep"));
            }
            let Some((NsKind::Svg, tag)) = owned.doc.element_tag(nid) else {
                continue;
            };
            if owned
                .doc
                .attr(nid, "display")
                .is_some_and(|v| v.trim().eq_ignore_ascii_case("none"))
            {
                continue;
            }
            let mut ntf = cur_tf;
            if let Some(ts) = owned.doc.attr(nid, "transform") {
                ntf = concat_tf(ntf, parse_transform(ts));
            }
            if tag == "use" {
                if let Some(href) = owned.doc.href(nid)
                    && let Some(tid) = href.trim().strip_prefix('#')
                    && let Some(target) = owned.defs.get(tid)
                    && !top.use_cycle.contains(&target)
                {
                    let ux = owned
                        .doc
                        .attr(nid, "x")
                        .and_then(Length::parse)
                        .map_or(0.0, |l| l.resolve(vp[0], font_size));
                    let uy = owned
                        .doc
                        .attr(nid, "y")
                        .and_then(Length::parse)
                        .map_or(0.0, |l| l.resolve(vp[1], font_size));
                    top.use_cycle.push(target);
                    top.pending_nodes.push(ClipTask::PopUse);
                    top.pending_nodes.push(ClipTask::Node {
                        nid: target,
                        cur_tf: concat_tf(ntf, Transform::new(1.0, 0.0, 0.0, 1.0, ux, uy)),
                        depth: depth + 1,
                    });
                }
                continue;
            }
            if let Some(p) = super::shapes::build_shape(&owned.doc, nid, tag, vp, font_size) {
                let rule = match owned.doc.attr(nid, "clip-rule").map(str::trim) {
                    Some("evenodd") => crate::aaa::Rule::EvenOdd,
                    _ => crate::aaa::Rule::NonZero,
                };
                let pb = p.bounds();
                let shape_bbox = [pb.left(), pb.top(), pb.right(), pb.bottom()];
                let shape_idx = top.shapes.len();
                let content_base = top.content_base_ctm;
                top.shapes.push(ClipShape {
                    path: p,
                    ctm: ntf,
                    rule,
                    child_clip: None,
                });
                if let Some(child_clip_id) = owned.doc.attr(nid, "clip-path").and_then(parse_url_ref) {
                    let child_owner_ctm = concat_tf(content_base, ntf);
                    match make_frame(
                        child_clip_id,
                        child_owner_ctm,
                        Some(shape_bbox),
                        ClipAttach::ShapeChildClip { shape_idx },
                        budget,
                        guard,
                    ) {
                        Ok(Some(child_frame)) => frames.push(child_frame),
                        Ok(None) => {}
                        Err(e) => return unwind_err(&frames, guard, e),
                    }
                }
            }
            continue;
        }

        if !top.parent_done {
            top.parent_done = true;
            if let Some(pid) = top.parent_clip_id.take() {
                let o_ctm = top.owner_ctm;
                let o_bbox = top.owner_bbox;
                match make_frame(&pid, o_ctm, o_bbox, ClipAttach::ParentClip, budget, guard) {
                    Ok(Some(parent_frame)) => frames.push(parent_frame),
                    Ok(None) => {}
                    Err(e) => return unwind_err(&frames, guard, e),
                }
            }
            continue;
        }

        let done = frames.pop().expect("clip frame");
        guard.exit();
        let plan = ClipPlan {
            shapes: done.shapes,
            units: done.units,
            clip_tf: done.clip_tf,
            owner_ctm: done.owner_ctm,
            owner_bbox: done.owner_bbox,
            parent_clip: done.parent_clip,
        };
        match done.attach {
            ClipAttach::Root => return Ok(Some(plan)),
            ClipAttach::ParentClip => {
                if let Some(parent) = frames.last_mut() {
                    parent.parent_clip = Some(Box::new(plan));
                }
            }
            ClipAttach::ShapeChildClip { shape_idx } => {
                if let Some(parent) = frames.last_mut() {
                    parent.shapes[shape_idx].child_clip = Some(Box::new(plan));
                }
            }
        }
    }
    Ok(None)
}

/// Resolves `<mask>` metadata for one level (entering `guard` on success; caller pops `guard` when
/// `FinishMask` runs on `CompileEngine`'s explicit worklist).
#[allow(clippy::too_many_arguments)]
pub(crate) fn prepare_mask_level(
    doc_idx: usize,
    owned: &OwnedDoc,
    mask_id: &str,
    owner_ctm: Transform,
    owner_bbox: Option<[f32; 4]>,
    vp: [f32; 2],
    font_size: f32,
    budget: &mut CompileBudget,
    guard: &mut ResourceGuard,
) -> Result<Option<PreparedMask>, SvgError> {
    let Some(mnode) = owned.defs.get(mask_id) else {
        return Ok(None);
    };
    if !matches!(owned.doc.element_tag(mnode), Some((NsKind::Svg, "mask"))) {
        return Ok(None);
    }
    budget.charge_resource_ref(1)?;
    if !guard.enter(doc_idx, mnode, budget)? {
        return Ok(None);
    }

    let anc = ancestor_chain(&owned.doc, mnode);
    let mprops = match owned.sheet.resolve_props(&owned.doc, &anc, budget) {
        Ok(p) => p,
        Err(e) => {
            guard.exit();
            return Err(e);
        }
    };
    let mask_type = match mprops.get(PropId::MaskType).map(str::trim) {
        Some(s) if s.eq_ignore_ascii_case("alpha") => MaskType::Alpha,
        _ => MaskType::Luminance,
    };
    let mask_units = Units::parse(owned.doc.attr(mnode, "maskUnits"), Units::ObjectBoundingBox);
    let content_units = Units::parse(
        owned.doc.attr(mnode, "maskContentUnits"),
        Units::UserSpaceOnUse,
    );

    let parse_mask_len = |name: &str, default: Length| match owned.doc.attr(mnode, name) {
        None => Some(default),
        Some(raw) => Length::parse(raw),
    };
    let [rx, ry, rw, rh] = if let (Some(mx), Some(my), Some(mw), Some(mh)) = (
        parse_mask_len("x", Length::Percent(-0.1)),
        parse_mask_len("y", Length::Percent(-0.1)),
        parse_mask_len("width", Length::Percent(1.2)),
        parse_mask_len("height", Length::Percent(1.2)),
    ) {
        match (mask_units, owner_bbox) {
            (Units::ObjectBoundingBox, Some(b)) => {
                let bw = b[2] - b[0];
                let bh = b[3] - b[1];
                if bw.is_finite() && bh.is_finite() {
                    [
                        b[0] + mx.resolve_bbox(bw, font_size),
                        b[1] + my.resolve_bbox(bh, font_size),
                        mw.resolve_bbox(bw, font_size),
                        mh.resolve_bbox(bh, font_size),
                    ]
                } else {
                    [0.0; 4]
                }
            }
            (Units::UserSpaceOnUse, _) => [
                mx.resolve(vp[0], font_size),
                my.resolve(vp[1], font_size),
                mw.resolve(vp[0], font_size),
                mh.resolve(vp[1], font_size),
            ],
            (Units::ObjectBoundingBox, None) => [0.0; 4],
        }
    } else {
        [0.0; 4]
    };
    let rect_user = if rx.is_finite()
        && ry.is_finite()
        && rw.is_finite()
        && rh.is_finite()
        && (rx + rw).is_finite()
        && (ry + rh).is_finite()
        && rw > 0.0
        && rh > 0.0
    {
        Some([rx, ry, rw, rh])
    } else {
        Some([0.0; 4])
    };

    let content_ctm = match (content_units, owner_bbox) {
        (Units::ObjectBoundingBox, Some(b)) => concat_tf(
            owner_ctm,
            super::defs::bbox_to_user_tf(b, Transform::IDENTITY),
        ),
        _ => owner_ctm,
    };
    let parent_mask_id = mprops.get(PropId::Mask).and_then(parse_url_ref).map(Into::into);

    Ok(Some(PreparedMask {
        mask_node: mnode,
        mask_type,
        rect_user,
        content_ctm,
        parent_mask_id,
    }))
}

pub(crate) fn charge_text_subtree_budgets(
    doc: &XmlDoc,
    defs: &DefsTable,
    root: NodeId,
    sub_depth: usize,
    budget: &mut CompileBudget,
) -> Result<(), SvgError> {
    let mut stack = vec![root];
    while let Some(id) = stack.pop() {
        match doc.node(id).kind {
            crate::xml::NodeKind::Text(t) => {
                budget.charge_text_bytes_at_depth(doc.str(t).len(), sub_depth)?;
            }
            crate::xml::NodeKind::Element { ns, tag, .. } => {
                if ns == NsKind::Svg && doc.str(tag) == "tref" {
                    let bytes = if let Some(href) = doc.href(id)
                        && let Some(tid) = href.trim().strip_prefix('#')
                        && let Some(target) = defs.get(tid)
                    {
                        doc.collect_text(target, budget.max_tref_bytes)?.len()
                    } else {
                        0
                    };
                    budget.charge_tref(bytes)?;
                    if sub_depth > 0 {
                        budget.charge_text_bytes_at_depth(bytes, sub_depth)?;
                    }
                }
                for child in doc.children(id) {
                    stack.push(child);
                }
            }
        }
    }
    Ok(())
}

pub(crate) fn record_bbox(layers: &mut [PendingLayer], ctm: Transform, local_bbox: [f32; 4]) {
    if !local_bbox.iter().all(|v| v.is_finite()) {
        return;
    }
    let root_b = transform_rect_aabb(ctm, local_bbox);
    if !root_b.iter().all(|v| v.is_finite()) {
        return;
    }
    for layer in layers.iter_mut() {
        union_bbox(&mut layer.bbox_root, root_b);
        let lb = invert_tf(layer.owner_ctm)
            .map(|inv| transform_rect_aabb(inv, root_b))
            .unwrap_or(root_b);
        if lb.iter().all(|v| v.is_finite()) {
            union_bbox(&mut layer.bbox_local, lb);
        }
    }
}

pub(crate) fn union_bbox(dst: &mut Option<[f32; 4]>, add: [f32; 4]) {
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

pub(crate) fn is_non_rendering_tag(tag: &str) -> bool {
    #[cfg(feature = "animated")]
    if matches!(tag, "animate" | "animateTransform" | "animateMotion" | "set" | "mpath") {
        return true;
    }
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