//! Focus is keyed retained state. Platform AX can read the same flags as the inspector.

use super::*;
use crate::edit::Key;

pub(in crate::runtime) mod access_keys;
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
const LANDMARK_ROLES: [&str; 6] = ["banner", "complementary", "form", "main", "navigation", "search"];

const PRESSABLE_ROLES: [&str; 9] = [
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
pub(in crate::runtime) struct ModalGeomStamp {
    pub(in crate::runtime) nodes_gen: u64,
    pub(in crate::runtime) node_count: usize,
    pub(in crate::runtime) grid_seq: u64,
    pub(in crate::runtime) live_layout_gen: u64,
    pub(in crate::runtime) scale_bits: u32,
    pub(in crate::runtime) turn_len: usize,
}

/// Lazily computed per-build screen-space bounds and non-root-contained overflow indices for one
/// [`ActiveModal`], keeping outside pointer-move checks O(1) when nothing overflows the root/host.
#[derive(Default)]
pub(in crate::runtime) struct ModalGeomCache {
    pub(in crate::runtime) surface_stamp: Option<ModalGeomStamp>,
    pub(in crate::runtime) surface_overflow_bbox: [f32; 4],
    pub(in crate::runtime) surface_root_covered: bool,
    pub(in crate::runtime) surface_overflow: Vec<usize>,
    pub(in crate::runtime) host_stamp: Option<ModalGeomStamp>,
    pub(in crate::runtime) host_overflow_bbox: [f32; 4],
    pub(in crate::runtime) host_overflow: Vec<usize>,
    #[cfg(test)]
    pub(in crate::runtime) surface_rebuilds: usize,
    #[cfg(test)]
    pub(in crate::runtime) host_rebuilds: usize,
}

/// One active modal layer: its modal node index, optional host container (`None` = whole
/// window), its own live surface (`own`), the host nodes it isolates (`host_nodes`), and
/// compact pre-collected candidate node lists for O(K) pointer isolation checks.
pub(in crate::runtime) struct ActiveModal {
    pub(in crate::runtime) index: usize,
    pub(in crate::runtime) host: Option<usize>,
    pub(in crate::runtime) own: Box<[bool]>,
    pub(in crate::runtime) host_nodes: Option<Box<[bool]>>,
    /// Ascending indices `j != index` in `own` qualifying as surface members (`above`,
    /// `takes_hit`, or `focus.enabled`). `index` itself is tested directly first.
    pub(in crate::runtime) surface_nodes: Vec<usize>,
    /// Ascending indices `j != host` in `host_nodes` excluding `above.backdrop` overlays.
    pub(in crate::runtime) host_surface_nodes: Vec<usize>,
    /// Lazily populated per-build geometry culling cache.
    pub(in crate::runtime) geom_cache: std::cell::RefCell<ModalGeomCache>,
}

/// Active modal layer(s) and the combined reachability mask while any modal shows.
/// Layers are ordered outermost-first; the last entry is the topmost active modal.
pub(in crate::runtime) struct ModalScope {
    pub(in crate::runtime) layers: Vec<ActiveModal>,
    pub(in crate::runtime) members: Box<[bool]>,
    /// Nodes blocked by the topmost active non-menu modal scope beneath an open menu modal
    /// (e.g. the frontmost dialog under an open menu), so `blocked_only_by_menu_modal` keeps
    /// what is behind that dialog out without letting shadowed rear dialogs block the front one.
    pub(in crate::runtime) outer_non_menu_blocked: Option<Box<[bool]>>,
    pub(in crate::runtime) has_window_modal: bool,
    /// `TreeState::nodes_gen` when this scope was built; mismatch falls back to full scan.
    pub(in crate::runtime) nodes_gen: u64,
}

/// Sequential Tab-order sort key for node `i`: positive `tab_index` values ascending before
/// document-order (`tab_index <= 0`) nodes, tie-broken by tree index.
#[inline]
pub(in crate::runtime) fn tab_sort_key(nodes: &[Node], i: usize) -> (i32, usize) {
    let n = nodes[i].focus.order;
    (if n > 0 { n } else { i32::MAX }, i)
}

/// Bounds- and cycle-safe ancestor iterator over `nodes`, starting at `start` (inclusive) and
/// stepping through valid `parent()` links at most `nodes.len()` times.
#[inline]
pub(in crate::runtime) fn ancestor_indices(
    nodes: &[Node],
    start: Option<usize>,
) -> impl Iterator<Item = usize> + '_ {
    let len = nodes.len();
    std::iter::successors(start.filter(|&k| k < len), move |&p| {
        nodes.get(p)?.parent().filter(|&q| q < len)
    })
    .take(len)
}

