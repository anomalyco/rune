//! Resolves the first and last selectable ends under a mounted node, across unbuilt rows.
use super::super::EndRef;
use crate::runtime::{RuntimeCore, ViewDriver};

impl RuntimeCore {
    /// Finds the first and last selectable texts inside mounted node `root` (including unbuilt rows
    /// of any virtual list under `root`), pinning offscreen end rows as needed.
    pub(crate) fn virtual_span_under(&mut self, app: &dyn ViewDriver, root: usize) -> Option<(EndRef, EndRef)> {
        let list_path = (root..self.tree.nodes.len())
            .take_while(|&j| self.tree.is_descendant(j, root))
            .find_map(|j| {
                self.commit.virtuals.get(self.tree.nodes[j].path.as_str())
                    .filter(|v| !v.keys.is_empty())
                    .map(|_| self.tree.nodes[j].path.to_string())
            })?;
        let list_node = self.live(&list_path)?;
        let g_path = if self.tree.nodes[root].selection_group() {
            Some(self.tree.nodes[root].path.to_string())
        } else {
            self.group_of(root).map(|g| self.tree.nodes[g].path.to_string())
        };

        // 1. Find the first selectable text under `root`.
        let first_before = (root..list_node)
            .filter(|&j| self.tree.is_descendant(j, root) && self.is_selectable(j) && !self.subtree_exiting(j) && self.selection_allowed(j))
            .find(|&j| match &g_path {
                Some(gp) => self.group_of(j).is_some_and(|g| &self.tree.nodes[g].path == gp),
                None => true,
            })
            .map(EndRef::Mounted);

        let mut first_row_pin: Option<(usize, String)> = None;
        let first_end = if let Some(e) = first_before {
            Some(e)
        } else {
            let count = self.commit.virtuals[list_path.as_str()].keys.len();
            let mut found = None;
            for r in 0..count {
                let range = self.commit.virtuals[list_path.as_str()].range.clone();
                if range.contains(&r) {
                    let row_path = crate::runtime::flatten::node_path(&list_path, Some(&self.commit.virtuals[list_path.as_str()].keys[r]), 0);
                    if let Some(j) = (list_node + 1..self.tree.nodes.len())
                        .take_while(|&j| self.tree.is_descendant(j, root))
                        .filter(|&j| {
                            (self.tree.nodes[j].path == row_path
                                || self.tree.nodes[j].path.strip_prefix(&row_path).is_some_and(|s| s.starts_with('/')))
                                && self.is_selectable(j) && !self.subtree_exiting(j) && self.selection_allowed(j)
                        })
                        .find(|&j| match &g_path {
                            Some(gp) => self.group_of(j).is_some_and(|g| &self.tree.nodes[g].path == gp),
                            None => true,
                        })
                    {
                        found = Some(EndRef::Mounted(j));
                        break;
                    }
                } else {
                    let (mut texts, mut providers) = (Vec::new(), Vec::new());
                    self.build_unmounted_row(app, &list_path, r, &mut texts, &mut providers);
                    if let Some(t) = texts.iter().find(|t| match &g_path {
                        Some(gp) => t.group_path.as_deref() == Some(gp.as_str()),
                        None => true,
                    }) {
                        first_row_pin = Some((r, t.path.clone()));
                        break;
                    }
                }
            }
            if let Some((r, path)) = first_row_pin {
                self.pin_offscreen_row(app, &list_path, r);
                found = self.resolve_end(&path, None);
            }
            found
        }?;

        let target_group = g_path.or_else(|| self.end_group_path(first_end).map(str::to_owned));
        let Some(gp) = target_group else {
            return Some((first_end, first_end));
        };

        // 2. Find the last selectable text under `root` in `gp`.
        let list_end = self.tree.subtree_end(list_node);
        let last_after = (list_end + 1..self.tree.nodes.len())
            .take_while(|&j| self.tree.is_descendant(j, root))
            .filter(|&j| {
                self.is_selectable(j) && !self.subtree_exiting(j) && self.selection_allowed(j)
                    && self.group_of(j).is_some_and(|g| self.tree.nodes[g].path == gp)
            })
            .last()
            .map(EndRef::Mounted);

        let last_end = if let Some(e) = last_after {
            e
        } else {
            let count = self.commit.virtuals[list_path.as_str()].keys.len();
            let mut last_row_pin: Option<(usize, String)> = None;
            let mut found = None;
            for r in (0..count).rev() {
                let range = self.commit.virtuals[list_path.as_str()].range.clone();
                if range.contains(&r) {
                    let row_path = crate::runtime::flatten::node_path(&list_path, Some(&self.commit.virtuals[list_path.as_str()].keys[r]), 0);
                    if let Some(j) = (list_node + 1..=list_end)
                        .filter(|&j| {
                            (self.tree.nodes[j].path == row_path
                                || self.tree.nodes[j].path.strip_prefix(&row_path).is_some_and(|s| s.starts_with('/')))
                                && self.is_selectable(j) && !self.subtree_exiting(j) && self.selection_allowed(j)
                                && self.group_of(j).is_some_and(|g| self.tree.nodes[g].path == gp)
                        })
                        .last()
                    {
                        found = Some(EndRef::Mounted(j));
                        break;
                    }
                } else {
                    let (mut texts, mut providers) = (Vec::new(), Vec::new());
                    self.build_unmounted_row(app, &list_path, r, &mut texts, &mut providers);
                    if let Some(t) = texts.iter().rev().find(|t| t.group_path.as_deref() == Some(gp.as_str())) {
                        last_row_pin = Some((r, t.path.clone()));
                        break;
                    }
                }
            }
            if let Some((r, path)) = last_row_pin {
                self.pin_offscreen_row(app, &list_path, r);
                found = self.resolve_end(&path, None);
            }
            found.unwrap_or(first_end)
        };

        let first_path = self.end_path(first_end).to_owned();
        let last_path = self.end_path(last_end).to_owned();
        Some((self.resolve_end(&first_path, None)?, self.resolve_end(&last_path, None)?))
    }
}
