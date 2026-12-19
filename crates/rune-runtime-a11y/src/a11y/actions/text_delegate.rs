//! Per-element delegated accessibility text actions (`El::a11y_text_actions` +
//! `El::on_a11y_text_action`) for unbound `text_input` providers.

#![cfg_attr(not(feature = "text-edit"), allow(dead_code))]

use rune_a11y::{
    Action as Ak, ActionData, ActionRequest, Node as AkNode, TextPosition, TextSelection, TreeId,
};
use rune_el::a11y::{A11yTextAction, actions::TEXT};

use super::super::node;
use super::super::semantic::{QueuedActionFence, SemanticActionFence, SemanticActionRejection};
use super::super::text;
use super::super::tree::{self, element_id, split_id};
use crate::el::Tx;
use crate::runtime::AppDriver;
use crate::runtime::semantic::hooks::{A11yAct, DelegateTextAct, DelegateTextPayload};
use crate::runtime::semantic::{SemanticHost, SemanticView};

/// Whether `action` is one of the delegated text actions managed by `El::a11y_text_actions`.
#[inline]
pub(super) const fn is_text_action(action: Ak) -> bool {
    matches!(
        action,
        Ak::SetTextSelection | Ak::ReplaceSelectedText | Ak::SetValue
    )
}

/// Whether `action` is both declared and permitted by `read_only` / `.secure()` rules on `i`.
#[inline]
fn action_allowed(view: SemanticView<'_>, i: usize, action: Ak) -> bool {
    let n = &view.nodes()[i];
    if !n.is_delegated_text_provider()
        || !n.has_a11y_text_action()
        || !n.a11y_text_actions().contains(action)
    {
        return false;
    }
    match action {
        Ak::SetTextSelection => !n.is_secure(),
        Ak::ReplaceSelectedText | Ak::SetValue => !view.is_node_read_only(i),
        _ => false,
    }
}

/// Adds declared, permitted delegated text actions onto an already-actionable `AkNode`.
#[doc(hidden)]
pub fn push_text_actions(view: SemanticView<'_>, i: usize, out: &mut AkNode) {
    if !view.nodes()[i].has_a11y_text_action() {
        return;
    }
    for action in TEXT {
        if action_allowed(view, i, action) {
            out.add_action(action);
        }
    }
}

/// Strict variant of `text::byte_at` that rejects out-of-range character indices instead of clamping.
fn strict_byte_at(lines: &[text::Line], k: usize, c: usize) -> Option<usize> {
    let l = lines.get(k)?;
    if let Some(map) = &l.raw_offsets {
        return map.get(c).copied();
    }
    (c <= l.lengths.len()).then(|| {
        l.range.start
            + l.lengths[..c]
                .iter()
                .map(|&n| usize::from(n))
                .sum::<usize>()
    })
}

/// Resolves a `SetTextSelection` payload to directed UTF-8 byte offsets and a hash of the
/// published drawn text, rejecting out-of-bounds, cross-node, or mid-UTF-8-codepoint offsets.
fn resolve_selection(
    view: SemanticView<'_>,
    i: usize,
    id: rune_motion::NodeId,
    sel: &TextSelection,
) -> Option<(usize, usize, u64)> {
    let input = view.nodes()[i].input.as_deref()?;
    if split_id(sel.anchor.node) == (id, 0) && split_id(sel.focus.node) == (id, 0) {
        let published = crate::runtime::hooks::a11y_input_drawn_text(input)?;
        let (a, b) = (sel.anchor.character_index, sel.focus.character_index);
        if !published.is_char_boundary(a) || !published.is_char_boundary(b) {
            return None;
        }
        return Some((a, b, tree::hash_str(&published)));
    }
    let (content, lines) = text::node_lines_local(view, i)?;
    let byte = |p: TextPosition| {
        let (pid, line) = split_id(p.node);
        if pid != id || line == 0 || line >= tree::LINK_BASE {
            return None;
        }
        strict_byte_at(&lines, line as usize - 1, p.character_index)
    };
    let (a, b) = (byte(sel.anchor)?, byte(sel.focus)?);
    if !content.is_char_boundary(a) || !content.is_char_boundary(b) {
        return None;
    }
    Some((a, b, tree::hash_str(&content)))
}

#[inline]
fn can_dispatch(view: SemanticView<'_>, i: usize, action: Ak) -> bool {
    let n = &view.nodes()[i];
    !tree::view_changed(view)
        && view.allowed(i)
        && !view.subtree_exiting(i)
        && !n.inert()
        && !view.node_disabled(i)
        && node::in_tree(view, i)
        && action_allowed(view, i, action)
}