/// Whether node `i` in `nodes` is not inert and has positive opacity along its ancestor chain.
fn node_visible(nodes: &[Node], i: usize) -> bool {
    #[cfg(test)]
    note_ancestor_walk();
    let Some(n) = nodes.get(i) else { return false };
    !n.inert() && n.vis.opacity > 0.0
        && ancestor_indices(nodes, n.parent()).all(|p| !nodes[p].inert() && nodes[p].vis.opacity > 0.0)
}

/// Whether any ancestor of node `i` in `nodes` is hard-disabled (`El::disabled`, which sets
/// `focus.disabled`; `El::aria_disabled` leaves `focus.disabled` false).
pub(super) fn ancestor_disabled(nodes: &[Node], i: usize) -> bool {
    #[cfg(test)]
    note_ancestor_walk();
    ancestor_indices(nodes, nodes.get(i).and_then(|n| n.parent()))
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
/// When `select_all` is true and no IME composition is active, selects the entire buffer.
/// Returns `None` when a fallible edit lens declines (target `TextEdit` is gone).
fn sync_input_focus(input: &mut crate::el::InputSpec, text_spec: Option<&mut crate::cold::SharedBox<crate::el::TextSpec>>, states: crate::states::States<'_>, focused: bool, select_all: bool) -> Option<bool> {
    let Some(access) = &input.access else {
        input.edit.focused = focused;
        if select_all && !input.edit.is_composing() {
            let len = input.edit.text.len();
            if input.edit.anchor != 0 || input.edit.focus != len || input.edit.secondary_carets().next().is_some() {
                input.edit.set_selection(0, len);
            }
        }
        input.model_flags.focused = focused;
        return Some(false);
    };
    let edit = access(states)?;
    let mut changed = false;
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
        if !focused { edit.cancel_composition(); }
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
        input.edit = edit.clone();
    } else {
        // Into the copy's own buffer: a long draft's field is copied without a new allocation, and
        // without wiping the old one.
        let mut text = std::mem::take(&mut input.edit.text);
        let kept = std::mem::take(&mut edit.text);
        input.edit = edit.clone();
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
    }
    Some(changed)
}

/// Whether node `i` in `nodes` is a landmark F6 cycles between.
fn is_landmark(nodes: &[Node], i: usize) -> bool {
    let n = &nodes[i];
    LANDMARK_ROLES.binary_search(&n.role()).is_ok()
        || (n.role() == "region" && n.label.as_deref().is_some_and(|l| !l.trim().is_empty()))
}

/// Node `j` is node `i` or inside it.
pub(in crate::runtime) fn path_inside(nodes: &[Node], j: usize, i: usize) -> bool {
    let (Some(nj), Some(ni)) = (nodes.get(j), nodes.get(i)) else { return false };
    let (p, root) = (nj.path.as_str(), ni.path.as_str());
    p == root || root.is_empty() || (p.len() > root.len() && p.starts_with(root) && p.as_bytes()[root.len()] == b'/')
}

/// The innermost landmark around node `i`, for F6 to come back to what had focus in it.
fn landmark_of(nodes: &[Node], i: usize) -> Option<usize> {
    ancestor_indices(nodes, Some(i)).find(|&k| is_landmark(nodes, k))
}

/// Window caption buttons and Linux frame resize edges stay outside modal isolation.
fn is_window_caption(nodes: &[Node], n: &Node) -> bool {
    matches!(n.key.as_deref(), Some(crate::titlebar::BUTTONS_KEY | crate::titlebar::EDGES_KEY))
        && n.parent().and_then(|p| nodes.get(p)).is_some_and(|p| p.key.as_deref() == Some(crate::titlebar::FRAME_KEY))
}

/// Whether `candidate` is `root` or a descendant of `root`.
fn node_in_subtree(nodes: &[Node], candidate: usize, root: usize) -> bool {
    ancestor_indices(nodes, Some(candidate)).any(|k| k == root)
}

