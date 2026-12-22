//! Idle-rest release and lazy on-demand rematerialization of off-screen non-input `TextLayout`s.
//!
//! `EagerCullViewport` handles definite-height vertical scroll lists via `DEFERRED_OFFSCREEN`.
//! Variable-height documents (such as scrolled Markdown views) keep their committed `BoxLayout`
//! geometry intact and release only the shaped/broken `TextLayout` (`Single` and non-input
//! `Paragraphs`) for unseen present leaves at idle rest, so `TextSystem::rest_held_only()` drops
//! their `BrokenParagraph` and `ParagraphLayout` allocations with zero layout shift.

use rune_core::HashMap;
use rune_layout::prelude::LayoutEngine;
use rune_motion::{NodeId, Rect as MRect};

use crate::el::TextSpec;
use crate::runtime::RuntimeCore;
use crate::runtime::commit::eager_scroll_cull::EagerCullViewport;
use crate::runtime::commit::{relayout, text_layout};
use crate::runtime::hooks;
use crate::runtime::types::{self, Node};
use crate::text::{TextLayout, TextSystem};

/// Minimum mounted node count before idle rest releases unseen text layouts.
const MIN_NODES: usize = 128;

/// Stack-allocated root cap for active `EagerCullViewport` subtrees (zero heap allocations at rest).
const MAX_EAGER_CULL_ROOTS: usize = 16;

#[inline]
fn node_in_eager_cull(
    tree: &types::TreeState,
    viewports: &[EagerCullViewport],
    roots: &[usize; MAX_EAGER_CULL_ROOTS],
    root_len: usize,
    overflow: bool,
    i: usize,
) -> bool {
    if !tree.is_present(i) {
        return false;
    }
    if !overflow {
        return roots[..root_len].iter().any(|&li| tree.contains_descendant(li, i));
    }
    viewports.iter().any(|entry| {
        tree.slot_of_id(entry.list_id)
            .filter(|&li| tree.is_present(li))
            .is_some_and(|li| tree.contains_descendant(li, i))
    })
}

#[inline]
fn spec_releasable(spec: &TextSpec) -> bool {
    if spec.redacted
        || spec.reveal >= 0.0
        || spec.truncate
        || spec.truncate_fade
        || spec.positioned().is_some()
        || spec.has_text_path()
        || text_layout::needs_inline_placement(spec)
    {
        return false;
    }
    if let Some(c) = spec.cold.get() {
        if c.advance_in.is_some()
            || c.live.is_some()
            || c.text_columns.is_active()
            || !c.line_layouts.is_empty()
            || !c.highlights.is_empty()
        {
            return false;
        }
        #[cfg(target_arch = "wasm32")]
        if c.align_y != crate::el::Align::Start {
            return false;
        }
    }
    true
}

/// Returns `Some(None)` when no selection is active, `Some(Some((lo, hi)))` when the active
/// selection lies strictly within mounted preorder indices `lo..=hi`, or `None` when selection
/// state is host-owned or spans unmounted virtual rows (caller bails out conservatively).
#[cfg(any(feature = "text-selection", any(test, feature = "test-helpers")))]
#[inline]
fn active_selection_span(rt: &RuntimeCore) -> Option<Option<(usize, usize)>> {
    use crate::runtime::selectable::phase::Phase;
    use crate::runtime::selectable::virtual_selection::EndRef;

    if rt.is_host_selection() {
        return None;
    }
    if matches!(rt.edit.selectable.phase, Phase::Empty) {
        return Some(None);
    }
    let Some(anchor) = rt.selection_holder_end() else {
        return Some(None);
    };
    let focus = rt.focus_holder_end(anchor).unwrap_or(anchor);
    match (anchor, focus) {
        (EndRef::Mounted(a), EndRef::Mounted(f)) => Some(Some((a, f))),
        _ => None,
    }
}

#[cfg(not(any(feature = "text-selection", any(test, feature = "test-helpers"))))]
#[inline]
fn active_selection_span(_rt: &RuntimeCore) -> Option<Option<(usize, usize)>> {
    Some(None)
}

