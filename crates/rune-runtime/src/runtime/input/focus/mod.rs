//! Focus is keyed retained state. Platform AX can read the same flags as the inspector.

use super::*;
use crate::edit::Key;

#[doc(hidden)] pub mod access_keys;
#[doc(hidden)] pub mod keys;
#[doc(hidden)] pub mod back_gesture;
#[doc(hidden)] pub mod link_focus;
#[doc(hidden)] pub mod magic_tap;
#[doc(hidden)] pub mod query;
#[doc(hidden)] pub mod set;
#[doc(hidden)] pub mod sync;
#[doc(hidden)] pub mod virtual_focus;
#[doc(hidden)] pub mod virtual_group;

#[doc(hidden)] pub use keys::FocusKeyOutcome;
#[doc(hidden)] pub use link_focus::ReportedLinkFocus;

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
const LANDMARK_ROLES: [&str; 6] = ["banner", "complementary", "form", "main", "navigation", "search"];

pub(crate) const PRESSABLE_ROLES: [&str; 9] = [
    "button", "checkbox", "combobox", "gridcell", "link", "radio", "switch", "tab", "treeitem",
];

const fn is_sorted_roles(roles: &[&str]) -> bool {
    let mut i = 1;
    while i < roles.len() {
        let (a, b) = (roles[i - 1].as_bytes(), roles[i].as_bytes());
        let len = if a.len() < b.len() { a.len() } else { b.len() };
        let mut j = 0;
        let mut ordered = a.len() < b.len();
        while j < len {
            if a[j] != b[j] {
                ordered = a[j] < b[j];
                break;
            }
            j += 1;
        }
        if !ordered {
            return false;
        }
        i += 1;
    }
    true
}

const _: () = assert!(is_sorted_roles(&LANDMARK_ROLES) && is_sorted_roles(&PRESSABLE_ROLES));

/// Invalidation stamp for per-build modal bounding boxes and overflow candidate lists.
#[derive(Clone, Copy, PartialEq, Eq)]
#[doc(hidden)] pub struct ModalGeomStamp {
    #[doc(hidden)] pub nodes_gen: u64,
    #[doc(hidden)] pub node_count: usize,
    #[doc(hidden)] pub grid_seq: u64,
    #[doc(hidden)] pub live_layout_gen: u64,
    #[doc(hidden)] pub scale_bits: u32,
    #[doc(hidden)] pub turn_len: usize,
}

/// Lazily computed per-build screen-space bounds and non-root-contained overflow indices for one
/// [`ActiveModal`], keeping outside pointer-move checks O(1) when nothing overflows the root/host.
#[derive(Default)]
#[doc(hidden)] pub struct ModalGeomCache {
    #[doc(hidden)] pub surface_stamp: Option<ModalGeomStamp>,
    #[doc(hidden)] pub surface_overflow_bbox: [f32; 4],
    #[doc(hidden)] pub surface_root_covered: bool,
    #[doc(hidden)] pub surface_overflow: Vec<usize>,
    #[doc(hidden)] pub host_stamp: Option<ModalGeomStamp>,
    #[doc(hidden)] pub host_overflow_bbox: [f32; 4],
    #[doc(hidden)] pub host_overflow: Vec<usize>,
    #[cfg(any(test, feature = "test-helpers"))]
    #[doc(hidden)] pub surface_rebuilds: usize,
    #[cfg(any(test, feature = "test-helpers"))]
    #[doc(hidden)] pub host_rebuilds: usize,
}

/// One active modal layer: its modal node index, optional host container (`None` = whole
/// window), its own live surface (`own`), the host nodes it isolates (`host_nodes`), and
/// compact pre-collected candidate node lists for O(K) pointer isolation checks.
#[doc(hidden)] pub struct ActiveModal {
    #[doc(hidden)] pub index: usize,
    #[doc(hidden)] pub host: Option<usize>,
    #[doc(hidden)] pub own: Box<[bool]>,
    #[doc(hidden)] pub host_nodes: Option<Box<[bool]>>,
    /// Ascending indices `j != index` in `own` qualifying as surface members (`above`,
    /// `takes_hit`, or `focus.enabled`). `index` itself is tested directly first.
    #[doc(hidden)] pub surface_nodes: Vec<usize>,
    /// Ascending indices `j != host` in `host_nodes` excluding `above.backdrop` overlays.
    #[doc(hidden)] pub host_surface_nodes: Vec<usize>,
    /// Lazily populated per-build geometry culling cache.
    #[doc(hidden)] pub geom_cache: std::cell::RefCell<ModalGeomCache>,
}

