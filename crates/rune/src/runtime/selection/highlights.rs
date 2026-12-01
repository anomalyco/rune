//! Text-highlight line boxes, inline targets, lookup and element reporting (`El::text_highlight`).
use super::*;

impl RuntimeCore {
    /// Node `i`'s highlight line boxes in window points (x0, y0, x1, y1) for border box `rect`.
    pub(in crate::runtime) fn highlight_boxes(&self, i: usize, rect: [f32; 4]) -> Vec<(usize, [f32; 4])> {
        self.highlight_boxes_in(&self.tree.nodes, i, rect, self.paint.drawn_scale.get(i).copied().unwrap_or(1.0))
    }

    pub(in crate::runtime) fn highlight_boxes_in(&self, nodes: &[Node], i: usize, rect: [f32; 4], z: f32) -> Vec<(usize, [f32; 4])> {
        self.highlight_boxes_where(nodes, i, rect, z, |_, _| true)
    }

    /// Like [`Self::highlight_boxes_in`], laying out only highlights `wanted` selects.
    fn highlight_boxes_where(
        &self,
        nodes: &[Node],
        i: usize,
        rect: [f32; 4],
        z: f32,
        mut wanted: impl FnMut(usize, &crate::text::TextHighlight) -> bool,
    ) -> Vec<(usize, [f32; 4])> {
        let n = &nodes[i];
        let Some(spec) = n.text.as_deref() else { return Vec::new() };
        if spec.cold.highlights.is_empty() || n.is_secure() { return Vec::new(); }
        self.span_boxes_indexed(
            n,
            rect,
            z,
            spec.cold.highlights.iter().enumerate().filter_map(|(k, h)| wanted(k, h).then_some((k, h.start, h.end))),
        )
    }

    /// Unscrolled inline font-metric target rect `[x0, y0, x1, y1]` (in window points) and first
    /// node index for the highlight keyed `key` (or scoped `path/key`), matching Blink's
    /// `Range::getBoundingClientRect()`.
    pub(in crate::runtime) fn highlight_inline_target_in(&self, nodes: &[Node], scope: Option<&str>, key: &str) -> Option<(usize, [f32; 4])> {
        let index = self.key_index_for(nodes);
        let mut first_node = None;
        let mut union: Option<[f32; 4]> = None;
        let mut visit = |i: usize| {
            let n = &nodes[i];
            let Some(spec) = n.text.as_ref().filter(|t| !t.cold.highlights.is_empty() && !n.is_secure()) else { return };
            if !super::in_scope(&n.path, scope) {
                return;
            }
            for (_, r) in self.span_inline_boxes(
                n,
                n.target,
                1.0,
                spec.cold.highlights.iter()
                    .filter(|h| h.key.as_deref().is_some_and(|hkey| crate::flight::selects_under(key, &n.path, hkey)))
                    .map(|h| (h.start, h.end)),
            ) {
                first_node.get_or_insert(i);
                union = Some(union.map_or(r, |u| [u[0].min(r[0]), u[1].min(r[1]), u[2].max(r[2]), u[3].max(r[3])]));
            }
        };
        match index {
            Some(index) => index.marked(key).into_iter().for_each(&mut visit),
            None => (0..nodes.len()).for_each(&mut visit),
        }
        Some((first_node?, union?))
    }

    /// Unscrolled target rect `[x0, y0, x1, y1]` (in window points) and first node index for
    /// the highlight keyed `key` (or scoped `path/key`).
    pub(in crate::runtime) fn highlight_target_in(&self, nodes: &[Node], scope: Option<&str>, key: &str) -> Option<(usize, [f32; 4])> {
        self.highlight_target_with(nodes, self.key_index_for(nodes), scope, key)
    }

