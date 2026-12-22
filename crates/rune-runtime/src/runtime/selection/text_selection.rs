use std::rc::Rc;
pub use rune_el::runtime::text_selection::*;

/// The commit, the selection's ends, whether a press is making it, and whether it is host-owned:
/// what a selection read from them depends on.
type Basis = (u64, Option<String>, usize, usize, Option<String>, bool, bool);

/// How a cached [`Snapshot`]'s `selection` was collected.
#[derive(Clone, Copy, PartialEq, Eq)]
enum SnapshotMode {
    /// Collected via `RuntimeCore::selection` across the full span (including legitimate
    /// row- and byte-capped snapshots).
    Full,
    /// Collected from mounted and pinned rows only (`selection_skips_eager_collection` or
    /// `prefix_hydration_state_untrusted`).
    Partial,
    /// Deferred to an `El::virtual_document_copy` provider (`selection` is `None`).
    Provider,
}

/// Cached snapshot for `Tx::text_selection` and `Tx::virtual_document_selection`.
#[doc(hidden)] pub struct Snapshot {
    from: Basis,
    mode: SnapshotMode,
    selection: Option<Rc<TextSelection>>,
    virtual_selection: Option<Rc<LazyVirtualSelection>>,
}

/// What an `El::on_selection_change` watcher last heard: either an eager `TextSelection` (plus
/// optional virtual endpoints) or a lazy endpoint snapshot compared purely by logical range.
#[derive(Clone)]
#[doc(hidden)] pub enum HeardSelection {
    Full(Rc<TextSelection>, Option<Rc<LazyVirtualSelection>>),
    Lazy(Rc<LazyVirtualSelection>),
}

/// What each `El::on_selection_change` element last heard, by path, and what that was checked
/// against.
#[derive(Default)]
#[doc(hidden)] pub struct Heard {
    from: Option<Basis>,
    #[doc(hidden)] pub by_path: crate::runtime::HashMap<String, HeardSelection>,
}

impl Heard {
    #[doc(hidden)] pub fn rest(&mut self) {
        crate::runtime::rest::shrink_map(&mut self.by_path, 16);
    }
}

impl crate::runtime::selection::caret::TextInputState {
    /// With nothing selected the basis reads ends of 0: nothing that compares it can change its
    /// answer, since any selection made since differs in its path.
    fn same_selection_basis(&self, commits: u64, from: &Basis) -> bool {
        let phase = &self.selectable.phase;
        let sel = phase.selection();
        from.0 == commits
            && from.1.as_deref() == sel.map(|s| s.path.as_str())
            && from.2 == sel.map_or(0, |s| s.anchor)
            && from.3 == sel.map_or(0, |s| s.focus)
            && from.4.as_deref() == sel.and_then(|s| s.far.as_ref()).map(|f| f.path.as_str())
            && from.5 == phase.dragging()
            && from.6 == sel.is_some_and(|s| s.host_owned)
    }

    /// Whether `selection_changes` has a changed basis to scan for `commits`.
    #[inline]
    #[doc(hidden)] pub fn selection_basis_changed(&self, commits: u64) -> bool {
        !self
            .sel_heard
            .from
            .as_ref()
            .is_some_and(|f| self.same_selection_basis(commits, f))
    }

    fn selection_basis(&self, commits: u64) -> Basis {
        let phase = &self.selectable.phase;
        let sel = phase.selection();
        (
            commits,
            sel.map(|s| s.path.clone()),
            sel.map_or(0, |s| s.anchor),
            sel.map_or(0, |s| s.focus),
            sel.and_then(|s| s.far.as_ref()).map(|f| f.path.clone()),
            phase.dragging(),
            sel.is_some_and(|s| s.host_owned),
        )
    }

    fn cached_selection_snapshot(
        &self,
        commits: u64,
        want_full: bool,
    ) -> Option<(Option<Rc<TextSelection>>, Option<Rc<LazyVirtualSelection>>)> {
        let cache = self.sel_snapshot.borrow();
        cache
            .as_ref()
            .filter(|s| {
                self.same_selection_basis(commits, &s.from)
                    && match s.mode {
                        SnapshotMode::Full => want_full,
                        SnapshotMode::Partial => !want_full,
                        SnapshotMode::Provider => true,
                    }
            })
            .map(|s| (s.selection.clone(), s.virtual_selection.clone()))
    }

    /// Returns the cached `TextSelection` only when it matches the current selection basis, is not
    /// host-owned, and was collected as [`SnapshotMode::Full`] (preserving legitimate row- and
    /// byte-capped snapshots while rejecting mounted/pinned-only partial and provider entries).
    pub(crate) fn cached_full_selection_snapshot(&self, commits: u64) -> Option<Rc<TextSelection>> {
        let cache = self.sel_snapshot.borrow();
        cache
            .as_ref()
            .filter(|s| {
                s.mode == SnapshotMode::Full
                    && !s.from.6
                    && self.same_selection_basis(commits, &s.from)
            })
            .and_then(|s| s.selection.clone())
    }

    fn cache_selection_snapshot(
        &self,
        commits: u64,
        mode: SnapshotMode,
        selection: Option<Rc<TextSelection>>,
        virtual_selection: Option<Rc<LazyVirtualSelection>>,
    ) {
        let from = self.selection_basis(commits);
        *self.sel_snapshot.borrow_mut() = Some(Snapshot { from, mode, selection, virtual_selection });
    }
}