/// Active modal layer(s) and the combined reachability mask while any modal shows.
/// Layers are ordered outermost-first; the last entry is the topmost active modal.
#[doc(hidden)] pub struct ModalScope {
    #[doc(hidden)] pub layers: Vec<ActiveModal>,
    #[doc(hidden)] pub members: Box<[bool]>,
    /// Nodes blocked by the topmost active non-menu modal scope beneath an open menu modal
    /// (e.g. the frontmost dialog under an open menu), so `blocked_only_by_menu_modal` keeps
    /// what is behind that dialog out without letting shadowed rear dialogs block the front one.
    #[doc(hidden)] pub outer_non_menu_blocked: Option<Box<[bool]>>,
    /// Nodes blocked by the topmost active non-`wheel_through` modal beneath a `modal_wheel_through` modal.
    #[doc(hidden)] pub outer_wheel_blocked: Option<Box<[bool]>>,
    #[doc(hidden)] pub has_window_modal: bool,
    /// Live nodes exempt from modal isolation (built-in frame chrome or `El::modal_exempt`, plus
    /// their non-hidden descendants and non-modal anchored/portaled overlays), or `None` when none exist.
    #[doc(hidden)] pub exempt: Option<Box<[bool]>>,
    /// Ascending indices in `exempt` qualifying as hit/drag surfaces during frame-0 opacity fades.
    #[doc(hidden)] pub exempt_surface_nodes: Vec<usize>,
    /// `TreeState::nodes_gen` when this scope was built; mismatch falls back to full scan.
    #[doc(hidden)] pub nodes_gen: u64,
}

/// Sequential Tab-order priority rank for node `i`: positive `tab_index` values ascending before
/// document-order (`tab_index <= 0`) nodes (`i32::MAX`).
#[inline]
pub(crate) fn tab_order_rank(tree: &types::TreeState, i: usize) -> i32 {
    let n = tree.node(i).focus.order;
    if n > 0 { n } else { i32::MAX }
}

/// Compares two live slots `a` and `b` in exact `SlotTopo` DFS pre-order, falling back to
/// `a.cmp(&b)` when topology is unsynced or either slot does not reach `tree.root_slot()`.
#[inline]
pub(crate) fn cmp_preorder(tree: &types::TreeState, a: usize, b: usize) -> std::cmp::Ordering {
    if a == b {
        return std::cmp::Ordering::Equal;
    }
    if !tree.topo_is_synced() || !tree.is_alive(a) || !tree.is_alive(b) {
        return a.cmp(&b);
    }
    let Some(root) = tree.root_slot() else {
        return a.cmp(&b);
    };
    let mut pa = [0usize; 64];
    let mut pb = [0usize; 64];
    let collect = |mut cur: usize, buf: &mut [usize; 64]| -> Option<usize> {
        let mut len = 0usize;
        loop {
            if len >= buf.len() {
                return None;
            }
            buf[len] = cur;
            len += 1;
            if cur == root {
                buf[..len].reverse();
                return Some(len);
            }
            cur = tree.parent_of(cur)?;
        }
    };
    let (Some(la), Some(lb)) = (collect(a, &mut pa), collect(b, &mut pb)) else {
        return cmp_preorder_deep(tree, root, a, b);
    };
    cmp_preorder_paths(tree, &pa[..la], &pb[..lb], a, b)
}

#[cold]
#[inline(never)]
fn cmp_preorder_deep(tree: &types::TreeState, root: usize, a: usize, b: usize) -> std::cmp::Ordering {
    let limit = tree.live_len();
    let collect = |mut cur: usize| -> Option<Vec<usize>> {
        let mut rev = Vec::new();
        for _ in 0..limit {
            rev.push(cur);
            if cur == root {
                rev.reverse();
                return Some(rev);
            }
            cur = tree.parent_of(cur)?;
        }
        None
    };
    let (Some(pa), Some(pb)) = (collect(a), collect(b)) else {
        return a.cmp(&b);
    };
    cmp_preorder_paths(tree, &pa, &pb, a, b)
}

#[inline]
fn cmp_preorder_paths(
    tree: &types::TreeState,
    pa: &[usize],
    pb: &[usize],
    a: usize,
    b: usize,
) -> std::cmp::Ordering {
    let limit = tree.live_len();
    for (&ca, &cb) in pa.iter().zip(pb.iter()) {
        if ca != cb {
            let mut cur = tree.next_sibling(ca);
            for _ in 0..limit {
                let Some(s) = cur else { break };
                if s == cb {
                    return std::cmp::Ordering::Less;
                }
                cur = tree.next_sibling(s);
            }
            return std::cmp::Ordering::Greater;
        }
    }
    pa.len().cmp(&pb.len()).then_with(|| a.cmp(&b))
}

/// Compares two live slots `a` and `b` in sequential Tab order (positive `tab_index` ascending,
/// then document-order nodes, tie-broken by `SlotTopo` DFS pre-order).
#[inline]
pub(crate) fn cmp_tab_order(tree: &types::TreeState, a: usize, b: usize) -> std::cmp::Ordering {
    tab_order_rank(tree, a)
        .cmp(&tab_order_rank(tree, b))
        .then_with(|| cmp_preorder(tree, a, b))
}

/// Tab-order placement anchor for an unmounted virtual-list row relative to `SlotTopo`.
#[derive(Clone, Copy)]
pub(crate) struct VirtualTabKey {
    pub(crate) order_rank: i32,
    pub(crate) after_subtree: usize,
    pub(crate) include_descendants: bool,
}

impl VirtualTabKey {
    #[inline]
    pub(crate) fn follows(self, tree: &types::TreeState, j: usize) -> bool {
        let rj = tab_order_rank(tree, j);
        if rj != self.order_rank {
            return rj < self.order_rank;
        }
        if j == self.after_subtree {
            return true;
        }
        if self.include_descendants && tree.contains_descendant(self.after_subtree, j) {
            return true;
        }
        cmp_preorder(tree, j, self.after_subtree) == std::cmp::Ordering::Less
    }
}

