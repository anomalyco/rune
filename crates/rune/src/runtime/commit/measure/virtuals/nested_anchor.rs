//! Single-owner hierarchical scroll-anchoring gate for nested virtual lists.
//!
//! A nested virtual list sharing its scroll viewport with one or more ancestor virtual lists
//! may hold an anchor only when every such ancestor is currently anchored to the enclosing row
//! that contains this list and the viewport's scroll offset has reached this list's logical
//! start (`raw_scroll_offset >= list_top`, once `list_top` is known). Otherwise the ancestor
//! owns scroll anchoring and this list must not apply a competing `anchor_delta`.

use crate::el::virtual_list::VirtualList;
use crate::runtime::HashMap;
use crate::runtime::commit::path::segment_matches_key;

/// Returns `true` when `list_path` may hold a scroll anchor for `raw_scroll_offset`.
///
/// Non-nested lists always return `true`. Nested lists (`nested == true`) return `true` only
/// when `top_known`, `raw_scroll_offset >= list_top`, and every ancestor `VirtualList` in
/// `virtuals` sharing `(scroll_path, horizontal)` currently anchors the enclosing row segment
/// leading to `list_path`.
#[inline]
#[allow(clippy::too_many_arguments)]
pub(in crate::runtime::commit) fn may_own_anchor(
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
pub(in crate::runtime::commit) fn list_may_own_anchor(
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
