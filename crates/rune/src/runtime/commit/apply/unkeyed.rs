//! Unkeyed sibling shift detection: snaps reused unkeyed `Position::Absolute` siblings whose
//! layout rect jumped when their parent's unkeyed child count changed, and emits a one-time
//! per-parent debug / `key_warnings` diagnostic when an interactive reused unkeyed sibling shifts.

#[cfg(debug_assertions)]
use std::collections::BTreeSet;
#[cfg(debug_assertions)]
use std::sync::Mutex;

use super::*;

#[cfg(debug_assertions)]
static WARNED: Mutex<BTreeSet<String>> = Mutex::new(BTreeSet::new());

#[cfg(all(test, debug_assertions))]
thread_local! {
    static SCOPED_WARNED: std::cell::RefCell<Option<(BTreeSet<String>, usize)>> = const { std::cell::RefCell::new(None) };
}

#[cfg(debug_assertions)]
fn mark_warned(parent_path: String) -> bool {
    #[cfg(test)]
    if let Some(inserted) = SCOPED_WARNED.with(|slot| {
        slot.borrow_mut().as_mut().map(|(set, count)| {
            let inserted = set.insert(parent_path.clone());
            if inserted {
                *count += 1;
            }
            inserted
        })
    }) {
        return inserted;
    }
    crate::sync::lock_unpoisoned(&WARNED).insert(parent_path)
}

#[inline]
fn rect_changed(a: MRect, b: MRect) -> bool {
    const EPS: f32 = 1.0 / 64.0;
    (a.x - b.x).abs() > EPS
        || (a.y - b.y).abs() > EPS
        || (a.w - b.w).abs() > EPS
        || (a.h - b.h).abs() > EPS
}

/// Bitmask of input-handling capabilities on a single live (non-inert) node.
fn input_handler_mask(n: &Node) -> u32 {
    if n.inert {
        return 0;
    }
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
        if h.on_a11y_action.is_some() || h.custom_a11y_actions.is_some() { mask |= 1 << 18; }
        if h.key_layer.is_some() || h.on_escape.is_some() { mask |= 1 << 19; }
    }
    mask
}

/// Whether any descendant of `root` in DFS-preorder `nodes` takes input.
fn subtree_takes_input(nodes: &[Node], root: usize) -> bool {
    nodes[root + 1..]
        .iter()
        .take_while(|n| n.parent >= Some(root))
        .any(|n| input_handler_mask(n) != 0)
}

#[inline]
fn old_is_unkeyed(old: &Node, nodes: &[Node], node_index: &NodeIndex) -> bool {
    if old.is_moved_stub() {
        node_index.get(&old.id).is_some_and(|&ni| nodes[ni].key.is_none())
    } else {
        old.key.is_none()
    }
}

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

