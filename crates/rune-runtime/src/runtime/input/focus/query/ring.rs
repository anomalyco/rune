//! Focus rings: which node draws the default ring, a node's own active ring outline, and the
//! per-tree ring-owner table behind `Cx::force_focus_rings`.

use super::*;

impl RuntimeCore {
    #[doc(hidden)] pub fn focus_ring_visible(&self, i: usize) -> bool {
        // `Cx::force_focus_rings`: the ring of whichever control owns node `i`.
        if self.commit.defaults.force_focus_rings {
            return ancestor_indices(&self.tree, Some(i)).any(|j| self.can_focus(j));
        }
        if !self.kbd.focus.keyboard() {
            return false;
        }
        self.focus_ring_owner_focused(i)
    }

    /// Whether node `i` or its owning focusable ancestor currently holds focus, independent of
    /// input modality. Stops at the nearest `takes_focus` node so a nested control never inherits
    /// an enclosing control's focus.
    #[inline]
    #[doc(hidden)] pub fn focus_ring_owner_focused(&self, i: usize) -> bool {
        for j in ancestor_indices(&self.tree, Some(i)) {
            if self.kbd.focus.is(&self.tree.node(j).path) {
                return true;
            }
            // A nested focusable owns its ring, never inherit another control's focus.
            if self.takes_focus(self.tree.node(j)) {
                return false;
            }
        }
        false
    }

    /// Whether node `i`'s `El::focus_within_ring` / `El::focus_visible_within_ring` is active,
    /// accounting for `El::focus_ring_always` and descendant keys listed via
    /// `El::focus_within_ring_except`.
    #[inline]
    #[doc(hidden)] pub fn within_ring_active(
        &self,
        i: usize,
        fc: &crate::el::FocusSpec,
        entered_by_keys: bool,
    ) -> bool {
        if fc.within_keyboard && !fc.ring_always && !entered_by_keys {
            return false;
        }
        let Some(focused) = self.kbd.focus.path() else {
            return false;
        };
        let path = self.tree.node(i).path.as_str();
        let Some(rest) = focused.strip_prefix(path) else {
            return false;
        };
        if rest.is_empty() {
            return true;
        }
        let Some(desc) = rest.strip_prefix('/') else {
            return false;
        };
        !fc.ring_except.iter().any(|key| {
            desc.split('/')
                .any(|seg| crate::runtime::element_path::segment_matches_key(seg, key))
        })
    }

    /// Active focus ring outline painted on node `i`, if any.
    #[inline]
    #[doc(hidden)] pub fn node_focus_ring(
        &self,
        i: usize,
        default_ring: Option<usize>,
    ) -> Option<crate::el::Outline> {
        if default_ring == Some(i) || self.forced_default_ring(i) {
            return Some(self.default_focus_ring());
        }
        let fc = self.tree.node(i).focus.get()?;
        let ring = fc.ring?;
        let active = if let Some(key) = fc.ring_for.as_deref() {
            (fc.ring_always || self.kbd.focus.keyboard())
                && self.kbd.focus.path().is_some_and(|p| {
                    p.rsplit('/').next().is_some_and(|seg| {
                        crate::runtime::element_path::segment_matches_key(seg, key)
                    })
                })
        } else if fc.within {
            self.within_ring_active(i, fc, self.kbd.focus.entered_by_keys())
        } else if self.commit.defaults.force_focus_rings {
            self.focus_ring_visible(i)
        } else {
            (fc.ring_always || self.kbd.focus.keyboard()) && self.focus_ring_owner_focused(i)
        };
        active.then_some(ring)
    }

    /// The focused element that draws the default ring, if any (see `El::no_focus_ring`).
    #[doc(hidden)] pub fn default_ring_owner(&self) -> Option<usize> {
        if !self.kbd.focus.keyboard() {
            return None;
        }
        let i = self.focused_index()?;
        let n = self.tree.node(i);
        // A focused link shows its focus with its own hover look.
        // A modal that holds focus itself (`Cx::web_focus`) shows none, as a web dialog doesn't.
        // A hosted native view that holds platform first responder draws its own native ring.
        if n.input.is_some()
            || n.focus.highlight.is_some()
            || self.edit.link_focused(n)
            || !self.can_focus(i)
            || n.native_view
                .as_ref()
                .is_some_and(|nv| self.kbd.native_view_focus.suppresses_default_ring(nv.view_id()))
        {
            return None;
        }
        if self.focus_group(i).is_some_and(|g| {
            LIST_ROLES.contains(&self.tree.node(g).role())
                || VERTICAL_ROLES.contains(&self.tree.node(g).role())
        }) {
            return None;
        }
        if self.commit.defaults.force_focus_rings {
            return (!self.query_ring_owners(None)).then_some(i);
        }
        let own = if self.tree.topo_is_synced() {
            let subtree_has_own = |root: usize| -> bool {
                let mut cursor = self.tree.walk_preorder_skip(root);
                while let Some(j) = cursor.next() {
                    let m = self.tree.node(j);
                    if j != root && self.takes_focus(m) && !self.kbd.focus.is(&m.path) {
                        cursor.skip_subtree(j);
                        continue;
                    }
                    if m.focus.ring.is_some() || m.focus.ring_off {
                        return true;
                    }
                }
                false
            };
            subtree_has_own(i)
                || self
                    .tree
                    .exiting_slots()
                    .any(|k| k != i && self.kbd.focus.is(&self.tree.node(k).path) && subtree_has_own(k))
        } else {
            self.tree.walk_nodes().any(|(j, m)| {
                (m.focus.ring.is_some() || m.focus.ring_off) && self.focus_ring_visible(j)
            })
        };
        (!own).then_some(i)
    }

    /// Under `Cx::force_focus_rings`, whether node `i` draws the default ring: a control that
    /// can take focus and would draw it when focused (see [`Self::default_ring_owner`]), with no
    /// ring of its own on it or on a part of it.
    #[doc(hidden)] pub fn forced_default_ring(&self, i: usize) -> bool {
        if !self.commit.defaults.force_focus_rings || !self.can_focus(i) {
            return false;
        }
        let n = self.tree.node(i);
        if n.input.is_some() || n.focus.highlight.is_some() || links::link_count(n) > 0 {
            return false;
        }
        if self.focus_group(i).is_some_and(|g| {
            LIST_ROLES.contains(&self.tree.node(g).role())
                || VERTICAL_ROLES.contains(&self.tree.node(g).role())
        }) {
            return false;
        }
        // A part's own ring belongs to its nearest focusable ancestor-or-self.
        !self.custom_ring_owner(i)
    }

    /// Whether some node's ring (or ring-off) resolves to `i` as its nearest focusable
    /// ancestor-or-self. Answers from a table rebuilt once per tree, so a paint asks in O(1)
    /// per painted control rather than walking every node with ring parts for each of them.
    ///
    /// The stamp is the nodes the table indexes, not the paint: `prune_exited` and a mid-commit
    /// node swap shift indices while bumping only the node generation, and every paint frame
    /// bumps the build generation without touching the tree at all.
    fn query_ring_owners(&self, query: Option<usize>) -> bool {
        let basic = (
            self.commit.commit_gen(),
            self.tree.nodes_gen(),
            self.tree.live_len(),
            self.tree.storage_ptr(),
        );
        let full = self.tab_base_stamp();
        {
            let cache = self.commit.ring_owners.borrow();
            if cache.stamp == Some(basic)
                && let Some((cached_full, any_owner)) = self.kbd.focus_index.ring_meta.get()
                && cached_full == full
            {
                return match query {
                    Some(i) => cache.owners.get(i).copied().unwrap_or(false),
                    None => any_owner,
                };
            }
        }
        // Rebuild strictly outside `RefCell` borrows so `can_focus()` / `takes_tab_focus()`
        // dynamic dispatch cannot panic on re-entrancy.
        let mut owners = vec![false; self.tree.slot_cap()];
        let mut any_owner = false;
        let mut has_native_view = false;
        #[cfg(any(test, feature = "test-helpers"))]
        super::note_ring_scan(self.tree.live_len());
        for (j, n) in self.tree.walk_nodes() {
            if !n.focus.disabled && !n.focus.opt_out && n.native_view.is_some() {
                has_native_view = true;
            }
            if (n.focus.ring.is_some() || n.focus.ring_off)
                && let Some(owner) = self.owner_of(j)
            {
                owners[owner] = true;
                any_owner = true;
            }
        }
        let result = match query {
            Some(i) => owners.get(i).copied().unwrap_or(false),
            None => any_owner,
        };
        let mut cache = self.commit.ring_owners.borrow_mut();
        if has_native_view {
            cache.stamp = None;
            cache.owners.clear();
            self.kbd.focus_index.ring_meta.set(None);
        } else {
            cache.stamp = Some(basic);
            cache.owners = owners;
            self.kbd.focus_index.ring_meta.set(Some((full, any_owner)));
        }
        result
    }

    fn custom_ring_owner(&self, i: usize) -> bool {
        self.query_ring_owners(Some(i))
    }

    /// The nearest node at or above `j` that can take focus.
    fn owner_of(&self, j: usize) -> Option<usize> {
        ancestor_indices(&self.tree, Some(j)).find(|&k| self.can_focus(k))
    }

    /// The view's `Cx::focus_ring`, else AppKit's: 3 points just outside the border box.
    #[doc(hidden)] pub fn default_focus_ring(&self) -> crate::el::Outline {
        self.commit
            .defaults
            .focus_ring
            .unwrap_or(crate::el::Outline {
                width: 3.0,
                offset: 0.0,
                color: self.host.system_accent.focus(self.env.system_dark),
            })
    }
}
