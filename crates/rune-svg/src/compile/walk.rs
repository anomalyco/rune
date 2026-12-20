//! Pass 2: strictly iterative (`Vec<WalkTask>`) SVG compiler with zero call-stack recursion
//! across `<g>`, `<svg>`, `<use>`, `<mask>`, `<clipPath>`, `<pattern>`, `<marker>`, `<filter>`,
//! `<feImage>`, and embedded `data:image/svg+xml` sub-SVGs.

use std::rc::Rc;

use crate::geom::Transform;

use crate::css::{CssScratch, Stylesheet};
use crate::filter::parse::{PendingFeImage, parse_filter_attr};
use crate::limits::{CompileBudget, SvgError, SvgOptions};
use crate::xml::{NodeId, XmlDoc};

use super::defs::{DefsTable, MaskType, ancestor_chain};
use super::resources::{
    OwnedDoc, PendingPattern, ResourceGuard, build_clip_plan, prepare_mask_level, record_bbox,
    union_bbox,
};
use super::shapes::transform_rect_aabb;
use super::style::{InheritedStyle, LocalProps};
use super::{DrawCmd, FilterPrimKind, MaskPlan, Paint};

/// Pending isolated layer metadata finalized on `WalkTask::ExitElement { finish_layer: true }`.
pub(crate) struct PendingLayer {
    pub(crate) push_cmd_idx: usize,
    pub(crate) doc_idx: usize,
    pub(crate) owner_ctm: Transform,
    pub(crate) vp: [f32; 2],
    pub(crate) font_size: f32,
    pub(crate) current_color: [u8; 4],
    pub(crate) sub_depth: usize,
    pub(crate) clip_id: Option<Box<str>>,
    pub(crate) mask_id: Option<Box<str>>,
    pub(crate) filter_raw: Option<Box<str>>,
    pub(crate) bbox_root: Option<[f32; 4]>,
    pub(crate) bbox_local: Option<[f32; 4]>,
}

pub(super) struct CmdSink {
    pub(super) cmds: Vec<DrawCmd>,
    pub(super) layer_stack: Vec<PendingLayer>,
}

impl CmdSink {
    pub(super) fn new() -> Self {
        Self {
            cmds: Vec::new(),
            layer_stack: Vec::new(),
        }
    }
}

/// Shared geometric and nesting context for pushing a container's direct children.
#[derive(Clone, Copy)]
pub(super) struct ChildCtx {
    pub(super) doc_idx: usize,
    pub(super) ctm: Transform,
    pub(super) vp: [f32; 2],
    pub(super) xml_depth: usize,
    pub(super) sub_depth: usize,
}

/// Explicit heap worklist frame (ZERO call-stack recursion anywhere in `compile`).
pub(super) enum WalkTask {
    Enter {
        doc_idx: usize,
        node: NodeId,
        ctm: Transform,
        vp: [f32; 2],
        style: Rc<InheritedStyle>,
        parent_local: Option<Rc<LocalProps>>,
        xml_depth: usize,
        sub_depth: usize,
        use_target: Option<NodeId>,
        is_use_root: bool,
    },
    ExitElement {
        pop_ancestor: bool,
        pop_use_cycle: bool,
        finish_layer: bool,
    },
    PopResourceGuard,
    PushCmd(DrawCmd),
    RestoreContext {
        ancestors: Vec<NodeId>,
        use_cycle: Vec<NodeId>,
    },
    StartMarker {
        doc_idx: usize,
        marker_node: NodeId,
        ctm: Transform,
        clip: Option<([f32; 4], Transform)>,
        vp: [f32; 2],
        color: [u8; 4],
        sub_depth: usize,
    },
    StartPattern {
        target_sink_idx: usize,
        cmd_idx: usize,
        is_stroke: bool,
        doc_idx: usize,
        pat: PendingPattern,
        sub_depth: usize,
    },
    FinishPattern {
        target_sink_idx: usize,
        cmd_idx: usize,
        is_stroke: bool,
    },
    StartMask {
        target_sink_idx: usize,
        push_cmd_idx: usize,
        doc_idx: usize,
        mask_id: Box<str>,
        owner_ctm: Transform,
        owner_bbox: Option<[f32; 4]>,
        vp: [f32; 2],
        font_size: f32,
        current_color: [u8; 4],
        sub_depth: usize,
    },
    StartFilterImages {
        target_sink_idx: usize,
        push_cmd_idx: usize,
        doc_idx: usize,
        filter_node: Option<NodeId>,
        vp: [f32; 2],
        current_color: [u8; 4],
        sub_depth: usize,
        pending_images: Vec<PendingFeImage>,
    },
    StartFeImage {
        target_sink_idx: usize,
        push_cmd_idx: usize,
        doc_idx: usize,
        vp: [f32; 2],
        current_color: [u8; 4],
        sub_depth: usize,
        pending: PendingFeImage,
    },
    FinishMask {
        target_sink_idx: usize,
        push_cmd_idx: usize,
        doc_idx: usize,
        mask_type: MaskType,
        rect_user: Option<[f32; 4]>,
        owner_ctm: Transform,
        owner_bbox: Option<[f32; 4]>,
        vp: [f32; 2],
        font_size: f32,
        current_color: [u8; 4],
        sub_depth: usize,
        parent_mask_id: Option<Box<str>>,
        mask_chain_depth: usize,
    },
    FinishFeImage {
        target_sink_idx: usize,
        push_cmd_idx: usize,
        prim_idx: usize,
        pop_guard: bool,
    },
}

