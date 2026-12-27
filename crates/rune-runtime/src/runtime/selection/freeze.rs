//! Snapshotting selectable read-only text (`El::freeze_while_selected`) so value updates keep
//! displayed text, laid-out geometry, highlight, clipboard copy, and accessibility stable until
//! the selection gesture ends or clears.

use std::cell::Cell;

use rune_core::fx::FxHashMap;

use crate::cold::SharedBox;
use crate::el::{El, ElFlags, TextSpec};
use crate::runtime::types::LivePlaceholder;
use crate::runtime::{Node, RuntimeCore};

use super::phase::Phase;
use super::same_keyed_path;
use super::virtual_selection::{EndRef, OffscreenText};

/// Snapshot pinned for a single selectable read-only text node while armed, dragging, or selected.
#[derive(Clone)]
#[doc(hidden)] pub struct FrozenText {
    /// Prepared read-only `TextSpec` cloned in O(1) via `SharedBox` refcount.
    #[doc(hidden)] pub spec: SharedBox<TextSpec>,
    /// Preserved non-reflow `El::live_text` placeholder so unrelated commits keep the reserved box.
    #[doc(hidden)] pub live_placeholder: Option<Box<LivePlaceholder>>,
    /// Last latched `LiveText` revision split into two `u64` words (align 8) when
    /// `FLAG_HAS_LIVE_TEXT_SEEN` is set; canonical `[0, 0]` when absent.
    live_text_seen: [u64; 2],
    /// Packed presence and deferral flags (`FLAG_HAS_LIVE_TEXT_SEEN`, `FLAG_SUPPRESSED_COMMIT`,
    /// `FLAG_SUPPRESSED_LIVE`).
    flags: Cell<u8>,
}

#[cfg(target_pointer_width = "64")]
const _: () = assert!(std::mem::size_of::<FrozenText>() <= 40);

impl FrozenText {
    const FLAG_HAS_LIVE_TEXT_SEEN: u8 = 1 << 0;
    const FLAG_SUPPRESSED_COMMIT: u8 = 1 << 1;
    const FLAG_SUPPRESSED_LIVE: u8 = 1 << 2;

    #[inline]
    #[doc(hidden)] pub fn new(
        spec: SharedBox<TextSpec>,
        live_placeholder: Option<Box<LivePlaceholder>>,
        live_text_seen: Option<u128>,
    ) -> Self {
        let (live_text_seen, flags) = match live_text_seen {
            Some(v) => ([v as u64, (v >> 64) as u64], Self::FLAG_HAS_LIVE_TEXT_SEEN),
            None => ([0, 0], 0),
        };
        Self { spec, live_placeholder, live_text_seen, flags: Cell::new(flags) }
    }

    #[inline]
    fn live_text_seen(&self) -> Option<u128> {
        (self.flags.get() & Self::FLAG_HAS_LIVE_TEXT_SEEN != 0).then(|| {
            u128::from(self.live_text_seen[0]) | (u128::from(self.live_text_seen[1]) << 64)
        })
    }

    #[inline]
    fn suppressed_commit(&self) -> bool {
        self.flags.get() & Self::FLAG_SUPPRESSED_COMMIT != 0
    }

    #[inline]
    fn set_suppressed_commit(&self, on: bool) {
        let f = self.flags.get();
        self.flags.set(if on {
            f | Self::FLAG_SUPPRESSED_COMMIT
        } else {
            f & !Self::FLAG_SUPPRESSED_COMMIT
        });
    }

    #[inline]
    fn suppressed_live(&self) -> bool {
        self.flags.get() & Self::FLAG_SUPPRESSED_LIVE != 0
    }

    #[inline]
    fn set_suppressed_live(&self, on: bool) {
        let f = self.flags.get();
        self.flags.set(if on {
            f | Self::FLAG_SUPPRESSED_LIVE
        } else {
            f & !Self::FLAG_SUPPRESSED_LIVE
        });
    }
}

/// Active frozen text snapshots keyed by canonical tree path. Paths are trusted runtime keys, so
/// the map hashes them with Fx rather than SipHash.
#[doc(hidden)] pub type FrozenMap = FxHashMap<String, FrozenText>;