/// Sequential Tab-order sort key for node `i`: positive `tab_index` values ascending before
/// document-order (`tab_index <= 0`) nodes, tie-broken by tree slot index.
#[inline] #[doc(hidden)] pub fn tab_sort_key(tree: &types::TreeState, i: usize) -> (i32, usize) {
    (tab_order_rank(tree, i), i)
}

/// Bounds- and cycle-safe ancestor iterator over `tree`, starting at `start` (inclusive) and
/// stepping through valid `parent()` links at most `tree.live_len()` times.
#[inline] #[doc(hidden)] pub fn ancestor_indices(tree: &types::TreeState, start: Option<usize>) -> impl Iterator<Item = usize> + '_ {
    let len = tree.live_len();
    std::iter::successors(start.filter(|&k| tree.is_alive(k)), move |&p| tree.parent_of(p).filter(|&q| tree.is_alive(q))).take(len)
}
#[inline] pub(super) fn ancestor_indices_slice(nodes: &[Node], start: Option<usize>) -> impl Iterator<Item = usize> + '_ {
    let len = nodes.len();
    std::iter::successors(start.filter(|&k| k < len), move |&p| nodes.get(p)?.parent().filter(|&q| q < len)).take(len)
}

/// `El::focusable` or under `Cx::web_focus` a pressable control that didn't opt out,
/// excluding dynamic `HostedNativeView::takes_tab_focus` occupancy checks.
pub(crate) fn node_static_takes_focus(n: &Node, web_focus: bool) -> bool {
    if n.focus.disabled || n.focus.opt_out {
        return false;
    }
    n.focus.enabled
        || (web_focus
            && n.handlers.on_press.is_some()
            && PRESSABLE_ROLES.binary_search(&n.role()).is_ok())
}

/// `El::focusable`, or under `Cx::web_focus` a pressable control that didn't opt out.
pub(crate) fn node_takes_focus(n: &Node, web_focus: bool) -> bool {
    node_static_takes_focus(n, web_focus)
        || (!n.focus.disabled
            && !n.focus.opt_out
            && n.native_view
                .as_ref()
                .is_some_and(crate::el::HostedNativeView::takes_tab_focus))
}

/// Whether node `i` in `nodes` is not inert and has positive opacity along its ancestor chain.
pub(crate) fn node_visible(nodes: &[Node], i: usize) -> bool {
    #[cfg(any(test, feature = "test-helpers"))] note_ancestor_walk();
    let Some(n) = nodes.get(i) else { return false };
    !n.inert() && n.vis.opacity > 0.0 && ancestor_indices_slice(nodes, n.parent()).all(|p| !nodes[p].inert() && nodes[p].vis.opacity > 0.0)
}
pub(crate) fn node_visible_tree(tree: &types::TreeState, i: usize) -> bool {
    #[cfg(any(test, feature = "test-helpers"))] note_ancestor_walk();
    let Some(n) = tree.get_node(i) else { return false };
    !n.inert() && n.vis.opacity > 0.0 && ancestor_indices(tree, n.parent()).all(|p| { let pn = tree.node(p); !pn.inert() && pn.vis.opacity > 0.0 })
}
/// Whether any ancestor of node `i` in `nodes` is hard-disabled (`El::disabled`).
#[doc(hidden)] pub fn ancestor_disabled(nodes: &[Node], i: usize) -> bool {
    #[cfg(any(test, feature = "test-helpers"))] note_ancestor_walk();
    ancestor_indices_slice(nodes, nodes.get(i).and_then(|n| n.parent())).any(|p| nodes[p].focus.disabled)
}
#[doc(hidden)] pub fn ancestor_disabled_tree(tree: &types::TreeState, i: usize) -> bool {
    #[cfg(any(test, feature = "test-helpers"))] note_ancestor_walk();
    ancestor_indices(tree, tree.parent_of(i)).any(|p| tree.node(p).focus.disabled)
}
/// Whether node `i` in `nodes` has a non-zero laid-out box.
pub(crate) fn node_sized(nodes: &[Node], geom: types::NodeGeom<'_>, i: usize) -> bool {
    let (w, h) = geom.size(&nodes[i]); w > 0.0 && h > 0.0
}
pub(crate) fn node_sized_tree(tree: &types::TreeState, geom: types::NodeGeom<'_>, i: usize) -> bool {
    let (w, h) = geom.size(tree.node(i)); w > 0.0 && h > 0.0
}

/// Whether node `i` in `nodes` is visible and has a non-zero laid-out box.
fn node_shown(nodes: &[Node], geom: types::NodeGeom<'_>, i: usize) -> bool {
    node_sized(nodes, geom, i) && node_visible(nodes, i)
}

/// Whether `ev` navigates (Tab, an arrow, Home, End, Page Up or Page Down, unmodified but for
/// Shift). Tab shows focus up front; the other keys show it once they move focus or step/open a
/// control, as CSS `:focus-visible`. Space on a clicked button, Escape, or typing shows no ring;
/// type-select shows it when it moves focus.
#[doc(hidden)] pub fn navigates(ev: &KeyEvent) -> bool {
    !(ev.mods.cmd || ev.mods.ctrl || ev.mods.alt || ev.mods.logo)
        && matches!(ev.key, Key::Tab | Key::Up | Key::Down | Key::Left | Key::Right | Key::Home | Key::End | Key::PageUp | Key::PageDown)
}

