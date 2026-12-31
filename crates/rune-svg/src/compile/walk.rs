//! Pass 2: strictly iterative (`Vec<WalkTask>`) SVG compiler with zero call-stack recursion
//! across `<g>`, `<svg>`, `<use>`, `<mask>`, `<clipPath>`, `<pattern>`, `<marker>`, `<filter>`,
//! `<feImage>`, and embedded `data:image/svg+xml` sub-SVGs.

mod cold;

use std::rc::Rc;

use crate::blit::pixmap::BlendMode;
use crate::css::CssScratch;
use crate::filter::parse::{PendingFeImage, parse_filter_attr};
use crate::geom::Transform;
use crate::limits::{CompileBudget, SvgError, SvgOptions};
use crate::xml::{NodeId, XmlParseScratch};

use super::DrawCmd;
use super::defs::MaskType;
use super::resources::{
    OwnedDoc, PendingPattern, ResourceGuard, build_clip_plan, parse_sub_svg_doc, union_bbox,
};
use super::scratch::{
    MAX_SPARE_DOCS, MAX_SPARE_ID_KEYS, MAX_SPARE_SINKS, SvgCompileScratch, cap_vec,
};
use super::style::{InheritedStyle, LocalProps};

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

    pub(super) fn clear(&mut self) {
        self.cmds.clear();
        self.layer_stack.clear();
    }

    pub(super) fn clear_and_cap(&mut self, max_entries: usize) -> bool {
        let kept =
            cap_vec(&mut self.cmds, max_entries) | cap_vec(&mut self.layer_stack, max_entries);
        kept > 0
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

/// Shared layer-slot and coordinate metadata carried across `StartMask` / `FinishMask` tasks.
#[derive(Clone, Copy)]
pub(super) struct MaskTarget {
    pub(super) target_sink_idx: usize,
    pub(super) push_cmd_idx: usize,
    pub(super) doc_idx: usize,
    pub(super) owner_ctm: Transform,
    pub(super) owner_bbox: Option<[f32; 4]>,
    pub(super) vp: [f32; 2],
    pub(super) font_size: f32,
    pub(super) current_color: [u8; 4],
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
        target: MaskTarget,
        mask_id: Box<str>,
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
        target: MaskTarget,
        mask_type: MaskType,
        rect_user: Option<[f32; 4]>,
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

/// Compiles the full tree rooted at `root_doc.doc.root` strictly iteratively into flat
/// [`DrawCmd`]s, reusing and returning all scratch buffers on both `Ok` and `Err`.
pub(super) fn compile_tree_with(
    root_doc: OwnedDoc,
    scratch: &mut SvgCompileScratch,
    initial_ctm: Transform,
    initial_vp: [f32; 2],
    options: &SvgOptions,
    budget: &mut CompileBudget,
) -> Result<(Vec<DrawCmd>, bool), SvgError> {
    #[cfg(feature = "animated")]
    {
        compile_tree_with_anim(root_doc, scratch, initial_ctm, initial_vp, options, budget, None)
    }
    #[cfg(not(feature = "animated"))]
    {
        compile_tree_inner(root_doc, scratch, initial_ctm, initial_vp, options, budget)
    }
}

#[cfg(feature = "animated")]
pub(crate) fn compile_tree_with_anim(
    root_doc: OwnedDoc,
    scratch: &mut SvgCompileScratch,
    initial_ctm: Transform,
    initial_vp: [f32; 2],
    options: &SvgOptions,
    budget: &mut CompileBudget,
    anim_snap: Option<crate::anim::AnimSnapshot>,
) -> Result<(Vec<DrawCmd>, bool), SvgError> {
    compile_tree_inner(root_doc, scratch, initial_ctm, initial_vp, options, budget, anim_snap)
}

fn compile_tree_inner(
    root_doc: OwnedDoc,
    scratch: &mut SvgCompileScratch,
    initial_ctm: Transform,
    initial_vp: [f32; 2],
    options: &SvgOptions,
    budget: &mut CompileBudget,
    #[cfg(feature = "animated")] anim_snap: Option<crate::anim::AnimSnapshot>,
) -> Result<(Vec<DrawCmd>, bool), SvgError> {
    let root_node = root_doc.doc.root;
    let mut docs = std::mem::take(&mut scratch.docs);
    docs.clear();
    docs.push(root_doc);
    let mut sinks = std::mem::take(&mut scratch.sinks);
    sinks.clear();
    let mut root_sink = scratch.take_sink();
    root_sink.clear();
    sinks.push(root_sink);
    let mut guard = std::mem::take(&mut scratch.guard);
    guard.clear();
    let mut tasks = std::mem::take(&mut scratch.tasks);
    tasks.clear();
    if tasks.capacity() < 64 {
        tasks.reserve(64);
    }
    let mut ancestors = std::mem::take(&mut scratch.ancestors);
    ancestors.clear();
    ancestors.push(root_node);
    let mut use_cycle = std::mem::take(&mut scratch.use_cycle);
    use_cycle.clear();
    let mut css_scratch = std::mem::take(&mut scratch.css_scratch);
    css_scratch.clear();
    let mut engine = CompileEngine {
        docs,
        spare_docs: std::mem::take(&mut scratch.spare_docs),
        sinks,
        spare_sinks: std::mem::take(&mut scratch.spare_sinks),
        guard,
        tasks,
        ancestors,
        use_cycle,
        css_scratch,
        xml_scratch: std::mem::take(&mut scratch.xml),
        spare_id_keys: std::mem::take(&mut scratch.spare_id_keys),
        dropped_text: false,
        #[cfg(feature = "text")]
        text_scratch: crate::text::TextCompileScratch::new(),
        #[cfg(feature = "animated")]
        anim_snap,
    };

    let res = engine.compile_root(root_node, initial_ctm, initial_vp, options, budget);
    let dropped_text = engine.dropped_text;
    let cmds = match res {
        Ok(true) => Ok((
            engine
                .sinks
                .first_mut()
                .map_or_else(Vec::new, |s| std::mem::take(&mut s.cmds)),
            dropped_text,
        )),
        Ok(false) => Ok((Vec::new(), false)),
        Err(err) => Err(err),
    };
    engine.return_to_scratch(scratch);
    cmds
}

pub(super) struct CompileEngine {
    pub(super) docs: Vec<OwnedDoc>,
    spare_docs: Vec<OwnedDoc>,
    pub(super) sinks: Vec<CmdSink>,
    spare_sinks: Vec<CmdSink>,
    pub(super) guard: ResourceGuard,
    pub(super) tasks: Vec<WalkTask>,
    pub(super) ancestors: Vec<NodeId>,
    pub(super) use_cycle: Vec<NodeId>,
    pub(super) css_scratch: CssScratch,
    xml_scratch: XmlParseScratch,
    spare_id_keys: Vec<String>,
    pub(super) dropped_text: bool,
    #[cfg(feature = "text")]
    pub(super) text_scratch: crate::text::TextCompileScratch,
    #[cfg(feature = "animated")]
    pub(super) anim_snap: Option<crate::anim::AnimSnapshot>,
}

impl CompileEngine {
    fn compile_root(
        &mut self,
        root_node: NodeId,
        initial_ctm: Transform,
        initial_vp: [f32; 2],
        options: &SvgOptions,
        budget: &mut CompileBudget,
    ) -> Result<bool, SvgError> {
        // Resolve style on root `<svg>` itself (including opacity, clip-path, mask, filter!).
        let Some((root_style, root_local)) =
            self.resolve_doc_root_style(0, root_node, initial_vp, options, budget)?
        else {
            return Ok(false);
        };

        let root_needs_layer = root_local.opacity < 1.0
            || root_local.blend_mode != BlendMode::Normal
            || root_local.clip_path_id.is_some()
            || root_local.mask_id.is_some()
            || root_local.filter_raw.is_some();

        if root_needs_layer {
            self.push_root_layer(initial_ctm, initial_vp, &root_style, &root_local);
        }

        if let Some(last_child) = self.docs[0].doc.node(root_node).last_child {
            let ctx = ChildCtx {
                doc_idx: 0,
                ctm: initial_ctm,
                vp: initial_vp,
                xml_depth: 1,
                sub_depth: 0,
            };
            self.push_children(
                last_child,
                ctx,
                Rc::new(root_style),
                root_local.into_parent_rc(),
            );
        }

        self.run(options, budget)?;
        Ok(true)
    }

    fn return_to_scratch(self, scratch: &mut SvgCompileScratch) {
        scratch.docs = self.docs;
        scratch.spare_docs = self.spare_docs;
        scratch.sinks = self.sinks;
        scratch.spare_sinks = self.spare_sinks;
        scratch.guard = self.guard;
        scratch.tasks = self.tasks;
        scratch.ancestors = self.ancestors;
        scratch.use_cycle = self.use_cycle;
        scratch.css_scratch = self.css_scratch;
        scratch.xml = self.xml_scratch;
        scratch.spare_id_keys = self.spare_id_keys;
        scratch.recycle_active();
    }

    pub(super) fn push_sink(&mut self) {
        let mut sink = self.spare_sinks.pop().unwrap_or_else(CmdSink::new);
        sink.clear();
        self.sinks.push(sink);
    }

    pub(super) fn recycle_sink_cmds(&mut self, mut sink: CmdSink) -> Vec<DrawCmd> {
        let cmds = std::mem::take(&mut sink.cmds);
        sink.clear();
        if self.spare_sinks.len() < MAX_SPARE_SINKS {
            self.spare_sinks.push(sink);
        }
        cmds
    }

    pub(super) fn recycle_doc(&mut self, mut doc: OwnedDoc) {
        doc.clear(&mut self.spare_id_keys, MAX_SPARE_ID_KEYS);
        if self.spare_docs.len() < MAX_SPARE_DOCS {
            self.spare_docs.push(doc);
        }
    }

    pub(super) fn parse_sub_svg(
        &mut self,
        bytes: &[u8],
        budget: &mut CompileBudget,
    ) -> Result<(OwnedDoc, [f32; 2], Transform, [f32; 2]), SvgError> {
        let mut owned = self.spare_docs.pop().unwrap_or_default();
        match parse_sub_svg_doc(
            bytes,
            budget,
            &mut self.xml_scratch,
            &mut self.spare_id_keys,
            &mut owned,
        ) {
            Ok((intrinsic, vb_tf, vp)) => Ok((owned, intrinsic, vb_tf, vp)),
            Err(err) => {
                self.recycle_doc(owned);
                Err(err)
            }
        }
    }

    #[inline(never)]
    fn run(&mut self, options: &SvgOptions, budget: &mut CompileBudget) -> Result<(), SvgError> {
        while let Some(task) = self.tasks.pop() {
            match task {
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
                other => self.run_cold_task(other, options, budget)?,
            }
        }
        Ok(())
    }

    #[cold]
    #[inline(never)]
    fn push_root_layer(
        &mut self,
        ctm: Transform,
        vp: [f32; 2],
        style: &InheritedStyle,
        local: &LocalProps,
    ) {
        let sink = &mut self.sinks[0];
        let push_cmd_idx = sink.cmds.len();
        sink.cmds.push(DrawCmd::PushLayer {
            opacity: local.opacity,
            blend_mode: local.blend_mode,
            rect_clip: None,
            clip: None,
            mask: None,
            filter: None,
            layer_bbox_root: None,
        });
        sink.layer_stack.push(PendingLayer {
            push_cmd_idx,
            doc_idx: 0,
            owner_ctm: ctm,
            vp,
            font_size: style.font_size,
            current_color: style.color,
            sub_depth: 0,
            clip_id: local.clip_path_id.clone(),
            mask_id: local.mask_id.clone(),
            filter_raw: local.filter_raw.clone(),
            bbox_root: None,
            bbox_local: None,
        });
        self.tasks.push(WalkTask::ExitElement {
            pop_ancestor: false,
            pop_use_cycle: false,
            finish_layer: true,
        });
    }

    #[inline(never)]
    fn resolve_doc_root_style(
        &mut self,
        doc_idx: usize,
        root_node: NodeId,
        vp: [f32; 2],
        options: &SvgOptions,
        budget: &mut CompileBudget,
    ) -> Result<Option<(InheritedStyle, LocalProps)>, SvgError> {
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
        #[cfg_attr(not(feature = "animated"), allow(unused_mut))]
        let mut local = style.apply_props(&props, None, vp);
        #[cfg(feature = "animated")]
        if doc_idx == 0
            && let Some(ov) = self.anim_snap.as_ref().and_then(|s| s.get(root_node))
        {
            crate::anim::apply::apply_root_style_override(&mut style, &mut local, ov);
        }
        self.css_scratch = props.into_scratch();
        if local.display_none {
            return Ok(None);
        }
        Ok(Some((style, local)))
    }

    #[cold]
    #[inline(never)]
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
                target: MaskTarget {
                    target_sink_idx: sink_idx,
                    push_cmd_idx: layer.push_cmd_idx,
                    doc_idx: layer.doc_idx,
                    owner_ctm: layer.owner_ctm,
                    owner_bbox: layer.bbox_local,
                    vp: layer.vp,
                    font_size: layer.font_size,
                    current_color: layer.current_color,
                    sub_depth: layer.sub_depth,
                },
                mask_id,
            });
        }
        Ok(())
    }

    #[cold]
    #[inline(never)]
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
        let Some((style, local)) =
            self.resolve_doc_root_style(doc_idx, root_node, vp, options, budget)?
        else {
            return Ok(());
        };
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
    #[inline(never)]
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
