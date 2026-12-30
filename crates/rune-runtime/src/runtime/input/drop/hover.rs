//! Drop hit-chain resolution, payload predicates, target feedback evaluation, and hover dispatch.
use std::path::PathBuf;

use rune_motion::NodeId;

use super::handles::{DragPayload, reported_hover_op};
use super::{Aim, DragMeta, RuntimeCore, Target, clear_tx_drag, set_tx_drag};
use crate::Tx;
use crate::drag_out::DragOperation;
use crate::el::drop::{DropMoveFn, DropSpec};
use crate::el::{DropDescription, DropFeedback, DropHoverFn, DropInfo, FileDragId, PointerEvent};
use crate::runtime::AppDriver;

/// Active drag context carried into hover callbacks.
#[derive(Clone, Copy)]
#[doc(hidden)] pub struct HoverCtx<'a> {
    id: FileDragId,
    payload: &'a DragPayload,
    at: Option<(f32, f32)>,
    meta: DragMeta,
    op: Option<DragOperation>,
}

type TxDropOverrides = (Option<Option<DragOperation>>, Option<Option<DropDescription>>);

fn take_tx_drop_overrides(tx: &mut Tx) -> TxDropOverrides {
    (tx.take_cold(|cold| &mut cold.drop_op_set), tx.take_cold(|cold| &mut cold.drop_desc_set))
}

impl RuntimeCore {
    #[inline]
    #[doc(hidden)] pub fn drop_spec(&self, i: usize) -> Option<&DropSpec> { self.tree.node(i).handlers.drop.as_deref() }

    #[inline]
    #[doc(hidden)] pub fn target_aim(&self, t: &Target) -> Aim { (self.tree.node(t.i).path.to_string(), t.accepted()) }

