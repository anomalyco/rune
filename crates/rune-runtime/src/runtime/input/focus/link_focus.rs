//! Inline-link keyboard focus change notifications (`El::on_link_focus`).

use super::*;

/// The last focused inline link reported to a text node's [`crate::El::on_link_focus`] handler.
#[doc(hidden)] pub struct ReportedLinkFocus {
    #[doc(hidden)] pub path: String,
    #[doc(hidden)] pub node_id: NodeId,
    #[doc(hidden)] pub link_index: usize,
    #[doc(hidden)] pub link_id: String,
    #[doc(hidden)] pub handler: crate::el::LinkFocusFn,
    #[doc(hidden)] pub local_only: bool,
}

/// How a focus transition initializes inline-link focus before notifying callbacks.
#[derive(Clone, Copy)]
#[doc(hidden)] pub enum LinkFocusEntry {
    /// Leave inline-link focus as `set_focus_entry` left it (blurred on move, kept if unchanged).
    None,
    /// Enter the focused node's inline links from the start (`false`) or end (`true`).
    Enter { backward: bool },
    /// Focus inline link `k` of the focused node directly.
    Index(usize),
}

impl RuntimeCore {
    /// The currently focused inline link that carries an `El::on_link_focus` handler, if any.
    fn current_link_focus_target(
        &self,
        old_nodes: Option<&types::OldTreeView<'_>>,
    ) -> Option<(usize, usize, String, crate::el::LinkFocusFn, bool)> {
        let path = self.kbd.focus.path()?;
        let k = self.edit.link_focus()?;
        let i = if old_nodes.is_some() {
            self.tree.find_path(path, |_| true)?
        } else {
            self.live_index(path)?
        };
        let n = self.tree.node(i);
        if n.input.is_some() || n.focus.disabled || n.inert() {
            return None;
        }
        let cold = n.text_spec()?.cold.get()?;
        let handler = cold.on_link_focus.clone()?;
        let link = cold.links.get(k)?;
        if old_nodes.is_none() && (!self.allowed(i) || self.node_disabled(i)) {
            return None;
        }
        let local_only = self.is_node_local_only(i);
        Some((i, k, link.id.clone(), handler, local_only))
    }

    /// First drawn line box `[left, top, width, height]` in window points for focused link `k`
    /// of node `i`, falling back to laid-out target bounds during `sync_requested_focus` before
    /// the newly measured tree has been painted.
    fn link_focus_rect(&self, i: usize, k: usize, old_nodes: Option<&types::OldTreeView<'_>>) -> Option<[f32; 4]> {
        if self.tree.built
            && let Some(r) = self.link_first_rect(i, k)
        {
            return Some(r);
        }
        if let Some(old) = old_nodes
            && self.paint.drawn.len() == old.saved_slot_len()
            && let Some(old_i) = old.old_slot_by_id(self.tree.node(i).id, Some(i))
            && old.old_node(old_i).is_some_and(|o| {
                let og = self.tree.prev_geom(&self.commit.layout);
                o.id == self.tree.node(i).id && og.target_old(old, old_i) == self.node_target(i)
            })
            && let Some(d) = self.paint.drawn.get(old_i).copied().filter(|d| d[2] > 0.0 || d[3] > 0.0)
        {
            let d = self.spatial_offset_xywh(old_i, d);
            let z = self.paint.drawn_scale.get(old_i).copied().unwrap_or(1.0);
            if let Some(r) = self.link_first_rect_in_box(
                i,
                k,
                [d[0], d[1], d[0] + d[2], d[1] + d[3]],
                z,
                Some(old_i),
            ) {
                return Some(r);
            }
        }
        let t = self.target_box_in_window(i);
        if !(t[2] > t[0] && t[3] > t[1]) {
            return None;
        }
        let [sx, sy] =
            crate::runtime::motion::tracks::scrolling::scrolled_delta_f64_tree(&self.tree, &self.scroll.scrolls, &self.commit.virtuals, i);
        let rect = [
            (f64::from(t[0]) + sx) as f32,
            (f64::from(t[1]) + sy) as f32,
            (f64::from(t[2]) + sx) as f32,
            (f64::from(t[3]) + sy) as f32,
        ];
        self.link_first_rect_in_box(i, k, rect, 1.0, None)
    }

