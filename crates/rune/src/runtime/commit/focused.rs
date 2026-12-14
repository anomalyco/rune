//! Scoped focused-input commit fast path (`"focused_input"`) and explicit purity state machine.
//!
//! When a frame's only mutation came from editing a focused non-secure text field and a prior
//! content-changing `Rebuild` probe proved that no sibling node (or no node outside an enclosing
//! `RetainedRegion`) depends on the field's text, subsequent eligible keystrokes skip root
//! `view()`, `El` construction, flattening, `apply()`, and Taffy layout solving (when measured
//! size is unchanged), updating only the mounted focused [`Node`] in place.

use super::*;
use crate::edit::CaretStamp;

mod probe;
use probe::{
    focused_node_in_place_eligible, is_pure_focused_action, node_has_definite_height,
    node_has_definite_width, probe_nodes_pure,
};

/// Verified independence of a focused text input from surrounding tree nodes.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(in crate::runtime) enum FocusedPurity {
    /// Not yet verified across a content-changing `Rebuild` since the last structural change.
    #[default]
    Unknown,
    /// Verified across a content-changing `Rebuild` that editing `(node_id, model_id)` left
    /// every sibling node and every non-edit property of `node_id` identical.
    Pure { node_id: NodeId, model_id: u64 },
    /// Verified across a content-changing `Rebuild` that editing `(node_id, model_id)` inside
    /// `region_id` left every node outside `region_id` identical.
    RegionPure {
        region_id: u64,
        node_id: NodeId,
        model_id: u64,
    },
    /// Verified that editing `(node_id, model_id)` mutates exterior UI; never skip `view()`.
    Impure { node_id: NodeId, model_id: u64 },
}

/// Transition event for [`FocusedPurity`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::runtime) enum PurityEvent {
    /// A content-changing probe `Rebuild` completed for `(node_id, model_id)` (optionally scoped
    /// to `region_id`) with `pure` reporting whether all exterior nodes remained identical.
    ProbeFinished {
        region_id: Option<u64>,
        node_id: NodeId,
        model_id: u64,
        pure: bool,
    },
    /// A non-focused commit ran or the focused target changed; discard any prior purity proof.
    Invalidated,
}

/// Explicit state-machine transition for [`FocusedPurity`].
#[inline]
pub(in crate::runtime) fn step_purity(state: &mut FocusedPurity, event: PurityEvent) {
    match event {
        PurityEvent::Invalidated => *state = FocusedPurity::Unknown,
        PurityEvent::ProbeFinished {
            region_id,
            node_id,
            model_id,
            pure,
        } => {
            *state = if !pure {
                FocusedPurity::Impure { node_id, model_id }
            } else if let Some(region_id) = region_id {
                FocusedPurity::RegionPure {
                    region_id,
                    node_id,
                    model_id,
                }
            } else {
                FocusedPurity::Pure { node_id, model_id }
            };
        }
    }
}

/// Per-commit focused-input execution plan latched by `frame_step` and consumed by `commit`.
#[derive(Default)]
pub(in crate::runtime) enum PendingFocused {
    #[default]
    None,
    /// Update only the mounted focused `Node` in place without running `view()`, `flatten`,
    /// `apply()`, or (when measured size is unchanged) Taffy `compute_layout`.
    FastCommit {
        focused_idx: usize,
        node_id: NodeId,
        model_id: u64,
        access: crate::el::EditFn,
    },
    /// Run one full `Rebuild` and compare `old_nodes` vs `measured.nodes` to verify purity.
    Probe {
        focused_idx: usize,
        node_id: NodeId,
        model_id: u64,
        region_id: Option<u64>,
    },
    /// Allow `CommitKind::Retained` even though `with_focused_state_dyn` set `ran = true`,
    /// because only the enclosing `RetainedRegion` depends on the edited field.
    RetainedOnly,
}

/// Focused-input commit fast-path state owned by [`CommitState`].
#[derive(Default)]
pub(in crate::runtime) struct FocusedCommitState {
    pub(in crate::runtime) purity: FocusedPurity,
    pub(in crate::runtime) pending: PendingFocused,
}

impl FocusedCommitState {
    #[inline]
    pub(in crate::runtime) fn is_retained_allowed(&self) -> bool {
        matches!(self.pending, PendingFocused::RetainedOnly)
    }