/// Whether node `n` matches a modal scope selector `key` (key, path, or keyed suffix).
fn matches_scope_key(n: &Node, key: &str, has_slash: bool) -> bool {
    n.named(key)
        || (has_slash && (n.path.strip_suffix(key).is_some_and(|head| head.ends_with('/'))
            || crate::runtime::element_path::keyed_suffix_matches(&n.path, key)))
}

/// Resolves `El::modal_scope(key)` for modal `modal` to a live container outside `modal`'s
/// subtree: nearest enclosing ancestor of `modal` first, then nearest enclosing ancestor of its
/// `above` anchor chain, then the first live match in tree order.
fn resolve_modal_host(
    nodes: &[Node],
    modal: usize,
    key: &str,
    is_exiting: &impl Fn(usize) -> bool,
    is_unmounted: &impl Fn(usize) -> bool,
) -> Option<usize> {
    if key.is_empty() { return None; }
    let has_slash = key.contains('/');
    let ok = |j: usize| {
        j != modal
            && !node_in_subtree(nodes, j, modal)
            && !nodes[j].hidden()
            && !is_exiting(j)
            && !is_unmounted(j)
            && matches_scope_key(&nodes[j], key, has_slash)
    };
    if let Some(a) = ancestor_indices(nodes, nodes.get(modal).and_then(|n| n.parent())).find(|&a| ok(a)) {
        return Some(a);
    }
    let mut cur = modal;
    for _ in 0..crate::runtime::anchor::MAX_ANCHOR_CHAIN {
        let next = nodes.get(cur).and_then(|n| n.above.as_ref()).and_then(|a| {
            nodes.iter().enumerate().find_map(|(j, n)| {
                (j != cur && !node_in_subtree(nodes, j, cur) && !is_exiting(j) && !is_unmounted(j)
                    && n.key.as_deref() == Some(&a.key))
                .then_some(j)
            })
        }).or_else(|| portal_owner_in(nodes, cur, is_exiting, is_unmounted));
        let Some(anchor) = next else { break };
        if let Some(j) = ancestor_indices(nodes, Some(anchor)).find(|&j| ok(j)) {
            return Some(j);
        }
        cur = anchor;
    }
    (0..nodes.len()).find(|&j| ok(j))
}

/// Nearest enclosing [`El::portal`](crate::El::portal) root's live logical owner outside `cur`.
fn portal_owner_in(
    nodes: &[Node],
    cur: usize,
    is_exiting: &impl Fn(usize) -> bool,
    is_unmounted: &impl Fn(usize) -> bool,
) -> Option<usize> {
    for a in ancestor_indices(nodes, Some(cur)) {
        if let Some(owner) = nodes[a].portal_owner_path() {
            return nodes.iter().enumerate().find_map(|(j, n)| {
                (j != cur && !node_in_subtree(nodes, j, cur) && !is_exiting(j) && !is_unmounted(j)
                    && n.path == owner)
                .then_some(j)
            });
        }
    }
    None
}

/// Whether `candidate` is logically inside `outer` via physical ancestry, portal ownership, or
/// anchor chains (bounded by `MAX_ANCHOR_CHAIN`).
fn modal_logically_inside(
    nodes: &[Node],
    candidate: usize,
    outer: usize,
    is_exiting: &impl Fn(usize) -> bool,
    is_unmounted: &impl Fn(usize) -> bool,
) -> bool {
    let mut cur = candidate;
    for _ in 0..crate::runtime::anchor::MAX_ANCHOR_CHAIN {
        if node_in_subtree(nodes, cur, outer) {
            return true;
        }
        let next = portal_owner_in(nodes, cur, is_exiting, is_unmounted).or_else(|| {
            nodes[cur].above.as_ref().and_then(|a| {
                nodes.iter().enumerate().find_map(|(j, n)| {
                    (j != cur && !node_in_subtree(nodes, j, cur) && !is_exiting(j) && !is_unmounted(j)
                        && n.key.as_deref() == Some(&a.key))
                    .then_some(j)
                })
            })
        });
        let Some(next) = next else { return false };
        if next == cur { return false; }
        cur = next;
    }
    false
}

