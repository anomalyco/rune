//! Pure tree keyboard decoding ([`decode_tree_key`]) and visible-row flattening
//! ([`flatten_visible`]) shared by [`super::TreeState`] and custom headless trees.

use rune::{Key, KeyEvent};

use crate::list_nav::{NavAction, NavPolicy, allows_list_mods};

/// One flattened visible entry produced by [`flatten_visible`], carrying WAI-ARIA hierarchy and
/// 1-based sibling position metadata (`aria-level = depth + 1`, `aria-posinset`, `aria-setsize`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct VisibleTreeRow {
    pub node: usize,
    pub depth: u32,
    pub pos_in_set: usize,
    pub set_size: usize,
}

/// Flattens a tree into depth-first visible rows with 1-based sibling `pos_in_set` / `set_size`.
pub fn flatten_visible<'a>(
    roots: &[usize],
    children_of: impl Fn(usize) -> &'a [usize],
    is_expanded: impl Fn(usize) -> bool,
    is_shown: impl Fn(usize) -> bool,
) -> Vec<VisibleTreeRow> {
    let mut out = Vec::new();
    let mut stack: Vec<(usize, u32, usize, usize)> = Vec::new();
    // Pushes the shown siblings straight onto `stack` (no per-group scratch `Vec`), then reverses
    // them in place so the first sibling pops first, and fills in their 1-based positions.
    let push_siblings = |stack: &mut Vec<(usize, u32, usize, usize)>, ids: &[usize], depth: u32| {
        let base = stack.len();
        stack.extend(ids.iter().copied().filter(|&id| is_shown(id)).map(|id| (id, depth, 0, 0)));
        let group = &mut stack[base..];
        let set_size = group.len();
        group.reverse();
        for (k, entry) in group.iter_mut().enumerate() {
            entry.2 = set_size - k;
            entry.3 = set_size;
        }
    };
    push_siblings(&mut stack, roots, 0);
    while let Some((node, depth, pos_in_set, set_size)) = stack.pop() {
        out.push(VisibleTreeRow { node, depth, pos_in_set, set_size });
        if is_expanded(node) {
            push_siblings(&mut stack, children_of(node), depth + 1);
        }
    }
    out
}

/// Minimal state of the currently focused row passed to [`decode_tree_key`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TreeNodeState {
    pub is_branch: bool,
    pub expanded: bool,
    pub has_visible_children: bool,
    pub parent_row: Option<usize>,
}

/// Pure keyboard action decoded by [`decode_tree_key`] for custom headless trees.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TreeNavAction {
    Ignored,
    Consume,
    SelectAll,
    Activate { row: usize },
    Move { row: usize, extend: bool },
    Expand { row: usize },
    Collapse { row: usize },
    TypeAhead(String),
}

/// Decodes a [`KeyEvent`] according to the WAI-ARIA Tree View keyboard pattern:
/// - `ArrowUp` / `ArrowDown` / `Home` / `End` / `PageUp` / `PageDown` (with optional `Shift` extend)
/// - `ArrowRight` (`ArrowLeft` in RTL): expand closed branch or move to first visible child
/// - `ArrowLeft` (`ArrowRight` in RTL): collapse open branch or move to parent row
/// - `Enter` / `Space`: activate current row
/// - `Cmd+A` (when `multi`): select all visible rows
/// - Printable text: type-ahead jump
pub fn decode_tree_key(
    ev: &KeyEvent,
    len: usize,
    cursor: Option<usize>,
    page: usize,
    multi: bool,
    rtl: bool,
    node_at: impl FnOnce(usize) -> TreeNodeState,
) -> TreeNavAction {
    let m = ev.mods;
    if len == 0 || !allows_list_mods(m) {
        return TreeNavAction::Ignored;
    }
    let cursor = cursor.filter(|&r| r < len);
    if let Some(action) = NavPolicy::list(multi).space_activates().decode(ev, page) {
        return match action {
            NavAction::SelectAll => TreeNavAction::SelectAll,
            NavAction::Activate => cursor.map_or(TreeNavAction::Ignored, |row| TreeNavAction::Activate { row }),
            NavAction::Escape => TreeNavAction::Ignored,
            NavAction::Move { step, extend } => step
                .target(cursor, len, false)
                .map_or(TreeNavAction::Ignored, |row| TreeNavAction::Move { row, extend }),
        };
    }
    if m.cmd {
        return TreeNavAction::Ignored;
    }
    let key = match (&ev.key, rtl) {
        (Key::Left, true) => Key::Right,
        (Key::Right, true) => Key::Left,
        (k, _) => k.clone(),
    };
    match key {
        Key::Right | Key::Left if m.shift => TreeNavAction::Ignored,
        Key::Right => {
            let Some(r) = cursor else { return TreeNavAction::Move { row: 0, extend: false } };
            let st = node_at(r);
            if !st.is_branch {
                TreeNavAction::Consume
            } else if !st.expanded {
                TreeNavAction::Expand { row: r }
            } else if !st.has_visible_children {
                TreeNavAction::Consume
            } else {
                TreeNavAction::Move { row: (r + 1).min(len - 1), extend: false }
            }
        }
        Key::Left => {
            let Some(r) = cursor else { return TreeNavAction::Move { row: 0, extend: false } };
            let st = node_at(r);
            if st.is_branch && st.expanded {
                TreeNavAction::Collapse { row: r }
            } else if let Some(parent_row) = st.parent_row.filter(|&r| r < len) {
                TreeNavAction::Move { row: parent_row, extend: false }
            } else {
                TreeNavAction::Consume
            }
        }
        Key::Text(t) if !t.trim().is_empty() => TreeNavAction::TypeAhead(t),
        _ => TreeNavAction::Ignored,
    }
}
