//! Resolves the first and last selectable ends under a mounted node across all sibling and nested
//! virtual lists (including unbuilt rows).
use super::super::EndRef;
use crate::runtime::{RuntimeCore, ViewDriver};

enum FoundEnd {
    Mounted(usize),
    Unmounted {
        list_path: String,
        row_index: usize,
        text_path: String,
    },
}

impl RuntimeCore {
    /// Hydrates any unhydrated virtual list (including nested lists) whose logical row range
    /// intersects the active selection span, then reseals the between-hash.
    ///
    /// Deferred while app state has an uncommitted change so the retained `RowSource` does not
    /// populate `v.keys` or reseal `between` from newer state before `Measurement::window`
    /// reconciles `virtual_rows_version` and `keys_gen`; the post-commit `selection_changes` pass
    /// hydrates once the commit finishes.
    #[doc(hidden)] pub fn hydrate_selection_crossed_prefixes(&mut self, app: &dyn ViewDriver) {
        if !self.has_unhydrated_virtual_prefix() || self.prefix_hydration_state_untrusted() {
            return;
        }
        let Some(h) = self.selection_holder_end() else { return };
        let Some(f) = self.focus_holder_end(h) else { return };
        if h == f {
            return;
        }
        let (oh, of) = (self.tree_order(h), self.tree_order(f));
        let (first_ord, last_ord) = if oh <= of { (oh, of) } else { (of, oh) };
        let targets: Vec<(String, usize)> = self
            .commit
            .virtuals
            .iter()
            .filter_map(|(lp, v)| {
                if !v.has_unhydrated_prefix() {
                    return None;
                }
                let ln = self.selection_live(lp)?;
                let (_, r1) = self.list_row_span_in_range(ln, v, &first_ord, &last_ord)?;
                (r1 >= v.keys.len()).then(|| (lp.clone(), r1.saturating_add(1)))
            })
            .collect();
        if targets.is_empty() {
            return;
        }
        for (lp, target) in targets {
            self.hydrate_virtual_prefix_to(app, &lp, target);
        }
        self.seal_between();
    }

    /// Finds the first and last selectable texts inside mounted node `root` (including unbuilt rows
    /// of every sibling and nested virtual list under `root`), pinning offscreen end rows as needed.
    #[doc(hidden)] pub fn virtual_span_under(&mut self, app: &dyn ViewDriver, root: usize) -> Option<(EndRef, EndRef)> {
        let has_virtual = self.tree.walk_preorder(root).any(|j| {
            !self.subtree_exiting(j)
                && self.selection_allowed(j)
                && self
                    .commit
                    .virtuals
                    .get(self.tree.node(j).path.as_str())
                    .is_some_and(|v| v.logical_item_count() > 0 && !v.selection.scope.inert)
        });
        if !has_virtual {
            return None;
        }
        if self.has_unhydrated_virtual_prefix() {
            let unhydrated: Vec<String> = self.tree.walk_preorder(root)
                .filter(|&j| !self.subtree_exiting(j) && self.selection_allowed(j))
                .filter_map(|j| {
                    let p = self.tree.node(j).path.as_str();
                    self.commit
                        .virtuals
                        .get(p)
                        .is_some_and(|v| !v.selection.scope.inert && v.has_unhydrated_prefix())
                        .then(|| p.to_owned())
                })
                .collect();
            for lp in unhydrated {
                self.hydrate_virtual_prefix_to(app, &lp, usize::MAX);
            }
        }
        let g_path = if self.tree.node(root).selection_group() {
            Some(self.tree.node(root).path.to_string())
        } else {
            self.group_of(root).map(|g| self.tree.node(g).path.to_string())
        };

        // 1. Find the first selectable text under `root` in pre-order.
        let first_found = self.find_first_under(app, root, g_path.as_deref())?;
        let first_end = match first_found {
            FoundEnd::Mounted(j) => EndRef::Mounted(j),
            FoundEnd::Unmounted { list_path, row_index, text_path } => {
                self.pin_offscreen_row(app, &list_path, row_index);
                self.resolve_end(&text_path, None)?
            }
        };
        let first_path = self.end_path(first_end).to_owned();

        let target_group = g_path.or_else(|| self.end_group_path(first_end).map(str::to_owned));
        let Some(gp) = target_group else {
            return Some((first_end, first_end));
        };

        // 2. Find the last selectable text under `root` in `gp` in reverse pre-order.
        let last_found = self.find_last_in_subtree(app, root, &gp);
        let last_path = match last_found {
            Some(FoundEnd::Mounted(j)) => self.tree.node(j).path.to_string(),
            Some(FoundEnd::Unmounted { list_path, row_index, text_path }) => {
                self.pin_offscreen_row(app, &list_path, row_index);
                text_path
            }
            None => first_path.clone(),
        };

        Some((self.resolve_end(&first_path, None)?, self.resolve_end(&last_path, None)?))
    }

    fn matches_group_mounted(&self, j: usize, g_path: Option<&str>) -> bool {
        match g_path {
            Some(gp) => self.group_of(j).is_some_and(|g| self.tree.node(g).path == gp),
            None => true,
        }
    }

    fn find_first_under(
        &self,
        app: &dyn ViewDriver,
        root: usize,
        g_path: Option<&str>,
    ) -> Option<FoundEnd> {
        let mut cur = self.tree.walk_preorder_skip(root);
        while let Some(j) = cur.next() {
            let path = self.tree.node(j).path.as_str();
            if let Some(v) = self.commit.virtuals.get(path)
                && !self.subtree_exiting(j)
                && self.selection_allowed(j)
                && !v.selection.scope.inert
            {
                for r in 0..v.keys.len() {
                    if v.is_mounted(r) {
                        let row_path = crate::runtime::flatten::node_path(path, Some(&v.keys[r]), 0);
                        if let Some(row_node) = self.tree.children(j).find(|&c| self.tree.node(c).path == row_path && !self.subtree_exiting(c))
                            && let Some(hit) = self.find_first_under(app, row_node, g_path)
                        {
                            return Some(hit);
                        }
                    } else {
                        let row_key = &v.keys[r];
                        if v.selection.pins.has_text_row(row_key) {
                            if let Some(t) = v.selection.pins.texts().iter().find(|t| {
                                &t.row_key == row_key && g_path.is_none_or(|gp| t.group_path.as_deref() == Some(gp))
                            }) {
                                return Some(FoundEnd::Unmounted {
                                    list_path: path.to_owned(),
                                    row_index: r,
                                    text_path: t.path.clone(),
                                });
                            }
                        } else {
                            let (mut texts, mut providers) = (Vec::new(), Vec::new());
                            self.build_unmounted_row(app, path, r, &mut texts, &mut providers);
                            if let Some(t) = texts.iter().find(|t| g_path.is_none_or(|gp| t.group_path.as_deref() == Some(gp))) {
                                return Some(FoundEnd::Unmounted {
                                    list_path: path.to_owned(),
                                    row_index: r,
                                    text_path: t.path.clone(),
                                });
                            }
                        }
                    }
                }
                cur.skip_subtree(j);
                continue;
            }
            if self.is_selectable(j)
                && !self.subtree_exiting(j)
                && self.selection_allowed(j)
                && self.matches_group_mounted(j, g_path)
            {
                return Some(FoundEnd::Mounted(j));
            }
        }
        None
    }

    fn find_last_in_subtree(
        &self,
        app: &dyn ViewDriver,
        node: usize,
        gp: &str,
    ) -> Option<FoundEnd> {
        if self.subtree_exiting(node) {
            return None;
        }
        let path = self.tree.node(node).path.as_str();
        if let Some(v) = self.commit.virtuals.get(path)
            && self.selection_allowed(node)
            && !v.selection.scope.inert
        {
            for r in (0..v.keys.len()).rev() {
                if v.is_mounted(r) {
                    let row_path = crate::runtime::flatten::node_path(path, Some(&v.keys[r]), 0);
                    if let Some(row_node) = self.tree.children(node).find(|&c| self.tree.node(c).path == row_path && !self.subtree_exiting(c))
                        && let Some(hit) = self.find_last_in_subtree(app, row_node, gp)
                    {
                        return Some(hit);
                    }
                } else {
                    let row_key = &v.keys[r];
                    if v.selection.pins.has_text_row(row_key) {
                        if let Some(t) = v
                            .selection
                            .pins
                            .texts()
                            .iter()
                            .rev()
                            .find(|t| &t.row_key == row_key && t.group_path.as_deref() == Some(gp))
                        {
                            return Some(FoundEnd::Unmounted {
                                list_path: path.to_owned(),
                                row_index: r,
                                text_path: t.path.clone(),
                            });
                        }
                    } else {
                        let (mut texts, mut providers) = (Vec::new(), Vec::new());
                        self.build_unmounted_row(app, path, r, &mut texts, &mut providers);
                        if let Some(t) = texts.iter().rev().find(|t| t.group_path.as_deref() == Some(gp)) {
                            return Some(FoundEnd::Unmounted {
                                list_path: path.to_owned(),
                                row_index: r,
                                text_path: t.path.clone(),
                            });
                        }
                    }
                }
            }
            return None;
        }

        for kid in self.tree.children_rev(node) {
            if let Some(hit) = self.find_last_in_subtree(app, kid, gp) {
                return Some(hit);
            }
        }
        if self.is_selectable(node)
            && self.selection_allowed(node)
            && self.matches_group_mounted(node, Some(gp))
        {
            return Some(FoundEnd::Mounted(node));
        }
        None
    }
}