/// Whether modal `candidate` stacks above modal `current`: logical nesting wins first (so a
/// modal portaled from inside `current` always tops `current` even when its `OverlayTarget`
/// precedes `current` in tree order), then higher presented paint order (never `EscapeBand`,
/// which governs Escape dismissal order only).
fn modal_beats(
    nodes: &[Node],
    candidate: usize,
    current: usize,
    paint_pos: &impl Fn(usize) -> usize,
    is_exiting: &impl Fn(usize) -> bool,
    is_unmounted: &impl Fn(usize) -> bool,
) -> bool {
    let cand_in_cur = modal_logically_inside(nodes, candidate, current, is_exiting, is_unmounted);
    let cur_in_cand = modal_logically_inside(nodes, current, candidate, is_exiting, is_unmounted);
    if cand_in_cur && !cur_in_cand {
        true
    } else if cur_in_cand && !cand_in_cur {
        false
    } else {
        paint_pos(candidate) >= paint_pos(current)
    }
}

/// Selects the topmost whole-window modal using [`modal_beats`] (logical nesting, then paint order).
fn pick_top_window_modal(
    nodes: &[Node],
    all: &[(usize, Option<usize>)],
    paint_pos: &impl Fn(usize) -> usize,
    is_exiting: &impl Fn(usize) -> bool,
    is_unmounted: &impl Fn(usize) -> bool,
) -> Option<usize> {
    let mut best: Option<usize> = None;
    for &(idx, host) in all {
        if host.is_some() { continue; }
        best = Some(match best {
            None => idx,
            Some(cur) if modal_beats(nodes, idx, cur, paint_pos, is_exiting, is_unmounted) => idx,
            Some(cur) => cur,
        });
    }
    best
}

/// Builds the live-surface mask for modal `index`: itself, its descendants, transitive anchored
/// or portaled overlays, and window captions.
fn build_own_mask(
    nodes: &[Node],
    index: usize,
    is_exiting: &impl Fn(usize) -> bool,
    is_unmounted: &impl Fn(usize) -> bool,
) -> Vec<bool> {
    let mut own: Vec<bool> = nodes.iter().enumerate().map(|(i, n)| i == index || is_window_caption(nodes, n)).collect();
    loop {
        let mut changed = false;
        for (i, n) in nodes.iter().enumerate() {
            if own[i] || n.hidden() || is_exiting(i) || is_unmounted(i) { continue; }
            let parent_inside = n.parent().is_some_and(|p| own[p]);
            let anchor_inside = n.above.as_ref().is_some_and(|a| nodes.iter().enumerate()
                .any(|(j, anchor)| anchor.key.as_deref() == Some(&a.key) && own[j]));
            let portal_owner_inside = n.portal_owner_path().is_some_and(|owner| nodes.iter().enumerate()
                .any(|(j, cand)| own[j] && cand.path == owner));
            if parent_inside || anchor_inside || portal_owner_inside { own[i] = true; changed = true; }
        }
        if !changed { break; }
    }
    own
}

/// Builds the isolated host mask for `host` excluding `own` (and window captions): `host`, its
/// descendants not in `own`, and transitive overlays anchored or portaled inside `host` outside `own`.
fn build_host_mask(
    nodes: &[Node],
    host: usize,
    own: &[bool],
    is_exiting: &impl Fn(usize) -> bool,
    is_unmounted: &impl Fn(usize) -> bool,
) -> Vec<bool> {
    let mut mask = vec![false; nodes.len()];
    if !own[host] && !is_window_caption(nodes, &nodes[host]) {
        mask[host] = true;
    }
    loop {
        let mut changed = false;
        for (i, n) in nodes.iter().enumerate() {
            if mask[i] || own[i] || n.hidden() || is_exiting(i) || is_unmounted(i) || is_window_caption(nodes, n) { continue; }
            let parent_inside = n.parent().is_some_and(|p| mask[p]);
            let anchor_inside = n.above.as_ref().is_some_and(|a| nodes.iter().enumerate()
                .any(|(j, anchor)| anchor.key.as_deref() == Some(&a.key) && mask[j]));
            let portal_owner_inside = n.portal_owner_path().is_some_and(|owner| nodes.iter().enumerate()
                .any(|(j, cand)| mask[j] && cand.path == owner));
            if parent_inside || anchor_inside || portal_owner_inside { mask[i] = true; changed = true; }
        }
        if !changed { break; }
    }
    mask
}

fn collect_surface_nodes(nodes: &[Node], index: usize, own: &[bool]) -> Vec<usize> {
    let mut out = Vec::new();
    for (j, n) in nodes.iter().enumerate() {
        if j == index || !own[j] { continue; }
        if n.above.is_some()
            || n.is_portal_surface()
            || n.handlers.get().is_some_and(crate::el::Handlers::takes_hit)
            || n.focus.get().is_some_and(|f| f.enabled)
        {
            out.push(j);
        }
    }
    out
}

