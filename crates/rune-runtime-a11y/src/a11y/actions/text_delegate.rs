//! Per-element delegated accessibility text actions (`El::a11y_text_actions` +
//! `El::on_a11y_text_action`) for unbound `text_input` providers.

#![cfg_attr(not(feature = "text-edit"), allow(dead_code))]

use rune_a11y::{
    Action as Ak, ActionData, ActionRequest, Node as AkNode, NodeId as AkId, TextPosition,
    TextSelection, TreeId,
};
use rune_el::a11y::{A11yTextAction, actions::TEXT};

use super::super::node;
use super::super::semantic::{QueuedActionFence, SemanticActionFence, SemanticActionRejection};
use super::super::text;
use super::super::tree::{self, element_id, split_id};
use crate::a11y_ext::SemanticViewA11yExt;
use crate::el::{PortalMeta, Tx};
use crate::runtime::semantic::hooks::{A11yAct, DelegateTextAct, DelegateTextPayload};
use crate::runtime::semantic::{SemanticHost, SemanticView};
use crate::runtime::{AppDriver, Node};

/// Maximum UTF-8 byte length accepted for delegated `ReplaceSelectedText` and `SetValue` payloads.
#[doc(hidden)]
pub const MAX_DELEGATED_TEXT_BYTES: usize = 1024 * 1024;

/// Whether `action` is one of the delegated text actions managed by `El::a11y_text_actions`.
#[inline]
pub(super) const fn is_text_action(action: Ak) -> bool {
    matches!(
        action,
        Ak::SetTextSelection | Ak::ReplaceSelectedText | Ak::SetValue
    )
}

/// Whether `i` is secure itself or inherits security from an ancestor or relocated portal owner
/// (`NodeFlags::IN_SECURE` / `PortalMeta::owner_in_secure`).
#[inline]
fn is_effective_secure(view: SemanticView<'_>, i: usize) -> bool {
    let n = &view.nodes()[i];
    n.in_secure()
        || n.is_secure()
        || view.node_is_secure(i)
        || n.portal_meta().is_some_and(PortalMeta::owner_in_secure)
}

/// Whether `i` inherits security from an enclosing `.secure()` ancestor or relocated portal owner
/// rather than being marked `.secure()` only on itself (matching `in_tree` suppression of
/// descendants while still permitting edits on a standalone `.secure()` field).
#[inline]
fn has_secure_ancestry(view: SemanticView<'_>, i: usize) -> bool {
    let n = &view.nodes()[i];
    n.portal_meta().is_some_and(PortalMeta::owner_in_secure)
        || (!n.is_secure() && (n.in_secure() || view.node_is_secure(i)))
        || n.parent().is_some_and(|p| is_effective_secure(view, p))
}

/// Whether `i` is an unbound `text_input` whose delegated edit actions are currently permitted.
#[inline]
pub(crate) fn delegates_text_edit(view: SemanticView<'_>, i: usize) -> bool {
    view.nodes()[i].delegates_a11y_text_edit() && !has_secure_ancestry(view, i)
}

/// Computes the published drawn-text hash for a delegated `text_input` emitting
/// `Action::SetTextSelection`, returning `None` for all other or secure nodes.
#[inline]
pub(crate) fn emitted_text_hash(n: &Node, ak: &AkNode) -> Option<u64> {
    if !n.is_delegated_text_provider()
        || n.is_secure()
        || n.in_secure()
        || !ak.supports_action(Ak::SetTextSelection)
    {
        return None;
    }
    let input = n.input.as_deref()?;
    let text = crate::runtime::hooks::a11y_input_drawn_text(input)?;
    Some(tree::hash_str(&text))
}