/// Compiles the full tree rooted at `doc.root` strictly iteratively into flat [`DrawCmd`]s.
pub(crate) fn compile_tree(
    doc: XmlDoc,
    sheet: Stylesheet,
    defs: DefsTable,
    initial_ctm: Transform,
    initial_vp: [f32; 2],
    options: &SvgOptions,
    budget: &mut CompileBudget,
) -> Result<Vec<DrawCmd>, SvgError> {
    let root_node = doc.root;
    let mut engine = CompileEngine {
        docs: vec![OwnedDoc { doc, sheet, defs }],
        sinks: vec![CmdSink::new()],
        guard: ResourceGuard::new(),
        tasks: Vec::with_capacity(64),
        ancestors: vec![root_node],
        use_cycle: Vec::new(),
        css_scratch: CssScratch::default(),
    };

    // Resolve style on root `<svg>` itself (including opacity, clip-path, mask, filter!).
    let mut root_style = InheritedStyle::root(options.current_color);
    if engine.docs[0].doc.xml_attr(root_node, "space") == Some("preserve") {
        root_style.xml_space_preserve = true;
    }
    let root_props = engine.docs[0].sheet.resolve_props_with(
        &engine.docs[0].doc,
        &engine.ancestors,
        budget,
        std::mem::take(&mut engine.css_scratch),
    )?;
    let root_local = root_style.apply_props(&root_props, None, initial_vp);
    engine.css_scratch = root_props.into_scratch();
    if root_local.display_none {
        return Ok(Vec::new());
    }

    let root_needs_layer = root_local.opacity < 1.0
        || root_local.blend_mode != crate::blit::pixmap::BlendMode::Normal
        || root_local.clip_path_id.is_some()
        || root_local.mask_id.is_some()
        || root_local.filter_raw.is_some();

    if root_needs_layer {
        let sink = &mut engine.sinks[0];
        let push_cmd_idx = sink.cmds.len();
        sink.cmds.push(DrawCmd::PushLayer {
            opacity: root_local.opacity,
            blend_mode: root_local.blend_mode,
            rect_clip: None,
            clip: None,
            mask: None,
            filter: None,
            layer_bbox_root: None,
        });
        sink.layer_stack.push(PendingLayer {
            push_cmd_idx,
            doc_idx: 0,
            owner_ctm: initial_ctm,
            vp: initial_vp,
            font_size: root_style.font_size,
            current_color: root_style.color,
            sub_depth: 0,
            clip_id: root_local.clip_path_id.clone(),
            mask_id: root_local.mask_id.clone(),
            filter_raw: root_local.filter_raw.clone(),
            bbox_root: None,
            bbox_local: None,
        });
        engine.tasks.push(WalkTask::ExitElement {
            pop_ancestor: false,
            pop_use_cycle: false,
            finish_layer: true,
        });
    }

    if let Some(last_child) = engine.docs[0].doc.node(root_node).last_child {
        let ctx = ChildCtx {
            doc_idx: 0,
            ctm: initial_ctm,
            vp: initial_vp,
            xml_depth: 1,
            sub_depth: 0,
        };
        engine.push_children(
            last_child,
            ctx,
            Rc::new(root_style),
            root_local.into_parent_rc(),
        );
    }

    engine.run(options, budget)?;
    Ok(engine.sinks.swap_remove(0).cmds)
}