fn collect_host_surface_nodes(nodes: &[Node], host: usize, host_nodes: &[bool]) -> Vec<usize> {
    let mut out = Vec::new();
    for (j, n) in nodes.iter().enumerate() {
        if j != host && host_nodes[j] && !n.above.as_ref().is_some_and(|a| a.backdrop) {
            out.push(j);
        }
    }
    out
}

/// Whether modal node `i` is a menu modal (`role == "menu"` on itself or on a non-modal direct
/// child of a non-dialog/non-listbox wrapper). Dialog (`"dialog"`, `"alertdialog"`) and select
/// listbox (`"listbox"`) modals are never classified as menus even if they contain a `"menu"`
/// child, and a separate nested modal child never reclassifies its enclosing modal.
pub(in crate::runtime) fn is_menu_modal_node(nodes: &[Node], i: usize) -> bool {
    let Some(node) = nodes.get(i) else { return false };
    let role = node.role();
    if role == "menu" {
        return true;
    }
    if matches!(role, "dialog" | "alertdialog" | "listbox") {
        return false;
    }
    (i.saturating_add(1)..nodes.len())
        .take_while(|&j| nodes[j].parent().is_some_and(|p| p >= i))
        .any(|j| {
            nodes[j].parent() == Some(i)
                && nodes[j].role() == "menu"
                && !nodes[j].handlers.get().is_some_and(|h| h.modal.is_some())
        })
}

impl ModalScope {
    pub(in crate::runtime) fn rest(&mut self) {
        for layer in &mut self.layers {
            let cache = layer.geom_cache.get_mut();
            cache.surface_stamp = None;
            cache.host_stamp = None;
            crate::runtime::rest::shrink_clear(&mut cache.surface_overflow, 16);
            crate::runtime::rest::shrink_clear(&mut cache.host_overflow, 16);
        }
    }

    fn build(
        nodes: &[Node],
        nodes_gen: u64,
        paint_order: &[usize],
        is_exiting: impl Fn(usize) -> bool,
        is_unmounted: impl Fn(usize) -> bool,
    ) -> Option<Self> {
        Self::build_from(nodes, nodes_gen, 0..nodes.len(), paint_order, is_exiting, is_unmounted)
    }