/// Finds an active frozen snapshot by exact canonical path or unique keyed-path match.
#[inline]
#[doc(hidden)] pub fn lookup_frozen<'a>(
    frozen: &'a FrozenMap,
    path: &str,
) -> Option<&'a FrozenText> {
    if frozen.is_empty() {
        return None;
    }
    if let Some(entry) = frozen.get(path) {
        return Some(entry);
    }
    let mut hits = frozen.iter().filter(|(k, _)| same_keyed_path(k, path));
    let (_, first) = hits.next()?;
    hits.next().is_none().then_some(first)
}

fn text_differs_from_frozen(new_t: &TextSpec, snap: &TextSpec) -> bool {
    new_t.content != snap.content
        || new_t.source_text() != snap.source_text()
        || new_t.spans != snap.spans
        || new_t.cold.positioned.as_ref().map(|p| p.id())
            != snap.cold.positioned.as_ref().map(|p| p.id())
        || new_t.cold.links != snap.cold.links
        || new_t.cold.span_hovers != snap.cold.span_hovers
        || new_t.cold.uncopied != snap.cold.uncopied
        || new_t.cold.copy_prefix != snap.cold.copy_prefix
        || new_t.cold.copy_breaks != snap.cold.copy_breaks
        || new_t.cold.a11y_replacements != snap.cold.a11y_replacements
        || new_t.cold.highlights != snap.cold.highlights
        || new_t.style != snap.style
        || new_t.color != snap.color
        || new_t.wrap != snap.wrap
        || new_t.truncate != snap.truncate
        || new_t.truncate_fade != snap.truncate_fade
        || new_t.max_lines != snap.max_lines
}

#[inline]
fn text_freezable(t: &TextSpec) -> bool {
    t.selectable && !t.redacted && !t.cold.secure_revealed
}

/// Substitutes a frozen `TextSpec` snapshot during flattening when `path` is actively frozen and
/// the newly built element remains eligible (opted in, selectable, non-secure, non-input, not
/// inert/disabled). Returns any `(live_placeholder, live_text_seen)` to restore onto the new node.
#[allow(clippy::too_many_arguments)]
#[doc(hidden)] pub fn apply_frozen_in_flatten(
    frozen_map: &FrozenMap,
    path: &str,
    freeze_enabled: bool,
    in_secure: bool,
    selection_off: bool,
    inert: bool,
    has_input: bool,
    committing: bool,
    scale: f32,
    text: &mut Option<SharedBox<TextSpec>>,
) -> Option<(Option<Box<LivePlaceholder>>, Option<u128>)> {
    if frozen_map.is_empty() || !freeze_enabled || in_secure || selection_off || inert || has_input {
        return None;
    }
    let new_t = text.as_deref()?;
    if !text_freezable(new_t) {
        return None;
    }
    let entry = lookup_frozen(frozen_map, path)?;
    if entry.spec.cold.inline_boxes.len() != new_t.cold.inline_boxes.len()
        || entry.spec.cold.line_widgets.len() != new_t.cold.line_widgets.len()
        || entry.spec.cold.trailing_last_line != new_t.cold.trailing_last_line
        || entry.spec.cold.ellipsis_el != new_t.cold.ellipsis_el
    {
        return None;
    }
    if committing {
        let is_plain_live = new_t.cold.live.is_some() && !new_t.cold.live_reflow;
        let differed = if is_plain_live {
            entry
                .live_placeholder
                .as_deref()
                .is_some_and(|ph| ph.content != new_t.content)
                || new_t.style != entry.spec.style
                || new_t.color != entry.spec.color
                || new_t.wrap != entry.spec.wrap
                || new_t.truncate != entry.spec.truncate
                || new_t.truncate_fade != entry.spec.truncate_fade
                || new_t.max_lines != entry.spec.max_lines
        } else {
            text_differs_from_frozen(new_t, &entry.spec)
        };
        entry.set_suppressed_commit(differed);
    }
    let mut snap = entry.spec.clone();
    if let Some(new_live) = new_t.cold.live.as_ref() {
        let same_source = snap
            .cold
            .live
            .as_ref()
            .is_some_and(|old| std::sync::Arc::ptr_eq(&old.source, &new_live.source));
        if !same_source || snap.cold.live_reflow != new_t.cold.live_reflow {
            snap.cold.live = Some(new_live.clone());
            snap.cold.live_reflow = new_t.cold.live_reflow;
        }
        if committing && snap.source_text() != &*new_live.get() {
            entry.set_suppressed_live(true);
        }
    } else if snap.cold.live.is_some() {
        snap.cold.live = None;
        snap.cold.live_reflow = false;
    }
    if snap.positioned().is_none() && snap.shape().is_none_or(|s| s.0 != scale.to_bits()) {
        snap.key_shape_with(None, scale);
    }
    *text = Some(snap);
    Some((entry.live_placeholder.clone(), entry.live_text_seen()))
}