/// Whether the app-owned `TextEdit` differs from what [`sync_input_focus`] would write for this
/// field at focus state `focused`, checked against `input.model_flags` so an idle focused field
/// does not mutably borrow (and dirty) a `Tracked<TextEdit>` on unrelated commits.
fn input_needs_sync(input: &crate::el::InputSpec, focused: bool, sync_single_line: bool) -> bool {
    let m = input.model_flags;
    if input.access.is_none() {
        return m.focused != focused || input.edit.focused != focused;
    }
    m.focused != focused
        || input.edit.focused != focused
        || (!focused && m.composing)
        || (input.edit.is_secure() && !m.secure)
        || input.revealed_override.is_some_and(|r| m.revealed != r)
        || input.line_home_end_override.is_some_and(|l| m.line_home_end != l)
        || (sync_single_line && m.single_line != input.single_line)
}

/// Pushes focus (and a secure flag) into an input's app-owned editor and mirrors it back.
/// When `select_all` is true and no IME composition is active, selects the entire buffer.
/// Returns `None` when a fallible edit lens declines (target `TextEdit` is gone).
fn sync_input_focus(input: &mut crate::el::InputSpec, text_spec: Option<&mut crate::cold::SharedBox<crate::el::TextSpec>>, states: crate::states::States<'_>, focused: bool, select_all: bool) -> Option<(bool, bool)> {
    let Some(access) = &input.access else {
        if input.edit.focused != focused {
            input.edit.focused = focused;
        }
        if select_all && !input.edit.is_composing() {
            let len = input.edit.text.len();
            if input.edit.anchor != 0 || input.edit.focus != len || input.edit.secondary_carets().next().is_some() {
                input.edit.set_selection(0, len);
            }
        }
        input.model_flags.focused = focused;
        return Some((false, false));
    };
    let edit = access(states)?;
    let (mut changed, mut finished_ime) = (false, false);
    if input.edit.is_secure() && !edit.is_secure() {
        edit.set_secure(true);
        changed = true;
    }
    if edit.is_single_line() != input.single_line {
        changed = true;
    }
    edit.set_single_line(input.single_line);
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
        if !focused { if input.read_only { edit.cancel_composition(); } else { finished_ime = edit.finish_composition(); } }
        edit.break_history_group();
        changed = true;
    }
    if select_all && !edit.is_composing() {
        let len = edit.text.len();
        if edit.anchor != 0 || edit.focus != len || edit.secondary_carets().next().is_some() {
            edit.set_selection(0, len);
            changed = true;
        }
    }
    input.model_flags = crate::el::InputModelFlags::of(edit);
    if edit.is_secure() {
        if let Some(spec) = text_spec.filter(|t| t.is_input_plain_content() || !t.redacted) {
            if spec.is_input_plain_content() {
                // Copy instead of moving so `input.edit`'s old buffer is wiped by `TextEdit::drop`
                // below while keeping the shaped layout valid; `redacted = true` wipes this copy on drop.
                spec.content = crate::el::TextStr::owned_from_str(&input.edit.text);
                spec.set_input_plain_content(false);
            }
            spec.redacted = true;
            spec.content.materialize_owned();
            spec.clear_shape();
        }
        // Drop the previous copy whole so `TextEdit::drop` wipes its buffer instead of freeing
        // old bytes unwiped on growth or leaving them in spare capacity on shrink/clear.
        input.edit = crate::cold::SharedBox::new(edit.clone());
    } else if input.is_edit_unique() {
        // Into the copy's own buffer: a long draft's field is copied without a new allocation, and
        // without wiping the old one.
        let mut text = std::mem::take(&mut input.edit.text);
        let kept = std::mem::take(&mut edit.text);
        *input.edit = edit.clone();
        edit.text = kept;
        if text != edit.text {
            if let Some(spec) = text_spec.filter(|t| t.is_input_plain_content()) {
                // Preserve the pre-sync bytes in `spec.content` so `text_layout` and `shape_key`
                // remain aligned if the app mutated `edit.text` between commit and focus sync;
                // copy out of `text` (inline for short strings) when `edit.text` fits in `text`'s
                // capacity so `text` keeps its buffer for `clone_from` below, otherwise move `text`.
                spec.content = if edit.text.len() <= text.capacity() {
                    crate::el::TextStr::from(text.as_str())
                } else {
                    crate::el::TextStr::from(std::mem::take(&mut text))
                };
                spec.set_input_plain_content(false);
            }
            text.clone_from(&edit.text);
        } else if !input.edit.is_direct_display()
            && let Some(spec) = text_spec.filter(|t| t.is_input_plain_content())
        {
            spec.content = crate::el::TextStr::from(text.as_str());
            spec.set_input_plain_content(false);
        }
        input.edit.text = text;
    } else {
        if let Some(spec) = text_spec.filter(|t| t.is_input_plain_content())
            && (input.edit.text != edit.text || !edit.is_direct_display())
        {
            spec.content = crate::el::TextStr::from(input.edit.text.as_str());
            spec.set_input_plain_content(false);
        }
        // Detach directly from the live model instead of calling `Rc::make_mut` on the shared
        // snapshot and immediately overwriting it.
        input.edit = crate::cold::SharedBox::new(edit.clone());
    }
    Some((changed, finished_ime))
}

