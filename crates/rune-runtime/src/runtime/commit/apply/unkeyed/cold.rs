//! Outlined cold diagnostics and per-parent shift inspection for [`super`] unkeyed sibling shift
//! detection, plus scratch shrinking.

#[cfg(debug_assertions)]
use std::collections::BTreeSet;
#[cfg(debug_assertions)]
use std::sync::Mutex;

use super::*;

#[cfg(debug_assertions)]
static WARNED: Mutex<BTreeSet<String>> = Mutex::new(BTreeSet::new());

#[cfg(all(any(test, feature = "test-helpers"), debug_assertions))]
rune_core::tls::thread_local! {
    static SCOPED_WARNED: std::cell::RefCell<Option<(BTreeSet<String>, usize)>> = const { std::cell::RefCell::new(None) };
}

#[cfg(debug_assertions)]
fn mark_warned(parent_path: String) -> bool {
    #[cfg(any(test, feature = "test-helpers"))]
    if let Some(inserted) = SCOPED_WARNED.with(|slot| {
        slot.borrow_mut().as_mut().map(|(set, count)| {
            let inserted = set.insert(parent_path.clone());
            if inserted { *count += 1; }
            inserted
        })
    }) {
        return inserted;
    }
    crate::sync::lock_unpoisoned(&WARNED).insert(parent_path)
}

#[cfg(all(any(test, feature = "test-helpers"), debug_assertions))]
pub(super) fn enter_scope() -> Option<(BTreeSet<String>, usize)> {
    SCOPED_WARNED.with(|slot| slot.borrow_mut().replace((BTreeSet::new(), 0)))
}

#[cfg(all(any(test, feature = "test-helpers"), debug_assertions))]
pub(super) fn exit_scope(prev: Option<(BTreeSet<String>, usize)>) {
    SCOPED_WARNED.with(|slot| *slot.borrow_mut() = prev);
}

#[cfg(all(any(test, feature = "test-helpers"), debug_assertions))]
pub(super) fn warned_at(needle: &str) -> bool {
    if let Some(found) = SCOPED_WARNED.with(|slot| slot.borrow().as_ref().map(|(set, _)| set.iter().any(|site| site.contains(needle)))) {
        return found;
    }
    crate::sync::lock_unpoisoned(&WARNED).iter().any(|site| site.contains(needle))
}

#[cfg(all(any(test, feature = "test-helpers"), debug_assertions))]
pub(super) fn warn_count() -> usize {
    SCOPED_WARNED.with(|slot| slot.borrow().as_ref().map_or(0, |(_, count)| *count))
}

#[inline]
fn rect_changed(a: MRect, b: MRect) -> bool {
    const EPS: f32 = 1.0 / 64.0;
    (a.x - b.x).abs() > EPS || (a.y - b.y).abs() > EPS || (a.w - b.w).abs() > EPS || (a.h - b.h).abs() > EPS
}

/// Bitmask of input-handling capabilities on a single live (non-inert) node.
#[cold] #[inline(never)]
fn input_handler_mask(n: &Node) -> u32 {
    if n.inert() { return 0; }
    let mut mask = 0u32;
    if n.input.is_some() { mask |= 1 << 0; }
    if n.focus.enabled { mask |= 1 << 1; }
    if let Some(h) = n.handlers.get() {
        if h.on_press.is_some() { mask |= 1 << 2; }
        if h.on_double_press.is_some() { mask |= 1 << 3; }
        if h.on_secondary_press.is_some() { mask |= 1 << 4; }
        if h.on_middle_press.is_some() { mask |= 1 << 5; }
        if h.on_hover.is_some() { mask |= 1 << 6; }
        if h.on_hover_change.is_some() { mask |= 1 << 7; }
        if h.on_pointer_move.is_some() { mask |= 1 << 8; }
        if h.pointer_lock.is_some() { mask |= 1 << 9; }
        if h.on_drag.is_some() { mask |= 1 << 10; }
        if h.drag_out.is_some() { mask |= 1 << 11; }
        if h.app_drag.is_some() { mask |= 1 << 12; }
        if h.edge_drags.is_some() { mask |= 1 << 13; }
        if h.drop.is_some() { mask |= 1 << 14; }
        if h.app_drop.is_some() { mask |= 1 << 15; }
        if h.modal.is_some() { mask |= 1 << 16; }
        if h.gestures.as_ref().is_some_and(|g| g.takes_gestures()) { mask |= 1 << 17; }
        if h.on_a11y_action.is_some() || h.on_a11y_text_action.is_some() || h.custom_a11y_actions.is_some() || h.on_magic_tap.is_some() { mask |= 1 << 18; }
        if h.key_layer.is_some() || h.on_escape.is_some() || h.on_back_gesture.is_some() || h.menu_bar_key.is_some() || h.menu_shortcut.is_some() || h.menu_shortcut_fallback.is_some() { mask |= 1 << 19; }
        if h.has_long_press() { mask |= 1 << 20; }
        if h.keymap.as_deref().is_some_and(|k| k.is_active()) { mask |= 1 << 21; }
        if h.has_modified_press() { mask |= 1 << 22; }
        if h.system_context_menu.is_some() { mask |= 1 << 23; }
        if h.selection_menu.is_some() { mask |= 1 << 24; }
    }
    mask
}