    #[inline]
    pub(in crate::runtime) fn clear_pending(&mut self) {
        self.pending = PendingFocused::None;
    }

    #[inline]
    pub(in crate::runtime) fn invalidate_purity(&mut self) {
        step_purity(&mut self.purity, PurityEvent::Invalidated);
    }
}

/// Pre-action snapshot of an eligible focused text input for one frame step.
pub(in crate::runtime) struct FocusedFrameCandidate {
    focused_idx: usize,
    node_id: NodeId,
    model_id: u64,
    access: crate::el::EditFn,
    has_change: bool,
    has_selection_change: bool,
    before_fp: (usize, u64),
    before_rev: u64,
    before_sel: CaretStamp,
    before_empty: bool,
    before_composing: bool,
    before_dir: Option<crate::el::Flow>,
    before_byte_order: bool,
    enclosing_region: Option<u64>,
    focus_gen: u64,
    commits_before: u64,
}

/// Post-queue frame flags passed from `frame_step` to [`RuntimeCore::resolve_focused_input_frame`].
#[derive(Clone, Copy)]
pub(in crate::runtime) struct FocusedFrameFlags {
    pub(in crate::runtime) ran: bool,
    pub(in crate::runtime) ran_layout: bool,
    pub(in crate::runtime) read_moved: bool,
    pub(in crate::runtime) settling: bool,
    pub(in crate::runtime) retained_dirty: bool,
    pub(in crate::runtime) shifted: bool,
    pub(in crate::runtime) why: u16,
}

impl RuntimeCore {
    /// Captures a focused-input fast-path candidate before `run_action_queue` when the frame
    /// contains only pure focused-input editing actions and no global blockers are active.
    pub(in crate::runtime) fn begin_focused_input_frame(
        &self,
        app: &mut dyn AppDriver,
        queue: &ActionQueue,
        blocked: bool,
    ) -> Option<FocusedFrameCandidate> {
        if blocked || queue.is_empty() || self.commit.commits == 0 || self.tree.nodes.is_empty() {
            return None;
        }
        if self.commit.retained.has_pending_live()
            || self.tree.has_playground
            || self.patch_pending()
            || self.frame.has_hot()
            || self.checking_live_only()
            || self.commit.panic.caught_in_frame()
            || self.host.content_sizing.fits_any()
            || self.commit.layout.live_count() != self.tree.nodes.len()
            || self.kbd.focus_request.is_some()
            || self.kbd.focus_owed.is_some()
            || self.kbd.pending_virtual_focus.is_some()
            || self.edit.app_ime_owner.is_some()
            || self.edit.ime_empty_preedit
            || self.edit.caret_watch
            || self.commit.reuse.scale != self.env.scale
            || self.window_size_moved()
            || self.commit.reuse.srgb != Some(self.paint.srgb_blend())
            || self.a11y_view_changed()
            || !relayout::pixel_aspects_unchanged(&self.tree)
            || self.kbd.keymap.is_routing_active()
            || app.has_on_key_capture()
            || self.active_key_layer().is_some()
        {
            return None;
        }
        let focused_idx = self.focused_index()?;
        if self.focused_input_disabled()
            || self.focused_input_read_only()
            || self.subtree_exiting(focused_idx)
        {
            return None;
        }
        let node = self.tree.nodes.get(focused_idx)?;
        if node.is_secure() || node.in_secure() || node.hidden() || node.inert() {
            return None;
        }
        let inp = node.input.as_deref()?;
        let spec = node.text_spec()?;
        if !inp.edit.focused
            || inp.edit.is_secure()
            || spec.redacted
            || inp.animate_layout
            || inp.key.is_some()
            || self.has_ancestor_key_preview(focused_idx)
        {
            return None;
        }
        let app_ime = self.app_ime_composing(app);
        if !queue
            .iter()
            .all(|action| is_pure_focused_action(action, inp, app_ime))
        {
            return None;
        }
        let access = inp.access.clone()?;
        let enclosing_region = self.commit.retained.enclosing_id(node.path.as_str());
        let has_change = inp.change.is_some();
        let has_selection_change = inp.selection_change.is_some();
        let node_id = node.id;
        let focus_gen = self.kbd.focus_gen;
        let commits_before = self.commit.commits;
        let live = access(app.states())?;
        if !live.focused || live.is_secure() {
            return None;
        }
        Some(FocusedFrameCandidate {
            focused_idx,
            node_id,
            model_id: live.model_id(),
            access,
            has_change,
            has_selection_change,
            before_fp: live.text_fingerprint(),
            before_rev: live.content_revision(),
            before_sel: live.caret_stamp(),
            before_empty: live.text.is_empty() && live.preedit().is_none(),
            before_composing: live.is_composing(),
            before_dir: live.forced_dir(),
            before_byte_order: live.is_byte_order(),
            enclosing_region,
            focus_gen,
            commits_before,
        })
    }