    fn build_from(
        nodes: &[Node],
        nodes_gen: u64,
        candidates: impl Iterator<Item = usize>,
        paint_order: &[usize],
        is_exiting: impl Fn(usize) -> bool,
        is_unmounted: impl Fn(usize) -> bool,
    ) -> Option<Self> {
        let mut all: Vec<(usize, Option<usize>)> = Vec::new();
        for i in candidates {
            if nodes[i].hidden() || is_exiting(i) || is_unmounted(i) { continue; }
            let Some(m) = nodes[i].handlers.get().and_then(|h| h.modal.as_ref()) else { continue };
            let host = m.scope.as_deref().and_then(|k| resolve_modal_host(nodes, i, k, &is_exiting, &is_unmounted));
            all.push((i, host));
        }
        if all.is_empty() { return None; }
        let paint_ranks: Vec<(usize, usize)> = if all.len() >= 2 && !paint_order.is_empty() {
            all.iter()
                .map(|&(idx, _)| (idx, paint_order.iter().position(|&p| p == idx).unwrap_or(idx)))
                .collect()
        } else {
            Vec::new()
        };
        let paint_pos = |idx: usize| -> usize {
            paint_ranks.iter().find(|&&(k, _)| k == idx).map_or(idx, |&(_, pos)| pos)
        };
        let window_modal = pick_top_window_modal(nodes, &all, &paint_pos, &is_exiting, &is_unmounted);
        // Per host container, the last (topmost) mounted modal wins; process hosts outermost-first
        // (ascending DFS pre-order index) so enclosing whole-window or outer-host modals take
        // precedence over nested or occluded hosts.
        let resolve_by_host = |modals: &[(usize, Option<usize>)]| -> Vec<(usize, usize)> {
            let mut by_host: Vec<(usize, usize)> = Vec::new();
            for &(m, h) in modals {
                let Some(h) = h else { continue };
                if let Some(slot) = by_host.iter_mut().find(|(eh, _)| *eh == h) {
                    if modal_beats(nodes, m, slot.1, &paint_pos, &is_exiting, &is_unmounted) {
                        slot.1 = m;
                    }
                } else {
                    by_host.push((h, m));
                }
            }
            by_host.sort_unstable_by_key(|&(h, _)| h);
            by_host
        };
        let by_host = resolve_by_host(&all);
        let mut layers = Vec::with_capacity(usize::from(window_modal.is_some()) + by_host.len());
        let (mut members, has_window_modal) = if let Some(w) = window_modal {
            let own = build_own_mask(nodes, w, &is_exiting, &is_unmounted);
            let surface_nodes = collect_surface_nodes(nodes, w, &own);
            let members = own.clone();
            layers.push(ActiveModal {
                index: w,
                host: None,
                own: own.into_boxed_slice(),
                host_nodes: None,
                surface_nodes,
                host_surface_nodes: Vec::new(),
                geom_cache: std::cell::RefCell::new(ModalGeomCache::default()),
            });
            (members, true)
        } else {
            (vec![true; nodes.len()], false)
        };
        for (h, m) in by_host {
            if !members[h] || !members[m] { continue; }
            let own = build_own_mask(nodes, m, &is_exiting, &is_unmounted);
            let host_nodes = build_host_mask(nodes, h, &own, &is_exiting, &is_unmounted);
            let surface_nodes = collect_surface_nodes(nodes, m, &own);
            let host_surface_nodes = collect_host_surface_nodes(nodes, h, &host_nodes);
            for (slot, &blocked) in members.iter_mut().zip(host_nodes.iter()) {
                if blocked { *slot = false; }
            }
            layers.push(ActiveModal {
                index: m,
                host: Some(h),
                own: own.into_boxed_slice(),
                host_nodes: Some(host_nodes.into_boxed_slice()),
                surface_nodes,
                host_surface_nodes,
                geom_cache: std::cell::RefCell::new(ModalGeomCache::default()),
            });
        }
        let outer_non_menu_blocked = if all.len() >= 2 {
            if layers.iter().any(|l| is_menu_modal_node(nodes, l.index)) {
                let non_menu: Vec<(usize, Option<usize>)> =
                    all.iter().copied().filter(|&(m, _)| !is_menu_modal_node(nodes, m)).collect();
                if non_menu.is_empty() {
                    None
                } else {
                    let mut nm_members = if let Some(w) = pick_top_window_modal(
                        nodes,
                        &non_menu,
                        &paint_pos,
                        &is_exiting,
                        &is_unmounted,
                    ) {
                        build_own_mask(nodes, w, &is_exiting, &is_unmounted)
                    } else {
                        vec![true; nodes.len()]
                    };
                    for (h, m) in resolve_by_host(&non_menu) {
                        if !nm_members[h] || !nm_members[m] { continue; }
                        let own = build_own_mask(nodes, m, &is_exiting, &is_unmounted);
                        let host_nodes = build_host_mask(nodes, h, &own, &is_exiting, &is_unmounted);
                        for (slot, &blocked) in nm_members.iter_mut().zip(host_nodes.iter()) {
                            if blocked { *slot = false; }
                        }
                    }
                    for slot in &mut nm_members { *slot = !*slot; }
                    Some(nm_members.into_boxed_slice())
                }
            } else {
                None
            }
        } else {
            None
        };
        Some(Self {
            layers,
            members: members.into_boxed_slice(),
            outer_non_menu_blocked,
            has_window_modal,
            nodes_gen,
        })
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
    static FOCUS_INPUT_VISITS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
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
fn note_focus_input_visit() {
    FOCUS_INPUT_VISITS.with(|c| c.set(c.get() + 1));
}

#[cfg(test)]
fn count_focus_input_visits<R>(f: impl FnOnce() -> R) -> (R, usize) {
    FOCUS_INPUT_VISITS.with(|c| c.set(0));
    let out = f();
    let count = FOCUS_INPUT_VISITS.with(|c| c.get());
    (out, count)
}

#[cfg(test)]
mod disabled_request_tests;

#[cfg(test)]
mod keyboard_only_tests;


#[cfg(test)]
mod group_ring_tests;

#[cfg(test)]
mod ring_tests;

#[cfg(test)]
mod tab_always_tests;

#[cfg(test)]
mod type_select_tests;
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
