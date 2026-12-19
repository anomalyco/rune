//! Expanding [`El::retained`](crate::El::retained) containers during a full rebuild: each
//! region's builder runs once in its own scope and its subtree is staged for later splices.
use crate::el::ElFlags;
use crate::memo::retained::StagedRegion;

use super::*;

/// Maximum recursive expansion depth for nested `RetainedRegion` elements during full `Rebuild`.
const MAX_NESTED_DEPTH: u8 = 32;

impl Measurement<'_> {
    /// Expands every [`El::retained`](crate::El::retained) container encountered in `root` during
    /// a full rebuild (`O(1)` no-op when `root` carries no unexpanded retained regions).
    ///
    /// When `before_window` is `true`, eager [`.virtualize()`](crate::El::virtualize) containers
    /// defer expanding their children until after `window_tree` culls offscreen rows so offscreen
    /// retained regions are never expanded or staged.
    #[inline]
    #[doc(hidden)] pub fn expand_retained(
        &mut self,
        root: &mut El,
        cx_out: &mut cx::CxCore,
        before_window: bool,
    ) {
        if !retained_region_active() {
            return;
        }
        #[cfg(feature = "hot")]
        if root.flags.has(ElFlags::HAS_RETAINED) {
            crate::el::used::mark_retained_region();
        }
        self.expand_retained_cold(root, cx_out, before_window);
    }

    #[cold]
    #[inline(never)]
    fn expand_retained_cold(
        &mut self,
        root: &mut El,
        cx_out: &mut cx::CxCore,
        before_window: bool,
    ) {
        if before_window {
            self.retained.begin_staging();
        }
        if !root.flags.has(ElFlags::HAS_RETAINED) {
            return;
        }
        self.expand_retained_node(root, "", 0, cx_out, 0, true, before_window);
    }

    /// `O(1)` check for whether `el` contains any unexpanded [`El::retained`](crate::El::retained)
    /// container directly in its subtree (excluding nested `El::portal` attachments, handled when
    /// those finalize).
    #[inline]
    #[doc(hidden)] pub fn may_have_retained_in(el: &El) -> bool {
        retained_region_active() && el.flags.has(ElFlags::HAS_RETAINED)
    }

    /// Expands any [`El::retained`](crate::El::retained) containers under `el` using `parent` and
    /// `index` as its resolved tree path prefix (used inside `finalize_portal_content` because
    /// portal content lives outside `el.children` during the initial root expansion pass).
    #[inline]
    #[doc(hidden)] pub fn expand_retained_subtree(
        &mut self,
        el: &mut El,
        parent: &str,
        index: usize,
        cx_out: &mut cx::CxCore,
        before_window: bool,
    ) {
        if !retained_region_active() {
            return;
        }
        #[cfg(feature = "hot")]
        if el.flags.has(ElFlags::HAS_RETAINED) {
            crate::el::used::mark_retained_region();
        }
        self.expand_retained_subtree_cold(el, parent, index, cx_out, before_window);
    }

    #[cold]
    #[inline(never)]
    fn expand_retained_subtree_cold(
        &mut self,
        el: &mut El,
        parent: &str,
        index: usize,
        cx_out: &mut cx::CxCore,
        before_window: bool,
    ) {
        self.expand_retained_node(el, parent, index, cx_out, 0, false, before_window);
    }

    #[allow(clippy::too_many_arguments)]
    fn expand_retained_node(
        &mut self,
        el: &mut El,
        parent: &str,
        index: usize,
        cx_out: &mut cx::CxCore,
        depth: u8,
        allow_sibling_reuse: bool,
        before_window: bool,
    ) -> (bool, bool) {
        if !el.flags.has(ElFlags::HAS_RETAINED) {
            return (el.flags.has(ElFlags::HAS_VIRTUAL), el.flags.has(ElFlags::HAS_PORTAL));
        }
        if depth >= MAX_NESTED_DEPTH {
            el.flags.set(ElFlags::HAS_RETAINED, false);
            return (el.flags.has(ElFlags::HAS_VIRTUAL), el.flags.has(ElFlags::HAS_PORTAL));
        }
        let own_retained = el.cold.get().is_some_and(|c| c.retained.is_some());
        if !own_retained
            && el.children.is_empty()
            && el.cold.memo_ref().is_some_and(|b| !b.has_retained)
        {
            el.flags.set(ElFlags::HAS_RETAINED, false);
            return (el.flags.has(ElFlags::HAS_VIRTUAL), el.flags.has(ElFlags::HAS_PORTAL));
        }
        let retained_plan_built = memo_reuse::take_retained_sibling_candidate(el, allow_sibling_reuse && !own_retained);
        if el.cold.memo_ref().is_some_and(|b| b.has_retained) {
            el.expand_memo();
        }
        let path = node_path(parent, el.key.as_deref(), index);
        let mut child_has_virtual = el.flags.has(ElFlags::HAS_VIRTUAL);
        let mut child_has_portal = el.flags.has(ElFlags::HAS_PORTAL);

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
            let menubar = self.has_native_menubar;
            let ((mut child, mut child_cx), region_replayed) =
                crate::memo::in_retained_region_reads(spec.id, || {
                    crate::runtime::with_provided(spec.provided.as_ref(), || {
                        input::focus::access_keys::with_keyboard_cues(cues, || {
                            input::focus::access_keys::with_native_menubar(menubar, || {
                                (spec.builder)(state, sub_cx)
                            })
                        })
                    })
                });
            let region_reads = crate::memo::RetainedRegionReads {
                window_size: child_cx.window_size_read.get(),
                window_focused: child_cx.window_focused_read.get(),
                system_screen_reader: child_cx.system_screen_reader_read.get(),
                clock_generation: child_cx.clock_generation_read.get(),
                keyboard_inset: child_cx.keyboard_inset_read.get(),
                blur_allowed: child_cx.blur_allowed_read.get(),
                wall_wake: child_cx.wall_wake.get(),
                keyboard_shift: None,
            }
            .merge(region_replayed);
            if let Some(policy) = region_reads.keyboard_shift {
                child_cx.defaults.keyboard_shift = policy;
                crate::memo::record_keyboard_shift(policy);
            } else {
                child_cx.defaults.keyboard_shift = cx_out.defaults.keyboard_shift;
            }
            child_cx.window_size_read.set(cx::WindowSizeRead::NONE);
            child_cx.window_focused_read.set(false);
            child_cx.system_screen_reader_read.set(false);
            child_cx.clock_generation_read.set(false);
            child_cx.keyboard_inset_read.set(false);
            child_cx.blur_allowed_read.set(false);
            child_cx.wall_wake.set(None);
            let child_path = node_path(&path, child.key.as_deref(), el.children.len());
            repair_child_keys(&mut child, &child_path, self.key_diagnostics);
            #[cfg(debug_assertions)]
            let snapshot = {
                let mut out = Vec::new();
                if crate::memo::verify::region_verify_enabled() {
                    crate::memo::print_el(&child, "", &mut out);
                }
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
            if child.flags.has(ElFlags::HAS_PORTAL) {
                child_has_portal = true;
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
                region_reads,
                #[cfg(debug_assertions)]
                snapshot,
            });
        }

        // Defer eager `.virtualize()` children until `window_tree` culls offscreen rows so
        // offscreen retained regions are never expanded or staged in the registry.
        let defer_eager_virtual_children = before_window
            && el.cold.get().is_some_and(|c| c.virtual_estimate.is_some() && c.virtual_rows.is_none())
            && !el.children.is_empty();
        if !defer_eager_virtual_children {
            let child_allow = allow_sibling_reuse && !own_retained;
            for (i, child) in el.children.iter_mut().enumerate() {
                let (cv, cp) = self.expand_retained_node(
                    child,
                    &path,
                    i,
                    cx_out,
                    depth.saturating_add(1),
                    child_allow,
                    before_window,
                );
                child_has_virtual |= cv;
                child_has_portal |= cp;
            }
        }
        if let Some(built) = retained_plan_built {
            memo_reuse::attach_retained_sibling_plan(el, &path, built, self.focused, self.retained);
        }
        el.flags.set(ElFlags::HAS_RETAINED, false);
        if child_has_virtual {
            el.flags.set(ElFlags::HAS_VIRTUAL, true);
        }
        if child_has_portal {
            el.flags.set(ElFlags::HAS_PORTAL, true);
        }
        (child_has_virtual, child_has_portal)
    }
}
