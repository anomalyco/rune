//! Synthetic `ElementInfo` emission for inline text links (`RuntimeCore::link_elements`).

#![forbid(unsafe_code)]

use std::collections::HashMap;

use crate::runtime::{ElementInfo, RuntimeCore};

const PATH_LINEAR_MAX: usize = 16;
const FLAG_FOCUSABLE: u8 = 1;
const FLAG_FOCUSED: u8 = 2;

enum PathLookup<'a> {
    Linear {
        flags: [u8; PATH_LINEAR_MAX],
    },
    Pending {
        probed: bool,
        first: Option<(usize, u8)>,
    },
    Indexed {
        /// SipHash map over `base` paths (element paths can contain untrusted user keys).
        by_path: HashMap<&'a str, (usize, u8)>,
    },
}

/// Transient first-match path index over `elements[..base_len]`.
///
/// Serves small slices (`<= PATH_LINEAR_MAX`) and single-probe scans linearly with zero heap
/// allocation, then builds a single borrowed SipHash `HashMap<&str, (usize, u8)>` on the second
/// probe (hit or miss) without cloning `ElementInfo::path`. Preserves `Iterator::position`
/// first-match semantics (including duplicate paths, where a pure monotonic cursor could advance
/// past an earlier match) and tracks focus-flag clears so repeated matches observe earlier clears.
pub(crate) struct ElementPathIndex<'a> {
    base: &'a [ElementInfo],
    lookup: PathLookup<'a>,
}

impl<'a> ElementPathIndex<'a> {
    #[inline]
    pub(crate) fn new(base: &'a [ElementInfo]) -> Self {
        let lookup = if base.len() <= PATH_LINEAR_MAX {
            PathLookup::Linear { flags: [0; PATH_LINEAR_MAX] }
        } else {
            PathLookup::Pending { probed: false, first: None }
        };
        Self { base, lookup }
    }

    pub(crate) fn find_mut(&mut self, path: &str) -> Option<(usize, &mut u8)> {
        if let PathLookup::Pending { probed: true, first } = &self.lookup {
            let mut by_path = HashMap::with_capacity(self.base.len());
            for (idx, el) in self.base.iter().enumerate() {
                by_path.entry(el.path.as_str()).or_insert((idx, 0));
            }
            if let Some((at, mask)) = *first
                && let Some(entry) = by_path.get_mut(self.base[at].path.as_str())
            {
                entry.1 |= mask;
            }
            self.lookup = PathLookup::Indexed { by_path };
        }
        match &mut self.lookup {
            PathLookup::Linear { flags } => {
                let at = self.base.iter().position(|e| e.path.as_str() == path)?;
                Some((at, &mut flags[at]))
            }
            PathLookup::Pending { probed, first } => {
                *probed = true;
                let at = self.base.iter().position(|e| e.path.as_str() == path)?;
                let slot = first.insert((at, 0));
                Some((at, &mut slot.1))
            }
            PathLookup::Indexed { by_path } => {
                let (at, flags) = by_path.get_mut(path)?;
                Some((*at, flags))
            }
        }
    }

    pub(crate) fn into_clears(self) -> rune_core::SmallVec<(usize, u8), PATH_LINEAR_MAX> {
        let mut clears = rune_core::SmallVec::new();
        match self.lookup {
            PathLookup::Linear { flags } => {
                for (at, mask) in flags.into_iter().take(self.base.len()).enumerate() {
                    if mask != 0 {
                        clears.push((at, mask));
                    }
                }
            }
            PathLookup::Pending { first, .. } => {
                if let Some((at, mask)) = first
                    && mask != 0
                {
                    clears.push((at, mask));
                }
            }
            PathLookup::Indexed { by_path } => {
                for (at, mask) in by_path.into_values() {
                    if mask != 0 {
                        clears.push((at, mask));
                    }
                }
            }
        }
        clears
    }

    #[cfg(test)]
    pub(crate) fn is_indexed(&self) -> bool {
        matches!(self.lookup, PathLookup::Indexed { .. })
    }
}

/// Folds `(link_index, [x0, y0, x1, y1])` rects into one bounding box per link in a single pass,
/// preserving left-to-right `f32::min`/`max` order and ignoring indices `>= link_count`.
pub(crate) fn fold_link_boxes_into(
    link_count: usize,
    boxes: &[(usize, [f32; 4])],
    out: &mut Vec<Option<[f32; 4]>>,
) {
    out.clear();
    out.resize(link_count, None);
    for &(k, r) in boxes {
        if let Some(slot) = out.get_mut(k) {
            *slot = Some(match *slot {
                None => r,
                Some(u) => [u[0].min(r[0]), u[1].min(r[1]), u[2].max(r[2]), u[3].max(r[3])],
            });
        }
    }
}