pub(super) struct CompileEngine {
    pub(super) docs: Vec<OwnedDoc>,
    pub(super) sinks: Vec<CmdSink>,
    pub(super) guard: ResourceGuard,
    pub(super) tasks: Vec<WalkTask>,
    pub(super) ancestors: Vec<NodeId>,
    pub(super) use_cycle: Vec<NodeId>,
    pub(super) css_scratch: CssScratch,
}

impl CompileEngine {
    fn run(&mut self, options: &SvgOptions, budget: &mut CompileBudget) -> Result<(), SvgError> {
        while let Some(task) = self.tasks.pop() {
            match task {
                WalkTask::PopResourceGuard => {
                    self.guard.exit();
                }
                WalkTask::PushCmd(cmd) => {
                    if let Some(sink) = self.sinks.last_mut() {
                        sink.cmds.push(cmd);
                    }
                }
                WalkTask::RestoreContext {
                    ancestors,
                    use_cycle,
                } => {
                    self.ancestors = ancestors;
                    self.use_cycle = use_cycle;
                }
                WalkTask::StartMarker {
                    doc_idx,
                    marker_node,
                    ctm,
                    clip,
                    vp,
                    color,
                    sub_depth,
                } => {
                    if !self.guard.enter(doc_idx, marker_node, budget)? {
                        continue;
                    }
                    let saved_anc = std::mem::replace(
                        &mut self.ancestors,
                        ancestor_chain(&self.docs[doc_idx].doc, marker_node),
                    );
                    let saved_use = std::mem::take(&mut self.use_cycle);
                    self.tasks.push(WalkTask::RestoreContext {
                        ancestors: saved_anc,
                        use_cycle: saved_use,
                    });
                    self.tasks.push(WalkTask::PopResourceGuard);

                    if let Some((c, clip_ctm)) = clip {
                        let sink = self.sinks.last_mut().expect("active sink");
                        record_bbox(&mut sink.layer_stack, clip_ctm, c);
                        sink.cmds.push(DrawCmd::PushLayer {
                            opacity: 1.0,
                            blend_mode: crate::blit::pixmap::BlendMode::Normal,
                            rect_clip: Some((c, clip_ctm)),
                            clip: None,
                            mask: None,
                            filter: None,
                            layer_bbox_root: Some(transform_rect_aabb(clip_ctm, c)),
                        });
                        self.tasks.push(WalkTask::PushCmd(DrawCmd::PopLayer));
                    }
                    if let Some(last_child) = self.docs[doc_idx].doc.node(marker_node).last_child {
                        let ctx = ChildCtx {
                            doc_idx,
                            ctm,
                            vp,
                            xml_depth: 1,
                            sub_depth,
                        };
                        self.push_children(
                            last_child,
                            ctx,
                            Rc::new(InheritedStyle::root(color)),
                            None,
                        );
                    }
                }
                WalkTask::StartPattern {
                    target_sink_idx, cmd_idx, is_stroke, doc_idx, pat, sub_depth,
                } => {
                    self.start_pattern(target_sink_idx, cmd_idx, is_stroke, doc_idx, pat, sub_depth, budget)?;
                }
                WalkTask::FinishPattern {
                    target_sink_idx,
                    cmd_idx,
                    is_stroke,
                } => {
                    let sub_sink = self.sinks.pop().expect("pattern sink");
                    self.guard.exit();
                    if let DrawCmd::DrawPath { fill, stroke, .. } =
                        &mut self.sinks[target_sink_idx].cmds[cmd_idx]
                    {
                        let target_paint = if is_stroke {
                            stroke.as_mut().map(|s| &mut s.paint)
                        } else {
                            fill.as_mut().map(|f| &mut f.paint)
                        };
                        if let Some(Paint::Pattern(pat)) = target_paint {
                            pat.cmds = sub_sink.cmds;
                        }
                    }
                }
                WalkTask::StartMask {
                    target_sink_idx, push_cmd_idx, doc_idx, mask_id, owner_ctm, owner_bbox,
                    vp, font_size, current_color, sub_depth,
                } => {
                    self.enqueue_mask(
                        target_sink_idx, push_cmd_idx, doc_idx, &mask_id, owner_ctm, owner_bbox,
                        vp, font_size, current_color, sub_depth, 1, budget,
                    )?;
                }
                WalkTask::StartFilterImages {
                    target_sink_idx, push_cmd_idx, doc_idx, filter_node, vp, current_color,
                    sub_depth, pending_images,
                } => {
                    if let Some(fnode) = filter_node {
                        if !self.guard.enter(doc_idx, fnode, budget)? {
                            continue;
                        }
                        self.tasks.push(WalkTask::PopResourceGuard);
                    }
                    for pending in pending_images.into_iter().rev() {
                        self.tasks.push(WalkTask::StartFeImage {
                            target_sink_idx, push_cmd_idx, doc_idx, vp, current_color,
                            sub_depth, pending,
                        });
                    }
                }
                WalkTask::StartFeImage {
                    target_sink_idx, push_cmd_idx, doc_idx, vp, current_color, sub_depth, pending,
                } => {
                    self.start_fe_image(
                        target_sink_idx, push_cmd_idx, doc_idx, vp, current_color,
                        sub_depth, pending, options, budget,
                    )?;
                }
                WalkTask::FinishMask {
                    target_sink_idx,
                    push_cmd_idx,
                    doc_idx,
                    mask_type,
                    rect_user,
                    owner_ctm,
                    owner_bbox,
                    vp,
                    font_size,
                    current_color,
                    sub_depth,
                    parent_mask_id,
                    mask_chain_depth,
                } => {
                    let sub_sink = self.sinks.pop().expect("mask sink");
                    let new_mask = MaskPlan {
                        mask_type,
                        rect_user,
                        owner_ctm,
                        cmds: sub_sink.cmds,
                        parent_mask: None,
                    };
                    if let DrawCmd::PushLayer { mask, .. } =
                        &mut self.sinks[target_sink_idx].cmds[push_cmd_idx]
                    {
                        attach_mask_tail(mask, new_mask);
                    }
                    let continued = if let Some(pid) = parent_mask_id {
                        match self.enqueue_mask(
                            target_sink_idx,
                            push_cmd_idx,
                            doc_idx,
                            &pid,
                            owner_ctm,
                            owner_bbox,
                            vp,
                            font_size,
                            current_color,
                            sub_depth,
                            mask_chain_depth + 1,
                            budget,
                        ) {
                            Ok(c) => c,
                            Err(e) => {
                                for _ in 0..mask_chain_depth {
                                    self.guard.exit();
                                }
                                return Err(e);
                            }
                        }
                    } else {
                        false
                    };
                    if !continued {
                        for _ in 0..mask_chain_depth {
                            self.guard.exit();
                        }
                    }
                }
                WalkTask::FinishFeImage {
                    target_sink_idx,
                    push_cmd_idx,
                    prim_idx,
                    pop_guard,
                } => {
                    let sub_sink = self.sinks.pop().expect("feImage sink");
                    if let DrawCmd::PushLayer {
                        filter: Some(ref mut flt),
                        ..
                    } = self.sinks[target_sink_idx].cmds[push_cmd_idx]
                        && let Some(prim) = flt.prims.get_mut(prim_idx)
                        && let FilterPrimKind::Image { ref mut cmds, .. } = prim.kind
                    {
                        *cmds = sub_sink.cmds;
                    }
                    if pop_guard {
                        self.guard.exit();
                    }
                }
                WalkTask::ExitElement {
                    pop_ancestor,
                    pop_use_cycle,
                    finish_layer,
                } => {
                    if pop_ancestor {
                        self.ancestors.pop();
                    }
                    if pop_use_cycle {
                        self.use_cycle.pop();
                    }
                    if finish_layer {
                        self.finish_layer(options, budget)?;
                    }
                }
                WalkTask::Enter {
                    doc_idx,
                    node,
                    ctm,
                    vp,
                    style,
                    parent_local,
                    xml_depth,
                    sub_depth,
                    use_target,
                    is_use_root,
                } => {
                    self.enter_element(
                        doc_idx,
                        node,
                        ctm,
                        vp,
                        style,
                        parent_local,
                        xml_depth,
                        sub_depth,
                        use_target,
                        is_use_root,
                        options,
                        budget,
                    )?;
                }
            }
        }
        Ok(())
    }

