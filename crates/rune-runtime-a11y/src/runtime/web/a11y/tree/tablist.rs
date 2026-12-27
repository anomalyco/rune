//! Helpers for keeping `role="tablist"` ownership valid in the web accessibility mirror.
#![cfg_attr(not(target_arch = "wasm32"), allow(dead_code))]

use super::{MirrorSink, WalkState, flow_name};
use crate::el::Flow;
use crate::text::Language;

/// Lifts a non-tab item's parent past any enclosing `tablist` (including across role-less
/// pass-through wrapper `<div>`s such as mirrored scrollers and `test_id` containers) so it
/// mirrors as a sibling of the `tablist`.
pub(super) fn lift_out_of_tablist(sink: &dyn MirrorSink, parent: Option<usize>) -> Option<usize> {
    let (mut out, mut cur) = (parent, parent);
    while let Some(p) = cur {
        match sink.role_at(p) {
            Some("tablist") => {
                cur = sink.parent_at(p);
                out = cur;
            }
            None => cur = sink.parent_at(p),
            Some(_) => break,
        }
    }
    out
}

/// Marks every container between `from` and `to` (exclusive) as containing a lifted descendant so
/// incremental sibling-order and scroll-origin scans do not skip past the lifted item.
pub(super) fn mark_lifted(sink: &mut dyn MirrorSink, from: Option<usize>, to: Option<usize>) {
    let mut cur = from;
    while let Some(p) = cur
        && cur != to
    {
        let next = sink.parent_at(p);
        sink.note_lifted(p);
        cur = next;
    }
}

/// Computes `(dir, lang)` overrides relative to `parent` (or the root when `parent` is `None`).
#[inline]
pub(super) fn dir_lang_for(
    sink: &dyn MirrorSink,
    state: &WalkState<'_>,
    parent: Option<usize>,
    flow: Flow,
    eff_lang: Option<Language>,
) -> (Option<&'static str>, Option<Option<Language>>) {
    let pf = parent.map_or(state.root_flow, |p| sink.flow_at(p));
    let pl = parent.map_or(state.root_lang, |p| sink.lang_at(p));
    ((flow != pf).then(|| flow_name(flow)), (eff_lang != pl).then_some(eff_lang))
}
