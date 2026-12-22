//! On-demand unbuilt virtual-row building, copy collection, ⌘A span resolution, and programmatic
//! selection requests on unbuilt rows.
#[path = "selection_collect/pinned.rs"]
#[doc(hidden)] pub mod pinned;
#[path = "selection_collect/request.rs"]
#[doc(hidden)] pub mod request;
#[path = "selection_collect/span.rs"]
#[doc(hidden)] pub mod span;

use self::pinned::{MountedRowIndex, PinnedTextIndex};
use super::{
    EndRef, MAX_VIRTUAL_COPY_BYTES, MAX_VIRTUAL_COPY_ROWS, OffscreenText, OrderStep, PinsEvent,
    Source, TreeOrder, collect_virtual_row_selection_with_state, offscreen_piece,
};
use crate::el::SelectionCopy;
use crate::el::virtual_list::VirtualList;
use crate::runtime::selectable::{CopyJoin, SelectedText, TextSelection, copy_slice_aligned};
use crate::runtime::types::TreeState;
use crate::runtime::{RuntimeCore, ViewDriver};

impl TreeState {
    /// Whether node `p` carries a `selection_copy` or `selection_copy_html` hook.
    #[inline]
    #[doc(hidden)] pub fn has_selection_copy_hook(&self, p: usize) -> bool {
        let h = &self.node(p).handlers;
        h.selection_copy.is_some() || h.selection_copy_html.is_some()
    }

    /// Nearest ancestor covering both `n0` and `n1` with `selection_copy` or `selection_copy_html`.
    #[doc(hidden)] pub fn selection_copy_provider(&self, n0: usize, n1: usize) -> Option<usize> {
        std::iter::successors(Some(n0), |&p| self.parent_of(p))
            .find(|&p| self.has_selection_copy_hook(p) && self.contains_descendant(p, n1))
    }
}

struct CollectCtx<'a> {
    app: &'a dyn ViewDriver,
    base: Option<usize>,
    base_path: Option<&'a str>,
    g: usize,
    g_path: &'a str,
    first_end: EndRef,
    first_byte: usize,
    last_end: EndRef,
    last_byte: usize,
    first_ord: TreeOrder,
    last_ord: TreeOrder,
    texts: Option<Vec<SelectedText>>,
    out: CopyJoin,
    unbuilt_rows: usize,
    prev_mounted: Option<usize>,
    hit_cap: bool,
    built_texts: Vec<OffscreenText>,
    ignored: Vec<(String, SelectionCopy)>,
}

#[allow(clippy::too_many_arguments)]
#[doc(hidden)] pub fn append_offscreen_piece(
    anc: &[OrderStep],
    list_node: usize,
    r: usize,
    t: &OffscreenText,
    first_in_row: &mut bool,
    g_path: &str,
    base_path: Option<&str>,
    first_ord: &TreeOrder,
    first_byte: usize,
    last_ord: &TreeOrder,
    last_byte: usize,
    out: &mut CopyJoin,
    texts: Option<&mut Vec<SelectedText>>,
) -> bool {
    if t.group_path.as_deref() != Some(g_path) {
        return false;
    }
    let ord = TreeOrder::with_row_leaf(anc, list_node, r, t.order_in_row);
    if &ord < first_ord || &ord > last_ord {
        return false;
    }
    let len = t.spec.content_str().len();
    let a = if &ord == first_ord { first_byte.min(len) } else { 0 };
    let b = if &ord == last_ord { last_byte.min(len) } else { len };
    if a >= b {
        if len == 0 {
            out.push_empty(&t.spec, !*first_in_row && t.tab_before);
            *first_in_row = false;
        }
        return false;
    }
    let beside = !*first_in_row && t.tab_before;
    let capped = if let Some(dst) = texts {
        let piece = offscreen_piece(t, a..b, base_path);
        let capped = out.push(&t.spec, a..b, piece.text(), beside, MAX_VIRTUAL_COPY_BYTES);
        dst.push(piece);
        capped
    } else {
        let slice = t.spec.copy_slice(a as u32, b as u32).unwrap_or_default();
        out.push(&t.spec, a..b, &slice, beside, MAX_VIRTUAL_COPY_BYTES)
    };
    *first_in_row = false;
    capped
}

