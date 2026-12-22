//! Text-highlight line boxes, inline targets, lookup and element reporting (`El::text_highlight`).
use super::*;

impl RuntimeCore {
    #[inline]
    fn highlight_node_secure(&self, nodes: Option<&[Node]>, i: usize) -> bool {
        nodes.map_or_else(|| self.tree.node_is_secure(i), |ns| types::TreeState::node_is_secure_in(ns, i))
    }

    /// Node `i`'s highlight line boxes in window points (x0, y0, x1, y1) for border box `rect`.
    #[doc(hidden)] pub fn highlight_boxes(&self, i: usize, rect: [f32; 4]) -> Vec<(usize, [f32; 4])> {
        self.highlight_boxes_where_node(self.tree.node(i), self.tree.node_is_secure(i), rect, self.paint.drawn_scale.get(i).copied().unwrap_or(1.0), |_, _| true)
    }

    #[doc(hidden)] pub fn highlight_boxes_in_tree(&self, i: usize, rect: [f32; 4], z: f32) -> Vec<(usize, [f32; 4])> {
        self.highlight_boxes_where_node(self.tree.node(i), self.tree.node_is_secure(i), rect, z, |_, _| true)
    }

    #[doc(hidden)] pub fn highlight_boxes_in(&self, nodes: &[Node], i: usize, rect: [f32; 4], z: f32) -> Vec<(usize, [f32; 4])> {
        self.highlight_boxes_where(self.normalize_slice_nodes(nodes), i, rect, z, |_, _| true)
    }

    /// Window-point rect `[x0, y0, x1, y1]` for a collapsed caret [`TextHighlight`] `h` inside
    /// border box `rect` drawn at scale `z`, matching the painted caret geometry (including
    /// single-line field horizontal scroll, UTF-8 clamping, soft-wrap affinity, and elision).
    #[doc(hidden)] pub fn highlight_caret_box(
        &self,
        n: &Node,
        spec: &TextSpec,
        rect: [f32; 4],
        z: f32,
        h: &crate::text::TextHighlight,
    ) -> Option<[f32; 4]> {
        if !h.is_caret() {
            return None;
        }
        let z = z.max(1e-4);
        let s = self.env.scale.max(1e-4);
        let style = crate::runtime::paint::state::highlight_caret_style(h);
        let w_pt = crate::runtime::paint::state::caret_width_px(Some(style), z, s) / s;
        let half_pt = crate::runtime::paint::state::caret_center_offset_px(Some(style), w_pt);
        let ins = self.node_inset(n);
        if let Some(pt) = spec.positioned() {
            #[cfg(any(test, feature = "test-helpers"))]
            super::links::note_span_box_query();
            let tf = super::positioned::PositionedTransform::from_window_box(ins, pt, rect, z);
            let [cx_s, cy_s, _, ch_s] = pt.caret(h.start as usize)?;
            let local_x = if half_pt > 0.0 { (cx_s * tf.sx - half_pt).max(0.0) } else { cx_s * tf.sx };
            let x0 = tf.ox + local_x;
            let raw_h_px = (ch_s * tf.sy * s).max(1.0);
            let (y0_px, h_px) = crate::runtime::paint::state::caret_vertical_span(
                (tf.oy + cy_s * tf.sy) * s,
                raw_h_px,
                z,
                s,
                Some(style),
            );
            return Some([x0, y0_px / s, x0 + w_pt, (y0_px + h_px) / s]);
        }
        let laid = n.text_layout()?;
        let flow = laid.view();
        let [mut ox, oy] = super::links::origin(ins, spec, flow, rect, s, z);
        if let Some(inp) = n.input.as_deref()
            && inp.single_line
        {
            ox -= self.edit.single_line_scroll(&n.path) * z;
        }
        let content = spec.display_str(n.input.as_deref());
        let content_len = content.len();
        let clamped = content.floor_char_boundary((h.start as usize).min(content_len));
        let drawn_byte = n.elided.map_or(Some(clamped), |e| e.caret_byte(clamped, content_len))?;
        #[cfg(any(test, feature = "test-helpers"))]
        super::links::note_span_box_query();
        let bb = flow.caret(drawn_byte, h.caret_affinity(), style.width * s);
        let line_h_px = if bb.y1 > bb.y0 { bb.y1 - bb.y0 } else { spec.style.line_px() * s };
        let px = s / z;
        let unshifted_x = bb.x0 / px;
        let local_x = if half_pt > 0.0 { (unshifted_x - half_pt).max(0.0) } else { unshifted_x };
        let x0 = ox + local_x;
        let (y0_px, h_px) = crate::runtime::paint::state::caret_vertical_span(
            oy * s + bb.y0 * z,
            line_h_px * z,
            z,
            s,
            Some(style),
        );
        Some([x0, y0_px / s, x0 + w_pt, (y0_px + h_px) / s])
    }

    /// Like [`Self::highlight_boxes_in`], laying out only highlights `wanted` selects.
    fn highlight_boxes_where(
        &self,
        nodes: Option<&[Node]>,
        i: usize,
        rect: [f32; 4],
        z: f32,
        wanted: impl FnMut(usize, &crate::text::TextHighlight) -> bool,
    ) -> Vec<(usize, [f32; 4])> {
        let n = nodes.map_or_else(|| self.tree.node(i), |ns| &ns[i]);
        self.highlight_boxes_where_node(n, self.highlight_node_secure(nodes, i), rect, z, wanted)
    }

    fn highlight_boxes_where_node(
        &self,
        n: &Node,
        secure: bool,
        rect: [f32; 4],
        z: f32,
        mut wanted: impl FnMut(usize, &crate::text::TextHighlight) -> bool,
    ) -> Vec<(usize, [f32; 4])> {
        let Some(spec) = n.text_spec() else { return Vec::new() };
        if spec.cold.highlights.is_empty() || secure { return Vec::new(); }
        let mut ranges = Vec::new();
        let mut carets = Vec::new();
        for (k, h) in spec.cold.highlights.iter().enumerate() {
            if !wanted(k, h) {
                continue;
            }
            if h.is_caret() {
                carets.push((k, h));
            } else {
                ranges.push((k, h.start, h.end));
            }
        }
        let mut out = if ranges.is_empty() {
            Vec::with_capacity(carets.len())
        } else {
            self.span_boxes_indexed(n, rect, z, ranges)
        };
        for (k, h) in carets {
            if let Some(r) = self.highlight_caret_box(n, spec, rect, z, h) {
                out.push((k, r));
            }
        }
        out
    }

    /// Unscrolled inline font-metric target rect `[x0, y0, x1, y1]` (in window points) and first
    /// node index for the highlight keyed `key` (or scoped `path/key`), matching Blink's
    /// `Range::getBoundingClientRect()`.
    #[doc(hidden)] pub fn highlight_inline_target_in_tree(&self, scope: Option<&str>, key: &str) -> Option<(usize, [f32; 4])> {
        self.highlight_inline_target_opt(None, scope, key)
    }

    #[doc(hidden)] pub fn highlight_inline_target_in(&self, nodes: &[Node], scope: Option<&str>, key: &str) -> Option<(usize, [f32; 4])> {
        self.highlight_inline_target_opt(self.normalize_slice_nodes(nodes), scope, key)
    }

    fn highlight_inline_target_opt(&self, nodes: Option<&[Node]>, scope: Option<&str>, key: &str) -> Option<(usize, [f32; 4])> {
        let index = nodes.map_or_else(|| self.key_index_tree(), |ns| self.key_index_for(ns));
        let mut first_node = None;
        let mut union: Option<[f32; 4]> = None;
        let mut visit = |i: usize| {
            let n = nodes.map_or_else(|| self.tree.node(i), |ns| &ns[i]);
            let Some(spec) = n.text().filter(|t| !t.cold.highlights.is_empty() && !self.highlight_node_secure(nodes, i)) else { return };
            if !super::in_scope(&n.path, scope) {
                return;
            }
            let mut ranges = Vec::new();
            let mut carets = Vec::new();
            for h in &spec.cold.highlights {
                if !h.key.as_deref().is_some_and(|hkey| crate::flight::selects_under(key, &n.path, hkey)) {
                    continue;
                }
                if h.is_caret() {
                    carets.push(h);
                } else {
                    ranges.push((h.start, h.end));
                }
            }
            let target = || nodes.map_or_else(|| self.node_target(i), |ns| self.geom().target(ns, i));
            for (_, r) in self.span_inline_boxes(n, target(), 1.0, ranges) {
                first_node.get_or_insert(i);
                union = Some(union.map_or(r, |u| [u[0].min(r[0]), u[1].min(r[1]), u[2].max(r[2]), u[3].max(r[3])]));
            }
            for h in carets {
                if let Some(r) = self.highlight_caret_box(n, spec, target(), 1.0, h) {
                    first_node.get_or_insert(i);
                    union = Some(union.map_or(r, |u| [u[0].min(r[0]), u[1].min(r[1]), u[2].max(r[2]), u[3].max(r[3])]));
                }
            }
        };
        match index {
            Some(index) => index.marked(key).into_iter().for_each(&mut visit),
            None => match nodes {
                None => self.tree.walk_nodes().for_each(|(i, _)| visit(i)),
                Some(ns) => (0..ns.len()).for_each(&mut visit),
            },
        }
        Some((first_node?, union?))
    }

    /// [`Self::highlight_target_in`] on the committed `TreeState`.
    #[doc(hidden)] pub fn highlight_target_in_tree(&self, scope: Option<&str>, key: &str) -> Option<(usize, [f32; 4])> {
        self.highlight_target_with_tree(self.key_index_tree(), scope, key)
    }

    /// Unscrolled target rect `[x0, y0, x1, y1]` (in window points) and first node index for
    /// the highlight keyed `key` (or scoped `path/key`).
    #[doc(hidden)] pub fn highlight_target_in(&self, nodes: &[Node], scope: Option<&str>, key: &str) -> Option<(usize, [f32; 4])> {
        self.highlight_target_with_opt(self.normalize_slice_nodes(nodes), self.key_index_for(nodes), scope, key)
    }

    /// [`Self::highlight_target_with`] on the committed `TreeState`.
    #[doc(hidden)] pub fn highlight_target_with_tree(&self, index: Option<&super::key_index::KeyIndex>, scope: Option<&str>, key: &str) -> Option<(usize, [f32; 4])> {
        self.highlight_target_with_opt(None, index, scope, key)
    }

    /// [`Self::highlight_target_in`], looking only at the nodes `index` lists for `key`.
    #[doc(hidden)] pub fn highlight_target_with(&self, nodes: &[Node], index: Option<&super::key_index::KeyIndex>, scope: Option<&str>, key: &str) -> Option<(usize, [f32; 4])> {
        self.highlight_target_with_opt(self.normalize_slice_nodes(nodes), index, scope, key)
    }

    fn highlight_target_with_opt(&self, nodes: Option<&[Node]>, index: Option<&super::key_index::KeyIndex>, scope: Option<&str>, key: &str) -> Option<(usize, [f32; 4])> {
        let mut first_node = None;
        let mut union: Option<[f32; 4]> = None;
        let mut visit = |i: usize| {
            let n = nodes.map_or_else(|| self.tree.node(i), |ns| &ns[i]);
            if !n.text().is_some_and(|t| !t.cold.highlights.is_empty() && !self.highlight_node_secure(nodes, i)) { return; }
            if !super::in_scope(&n.path, scope) {
                return;
            }
            let target = nodes.map_or_else(|| self.node_target(i), |ns| self.geom().target(ns, i));
            for (_, r) in self.highlight_boxes_where(nodes, i, target, 1.0, |_, h| {
                h.key.as_deref().is_some_and(|hkey| crate::flight::selects_under(key, &n.path, hkey))
            }) {
                first_node.get_or_insert(i);
                union = Some(union.map_or(r, |u| [u[0].min(r[0]), u[1].min(r[1]), u[2].max(r[2]), u[3].max(r[3])]));
            }
        };
        match index {
            Some(index) => index.marked(key).into_iter().for_each(&mut visit),
            None => match nodes {
                None => self.tree.walk_nodes().for_each(|(i, _)| visit(i)),
                Some(ns) => (0..ns.len()).for_each(&mut visit),
            },
        }
        Some((first_node?, union?))
    }

    /// Unscrolled target rect `[x0, y0, x1, y1]` (in window points) and first live node index for
    /// the highlight keyed `key` anywhere inside `root`'s subtree (`root` itself or any live,
    /// non-exiting, mounted descendant).
    #[doc(hidden)] pub fn highlight_target_in_subtree(&self, root: usize, key: &str) -> Option<(usize, [f32; 4])> {
        let root_path = self.tree.get_node(root)?.path.as_str();
        let in_subtree = |path: &str| {
            path == root_path || (path.starts_with(root_path) && path.as_bytes().get(root_path.len()) == Some(&b'/'))
        };
        let mut first_node = None;
        let mut union: Option<[f32; 4]> = None;
        let mut visit = |i: usize| {
            let n = self.tree.node(i);
            if !n.text().is_some_and(|t| !t.cold.highlights.is_empty()) || self.tree.node_is_secure(i) { return; }
            if !in_subtree(&n.path) || self.subtree_exiting(i) || self.subtree_unmounted(i) { return; }
            for (_, r) in self.highlight_boxes_where_node(n, false, self.node_target(i), 1.0, |_, h| {
                h.key.as_deref().is_some_and(|hkey| crate::flight::selects_under(key, &n.path, hkey))
            }) {
                first_node.get_or_insert(i);
                union = Some(union.map_or(r, |u| [u[0].min(r[0]), u[1].min(r[1]), u[2].max(r[2]), u[3].max(r[3])]));
            }
        };
        match self.key_index_tree() {
            Some(index) => index.marked(key).into_iter().for_each(&mut visit),
            None => {
                for i in self.tree.walk_preorder(root) {
                    visit(i);
                }
            }
        }
        Some((first_node?, union?))
    }

    /// Resolves a live reveal target `(scope, key, highlight)` to
    /// `(node_index, [x0, y0, x1, y1], is_whole_node)` in unscrolled window target points.
    ///
    /// When `highlight` is `Some(hkey)`, locates live element `key` within `scope` and returns
    /// the union rect of matching `TextHighlight` line boxes anywhere in its subtree (falling back
    /// to `key`'s own box when no highlight matches). When `highlight` is `None`, matches a live
    /// element `key`, then `highlight_target_in`, then a `"row/mark"` split locating highlight
    /// `mark` anywhere inside live element `row` (across keyed intermediate wrappers).
    #[doc(hidden)] pub fn resolve_reveal_target(
        &self,
        scope: Option<&str>,
        key: &str,
        highlight: Option<&str>,
    ) -> Option<(usize, [f32; 4], bool)> {
        let find_row = |row_key: &str| {
            self.live_named(scope, row_key).or_else(|| {
                let s = scope?;
                (row_key == s).then(|| self.live_named(None, row_key)).flatten()
            })
        };
        if let Some(hkey) = highlight {
            let row = find_row(key)?;
            if !hkey.is_empty()
                && let Some((i, rect)) = self.highlight_target_in_subtree(row, hkey)
            {
                return Some((i, rect, false));
            }
            return Some((row, self.node_target(row), true));
        }
        if let Some(i) = self.live_named(scope, key) {
            return Some((i, self.node_target(i), true));
        }
        if let Some((i, rect)) = self.highlight_target_in_tree(scope, key)
            && !self.subtree_exiting(i)
            && !self.subtree_unmounted(i)
        {
            return Some((i, rect, false));
        }
        if key.contains('/') {
            for (at, _) in key.rmatch_indices('/') {
                let (row_key, mark_key) = (&key[..at], &key[at + 1..]);
                if row_key.is_empty() || mark_key.is_empty() { continue; }
                if let Some(row) = find_row(row_key)
                    && let Some((i, rect)) = self.highlight_target_in_subtree(row, mark_key)
                {
                    return Some((i, rect, false));
                }
            }
        }
        None
    }

    /// Owning text node and first drawn line box `[x0, y0, x1, y1]` (in points) of the highlight
    /// keyed `key`.
    #[doc(hidden)] pub fn find_highlight_box(&self, key: &str) -> Option<(usize, [f32; 4])> {
        self.tree
            .walk_present()
            .filter(|&i| {
                !self.subtree_exiting(i)
                    && !self.subtree_unmounted(i)
                    && !self.tree.node_is_secure(i)
            })
            .find_map(|i| {
                let n = self.tree.node(i);
                let highlights = &n.text()?.cold.highlights;
                let mut layout = None;
                for (k, h) in highlights.iter().enumerate() {
                    if !h.key.as_deref().is_some_and(|hk| crate::flight::selects_under(key, &n.path, hk)) {
                        continue;
                    }
                    let (rect, z) = *layout.get_or_insert_with(|| {
                        (self.drawn_box(i), self.paint.drawn_scale.get(i).copied().unwrap_or(1.0))
                    });
                    if let Some((_, r)) = self
                        .highlight_boxes_where_node(n, false, rect, z, |j, _| j == k)
                        .into_iter()
                        .next()
                    {
                        return Some((i, r));
                    }
                }
                None
            })
    }

    /// Centre of the first drawn line box of the highlight keyed `key`, in points.
    #[doc(hidden)] pub fn find_highlight(&self, key: &str) -> Option<(f32, f32)> {
        self.find_highlight_box(key).map(|(_, r)| ((r[0] + r[2]) * 0.5, (r[1] + r[3]) * 0.5))
    }

    /// Reports each text highlight as its own `"mark"` element after its text.
    #[doc(hidden)] pub fn highlight_elements(&self, elements: &mut Vec<ElementInfo>) {
        if !self.tree.walk_nodes().any(|(_, n)| n.text().is_some_and(|t| !t.cold.highlights.is_empty())) { return; }
        let mut text_elements = rune_core::fx::FxHashMap::with_capacity_and_hasher(elements.len(), Default::default());
        for (at, e) in elements.iter().enumerate() {
            text_elements.entry(e.path.clone()).or_insert(at);
        }
        for (i, n) in self.tree.walk_nodes() {
            if self.tree.node_is_secure(i) { continue; }
            let Some(spec) = n.text().filter(|t| !t.cold.highlights.is_empty()) else { continue };
            let Some(&at) = text_elements.get(n.path.as_str()) else { continue };
            let text = elements[at].clone();
            let boxes = self.highlight_boxes(i, self.drawn_box(i));
            let targets = self.highlight_boxes_where_node(n, false, self.node_target(i), 1.0, |_, _| true);
            let unions = |bs: &[(usize, [f32; 4])]| {
                let mut out = vec![None; spec.cold.highlights.len()];
                for &(k, r) in bs {
                    out[k] = Some(out[k].map_or(r, |u: [f32; 4]| [u[0].min(r[0]), u[1].min(r[1]), u[2].max(r[2]), u[3].max(r[3])]));
                }
                out
            };
            let (boxes, targets) = (unions(&boxes), unions(&targets));
            for (k, h) in spec.cold.highlights.iter().enumerate() {
                let Some(r) = boxes[k] else { continue };
                let t = targets[k].unwrap_or(r);
                let v = text.visible;
                let (x0, y0) = (r[0].max(v[0]), r[1].max(v[1]));
                let (x1, y1) = (r[2].min(v[0] + v[2]), r[3].min(v[1] + v[3]));
                let words = if h.is_caret() {
                    None
                } else {
                    spec.inner_source_slice_with(n.input.as_deref(), h.start, h.end).map(str::to_owned)
                };
                elements.push(ElementInfo {
                    backdrop_blur: 0.0, stuck: 0.0, stuck_xy: [0.0; 2],
                    material_fallback: false,
                    border_color: None,
                    description: None,
                    inset: [0.0; 4], margin: [0.0; 4], layout: None, memo: None,
                    text_size: None,
                    wrap: false,
                    truncate: false,
                    text_cut: false,
                    clips: false,
                    scroll_axes: [false, false],
                    raised: false,
                    path: format!("{}#mark-{k}", n.path),
                    key: h.key.as_deref().map(str::to_owned),
                    test_id: None,
                    role: "mark",
                    label: words.clone(),
                    accessible_name: words.as_deref().filter(|s| !s.trim().is_empty()).map(str::to_owned),
                    text: words,
                    rect: [r[0], r[1], r[2] - r[0], r[3] - r[1]],
                    target: [t[0], t[1], t[2] - t[0], t[3] - t[1]],
                    visible: [x0, y0, (x1 - x0).max(0.0), (y1 - y0).max(0.0)],
                    fill: h.bg,
                    effective_fill: (h.bg.a > 0.0005).then_some(h.bg),
                    disabled: false,
                    text_color: h.fg.or(text.text_color),
                    radius: if h.is_caret() { h.radius } else { 4.0 },
                    focusable: false,
                    focused: false,
                    focus_visible: false,
                    hover: 0.0,
                    press: 0.0,
                    parent: Some(at),
                    caret: None,
                    preedit_range: None,
                    single_line_scroll: 0.0,
                    selected: None,
                    level: None,
                    expanded: None,
                    item_selected: false,
                    busy: false,
                    ..text.clone()
                });
            }
        }
    }
}

