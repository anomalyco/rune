//! Expanding [`El::retained`](crate::El::retained) containers during a full rebuild: each
//! region's builder runs once in its own scope and its subtree is staged for later splices.
use crate::el::ElFlags;
use crate::memo::retained::StagedRegion;

use super::*;

/// Maximum recursive expansion depth for nested `RetainedRegion` elements during full `Rebuild`.
const MAX_NESTED_DEPTH: u8 = 32;

impl Measurement<'_> {
    /// Expands every [`El::retained`](crate::El::retained) container encountered in `root` during
    /// a full rebuild (`O(1)` no-op when no retained region was created or reused in this pass).
    pub(in crate::runtime::commit) fn expand_retained(&mut self, root: &mut El, cx_out: &mut cx::CxCore) {
        if !crate::memo::take_retained_seen() {
            return;
        }
        self.expand_retained_node(root, "", 0, cx_out, 0, true);
        // Any nested `RetainedRegion` constructed during expansion was already expanded
        // recursively above; clear the flag so the post-`window_tree` pass stays an O(1) no-op
        // unless `window_tree` itself built a retained region inside a virtual row.
        let _ = crate::memo::take_retained_seen();
    }

    /// Cheap scan (`O(1)` across memo placeholders without retained descendants) checking whether
    /// `el` contains any unexpanded [`El::retained`](crate::El::retained) container directly in
    /// its subtree (excluding nested `El::portal` attachments, handled when those finalize).
    pub(in crate::runtime::commit) fn may_have_retained_in(el: &El) -> bool {
        el.cold.get().is_some_and(|c| c.retained.is_some())
            || el.cold.memo_ref().is_some_and(|b| b.has_retained)
            || el.children.iter().any(Self::may_have_retained_in)
    }

    /// Expands any [`El::retained`](crate::El::retained) containers under `el` using `parent` and
    /// `index` as its resolved tree path prefix (used inside `finalize_portal_content` because
    /// portal content lives outside `el.children` during the initial root expansion pass).
    pub(in crate::runtime::commit) fn expand_retained_subtree(
        &mut self,
        el: &mut El,
        parent: &str,
        index: usize,
        cx_out: &mut cx::CxCore,
    ) {
        self.expand_retained_node(el, parent, index, cx_out, 0, false);
        let _ = crate::memo::take_retained_seen();
    }

    fn expand_retained_node(
        &mut self,
        el: &mut El,
        parent: &str,
        index: usize,
        cx_out: &mut cx::CxCore,
        depth: u8,
        allow_sibling_reuse: bool,
    ) -> bool {
        if depth >= MAX_NESTED_DEPTH {
            return el.flags.has(ElFlags::HAS_VIRTUAL);
        }
        let own_retained = el.cold.get().is_some_and(|c| c.retained.is_some());
        if !own_retained
            && el.children.is_empty()
            && el.cold.memo_ref().is_some_and(|b| !b.has_retained)
        {
            return el.flags.has(ElFlags::HAS_VIRTUAL);
        }
        let retained_plan_built = memo_reuse::take_retained_sibling_candidate(el, allow_sibling_reuse && !own_retained);
        if el.cold.memo_ref().is_some_and(|b| b.has_retained) {
            el.expand_memo();
        }
        let path = node_path(parent, el.key.as_deref(), index);
        let mut child_has_virtual = el.flags.has(ElFlags::HAS_VIRTUAL);

        // Consume `retained` on expansion (`take()`) so a second pass after `window_tree` never
        // re-expands this container or pushes a duplicate child. `Built::placeholder` and
        // `expand_memo` already cloned cached memo elements before reaching here, so `MemoCache`
        // keeps its original descriptor intact for future warm hits.
        if let Some(spec) = el.cold.rare_get_mut_if_some().and_then(|r| r.retained.take()) {
            let had_static_children = !el.children.is_empty();
            let had_on_path = el.cold.get().is_some_and(|c| c.on_path.is_some());
            let mut sub_cx = self.fresh_cx();
            sub_cx.zoom = cx_out.zoom;
            sub_cx.reduced_motion = cx_out.reduced_motion;
            sub_cx.time_scale = cx_out.time_scale;
            sub_cx.defaults.clone_from(&cx_out.defaults);
            sub_cx.titlebar = cx_out.titlebar;
            sub_cx.provided.clone_from(&spec.provided);

            let state = self.app.states_ref();
            let cues = self.keyboard_cues;
            let (mut child, child_cx) = crate::memo::in_retained_region(spec.id, || {
                crate::runtime::with_provided(spec.provided.as_ref(), || {
                    input::focus::access_keys::with_keyboard_cues(cues, || {
                        (spec.builder)(state, sub_cx)
                    })
                })
            });
            let child_path = node_path(&path, child.key.as_deref(), el.children.len());
            repair_child_keys(&mut child, &child_path, self.key_diagnostics);
            #[cfg(debug_assertions)]
            let snapshot = {
                let mut out = Vec::new();
                crate::memo::print_el(&child, "", &mut out);
                out
            };
            if child_cx.caption_color.is_some() {
                cx_out.caption_color = child_cx.caption_color;
            }
            cx_out.titlebar = child_cx.titlebar;
            cx_out.absorb(child_cx);

            if child.flags.has(ElFlags::HAS_VIRTUAL) {
                child_has_virtual = true;
            }
            el.children.push(child);
            if had_static_children {
                repair_child_keys(el, &path, self.key_diagnostics);
            }
            self.retained.stage(StagedRegion {
                id: spec.id,
                path: path.clone(),
                hub: spec.hub.clone(),
                provided: spec.provided.clone(),
                builder: spec.builder.clone(),
                duplicate_in_pass: false,
                had_static_children,
                had_on_path,
                #[cfg(debug_assertions)]
                snapshot,
            });
        }

        let child_allow = allow_sibling_reuse && !own_retained;
        for (i, child) in el.children.iter_mut().enumerate() {
            child_has_virtual |=
                self.expand_retained_node(child, &path, i, cx_out, depth.saturating_add(1), child_allow);
        }
        if let Some(built) = retained_plan_built {
            memo_reuse::attach_retained_sibling_plan(el, &path, built, self.focused, self.retained);
        }
        if child_has_virtual {
            el.flags.set(ElFlags::HAS_VIRTUAL, true);
        }
        child_has_virtual
    }
}