    /// Reconciles `El::on_link_focus` against the current focused inline link, firing leaves
    /// before enters (and a single direct transition when switching between links inside the same
    /// text element). Returns `(local_dirty, shared_dirty, merged_tx)` when any handler ran.
    #[doc(hidden)] pub fn notify_link_focus_change(
        &mut self,
        app: &mut dyn AppDriver,
        old_nodes: Option<(&types::OldTreeScratch, &types::CommitUndo)>,
    ) -> Option<(bool, bool, Tx)> {
        if self.edit.link_focus_reported().is_none()
            && (self.kbd.focus.path().is_none() || self.edit.link_focus().is_none())
        {
            return None;
        }
        let next = {
            let ov = old_nodes.map(|(s, u)| self.tree.old_tree_view(s, u));
            self.current_link_focus_target(ov.as_ref())
        };
        let same = match (self.edit.link_focus_reported(), &next) {
            (Some(cur), Some((i, k, id, _, _))) => {
                cur.path == self.tree.node(*i).path
                    && cur.node_id == self.tree.node(*i).id
                    && cur.link_index == *k
                    && cur.link_id == *id
            }
            (None, None) => true,
            _ => false,
        };
        if same {
            if let (Some(cur), Some((_, _, _, handler, local_only))) =
                (self.edit.link_focus_reported_mut().as_deref_mut(), next)
            {
                cur.handler = handler;
                cur.local_only = local_only;
            }
            return None;
        }

        let prev = self.edit.link_focus_reported_mut().take();
        let mut calls: Vec<(crate::el::LinkFocusFn, Option<String>, Option<[f32; 4]>, bool)> =
            Vec::with_capacity(2);
        if let Some(old) = prev
            && next.as_ref().is_none_or(|(i, ..)| old.path != self.tree.node(*i).path)
        {
            let ReportedLinkFocus { path: old_path, handler: old_handler, local_only: old_local, .. } = *old;
            let (leave_handler, leave_local) = self
                .tree
                .find_path(&old_path, |i| old_nodes.is_some() || !self.subtree_exiting(i))
                .and_then(|i| {
                    let f = self.tree.node(i).text_spec()?.cold.get()?.on_link_focus.clone()?;
                    Some((f, self.is_node_local_only(i)))
                })
                .unwrap_or((old_handler, old_local));
            calls.push((leave_handler, None, None, leave_local));
        }
        if let Some((i, k, id, handler, local_only)) = next {
            let new_path = self.tree.node(i).path.to_string();
            let new_node_id = self.tree.node(i).id;
            let rect = {
                let ov = old_nodes.map(|(s, u)| self.tree.old_tree_view(s, u));
                self.link_focus_rect(i, k, ov.as_ref())
            };
            *self.edit.link_focus_reported_mut() = Some(Box::new(ReportedLinkFocus {
                path: new_path,
                node_id: new_node_id,
                link_index: k,
                link_id: id.clone(),
                handler: handler.clone(),
                local_only,
            }));
            calls.push((handler, Some(id), rect, local_only));
        }
        if calls.is_empty() {
            return None;
        }
        let mut out = Tx::default();
        let mut dirty = false;
        let mut shared_dirty = false;
        for (f, id, rect, node_local) in calls {
            let mut one = self.transaction(app);
            (f.0)(app.states(), id.as_deref(), rect, &mut one);
            if node_local {
                one.local_only = true;
            }
            if std::mem::take(&mut one.live_only) {
                one.strip_live_only_motion();
            } else {
                dirty = true;
                if !one.local_only {
                    shared_dirty = true;
                }
            }
            merge(&mut out, one);
        }
        Some((dirty, shared_dirty, out))
    }

    /// Focuses text node `path` directly on inline link `link` (used by assistive Focus actions).
    #[doc(hidden)] pub fn set_focus_link(
        &mut self,
        app: &mut dyn AppDriver,
        path: String,
        link: usize,
    ) -> bool {
        let (changed, cb_changed) = self.set_focus_notifying_with_links(
            app,
            Some(path),
            true,
            true,
            LinkFocusEntry::Index(link),
        );
        changed || cb_changed
    }
}
