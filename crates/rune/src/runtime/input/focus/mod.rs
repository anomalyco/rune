//! Focus is keyed retained state. Platform AX can read the same flags as the inspector.

use super::*;
use crate::edit::Key;

mod keys;
mod query;
mod set;
mod sync;

/// Groups whose items stack vertically: only Up and Down move between them.
const VERTICAL_ROLES: [&str; 4] = ["menu", "listbox", "list", "tree"];

/// Groups that move to the item whose label the user types.
const TYPE_SELECT_ROLES: [&str; 5] = ["menu", "listbox", "list", "tree", "tablist"];

/// Without Full Keyboard Access, Tab still visits lists inside these groups.
const LIST_ROLES: [&str; 4] = ["listbox", "list", "tree", "grid"];

/// Groups where Page Up and Page Down move by the items their scroll view shows; elsewhere the
/// keys page the scroll view itself.
const PAGED_ROLES: [&str; 2] = ["menu", "listbox"];

/// Tables and outlines stop at their ends (NSTableView); menus, popups and segments wrap.
const CLAMPED_ROLES: [&str; 3] = ["list", "tree", "grid"];

/// Roles whose pressable elements are Tab stops under `Cx::web_focus`, as HTML's buttons,
/// links and form controls are, and the items of trees and grids, which a reader moves through
/// by arrows once their group has focus (`El::focus_group` keeps the group one Tab stop).
/// Roles F6 cycles between, as a browser's and Windows' pane navigation does.
const LANDMARK_ROLES: [&str; 6] = ["banner", "navigation", "main", "complementary", "form", "search"];

const PRESSABLE_ROLES: [&str; 9] = ["button", "link", "tab", "checkbox", "switch", "radio", "combobox", "treeitem", "gridcell"];

/// The innermost open modal and the nodes input may reach while it shows: its subtree, the
/// popovers anchored inside it, and the window's caption buttons.
pub(in crate::runtime) struct ModalScope {
    index: usize,
    members: Vec<bool>,
}

/// Whether node `i` in `nodes` is not inert and has positive opacity along its ancestor chain.
fn node_visible(nodes: &[Node], i: usize) -> bool {
    #[cfg(test)]
    note_ancestor_walk();
    let n = &nodes[i];
    !n.inert && n.vis.opacity > 0.0
        && std::iter::successors(n.parent, |&p| nodes[p].parent).all(|p| !nodes[p].inert && nodes[p].vis.opacity > 0.0)
}

/// Whether any ancestor of node `i` in `nodes` is hard-disabled (`El::disabled`, which sets
/// `focus.disabled`; `El::aria_disabled` leaves `focus.disabled` false).
pub(super) fn ancestor_disabled(nodes: &[Node], i: usize) -> bool {
    #[cfg(test)]
    note_ancestor_walk();
    std::iter::successors(nodes[i].parent, |&p| nodes[p].parent)
        .any(|p| nodes[p].focus.disabled)
}

/// Whether node `i` in `nodes` has a non-zero laid-out box.
fn node_sized(nodes: &[Node], i: usize) -> bool {
    nodes[i].local.w > 0.0 && nodes[i].local.h > 0.0
}

/// Whether node `i` in `nodes` is visible and has a non-zero laid-out box.
fn node_shown(nodes: &[Node], i: usize) -> bool {
    node_sized(nodes, i) && node_visible(nodes, i)
}

/// Whether `ev` navigates (Tab, an arrow, Home, End, Page Up or Page Down, unmodified but for
/// Shift), which shows focus from then on, as CSS `:focus-visible` after keyboard navigation.
/// Other keys keep whatever showed: Space on a clicked button, Escape, or typing shows no ring.
/// Type-select shows it when it moves focus.
pub(in crate::runtime) fn navigates(ev: &KeyEvent) -> bool {
    !(ev.mods.cmd || ev.mods.ctrl || ev.mods.alt || ev.mods.logo)
        && matches!(ev.key, Key::Tab | Key::Up | Key::Down | Key::Left | Key::Right | Key::Home | Key::End | Key::PageUp | Key::PageDown)
}