#[inline]
fn ensure_node_text_layout(
    text: &mut TextSystem,
    n: &mut Node,
    tables: &types::NodeTables,
    geom: types::NodeGeom<'_>,
    scale: f32,
) -> bool {
    if !n.layout_released() {
        return false;
    }
    if !n.has_text() || n.deferred_offscreen() || n.text_layout().is_some() {
        n.set_layout_released(false);
        return false;
    }
    let prev_epoch = n.text_epoch();
    let ins = geom.inset(n);
    let w = (geom.w(n) - ins[0] - ins[2]).max(0.0);
    relayout::lay_out_text(text, n, tables, geom, w, scale);
    n.set_layout_released(false);
    n.set_text_epoch(prev_epoch);
    true
}

impl RuntimeCore {
    /// Drops `NodeText::layout` on unseen present non-input text leaves at idle rest while
    /// keeping `n.text_epoch`, `n.epoch`, `n.taffy`, `LayoutStore::boxes`, and `PaintKeep`
    /// untouched. Calling `TextSystem::rest_held_only()` immediately afterward reclaims the
    /// unheld `BrokenParagraph` and `ParagraphLayout` entries. Idempotent and zero-alloc.
    #[doc(hidden)]
    pub fn release_offscreen_text_layouts(&mut self) {
        let total_len = self.tree.live_len();
        let slot_cap = self.tree.slot_cap();
        if !self.tree.built
            || self.commit.dirty
            || self.commit.relayout
            || self.paint.seen().len() != slot_cap
            || total_len < MIN_NODES
            || self.host.a11y_slot().is_some()
            || !self.motion.flights().is_empty()
            || self.motion.launches().pending()
        {
            return;
        }
        let Some(sel_ends) = active_selection_span(self) else {
            return;
        };
        let synced = self.tree.topo_is_synced();
        if let Some((a, b)) = sel_ends
            && a != b
            && (!synced || !self.tree.is_present(a) || !self.tree.is_present(b))
        {
            return;
        }
        let focused = self.kbd.focused_index(&self.tree);
        let has_keep = self.paint.keep.as_slot().is_some();

        let mut cull_roots = [0usize; MAX_EAGER_CULL_ROOTS];
        let mut cull_len = 0usize;
        let mut cull_overflow = false;
        for entry in self.commit.eager_scroll_cull.viewports() {
            let Some(li) = self.tree.slot_of_id(entry.list_id) else {
                continue;
            };
            if !self.tree.is_present(li) {
                continue;
            }
            if cull_len < MAX_EAGER_CULL_ROOTS {
                cull_roots[cull_len] = li;
                cull_len += 1;
            } else {
                cull_overflow = true;
                break;
            }
        }
        let has_culls = cull_len > 0 || cull_overflow;

        let mut released_any = false;
        let mut any_already_released = false;
        let root = self.tree.root_slot().filter(|&r| self.tree.is_present(r));
        let mut cur = if synced {
            root
        } else {
            (0..slot_cap).find(|&i| self.tree.is_present(i))
        };
        let mut in_sel = false;
        while let Some(i) = cur {
            cur = if synced {
                root.and_then(|r| crate::runtime::input::next_preorder_descendant(&self.tree, r, true, i))
            } else {
                (i + 1..slot_cap).find(|&j| self.tree.is_present(j))
            };
            let at_sel_end = sel_ends.is_some_and(|(a, b)| i == a || i == b);
            let in_sel_now = in_sel || at_sel_end;
            if at_sel_end && sel_ends.is_some_and(|(a, b)| a != b) {
                in_sel = !in_sel;
            }
            let is_paragraphs = {
                let n = self.tree.node(i);
                if n.layout_released() {
                    any_already_released = true;
                    continue;
                }
                if self.paint.was_seen(i, true)
                    || Some(i) == focused
                    || in_sel_now
                    || n.input.is_some()
                    || n.deferred_offscreen()
                    || n.is_secure()
                    || n.in_secure()
                    || n.geom_flags.has_non_raw_size()
                    || n.vis_flags.cache()
                    || n.vis.glide_wrap
                {
                    continue;
                }
                let is_paragraphs = match n.text_layout() {
                    Some(TextLayout::Single(_)) => false,
                    Some(TextLayout::Paragraphs(_)) => true,
                    _ => continue,
                };
                if n.looping.is_some()
                    || n.elided.is_some()
                    || n.glide_layout().is_some()
                    || n.cold
                        .get()
                        .and_then(|c| c.rare.get())
                        .is_some_and(|r| r.tabular_layout.is_some() || r.run_layout.is_some())
                    || !n.text_spec().is_some_and(spec_releasable)
                {
                    continue;
                }
                let id = n.id;
                if self.paint.inh_scratch.get(i).is_some_and(|h| h.in_cache())
                    || (self.tree.has_cache
                        && self
                            .paint
                            .cache_inside_scratch
                            .get(i)
                            .copied()
                            .unwrap_or(false))
                    || (has_keep && hooks::paint::keep_rec_has_instances(&self.paint, i, slot_cap))
                    || self.subtree_exiting(i)
                    || (has_culls
                        && node_in_eager_cull(
                            &self.tree,
                            self.commit.eager_scroll_cull.viewports(),
                            &cull_roots,
                            cull_len,
                            cull_overflow,
                            i,
                        ))
                    || (!self.motion.reflow_widths.is_empty()
                        && self.motion.reflow_widths.contains_key(&id))
                    || (!self.motion.wrap_glides.is_empty()
                        && self.motion.wrap_glides.contains_key(&id))
                    || self.scene.store().is_node_animating(id)
                {
                    continue;
                }
                is_paragraphs
            };
            let id = self.tree.node(i).id;
            let n_mut = self.tree.node_mut(i);
            n_mut.set_text_layout(None);
            n_mut.set_layout_released(true);
            if is_paragraphs {
                self.paint.text_rows.remove(&id);
            }
            released_any = true;
        }
        if released_any {
            self.tree.has_released_text_layouts = true;
            self.tree.text_release_gen = self.tree.text_release_gen.wrapping_add(1);
        } else if !any_already_released {
            self.tree.has_released_text_layouts = false;
        }
    }