/// Non-mutating check for whether `node` is an actively frozen selectable `LiveText` node.
#[inline]
#[doc(hidden)] pub fn has_frozen_live_node(frozen: &FrozenMap, node: &Node) -> bool {
    if frozen.is_empty()
        || !node.freeze_while_selected()
        || node.in_secure()
        || node.is_secure()
        || node.selection_off()
        || node.inert()
        || node.input.is_some()
    {
        return false;
    }
    node.cold
        .text_ref()
        .is_some_and(|tn| text_freezable(&tn.spec))
        && lookup_frozen(frozen, &node.path).is_some()
}

/// Checks whether `node` is an actively frozen `LiveText` node and records `suppressed_live`.
#[inline]
#[doc(hidden)] pub fn suppress_frozen_live_node(frozen: &FrozenMap, node: &Node) -> bool {
    if frozen.is_empty()
        || !node.freeze_while_selected()
        || node.in_secure()
        || node.is_secure()
        || node.selection_off()
        || node.inert()
        || node.input.is_some()
    {
        return false;
    }
    let Some(tn) = node.cold.text_ref() else { return false };
    if !text_freezable(&tn.spec) {
        return false;
    }
    let Some(entry) = lookup_frozen(frozen, &node.path) else {
        return false;
    };
    entry.set_suppressed_live(true);
    true
}

fn collect_freezable_paths(
    el: &El,
    path: &str,
    parent_inert: bool,
    parent_selection_off: bool,
    parent_freeze: bool,
    parent_secure: bool,
    out: &mut Vec<String>,
) {
    let in_secure = parent_secure || el.cold.a11y.secure;
    if in_secure {
        return;
    }
    let inert = parent_inert || el.flags.has(ElFlags::INERT);
    let selection_off = crate::el::selection_off(el.cold.selection_enabled, parent_selection_off);
    let freeze = crate::el::freeze_selected(el.cold.freeze_while_selected, parent_freeze);
    if !inert
        && !selection_off
        && freeze
        && el.cold.input.is_none()
        && let Some(t) = &el.text
        && text_freezable(t)
    {
        out.push(path.to_owned());
    }
    for (i, child) in el.all_children().enumerate() {
        let child_path = crate::runtime::flatten::node_path(path, child.key.as_deref(), i);
        collect_freezable_paths(child, &child_path, inert, selection_off, freeze, in_secure, out);
    }
}

/// Re-applies active frozen snapshots onto offscreen pinned virtual-row texts collected from
/// `row_el` so scrolled-away selected rows stay consistent with their frozen text.
#[doc(hidden)] pub fn apply_frozen_offscreen(
    row_el: &El,
    list_path: &str,
    row_key: &str,
    parent_freeze: bool,
    parent_secure: bool,
    frozen: &FrozenMap,
    texts: &mut [OffscreenText],
) {
    if parent_secure || frozen.is_empty() || texts.is_empty() {
        return;
    }
    if !texts
        .iter()
        .any(|t| text_freezable(&t.spec) && lookup_frozen(frozen, &t.path).is_some())
    {
        return;
    }
    let row_path = crate::runtime::flatten::node_path(list_path, Some(row_key), 0);
    let mut allowed = Vec::new();
    collect_freezable_paths(row_el, &row_path, false, false, parent_freeze, false, &mut allowed);
    for item in texts.iter_mut() {
        if !text_freezable(&item.spec) {
            continue;
        }
        if !allowed.iter().any(|p| p == &item.path) {
            continue;
        }
        if let Some(entry) = lookup_frozen(frozen, &item.path) {
            if text_differs_from_frozen(&item.spec, &entry.spec) {
                entry.set_suppressed_commit(true);
            }
            item.spec = TextSpec::clone(&entry.spec);
        }
    }
}