impl crate::runtime::RuntimeCore {
    /// Cached selection snapshot for a handler's `Tx` and `El::on_selection_change`.
    ///
    /// - When an `El::virtual_document_copy` provider covers the selection, leaves `selection` as
    ///   `None` and keeps invoking the copy provider lazy (cached in `OnceCell`) until a handler
    ///   calls `Tx::text_selection` / `SelectionChange::selection`, never building intermediate
    ///   rows. For fully mounted selections and selections within a single pinned offscreen row,
    ///   the fallback pieces and joined string are materialized when the snapshot is built so a
    ///   declining provider preserves complete text without retaining live tree borrows.
    /// - When the selection spans unmounted rows of a list with
    ///   `El::virtual_selection_skip_eager(true)`, skips building unmounted rows so
    ///   `Tx::text_selection` returns mounted/pinned pieces only (with `truncated()` set when
    ///   unmounted unpinned rows were skipped).
    #[doc(hidden)] pub fn selection_state_snapshot(
        &self,
        app: &dyn crate::runtime::ViewDriver,
    ) -> (Option<Rc<TextSelection>>, Option<Rc<LazyVirtualSelection>>) {
        if self.edit.selectable.phase.selection().is_none() {
            return (None, None);
        }
        let skip_eager = self.selection_skips_eager_collection();
        let untrusted = self.prefix_hydration_state_untrusted();
        let want_full = !skip_eager && !untrusted;
        if let Some(cached) = self.edit.cached_selection_snapshot(self.commit.commits, want_full) {
            return cached;
        }
        let virtual_selection = self.lazy_virtual_selection().map(Rc::new);
        let (selection, mode) = if virtual_selection.as_ref().is_some_and(|v| v.has_provider()) {
            (None, SnapshotMode::Provider)
        } else if skip_eager || untrusted {
            (self.collect_virtual_selection_mounted_pinned(None).map(Rc::new), SnapshotMode::Partial)
        } else {
            (self.selection(app).map(Rc::new), SnapshotMode::Full)
        };
        if !untrusted {
            self.edit.cache_selection_snapshot(
                self.commit.commits,
                mode,
                selection.clone(),
                virtual_selection.clone(),
            );
        }
        (selection, virtual_selection)
    }

    /// The `El::on_selection_change` calls owed since the last check: each element whose part
    /// of the selection changed, started or cleared.
    #[doc(hidden)] pub fn selection_changes_impl(
        &mut self,
        app: &dyn crate::runtime::ViewDriver,
    ) -> Vec<crate::runtime::Action> {
        if self.edit.sel_heard.from.as_ref().is_some_and(|f| self.edit.same_selection_basis(self.commit.commits, f)) {
            return Vec::new();
        }
        self.hydrate_selection_crossed_prefixes(app);
        // A release is heard by whoever holds the selection, though it didn't change.
        let released = self.edit.sel_heard.from.as_ref().is_some_and(|f| f.5 && !self.edit.selectable.phase.dragging());
        self.edit.sel_heard.from = Some(self.edit.selection_basis(self.commit.commits));
        if self.edit.sel_heard.by_path.is_empty()
            && !self.tree.walk_nodes().any(|(_, n)| n.handlers.get().is_some_and(|h| h.on_selection_change.is_some()))
        {
            return Vec::new();
        }
        let watchers: Vec<usize> = self.tree
            .walk_present()
            .filter(|&i| {
                self.tree.node(i).handlers.get().is_some_and(|h| h.on_selection_change.is_some())
                    && !self.subtree_exiting(i)
                    && self.selection_allowed(i)
            })
            .collect();
        if watchers.is_empty() && self.edit.sel_heard.by_path.is_empty() {
            return Vec::new();
        }
        let mut selected: Vec<usize> = self.selection_ranges().into_iter().filter_map(|r| (r.1 < r.2).then_some(r.0)).collect();
        if self.has_nonempty_selection()
            && let Some(lp) = self.host_selection_list_path()
            && let Some(ln) = self.selection_live(lp)
            && !selected.contains(&ln)
        {
            selected.push(ln);
        }
        if self.has_nonempty_selection()
            && let Some(h) = self.selection_holder_end()
        {
            for e in [Some(h), self.focus_holder_end(h)].into_iter().flatten() {
                if let super::virtual_selection::EndRef::Offscreen(vi, ti) = e
                    && let Some(ln) = self.selection_live(&self.offscreen_text(vi, ti).list_path)
                    && !selected.contains(&ln)
                {
                    selected.push(ln);
                }
            }
        }
        let inside = |w: usize, j: usize| self.tree.contains_descendant(w, j);
        if self.edit.sel_heard.by_path.is_empty() && !watchers.iter().any(|&w| selected.iter().any(|&j| inside(w, j))) {
            return Vec::new();
        }
        let skip_eager_text = self.selection_skips_eager_collection() || self.prefix_hydration_state_untrusted();
        let (sel, vsel) = if !selected.is_empty() { self.selection_state_snapshot(app) } else { (None, None) };
        let (mut out, mut heard) = (Vec::new(), crate::runtime::HashMap::default());
        for w in watchers {
            let path = self.tree.node(w).path.clone();
            let now = if !selected.iter().any(|&j| inside(w, j)) {
                None
            } else if skip_eager_text && let Some(v) = vsel.clone() {
                Some(HeardSelection::Lazy(v))
            } else if let Some(s) = sel.clone() {
                Some(HeardSelection::Full(s, vsel.clone()))
            } else {
                vsel.clone().map(HeardSelection::Lazy)
            };
            let before = self.edit.sel_heard.by_path.remove(path.as_str()).or_else(|| {
                let k = self.edit.sel_heard.by_path.keys().find(|k| super::same_keyed_path(k, &path))?.clone();
                self.edit.sel_heard.by_path.remove(&k)
            });
            let same = match (&before, &now) {
                (Some(HeardSelection::Lazy(a)), Some(HeardSelection::Lazy(b))) => {
                    Rc::ptr_eq(a, b) || a.range == b.range
                }
                (Some(HeardSelection::Full(a, _)), Some(HeardSelection::Full(b, _))) => {
                    Rc::ptr_eq(a, b)
                        || (a.text == b.text
                            && a.backward == b.backward
                            && a.truncated == b.truncated
                            && a.texts.len() == b.texts.len()
                            && a.texts.iter().zip(&b.texts).all(|(x, y)| {
                                x.key == y.key
                                    && x.range == y.range
                                    && x.len == y.len
                                    && x.whole == y.whole
                                    && x.text == y.text
                                    && (x.path == y.path || super::same_keyed_path(&x.path, &y.path))
                            }))
                }
                (None, None) => true,
                _ => false,
            };
            if !same || (released && now.is_some()) {
                let (selection, lazy) = match &now {
                    Some(HeardSelection::Full(s, v)) => (Some(s.clone()), v.clone()),
                    Some(HeardSelection::Lazy(v)) => (None, Some(v.clone())),
                    None => (None, None),
                };
                let change = SelectionChange { selection, lazy, was: before.is_some(), dragging: self.edit.selectable.phase.dragging() };
                out.push(crate::runtime::Action::SelectionChange(path.clone(), change));
            }
            if let Some(now) = now {
                heard.insert(String::from(path), now);
            }
        }
        self.edit.sel_heard.by_path = heard;
        out
    }
}
