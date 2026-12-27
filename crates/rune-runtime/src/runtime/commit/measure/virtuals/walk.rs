//! Iterative `window_tree_axis` traversal with explicit post-order `ElFlags` propagation.

use std::rc::Rc;

use super::*;

use crate::runtime::commit::measure::scratch::{
    ScratchBuf, ScratchGuard, ScratchSlot, clear_shrink_string, rest_slot, take_slot, trim_slot,
    vec_cap_bytes,
};

#[derive(Default)]
struct WalkPathScratch {
    path: String,
    flags: Vec<ElFlags>,
}

impl ScratchBuf for WalkPathScratch {
    fn clear(&mut self) { self.path.clear(); self.flags.clear(); }
    fn cap(&mut self) { clear_shrink_string(&mut self.path, 512); crate::runtime::rest::shrink_clear(&mut self.flags, 64); }
    fn trim(&mut self) { clear_shrink_string(&mut self.path, 128); crate::runtime::rest::shrink_clear(&mut self.flags, 16); }
    fn retained_bytes(&self) -> usize { self.path.capacity().saturating_add(vec_cap_bytes(&self.flags)) }
}

rune_core::tls::thread_local! {
    static WALK_PATH_SCRATCH: std::cell::RefCell<ScratchSlot<WalkPathScratch>> =
        const { std::cell::RefCell::new(ScratchSlot::new()) };
}

fn rest_walk_path_scratch() { rest_slot(&WALK_PATH_SCRATCH); }
fn trim_walk_path_scratch() { trim_slot(&WALK_PATH_SCRATCH); }

#[inline]
fn take_walk_path_scratch() -> ScratchGuard<WalkPathScratch> {
    take_slot(&WALK_PATH_SCRATCH, rest_walk_path_scratch, trim_walk_path_scratch)
}

struct Pending<'a> {
    el: &'a mut El,
    parent_len: usize,
    index: usize,
    scroll: OwnedAxisScrollCtx,
    bounds_xy: (f32, f32),
    inert: bool,
    disabled: bool,
    selection_off: bool,
    freeze_while_selected: bool,
    in_secure: bool,
    group: Option<Rc<str>>,
    in_region: bool,
    parent_flow: crate::el::Flow,
}