    /// Lazily rematerializes a single node whose `TextLayout` was released at idle rest without
    /// mutating `n.epoch`, `n.text_epoch`, `n.taffy`, `LayoutStore::boxes`, or `commit.dirty`.
    #[inline]
    #[doc(hidden)]
    pub fn ensure_text_layout(&mut self, i: usize) {
        if self.tree.get_node(i).is_some_and(Node::layout_released) {
            self.ensure_text_layout_cold(i);
        }
    }

    #[cold]
    #[inline(never)]
    fn ensure_text_layout_cold(&mut self, i: usize) {
        let RuntimeCore {
            text,
            tree,
            commit,
            env,
            ..
        } = self;
        let (node, tables, local_overrides, exiting_boxes, hidden_boxes, root_origins) =
            tree.split_node_mut(i);
        let geom = types::NodeGeom::curr(
            &commit.layout,
            local_overrides,
            exiting_boxes,
            hidden_boxes,
            root_origins,
        );
        if ensure_node_text_layout(text, node, tables, geom, env.scale) {
            tree.text_release_gen = tree.text_release_gen.wrapping_add(1);
        }
    }

    /// Lazily rematerializes any released text layouts inside the present subtree rooted at `root`.
    #[inline]
    #[doc(hidden)]
    pub fn ensure_text_layouts_in_subtree(&mut self, root: usize) {
        if !self.tree.has_released_text_layouts {
            return;
        }
        if !self.tree.is_present(root) {
            return;
        }
        if self.tree.topo_is_synced() {
            let mut cur = Some(root);
            while let Some(j) = cur {
                cur = crate::runtime::input::next_preorder_descendant(&self.tree, root, true, j);
                self.ensure_text_layout(j);
            }
            return;
        }
        for j in 0..self.tree.slot_cap() {
            if self.tree.is_present(j) && self.tree.contains_descendant(root, j) {
                self.ensure_text_layout(j);
            }
        }
    }

    /// Lazily rematerializes the released text layout of the live node named `key` (or its entire
    /// subtree when `subtree` is `true`).
    #[inline]
    #[doc(hidden)]
    pub fn ensure_named_text_layout(&mut self, key: &str, subtree: bool) {
        if !self.tree.has_released_text_layouts {
            return;
        }
        if let Some(i) = self.live_named(None, key) {
            if subtree {
                self.ensure_text_layouts_in_subtree(i);
            } else {
                self.ensure_text_layout(i);
            }
        }
    }