/// Detects parents whose unkeyed child count changed since the previous commit:
/// - Marks reused unkeyed `Position::Absolute` siblings whose layout rect jumped in `snap` so
///   `apply` lands their `prop::FRAME` with `LayoutAnim::INSTANT` instead of sliding them across
///   their neighbour's box (leaving in-flow flex sibling animations untouched).
/// - In debug builds (and whenever `key_warnings` is enabled), emits a one-time warning per parent
///   when a reused unkeyed child at unkeyed index `< min(old_unkeyed, new_unkeyed)` takes input
///   and moved/resized or changed its role or handler-kind mask.
#[allow(clippy::too_many_arguments)]
pub(super) fn check_unkeyed_shifts(
    old_nodes: &[Node],
    nodes: &[Node],
    node_index: &NodeIndex,
    taffy: &LayoutEngine,
    key_warnings: &mut Option<Vec<String>>,
    old_unkeyed: &mut Vec<u32>,
    new_unkeyed: &mut Vec<u32>,
    snap: &mut Vec<bool>,
) {
    snap.clear();
    if old_nodes.is_empty() || nodes.is_empty() {
        return;
    }

    old_unkeyed.clear();
    old_unkeyed.resize(nodes.len(), 0);
    new_unkeyed.clear();
    new_unkeyed.resize(nodes.len(), 0);

    for old in old_nodes {
        let Some(op) = old.parent else { continue };
        if !old_is_unkeyed(old, nodes, node_index) {
            continue;
        }
        let Some(old_parent) = old_nodes.get(op) else { continue };
        if let Some(&new_p) = node_index.get(&old_parent.id) {
            old_unkeyed[new_p] = old_unkeyed[new_p].saturating_add(1);
        }
    }

    for n in nodes {
        let Some(p) = n.parent else { continue };
        if n.key.is_none() {
            new_unkeyed[p] = new_unkeyed[p].saturating_add(1);
        }
    }

    let any_changed = old_unkeyed
        .iter()
        .zip(new_unkeyed.iter())
        .any(|(&o, &n)| o != n && o > 0 && n > 0);
    if !any_changed {
        return;
    }

    let mut old_by_id: HashMap<NodeId, usize> = HashMap::default();
    for (o, old) in old_nodes.iter().enumerate() {
        let Some(op) = old.parent else { continue };
        let Some(old_parent) = old_nodes.get(op) else { continue };
        let Some(&new_p) = node_index.get(&old_parent.id) else { continue };
        let (oc, nc) = (old_unkeyed[new_p], new_unkeyed[new_p]);
        if oc == nc || oc == 0 || nc == 0 {
            continue;
        }
        if old_is_unkeyed(old, nodes, node_index) {
            old_by_id.insert(old.id, o);
        }
    }

    if old_by_id.is_empty() {
        return;
    }

    let check_warn = cfg!(debug_assertions) || key_warnings.is_some();
    let mut seen_unkeyed: HashMap<usize, u32> = HashMap::default();
    let mut parent_warned_this_commit: HashSet<usize> = HashSet::default();

    for (i, n) in nodes.iter().enumerate() {
        let Some(p) = n.parent else { continue };
        if n.key.is_some() {
            continue;
        }
        let (oc, nc) = (old_unkeyed[p], new_unkeyed[p]);
        if oc == nc || oc == 0 || nc == 0 {
            continue;
        }
        let counter = seen_unkeyed.entry(p).or_insert(0);
        let ord = *counter;
        *counter += 1;

        let Some(&o) = old_by_id.get(&n.id) else { continue };
        let old = &old_nodes[o];
        if old.parent.and_then(|op| old_nodes.get(op)).is_none_or(|op| op.id != nodes[p].id) {
            continue;
        }

        if taffy.style(n.taffy).position() == Position::Absolute && old.local != n.local {
            if snap.is_empty() {
                snap.resize(nodes.len(), false);
            }
            snap[i] = true;
        }

        if check_warn && ord < oc.min(nc) && !parent_warned_this_commit.contains(&p) {
            let new_mask = input_handler_mask(n);
            let (old_role, old_mask) = if old.is_moved_stub() {
                (n.role, new_mask)
            } else {
                (old.role, input_handler_mask(old))
            };
            let changed = rect_changed(old.local, n.local) || old_role != n.role || old_mask != new_mask;
            if changed
                && (new_mask != 0
                    || old_mask != 0
                    || subtree_takes_input(nodes, i)
                    || (!old.is_moved_stub() && subtree_takes_input(old_nodes, o)))
            {
                parent_warned_this_commit.insert(p);
                emit_warning(&nodes[p].path, &n.path, oc, nc, key_warnings);
            }
        }
    }
}

/// Isolates unkeyed-shift debug warn-once tracking on the current thread for the duration of a test.
#[cfg(all(test, debug_assertions))]
pub(super) struct WarningScope(Option<(BTreeSet<String>, usize)>);

#[cfg(all(test, debug_assertions))]
impl Drop for WarningScope {
    fn drop(&mut self) {
        SCOPED_WARNED.with(|slot| *slot.borrow_mut() = self.0.take());
    }
}

#[cfg(all(test, debug_assertions))]
pub(super) fn scope() -> WarningScope {
    WarningScope(SCOPED_WARNED.with(|slot| slot.borrow_mut().replace((BTreeSet::new(), 0))))
}

#[cfg(all(test, debug_assertions))]
pub(super) fn warned_at(needle: &str) -> bool {
    if let Some(found) = SCOPED_WARNED.with(|slot| slot.borrow().as_ref().map(|(set, _)| set.iter().any(|site| site.contains(needle)))) {
        return found;
    }
    crate::sync::lock_unpoisoned(&WARNED).iter().any(|site| site.contains(needle))
}

#[cfg(all(test, debug_assertions))]
pub(super) fn warn_count() -> usize {
    SCOPED_WARNED.with(|slot| slot.borrow().as_ref().map_or(0, |(_, count)| *count))
}

#[cfg(test)]
#[path = "unkeyed_tests.rs"]
mod tests;