#[allow(clippy::large_enum_variant)]
enum Step<'a> {
    Enter(Pending<'a>),
    Exit(&'a mut ElFlags),
}

impl Measurement<'_> {
    #[allow(clippy::too_many_arguments)]
    pub(super) fn window_tree_axis(
        &mut self,
        root: &mut El,
        parent: &str,
        index: usize,
        scroll: AxisScrollCtx<'_>,
        tx: &Tx,
        force_all: bool,
        bounds_xy: (f32, f32),
        inert: bool,
        disabled: bool,
        selection_off: bool,
        freeze_while_selected: bool,
        in_secure: bool,
        group: Option<&str>,
        parent_sx: bool,
        keep_windows: bool,
        in_region: bool,
        parent_flow: crate::el::Flow,
    ) {
        let _ = parent_sx;
        if !root.flags.has(ElFlags::HAS_VIRTUAL) {
            return;
        }
        let mut walk_scratch = take_walk_path_scratch();
        let WalkPathScratch { path: path_buf, flags: flags_stack } = &mut *walk_scratch;
        path_buf.push_str(parent);
        let mut stack = vec![Step::Enter(Pending {
            el: root,
            parent_len: path_buf.len(),
            index,
            scroll: OwnedAxisScrollCtx::from_ctx(scroll),
            bounds_xy,
            inert,
            disabled,
            selection_off,
            freeze_while_selected,
            in_secure,
            group: group.map(Rc::from),
            in_region,
            parent_flow,
        })];

        while let Some(step) = stack.pop() {
            let pending = match step {
                Step::Enter(p) => p,
                Step::Exit(el_flags) => {
                    let child_flags = flags_stack.pop().unwrap_or_default();
                    el_flags.propagate_from(child_flags);
                    if let Some(acc) = flags_stack.last_mut() {
                        acc.propagate_from(*el_flags);
                    }
                    continue;
                }
            };
            let el = pending.el;
            if !el.flags.has(ElFlags::HAS_VIRTUAL) {
                continue;
            }
            self.windowed_pass = true;
            let (flow, _) = crate::el::step_direction(pending.parent_flow, crate::el::DirEvent::of(el));
            path_buf.truncate(pending.parent_len);
            crate::runtime::commit::path::push_segment(path_buf, el.key.as_deref(), pending.index);
            let path = path_buf.as_str();
            let scroll_in = pending.scroll.as_ref();
            let el_instant = scroll_in.el_instant(el);
            let growth_link = scroll_in.pending_link(el, path);
            let scroll = scroll_in.enter_el(el, growth_link.as_ref(), el_instant);
            let group_ref = pending.group.as_deref();
            // A memo reused whole (live or warm-parked) whose lists mount what the last commit did
            // stays a placeholder, so flattening reuses or warm-splices its nodes, rows included.
            if keep_windows
                && self.keeps_windows(
                    el,
                    &path,
                    scroll,
                    tx,
                    force_all,
                    pending.bounds_xy,
                    group_ref,
                    pending.parent_flow,
                    pending.in_secure,
                )
            {
                if let Some(acc) = flags_stack.last_mut() {
                    acc.propagate_from(el.flags);
                }
                continue;
            }
            let memo_region = el
                .cold
                .memo_ref()
                .or_else(|| el.cold.get().and_then(|c| c.expanded_memo.as_deref()))
                .map(|b| b.region);
            let had_memo = el.cold.has_memo();
            let root_matches =
                el.memo_built().is_some_and(|b| memo_reuse::same_root_el(el, b, false));
            el.expand_memo();
            // Caller-applied modifiers on a memo root (e.g. `.opacity(..)` or `.py(..)` on a region
            // whose root is a `virtual_rows` list) must not be recorded as the memo's canonical slice.
            if had_memo && !root_matches && let Some(r) = el.cold.rare_get_mut_if_some() {
                r.expanded_memo = None;
            }
            let in_region = memo_region.unwrap_or(pending.in_region);
            let inert = pending.inert || el.style.is_hidden() || el.flags.has(ElFlags::INERT);
            // A culled row can't see the disabled ancestors above its list, so carry that gate down
            // to it as `inert` for focus: `collect_virtual_inputs` must clear the request it holds.
            let disabled = pending.disabled || el.cold.focus.disabled;
            let selection_off =
                crate::el::selection_off(el.cold.selection_enabled, pending.selection_off);
            let in_secure = pending.in_secure || el.cold.a11y.secure;
            let freeze_while_selected = !in_secure
                && crate::el::freeze_selected(
                    el.cold.freeze_while_selected,
                    pending.freeze_while_selected,
                );
            let bound_w = crate::el::virtual_list::width_bound(&el.style, pending.bounds_xy.0);
            let bound = crate::el::virtual_list::height_bound(&el.style, pending.bounds_xy.1);
            let is_virtual = el.cold.virtual_estimate.is_some();
            let is_virtual_items = el.cold.virtual_items.is_some();
            if let Some(estimate) = el.cold.virtual_estimate {
                assert!(
                    !is_virtual_items,
                    "element at {path:?} cannot combine `.virtual_items(..)` with `.virtualize(..)` / `.virtual_rows(..)`"
                );
                let can_flat_list = in_region && (!had_memo || root_matches);
                if keep_windows
                    && can_flat_list
                    && self.keeps_list_window(
                        el, &path, estimate, scroll, bound_w, tx, force_all, group_ref, flow,
                        in_secure,
                    )
                {
                    if let Some(acc) = flags_stack.last_mut() {
                        acc.propagate_from(el.flags);
                    }
                    continue;
                }
                let record_list_id = (can_flat_list && crate::memo::el_flatten_reusable(el))
                    .then(|| el.cold.virtual_rows.as_ref().map(|r| r.id))
                    .flatten();
                let w = match self.windowed.remove(path) {
                    Some(w) => w,
                    None => self.window(el, path, estimate, scroll, bound_w, tx, force_all, flow),
                };
                let source = el.cold.rare_get_mut_if_some().and_then(|r| r.virtual_rows.take());
                for (i, key) in w.renamed {
                    el.children[i].key.set_text(key);
                }
                if (cfg!(feature = "hot") || crate::el::used::virtual_grid_used())
                    && let Some((cols, cell_w)) = w.grid_columns
                {
                    if let Some(v) = self.virtuals.get_mut(path) {
                        v.apply_grid_style(&mut el.style, cols, cell_w, w.pad_start, w.pad_end);
                        let same_grid = (w.same && !v.keys.is_empty() && !v.shown.is_empty())
                            .then(|| self.tree.path_ids.get(path).copied())
                            .flatten();
                        self.tree.node_index.record_same_grid(same_grid);
                    }
                } else if w.horizontal {
                    el.style.set_pad_left(w.pad_start);
                    el.style.set_pad_right(w.pad_end);
                } else {
                    el.style.set_pad_top(w.pad_start);
                    el.style.set_pad_bottom(w.pad_end);
                }
                self.populate_virtual_children(
                    el,
                    &path,
                    source,
                    inert,
                    disabled,
                    selection_off,
                    freeze_while_selected,
                    in_secure,
                    group_ref,
                    flow,
                );
                if let Some(id) = record_list_id {
                    el.cold_mut().virtual_flat = crate::el::VirtualFlat::Record(id);
                }
            } else if let Some(source) = el.cold.virtual_items.clone() {
                assert!(
                    el.children.is_empty(),
                    "`.virtual_items(..)` at {path:?} builds its own items; it takes no children"
                );
                let enclosing = self.retained.enclosing_id(&path);
                let build = |this: &mut Self| {
                    this.virtual_items.populate_rebuild(
                        &path,
                        source,
                        force_all,
                        this.focused,
                        this.key_diagnostics,
                        this.virtual_culled,
                    )
                };
                el.children = match enclosing {
                    Some(region_id) => crate::memo::in_retained_region(region_id, || build(self)),
                    None => build(self),
                };
                for c in &el.children {
                    el.flags.propagate_from(c.flags);
                }
            }
            if !el.children.iter().any(|c| c.flags.has(ElFlags::HAS_VIRTUAL)) {
                if let Some(acc) = flags_stack.last_mut() {
                    acc.propagate_from(el.flags);
                }
                continue;
            }
            let scrolls_y = el.cold.scroll.is_some() && el.cold.scroll_axes.y();
            let scrolls_x = el.cold.scroll.is_some() && el.cold.scroll_axes.x();
            let bounds_x =
                crate::el::virtual_list::child_bounds_x(&el.style, scrolls_x, bound_w, &el.children);
            let bounds =
                crate::el::virtual_list::child_bounds(&el.style, scrolls_y, bound, &el.children);
            // A virtual stack windows against the nearest scroll viewport around it, its rows' lists
            // included: a list in a row windows against the same viewport (`VirtualList::nested`).
            let (scroll, sole_in_flow_idx) = scroll.step_for_children(
                path,
                el,
                &el.children,
                scrolls_y,
                is_virtual,
                bound_w,
                bound,
                flow,
            );
            let parent_len = path.len();
            let child_group = if el.flags.has(ElFlags::SELECTION_GROUP) {
                Some(Rc::from(path))
            } else {
                pending.group
            };
            let el_flags = &mut el.flags;
            let children = &mut el.children;
            flags_stack.push(ElFlags::default());
            stack.push(Step::Exit(el_flags));
            for (i, child) in children.iter_mut().enumerate().rev() {
                if !child.flags.has(ElFlags::HAS_VIRTUAL) {
                    continue;
                }
                let child_scroll =
                    OwnedAxisScrollCtx::from_ctx(scroll.for_child(sole_in_flow_idx == Some(i)));
                let cb = (bounds_x.of(child), bounds.of(child));
                stack.push(Step::Enter(Pending {
                    el: child,
                    parent_len,
                    index: i,
                    scroll: child_scroll,
                    bounds_xy: cb,
                    inert,
                    disabled,
                    selection_off,
                    freeze_while_selected,
                    in_secure,
                    group: child_group.clone(),
                    in_region,
                    parent_flow: flow,
                }));
            }
        }
    }
}