const INLINE_BOX_INDEX_THRESHOLD: usize = 8;

/// Whether a non-whole piece's inclusive inline-box anchor span `start..=end` is disjoint from
/// half-open range `a..b`. Whole pieces (including `ColumnSlice` pieces whose `byte_range` omits
/// inline-box-only trailing anchors) are never skipped.
#[inline]
pub(super) fn inline_box_piece_disjoint(is_whole: bool, start: usize, end: usize, a: usize, b: usize) -> bool {
    !is_whole && (end < a || start >= b)
}

/// `O(B)` first-match lookup over a layout's inline-box slice, matching `inline_boxes().find(...)`
/// including duplicate IDs. Advances a strictly increasing cursor over `mask`-tagged entries (zero
/// allocations on ascending IDs) and materializes an `FxHashMap` lazily once
/// `metas.len() > INLINE_BOX_INDEX_THRESHOLD` and a lookup misses monotonicity.
#[derive(Default)]
pub(super) struct InlineBoxLookup {
    cursor: usize, prev_id: Option<u64>, map_valid: bool,
    pub(super) map: Option<rune_core::fx::FxHashMap<u64, usize>>,
}

impl InlineBoxLookup {
    #[inline]
    pub(super) fn reset(&mut self) {
        (self.cursor, self.prev_id, self.map_valid) = (0, None, false);
        if let Some(map) = self.map.as_mut() { map.clear(); }
    }