    /// Resolves `candidate` after `run_action_queue` and latches a [`PendingFocused`] plan for the
    /// upcoming `commit_for` pass when every post-action safety precondition holds.
    pub(in crate::runtime) fn resolve_focused_input_frame(
        &mut self,
        app: &mut dyn AppDriver,
        candidate: Option<FocusedFrameCandidate>,
        tx: &Tx,
        flags: FocusedFrameFlags,
    ) {
        self.commit.focused.clear_pending();
        let Some(cand) = candidate else {
            return;
        };
        if self.commit.commits != cand.commits_before
            || self.kbd.focus_gen != cand.focus_gen
            || self.focused_index() != Some(cand.focused_idx)
            || !self
                .tree
                .nodes
                .get(cand.focused_idx)
                .is_some_and(|n| n.id == cand.node_id)
            || self.kbd.focus_request.is_some()
            || self.kbd.focus_owed.is_some()
            || self.kbd.pending_virtual_focus.is_some()
            || self.commit.dirty
            || self.commit.relayout
            || flags.settling
            || flags.ran_layout
            || flags.read_moved
            || flags.shifted
            || tx.commit.lands()
            || tx.request_poll
            || tx.scroll_asked()
            || self.commit.panic.caught_in_frame()
            || self.edit.caret_watch
            || self.edit.ime_empty_preedit
            || !self.host.popups.is_empty()
            || flags.why != CommitWhy::INPUT
        {
            return;
        }
        if tx.cold().is_some_and(|c| {
            c.select.is_some() || !c.keys.is_empty() || !c.dispatch_actions.is_empty()
        }) {
            return;
        }
        let (content_changed, sel_changed, edit_changed, empty_flipped, dir_changed, model_ok, in_place_ok) = {
            let Some(live) = (cand.access)(app.states()) else {
                return;
            };
            let after_fp = live.text_fingerprint();
            let after_rev = live.content_revision();
            let after_sel = live.caret_stamp();
            let after_empty = live.text.is_empty() && live.preedit().is_none();
            let after_composing = live.is_composing();
            let content_changed = after_fp != cand.before_fp || after_rev != cand.before_rev;
            let sel_changed = !cand.before_sel.same_carets(&after_sel);
            let comp_changed = cand.before_composing != after_composing || after_composing;
            let edit_changed = content_changed || sel_changed || comp_changed;
            let empty_flipped = cand.before_empty != after_empty;
            let dir_changed = live.forced_dir() != cand.before_dir
                || live.is_byte_order() != cand.before_byte_order;
            let model_ok = live.model_id() == cand.model_id && live.focused && !live.is_secure();
            let in_place_ok = model_ok
                && focused_node_in_place_eligible(
                    &self.tree.nodes[cand.focused_idx],
                    live,
                    self.text.text_epoch(),
                );
            (content_changed, sel_changed, edit_changed, empty_flipped, dir_changed, model_ok, in_place_ok)
        };
        if !edit_changed || !model_ok || dir_changed {
            return;
        }
        if let Some(region_id) = cand.enclosing_region {
            if flags.retained_dirty && flags.ran && !empty_flipped {
                match self.commit.focused.purity {
                    FocusedPurity::RegionPure { region_id: rid, node_id: nid, model_id: mid }
                        if rid == region_id && nid == cand.node_id && mid == cand.model_id =>
                    {
                        self.commit.focused.pending = PendingFocused::RetainedOnly;
                    }
                    FocusedPurity::Impure { node_id: nid, model_id: mid }
                        if nid == cand.node_id && mid == cand.model_id => {}
                    _ if content_changed => {
                        self.commit.focused.pending = PendingFocused::Probe {
                            focused_idx: cand.focused_idx,
                            node_id: cand.node_id,
                            model_id: cand.model_id,
                            region_id: Some(region_id),
                        };
                    }
                    _ => {}
                }
            }
            return;
        }
        if flags.retained_dirty
            || empty_flipped
            || (cand.has_change && content_changed)
            || (cand.has_selection_change && sel_changed)
            || !in_place_ok
            || tx.cold().is_some_and(|c| !c.retained_invalidations.is_empty())
        {
            return;
        }
        match self.commit.focused.purity {
            FocusedPurity::Pure { node_id: nid, model_id: mid }
                if nid == cand.node_id && mid == cand.model_id =>
            {
                self.commit.focused.pending = PendingFocused::FastCommit {
                    focused_idx: cand.focused_idx,
                    node_id: cand.node_id,
                    model_id: cand.model_id,
                    access: cand.access,
                };
            }
            FocusedPurity::Impure { node_id: nid, model_id: mid }
                if nid == cand.node_id && mid == cand.model_id => {}
            _ if content_changed => {
                self.commit.focused.pending = PendingFocused::Probe {
                    focused_idx: cand.focused_idx,
                    node_id: cand.node_id,
                    model_id: cand.model_id,
                    region_id: None,
                };
            }
            _ => {}
        }
    }

