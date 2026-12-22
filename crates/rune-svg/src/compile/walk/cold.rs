//! Outlined `#[cold] #[inline(never)]` `CompileEngine` task handlers for deferred SVG resources.
//!
//! Keeps marker, pattern, mask, `<feImage>`, filter-image, context-restore, and resource-guard
//! worklist arms out of `CompileEngine::run`'s hot `Enter` / `ExitElement` loop.

use std::rc::Rc;

use crate::blit::pixmap::BlendMode;
use crate::compile::defs::ancestor_chain;
use crate::compile::resources::{prepare_mask_level, record_bbox};
use crate::compile::shapes::transform_rect_aabb;
use crate::compile::style::InheritedStyle;
use crate::compile::{DrawCmd, FilterPrimKind, MaskPlan, Paint};
use crate::limits::{CompileBudget, SvgError, SvgOptions};
use crate::xml::NodeId;

use super::{ChildCtx, CompileEngine, MaskTarget, WalkTask};

impl CompileEngine {
    #[cold]
    #[inline(never)]
    pub(super) fn run_cold_task(
        &mut self,
        task: WalkTask,
        options: &SvgOptions,
        budget: &mut CompileBudget,
    ) -> Result<(), SvgError> {
        match task {
            WalkTask::PopResourceGuard => self.guard.exit(),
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
                doc_idx, marker_node, ctm, clip, vp, color, sub_depth,
            } => {
                if !self.guard.enter(doc_idx, marker_node, budget)? {
                    return Ok(());
                }
                self.switch_context(doc_idx, marker_node);
                self.tasks.push(WalkTask::PopResourceGuard);

                if let Some((c, clip_ctm)) = clip {
                    let sink = self.sinks.last_mut().expect("active sink");
                    record_bbox(&mut sink.layer_stack, clip_ctm, c);
                    sink.cmds.push(DrawCmd::PushLayer {
                        opacity: 1.0,
                        blend_mode: BlendMode::Normal,
                        rect_clip: Some((c, clip_ctm)),
                        clip: None,
                        mask: None,
                        filter: None,
                        layer_bbox_root: Some(transform_rect_aabb(clip_ctm, c)),
                    });
                    self.tasks.push(WalkTask::PushCmd(DrawCmd::PopLayer));
                }
                let ctx = ChildCtx { doc_idx, ctm, vp, xml_depth: 1, sub_depth };
                self.push_isolated_children(marker_node, ctx, color);
            }
            WalkTask::StartPattern {
                target_sink_idx, cmd_idx, is_stroke, doc_idx, pat, sub_depth,
            } => {
                self.start_pattern(
                    target_sink_idx, cmd_idx, is_stroke, doc_idx, pat, sub_depth, budget,
                )?;
            }
            WalkTask::FinishPattern { target_sink_idx, cmd_idx, is_stroke } => {
                let sub_sink = self.sinks.pop().expect("pattern sink");
                let sub_cmds = self.recycle_sink_cmds(sub_sink);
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
                        pat.cmds = sub_cmds;
                    }
                }
            }
            WalkTask::StartMask { target, mask_id } => {
                self.enqueue_mask(target, &mask_id, 1, budget)?;
            }
            WalkTask::StartFilterImages {
                target_sink_idx, push_cmd_idx, doc_idx, filter_node, vp, current_color,
                sub_depth, pending_images,
            } => {
                if let Some(fnode) = filter_node {
                    if !self.guard.enter(doc_idx, fnode, budget)? {
                        return Ok(());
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
                target, mask_type, rect_user, parent_mask_id, mask_chain_depth,
            } => {
                let sub_sink = self.sinks.pop().expect("mask sink");
                let sub_cmds = self.recycle_sink_cmds(sub_sink);
                let new_mask = MaskPlan {
                    mask_type,
                    rect_user,
                    owner_ctm: target.owner_ctm,
                    cmds: sub_cmds,
                    parent_mask: None,
                };
                if let DrawCmd::PushLayer { mask, .. } =
                    &mut self.sinks[target.target_sink_idx].cmds[target.push_cmd_idx]
                {
                    attach_mask_tail(mask, new_mask);
                }
                let continued = match parent_mask_id {
                    Some(pid) => match self.enqueue_mask(target, &pid, mask_chain_depth + 1, budget)
                    {
                        Ok(c) => c,
                        Err(e) => {
                            self.exit_guards(mask_chain_depth);
                            return Err(e);
                        }
                    },
                    None => false,
                };
                if !continued {
                    self.exit_guards(mask_chain_depth);
                }
            }
            WalkTask::FinishFeImage {
                target_sink_idx, push_cmd_idx, prim_idx, pop_guard,
            } => {
                let sub_sink = self.sinks.pop().expect("feImage sink");
                let sub_cmds = self.recycle_sink_cmds(sub_sink);
                if let DrawCmd::PushLayer {
                    filter: Some(ref mut flt),
                    ..
                } = self.sinks[target_sink_idx].cmds[push_cmd_idx]
                    && let Some(prim) = flt.prims.get_mut(prim_idx)
                    && let FilterPrimKind::Image { ref mut cmds, .. } = prim.kind
                {
                    *cmds = sub_cmds;
                }
                if pop_guard {
                    self.guard.exit();
                }
            }
            WalkTask::Enter { .. } | WalkTask::ExitElement { .. } => {}
        }
        Ok(())
    }

    #[cold]
    #[inline(never)]
    fn enqueue_mask(
        &mut self,
        target: MaskTarget,
        mask_id: &str,
        mask_chain_depth: usize,
        budget: &mut CompileBudget,
    ) -> Result<bool, SvgError> {
        let Some(prep) = prepare_mask_level(
            target.doc_idx,
            &self.docs[target.doc_idx],
            mask_id,
            target.owner_ctm,
            target.owner_bbox,
            target.vp,
            target.font_size,
            budget,
            &mut self.guard,
        )?
        else {
            return Ok(false);
        };
        self.push_sink();
        self.switch_context(target.doc_idx, prep.mask_node);
        self.tasks.push(WalkTask::FinishMask {
            target,
            mask_type: prep.mask_type,
            rect_user: prep.rect_user,
            parent_mask_id: prep.parent_mask_id,
            mask_chain_depth,
        });
        let ctx = ChildCtx {
            doc_idx: target.doc_idx,
            ctm: prep.content_ctm,
            vp: target.vp,
            xml_depth: 1,
            sub_depth: target.sub_depth,
        };
        self.push_isolated_children(prep.mask_node, ctx, target.current_color);
        Ok(true)
    }

    #[cold]
    #[inline(never)]
    fn switch_context(&mut self, doc_idx: usize, anchor: NodeId) {
        let ancestors = std::mem::replace(
            &mut self.ancestors,
            ancestor_chain(&self.docs[doc_idx].doc, anchor),
        );
        let use_cycle = std::mem::take(&mut self.use_cycle);
        self.tasks.push(WalkTask::RestoreContext { ancestors, use_cycle });
    }

    #[cold]
    #[inline(never)]
    fn push_isolated_children(&mut self, parent: NodeId, ctx: ChildCtx, color: [u8; 4]) {
        if let Some(last_child) = self.docs[ctx.doc_idx].doc.node(parent).last_child {
            self.push_children(last_child, ctx, Rc::new(InheritedStyle::root(color)), None);
        }
    }

    fn exit_guards(&mut self, count: usize) {
        for _ in 0..count {
            self.guard.exit();
        }
    }
}

fn attach_mask_tail(slot: &mut Option<Box<MaskPlan>>, next: MaskPlan) {
    let mut cur = slot;
    while let Some(m) = cur {
        cur = &mut m.parent_mask;
    }
    *cur = Some(Box::new(next));
}