    fn finish_layer(
        &mut self,
        options: &SvgOptions,
        budget: &mut CompileBudget,
    ) -> Result<(), SvgError> {
        let sink_idx = self.sinks.len() - 1;
        let Some(layer) = self.sinks[sink_idx].layer_stack.pop() else {
            return Ok(());
        };
        let clip = match layer.clip_id.as_deref() {
            Some(id) => build_clip_plan(
                layer.doc_idx,
                &self.docs[layer.doc_idx],
                id,
                layer.owner_ctm,
                layer.bbox_local,
                layer.vp,
                layer.font_size,
                budget,
                &mut self.guard,
            )?,
            None => None,
        };
        let parsed_filter = match layer.filter_raw.as_deref() {
            Some(raw) => parse_filter_attr(
                raw,
                layer.doc_idx,
                &self.docs[layer.doc_idx].doc,
                &self.docs[layer.doc_idx].sheet,
                &self.docs[layer.doc_idx].defs,
                layer.owner_ctm,
                layer.bbox_local,
                layer.vp,
                layer.font_size,
                layer.current_color,
                layer.sub_depth,
                options,
                budget,
                &mut self.guard,
            )?,
            None => None,
        };

        let (filter_plan, pending_fe_imgs, guarded_filter) = match parsed_filter {
            Some(pf) => (Some(pf.plan), pf.pending_images, pf.guarded_filter_node),
            None => (None, Vec::new(), None),
        };
        // Release parse_filter_attr's temporary guard hold; StartFilterImages re-enters it on pop.
        if guarded_filter.is_some() {
            self.guard.exit();
        }

        if let DrawCmd::PushLayer {
            clip: ref mut c_slot,
            filter: ref mut f_slot,
            layer_bbox_root: ref mut b_slot,
            ..
        } = self.sinks[sink_idx].cmds[layer.push_cmd_idx]
        {
            *c_slot = clip.map(Box::new);
            *f_slot = filter_plan.map(Box::new);
            *b_slot = layer.bbox_root;
        }
        self.sinks[sink_idx].cmds.push(DrawCmd::PopLayer);

        if let (Some(parent), Some(child_b)) = (
            self.sinks[sink_idx].layer_stack.last_mut(),
            layer.bbox_root,
        ) {
            union_bbox(&mut parent.bbox_root, child_b);
        }

        // Defer filter <feImage> and <mask> guard entry until task pop so guards stay strictly LIFO.
        if !pending_fe_imgs.is_empty() {
            self.tasks.push(WalkTask::StartFilterImages {
                target_sink_idx: sink_idx,
                push_cmd_idx: layer.push_cmd_idx,
                doc_idx: layer.doc_idx,
                filter_node: guarded_filter,
                vp: layer.vp,
                current_color: layer.current_color,
                sub_depth: layer.sub_depth,
                pending_images: pending_fe_imgs,
            });
        }
        if let Some(mask_id) = layer.mask_id {
            self.tasks.push(WalkTask::StartMask {
                target_sink_idx: sink_idx,
                push_cmd_idx: layer.push_cmd_idx,
                doc_idx: layer.doc_idx,
                mask_id,
                owner_ctm: layer.owner_ctm,
                owner_bbox: layer.bbox_local,
                vp: layer.vp,
                font_size: layer.font_size,
                current_color: layer.current_color,
                sub_depth: layer.sub_depth,
            });
        }
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    fn enqueue_mask(
        &mut self,
        target_sink_idx: usize,
        push_cmd_idx: usize,
        doc_idx: usize,
        mask_id: &str,
        owner_ctm: Transform,
        owner_bbox: Option<[f32; 4]>,
        vp: [f32; 2],
        font_size: f32,
        current_color: [u8; 4],
        sub_depth: usize,
        mask_chain_depth: usize,
        budget: &mut CompileBudget,
    ) -> Result<bool, SvgError> {
        let Some(prep) = prepare_mask_level(
            doc_idx,
            &self.docs[doc_idx],
            mask_id,
            owner_ctm,
            owner_bbox,
            vp,
            font_size,
            budget,
            &mut self.guard,
        )?
        else {
            return Ok(false);
        };
        self.sinks.push(CmdSink::new());
        let saved_anc = std::mem::replace(
            &mut self.ancestors,
            ancestor_chain(&self.docs[doc_idx].doc, prep.mask_node),
        );
        let saved_use = std::mem::take(&mut self.use_cycle);
        self.tasks.push(WalkTask::RestoreContext {
            ancestors: saved_anc,
            use_cycle: saved_use,
        });
        self.tasks.push(WalkTask::FinishMask {
            target_sink_idx,
            push_cmd_idx,
            doc_idx,
            mask_type: prep.mask_type,
            rect_user: prep.rect_user,
            owner_ctm,
            owner_bbox,
            vp,
            font_size,
            current_color,
            sub_depth,
            parent_mask_id: prep.parent_mask_id,
            mask_chain_depth,
        });
        if let Some(last_child) = self.docs[doc_idx].doc.node(prep.mask_node).last_child {
            let ctx = ChildCtx {
                doc_idx,
                ctm: prep.content_ctm,
                vp,
                xml_depth: 1,
                sub_depth,
            };
            self.push_children(
                last_child,
                ctx,
                Rc::new(InheritedStyle::root(current_color)),
                None,
            );
        }
        Ok(true)
    }

    pub(super) fn enqueue_doc_root_children(
        &mut self,
        doc_idx: usize,
        ctm: Transform,
        vp: [f32; 2],
        sub_depth: usize,
        options: &SvgOptions,
        budget: &mut CompileBudget,
    ) -> Result<(), SvgError> {
        let root_node = self.docs[doc_idx].doc.root;
        let mut style = InheritedStyle::root(options.current_color);
        if self.docs[doc_idx].doc.xml_attr(root_node, "space") == Some("preserve") {
            style.xml_space_preserve = true;
        }
        let props = self.docs[doc_idx].sheet.resolve_props_with(
            &self.docs[doc_idx].doc,
            &self.ancestors,
            budget,
            std::mem::take(&mut self.css_scratch),
        )?;
        let local = style.apply_props(&props, None, vp);
        self.css_scratch = props.into_scratch();
        if local.display_none {
            return Ok(());
        }
        if let Some(last_child) = self.docs[doc_idx].doc.node(root_node).last_child {
            let ctx = ChildCtx {
                doc_idx,
                ctm,
                vp,
                xml_depth: 1,
                sub_depth,
            };
            self.push_children(last_child, ctx, Rc::new(style), local.into_parent_rc());
        }
        Ok(())
    }

    /// Pushes a sibling chain starting from `cid` (a container's `last_child`) onto `self.tasks`
    /// in reverse order, sharing `style` and `parent_local` via `Rc::clone` and moving them into
    /// the final push.
    pub(super) fn push_children(
        &mut self,
        mut cid: NodeId,
        ctx: ChildCtx,
        style: Rc<InheritedStyle>,
        parent_local: Option<Rc<LocalProps>>,
    ) {
        let doc = &self.docs[ctx.doc_idx].doc;
        let tasks = &mut self.tasks;
        let mut push = |node, style, parent_local| {
            tasks.push(WalkTask::Enter {
                doc_idx: ctx.doc_idx,
                node,
                ctm: ctx.ctm,
                vp: ctx.vp,
                style,
                parent_local,
                xml_depth: ctx.xml_depth,
                sub_depth: ctx.sub_depth,
                use_target: None,
                is_use_root: false,
            });
        };
        while let Some(prev) = doc.node(cid).prev_sibling {
            push(cid, Rc::clone(&style), parent_local.as_ref().map(Rc::clone));
            cid = prev;
        }
        push(cid, style, parent_local);
    }
}

fn attach_mask_tail(slot: &mut Option<Box<MaskPlan>>, next: MaskPlan) {
    let mut cur = slot;
    while let Some(m) = cur {
        cur = &mut m.parent_mask;
    }
    *cur = Some(Box::new(next));
}
