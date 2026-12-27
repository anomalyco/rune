//! Accessibility relation lookups, modal visibility masks, text/tooltip word extraction, and
//! debug-only nameless-control diagnostics for [`super`].

use std::borrow::Cow;

use super::role;
use super::super::key_index::Relations;
use super::super::{roles, text};
use crate::runtime::Node;
use crate::runtime::semantic::SemanticView;

/// Text named from an element's content stops here.
const NAME_MAX: usize = 400;

#[doc(hidden)]
pub use crate::runtime::semantic::hooks::A11yModalMask;

/// First descendant of `scope` in pre-order satisfying `pred`.
fn find_in_scope(view: SemanticView<'_>, scope: usize, mut pred: impl FnMut(usize) -> bool) -> Option<usize> {
    if view.topo_is_synced() {
        let rp = view.is_present(scope);
        let mut cur = view.walk_preorder_skip(scope);
        cur.next();
        while let Some(j) = cur.next() {
            if rp && view.is_slot_exiting(j) {
                cur.skip_subtree(j);
                continue;
            }
            if pred(j) {
                return Some(j);
            }
        }
        None
    } else {
        view.walk_nodes()
            .map(|(j, _)| j)
            .skip_while(|&j| j <= scope)
            .take_while(|&j| view.contains_descendant(scope, j))
            .find(|&j| pred(j))
    }
}

/// Whether node `j` or any of its ancestors is absent from the live scene (for example after a
/// direct `Scene::unmount` before `prune_exited` compacts `nodes`).
fn subtree_unmounted(view: SemanticView<'_>, mut j: usize) -> bool {
    let limit = view.live_len();
    let mut steps = 0usize;
    while steps < limit {
        steps += 1;
        let Some(node) = view.get_node(j) else { return false };
        if !view.scene_contains(node.id) { return true; }
        let Some(parent) = node.parent() else { return false };
        j = parent;
    }
    false
}

/// The element node `i`'s `El::active_descendant` names, if it is in the tree.
#[doc(hidden)] pub fn active_descendant(view: SemanticView<'_>, i: usize) -> Option<usize> {
    let Some(key) = view.node(i).a11y.more.as_deref().and_then(|m| m.active.as_deref()) else {
        return text::caret_active_descendant(view, i);
    };
    // Its own rows first: a row id may also key something elsewhere.
    find_in_scope(view, i, |j| {
        view.node(j).named(key) && !view.subtree_exiting(j) && !subtree_unmounted(view, j)
    })
    .or_else(|| view.live_named(key))
}

/// The live, accessible element node `i`'s `El::controls` or `El::owns` names: nearest
/// scope first (own subtree, then enclosing ancestors), falling back to root-attached
/// overlays and keyed paths via `live_named`. Never resolves to `i` itself or to a node
/// omitted from the accessibility tree.
#[cfg_attr(not(any(target_arch = "wasm32", any(test, feature = "test-helpers"))), allow(dead_code))]
#[doc(hidden)] pub fn related_target(view: SemanticView<'_>, i: usize, key: &str) -> Option<usize> {
    if key.is_empty() { return None; }
    let usable = |j: usize| j != i && !view.subtree_exiting(j) && in_tree(view, j);
    let mut scope = Some(i);
    while let Some(s) = scope {
        if let Some(j) = find_in_scope(view, s, |j| view.node(j).named(key) && usable(j)) {
            return Some(j);
        }
        scope = view.node(s).parent();
    }
    view.live_named(key).filter(|&j| usable(j))
}

/// Live, accessible node indices representing [`El::portal`](crate::El::portal) surfaces owned
/// by node `i` (used by the web accessibility mirror to emit `aria-owns`).
#[cfg_attr(not(any(target_arch = "wasm32", any(test, feature = "test-helpers"))), allow(dead_code))]
#[doc(hidden)] pub fn portal_owned(view: SemanticView<'_>, i: usize) -> Vec<usize> {
    Relations::lazy().portal_owned(view, i)
}