impl RuntimeCore {
    /// Runs `selection_copy` and/or `selection_copy_html` on provider node `p` for `sel`.
    /// Returns `None` when `p` has a `selection_copy` hook that returned `None`, leaving the
    /// caller to fall back to the drawn text and HTML. When only `selection_copy_html` is set,
    /// pairs the drawn `sel.text` with its HTML result (`None` for plain text alone).
    #[doc(hidden)] pub fn run_selection_copy_hooks(&self, p: usize, sel: &TextSelection) -> Option<(String, Option<String>)> {
        let h = &self.tree.node(p).handlers;
        let (copy_fn, html_fn) = (h.selection_copy.clone(), h.selection_copy_html.clone());
        let text = match copy_fn {
            Some(f) => f(sel)?,
            None => sel.text.clone(),
        };
        let html = match html_fn {
            Some(f) => f(sel),
            None => self.copy_html(),
        };
        Some((text, html))
    }

    /// [`RuntimeCore::copy_content`] for a selection reaching unbuilt rows: its provider's text and
    /// its HTML when it has `selection_copy_html`, else the drawn text/HTML as before.
    #[doc(hidden)] pub fn copy_virtual_content(&self, app: &dyn ViewDriver) -> Option<(String, Option<String>)> {
        let h = self.selection_holder_end()?;
        let f = self.focus_holder_end(h)?;
        let node_for = |e: EndRef| match e {
            EndRef::Mounted(i) => Some(i),
            EndRef::Offscreen(vi, ti) => self.selection_live(&self.offscreen_text(vi, ti).list_path),
        };
        let (n0, n1) = (node_for(h)?, node_for(f)?);
        if let Some(p) = self.tree.selection_copy_provider(n0, n1) {
            let sel = self.collect_virtual_selection(app, Some(p))?;
            return Some(
                self.run_selection_copy_hooks(p, &sel)
                    .unwrap_or_else(|| (sel.text, self.copy_html())),
            );
        }
        if !self.selection_skips_eager_collection()
            && !self.prefix_hydration_state_untrusted()
            && let Some(sel) = self.edit.cached_full_selection_snapshot(self.commit.commits)
        {
            return Some((sel.text().to_owned(), self.copy_html()));
        }
        self.collect_virtual_text(app).map(|text| (text, self.copy_html()))
    }

    /// Returns the leaf's `(child_path, leaf_key, text)` for strictly interior unmounted row `r`
    /// when `v`'s retained `RowSource` supplies one and every scope, hydration, freeze, and bounds
    /// guard holds.
    #[doc(hidden)] pub fn plain_unmounted_row_text<'a>(
        &self,
        v: &VirtualList,
        state: crate::states::StatesRef<'a>,
        group_path: &str,
        r: usize,
    ) -> Option<(&'static str, Option<&'static str>, &'a str)> {
        let scope = &v.selection.scope;
        if self.prefix_hydration_state_untrusted()
            || scope.in_secure
            || scope.inert
            || scope.selection_off
            || scope.group_path.as_deref() != Some(group_path)
            || (scope.freeze_while_selected && !self.edit.selectable.frozen_texts.is_empty())
        {
            return None;
        }
        let rows = v.selection.pins.source().and_then(|s| s.rebuild())?;
        let in_bounds = (r < v.keys.len() || (v.has_unhydrated_prefix() && r < v.logical_item_count()))
            && r < rows.count;
        if !in_bounds {
            return None;
        }
        rows.plain_row_text_unrecorded(state, r)
    }

    /// Appends strictly interior unmounted row `r` from `v`'s plain-text reader without building
    /// its `El` subtree, synthesizing a matching `SelectedText` when `texts` is requested. Returns
    /// `None` when a `base` copy hook is active, no plain-text reader applies, or the row key
    /// cannot be resolved (leaving `out` and `texts` untouched); otherwise returns `Some(capped)`.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn try_append_plain_unmounted_row(
        &self,
        v: &VirtualList,
        state: crate::states::StatesRef<'_>,
        list_path: &str,
        group_path: &str,
        r: usize,
        base: Option<usize>,
        max_bytes: usize,
        out: &mut CopyJoin,
        texts: Option<&mut Vec<SelectedText>>,
    ) -> Option<bool> {
        if base.is_some() {
            return None;
        }
        let (child_path, leaf_key, line) = self.plain_unmounted_row_text(v, state, group_path, r)?;
        if line.is_empty() {
            return Some(out.push_plain_row("", max_bytes));
        }
        if let Some(dst) = texts {
            let owned_key;
            let row_key = match v.keys.get(r) {
                Some(k) => k.as_str(),
                None => {
                    owned_key = v.key_at_with_source(r, state)?;
                    owned_key.as_str()
                }
            };
            let base_path = crate::runtime::flatten::node_path(list_path, Some(row_key), 0);
            let path = if child_path.is_empty() {
                base_path
            } else {
                format!("{base_path}/{child_path}")
            };
            let len = line.len();
            let piece = SelectedText {
                path,
                key: leaf_key.map(str::to_owned),
                range: 0..len,
                len,
                whole: true,
                text: line.to_owned(),
                content: line.to_owned(),
            };
            let capped = out.push_plain_row(line, max_bytes);
            dst.push(piece);
            Some(capped)
        } else {
            Some(out.push_plain_row(line, max_bytes))
        }
    }

    /// Builds an unmounted row `r` of `list_path` on demand (view only, no layout/mount/GPU) and
    /// collects its selectable texts, expanding nested `RowSource` rows up to `MAX_VIRTUAL_COPY_ROWS`.
    #[doc(hidden)] pub fn build_unmounted_row(
        &self,
        app: &dyn ViewDriver,
        list_path: &str,
        r: usize,
        texts: &mut Vec<OffscreenText>,
        providers: &mut Vec<(String, SelectionCopy)>,
    ) {
        let _ = self.build_unmounted_row_budgeted(app, list_path, r, MAX_VIRTUAL_COPY_ROWS, texts, providers);
    }

    /// Like [`Self::build_unmounted_row`], bounding nested `RowSource` expansion to
    /// `max_nested_rows` and returning `(nested_rows_built, truncated)`.
    #[doc(hidden)] pub fn build_unmounted_row_budgeted(
        &self,
        app: &dyn ViewDriver,
        list_path: &str,
        r: usize,
        max_nested_rows: usize,
        texts: &mut Vec<OffscreenText>,
        providers: &mut Vec<(String, SelectionCopy)>,
    ) -> (usize, bool) {
        let Some(v) = self.commit.virtuals.get(list_path) else { return (0, false) };
        if self.prefix_hydration_state_untrusted() && matches!(v.selection.pins.source(), Some(Source::Rebuild(_))) {
            return (0, true);
        }
        let state = app.states_ref();
        let Some(key_owned) = v.key_at_with_source(r, state) else { return (0, false) };
        let key = &key_owned;
        let (group_path, inert, off, freeze, in_secure) = (
            v.selection.scope.group_path.as_deref(),
            v.selection.scope.inert,
            v.selection.scope.selection_off,
            v.selection.scope.freeze_while_selected,
            v.selection.scope.in_secure,
        );
        if in_secure {
            return (0, false);
        }
        let before = texts.len();
        match v.selection.pins.source() {
            Some(Source::Rebuild(rows)) => {
                let mut row = rows.build_row_unrecorded(state, r).key(key.as_str());
                if !crate::input::key_diagnostics::clean(&row) {
                    let _ = crate::input::key_diagnostics::repair_at(&mut row, &[list_path, "/", key.as_str()].concat());
                }
                let res = collect_virtual_row_selection_with_state(
                    &row, list_path, key, r, group_path, inert, off, in_secure, state, max_nested_rows, texts, providers,
                );
                crate::runtime::hooks::apply_frozen_offscreen(&row, list_path, key, freeze, in_secure, &self.edit.selectable.frozen_texts, &mut texts[before..]);
                res
            }
            Some(Source::Stored) => {
                if let Some(row) = v.selection.stored.get(&r) {
                    let res = collect_virtual_row_selection_with_state(
                        row, list_path, key, r, group_path, inert, off, in_secure, state, max_nested_rows, texts, providers,
                    );
                    crate::runtime::hooks::apply_frozen_offscreen(row, list_path, key, freeze, in_secure, &self.edit.selectable.frozen_texts, &mut texts[before..]);
                    res
                } else {
                    (0, false)
                }
            }
            // Before the list's first commit there is nothing to build a row from, as dev's
            // default `Source::Stored` with an empty map had.
            None => (0, false),
        }
    }

    /// Pins row `r` of `list_path` and ensures its offscreen texts are kept.
    #[doc(hidden)] pub fn pin_offscreen_row(&mut self, app: &dyn ViewDriver, list_path: &str, r: usize) {
        let Some(v) = self.commit.virtuals.get(list_path) else { return };
        if v.is_mounted(r) || r >= v.keys.len() {
            return;
        }
        let row_key = v.keys[r].as_str().to_owned();
        let already = v.selection.pins.has_text_row(&row_key);
        let (mut texts, mut providers) = (Vec::new(), Vec::new());
        if !already {
            let mut build = || self.build_unmounted_row(app, list_path, r, &mut texts, &mut providers);
            match v.selection.pins.source().and_then(|s| s.rebuild()) {
                Some(rows) => rows.record_row(r, build),
                None => build(),
            }
        }
        let mut pinned = false;
        if let Some(v) = self.commit.virtuals.get_mut(list_path) {
            v.selection.pins.sync(PinsEvent::Pin { key: row_key, texts, providers });
            pinned = true;
        }
        if pinned {
            self.commit.sync_virtuals_gauge();
        }
    }

    /// Collects the full [`TextSelection`] when the selection touches offscreen or unbuilt rows,
    /// walking every live sibling and nested virtual list under the selection group in pre-order
    /// and bounded by [`MAX_VIRTUAL_COPY_ROWS`] and [`MAX_VIRTUAL_COPY_BYTES`].
    #[doc(hidden)] pub fn collect_virtual_selection(&self, app: &dyn ViewDriver, base: Option<usize>) -> Option<TextSelection> {
        self.collect_virtual_inner(app, base, true)
    }

    /// Collects only the joined plain text when the selection touches offscreen or unbuilt rows,
    /// skipping per-piece [`SelectedText`] allocations and using a list's unrecorded plain-text
    /// reader on strictly interior unmounted rows when safe.
    #[doc(hidden)] pub fn collect_virtual_text(&self, app: &dyn ViewDriver) -> Option<String> {
        self.collect_virtual_inner(app, None, false).map(|s| s.text)
    }

    fn collect_virtual_inner(&self, app: &dyn ViewDriver, base: Option<usize>, need_pieces: bool) -> Option<TextSelection> {
        let h = self.selection_holder_end()?;
        let f = self.focus_holder_end(h)?;
        let sel = self.edit.selectable.phase.selection()?;
        let base_path = base.map(|b| self.tree.node(b).path.as_str());

        if h == f {
            let (a, b) = (sel.anchor.min(sel.focus), sel.anchor.max(sel.focus));
            return match h {
                EndRef::Mounted(i) => {
                    if a >= b || b > self.content_of(i).len() { return None; }
                    let (texts, text) = if need_pieces {
                        let piece = self.selected_piece(i, a..b, base);
                        let text = piece.text().to_owned();
                        (vec![piece], text)
                    } else {
                        let text = self.tree.node(i).text().and_then(|t| copy_slice_aligned(t, a, b)).unwrap_or_default();
                        (Vec::new(), text)
                    };
                    Some(TextSelection { texts, text, backward: self.selection_backward(), truncated: false })
                }
                EndRef::Offscreen(vi, ti) => {
                    let t = self.offscreen_text(vi, ti);
                    if a >= b || b > t.spec.content_str().len() { return None; }
                    let (texts, text) = if need_pieces {
                        let piece = offscreen_piece(t, a..b, base_path);
                        let text = piece.text().to_owned();
                        (vec![piece], text)
                    } else {
                        let text = t.spec.copy_slice(a as u32, b as u32).unwrap_or_default();
                        (Vec::new(), text)
                    };
                    Some(TextSelection { texts, text, backward: self.selection_backward(), truncated: false })
                }
            };
        }

        let ((first_end, first_byte), (last_end, last_byte)) = if self.tree_order(h) < self.tree_order(f) {
            ((h, sel.anchor), (f, sel.focus))
        } else {
            ((f, sel.focus), (h, sel.anchor))
        };
        let (first_ord, last_ord) = (self.tree_order(first_end), self.tree_order(last_end));
        let g_path = self.end_group_path(h)?;

        // Both ends in the same offscreen row (e.g. a row with its own `selection_group`).
        if let (EndRef::Offscreen(vi0, ti0), EndRef::Offscreen(vi1, ti1)) = (first_end, last_end)
            && vi0 == vi1
        {
            let (_, v) = self.commit.virtuals.iter().nth(vi0)?;
            let kept = v.selection.pins.texts();
            let row_key = &kept[ti0].row_key;
            if self.offscreen_text(vi1, ti1).row_key == *row_key {
                let (mut texts, mut out, mut hit_cap) = (Vec::new(), CopyJoin::default(), false);
                for (ti, t) in kept.iter().enumerate() {
                    if &t.row_key != row_key || t.group_path.as_deref() != Some(g_path) { continue; }
                    let end_ref = EndRef::Offscreen(vi0, ti);
                    let ord = self.tree_order(end_ref);
                    if ord < first_ord || ord > last_ord { continue; }
                    let len = t.spec.content_str().len();
                    let a = if end_ref == first_end { first_byte.min(len) } else { 0 };
                    let b = if end_ref == last_end { last_byte.min(len) } else { len };
                    if a >= b {
                        if len == 0 {
                            out.push_empty(&t.spec, t.tab_before);
                        }
                        continue;
                    }
                    let capped = if need_pieces {
                        let piece = offscreen_piece(t, a..b, base_path);
                        let capped = out.push(&t.spec, a..b, piece.text(), t.tab_before, MAX_VIRTUAL_COPY_BYTES);
                        texts.push(piece);
                        capped
                    } else {
                        let slice = t.spec.copy_slice(a as u32, b as u32).unwrap_or_default();
                        out.push(&t.spec, a..b, &slice, t.tab_before, MAX_VIRTUAL_COPY_BYTES)
                    };
                    if capped {
                        hit_cap = true;
                        break;
                    }
                }
                let text = out.finish();
                return (!text.is_empty()).then_some(TextSelection { texts, text, backward: self.selection_backward(), truncated: hit_cap });
            }
        }

        // General group selection walking every sibling and nested virtual list under `g` in pre-order.
        let g = self.selection_live(g_path)?;
        let mut ctx = CollectCtx {
            app,
            base,
            base_path,
            g,
            g_path,
            first_end,
            first_byte,
            last_end,
            last_byte,
            first_ord,
            last_ord,
            texts: need_pieces.then(Vec::new),
            out: CopyJoin::default(),
            unbuilt_rows: 0,
            prev_mounted: None,
            hit_cap: false,
            built_texts: Vec::new(),
            ignored: Vec::new(),
        };
        self.walk_mounted_range_collect(g, &mut ctx);

        let text = ctx.out.finish();
        (!text.is_empty()).then_some(TextSelection {
            texts: ctx.texts.unwrap_or_default(),
            text,
            backward: self.selection_backward(),
            truncated: ctx.hit_cap,
        })
    }

    fn append_mounted_collect(&self, j: usize, ctx: &mut CollectCtx<'_>) -> bool {
        let end_ref = EndRef::Mounted(j);
        let ord = self.tree_order(end_ref);
        if ord < ctx.first_ord || ord > ctx.last_ord {
            return false;
        }
        let len = self.content_of(j).len();
        let a = if end_ref == ctx.first_end { ctx.first_byte.min(len) } else { 0 };
        let b = if end_ref == ctx.last_end { ctx.last_byte.min(len) } else { len };
        if a >= b {
            if len == 0 && let Some(spec) = self.tree.node(j).text() {
                let beside = ctx.prev_mounted.is_some_and(|p| self.beside(p, j));
                ctx.out.push_empty(spec, beside);
                ctx.prev_mounted = Some(j);
            }
            return false;
        }
        let Some(spec) = self.tree.node(j).text() else { return false };
        let beside = ctx.prev_mounted.is_some_and(|p| self.beside(p, j));
        let capped = if let Some(dst) = ctx.texts.as_mut() {
            let piece = self.selected_piece(j, a..b, ctx.base);
            let capped = ctx.out.push(spec, a..b, piece.text(), beside, MAX_VIRTUAL_COPY_BYTES);
            dst.push(piece);
            capped
        } else {
            let slice = copy_slice_aligned(spec, a, b).unwrap_or_default();
            ctx.out.push(spec, a..b, &slice, beside, MAX_VIRTUAL_COPY_BYTES)
        };
        ctx.prev_mounted = Some(j);
        capped
    }

    fn walk_mounted_range_collect(&self, root: usize, ctx: &mut CollectCtx<'_>) {
        let mut cur = self.tree.walk_preorder_skip(root);
        while !ctx.hit_cap
            && let Some(j) = cur.next()
        {
            let path = self.tree.node(j).path.as_str();
            if let Some(v) = self.commit.virtuals.get(path)
                && !self.subtree_exiting(j)
                && self.selection_allowed(j)
                && !v.selection.scope.inert
            {
                if v.logical_item_count() > 0
                    && let Some((row_start, row_end)) =
                        self.list_row_span_in_range(j, v, &ctx.first_ord, &ctx.last_ord)
                {
                    self.walk_virtual_list_collect(j, path, v, row_start, row_end, ctx);
                }
                cur.skip_subtree(j);
                continue;
            }
            if self.member(j, ctx.g) && self.append_mounted_collect(j, ctx) {
                ctx.hit_cap = true;
                break;
            }
        }
    }

    fn walk_virtual_list_collect(
        &self,
        list_node: usize,
        list_path: &str,
        v: &VirtualList,
        row_start: usize,
        row_end: usize,
        ctx: &mut CollectCtx<'_>,
    ) {
        let anc = self.list_ancestor_steps(list_node);
        let list_rank = self.tree_order_rank(list_node);
        let span_rows = row_end.checked_sub(row_start).map_or(0, |d| d.saturating_add(1));
        let mut mounted_rows =
            MountedRowIndex::for_span(span_rows, v, row_start, row_end.saturating_add(1));
        let mut pinned_texts = PinnedTextIndex::new(v.selection.pins.texts(), span_rows);
        for r in row_start..=row_end {
            if ctx.hit_cap {
                break;
            }
            if v.is_mounted(r) {
                let Some(row_node) =
                    mounted_rows.find(self, list_node, list_path, v.keys[r].as_str())
                else {
                    continue;
                };
                self.walk_mounted_range_collect(row_node, ctx);
            } else {
                ctx.prev_mounted = None;
                let mut first_in_row = true;
                if let Some(row_texts) = v.keys.get(r).and_then(|rk| pinned_texts.get(rk.as_str())) {
                    for t in row_texts {
                        if append_offscreen_piece(
                            &anc, list_rank, r, t, &mut first_in_row,
                            ctx.g_path, ctx.base_path,
                            &ctx.first_ord, ctx.first_byte, &ctx.last_ord, ctx.last_byte,
                            &mut ctx.out, ctx.texts.as_mut(),
                        ) {
                            ctx.hit_cap = true;
                            break;
                        }
                    }
                } else {
                    if ctx.unbuilt_rows >= MAX_VIRTUAL_COPY_ROWS || ctx.out.text().len() >= MAX_VIRTUAL_COPY_BYTES {
                        ctx.hit_cap = true;
                        break;
                    }
                    ctx.unbuilt_rows += 1;
                    if TreeOrder::row_min(&anc, list_rank, r) > ctx.first_ord
                        && TreeOrder::row_max(&anc, list_rank, r) < ctx.last_ord
                        && let Some(capped) = self.try_append_plain_unmounted_row(
                            v,
                            ctx.app.states_ref(),
                            list_path,
                            ctx.g_path,
                            r,
                            ctx.base,
                            MAX_VIRTUAL_COPY_BYTES,
                            &mut ctx.out,
                            ctx.texts.as_mut(),
                        )
                    {
                        if capped {
                            ctx.hit_cap = true;
                            break;
                        }
                        continue;
                    }
                    ctx.built_texts.clear();
                    ctx.ignored.clear();
                    let remaining = MAX_VIRTUAL_COPY_ROWS.saturating_sub(ctx.unbuilt_rows);
                    let (nested_built, nested_truncated) = self.build_unmounted_row_budgeted(
                        ctx.app, list_path, r, remaining, &mut ctx.built_texts, &mut ctx.ignored,
                    );
                    ctx.unbuilt_rows = ctx.unbuilt_rows.saturating_add(nested_built);
                    for t in &ctx.built_texts {
                        if append_offscreen_piece(
                            &anc, list_rank, r, t, &mut first_in_row,
                            ctx.g_path, ctx.base_path,
                            &ctx.first_ord, ctx.first_byte, &ctx.last_ord, ctx.last_byte,
                            &mut ctx.out, ctx.texts.as_mut(),
                        ) {
                            ctx.hit_cap = true;
                            break;
                        }
                    }
                    if nested_truncated {
                        ctx.hit_cap = true;
                    }
                }
            }
        }
    }
}