    #[inline]
    pub(super) fn find<T>(&mut self, metas: &[T], target: u64, mask: u64, id_of: impl Fn(&T) -> u64) -> Option<usize> {
        if metas.is_empty() || (mask != 0 && (target & mask) == 0) { return None; }
        if metas.len() <= INLINE_BOX_INDEX_THRESHOLD { return metas.iter().position(|m| id_of(m) == target); }
        if self.map_valid { return self.map.as_ref().and_then(|m| m.get(&target).copied()); }
        if self.prev_id.is_none_or(|prev| target > prev) {
            let mut pos = self.cursor;
            while pos < metas.len() {
                let id = id_of(&metas[pos]);
                if mask != 0 && (id & mask) == 0 { pos += 1; continue; }
                if self.prev_id.is_some_and(|prev| id <= prev) { break; }
                self.prev_id = Some(id);
                pos += 1;
                self.cursor = pos;
                if id == target { return Some(pos - 1); }
                if id > target { break; }
            }
            if pos == metas.len() { self.cursor = pos; return None; }
        }
        self.build_and_get(metas, target, mask, id_of)
    }

    #[cold]
    #[inline(never)]
    fn build_and_get<T>(&mut self, metas: &[T], target: u64, mask: u64, id_of: impl Fn(&T) -> u64) -> Option<usize> {
        let map = self.map.get_or_insert_default();
        map.clear();
        for (idx, m) in metas.iter().enumerate() {
            let id = id_of(m);
            if mask == 0 || (id & mask) != 0 { map.entry(id).or_insert(idx); }
        }
        self.map_valid = true;
        map.get(&target).copied()
    }
}