/// Whether node `i` in `nodes` is a landmark F6 cycles between.
fn is_landmark(tree: &types::TreeState, i: usize) -> bool {
    let n = tree.node(i);
    LANDMARK_ROLES.binary_search(&n.role()).is_ok()
        || (n.role() == "region" && n.label.as_deref().is_some_and(|l| !l.trim().is_empty()))
}

/// Node `j` is node `i` or inside it.
#[doc(hidden)] pub fn path_inside(tree: &types::TreeState, j: usize, i: usize) -> bool {
    let (Some(nj), Some(ni)) = (tree.get_node(j), tree.get_node(i)) else { return false };
    let (p, root) = (nj.path.as_str(), ni.path.as_str());
    p == root || root.is_empty() || (p.len() > root.len() && p.starts_with(root) && p.as_bytes()[root.len()] == b'/')
}
/// The innermost landmark around node `i`, for F6 to come back to what had focus in it.
fn landmark_of(tree: &types::TreeState, i: usize) -> Option<usize> {
    ancestor_indices(tree, Some(i)).find(|&k| is_landmark(tree, k))
}
/// Window caption buttons and Linux frame resize edges stay outside modal isolation.
fn is_window_caption(tree: &types::TreeState, n: &Node) -> bool {
    matches!(n.key.as_deref(), Some(crate::titlebar::BUTTONS_KEY | crate::titlebar::EDGES_KEY | crate::titlebar::HEADERBAR_KEY))
        && n.parent().and_then(|p| tree.get_node(p)).is_some_and(|p| p.key.as_deref() == Some(crate::titlebar::FRAME_KEY))
}
/// Whether `candidate` is `root` or a descendant of `root`.
#[doc(hidden)] pub fn node_in_subtree(nodes: &[Node], candidate: usize, root: usize) -> bool {
    ancestor_indices_slice(nodes, Some(candidate)).any(|k| k == root)
}
pub(super) fn node_in_subtree_tree(tree: &types::TreeState, candidate: usize, root: usize) -> bool {
    ancestor_indices(tree, Some(candidate)).any(|k| k == root)
}
/// Whether modal node `i` is a menu modal, walking `SlotTopo` direct children when `input_indices` is fresh.
#[inline] pub(super) fn is_menu_modal_in(tree: &types::TreeState, i: usize) -> bool {
    let Some(node) = tree.get_node(i) else { return false };
    let role = node.role();
    if role == "menu" { return true; }
    if matches!(role, "dialog" | "alertdialog" | "listbox") { return false; }
    let menu_child = |j: usize| tree.node(j).role() == "menu" && !tree.node(j).handlers.get().is_some_and(|h| h.modal.is_some());
    if tree.fresh_input_indices().is_none() {
        return (i.saturating_add(1)..tree.slot_cap()).take_while(|&j| node_in_subtree_tree(tree, j, i)).any(|j| tree.parent_of(j) == Some(i) && menu_child(j));
    }
    let i_present = tree.is_present(i);
    tree.children(i).any(|j| !(i_present && tree.is_exiting(j)) && menu_child(j))
}

/// Whether node `n` matches a modal scope selector `key` (key, path, or keyed suffix).
#[doc(hidden)] pub fn matches_scope_key(n: &Node, key: &str, has_slash: bool) -> bool {
    n.named(key)
        || (has_slash && (n.path.strip_suffix(key).is_some_and(|head| head.ends_with('/'))
            || crate::runtime::element_path::keyed_suffix_matches(&n.path, key)))
}

/// Resolves `El::modal_scope(key)` for modal `modal` to a live container outside `modal`'s
/// subtree: nearest enclosing ancestor of `modal` first, then nearest enclosing ancestor of its
/// `above` anchor chain, then the first live match in tree order.
#[inline(never)]
fn resolve_modal_host(tree: &types::TreeState, modal: usize, key: &str, key_index: Option<&crate::runtime::key_index::KeyIndex>, is_exiting: &dyn Fn(usize) -> bool, is_unmounted: &dyn Fn(usize) -> bool) -> Option<usize> {
    if key.is_empty() { return None; }
    let has_slash = key.contains('/');
    let ok = |j: usize| {
        j != modal && !node_in_subtree_tree(tree, j, modal) && !tree.node(j).hidden()
            && !is_exiting(j) && !is_unmounted(j) && matches_scope_key(tree.node(j), key, has_slash)
    };
    if let Some(a) = ancestor_indices(tree, tree.parent_of(modal)).find(|&a| ok(a)) { return Some(a); }
    let mut cur = modal;
    for _ in 0..crate::runtime::anchor::MAX_ANCHOR_CHAIN {
        let next = tree.get_node(cur).and_then(anchor_scope_key).and_then(|key| {
            crate::runtime::anchor::keyed_tree(tree, key_index, key)
                .find(|&j| j != cur && !node_in_subtree_tree(tree, j, cur) && !is_exiting(j) && !is_unmounted(j))
        }).or_else(|| portal_owner_in_dyn(tree, cur, is_exiting, is_unmounted));
        let Some(anchor) = next else { break };
        if let Some(j) = ancestor_indices(tree, Some(anchor)).find(|&j| ok(j)) { return Some(j); }
        cur = anchor;
    }
    if let Some(ix) = key_index && !has_slash {
        let by_key = ix.keyed_tree(tree, key).find(|&j| ok(j));
        let by_path = match query::modal::lookup_unique_path(tree, key) {
            Some(opt) => opt.filter(|&j| ok(j)),
            None => tree.walk_nodes().find_map(|(j, n)| (n.path == key && ok(j)).then_some(j)),
        };
        return match (by_key, by_path) {
            (Some(a), Some(b)) => Some(if cmp_preorder(tree, a, b).is_le() { a } else { b }),
            (a, b) => a.or(b),
        };
    }
    tree.walk_nodes().find_map(|(j, _)| ok(j).then_some(j))
}