impl RuntimeCore {
    /// Reports each link as its own element after its text, which hands it its focus.
    #[doc(hidden)] pub fn link_elements(&self, elements: &mut Vec<ElementInfo>) {
        if elements.is_empty()
            || !self.tree.nodes.iter().any(|n| n.text().is_some_and(|t| !t.cold.links.is_empty()))
        {
            return;
        }
        let base_len = elements.len();
        let mut appended = Vec::new();
        let mut box_unions = Vec::new();
        let mut target_unions = Vec::new();
        let clears = {
            let base = &elements[..base_len];
            let mut index = ElementPathIndex::new(base);
            for i in 0..self.tree.nodes.len() {
                if self.tree.node_is_secure(i) { continue; }
                let n = self.tree.node(i);
                let Some(spec) = n.text().filter(|t| !t.cold.links.is_empty()) else { continue };
                let Some((at, flags)) = index.find_mut(n.path.as_str()) else { continue };
                let mut text = base[at].clone();
                if *flags & FLAG_FOCUSABLE != 0 { text.focusable = false; }
                if *flags & FLAG_FOCUSED != 0 {
                    text.focused = false;
                    text.focus_visible = false;
                }
                let (hovered, pressed, _) = self.link_states(i);
                let focused = self.edit.link_focus().filter(|_| self.kbd.focus.path() == Some(&n.path));
                let boxes = self.link_boxes(i, self.drawn_box(i));
                let targets = self.link_boxes_in(&self.tree.nodes, i, self.node_target(i), 1.0);
                fold_link_boxes_into(spec.cold.links.len(), &boxes, &mut box_unions);
                fold_link_boxes_into(spec.cold.links.len(), &targets, &mut target_unions);
                let link_holds_focus = focused
                    .is_some_and(|k| box_unions.get(k).is_some_and(Option::is_some));
                if n.input.is_none() { *flags |= FLAG_FOCUSABLE; }
                if n.input.is_none() || link_holds_focus { *flags |= FLAG_FOCUSED; }
                for (k, l) in spec.cold.links.iter().enumerate() {
                    let Some(r) = box_unions[k] else { continue };
                    let t = target_unions[k].unwrap_or(r);
                    let v = text.visible;
                    let (x0, y0) = (r[0].max(v[0]), r[1].max(v[1]));
                    let (x1, y1) = (r[2].min(v[0] + v[2]), r[3].min(v[1] + v[3]));
                    let words = (!spec.redacted).then(|| spec.inner_source_slice_with(n.input.as_deref(), l.start, l.end).map(str::to_owned)).flatten();
                    let accessible_name = crate::runtime::semantic::hooks::inline_link_accessible_name(spec, n.input.as_deref(), l);
                    appended.push(ElementInfo {
                        backdrop_blur: 0.0, stuck: 0.0, stuck_xy: [0.0; 2],
                        material_fallback: false,
                        effective_fill: None,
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
                        path: format!("{}#link-{k}", n.path),
                        key: Some(l.id.clone()),
                        test_id: None,
                        role: l.role,
                        label: l.label.clone().or_else(|| words.clone()),
                        accessible_name,
                        text: words,
                        rect: [r[0], r[1], r[2] - r[0], r[3] - r[1]],
                        target: [t[0], t[1], t[2] - t[0], t[3] - t[1]],
                        visible: [x0, y0, (x1 - x0).max(0.0), (y1 - y0).max(0.0)],
                        focusable: text.focusable,
                        focused: focused == Some(k),
                        focus_visible: self.kbd.focus.keyboard() && focused == Some(k),
                        hover: if hovered == Some(k) { 1.0 } else { 0.0 },
                        press: if pressed == Some(k) { 1.0 } else { 0.0 },
                        parent: Some(i),
                        caret: None,
                        edit_range: None,
                        preedit_range: None,
                        single_line_scroll: 0.0,
                        selected: None,
                        level: None,
                        expanded: None,
                        item_selected: false,
                        busy: false,
                        help: l.help.clone(),
                        ..text.clone()
                    });
                }
            }
            index.into_clears()
        };
        for (at, mask) in clears {
            if mask & FLAG_FOCUSABLE != 0 { elements[at].focusable = false; }
            if mask & FLAG_FOCUSED != 0 {
                elements[at].focused = false;
                elements[at].focus_visible = false;
            }
        }
        elements.extend(appended);
    }
}