/// Whether modal node `i` is an anchored or portaled popup widget (`menu`, `listbox`, `tree`,
/// `grid`, or `treegrid`) that keeps its trigger readable in the accessibility tree.
fn is_anchored_popup_modal(view: SemanticView<'_>, i: usize) -> bool {
    (view.has_anchor(i) || view.enclosing_portal_owner_index(i).is_some())
        && role(view, i).is_some_and(roles::popup_modal)
}

/// Accessibility visibility mask while an `El::modal` is active, or `None` when no modal
/// is open. Modal dialogs keep only their members and ancestors; anchored popup modals
/// (`menu`, `listbox`, `tree`, `grid`, `treegrid`) also keep their anchor trigger subtree
/// and any enclosing outer modal readable (inert to actions).
#[doc(hidden)] pub fn modal_mask(view: SemanticView<'_>) -> Option<A11yModalMask> {
    let mut queue = view.active_modals();
    if queue.is_empty() { return None; }
    let slot_cap = view.slot_cap();
    let mut included = vec![false; slot_cap];
    for (i, _) in view.walk_nodes() {
        included[i] = view.modal_member(i);
    }
    let mut outer_modal = vec![false; slot_cap];
    queue.retain(|&i| is_anchored_popup_modal(view, i));
    if !queue.is_empty() {
        let mut followed = vec![false; slot_cap];
        let mut steps = 0usize;
        while let Some(overlay) = queue.pop() {
            if followed[overlay] || steps >= crate::runtime::anchor::MAX_ANCHOR_CHAIN { continue; }
            followed[overlay] = true;
            steps += 1;
            let Some(anchor) = view.anchor_of(overlay).or_else(|| view.enclosing_portal_owner_index(overlay)) else { continue };
            if view.topo_is_synced() {
                let rp = view.is_present(anchor);
                let mut cur = view.walk_preorder_skip(anchor);
                while let Some(j) = cur.next() {
                    if rp && view.is_slot_exiting(j) {
                        cur.skip_subtree(j);
                        continue;
                    }
                    included[j] = true;
                }
            } else if anchor < slot_cap {
                included[anchor] = true;
                let mut j = anchor + 1;
                while j < slot_cap {
                    if !view.is_alive(j) { j += 1; continue; }
                    if !view.contains_descendant(anchor, j) { break; }
                    included[j] = true;
                    j += 1;
                }
            }
            let mut p = view.node(anchor).parent();
            while let Some(a) = p {
                let an = view.node(a);
                let is_modal = an.handlers.get().is_some_and(|h| h.modal.is_some());
                if is_modal && !view.modal_member(a) { outer_modal[a] = true; }
                if (view.has_anchor(a) || an.portal_meta().is_some())
                    && !followed[a]
                    && (!is_modal || is_anchored_popup_modal(view, a))
                {
                    queue.push(a);
                }
                p = an.parent();
            }
        }
    }
    let mut ancestor = vec![false; slot_cap];
    for (i, &inc) in included.iter().enumerate() {
        if !inc { continue; }
        let mut p = view.node(i).parent();
        while let Some(j) = p.filter(|&j| !ancestor[j]) {
            ancestor[j] = true;
            p = view.node(j).parent();
        }
    }
    Some(A11yModalMask { included, outer_modal, ancestor })
}

/// Whether node `j` and its ancestors pass non-modal accessibility visibility checks.
#[doc(hidden)] pub fn in_tree_visible(view: SemanticView<'_>, j: usize) -> bool {
    let hidden = |n: &Node| {
        n.a11y.hidden || n.hidden() || n.inert() || n.vis.opacity <= 0.01
            || view.is_exiting(n.id) || !view.scene_contains(n.id)
    };
    if hidden(view.node(j)) { return false; }
    let mut p = view.node(j).parent();
    while let Some(a) = p {
        let an = view.node(a);
        if hidden(an) || an.is_secure() { return false; }
        p = an.parent();
    }
    true
}