    /// Lazily rematerializes every remaining released text layout in `self.tree`.
    #[inline]
    #[doc(hidden)]
    pub fn ensure_all_released_text_layouts(&mut self) {
        if !self.tree.has_released_text_layouts {
            return;
        }
        self.ensure_all_released_text_layouts_cold();
    }

    #[cold]
    #[inline(never)]
    fn ensure_all_released_text_layouts_cold(&mut self) {
        for i in 0..self.tree.slot_cap() {
            if self.tree.get_node(i).is_some_and(Node::layout_released) {
                self.ensure_text_layout_cold(i);
            }
        }
        self.tree.has_released_text_layouts = false;
    }

    /// Ensures released text layouts before drawing active `TextFlight`s; returns whether any
    /// text flights are active.
    #[inline]
    #[doc(hidden)]
    pub fn ensure_released_text_for_flights(&mut self) -> bool {
        if self.motion.flights().is_empty() {
            return false;
        }
        self.ensure_all_released_text_layouts();
        true
    }

    /// Ensures released text layouts inside `nodes` when element launches are pending; returns
    /// whether launches are pending.
    #[inline]
    #[doc(hidden)]
    pub fn prepare_launch_text_layouts(
        &mut self,
        nodes: &mut [Node],
        layout: &LayoutEngine,
        overrides: &HashMap<NodeId, MRect>,
        origins: &[[f32; 2]],
    ) -> bool {
        if !self.motion.launches().pending() {
            return false;
        }
        if self.tree.has_released_text_layouts {
            let geom =
                types::NodeGeom::curr(layout, overrides, &self.tree.exiting_boxes, &[], origins);
            let mut restored = false;
            for n in nodes.iter_mut() {
                restored |= ensure_node_text_layout(
                    &mut self.text,
                    n,
                    &self.tree.tables,
                    geom,
                    self.env.scale,
                );
            }
            if restored {
                self.tree.text_release_gen = self.tree.text_release_gen.wrapping_add(1);
            }
        }
        true
    }

    /// Ensures released text layouts for the first node matching flight selector `selector` (and
    /// its subtree when `subtree` is `true`, as used by `Tx::launch`).
    #[inline]
    #[doc(hidden)]
    pub fn ensure_released_text_for_selector(&mut self, selector: &str, subtree: bool) {
        if !self.tree.has_released_text_layouts {
            return;
        }
        let Some(i) = self
            .tree
            .find_slot(|n| crate::flight::selects(selector, &n.path, n.key.as_deref()))
        else {
            return;
        };
        if subtree {
            if self.tree.topo_is_synced() {
                let mut cur = Some(i);
                while let Some(j) = cur {
                    cur = crate::runtime::input::next_preorder_descendant(&self.tree, i, false, j);
                    self.ensure_text_layout(j);
                }
                return;
            }
            for j in 0..self.tree.slot_cap() {
                if self.tree.contains_descendant(i, j) {
                    self.ensure_text_layout(j);
                }
            }
        } else {
            self.ensure_text_layout(i);
        }
    }

    #[cold]
    #[inline(never)]
    fn ensure_released_text_for_tx_flights_cold(&mut self, tx: &crate::el::Tx) {
        let Some(cold) = tx.cold() else {
            return;
        };
        for (source, _) in &cold.text_flights {
            self.ensure_released_text_for_selector(source, false);
        }
        for req in &cold.launches {
            self.ensure_released_text_for_selector(&req.source, true);
        }
    }

    /// Ensures released text layouts for any `Tx::fly_text` or `Tx::launch` sources, then captures
    /// pending flights into `self.motion`.
    #[inline]
    #[doc(hidden)]
    pub fn capture_flights_from_tx(&mut self, tx: &mut crate::el::Tx) {
        if self.tree.has_released_text_layouts
            && tx
                .cold()
                .is_some_and(|c| !c.text_flights.is_empty() || !c.launches.is_empty())
        {
            self.ensure_released_text_for_tx_flights_cold(tx);
        }
        let tracing = self.tracing();
        self.motion.capture_flights(
            &self.tree,
            self.tree.geom(&self.commit.layout),
            &mut self.paint,
            &mut self.text,
            self.env.scale,
            self.viewport,
            self.t,
            tracing,
            tx,
        );
    }
}