/// Element key whose modal scope an anchored node `n` inherits: its target/scope key
/// (`Anchor::scope_key`), falling back to `above_boundary` for explicit-rect anchors without an
/// explicit scope key.
fn anchor_scope_key(n: &Node) -> Option<&str> {
    let a = n.above.as_ref()?;
    a.scope_key().or_else(|| a.rect.is_some().then(|| n.above_boundary.as_deref()).flatten())
}

/// Nearest enclosing [`El::portal`](crate::El::portal) root's live logical owner outside `cur`.
#[inline] #[doc(hidden)] pub fn portal_owner_in(tree: &types::TreeState, cur: usize, is_exiting: &impl Fn(usize) -> bool, is_unmounted: &impl Fn(usize) -> bool) -> Option<usize> {
    portal_owner_in_dyn(tree, cur, is_exiting, is_unmounted)
}

#[inline(never)]
fn portal_owner_in_dyn(tree: &types::TreeState, cur: usize, is_exiting: &dyn Fn(usize) -> bool, is_unmounted: &dyn Fn(usize) -> bool) -> Option<usize> {
    for a in ancestor_indices(tree, Some(cur)) {
        if let Some(owner) = tree.node(a).portal_owner_path() {
            let ok = |j: usize| j != cur && !node_in_subtree_tree(tree, j, cur) && !is_exiting(j) && !is_unmounted(j);
            return match query::modal::lookup_unique_path(tree, owner) {
                Some(opt) => opt.filter(|&j| ok(j)),
                None => tree.walk_nodes().find_map(|(j, n)| (n.path == owner && ok(j)).then_some(j)),
            };
        }
    }
    None
}

/// Whether `candidate` is logically inside `outer` via physical ancestry, portal ownership, or
/// anchor chains (bounded by `MAX_ANCHOR_CHAIN`).
#[inline(never)]
fn modal_logically_inside(tree: &types::TreeState, candidate: usize, outer: usize, key_index: Option<&crate::runtime::key_index::KeyIndex>, is_exiting: &dyn Fn(usize) -> bool, is_unmounted: &dyn Fn(usize) -> bool) -> bool {
    let mut cur = candidate;
    for _ in 0..crate::runtime::anchor::MAX_ANCHOR_CHAIN {
        if node_in_subtree_tree(tree, cur, outer) { return true; }
        let next = portal_owner_in_dyn(tree, cur, is_exiting, is_unmounted).or_else(|| {
            anchor_scope_key(tree.node(cur)).and_then(|key| {
                crate::runtime::anchor::keyed_tree(tree, key_index, key)
                    .find(|&j| j != cur && !node_in_subtree_tree(tree, j, cur) && !is_exiting(j) && !is_unmounted(j))
            })
        });
        let Some(next) = next else { return false };
        if next == cur { return false; }
        cur = next;
    }
    false
}

/// Whether modal `candidate` stacks above modal `current`: logical nesting wins first, then higher
/// presented paint order (never `EscapeBand`, which governs Escape dismissal order only).
#[inline(never)]
fn modal_beats(tree: &types::TreeState, candidate: usize, current: usize, key_index: Option<&crate::runtime::key_index::KeyIndex>, paint_pos: &dyn Fn(usize) -> usize, is_exiting: &dyn Fn(usize) -> bool, is_unmounted: &dyn Fn(usize) -> bool) -> bool {
    let cand_in_cur = modal_logically_inside(tree, candidate, current, key_index, is_exiting, is_unmounted);
    let cur_in_cand = modal_logically_inside(tree, current, candidate, key_index, is_exiting, is_unmounted);
    if cand_in_cur && !cur_in_cand { true } else if cur_in_cand && !cand_in_cur { false } else { paint_pos(candidate).cmp(&paint_pos(current)).then_with(|| cmp_preorder(tree, candidate, current)).is_ge() }
}

/// Selects the topmost whole-window modal using [`modal_beats`] (logical nesting, then paint order).
#[inline(never)]
fn pick_top_window_modal(tree: &types::TreeState, all: &[(usize, Option<usize>)], key_index: Option<&crate::runtime::key_index::KeyIndex>, paint_pos: &dyn Fn(usize) -> usize, is_exiting: &dyn Fn(usize) -> bool, is_unmounted: &dyn Fn(usize) -> bool) -> Option<usize> {
    let mut best: Option<usize> = None;
    for &(idx, host) in all {
        if host.is_some() { continue; }
        best = Some(match best {
            None => idx,
            Some(cur) if modal_beats(tree, idx, cur, key_index, paint_pos, is_exiting, is_unmounted) => idx,
            Some(cur) => cur,
        });
    }
    best
}

