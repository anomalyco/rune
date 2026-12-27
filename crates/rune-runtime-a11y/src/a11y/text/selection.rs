//! Text-field and caret-browsing selection helpers for `a11y::text`.

use rune_a11y::{TextPosition, TextSelection};

use super::runs::{self, Line};
use super::{emits_text_runs, node_lines_local};
use crate::a11y::node;
use crate::a11y::tree::line_id;
use crate::runtime::caret_index;
use crate::runtime::semantic::SemanticView;

#[doc(hidden)]
pub fn field_display_selection_impl(
    input: &crate::el::InputSpec,
    check_secure: bool,
) -> Option<(usize, usize)> {
    if check_secure && input.edit.is_secure() {
        return None;
    }
    Some((
        input.edit.display_index(input.edit.anchor),
        input.edit.display_index(input.edit.focus),
    ))
}

/// A field's caret or selection, in its lines.
#[doc(hidden)]
pub fn field_selection_impl(
    view: SemanticView<'_>,
    i: usize,
    content: &str,
    lines: &[Line],
) -> Option<TextSelection> {
    let n = view.node(i);
    if n.is_secure() {
        return None;
    }
    let input = n.input.as_deref()?;
    let edit = &input.edit;
    let (anchor, focus) = if edit.preedit().is_some() {
        let caret = caret_index(edit, content);
        (caret, caret)
    } else {
        (edit.display_index(edit.anchor), edit.display_index(edit.focus))
    };
    let at = |byte: usize| {
        runs::position(lines, byte).map(|(k, c)| TextPosition {
            node: line_id(n.id, k),
            character_index: c,
        })
    };
    Some(TextSelection {
        anchor: at(anchor)?,
        focus: at(focus)?,
    })
}

/// Active caret or selection for focused caret-browsing host `host`, referencing the
/// mounted `Role::TextRun` children of its anchor and focus text nodes.
#[doc(hidden)]
pub fn caret_selection(view: SemanticView<'_>, host: usize) -> Option<TextSelection> {
    endpoints_to_selection(view, host, view.caret_browse_endpoints()?)
}

/// Active non-empty selection for a plain (non-`caret_browsing`) `El::selection_group(true)`
/// host `host`, referencing the mounted `Role::TextRun` children of its endpoints.
#[doc(hidden)]
pub fn group_selection(view: SemanticView<'_>, host: usize) -> Option<TextSelection> {
    if view.node(host).is_secure() {
        return None;
    }
    endpoints_to_selection(view, host, view.selection_group_endpoints()?)
}

fn endpoints_to_selection(
    view: SemanticView<'_>,
    host: usize,
    (h, ai, a_byte, fi, f_byte): (usize, usize, usize, usize, usize),
) -> Option<TextSelection> {
    if h != host
        || !node::in_tree(view, ai)
        || !node::in_tree(view, fi)
        || !emits_text_runs(view, ai)
        || !emits_text_runs(view, fi)
    {
        return None;
    }
    let pos_in = |ni: usize, byte: usize| -> Option<TextPosition> {
        let (_, lines) = node_lines_local(view, ni)?;
        let (k, c) = runs::position(&lines, byte)?;
        Some(TextPosition {
            node: line_id(view.node(ni).id, k),
            character_index: c,
        })
    };
    Some(TextSelection {
        anchor: pos_in(ai, a_byte)?,
        focus: pos_in(fi, f_byte)?,
    })
}

/// Implicit active-descendant row node for a focused `El::caret_row_stops(true)` host when
/// no explicit `El::active_descendant` is set: prefers the mounted row container when it
/// appears in the accessibility tree, falling back to the focus text node so AccessKit never
/// receives a dangling id.
#[doc(hidden)]
pub fn caret_active_descendant(view: SemanticView<'_>, host: usize) -> Option<usize> {
    let n = view.node(host);
    if !view.is_caret_row_stops_host(n) || n.is_secure() {
        return None;
    }
    let (h, _, _, fi, _) = view.caret_browse_endpoints()?;
    if h != host {
        return None;
    }
    view.caret_row_owner(host, fi)
        .filter(|&r| node::in_tree(view, r))
        .or_else(|| node::in_tree(view, fi).then_some(fi))
}