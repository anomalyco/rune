//! Truncation-gated tooltip resolution, including descendant-targeted `help_cut` used by
//! composite controls such as `TabStrip`.

use super::*;

impl RuntimeCore {
    /// Whether node `i`'s `help_cut` condition holds: its own `text_cut` when `help_cut_target`
    /// is unset, or the most visible live text node inside the descendant at exact relative key
    /// path `target` (covering single-label controls and `group_opacity` hover swaps).
    #[doc(hidden)] pub fn help_target_truncated(&self, i: usize, target: Option<&str>) -> bool {
        let s = self.env.scale;
        let Some(target) = target else {
            return self.tree.nodes[i].text_cut(&self.tree.tables, s);
        };
        if target.is_empty() {
            return false;
        }
        let nodes = &self.tree.nodes;
        let slot_path = nodes[i].path.as_str();
        let in_subtree = |root: usize, j: usize| {
            std::iter::successors(nodes[j].parent(), |&p| nodes[p].parent()).any(|p| p == root)
        };
        let Some(root) = (i + 1..nodes.len())
            .take_while(|&j| in_subtree(i, j))
            .find(|&j| {
                let rel = if slot_path.is_empty() {
                    Some(nodes[j].path.as_str())
                } else {
                    nodes[j].path.strip_prefix(slot_path).and_then(|rest| rest.strip_prefix('/'))
                };
                rel == Some(target) && !self.subtree_exiting(j) && !self.subtree_unmounted(j)
            })
        else {
            return false;
        };
        // Pick the most visible live text node in `root`'s subtree (including `root` itself),
        // breaking opacity ties in favour of the later node in paint order (e.g. `hovered/label`).
        let mut best: Option<(usize, f32)> = None;
        for j in root..nodes.len() {
            if j != root && !in_subtree(root, j) {
                break;
            }
            if nodes[j].text().is_none() || self.subtree_exiting(j) || self.subtree_unmounted(j) {
                continue;
            }
            let opacity = self.paint.inh_scratch.get(j).map_or(1.0, |h| h.opacity);
            if opacity <= 0.001 {
                continue;
            }
            if best.is_none_or(|(_, bo)| opacity >= bo) {
                best = Some((j, opacity));
            }
        }
        best.is_some_and(|(j, _)| nodes[j].text_cut(&self.tree.tables, s))
    }

    /// Resolved node-level tooltip text for `i` after applying `help_cut`, `help_cut_target`, and
    /// any unconditional trailing rows starting at `help_cut_rest`.
    #[doc(hidden)] pub fn node_help_text(&self, i: usize) -> Option<&str> {
        let cold = self.tree.nodes.get(i)?.cold.get()?;
        let help = cold.help.as_deref()?;
        if !cold.help_cut || self.help_target_truncated(i, cold.help_cut_target.as_deref()) {
            return Some(help);
        }
        (cold.help_cut_rest > 0)
            .then(|| help.get(cold.help_cut_rest..))
            .flatten()
            .filter(|s| !s.is_empty())
    }

    /// Per-keycap icons for node `i`, shifted when `node_help_text` dropped a gated prefix row.
    #[doc(hidden)] pub fn node_help_icons(&self, i: usize, active_len: usize) -> Vec<(u32, crate::el::HelpKeyIcon)> {
        let Some(cold) = self.tree.nodes.get(i).and_then(|n| n.cold.get()) else {
            return Vec::new();
        };
        if cold.help_icons.is_empty() {
            return Vec::new();
        }
        let skip = cold
            .help
            .as_deref()
            .filter(|h| active_len < h.len() && cold.help_cut_rest > 0 && h.len() - cold.help_cut_rest == active_len)
            .map_or(0, |h| h[..cold.help_cut_rest].matches(crate::el::HELP_KEY).count() as u32);
        if skip == 0 {
            return cold.help_icons.clone();
        }
        cold.help_icons
            .iter()
            .filter_map(|&(idx, ic)| idx.checked_sub(skip).map(|j| (j, ic)))
            .collect()
    }
}