/// Whether node `j` appears in the accessibility tree (not hidden, exiting, unmounted,
/// transparent, inside a secure ancestor, occluded by a modal, or role-omitted).
#[doc(hidden)] pub fn in_tree(view: SemanticView<'_>, j: usize) -> bool {
    if !in_tree_visible(view, j) { return false; }
    if view.active_modal().is_some()
        && !view.modal_member(j)
        && !modal_mask(view).is_some_and(|m| m.visible(j))
    {
        return false;
    }
    role(view, j).is_some()
}

/// Debug builds: warns once per site about a control a screen reader would say only by its
/// role ("button", "edit"): focusable, shown, and named by nothing (no `El::label`, no
/// `El::labelled_by` that finds words, no text of its own or, for a role named from its
/// content, inside it; a text field's placeholder isn't a name). Runs after a commit, every
/// sixteenth, so it costs a debug build little and a release build nothing.
/// `RUNE_A11Y_WARN=0` silences it.
#[cfg(debug_assertions)]
#[doc(hidden)] pub fn warn_nameless(view: SemanticView<'_>) {
    use std::sync::{Mutex, OnceLock};
    static ON: OnceLock<bool> = OnceLock::new();
    // Fx-hashed: keys are the app's own element paths (trusted), not external input.
    static WARNED: Mutex<Option<rune_core::fx::FxHashSet<String>>> = Mutex::new(None);
    if !*ON.get_or_init(|| std::env::var_os("RUNE_A11Y_WARN").is_none_or(|v| v != "0")) { return; }
    let rels = Relations::lazy();
    super::super::for_each_preorder_all(view, |i| {
        let n = view.node(i);
        let field = n.input.is_some();
        if n.path.is_empty() || n.a11y.hidden || n.hidden() || n.inert() || !(field || roles::warn_nameless(n.role())) || !view.can_focus(i) { return; }
        if super::acc_author_name(n, |k| rels.keyed(view, i, k).map(|j| words(view, j))).is_some() { return; }
        if !field && (n.text_spec().is_some_and(|t| !text::spoken_text(t).trim().is_empty()) || !content_name(view, i).is_empty()) { return; }
        if help_name(view, i).is_some() { return; }
        let site: String = n.path.chars().map(|c| if c.is_ascii_digit() { '#' } else { c }).collect();
        if !WARNED.lock().unwrap_or_else(|e| e.into_inner()).get_or_insert_default().insert(site) { return; }
        let what = if field { "text field" } else { n.role() };
        eprintln!("rune: a focusable {what} has no name a screen reader can say (give it El::label or El::labelled_by): {} (debug builds only; RUNE_A11Y_WARN=0 silences)", n.path);
    });
}

/// The element keyed `key` nearest node `i`, which isn't leaving: the first inside its
/// parent, else inside its grandparent, and so on out, as a component's own `"title"` is
/// the one a control inside it means. What `El::labelled_by` and `El::described_by` name.
#[cfg_attr(not(any(target_arch = "wasm32", any(test, feature = "test-helpers"))), allow(dead_code))]
#[doc(hidden)] pub fn keyed(view: SemanticView<'_>, i: usize, key: &str) -> Option<usize> {
    let mut scope = view.node(i).parent();
    while let Some(s) = scope {
        if let Some(j) = find_in_scope(view, s, |j| {
            j != i
                && view.node(j).named(key)
                && !view.node(j).hidden()
                && !view.subtree_exiting(j)
                && !subtree_unmounted(view, j)
        }) {
            return Some(j);
        }
        scope = view.node(s).parent();
    }
    None
}

/// Node `j`'s words as a name: its label, else its text, else the text inside it.
#[doc(hidden)] pub fn words(view: SemanticView<'_>, j: usize) -> String {
    if view.node_is_secure(j) { return String::new(); }
    let n = view.node(j);
    n.label.as_deref().filter(|l| !l.trim().is_empty()).map(str::to_owned)
        .or_else(|| n.text_spec().filter(|_| n.input.is_none()).map(|t| text::spoken_text(t).trim().to_owned()))
        .unwrap_or_else(|| content_name(view, j))
}