    /// Executes the O(1) in-place focused-input commit when armed and measured size stays
    /// unchanged. Returns `false` to fall back cleanly to normal `measure_commit` + `apply`.
    pub(super) fn try_commit_focused_input(&mut self, app: &mut dyn AppDriver, tx: &Tx) -> bool {
        let PendingFocused::FastCommit {
            focused_idx,
            node_id,
            model_id,
            access,
        } = std::mem::replace(&mut self.commit.focused.pending, PendingFocused::None)
        else {
            return false;
        };
        if self.commit.commits == 0
            || self.commit.layout.live_count() != self.tree.nodes.len()
            || !self
                .tree
                .nodes
                .get(focused_idx)
                .is_some_and(|n| n.id == node_id)
        {
            return false;
        }
        self.text.sync_external_fonts();
        let prev_text_epoch = self.text.text_epoch();
        if self.tree.nodes[focused_idx].text_epoch() != prev_text_epoch {
            return false;
        }
        let scale = self.env.scale;
        let (old_text_w, old_text_h, old_baseline, old_content_w, taffy_slot) = {
            let n = &self.tree.nodes[focused_idx];
            let (Some(spec), Some(layout)) = (n.text_spec(), n.text_layout()) else {
                return false;
            };
            let l = layout.view();
            let tw =
                crate::text::text_width(if spec.wrap { l.width() } else { l.full_width() }) / scale;
            let th = text_layout::text_height(spec, l, scale) / scale;
            let base = l.first_baseline().map(|b| (b / scale).to_bits());
            let ins = self.tree.tables.node_inset(n);
            let cw = (n.local.w - ins[0] - ins[2]).max(0.0);
            (tw, th, base, cw, n.taffy)
        };
        if !self.sync_focused_node_edit_in_place(app, focused_idx, model_id, &access, scale) {
            return false;
        }
        relayout::lay_out_text_in_place(
            &mut self.text,
            &mut self.tree.nodes[focused_idx],
            &self.tree.tables,
            scale,
        );
        let epoch_bumped = self.text.text_epoch() != prev_text_epoch;
        let width_definite =
            node_has_definite_width(&self.commit.layout, &self.tree.nodes, focused_idx);
        let height_definite =
            node_has_definite_height(&self.commit.layout, &self.tree.nodes, focused_idx);
        let size_unchanged = !epoch_bumped && {
            let n = &self.tree.nodes[focused_idx];
            if let (Some(spec), Some(layout)) = (n.text_spec(), n.text_layout()) {
                let l = layout.view();
                let new_w =
                    crate::text::text_width(if spec.wrap { l.width() } else { l.full_width() })
                        / scale;
                let new_h = text_layout::text_height(spec, l, scale) / scale;
                let new_base = l.first_baseline().map(|b| (b / scale).to_bits());
                let w_ok = new_w.to_bits() == old_text_w.to_bits()
                    || (width_definite
                        && (!spec.wrap
                            || (new_w <= old_content_w + 1e-3
                                && old_text_w <= old_content_w + 1e-3)));
                let h_ok = new_h.to_bits() == old_text_h.to_bits() || height_definite;
                w_ok && h_ok && new_base == old_baseline
            } else {
                false
            }
        };
        if !size_unchanged {
            let nodes = &self.tree.nodes;
            self.commit.layout.mark_dirty_and_ancestors(
                taffy_slot,
                std::iter::successors(nodes[focused_idx].parent(), |&p| nodes[p].parent())
                    .map(|p| nodes[p].taffy),
            );
            return false;
        }
        self.reuse_focus_before_commit();
        self.tree.nodes[focused_idx].epoch = crate::runtime::paint_keep::next_epoch();
        self.paint.record_moved([node_id]);
        self.tree.built = false;
        self.commit.commits += 1;
        self.commit.non_virtual_commits += 1;
        let prev_gen = self.commit.commit_gen;
        self.commit.commit_gen = prev_gen.wrapping_add(1);
        if self.commit.mounted_gen == prev_gen {
            self.commit.mounted_gen = self.commit.commit_gen;
        }
        self.stats.commits = self.commit.commits;
        self.stats.remounts += 1;
        self.stats.reset_layout_pass();
        self.stats.layout_total_nodes = self.tree.nodes.len();
        self.stats.layout_nodes = 1;
        self.stats.layout_text_visited_nodes = 1;
        self.stats.layout_commit_kind = Some("focused_input");
        if self.tracing() {
            self.commit
                .note_commit_kind(tx.commit.trace_name(tx.unprompted));
        }
        if tx.commit.snaps() {
            self.commit.commit_why |= CommitWhy::INSTANT;
        }
        if self.commit.watch.cause == 0 || (tx.commit.snaps() && tx.commit != Commit::Unprompted) {
            self.commit.note_a11y_commit_why(CommitWhy::INSTANT);
        }
        self.resolve_caret_follow();
        self.scene.keep_flights(false);
        self.text.end_commit();
        self.commit.text_epoch = self.text.text_epoch();
        self.commit.dirty = false;
        self.commit.relayout = false;
        self.commit.viewport_stepped = false;
        self.commit.clear_settle();
        self.prune_text_selection();
        self.flush_pending_panic_hook(app);
        true
    }