fn snapshot_node(n: &Node) -> Option<FrozenText> {
    if n.in_secure() || n.is_secure() || n.input.is_some() {
        return None;
    }
    let spec = n.text()?;
    if !text_freezable(spec) {
        return None;
    }
    let (live_placeholder, live_text_seen) = n
        .cold
        .get()
        .and_then(|c| c.rare.get())
        .map(|r| (r.live_placeholder.clone(), r.live_text_seen))
        .unwrap_or((None, None));
    Some(FrozenText::new(spec.clone(), live_placeholder, live_text_seen))
}

impl RuntimeCore {
    fn in_secure_subtree(&self, i: usize) -> bool {
        let n = self.tree.node(i);
        if n.in_secure() || n.is_secure() {
            return true;
        }
        std::iter::successors(n.parent(), |&p| self.tree.node(p).parent()).any(|p| {
            let pn = self.tree.node(p);
            pn.in_secure() || pn.is_secure()
        })
    }

    /// Whether node `i` is eligible to hold a frozen selection snapshot.
    #[inline]
    #[doc(hidden)] pub fn can_freeze_selection(&self, i: usize) -> bool {
        let n = self.tree.node(i);
        n.freeze_while_selected()
            && !self.in_secure_subtree(i)
            && !n.selection_off()
            && !n.inert()
            && n.input.is_none()
            && !self.subtree_exiting(i)
            && self.selection_allowed(i)
            && n.text().is_some_and(|t| text_freezable(t))
    }

    /// True when the current selection phase should keep snapshots frozen (an active press/drag
    /// gesture—including armed presses before first drag move—or a non-empty placed selection).
    fn selection_freeze_active(&self) -> bool {
        match &self.edit.selectable.phase {
            Phase::Empty => false,
            Phase::Armed { selection, .. } | Phase::Dragging { selection, .. } => {
                !selection.host_owned
            }
            Phase::Placed(selection) | Phase::Keyboard(selection) => {
                !selection.host_owned
                    && (selection.far.is_some() || selection.anchor != selection.focus)
            }
        }
    }

    fn collect_frozen_span(&self, h: EndRef, f: EndRef, out: &mut Vec<usize>) {
        if h == f {
            if let EndRef::Mounted(i) = h
                && self.can_freeze_selection(i)
            {
                out.push(i);
            }
            return;
        }
        let (first_ord, last_ord) = {
            let (oh, of) = (self.tree_order(h), self.tree_order(f));
            if oh <= of { (oh, of) } else { (of, oh) }
        };
        if let Some(g_path) = self.end_group_path(h)
            && let Some(g) = self.selection_live(g_path)
        {
            for j in self.group_texts(g) {
                let ord = self.tree_order(EndRef::Mounted(j));
                if ord >= first_ord && ord <= last_ord && self.can_freeze_selection(j) {
                    out.push(j);
                }
            }
        } else {
            for end in [h, f] {
                if let EndRef::Mounted(i) = end
                    && self.can_freeze_selection(i)
                    && !out.contains(&i)
                {
                    out.push(i);
                }
            }
        }
    }

    fn retain_offscreen_frozen(
        &self,
        h: EndRef,
        f: EndRef,
        prev: &mut FrozenMap,
        next: &mut FrozenMap,
    ) {
        let (first_ord, last_ord) = {
            let (oh, of) = (self.tree_order(h), self.tree_order(f));
            if oh <= of { (oh, of) } else { (of, oh) }
        };
        let g_path = self.end_group_path(h);
        for (vi, (_, v)) in self.commit.virtuals.iter().enumerate() {
            for (ti, t) in v.selection.pins.texts().iter().enumerate() {
                if !v.index_of(&t.row_key).is_some_and(|r| !v.is_mounted(r)) {
                    continue;
                }
                let ord = self.tree_order(EndRef::Offscreen(vi, ti));
                if ord < first_ord || ord > last_ord {
                    continue;
                }
                if h != f && t.group_path.as_deref() != g_path {
                    continue;
                }
                if let Some(existing) = prev.remove(t.path.as_str()) {
                    next.insert(t.path.clone(), existing);
                }
            }
        }
    }

    fn note_unfrozen_entries(&mut self, released: impl Iterator<Item = (String, FrozenText)>) {
        let mut dirty_commit = false;
        let mut dirty_live = false;
        for (path, entry) in released {
            let Some(i) = self.tree.find_path(&path, |i| !self.subtree_exiting(i)) else {
                continue;
            };
            if entry.suppressed_commit() {
                dirty_commit = true;
                let id = self.tree.node(i).id;
                if !self.edit.selectable.unfroze_ids.contains(&id) {
                    self.edit.selectable.unfroze_ids.push(id);
                }
            }
            if entry.suppressed_live() {
                dirty_live = true;
            }
        }
        if dirty_commit {
            self.commit.dirty = true;
            self.edit.selectable.unfroze_dirty = true;
        }
        if dirty_live {
            self.frame.live.set();
        }
    }

    #[inline]
    #[doc(hidden)] pub fn take_unfroze_dirty(&mut self) -> bool {
        self.edit.selectable.take_unfroze_dirty()
    }

    /// Synchronizes `edit.selectable.frozen_texts` with the active selection phase and live tree:
    /// captures snapshots for newly covered `El::freeze_while_selected` nodes, preserves existing
    /// snapshots (including across keyed path rebinds and offscreen pinned virtual rows), and
    /// releases inactive snapshots—scheduling a commit / live latch whenever a released mounted
    /// node had deferred updates.
    #[doc(hidden)] pub fn sync_frozen_selection(&mut self) {
        if !self.selection_freeze_active() {
            if !self.edit.selectable.frozen_texts.is_empty() {
                let old = std::mem::take(&mut self.edit.selectable.frozen_texts);
                self.note_unfrozen_entries(old.into_iter());
            }
            return;
        }

        let mut desired = Vec::new();
        let mut ends: Option<(EndRef, EndRef)> = None;
        match &self.edit.selectable.phase {
            Phase::Armed { selection, .. } => {
                if let Some(i) = self.selection_live(&selection.path)
                    && self.can_freeze_selection(i)
                {
                    desired.push(i);
                }
            }
            Phase::Dragging { selection, .. } => {
                if let Some(h) = self.selection_holder_end() {
                    let f = self.focus_holder_end(h).unwrap_or(h);
                    ends = Some((h, f));
                    self.collect_frozen_span(h, f, &mut desired);
                } else if let Some(i) = self.selection_live(&selection.path)
                    && self.can_freeze_selection(i)
                {
                    desired.push(i);
                }
            }
            Phase::Placed(_) | Phase::Keyboard(_) => {
                if let Some(h) = self.selection_holder_end() {
                    let f = self.focus_holder_end(h).unwrap_or(h);
                    ends = Some((h, f));
                    self.collect_frozen_span(h, f, &mut desired);
                }
            }
            Phase::Empty => {}
        }

        if desired.is_empty() && ends.is_none() && self.edit.selectable.frozen_texts.is_empty() {
            return;
        }

        let mut prev = std::mem::take(&mut self.edit.selectable.frozen_texts);
        let mut next = FrozenMap::with_capacity_and_hasher(desired.len(), Default::default());
        for i in desired {
            let path = self.tree.node(i).path.as_str();
            if let Some(existing) = prev.remove(path) {
                next.insert(path.to_owned(), existing);
                continue;
            }
            let rebound_key = prev
                .keys()
                .find(|old_p| same_keyed_path(old_p, path))
                .cloned();
            if let Some(old_k) = rebound_key
                && let Some(existing) = prev.remove(&old_k)
            {
                next.insert(path.to_owned(), existing);
                continue;
            }
            if let Some(snap) = snapshot_node(self.tree.node(i)) {
                next.insert(path.to_owned(), snap);
            }
        }
        if !prev.is_empty()
            && let Some((h, f)) = ends
        {
            self.retain_offscreen_frozen(h, f, &mut prev, &mut next);
        }
        self.edit.selectable.frozen_texts = next;
        if !prev.is_empty() {
            self.note_unfrozen_entries(prev.into_iter());
        }
    }

}