/// Whether the app-owned `TextEdit` differs from what [`sync_input_focus`] would write for this
/// field at focus state `focused`, checked against `input.model_flags` so an idle focused field
/// does not mutably borrow (and dirty) a `Tracked<TextEdit>` on unrelated commits.
fn input_needs_sync(input: &crate::el::InputSpec, focused: bool, sync_single_line: bool) -> bool {
    let m = input.model_flags;
    m.focused != focused
        || input.edit.focused != focused
        || (!focused && m.composing)
        || (input.edit.is_secure() && !m.secure)
        || input.revealed_override.is_some_and(|r| m.revealed != r)
        || input.line_home_end_override.is_some_and(|l| m.line_home_end != l)
        || (sync_single_line && m.single_line != input.single_line)
}

/// Pushes focus (and a secure flag) into an input's app-owned editor and mirrors it back.
fn sync_input_focus(input: &mut crate::el::InputSpec, states: crate::states::States<'_>, focused: bool) -> bool {
    let Some(access) = &input.access else {
        input.edit.focused = focused;
        input.model_flags.focused = focused;
        return false;
    };
    let edit = access(states);
    let mut changed = false;
    if input.edit.is_secure() && !edit.is_secure() {
        edit.set_secure(true);
        changed = true;
    }
    if edit.is_single_line() != input.single_line {
        changed = true;
    }
    edit.set_single_line(input.single_line);
    edit.set_max_len(input.max_len);
    if let Some(revealed) = input.revealed_override
        && edit.is_revealed() != revealed
    {
        edit.set_revealed(revealed);
        changed = true;
    }
    if let Some(line_home_end) = input.line_home_end_override
        && edit.line_home_end() != line_home_end
    {
        edit.set_line_home_end(line_home_end);
        changed = true;
    }
    if edit.focused != focused || (!focused && edit.is_composing()) {
        edit.focused = focused;
        if !focused { edit.cancel_composition(); }
        edit.break_history_group();
        changed = true;
    }
    input.model_flags = crate::el::InputModelFlags::of(edit);
    if edit.is_secure() {
        // Drop the previous copy whole so `TextEdit::drop` wipes its buffer instead of freeing
        // old bytes unwiped on growth or leaving them in spare capacity on shrink/clear.
        input.edit = edit.clone();
    } else {
        // Into the copy's own buffer: a long draft's field is copied without a new allocation, and
        // without wiping the old one.
        let mut text = std::mem::take(&mut input.edit.text);
        let kept = std::mem::take(&mut edit.text);
        input.edit = edit.clone();
        edit.text = kept;
        text.clone_from(&edit.text);
        input.edit.text = text;
    }
    changed
}

/// Whether node `i` in `nodes` is a landmark F6 cycles between.
fn is_landmark(nodes: &[Node], i: usize) -> bool {
    let n = &nodes[i];
    LANDMARK_ROLES.contains(&n.role) || (n.role == "region" && n.label.as_deref().is_some_and(|l| !l.trim().is_empty()))
}

/// Node `j` is node `i` or inside it.
fn path_inside(nodes: &[Node], j: usize, i: usize) -> bool {
    let (p, root) = (nodes[j].path.as_str(), nodes[i].path.as_str());
    p == root || root.is_empty() || (p.len() > root.len() && p.starts_with(root) && p.as_bytes()[root.len()] == b'/')
}

/// The innermost landmark around node `i`, for F6 to come back to what had focus in it.
fn landmark_of(nodes: &[Node], mut i: usize) -> Option<usize> {
    loop {
        if is_landmark(nodes, i) { return Some(i); }
        i = nodes[i].parent?;
    }
}