#[cold] #[inline(never)]
fn subtree_takes_input_tree(tree: &types::TreeState, root: usize) -> bool {
    tree.walk_present_from(root)
        .skip(1)
        .any(|s| input_handler_mask(tree.node(s)) != 0)
}

#[cold] #[inline(never)]
fn subtree_takes_input_old(old: types::OldTreeView<'_>, root: usize) -> bool {
    let limit = old.saved_slot_len();
    let mut cur = old.old_first_present_child(root);
    let mut steps = 0usize;
    while let Some(i) = cur {
        if steps >= limit {
            break;
        }
        steps += 1;
        if old.old_node(i).is_some_and(|n| input_handler_mask(n) != 0) {
            return true;
        }
        if let Some(fc) = old.old_first_present_child(i) {
            cur = Some(fc);
        } else {
            let mut walk = i;
            cur = loop {
                if walk == root {
                    break None;
                }
                let mut sib = old.old_topo(walk).next_sibling;
                while sib != types::TOPO_NONE {
                    let s = sib as usize;
                    if old.old_is_present(s) {
                        break;
                    }
                    sib = old.old_topo(s).next_sibling;
                }
                if sib != types::TOPO_NONE {
                    break Some(sib as usize);
                }
                let Some(p) = old.old_parent_of(walk) else { break None };
                walk = p;
            };
        }
    }
    false
}

#[cold] #[inline(never)]
fn emit_warning(
    parent_path: &str,
    child_path: &str,
    old_count: u32,
    new_count: u32,
    key_warnings: &mut Option<Vec<String>>,
) {
    let message = || {
        format!(
            "unkeyed sibling shift under {parent_path:?} ({old_count} -> {new_count} unkeyed \
             children; reused {child_path:?}): inserting or removing ahead of unkeyed siblings \
             reassigns their identity; give dynamic siblings .key(...)"
        )
    };
    if let Some(out) = key_warnings.as_mut() {
        out.push(message());
    }
    #[cfg(debug_assertions)]
    if mark_warned(parent_path.to_owned()) {
        eprintln!("rune: {} (debug builds only)", message());
    }
}

impl UnkeyedScratch {
    #[cold] #[inline(never)]
    pub(super) fn shrink_cold(&mut self) {
        if self.old_by_id.capacity() > 256 { self.old_by_id.shrink_to(256); }
        if self.abs_parents.capacity() > 128 { self.abs_parents.shrink_to(128); }
    }
}

#[allow(clippy::too_many_arguments)]
#[cold] #[inline(never)]
pub(super) fn check_parent_unkeyed_shift_cold(
    input: ShiftInputs<'_>,
    old_p: usize,
    new_p: usize,
    oc: u32,
    nc: u32,
    check_warn: bool,
    old_by_id: &mut HashMap<NodeId, usize>,
    snap: &mut Vec<bool>,
    key_warnings: &mut Option<Vec<String>>,
) {
    old_by_id.clear();
    for o in input.old.old_children(old_p) {
        if input.old.old_is_present(o)
            && let Some(old_n) = input.old.old_node(o)
            && old_n.key.is_none()
        {
            old_by_id.insert(old_n.id, o);
        }
    }
    if old_by_id.is_empty() {
        return;
    }
    let mut ord = 0u32;
    let mut warned = false;
    let min_count = oc.min(nc);
    let slot_cap = input.tree.slot_cap();
    for i in input.tree.children(new_p) {
        if !input.tree.is_present(i) {
            continue;
        }
        let n = input.tree.node(i);
        if n.key.is_some() {
            continue;
        }
        let cur_ord = ord;
        ord = ord.saturating_add(1);
        let Some(&o) = old_by_id.get(&n.id) else { continue };
        let Some(old_n) = input.old.old_node(o) else { continue };
        let is_abs = !n.in_flow() && input.taffy.style(n.taffy).position() == Position::Absolute;
        let old_rect = input.old_geom.local_of_old(&input.old, old_n);
        let new_rect = input.new_geom.local_tree(input.tree, i);
        if is_abs && old_rect != new_rect {
            if snap.is_empty() {
                snap.resize(slot_cap, false);
            }
            snap[i] = true;
        }
        if check_warn && cur_ord < min_count && !warned {
            let new_mask = input_handler_mask(n);
            let old_mask = input_handler_mask(old_n);
            let changed = rect_changed(old_rect, new_rect)
                || old_n.role() != n.role()
                || old_mask != new_mask;
            if changed
                && (new_mask != 0
                    || old_mask != 0
                    || subtree_takes_input_tree(input.tree, i)
                    || subtree_takes_input_old(input.old, o))
            {
                warned = true;
                emit_warning(&input.tree.node(new_p).path, &n.path, oc, nc, key_warnings);
            }
        }
    }
}
