//! Embedding-host virtual-list text selection bridge (`#4291`).
//!
//! Allows a platform native selection adapter (such as iOS `UITextInteraction` / `UITextInput`)
//! to drive selection on a `virtual_rows` transcript inside a `selection_group(true)` using
//! constructible element-addressed endpoints `(list_path, row_key, child_path, byte_offset)`,
//! without moving keyboard focus and without building or pinning unmounted rows.

#[doc(hidden)] pub mod copy;
#[doc(hidden)] pub mod geometry;
#[doc(hidden)] pub mod types;

use std::cmp::Ordering;

use crate::runtime::RuntimeCore;
use crate::runtime::selectable::{phase, virtual_selection};
use crate::runtime::selection::touch_ui::HandleDrag;

#[doc(hidden)] pub use copy::HostCopyState;
pub use types::{
    VirtualEdgeScrollStatus, VirtualEndpointGeometry, VirtualEndpointState, VirtualRangeGeometry,
    VirtualSelectionAffinity, VirtualSelectionEndpoint, VirtualSelectionHit, VirtualSelectionQuery,
    VirtualSelectionRange, VirtualSelectionRect,
};

impl RuntimeCore {
    /// Returns `true` when the active selectable selection is host-owned.
    #[inline]
    #[doc(hidden)] pub fn is_host_selection(&self) -> bool {
        self.edit
            .selectable
            .phase
            .selection()
            .is_some_and(|s| s.host_owned)
    }

    /// Returns `(anchor, focus)` for the active `host_owned` selection, if any.
    #[doc(hidden)] pub fn active_host_endpoints(
        &self,
    ) -> Option<(VirtualSelectionEndpoint, VirtualSelectionEndpoint)> {
        let sel = self.edit.selectable.phase.selection().filter(|s| s.host_owned)?;
        let a_end = sel.anchor_end.as_ref()?;
        let anchor = VirtualSelectionEndpoint::from_virtual_end(a_end, sel.anchor);
        let focus = match sel.far.as_ref().and_then(|f| f.end.as_ref()) {
            Some(f_end) => VirtualSelectionEndpoint::from_virtual_end(f_end, sel.focus),
            None => VirtualSelectionEndpoint::from_virtual_end(a_end, sel.focus),
        };
        Some((anchor, focus))
    }

    /// Installs a host-driven selection from `anchor` to `focus` (preserving backward selections)
    /// without changing keyboard focus and without building or pinning unmounted virtual rows.
    ///
    /// Returns `false` if the endpoints refer to different lists, a missing/inert virtual list, a
    /// missing `row_key`, a missing or non-selectable mounted `child_path`, or distinct elements
    /// outside a `selection_group(true)`.
    #[doc(hidden)] pub fn set_virtual_selection(
        &mut self,
        app: &dyn crate::runtime::ViewDriver,
        anchor: VirtualSelectionEndpoint,
        focus: VirtualSelectionEndpoint,
    ) -> bool {
        let list_path = anchor.list_path();
        if list_path != focus.list_path() || self.selection_live(list_path).is_none() {
            return false;
        }
        let Some(v) = self.commit.virtuals.get(list_path) else { return false };
        if v.selection.scope.inert || v.selection.scope.selection_off {
            return false;
        }
        if v.has_unhydrated_prefix()
            && (v.index_of(anchor.row_key()).is_none() || v.index_of(focus.row_key()).is_none())
        {
            self.hydrate_virtual_prefix_to(app, list_path, usize::MAX);
        }
        let Some(v) = self.commit.virtuals.get(list_path) else { return false };
        let (Some(ra), Some(rb)) = (v.index_of(anchor.row_key()), v.index_of(focus.row_key())) else {
            return false;
        };
        let same_el = anchor.same_element(&focus);
        let group_path = v.selection.scope.group_path.clone();
        if !same_el && group_path.is_none() {
            return false;
        }

        let (a_path, a_content, a_byte) = if v.is_mounted(ra) {
            let full = anchor.full_path();
            let Some(i) = self.selection_live(&full).filter(|&i| self.is_selectable(i)) else {
                return false;
            };
            if !same_el
                && self.group_of(i).map(|g| self.tree.node(g).path.as_str()) != group_path.as_deref()
            {
                return false;
            }
            let content = self.content_of(i);
            let byte = content.floor_char_boundary(anchor.byte_offset().min(content.len()));
            (full, content.to_owned(), byte)
        } else {
            (anchor.full_path(), String::new(), anchor.byte_offset())
        };

        let (f_path, f_content, f_byte) = if same_el {
            let byte = if v.is_mounted(rb) {
                a_content.floor_char_boundary(focus.byte_offset().min(a_content.len()))
            } else {
                focus.byte_offset()
            };
            (a_path.clone(), String::new(), byte)
        } else if v.is_mounted(rb) {
            let full = focus.full_path();
            let Some(i) = self.selection_live(&full).filter(|&i| self.is_selectable(i)) else {
                return false;
            };
            if self.group_of(i).map(|g| self.tree.node(g).path.as_str()) != group_path.as_deref() {
                return false;
            }
            let content = self.content_of(i);
            let byte = content.floor_char_boundary(focus.byte_offset().min(content.len()));
            (full, content.to_owned(), byte)
        } else {
            (focus.full_path(), String::new(), focus.byte_offset())
        };

        let norm_anchor = anchor.with_byte_offset(a_byte);
        let norm_focus = focus.with_byte_offset(f_byte);
        if self.active_host_endpoints().as_ref() == Some(&(norm_anchor.clone(), norm_focus.clone())) {
            return true;
        }

        crate::runtime::hooks::register_selection();
        let mut sel = phase::Selection::new(a_path, a_content, (a_byte, f_byte), (a_byte, a_byte));
        sel.host_owned = true;
        sel.anchor_end = Some(norm_anchor.to_virtual_end(ra));
        if !same_el {
            let mut far = phase::Far::new(f_path, f_content);
            far.end = Some(norm_focus.to_virtual_end(rb));
            sel.far = Some(far);
        }

        // Preserve an active host-driven edge scroll while UIKit moves handles frame-to-frame.
        if !self.edit.handle_drag.is_host() {
            self.edit.stop_edge_scroll();
        }
        self.edit.selectable.goal_x = None;
        self.edit.selectable.affinity = crate::text::Affinity::Downstream;
        self.cancel_pending_caret();
        self.edit.selectable.phase = phase::Phase::Placed(Box::new(sel));
        self.edit.selectable.bump_revision();
        self.sync_selection_pins();
        self.sync_frozen_selection();
        self.edit.selectable.mounted_between.clear();
        self.commit.dirty = true;
        true
    }

    /// Reads back the active virtual-list selection (host-owned or user-made) without building
    /// any unmounted rows.
    #[doc(hidden)] pub fn virtual_selection(&self) -> Option<VirtualSelectionRange> {
        let rev = self.edit.selectable.revision;
        if let Some((anchor, focus)) = self.active_host_endpoints() {
            let backward = match self.compare_virtual_endpoints(&anchor, &focus) {
                VirtualSelectionQuery::Ready(Ordering::Greater) => Some(true),
                VirtualSelectionQuery::Ready(Ordering::Less | Ordering::Equal) => Some(false),
                VirtualSelectionQuery::Unmounted => None,
                VirtualSelectionQuery::Missing => return None,
            };
            return Some(VirtualSelectionRange {
                anchor,
                focus,
                backward,
                host_owned: true,
                revision: rev,
            });
        }
        let sel = self.edit.selectable.phase.selection()?;
        let h = self.selection_holder_end()?;
        let f = self.focus_holder_end(h)?;
        let va = self.virtual_end_of(h, sel.anchor)?;
        let vb = self.virtual_end_of(f, sel.focus)?;
        if va.list_path != vb.list_path {
            return None;
        }
        let backward = if h == f {
            sel.focus < sel.anchor
        } else {
            self.tree_order(f) < self.tree_order(h)
        };
        Some(VirtualSelectionRange {
            anchor: VirtualSelectionEndpoint::from_virtual_end(&va, sel.anchor),
            focus: VirtualSelectionEndpoint::from_virtual_end(&vb, sel.focus),
            backward: Some(backward),
            host_owned: false,
            revision: rev,
        })
    }

    /// Clears the active selectable selection without touching keyboard focus. Returns `true` if
    /// a selection was active.
    #[doc(hidden)] pub fn clear_virtual_selection(&mut self) -> bool {
        if self.edit.handle_drag.is_host() {
            self.virtual_selection_edge_scroll_stop();
        }
        let had = self.edit.selectable.phase.selection().is_some();
        if !had {
            return false;
        }
        self.clear_text_selection();
        self.commit.dirty = true;
        true
    }

    /// Pollable monotonic revision counter bumped whenever the selectable selection changes,
    /// clamps on mount, clears, or is dropped on commit.
    #[inline]
    #[doc(hidden)] pub fn virtual_selection_revision(&self) -> u64 {
        self.edit.selectable.revision
    }

    /// Applies the `#4291` stale/reused key rules to an active `host_owned` selection after a
    /// commit without building unmounted rows.
    ///
    /// - Missing list or removed `row_key`: drop selection and bump `revision`.
    /// - Mounted row with missing/non-selectable `child_path`: drop selection and bump `revision`.
    /// - Kept or reused `row_key` on mount: clamp `byte_offset` to a valid UTF-8 char boundary,
    ///   bumping `revision` if either offset changed.
    /// - Unmounted `row_key`: retain symbolically and refresh `row_index`.
    #[doc(hidden)] pub fn prune_host_selection(&mut self) {
        let Some((anchor, focus)) = self.active_host_endpoints() else {
            self.clear_text_selection();
            return;
        };
        let list_path = anchor.list_path().to_owned();
        if self.selection_live(&list_path).is_none() {
            self.clear_text_selection();
            return;
        }
        let Some((ra, rb, a_mounted, b_mounted, group_path)) =
            self.commit.virtuals.get(&list_path).and_then(|v| {
                if v.selection.scope.inert || v.selection.scope.selection_off {
                    return None;
                }
                let ra = v.index_of(anchor.row_key())?;
                let rb = v.index_of(focus.row_key())?;
                Some((
                    ra,
                    rb,
                    v.is_mounted(ra),
                    v.is_mounted(rb),
                    v.selection.scope.group_path.clone(),
                ))
            })
        else {
            self.clear_text_selection();
            return;
        };
        let same_el = anchor.same_element(&focus);
        if !same_el && group_path.is_none() {
            self.clear_text_selection();
            return;
        }

        let (a_path, a_content, a_byte) = if a_mounted {
            let full = anchor.full_path();
            let Some(i) = self.selection_live(&full).filter(|&i| self.is_selectable(i)) else {
                self.clear_text_selection();
                return;
            };
            if !same_el
                && self.group_of(i).map(|g| self.tree.node(g).path.as_str()) != group_path.as_deref()
            {
                self.clear_text_selection();
                return;
            }
            let c = self.content_of(i);
            let b = c.floor_char_boundary(anchor.byte_offset().min(c.len()));
            (full, c.to_owned(), b)
        } else {
            (anchor.full_path(), String::new(), anchor.byte_offset())
        };

        let (f_path, f_content, f_byte) = if same_el {
            let b = if b_mounted {
                a_content.floor_char_boundary(focus.byte_offset().min(a_content.len()))
            } else {
                focus.byte_offset()
            };
            (a_path.clone(), String::new(), b)
        } else if b_mounted {
            let full = focus.full_path();
            let Some(i) = self.selection_live(&full).filter(|&i| self.is_selectable(i)) else {
                self.clear_text_selection();
                return;
            };
            if self.group_of(i).map(|g| self.tree.node(g).path.as_str()) != group_path.as_deref() {
                self.clear_text_selection();
                return;
            }
            let c = self.content_of(i);
            let b = c.floor_char_boundary(focus.byte_offset().min(c.len()));
            (full, c.to_owned(), b)
        } else {
            (focus.full_path(), String::new(), focus.byte_offset())
        };

        let clamped_changed = a_byte != anchor.byte_offset() || f_byte != focus.byte_offset();
        if let Some(sel) = self.edit.selectable.phase.selection_mut() {
            sel.path = a_path;
            sel.content = a_content;
            sel.anchor = a_byte;
            sel.focus = f_byte;
            if let Some(ae) = sel.anchor_end.as_mut() {
                ae.row_index = ra;
                ae.offset = a_byte;
            }
            if let Some(far) = sel.far.as_mut() {
                far.path = f_path;
                far.content = f_content;
                if let Some(fe) = far.end.as_mut() {
                    fe.row_index = rb;
                    fe.offset = f_byte;
                }
            }
        }
        if clamped_changed {
            self.edit.selectable.bump_revision();
        }
        self.sync_selection_pins();
    }

    /// Mounted `(node_idx, start_byte, end_byte)` highlight ranges for the active `host_owned`
    /// selection, including mounted rows strictly between two unmounted endpoints.
    #[doc(hidden)] pub fn host_selection_ranges(&self) -> Vec<(usize, usize, usize)> {
        let mut out = Vec::new();
        self.host_selection_ranges_into(&mut out);
        out
    }

    #[doc(hidden)] pub fn host_selection_ranges_into(&self, out: &mut Vec<(usize, usize, usize)>) {
        out.clear();
        let Some((anchor, focus)) = self.active_host_endpoints() else {
            return;
        };
        let (start, end) = match self.compare_virtual_endpoints(&anchor, &focus) {
            VirtualSelectionQuery::Ready(Ordering::Greater) => (focus, anchor),
            VirtualSelectionQuery::Ready(Ordering::Less | Ordering::Equal) => (anchor, focus),
            VirtualSelectionQuery::Unmounted | VirtualSelectionQuery::Missing => return,
        };
        self.host_mounted_ranges_between_into(&start, &end, None, out);
    }

    /// Mounted `(node_idx, start_byte, end_byte)` ranges for ordered endpoints `start <= end` in
    /// the same virtual list.
    #[doc(hidden)] pub fn host_mounted_ranges_between(
        &self,
        start: &VirtualSelectionEndpoint,
        end: &VirtualSelectionEndpoint,
        state: Option<crate::states::StatesRef<'_>>,
    ) -> Vec<(usize, usize, usize)> {
        let mut out = Vec::new();
        self.host_mounted_ranges_between_into(start, end, state, &mut out);
        out
    }

    fn host_mounted_ranges_between_into(
        &self,
        start: &VirtualSelectionEndpoint,
        end: &VirtualSelectionEndpoint,
        state: Option<crate::states::StatesRef<'_>>,
        out: &mut Vec<(usize, usize, usize)>,
    ) {
        out.clear();
        if start.list_path() != end.list_path() {
            return;
        }
        let list_path = start.list_path();
        let Some(list_node) = self.selection_live(list_path) else {
            return;
        };
        let Some(v) = self.commit.virtuals.get(list_path) else {
            return;
        };
        if v.selection.scope.inert || v.selection.scope.selection_off {
            return;
        }
        let idx = |k: &str| state.map_or_else(|| v.index_of(k), |s| v.index_of_with_source(k, s));
        let (Some(r0), Some(r1)) = (idx(start.row_key()), idx(end.row_key())) else {
            return;
        };
        if r0 > r1 {
            return;
        }
        let group = v.selection.scope.group_path.as_deref().and_then(|gp| self.selection_live(gp));

        if start.same_element(end) {
            if !v.is_mounted(r0) {
                return;
            }
            let Some(i) = self.selection_live(&start.full_path()).filter(|&i| self.is_selectable(i)) else {
                return;
            };
            let content = self.content_of(i);
            let a = content.floor_char_boundary(start.byte_offset().min(content.len()));
            let b = content.floor_char_boundary(end.byte_offset().min(content.len()));
            if a < b {
                out.push((i, a, b));
            }
            return;
        }
        let Some(g) = group else {
            return;
        };
        let start_node = v
            .is_mounted(r0)
            .then(|| self.selection_live(&start.full_path()).filter(|&i| self.member(i, g)))
            .flatten();
        let end_node = v
            .is_mounted(r1)
            .then(|| self.selection_live(&end.full_path()).filter(|&i| self.member(i, g)))
            .flatten();
        if (v.is_mounted(r0) && start_node.is_none()) || (v.is_mounted(r1) && end_node.is_none()) {
            return;
        }

        let mut mounted_rows = virtual_selection::collect::pinned::MountedRowIndex::for_span(
            r1.saturating_sub(r0).saturating_add(1), v, r0, r1.saturating_add(1),
        );
        for r in v.mounted_indices() {
            if r < r0 || r > r1 {
                continue;
            }
            let Some(row_node) = mounted_rows.find(self, list_node, list_path, v.keys[r].as_str()) else { continue };
            let mut started = r != r0 || start_node.is_none();
            for j in self.tree.walk_preorder(row_node).filter(|&j| self.member(j, g)) {
                if !started {
                    if start_node != Some(j) { continue; }
                    started = true;
                }
                let content = self.content_of(j);
                let len = content.len();
                let a = if start_node == Some(j) {
                    content.floor_char_boundary(start.byte_offset().min(len))
                } else {
                    0
                };
                let b = if end_node == Some(j) {
                    content.floor_char_boundary(end.byte_offset().min(len))
                } else {
                    len
                };
                if a < b { out.push((j, a, b)); }
                if r == r1 && end_node == Some(j) { break; }
            }
        }
    }

    /// `true` when the active `host_owned` selection is non-empty (without building unmounted rows).
    #[doc(hidden)] pub fn has_nonempty_host_selection(&self) -> bool {
        let Some((anchor, focus)) = self.active_host_endpoints() else {
            return false;
        };
        let Some(v) = self.commit.virtuals.get(anchor.list_path()) else {
            return false;
        };
        let (Some(ra), Some(rb)) = (v.index_of(anchor.row_key()), v.index_of(focus.row_key())) else {
            return false;
        };
        if anchor.same_element(&focus) {
            let a = self.clamped_if_mounted(&anchor, ra);
            let b = self.clamped_if_mounted(&focus, rb);
            a != b
        } else {
            true
        }
    }

    /// `true` when the active `host_owned` selection is ordered backward (`focus < anchor`).
    #[doc(hidden)] pub fn host_selection_backward(&self) -> bool {
        let Some((anchor, focus)) = self.active_host_endpoints() else {
            return false;
        };
        matches!(
            self.compare_virtual_endpoints(&anchor, &focus),
            VirtualSelectionQuery::Ready(Ordering::Greater)
        )
    }

    /// `true` when the active `host_owned` selection touches any unmounted virtual row.
    #[doc(hidden)] pub fn host_selection_spans_unmounted(&self) -> bool {
        let Some((anchor, focus)) = self.active_host_endpoints() else {
            return false;
        };
        let Some(v) = self.commit.virtuals.get(anchor.list_path()) else {
            return false;
        };
        let (Some(ra), Some(rb)) = (v.index_of(anchor.row_key()), v.index_of(focus.row_key())) else {
            return false;
        };
        let (r0, r1) = (ra.min(rb), ra.max(rb));
        !v.is_mounted(r0) || !v.is_mounted(r1) || r0 < v.range.start || r1 >= v.range.end || (v.is_col_windowed() && r0 / v.grid_cols != r1 / v.grid_cols)
    }

    /// Full `list_path` of the active `host_owned` selection, if any.
    #[doc(hidden)] pub fn host_selection_list_path(&self) -> Option<&str> {
        let sel = self.edit.selectable.phase.selection().filter(|s| s.host_owned)?;
        sel.anchor_end.as_ref().map(|e| e.list_path.as_str())
    }

    /// Resolves ordered logical endpoints for `document_copy.rs` when the selection is `host_owned`,
    /// without building unmounted rows.
    #[allow(clippy::type_complexity)]
    #[doc(hidden)] pub fn resolve_host_document_ends(
        &self,
    ) -> Option<(
        usize,
        String,
        Option<virtual_selection::EndRef>,
        usize,
        Option<virtual_selection::EndRef>,
        usize,
        crate::VirtualDocumentEndpoint,
        crate::VirtualDocumentEndpoint,
        bool,
        bool,
    )> {
        let (anchor, focus) = self.active_host_endpoints()?;
        let list_path = anchor.list_path().to_owned();
        let list_node = self.selection_live(&list_path)?;
        let v = self.commit.virtuals.get(&list_path)?;
        let (ra, rb) = (v.index_of(anchor.row_key())?, v.index_of(focus.row_key())?);
        let ord = self.compare_virtual_endpoints(&anchor, &focus).ready()?;
        if ord == Ordering::Equal {
            return None;
        }
        let backward = ord == Ordering::Greater;
        let ((start_ep, r0), (end_ep, r1)) = if backward {
            ((focus, rb), (anchor, ra))
        } else {
            ((anchor, ra), (focus, rb))
        };
        let first_end = v
            .is_mounted(r0)
            .then(|| self.selection_live(&start_ep.full_path()).filter(|&i| self.is_selectable(i)))
            .flatten()
            .map(virtual_selection::EndRef::Mounted);
        let last_end = v
            .is_mounted(r1)
            .then(|| self.selection_live(&end_ep.full_path()).filter(|&i| self.is_selectable(i)))
            .flatten()
            .map(virtual_selection::EndRef::Mounted);
        let first_byte = self.clamped_if_mounted(&start_ep, r0);
        let last_byte = self.clamped_if_mounted(&end_ep, r1);
        if start_ep.same_element(&end_ep) && first_byte >= last_byte {
            return None;
        }
        let inner_selection_copy = match (first_end, last_end) {
            (Some(virtual_selection::EndRef::Mounted(i0)), Some(virtual_selection::EndRef::Mounted(i1))) => {
                std::iter::successors(Some(i0), |&p| self.tree.node(p).parent())
                    .take_while(|&p| p != list_node)
                    .any(|p| self.tree.has_selection_copy_hook(p) && self.tree.contains_descendant(p, i1))
            }
            _ => false,
        };
        let start = start_ep.with_byte_offset_ref(first_byte, r0);
        let end = end_ep.with_byte_offset_ref(last_byte, r1);
        Some((
            list_node,
            list_path,
            first_end,
            first_byte,
            last_end,
            last_byte,
            start,
            end,
            backward,
            inner_selection_copy,
        ))
    }

    /// Shows or hides Rune's own selectable highlight and selectable `touch_selection_snapshot()`
    /// for `group` (a `selection_group(true)` key, key path, or full tree path) without affecting
    /// any focused `text_input`. Returns `true` when `group` resolved to a live selection group.
    #[doc(hidden)] pub fn set_virtual_selection_ui_hidden(&mut self, group: &str, hidden: bool) -> bool {
        let Some(g) = self.resolve_selection_group(group) else {
            if !hidden {
                self.edit.selectable.hidden_ui_groups.remove(group);
            }
            return false;
        };
        let path = self.tree.node(g).path.clone();
        let changed = if hidden {
            self.edit.selectable.hidden_ui_groups.insert(path.to_string())
        } else {
            self.edit.selectable.hidden_ui_groups.remove(path.as_str())
                | self.edit.selectable.hidden_ui_groups.remove(group)
        };
        if changed {
            self.commit.dirty = true;
        }
        true
    }

    /// Whether Rune's own selectable highlight and touch selection snapshot are hidden for `group`.
    #[doc(hidden)] pub fn virtual_selection_ui_hidden(&self, group: &str) -> bool {
        if self.edit.selectable.hidden_ui_groups.is_empty() {
            return false;
        }
        match self.resolve_selection_group(group) {
            Some(g) => self.is_group_selection_ui_hidden(&self.tree.node(g).path),
            None => self.edit.selectable.hidden_ui_groups.contains(group),
        }
    }

    fn is_group_selection_ui_hidden(&self, group_path: &str) -> bool {
        self.edit.selectable.hidden_ui_groups.contains(group_path)
    }

    /// `true` when the currently active selectable selection lives inside a group whose Rune
    /// selection highlight and touch handles are hidden by the host.
    #[doc(hidden)] pub fn is_selection_ui_hidden(&self) -> bool {
        if self.edit.selectable.hidden_ui_groups.is_empty() {
            return false;
        }
        if let Some(lp) = self.host_selection_list_path() {
            return self
                .commit
                .virtuals
                .get(lp)
                .and_then(|v| v.selection.scope.group_path.as_deref())
                .is_some_and(|gp| self.is_group_selection_ui_hidden(gp));
        }
        let Some(h) = self.selection_holder_end() else {
            return false;
        };
        self.end_group_path(h)
            .is_some_and(|gp| self.is_group_selection_ui_hidden(gp))
    }

    /// Selection highlight ranges to paint (`empty` when the active selectable selection belongs
    /// to a group with host-managed selection chrome).
    #[cfg(any(test, feature = "test-helpers"))]
    #[doc(hidden)] pub fn painted_selection_ranges(&self) -> Vec<(usize, usize, usize)> {
        let mut out = Vec::new();
        self.painted_selection_ranges_into(&mut out);
        out
    }

    /// Writes active selection highlight ranges into `out` sorted by node index (clearing it first
    /// and preserving its capacity across frames).
    #[doc(hidden)] pub fn painted_selection_ranges_into(
        &self,
        out: &mut Vec<(usize, usize, usize)>,
    ) {
        use virtual_selection::EndRef;
        out.clear();
        let Some(sel) = self.edit.selectable.phase.selection() else {
            return;
        };
        if self.is_selection_ui_hidden() {
            return;
        }
        if sel.host_owned {
            self.host_selection_ranges_into(out);
            if !out.is_sorted_by_key(|r| r.0) { out.sort_by_key(|r| r.0); }
            return;
        }
        let Some(h) = self.selection_holder_end() else {
            return;
        };
        let Some(f) = self.focus_holder_end(h) else {
            return;
        };
        if f == h {
            let EndRef::Mounted(i) = h else {
                return;
            };
            let (a, b) = (sel.anchor.min(sel.focus), sel.anchor.max(sel.focus));
            if a < b && b <= self.content_of(i).len() {
                out.push((i, a, b));
            }
            return;
        }
        let ((first, a), (last, b)) = if self.tree_order(h) < self.tree_order(f) {
            ((h, sel.anchor), (f, sel.focus))
        } else {
            ((f, sel.focus), (h, sel.anchor))
        };
        let Some(g_path) = self.end_group_path(h) else {
            return;
        };
        let Some(g) = self.selection_live(g_path) else {
            return;
        };
        if let (EndRef::Mounted(i0), EndRef::Mounted(i1)) = (first, last) {
            for j in virtual_selection::order::walk_preorder_inclusive(&self.tree, g, i0, i1).filter(|&j| self.member(j, g)) {
                let len = self.content_of(j).len();
                let (s, e) = (
                    if j == i0 { a.min(len) } else { 0 },
                    if j == i1 { b.min(len) } else { len },
                );
                if s < e {
                    out.push((j, s, e));
                }
            }
            if !out.is_sorted_by_key(|r| r.0) { out.sort_by_key(|r| r.0); }
            return;
        }
        let (first_ord, last_ord) = (self.tree_order(first), self.tree_order(last));
        for j in self.group_texts(g) {
            let end_j = EndRef::Mounted(j);
            let ord = self.tree_order(end_j);
            if ord < first_ord || ord > last_ord {
                continue;
            }
            let len = self.content_of(j).len();
            let (s, e) = (
                if end_j == first { a.min(len) } else { 0 },
                if end_j == last { b.min(len) } else { len },
            );
            if s < e {
                out.push((j, s, e));
            }
        }
        if !out.is_sorted_by_key(|r| r.0) { out.sort_by_key(|r| r.0); }
    }

    /// Updates the host handle drag point (in window points, after zoom) for `group`, driving
    /// Rune's `edge_scroll` pump with `HANDLE_EDGE_MARGIN` without mutating selection. Consumes
    /// and returns any scroll delta accumulated since the previous update/stop.
    #[doc(hidden)] pub fn virtual_selection_edge_scroll_update(
        &mut self,
        group: &str,
        window_x: f32,
        window_y: f32,
    ) -> VirtualEdgeScrollStatus {
        if !window_x.is_finite() || !window_y.is_finite() {
            self.virtual_selection_edge_scroll_stop();
            return self.virtual_selection_edge_scroll_status();
        }
        let Some(g) = self.resolve_selection_group(group) else {
            self.virtual_selection_edge_scroll_stop();
            return self.virtual_selection_edge_scroll_status();
        };
        let zoom = self.host.zoom.k.max(1e-4);
        let (x, y) = (window_x / zoom, window_y / zoom);
        let group_path = self.tree.node(g).path.clone();
        self.edit.handle_drag = HandleDrag::host(group_path.as_str(), (x, y));
        self.edge_scroll_moved(x, y);
        let delta = std::mem::take(&mut self.edit.selectable.host_scroll_delta);
        VirtualEdgeScrollStatus {
            active: self.edit.selectable.edge.running(),
            revision: self.edit.selectable.edge_scroll_rev,
            delta,
        }
    }

    /// Non-destructive snapshot of the host edge-scroll pump and accumulated scroll delta.
    #[doc(hidden)] pub fn virtual_selection_edge_scroll_status(&self) -> VirtualEdgeScrollStatus {
        VirtualEdgeScrollStatus {
            active: self.edit.handle_drag.is_host() && self.edit.selectable.edge.running(),
            revision: self.edit.selectable.edge_scroll_rev,
            delta: self.edit.selectable.host_scroll_delta,
        }
    }

    /// Stops host-driven edge scrolling (e.g. when a UIKit handle drag releases).
    #[doc(hidden)] pub fn virtual_selection_edge_scroll_stop(&mut self) {
        if self.edit.handle_drag.is_host() {
            self.edit.handle_drag = HandleDrag::Idle;
            self.edit.stop_edge_scroll();
        }
        self.edit.selectable.host_scroll_delta = [0.0, 0.0];
    }

    /// Finds the scroll viewport associated with a host edge-scroll `group_path` on `horizontal`
    /// axis: checks ancestors (including the group itself) first, then falls back to any virtual
    /// list scoped to that group.
    #[doc(hidden)] pub fn host_edge_scroll_viewport(&self, group_path: &str, horizontal: bool) -> Option<usize> {
        let g = self.selection_live(group_path)?;
        if let Some(anc) = std::iter::successors(Some(g), |&p| self.tree.node(p).parent()).find(|&p| {
            self.tree.node(p).scroll.is_some() && self.tree.node(p).scroll_axes.has(horizontal)
        }) {
            return Some(anc);
        }
        for v in self.commit.virtuals.values() {
            if v.selection.scope.group_path.as_deref() == Some(group_path)
                && let Some(si) = self.selection_live(&v.scroll_path)
                && self.tree.node(si).scroll.is_some()
                && self.tree.node(si).scroll_axes.has(horizontal)
            {
                return Some(si);
            }
        }
        None
    }
}