/// Emits window-point rects for any positive-width `El::inline` boxes anchored on a zero-advance
/// `U+2060` display-projection placeholder inside drawn byte range `a..b`, so highlight queries
/// (`read_highlights_after_layout`, `find_highlight_box`, `Cx::layout`, `"mark"` elements) stay
/// addressable when a match falls inside an inline replacement such as a shortcut keycap group.
#[allow(clippy::too_many_arguments)]
#[doc(hidden)] pub fn push_replaced_inline_boxes(
    n: &Node, spec: &TextSpec, flow: TextFlow<'_>,
    a: usize, b: usize, ox: f32, oy: f32, px: f32, k: usize,
    out: &mut Vec<(usize, [f32; 4])>,
) {
    if spec.cold.inline_boxes.is_empty() || spec.cold.source.is_none() || a >= b { return; }
    let content = spec.display_str(n.input.as_deref());
    let mut lookup = InlineBoxLookup::default();
    let mut last_layout: Option<&crate::text::BrokenParagraph> = None;
    for piece in flow.pieces() {
        if inline_box_piece_disjoint(piece.is_whole(), piece.start, piece.end, a, b) { continue; }
        let metas: &[crate::text::engine::ShapedInlineBox] = &piece.layout.shaped().inline_boxes;
        if metas.is_empty() { continue; }
        if last_layout.is_none_or(|prev| !std::ptr::eq(prev, piece.layout)) {
            lookup.reset();
            last_layout = Some(piece.layout);
        }
        for li in piece.line_range() {
            let Some(line) = piece.layout.get(li) else { continue };
            for item in line.items() {
                let crate::text::PositionedItem::InlineBox(ib) = item else { continue };
                if ib.id & crate::text::INLINE_BOX == 0 || ib.width <= 0.0 { continue; }
                let Some(mi) = lookup.find(metas, ib.id, crate::text::INLINE_BOX, |m| m.inline_box.id) else { continue };
                let at = piece.content(metas[mi].inline_box.index);
                if at < a || at >= b { continue; }
                let orig_at = n.elided.map_or(at, |e| e.content(at));
                if content.get(orig_at..).is_some_and(|s| s.starts_with('\u{2060}')) {
                    out.push((k, [
                        ox + (piece.x + ib.x) / px, oy + (piece.y + ib.y) / px,
                        ox + (piece.x + ib.x + ib.width) / px, oy + (piece.y + ib.y + ib.height) / px,
                    ]));
                }
            }
        }
    }
}
