//! Single-owner hierarchical scroll-anchoring gate for nested virtual lists.
//!
//! A nested virtual list sharing its scroll viewport with one or more ancestor virtual lists
//! may hold an anchor only when every such ancestor is currently anchored to the enclosing row
//! that contains this list and the viewport's scroll offset has reached this list's logical
//! start (`raw_scroll_offset >= list_top`, once `list_top` is known). Otherwise the ancestor
//! owns scroll anchoring and this list must not apply a competing `anchor_delta`.

use crate::el::virtual_list::VirtualList;
use crate::runtime::commit::path::segment_matches_key;
use crate::runtime::{HashMap, Node, virtual_layout_origin_between_in, virtual_omitted_under_in};

/// Returns `true` when `list_path` may hold a scroll anchor for `raw_scroll_offset`.
///
/// Non-nested lists always return `true`. Nested lists (`nested == true`) return `true` only
/// when `top_known`, `raw_scroll_offset >= list_top`, and every ancestor `VirtualList` in
/// `virtuals` sharing `(scroll_path, horizontal)` currently anchors the enclosing row segment
/// leading to `list_path`.
#[inline]
#[allow(clippy::too_many_arguments)]
#[doc(hidden)] pub fn may_own_anchor(
    virtuals: &HashMap<String, VirtualList>,
    list_path: &str,
    nested: bool,
    scroll_path: &str,
    horizontal: bool,
    list_top: f64,
    top_known: bool,
    raw_scroll_offset: f64,
) -> bool {
    if !nested {
        return true;
    }
    if !top_known
        || !raw_scroll_offset.is_finite()
        || !list_top.is_finite()
        || raw_scroll_offset < list_top
    {
        return false;
    }
    for (slash, _) in list_path.match_indices('/') {
        let anc_path = &list_path[..slash];
        let Some(anc) = virtuals.get(anc_path) else {
            continue;
        };
        if anc.scroll_path != scroll_path || anc.horizontal != horizontal {
            continue;
        }
        let rest = &list_path[slash + 1..];
        let row_seg = rest.split_once('/').map_or(rest, |(head, _)| head);
        let owns_enclosing_row = anc
            .anchor
            .as_ref()
            .is_some_and(|(key, _)| segment_matches_key(row_seg, key));
        if !owns_enclosing_row {
            return false;
        }
    }
    true
}

/// Convenience wrapper reading `(nested, scroll_path, horizontal, top)` from `virtuals[list_path]`.
#[inline]
#[doc(hidden)] pub fn list_may_own_anchor(
    virtuals: &HashMap<String, VirtualList>,
    list_path: &str,
    top_known: bool,
    raw_scroll_offset: f64,
) -> bool {
    let Some(v) = virtuals.get(list_path) else {
        return false;
    };
    may_own_anchor(
        virtuals,
        list_path,
        v.nested,
        v.scroll_path.as_str(),
        v.horizontal,
        v.top,
        top_known,
        raw_scroll_offset,
    )
}

/// Returns the cached logical content end (in window coordinates) of scrollport `si` along
/// `horizontal`, computing it at most once per scrollport per measurement pass so many nested
/// lists sharing one scrollport do not rescan its children and virtual tables repeatedly.
#[inline]
#[doc(hidden)] pub fn scrollport_logical_end(
    cache: &mut HashMap<(usize, bool), f64>,
    nodes: &[Node],
    geom: super::types::NodeGeom<'_>,
    virtuals: &HashMap<String, VirtualList>,
    si: usize,
    horizontal: bool,
) -> f64 {
    *cache.entry((si, horizontal)).or_insert_with(|| {
        let vp_path = &nodes[si].path;
        super::children(nodes, si)
            .map(|c| {
                if horizontal {
                    f64::from(nodes[c].target[0] + geom.w(&nodes[c]))
                } else {
                    f64::from(nodes[c].target[1] + geom.h(&nodes[c]))
                        + virtual_omitted_under_in(nodes, virtuals, c, vp_path)
                }
            })
            .fold(0.0f64, f64::max)
    })
}