/// Validates and queues a delegated text action on an unbound `text_input` provider.
pub(super) fn queue(
    host: &mut SemanticHost<'_>,
    i: usize,
    id: rune_motion::NodeId,
    request: &ActionRequest,
    fence: QueuedActionFence,
) -> Result<(), SemanticActionRejection> {
    if request.target_tree != TreeId::ROOT {
        return Err(SemanticActionRejection::Unsupported);
    }
    let view = host.view();
    if !can_dispatch(view, i, request.action) {
        return Err(SemanticActionRejection::Unsupported);
    }
    let (payload, text_hash) = match request.action {
        Ak::SetTextSelection => {
            let Some(ActionData::SetTextSelection(sel)) = &request.data else {
                return Err(SemanticActionRejection::Unsupported);
            };
            let Some((anchor, focus, hash)) = resolve_selection(view, i, id, sel) else {
                return Err(SemanticActionRejection::Unsupported);
            };
            (
                DelegateTextPayload::SetTextSelection { anchor, focus },
                Some(hash),
            )
        }
        Ak::ReplaceSelectedText => match &request.data {
            Some(ActionData::Value(v)) => (
                DelegateTextPayload::ReplaceSelectedText(rune_core::zeroize::Zeroizing::new(
                    v.to_string(),
                )),
                None,
            ),
            _ => return Err(SemanticActionRejection::Unsupported),
        },
        Ak::SetValue => match &request.data {
            Some(ActionData::Value(v)) => (
                DelegateTextPayload::SetValue(rune_core::zeroize::Zeroizing::new(v.to_string())),
                None,
            ),
            _ => return Err(SemanticActionRejection::Unsupported),
        },
        _ => return Err(SemanticActionRejection::Unsupported),
    };
    let path = view.nodes()[i].path.to_string();
    host.queue_a11y(
        path,
        A11yAct::DelegateText(Box::new(DelegateTextAct {
            node_id: id,
            text_hash,
            payload,
        })),
        fence,
    );
    Ok(())
}

/// Queues a delegated `SetValue` originating from the web accessibility mirror.
#[cfg_attr(
    not(any(target_arch = "wasm32", any(test, feature = "test-helpers"))),
    allow(dead_code)
)]
#[doc(hidden)]
pub fn queue_web_value(host: &mut SemanticHost<'_>, i: usize, value: &str) -> bool {
    let view = host.view();
    if !can_dispatch(view, i, Ak::SetValue) {
        return false;
    }
    let n = &view.nodes()[i];
    let (node_id, path) = (n.id, n.path.to_string());
    let fence = QueuedActionFence {
        target: element_id(node_id),
        node_id,
        fence: SemanticActionFence::Unfenced,
    };
    host.queue_a11y(
        path,
        A11yAct::DelegateText(Box::new(DelegateTextAct {
            node_id,
            text_hash: None,
            payload: DelegateTextPayload::SetValue(rune_core::zeroize::Zeroizing::new(
                value.to_owned(),
            )),
        })),
        fence,
    );
    true
}

/// Re-validates and runs a queued delegated text action without moving focus or mutating local
/// `TextEdit` state.
pub(super) fn run(
    host: &mut SemanticHost<'_>,
    app: &mut dyn AppDriver,
    path: String,
    act: DelegateTextAct,
    tx: &mut Tx,
) -> bool {
    let DelegateTextAct {
        node_id,
        text_hash,
        payload,
    } = act;
    let kind = match &payload {
        DelegateTextPayload::SetTextSelection { .. } => Ak::SetTextSelection,
        DelegateTextPayload::ReplaceSelectedText(_) => Ak::ReplaceSelectedText,
        DelegateTextPayload::SetValue(_) => Ak::SetValue,
    };
    let handler = {
        let view = host.view();
        let Some(i) = view.node_index(&path) else {
            return false;
        };
        let n = &view.nodes()[i];
        if n.id != node_id || !can_dispatch(view, i, kind) {
            return false;
        }
        if let DelegateTextPayload::SetTextSelection { anchor, focus } = &payload {
            let Some(input) = n.input.as_deref() else {
                return false;
            };
            let Some(published) = crate::runtime::hooks::a11y_input_drawn_text(input) else {
                return false;
            };
            if !published.is_char_boundary(*anchor)
                || !published.is_char_boundary(*focus)
                || text_hash.is_some_and(|h| h != tree::hash_str(&published))
            {
                return false;
            }
        }
        let Some(h) = n
            .handlers
            .get()
            .and_then(|h| h.rare_get())
            .and_then(|r| r.on_a11y_text_action.clone())
        else {
            return false;
        };
        h
    };
    let action = match payload {
        DelegateTextPayload::SetTextSelection { anchor, focus } => {
            A11yTextAction::SetTextSelection { anchor, focus }
        }
        DelegateTextPayload::ReplaceSelectedText(mut text) => A11yTextAction::ReplaceSelectedText {
            text: std::mem::take(&mut *text),
        },
        DelegateTextPayload::SetValue(mut value) => A11yTextAction::SetValue {
            value: std::mem::take(&mut *value),
        },
    };
    host.log_event(|| format!("a11y text_action {kind:?} {path}"));
    Tx::took(handler(app.states(), action, tx), tx)
}