    fn sync_focused_node_edit_in_place(
        &mut self,
        app: &mut dyn AppDriver,
        focused_idx: usize,
        model_id: u64,
        access: &crate::el::EditFn,
        scale: f32,
    ) -> bool {
        let Some(live_edit) = access(app.states()) else {
            return false;
        };
        if live_edit.model_id() != model_id || !live_edit.focused || live_edit.is_secure() {
            return false;
        }
        let Some(extra) = self.tree.nodes[focused_idx].cold.extra_mut() else {
            return false;
        };
        let (Some(node_text), Some(cold)) = (extra.text.as_mut(), extra.cold.get_mut_if_some())
        else {
            return false;
        };
        let Some(inp) = cold
            .rare
            .get_mut_if_some()
            .and_then(|r| r.input.as_deref_mut())
        else {
            return false;
        };
        // Reuse `inp.edit.text`'s existing heap buffer (0 alloc, 0 volatile wipe on the dropped
        // empty shell) while detaching `Arc<History>` via `view_snapshot()`.
        let saved_buf = std::mem::take(&mut inp.edit.text);
        let live_text = std::mem::take(&mut live_edit.text);
        let mut snap = live_edit.view_snapshot();
        live_edit.text = live_text;
        snap.text = saved_buf;
        snap.text.clone_from(&live_edit.text);
        snap.set_single_line(inp.single_line);
        if let Some(rev) = inp.revealed_override {
            snap.set_revealed(rev);
        }
        if let Some(lhe) = inp.line_home_end_override {
            snap.set_line_home_end(lhe);
        }
        if let Some(rin) = inp.return_inserts_newline_override {
            snap.set_return_inserts_newline(rin);
        }
        if let Some(bo) = inp.byte_order_override {
            snap.set_byte_order(bo);
        }
        snap.sync_invariants();
        inp.edit = snap;
        if inp.edit.is_direct_display() && !inp.edit.text.is_empty() && !inp.edit.is_secure() {
            let last = inp.edit.last_edit().map(|le| {
                (
                    le.prev_rev,
                    le.new_rev,
                    le.prev_hash,
                    le.new_hash,
                    le.at,
                    le.removed,
                    le.inserted,
                )
            });
            crate::text::ParagraphLayout::note_edit_hint(
                inp.edit.text.as_ptr().addr(),
                inp.edit.text.len(),
                inp.edit.model_id(),
                inp.edit.content_revision(),
                inp.edit.text_fingerprint().1,
                last,
            );
        }
        node_text.spec.sync_input_content(&inp.edit);
        if node_text
            .layout
            .as_ref()
            .is_some_and(|l| !matches!(l, TextLayout::Paragraphs(_)))
        {
            node_text.layout = None;
        }
        if !node_text.spec.by_paragraph_for(
            node_text.spec.display_str(Some(inp)),
            !inp.single_line,
        ) {
            node_text.spec.key_shape_with(Some(inp), scale);
        }
        true
    }