pub(crate) use query::is_modal_exempt_surface;
pub(crate) use query::modal::FocusIndexCache;
use query::modal::{ModalBuildCtx, ModalOwnRoots, build_exempt_mask, build_host_mask, build_own_mask};

fn collect_surface_nodes(tree: &types::TreeState, index: usize, members: &[usize]) -> Vec<usize> {
    let mut out = Vec::new();
    for &j in members {
        if j == index { continue; }
        let n = tree.node(j);
        if n.above.is_some() || n.is_portal_surface() || n.handlers.get().is_some_and(crate::el::Handlers::takes_hit) || n.focus.get().is_some_and(|f| f.enabled) {
            out.push(j);
        }
    }
    rune_core::sort::sort_usize(&mut out);
    out
}

fn collect_host_surface_nodes(tree: &types::TreeState, host: usize, members: &[usize]) -> Vec<usize> {
    let mut out: Vec<usize> = members.iter().copied().filter(|&j| j != host && !tree.node(j).above.as_ref().is_some_and(|a| a.backdrop)).collect();
    rune_core::sort::sort_usize(&mut out);
    out
}

impl ModalScope {
    #[doc(hidden)] pub fn rest(&mut self) {
        for layer in &mut self.layers {
            let cache = layer.geom_cache.get_mut();
            cache.surface_stamp = None;
            cache.host_stamp = None;
            crate::runtime::rest::shrink_clear(&mut cache.surface_overflow, 16);
            crate::runtime::rest::shrink_clear(&mut cache.host_overflow, 16);
        }
    }

    #[allow(clippy::too_many_arguments)]
    #[inline(never)]
    pub(super) fn build_indexed(
        tree: &types::TreeState,
        nodes_gen: u64,
        candidates: &mut dyn Iterator<Item = usize>,
        paint_order: &[u32],
        key_index: Option<&crate::runtime::key_index::KeyIndex>,
        summary: Option<(&[usize], &[usize])>,
        fresh_indices: Option<&types::InputIndices>,
        is_exiting: &dyn Fn(usize) -> bool,
        is_unmounted: &dyn Fn(usize) -> bool,
        is_self_exiting: &dyn Fn(usize) -> bool,
        is_self_unmounted: &dyn Fn(usize) -> bool,
    ) -> Option<(Self, Vec<(usize, ModalOwnRoots)>)> {
        let mut all: Vec<(usize, Option<usize>)> = Vec::new();
        for i in candidates {
            let n = tree.node(i);
            if n.hidden() || is_exiting(i) || is_unmounted(i) { continue; }
            let Some(m) = n.handlers.get().and_then(|h| h.modal.as_ref()) else { continue };
            let host = m.scope.as_deref().and_then(|k| resolve_modal_host(tree, i, k, key_index, is_exiting, is_unmounted));
            all.push((i, host));
        }
        if all.is_empty() { return None; }
        let paint_ranks = query::modal_paint_ranks(tree, &all, paint_order);
        let paint_pos = |idx: usize| -> usize {
            paint_ranks.get(&idx).copied().filter(|&pos| pos != usize::MAX).unwrap_or(0)
        };
        let ctx = ModalBuildCtx::new(tree, key_index, summary, fresh_indices, is_exiting, is_unmounted, is_self_exiting, is_self_unmounted);
        let window_modal = pick_top_window_modal(tree, &all, key_index, &paint_pos, is_exiting, is_unmounted);
        let by_host = query::resolve_modals_by_host_indexed(tree, &all, key_index, &paint_pos, is_exiting, is_unmounted);
        let exempt = build_exempt_mask(&ctx, &query::collect_accessory_roots(tree, &all, key_index, is_exiting, is_unmounted));
        let ex_pair = exempt.as_ref().map(|(m, l)| (m.as_slice(), l.as_slice()));
        let cap = usize::from(window_modal.is_some()) + by_host.len();
        let mut layers = Vec::with_capacity(cap);
        let synced = ctx.bridges.is_some();
        let mut own_roots = Vec::with_capacity(if synced { cap } else { 0 });
        let (mut members, has_window_modal) = if let Some(w) = window_modal {
            let (own, own_members, raw_roots) = build_own_mask(&ctx, w, ex_pair);
            let surface_nodes = collect_surface_nodes(tree, w, &own_members);
            if synced { own_roots.push((w, ModalOwnRoots::from_roots(tree, &own, raw_roots))); }
            let mut members = own.clone();
            if let Some((_, ex_members)) = ex_pair {
                for &j in ex_members { members[j] = true; }
            }
            layers.push(ActiveModal {
                index: w, host: None, own: own.into_boxed_slice(), host_nodes: None,
                surface_nodes, host_surface_nodes: Vec::new(),
                geom_cache: std::cell::RefCell::new(ModalGeomCache::default()),
            });
            (members, true)
        } else {
            (vec![true; tree.slot_cap()], false)
        };
        let ex_mask = ex_pair.map(|(m, _)| m);
        for (h, m) in by_host {
            if !members[h] || !members[m] { continue; }
            let (own, own_members, raw_roots) = build_own_mask(&ctx, m, ex_pair);
            let (host_nodes, host_members) = build_host_mask(&ctx, h, &own, ex_mask);
            let surface_nodes = collect_surface_nodes(tree, m, &own_members);
            let host_surface_nodes = collect_host_surface_nodes(tree, h, &host_members);
            if synced { own_roots.push((m, ModalOwnRoots::from_roots(tree, &own, raw_roots))); }
            for j in host_members { members[j] = false; }
            layers.push(ActiveModal {
                index: m, host: Some(h), own: own.into_boxed_slice(),
                host_nodes: Some(host_nodes.into_boxed_slice()),
                surface_nodes, host_surface_nodes,
                geom_cache: std::cell::RefCell::new(ModalGeomCache::default()),
            });
        }
        let outer_non_menu_blocked = query::modal::outer_blocked_excluding_with_ctx(&ctx, &all, &layers, ex_pair, &paint_pos, &is_menu_modal_in);
        let outer_wheel_blocked = query::modal::outer_blocked_excluding_with_ctx(&ctx, &all, &layers, ex_pair, &paint_pos, &query::is_wheel_through_modal_in);
        let exempt_surface_nodes = ex_pair.map_or_else(Vec::new, |(_, ex_members)| {
            let mut out: Vec<usize> = ex_members.iter().copied().filter(|&j| is_modal_exempt_surface(tree.node(j))).collect();
            rune_core::sort::sort_usize(&mut out);
            out
        });
        Some((Self {
            layers,
            members: members.into_boxed_slice(),
            outer_non_menu_blocked,
            outer_wheel_blocked,
            has_window_modal,
            exempt: exempt.map(|(m, _)| m.into_boxed_slice()),
            exempt_surface_nodes,
            nodes_gen,
        }, own_roots))
    }
}