    #[doc(hidden)] pub fn drop_hit_chain(&self, at: Option<(f32, f32)>) -> Vec<usize> {
        let ok = |id: NodeId| {
            self.tree.slot_of_id(id)
                .filter(|&i| self.tree.is_alive(i) && !self.subtree_exiting(i) && self.allowed(i))
        };
        let start = match at {
            None => None,
            Some((x, y)) if !self.in_viewport(x, y) => return Vec::new(),
            Some((x, y)) => {
                if self.modal_blocking_point(x, y).is_some() { return Vec::new(); }
                if self.paint.spatial.is_active() {
                    self.top_drop_or_hit_at(x, y, ok)
                } else {
                    self.hit.top_drop_or_hit(|id, r| self.hit_contains(id, r, x, y), ok)
                }
            }
        };
        let root = at.and_then(|(x, y)| self.modal_at_point(x, y))
            .or_else(|| self.window_modal())
            .unwrap_or_else(|| self.app_root());
        let mut chain = Vec::new();
        let mut cur = start;
        while let Some(i) = cur {
            if self.allowed(i) && !self.subtree_exiting(i) { chain.push(i); }
            cur = self.tree.node(i).parent();
        }
        if self.tree.is_alive(root) && self.allowed(root) && !self.subtree_exiting(root) && !chain.contains(&root) {
            chain.push(root);
        }
        chain
    }

    fn path_target_in_chain(&self, chain: &[usize], states: Option<crate::states::StatesRef<'_>>, paths: &[PathBuf]) -> Option<Target> {
        if paths.is_empty() { return None; }
        chain.iter().copied().find_map(|i| {
            let drop = self.drop_spec(i)?;
            let accepted = drop.accepts_any(states, paths);
            (accepted || drop.claims_rejects())
                .then_some(Target { i, accepted, opaque: false })
        })
    }

    #[doc(hidden)] pub fn drop_target_in_chain(&self, chain: &[usize], states: Option<crate::states::StatesRef<'_>>, payload: &DragPayload) -> Option<Target> {
        match payload {
            DragPayload::Paths(paths) => self.path_target_in_chain(chain, states, paths),
            DragPayload::OpaqueHandles => chain.iter().copied().find_map(|i| {
                self.drop_spec(i)?.takes_handle_drop().then_some(Target::opaque(i))
            }),
            DragPayload::Text => self.text_target_in_chain(chain),
            DragPayload::PathsAndText(paths) => {
                self.path_target_in_chain(chain, states, paths).or_else(|| self.text_target_in_chain(chain))
            }
            DragPayload::Offer(mimes) => self.offer_target_in_chain(chain).or_else(|| {
                super::offer::pick_plain_text_mime(mimes).and_then(|_| self.text_target_in_chain(chain))
            }),
        }
    }

    fn payload_observes_within(&self, chain: &[usize], payload: &DragPayload) -> bool {
        match payload {
            DragPayload::Paths(paths) => !paths.is_empty(),
            DragPayload::OpaqueHandles => true,
            DragPayload::PathsAndText(paths) if !paths.is_empty() => true,
            DragPayload::Text | DragPayload::PathsAndText(_) => self.text_target_in_chain(chain).is_some(),
            DragPayload::Offer(mimes) => {
                self.offer_target_in_chain(chain).is_some()
                    || (super::offer::pick_plain_text_mime(mimes).is_some()
                        && self.text_target_in_chain(chain).is_some())
            }
        }
    }

    fn chain_any_drop(&self, chain: &[usize], pred: impl Fn(&DropSpec) -> bool) -> bool {
        chain.iter().any(|&i| self.drop_spec(i).is_some_and(&pred))
    }

    fn chain_drop_cbs<F>(&self, chain: &[usize], pick: impl Fn(&DropSpec) -> Option<F>) -> Vec<(String, F)> {
        chain.iter().copied()
            .filter_map(|i| Some((self.tree.node(i).path.to_string(), pick(self.drop_spec(i)?)?)))
            .collect()
    }

    #[doc(hidden)] pub fn chain_is_stateful(&self, chain: &[usize], payload: &DragPayload) -> bool {
        !payload.is_empty()
            && self.chain_any_drop(chain, |d| d.feedback.is_some() || (!payload.is_opaque() && d.accepts_drag.is_some()))
    }

    #[doc(hidden)] pub fn chain_within_hover_paths(&self, chain: &[usize], payload: &DragPayload) -> Vec<String> {
        if !self.payload_observes_within(chain, payload) { return Vec::new(); }
        chain.iter().copied()
            .filter(|&i| self.drop_spec(i).is_some_and(|d| d.on_hover_within.is_some()))
            .map(|i| self.tree.node(i).path.to_string())
            .collect()
    }

    #[doc(hidden)] pub fn chain_has_move_within(&self, chain: &[usize], payload: &DragPayload) -> bool {
        self.payload_observes_within(chain, payload) && self.chain_any_drop(chain, |d| d.on_move_within.is_some())
    }

    fn drop_hover_fn(&self, (path, accepted): &Aim) -> Option<DropHoverFn> {
        self.node(path).and_then(|n| n.handlers.drop.as_ref()?.hover_fn(*accepted))
    }

    fn drop_hover_within_fn(&self, path: &str) -> Option<DropHoverFn> {
        self.node(path).and_then(|n| n.handlers.drop.as_ref()?.on_hover_within.clone())
    }

    #[doc(hidden)] pub fn drop_move_fn(&self, (path, accepted): &Aim) -> Option<DropMoveFn> {
        self.node(path).filter(|_| *accepted).and_then(|n| n.handlers.drop.as_ref()?.on_move.clone())
    }

    #[doc(hidden)] pub fn drop_point(&self, path: &str, at: Option<(f32, f32)>) -> Option<PointerEvent> {
        let (x, y) = at?;
        Some(self.pointer_event(self.live_index(path)?, x, y).with_mouse())
    }

    #[doc(hidden)] pub fn evaluate_target_feedback(&self, states: crate::states::StatesRef<'_>, target: Option<&Target>, id: FileDragId, paths: &[PathBuf], at: Option<(f32, f32)>, meta: DragMeta) -> DropFeedback {
        self.evaluate_target_feedback_with_mimes(states, target, id, paths, &[], at, meta)
    }

    #[allow(clippy::too_many_arguments)]
    #[doc(hidden)] pub fn evaluate_target_feedback_with_mimes(&self, states: crate::states::StatesRef<'_>, target: Option<&Target>, id: FileDragId, paths: &[PathBuf], mimes: &[String], at: Option<(f32, f32)>, meta: DragMeta) -> DropFeedback {
        self.evaluate_target_feedback_with_offer(states, target, id, paths, mimes, self.ready_uri_preview(id), at, meta)
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn evaluate_target_feedback_with_offer(&self, states: crate::states::StatesRef<'_>, target: Option<&Target>, id: FileDragId, paths: &[PathBuf], mimes: &[String], uri_list: Option<&[u8]>, at: Option<(f32, f32)>, meta: DragMeta) -> DropFeedback {
        let Some(t) = target else { return DropFeedback::none() };
        let Some(drop) = self.drop_spec(t.i) else { return DropFeedback::none() };
        if let Some(f) = &drop.feedback {
            let point = self.drop_point(&self.tree.node(t.i).path, at);
            let uri_list = uri_list.filter(|b| drop.preview_uri_list_bytes > 0 && b.len() <= drop.preview_uri_list_bytes);
            let info = DropInfo { id, paths: if t.opaque { &[] } else { paths }, point, mods: meta.mods, allowed: meta.allowed, mimes, uri_list };
            return f(states, &info).constrain(meta.allowed);
        }
        let accepts_drop = t.accepted()
            || (!t.opaque && (drop.on_reject.is_some() || drop.on_reject_handles.is_some()));
        DropFeedback::new((accepts_drop && meta.allowed.contains(DragOperation::Copy)).then_some(DragOperation::Copy))
    }

    fn record_tx_drop_overrides(&mut self, meta: DragMeta, (op_set, desc_set): TxDropOverrides) {
        let Some(over) = &mut self.pointer.file_drag.over else { return };
        if let Some(op) = op_set { over.tx_op_override = Some(op.filter(|&o| meta.allowed.contains(o))); }
        if let Some(desc) = desc_set { over.tx_desc_override = Some(desc); }
    }

    #[allow(clippy::too_many_arguments)]
    fn run_drop_hover_cb(&mut self, app: &mut dyn AppDriver, path: &str, over: bool, f: &DropHoverFn, ctx: Option<HoverCtx<'_>>, tx: &mut Tx, capture_overrides: bool) -> TxDropOverrides {
        if over && let Some(c) = ctx {
            set_tx_drag(tx, Some(c.id), self.drop_point(path, c.at), c.payload.tx_paths(), c.meta, c.op);
        } else {
            clear_tx_drag(tx);
        }
        f(app.states(), over, tx);
        let overrides = if capture_overrides && over { take_tx_drop_overrides(tx) } else { (None, None) };
        clear_tx_drag(tx);
        overrides
    }

    #[doc(hidden)] pub fn clear_drop_hover(&mut self, app: &mut dyn AppDriver, tx: &mut Tx) -> bool {
        let (ran, _, _) = self.set_drop_hover(app, None, None, tx);
        ran | self.set_drop_hover_within(app, Vec::new(), None, tx)
    }

    #[allow(clippy::too_many_arguments)]
    #[doc(hidden)] pub fn hover_files(&mut self, app: &mut dyn AppDriver, id: FileDragId, payload: &DragPayload, at: Option<(f32, f32)>, meta: DragMeta, force_move: bool, tx: &mut Tx) -> bool {
        let mut ran = self.notify_file_drag_enter(app, id, payload, meta, tx);
        let chain = self.drop_hit_chain(at);
        let (text_input_target, target_info) = match payload {
            DragPayload::PathsAndText(paths) => {
                if let Some(t) = self.path_target_in_chain(&chain, Some(app.states_ref()), paths) {
                    (None, Some(t))
                } else if let Some(ji) = self.input_text_drop_target_in_chain(&chain) {
                    (Some(ji), None)
                } else {
                    (None, self.text_target_in_chain(&chain))
                }
            }
            _ => {
                let text_input = match payload {
                    DragPayload::Text => self.input_text_drop_target_in_chain(&chain),
                    DragPayload::Offer(mimes)
                        if self.offer_target_in_chain(&chain).is_none()
                            && super::offer::pick_plain_text_mime(mimes).is_some() =>
                    {
                        self.input_text_drop_target_in_chain(&chain)
                    }
                    _ => None,
                };
                let info = if text_input.is_some() {
                    None
                } else {
                    self.drop_target_in_chain(&chain, Some(app.states_ref()), payload)
                };
                (text_input, info)
            }
        };
        let target = target_info.as_ref().map(|t| self.target_aim(t));
        let base_feedback = if let Some(ji) = text_input_target {
            let caret = at.and_then(|(x, y)| {
                self.input_drop_caret_at(ji, x, y).map(|(byte, side)| {
                    crate::runtime::selection::drag::DropCaret {
                        path: self.tree.node(ji).path.to_string(),
                        byte,
                        side,
                    }
                })
            });
            self.edit.text_drag.set_external_caret(caret);
            let op = if meta.allowed.contains(DragOperation::Copy) {
                Some(DragOperation::Copy)
            } else if meta.allowed.contains(DragOperation::Move) {
                Some(DragOperation::Move)
            } else {
                None
            };
            DropFeedback::new(op)
        } else {
            self.edit.text_drag.set_external_caret(None);
            if let (DragPayload::Offer(mimes), Some(t)) = (payload, target_info.as_ref()) {
                self.maybe_request_uri_preview(id, t.i, mimes);
            }
            self.evaluate_target_feedback_with_mimes(app.states_ref(), target_info.as_ref(), id, payload.paths_slice(), payload.mimes_slice(), at, meta)
        };
        let observes_within = self.payload_observes_within(&chain, payload);
        let within = if observes_within { self.chain_drop_cbs(&chain, |d| d.on_hover_within.clone()) } else { Vec::new() };
        // Compare the previous aim by borrow: no `Aim` clone just to test for a change.
        let target_changed = self.pointer.file_drag.hovered.as_ref().map(|(aim, _)| aim) != target.as_ref();
        let last_moved = self.pointer.file_drag.over.as_ref().and_then(|o| o.last_moved);
        let (prev_at, prev_meta) = (last_moved.and_then(|(at, _)| at), last_moved.map(|(_, meta)| meta));
        let (moved, meta_changed) = (force_move || prev_at != at, prev_meta != Some(meta));

        if let Some(over) = &mut self.pointer.file_drag.over {
            over.aimed = Some(target.clone());
            // `Vec::clone_from` element-wise, straight from `within`: reuses the old path buffers
            // without first copying every path into a temporary `Vec<String>`.
            let aimed = &mut over.within_aimed;
            aimed.truncate(within.len());
            for (dst, (src, _)) in aimed.iter_mut().zip(&within) {
                dst.clone_from(src);
            }
            let kept = aimed.len();
            aimed.extend(within[kept..].iter().map(|(p, _)| p.clone()));
            if target_changed {
                over.tx_op_override = None;
                over.tx_desc_override = None;
            }
            if moved || meta_changed { over.last_moved = Some((at, meta)); }
        }

        let ctx = HoverCtx { id, payload, at, meta, op: reported_hover_op(&base_feedback, meta) };
        let (hover_ran, hover_op_set, hover_desc_set) = self.set_drop_hover(app, target.clone(), Some(ctx), tx);
        ran |= hover_ran;
        self.record_tx_drop_overrides(meta, (hover_op_set, hover_desc_set));

        let mut feedback = base_feedback;
        if let Some(over) = &self.pointer.file_drag.over {
            if let Some(op) = over.tx_op_override { feedback = feedback.with_operation(op).with_accepted(None).constrain(meta.allowed); }
            if let Some(desc) = &over.tx_desc_override { feedback = feedback.with_description(desc.clone()); }
        }

        let hover_op = reported_hover_op(&feedback, meta);
        ran |= self.set_drop_hover_within(app, within, Some(HoverCtx { op: hover_op, ..ctx }), tx);

        if let Some(aim) = target
            && (moved || meta_changed || target_changed)
            && let Some(f) = self.drop_move_fn(&aim)
            && let Some(p) = self.drop_point(&aim.0, at)
        {
            self.trace_event(format_args!("drop-move:{}", aim.0));
            set_tx_drag(tx, Some(id), Some(p), payload.tx_paths(), meta, hover_op);
            f(app.states(), p, tx);
            let (op_set, desc_set) = take_tx_drop_overrides(tx);
            clear_tx_drag(tx);
            if let Some(op) = op_set {
                feedback = feedback.with_operation(op.filter(|&o| meta.allowed.contains(o))).with_accepted(None);
            }
            if let Some(desc) = &desc_set { feedback = feedback.with_description(desc.clone()); }
            self.record_tx_drop_overrides(meta, (op_set, desc_set));
            ran = true;
        }

        let move_op = reported_hover_op(&feedback, meta);
        if (moved || meta_changed) && observes_within && at.is_some() {
            for (path, f) in self.chain_drop_cbs(&chain, |d| d.on_move_within.clone()) {
                let Some(p) = self.drop_point(&path, at) else { continue };
                self.trace_event(format_args!("drop-move-within:{path}"));
                set_tx_drag(tx, Some(id), Some(p), payload.tx_paths(), meta, move_op);
                f(app.states(), p, tx);
                clear_tx_drag(tx);
                ran = true;
            }
        }

        if let Some(over) = &mut self.pointer.file_drag.over {
            over.feedback = Some(feedback);
            over.checked_commit = self.commit.commits + u64::from(ran && !tx.live_only);
        }
        ran
    }

    #[doc(hidden)] pub fn set_drop_hover(&mut self, app: &mut dyn AppDriver, target: Option<Aim>, ctx: Option<HoverCtx<'_>>, tx: &mut Tx) -> (bool, Option<Option<DragOperation>>, Option<Option<DropDescription>>) {
        if self.pointer.file_drag.hovered.as_ref().map(|(aim, _)| aim) == target.as_ref() {
            return (false, None, None);
        }
        let old = self.pointer.file_drag.hovered.take();
        let new = target.map(|aim| {
            let f = self.drop_hover_fn(&aim);
            (aim, f)
        });
        self.pointer.file_drag.hovered.clone_from(&new);
        let (mut ran, mut op_set, mut desc_set) = (false, None, None);
        for (hover, over) in [(old, false), (new, true)] {
            let Some((aim, kept)) = hover else { continue };
            let Some(f) = self.drop_hover_fn(&aim).or(kept) else { continue };
            let (path, accepted) = &aim;
            let kind = if *accepted { "drop-hover" } else { "drop-rejected-hover" };
            self.trace_event(format_args!("{kind}:{over}:{path}"));
            let overrides = self.run_drop_hover_cb(app, path, over, &f, ctx, tx, true);
            if over { (op_set, desc_set) = overrides; }
            ran = true;
        }
        (ran, op_set, desc_set)
    }

    #[doc(hidden)] pub fn set_drop_hover_within(&mut self, app: &mut dyn AppDriver, next: Vec<(String, DropHoverFn)>, ctx: Option<HoverCtx<'_>>, tx: &mut Tx) -> bool {
        let old = std::mem::replace(&mut self.pointer.file_drag.within_hovered, next.clone());
        let mut ran = false;
        for (path, kept) in &old {
            if next.iter().any(|(p, _)| p == path) { continue; }
            let f = self.drop_hover_within_fn(path).unwrap_or_else(|| kept.clone());
            self.trace_event(format_args!("drop-hover-within:false:{path}"));
            let _ = self.run_drop_hover_cb(app, path, false, &f, None, tx, false);
            ran = true;
        }
        for (path, f) in &next {
            if old.iter().any(|(p, _)| p == path) { continue; }
            self.trace_event(format_args!("drop-hover-within:true:{path}"));
            let _ = self.run_drop_hover_cb(app, path, true, f, ctx, tx, false);
            ran = true;
        }
        ran
    }
}