/// Whether `action` is both declared and permitted by `read_only` / `.secure()` rules on `i`.
#[inline]
fn action_allowed(view: SemanticView<'_>, i: usize, action: Ak) -> bool {
    let n = &view.nodes()[i];
    if !n.is_delegated_text_provider()
        || !n.has_a11y_text_action()
        || !n.a11y_text_actions().contains(action)
        || has_secure_ancestry(view, i)
    {
        return false;
    }
    match action {
        Ak::SetTextSelection => !is_effective_secure(view, i),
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

/// Verifies `live_hash` against the UI-thread-owned published text hash (no `SharedA11yTree`
/// lock), rejecting when live text has drifted since the last emitted snapshot.
fn published_text_hash(
    view: SemanticView<'_>,
    target: AkId,
    fence: SemanticActionFence,
    live_hash: u64,
) -> Option<u64> {
    match fence {
        SemanticActionFence::Generation(_) => view
            .a11y()?
            .sent_text_hash(target)
            .filter(|&h| h == live_hash),
        SemanticActionFence::Unfenced => {
            if let Some(active) = view.a11y()
                && !active.is_full_pending()
                && !active.revision().is_none()
            {
                return match active.sent_text_hash(target) {
                    Some(pub_hash) => (pub_hash == live_hash).then_some(pub_hash),
                    None => (!active.contains_sent(target)).then_some(live_hash),
                };
            }
            Some(live_hash)
        }
    }
}

/// Resolves a `SetTextSelection` payload to directed UTF-8 byte offsets and a hash of the
/// live drawn text, rejecting out-of-bounds, cross-node, or mid-UTF-8-codepoint offsets.
fn resolve_selection(
    view: SemanticView<'_>,
    i: usize,
    id: rune_motion::NodeId,
    sel: &TextSelection,
) -> Option<(usize, usize, u64)> {
    let input = view.nodes()[i].input.as_deref()?;
    if split_id(sel.anchor.node) == (id, 0) && split_id(sel.focus.node) == (id, 0) {
        let drawn = crate::runtime::hooks::a11y_input_drawn_text(input)?;
        let (a, b) = (sel.anchor.character_index, sel.focus.character_index);
        if !drawn.is_char_boundary(a) || !drawn.is_char_boundary(b) {
            return None;
        }
        return Some((a, b, tree::hash_str(&drawn)));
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
            if let SemanticActionFence::Generation(requested) = fence.fence {
                let Some(active) = view.a11y() else {
                    return Err(SemanticActionRejection::InactiveTree);
                };
                if active.is_full_pending() || tree::view_changed(view) {
                    return Err(SemanticActionRejection::ResetPending);
                }
                let current = active.revision();
                if requested != current {
                    return Err(SemanticActionRejection::StaleRevision { requested, current });
                }
                if !active.contains_sent(sel.anchor.node) || !active.contains_sent(sel.focus.node) {
                    return Err(SemanticActionRejection::Unsupported);
                }
            }
            let Some((anchor, focus, live_hash)) = resolve_selection(view, i, id, sel) else {
                return Err(SemanticActionRejection::Unsupported);
            };
            let Some(hash) = published_text_hash(view, element_id(id), fence.fence, live_hash)
            else {
                return Err(SemanticActionRejection::Unsupported);
            };
            (
                DelegateTextPayload::SetTextSelection { anchor, focus },
                Some(hash),
            )
        }
        Ak::ReplaceSelectedText => match &request.data {
            Some(ActionData::Value(v)) if v.len() <= MAX_DELEGATED_TEXT_BYTES => (
                DelegateTextPayload::ReplaceSelectedText(rune_core::zeroize::Zeroizing::new(
                    v.to_string(),
                )),
                None,
            ),
            _ => return Err(SemanticActionRejection::Unsupported),
        },
        Ak::SetValue => match &request.data {
            Some(ActionData::Value(v)) if v.len() <= MAX_DELEGATED_TEXT_BYTES => (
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
    if value.len() > MAX_DELEGATED_TEXT_BYTES {
        return false;
    }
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
    if let DelegateTextPayload::ReplaceSelectedText(s) | DelegateTextPayload::SetValue(s) = &payload
        && s.len() > MAX_DELEGATED_TEXT_BYTES
    {
        return false;
    }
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
            let Some(live) = crate::runtime::hooks::a11y_input_drawn_text(input) else {
                return false;
            };
            let live_hash = tree::hash_str(&live);
            if published_text_hash(
                view,
                element_id(node_id),
                SemanticActionFence::Unfenced,
                live_hash,
            )
            .is_none()
                || !live.is_char_boundary(*anchor)
                || !live.is_char_boundary(*focus)
                || text_hash.is_some_and(|h| h != live_hash)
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