/// `descendant` is `ancestor` or inside it along `/`-separated path segments.
pub(super) fn path_holds(ancestor: &str, descendant: &str) -> bool {
    !ancestor.is_empty()
        && descendant.strip_prefix(ancestor).is_some_and(|rest| rest.is_empty() || rest.starts_with('/'))
}

/// Yields `path` and each of its `/`-separated ancestor paths, innermost to outermost.
pub(super) fn ancestor_paths(mut path: &str) -> impl Iterator<Item = &str> {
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

/// Whether `path` matches `scope` under `ask`: `FocusAsk::FocusPath` matches only a canonical
/// `/`-separated path prefix (never falling back to literal ancestor keys), while all other
/// variants preserve `element_path::in_scope`'s literal ancestor-key matching.
#[inline]
pub(super) fn focus_scope_matches(path: &str, scope: &str, ask: crate::el::FocusAsk) -> bool {
    if ask == crate::el::FocusAsk::FocusPath {
        path == scope
            || (path.len() > scope.len()
                && path.starts_with(scope)
                && path.as_bytes()[scope.len()] == b'/')
    } else {
        crate::runtime::element_path::in_scope(path, Some(scope))
    }
}

/// The rescue's pick for [`RuntimeCore::focus_fallback`] and [`RuntimeCore::fallback_in_new`]:
/// `scopes` are the containers that survived, nearest first, each with the end of its
/// descendants' span (indices in document order; `at` lost focus). In each container, the next
/// control after `at` and then the one before, then the container itself. A Tab stop that lost
/// focus is handed only to Tab stops (`tab`) while any container out to the root has one; only
/// then to any control (`any`). Anything else hands focus to any control. Focus that was in a
/// roving group goes first to another of that group's items (`item`), whatever it was.
// EG2-PR7A: pre-finalize_apply (called only from `focus_fallback` / `fallback_in_new`).
fn rescue(lost_tab_stop: bool, at: usize, scopes: &[(usize, usize)], item: &dyn Fn(usize) -> Option<usize>, tab: &dyn Fn(usize) -> Option<usize>, any: &dyn Fn(usize) -> Option<usize>) -> Option<usize> {
    let pass = |ok: &dyn Fn(usize) -> Option<usize>| scopes.iter().find_map(|&(s, end)| {
        (at + 1..end).find_map(ok).or_else(|| (s + 1..at).rev().find_map(ok)).or_else(|| ok(s))
    });
    pass(item).or_else(|| if lost_tab_stop { pass(tab).or_else(|| pass(any)) } else { pass(any) })
}

#[cfg(any(test, feature = "test-helpers"))]
rune_core::tls::thread_local! {
    static ANCESTOR_WALKS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    static FOCUS_INPUT_VISITS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

#[cfg(any(test, feature = "test-helpers"))]
fn note_ancestor_walk() {
    ANCESTOR_WALKS.with(|c| c.set(c.get() + 1));
}

#[cfg(any(test, feature = "test-helpers"))]
#[doc(hidden)] pub fn count_ancestor_walks<R>(f: impl FnOnce() -> R) -> (R, usize) {
    ANCESTOR_WALKS.with(|c| c.set(0));
    let out = f();
    let count = ANCESTOR_WALKS.with(|c| c.get());
    (out, count)
}

#[cfg(any(test, feature = "test-helpers"))]
fn note_focus_input_visit() {
    FOCUS_INPUT_VISITS.with(|c| c.set(c.get() + 1));
}

#[cfg(any(test, feature = "test-helpers"))]
#[doc(hidden)] pub fn count_focus_input_visits<R>(f: impl FnOnce() -> R) -> (R, usize) {
    FOCUS_INPUT_VISITS.with(|c| c.set(0));
    let out = f();
    let count = FOCUS_INPUT_VISITS.with(|c| c.get());
    (out, count)
}