impl ModalScope {
    fn build(nodes: &[Node], is_exiting: impl Fn(usize) -> bool, is_unmounted: impl Fn(usize) -> bool) -> Option<Self> {
        let index = nodes.iter().enumerate().rev()
            .find(|(i, n)| n.handlers.get().is_some_and(|h| h.modal.is_some()) && !is_exiting(*i) && !is_unmounted(*i)).map(|(i, _)| i)?;
        // The caption buttons are the window's, not the view's: a modal in the view leaves them
        // to the pointer and assistive technology, as the native ones are. So are a Linux
        // frame's resize edges (`titlebar::linux`).
        let caption = |n: &Node| matches!(n.key.as_deref(), Some(crate::titlebar::BUTTONS_KEY | crate::titlebar::EDGES_KEY))
            && n.parent.is_some_and(|p| nodes[p].key.as_deref() == Some(crate::titlebar::FRAME_KEY));
        let mut members: Vec<bool> = nodes.iter().enumerate().map(|(i, n)| i == index || caption(n)).collect();
        // Portals are root siblings. Follow their anchor ownership, including chained
        // popovers, rather than requiring their layout parent to be the modal.
        loop {
            let mut changed = false;
            for (i, n) in nodes.iter().enumerate() {
                if members[i] || is_exiting(i) || is_unmounted(i) { continue; }
                let parent_inside = n.parent.is_some_and(|p| members[p]);
                let anchor_inside = n.above.as_ref().is_some_and(|a| nodes.iter().enumerate()
                    .any(|(j, anchor)| anchor.key.as_deref() == Some(&a.key) && members[j]));
                if parent_inside || anchor_inside { members[i] = true; changed = true; }
            }
            if !changed { break; }
        }
        Some(Self { index, members })
    }
}

/// `descendant` is `ancestor` or inside it along `/`-separated path segments.
fn path_holds(ancestor: &str, descendant: &str) -> bool {
    !ancestor.is_empty()
        && descendant.strip_prefix(ancestor).is_some_and(|rest| rest.is_empty() || rest.starts_with('/'))
}

/// Yields `path` and each of its `/`-separated ancestor paths, innermost to outermost.
fn ancestor_paths(mut path: &str) -> impl Iterator<Item = &str> {
    std::iter::from_fn(move || {
        if path.is_empty() { return None; }
        let cur = path;
        path = match path.rfind('/') {
            Some(slash) => &path[..slash],
            None => "",
        };
        Some(cur)
    })
}

/// The rescue's pick for [`RuntimeCore::focus_fallback`] and [`RuntimeCore::fallback_in_new`]:
/// `scopes` are the containers that survived, nearest first, each with the end of its
/// descendants' span (indices in document order; `at` lost focus). In each container, the next
/// control after `at` and then the one before, then the container itself. A Tab stop that lost
/// focus is handed only to Tab stops (`tab`) while any container out to the root has one; only
/// then to any control (`any`). Anything else hands focus to any control. Focus that was in a
/// roving group goes first to another of that group's items (`item`), whatever it was.
fn rescue(lost_tab_stop: bool, at: usize, scopes: &[(usize, usize)], item: &dyn Fn(usize) -> Option<usize>, tab: &dyn Fn(usize) -> Option<usize>, any: &dyn Fn(usize) -> Option<usize>) -> Option<usize> {
    let pass = |ok: &dyn Fn(usize) -> Option<usize>| scopes.iter().find_map(|&(s, end)| {
        (at + 1..end).find_map(ok).or_else(|| (s + 1..at).rev().find_map(ok)).or_else(|| ok(s))
    });
    pass(item).or_else(|| if lost_tab_stop { pass(tab).or_else(|| pass(any)) } else { pass(any) })
}

#[cfg(test)]
thread_local! {
    static ANCESTOR_WALKS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

#[cfg(test)]
fn note_ancestor_walk() {
    ANCESTOR_WALKS.with(|c| c.set(c.get() + 1));
}

#[cfg(test)]
fn count_ancestor_walks<R>(f: impl FnOnce() -> R) -> (R, usize) {
    ANCESTOR_WALKS.with(|c| c.set(0));
    let out = f();
    let count = ANCESTOR_WALKS.with(|c| c.get());
    (out, count)
}

#[cfg(test)]
#[path = "../focus_tests.rs"]
mod tests;

#[cfg(test)]
#[path = "../focus_key_tests.rs"]
mod key_tests;

#[cfg(test)]
#[path = "../focus_change_tests.rs"]
mod change_tests;

#[cfg(test)]
#[path = "../focus_tab_view_tests.rs"]
mod tab_view_tests;

#[cfg(test)]
#[path = "../focus_tracked_tests.rs"]
mod tracked_tests;