/// Tooltip words that can serve as node `i`'s fallback accessible name (HTML `title` /
/// AccName 1.2): non-blank `help_words(help)` when `help_cut` is not set.
#[doc(hidden)] pub fn help_name<'a>(view: SemanticView<'a>, i: usize) -> Option<Cow<'a, str>> {
    let n = view.node(i);
    if n.help_cut { return None; }
    let w_help = crate::el::help_words(n.help.as_deref()?);
    (!w_help.trim().is_empty()).then_some(w_help)
}

/// Tooltip words that describe node `i`, omitted when blank, truncation-only while not
/// cut, or starting with the element's accessible `name`.
fn repeats_name(name: Option<&str>, text: &str) -> bool {
    let Some(name) = name.map(str::trim).filter(|n| !n.is_empty()) else { return false };
    text.starts_with(name)
        || name.strip_prefix(text).is_some_and(|r| r.chars().next().is_none_or(|c| !c.is_alphanumeric()))
        || name.strip_suffix(text).is_some_and(|r| r.chars().next_back().is_none_or(|c| !c.is_alphanumeric()))
}

#[doc(hidden)] pub fn help_description<'a>(view: SemanticView<'a>, i: usize, name: Option<&str>) -> Option<Cow<'a, str>> {
    let raw = view.node_help_text(i)?;
    if !raw.contains(crate::el::HELP_ROW) && let Some((words, keys)) = raw.split_once(crate::el::HELP_KEY) {
        let wt = words.trim();
        if !wt.is_empty() && repeats_name(name, wt) {
            let k = crate::el::help_words(keys);
            return (!k.trim().is_empty()).then_some(k);
        }
    }
    let w_help = crate::el::help_words(raw);
    let trimmed = w_help.trim();
    if trimmed.is_empty() || repeats_name(name, trimmed) { return None; }
    Some(w_help)
}

/// The text inside node `i`, labels first, for a role a reader names from its content.
#[doc(hidden)] pub fn content_name(view: SemanticView<'_>, i: usize) -> String {
    let mut out = String::new();
    let visit = |j: usize, out: &mut String| -> bool {
        let n = view.node(j);
        if n.a11y.hidden || n.inert() || n.role() == "list-marker" || n.vis.opacity <= 0.01 || n.is_secure() {
            return false;
        }
        if let Some(l) = n.label.as_deref().filter(|l| !l.trim().is_empty()) {
            push_words(out, l);
            return false;
        }
        if let Some(t) = n.text_spec().filter(|_| n.input.is_none()) {
            push_words(out, &text::spoken_text(t));
        }
        true
    };
    if view.topo_is_synced() {
        let rp = view.is_present(i);
        let mut cur = view.walk_preorder_skip(i);
        cur.next();
        while let Some(j) = cur.next() {
            if (rp && view.is_slot_exiting(j)) || !visit(j, &mut out) { cur.skip_subtree(j); }
            if out.len() >= NAME_MAX { break; }
        }
    } else {
        let slot_cap = view.slot_cap();
        let mut j = i + 1;
        let mut skip: Option<usize> = None;
        let mut inside = vec![i];
        while j < slot_cap {
            let Some(nj) = view.get_node(j) else { j += 1; continue; };
            let Some(p) = nj.parent() else { break };
            while inside.last().is_some_and(|&a| a != p) { inside.pop(); }
            if inside.is_empty() { break; }
            inside.push(j);
            if skip.is_some_and(|s| inside.contains(&s)) { j += 1; continue; }
            skip = if visit(j, &mut out) { None } else { Some(j) };
            if out.len() >= NAME_MAX { break; }
            j += 1;
        }
    }
    out
}

fn push_words(out: &mut String, text: &str) {
    let text = text.trim();
    if text.is_empty() { return; }
    if !out.is_empty() { out.push(' '); }
    let room = NAME_MAX.saturating_sub(out.len());
    let mut end = text.len().min(room);
    while !text.is_char_boundary(end) { end -= 1; }
    out.push_str(&text[..end]);
}