    /// [`Self::highlight_target_in`], looking only at the nodes `index` lists for `key`.
    pub(in crate::runtime) fn highlight_target_with(&self, nodes: &[Node], index: Option<&super::key_index::KeyIndex>, scope: Option<&str>, key: &str) -> Option<(usize, [f32; 4])> {
        let mut first_node = None;
        let mut union: Option<[f32; 4]> = None;
        let mut visit = |i: usize| {
            let n = &nodes[i];
            if !n.text.as_ref().is_some_and(|t| !t.cold.highlights.is_empty() && !n.is_secure()) { return; }
            if !super::in_scope(&n.path, scope) {
                return;
            }
            for (_, r) in self.highlight_boxes_where(nodes, i, n.target, 1.0, |_, h| {
                h.key.as_deref().is_some_and(|hkey| crate::flight::selects_under(key, &n.path, hkey))
            }) {
                first_node.get_or_insert(i);
                union = Some(union.map_or(r, |u| [u[0].min(r[0]), u[1].min(r[1]), u[2].max(r[2]), u[3].max(r[3])]));
            }
        };
        match index {
            Some(index) => index.marked(key).into_iter().for_each(&mut visit),
            None => (0..nodes.len()).for_each(&mut visit),
        }
        Some((first_node?, union?))
    }

    /// Centre of the first drawn line box of the highlight keyed `key`, in points.
    pub(in crate::runtime) fn find_highlight(&self, key: &str) -> Option<(f32, f32)> {
        (0..self.tree.nodes.len()).filter(|&i| !self.subtree_exiting(i)).find_map(|i| {
            let n = &self.tree.nodes[i];
            let k = n.text.as_ref()?.cold.highlights.iter().position(|h| {
                h.key.as_deref().is_some_and(|hk| crate::flight::selects_under(key, &n.path, hk))
            })?;
            let z = self.paint.drawn_scale.get(i).copied().unwrap_or(1.0);
            let (_, r) = self.highlight_boxes_where(&self.tree.nodes, i, self.drawn_box(i), z, |j, _| j == k).into_iter().next()?;
            Some(((r[0] + r[2]) * 0.5, (r[1] + r[3]) * 0.5))
        })
    }

    /// Reports each text highlight as its own `"mark"` element after its text.
    pub(in crate::runtime) fn highlight_elements(&self, elements: &mut Vec<ElementInfo>) {
        if !self.tree.nodes.iter().any(|n| n.text.as_ref().is_some_and(|t| !t.cold.highlights.is_empty())) { return; }
        let text_elements: std::collections::HashMap<_, _> = elements.iter().enumerate().map(|(i, e)| (e.path.clone(), i)).collect();
        for i in 0..self.tree.nodes.len() {
            let n = &self.tree.nodes[i];
            let Some(spec) = n.text.as_ref().filter(|t| !t.cold.highlights.is_empty()) else { continue };
            let Some(&at) = text_elements.get(&n.path) else { continue };
            let text = elements[at].clone();
            let boxes = self.highlight_boxes(i, self.drawn_box(i));
            let targets = self.highlight_boxes_in(&self.tree.nodes, i, n.target, 1.0);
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
                let words = spec.source_slice(h.start, h.end).map(str::to_owned);
                elements.push(ElementInfo {
                    backdrop_blur: 0.0, stuck: 0.0,
                    material_fallback: false,
                    border_color: None,
                    description: None,
                    inset: [0.0; 4],
                    text_size: None,
                    wrap: false,
                    truncate: false,
                    text_cut: false,
                    clips: false,
                    scroll_axes: [false, false],
                    raised: false,
                    path: format!("{}#mark-{k}", n.path),
                    key: h.key.clone(),
                    test_id: None,
                    role: "mark",
                    label: words.clone(),
                    text: words,
                    rect: [r[0], r[1], r[2] - r[0], r[3] - r[1]],
                    target: [t[0], t[1], t[2] - t[0], t[3] - t[1]],
                    visible: [x0, y0, (x1 - x0).max(0.0), (y1 - y0).max(0.0)],
                    fill: h.bg,
                    text_color: h.fg.or(text.text_color),
                    radius: 4.0,
                    focusable: false,
                    focused: false,
                    focus_visible: false,
                    hover: 0.0,
                    press: 0.0,
                    parent: Some(i),
                    caret: None,
                    selected: None,
                    level: None,
                    expanded: None,
                    item_selected: false,
                    ..text.clone()
                });
            }
        }
    }
}