    /// Completes any armed focused-input purity probe right before `apply` swaps `self.tree.nodes`,
    /// or invalidates prior purity on unrelated `Rebuild` commits.
    pub(super) fn finish_focused_purity_probe(&mut self, measured: &Measured) {
        let pending = std::mem::replace(&mut self.commit.focused.pending, PendingFocused::None);
        match pending {
            PendingFocused::Probe {
                focused_idx,
                node_id,
                model_id,
                region_id,
            } => {
                let region_path = region_id
                    .and_then(|rid| self.commit.retained.mounted.get(&rid))
                    .map(|e| e.path.as_str());
                let pure = measured.kind == relayout::CommitKind::Rebuild
                    && !measured.caret_read
                    && measured.zoom.to_bits() == self.host.zoom.k.to_bits()
                    && measured.reduced_motion == self.reduced_motion
                    && measured.time_scale.to_bits() == self.time_scale.to_bits()
                    && measured.defaults == self.commit.defaults
                    && measured.titlebar == self.titlebar_set()
                    && (region_id.is_none() || region_path.is_some())
                    && probe_nodes_pure(
                        &self.tree.nodes,
                        &measured.nodes,
                        &measured.memo_reused,
                        focused_idx,
                        node_id,
                        region_path,
                    );
                step_purity(
                    &mut self.commit.focused.purity,
                    PurityEvent::ProbeFinished {
                        region_id,
                        node_id,
                        model_id,
                        pure,
                    },
                );
            }
            PendingFocused::RetainedOnly => {
                if measured.kind != relayout::CommitKind::Retained {
                    self.commit.focused.invalidate_purity();
                }
            }
            PendingFocused::None | PendingFocused::FastCommit { .. } => {
                if measured.kind == relayout::CommitKind::Rebuild {
                    self.commit.focused.invalidate_purity();
                }
            }
        }
    }

    /// Updates `kbd.focus_before_commit` in place, reusing its existing `String` buffer when set.
    #[inline]
    pub(super) fn reuse_focus_before_commit(&mut self) {
        match (self.kbd.focus.path(), self.kbd.focus_before_commit.as_mut()) {
            (Some(path), Some(buf)) => {
                if buf.as_str() != path {
                    buf.clear();
                    buf.push_str(path);
                }
            }
            (Some(path), None) => self.kbd.focus_before_commit = Some(path.to_owned()),
            (None, _) => self.kbd.focus_before_commit = None,
        }
    }

    fn has_ancestor_key_preview(&self, i: usize) -> bool {
        let len = self.tree.nodes.len();
        std::iter::successors(Some(i).filter(|&k| k < len), |&j| {
            portal::portal_owner_index(&self.tree, j)
                .or_else(|| self.tree.nodes.get(j)?.parent())
                .filter(|&p| p < len)
        })
        .take(len)
        .any(|j| self.tree.nodes[j].focus.key_preview.is_some())
    }
}

#[cfg(test)]
mod tests;