/// Returns `true` when `row_idx` contains (without crossing a nested `.scroll` container) a live
/// nested [`VirtualList`] sharing `(scroll_path, horizontal)` whose mounted window does not yet
/// cover the scroll viewport's current position inside it (`viewport_uncovered(local_off, false)`,
/// or an empty window while `local_off` still falls inside the list's extent and needs rows).
///
/// Scrolled-past-overscan nested lists legitimately evict all rows (`range.is_empty()`) with
/// `local_off >= extent()` and `!needs_window(local_off, false)`, so they remain settled and allow
/// the enclosing outer row to measure cleanly.
#[allow(clippy::too_many_arguments)]
#[doc(hidden)] pub fn row_has_unsettled_nested_virtual(
    nodes: &[Node],
    geom: super::types::NodeGeom<'_>,
    virtuals: &HashMap<String, VirtualList>,
    row_idx: usize,
    scroll_idx: usize,
    scroll_path: &str,
    horizontal: bool,
    raw_off: f64,
    held: bool,
) -> bool {
    let mut j = row_idx;
    while j < nodes.len() && (j == row_idx || nodes[j].parent() >= Some(row_idx)) {
        let n = &nodes[j];
        if n.scroll.is_some() || n.scroll_axes.x() {
            let skip_root = j;
            j += 1;
            while j < nodes.len() && nodes[j].parent() >= Some(skip_root) {
                j += 1;
            }
            continue;
        }
        if !n.hidden()
            && n.virtual_list()
            && let Some(inner) = virtuals.get(n.path.as_str())
            && inner.scroll_path == scroll_path
            && inner.horizontal == horizontal
        {
            let local_off = if held {
                let vp = if inner.viewport > 0.0 {
                    inner.viewport
                } else if horizontal {
                    geom.w(&nodes[scroll_idx])
                } else {
                    geom.h(&nodes[scroll_idx])
                };
                (inner.extent()
                    + inner.tail
                    + f64::from(inner.viewport_end_inset.max(0.0))
                    - f64::from(vp))
                .max(0.0)
            } else {
                let (c_pos, s_pos) = if horizontal {
                    (n.target[0], nodes[scroll_idx].target[0])
                } else {
                    (n.target[1], nodes[scroll_idx].target[1])
                };
                let origin_above = if horizontal {
                    0.0
                } else {
                    virtual_layout_origin_between_in(nodes, virtuals, j, Some(scroll_idx))
                };
                let inner_top = (f64::from(c_pos - s_pos) + origin_above).max(0.0);
                (raw_off - inner_top).max(0.0)
            };
            let empty_wanted = inner.range.is_empty()
                && !inner.keys.is_empty()
                && local_off < inner.extent()
                && (inner.viewport <= 0.0 || inner.needs_window(local_off, false));
            if empty_wanted || inner.viewport_uncovered(local_off, false) {
                return true;
            }
        }
        j += 1;
    }
    false
}

/// Direct child indices of non-grid virtual list `ci` (`path`) whose subtrees currently contain an
/// unsettled nested virtual list sharing the same `(scroll_path, horizontal)`.
#[allow(clippy::too_many_arguments)]
#[doc(hidden)] pub fn unsettled_nested_rows(
    nodes: &[Node],
    geom: super::types::NodeGeom<'_>,
    virtuals: &HashMap<String, VirtualList>,
    path: &str,
    ci: usize,
    path_ids: &HashMap<super::types::NodePath, super::NodeId>,
    node_index: &super::NodeIndex,
    scrolls: &HashMap<super::NodeId, super::ScrollState>,
    scroll_requests: &super::scroll::requests::Requests,
    pin_bottom: bool,
) -> Vec<usize> {
    let Some(v) = virtuals.get(path) else { return Vec::new() };
    if v.is_grid() {
        return Vec::new();
    }
    let Some(si) = super::node_at(path_ids, node_index, nodes, &v.scroll_path, |_| true) else {
        return Vec::new();
    };
    let scroll = &nodes[si];
    if scroll.hidden() {
        return Vec::new();
    }
    let Some(scroll_spec) = scroll.scroll else {
        return Vec::new();
    };
    let horizontal = v.horizontal;
    let raw_off = scrolls.get(&scroll.id).map_or(0.0, |s| if horizontal { s.x.offset } else { s.offset });
    let sticky = !horizontal && scroll_spec.stick_bottom;
    let kept = scroll_requests.keeps().any(|k| k.viewport == v.scroll_path);
    let held = !horizontal
        && sticky
        && (pin_bottom || (!kept && scrolls.get(&scroll.id).is_none_or(|s| s.pinned())));
    let mut out = Vec::new();
    for c in super::children(nodes, ci) {
        if row_has_unsettled_nested_virtual(nodes, geom, virtuals, c, si, &v.scroll_path, horizontal, raw_off, held) {
            out.push(c);
        }
    }
    out
}
