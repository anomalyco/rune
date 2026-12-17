//! What assistive technology asks of an element (AccessKit action requests), run through the
//! handlers a pointer or keyboard user reaches: a click presses it, an increment steps it as
//! an arrow key does, a new value goes through the field's editor and its change handler.
//!
//! Incoming requests can carry a [`SemanticActionFence::Generation`] token checked on the runtime
//! side at both intake and execution drain so stale actions from deactivated/reset trees or
//! targeting unmounted, replaced, exiting, or modal-occluded nodes are rejected before mutating
//! state, while incremental node updates within the same generation remain valid.

#![cfg_attr(not(feature = "text-edit"), allow(dead_code))]

use rune_a11y::{Action as Ak, ActionData, ActionRequest, NodeId as AkId, ScrollUnit};

use super::node;
use super::semantic::{QueuedActionFence, SemanticActionFence, SemanticActionRejection};
use super::text;
use super::tree::{self, ROOT, element_id, split_id, sub_link};
use crate::el::Tx;
use crate::runtime::AppDriver;
use crate::runtime::semantic::{SemanticHost, SemanticView};

/// Explicit element actions supported by `El::a11y_actions`.
#[doc(hidden)] pub const EXPLICIT: [Ak; 2] = [Ak::Click, Ak::Focus];

/// Boxed payload for [`A11yAct::SelectText`] so common accessibility actions stay `<= 32 B`.
#[doc(hidden)] pub struct SelectTextAct {
    #[doc(hidden)] pub anchor_path: Box<str>,
    #[doc(hidden)] pub anchor: usize,
    #[doc(hidden)] pub focus_path: Box<str>,
    #[doc(hidden)] pub focus: usize,
}

/// Boxed payload for [`A11yAct::Delegate`] so common accessibility actions stay `<= 32 B`.
#[doc(hidden)] pub struct DelegateAct {
    #[doc(hidden)] pub target_key: Box<str>,
    #[doc(hidden)] pub action: Ak,
    #[doc(hidden)] pub proxy: Option<rune_motion::NodeId>,
}

/// An action request resolved against the tree it named, run at the next frame.
#[doc(hidden)] pub enum A11yAct {
    /// Focus the element, or one of its text's links.
    Focus(Option<usize>),
    Step(i32),
    SetNumericValue(f64),
    SetValue(rune_core::zeroize::Zeroizing<String>),
    Replace(rune_core::zeroize::Zeroizing<String>),
    /// Anchor and focus, in the field's display bytes.
    Select(usize, usize),
    /// Caret-browsing selection across one or two mounted selectable texts.
    SelectText(Box<SelectTextAct>),
    ScrollIntoView,
    /// Pages (or, with `false`, lines) down and right.
    Scroll { x: i32, y: i32, pages: bool },
    /// Set scroll offset on one or both axes (`set_x`/`set_y` select which axes update so a
    /// single-axis request leaves the sibling axis at its live runtime offset).
    ScrollTo { x: f64, y: f64, set_x: bool, set_y: bool },
    /// Delegate an unhandled element action to the nearest ancestor `El::on_a11y_action`.
    Delegate(Box<DelegateAct>),
    /// Run a custom accessibility action registered via `El::a11y_action`.
    CustomAction(String),
}

#[cfg(target_pointer_width = "64")]
const _: () = assert!(std::mem::size_of::<A11yAct>() <= 32);

impl std::fmt::Debug for A11yAct {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Focus(link) => f.debug_tuple("Focus").field(link).finish(),
            Self::Step(delta) => f.debug_tuple("Step").field(delta).finish(),
            Self::SetNumericValue(value) => f.debug_tuple("SetNumericValue").field(value).finish(),
            Self::SetValue(_) => f.debug_tuple("SetValue").field(&"[redacted]").finish(),
            Self::Replace(_) => f.debug_tuple("Replace").field(&"[redacted]").finish(),
            Self::Select(a, b) => f.debug_tuple("Select").field(a).field(b).finish(),
            Self::SelectText(sel) => f
                .debug_struct("SelectText")
                .field("anchor_path", &sel.anchor_path)
                .field("anchor", &sel.anchor)
                .field("focus_path", &sel.focus_path)
                .field("focus", &sel.focus)
                .finish(),
            Self::ScrollIntoView => f.write_str("ScrollIntoView"),
            Self::Scroll { x, y, pages } => f.debug_struct("Scroll").field("x", x).field("y", y).field("pages", pages).finish(),
            Self::ScrollTo { x, y, set_x, set_y } => f
                .debug_struct("ScrollTo")
                .field("x", &set_x.then_some(*x))
                .field("y", &set_y.then_some(*y))
                .finish(),
            Self::Delegate(del) => f.debug_struct("Delegate").field("target_key", &del.target_key).field("action", &del.action).finish(),
            Self::CustomAction(id) => f.debug_tuple("CustomAction").field(id).finish(),
        }
    }
}

/// Stable 32-bit FNV-1a id for an AccessKit `CustomAction`, derived from `El::a11y_action`'s
/// string id so reordering or removing sibling actions does not shift remaining ids.
fn hash_custom_action_id(id: &str) -> i32 {
    let mut h: u32 = 0x811c_9dc5;
    for &b in id.as_bytes() {
        h ^= u32::from(b);
        h = h.wrapping_mul(0x0100_0193);
    }
    h as i32
}

/// Resolves unique, deterministic AccessKit `CustomAction::id` values for one element's custom
/// actions in registration order.
#[doc(hidden)] pub fn resolve_custom_action_ids(actions: &[crate::el::CustomA11yAction]) -> Vec<i32> {
    let mut ids = Vec::with_capacity(actions.len());
    for action in actions {
        let mut id = hash_custom_action_id(&action.id);
        while ids.contains(&id) {
            id = id.wrapping_add(1);
        }
        ids.push(id);
    }
    ids
}

/// Populates `El::a11y_action` custom actions on an actionable AccessKit node.
#[doc(hidden)] pub fn push_custom_actions(handlers: Option<&crate::el::Handlers>, node: &mut rune_a11y::Node) {
    let Some(actions) = handlers.and_then(|h| h.custom_a11y_actions.as_deref()).filter(|a| !a.is_empty()) else { return };
    let ids = resolve_custom_action_ids(actions);
    node.add_action(Ak::CustomAction);
    node.set_custom_actions(
        actions.iter().zip(ids)
            .map(|(a, id)| rune_a11y::CustomAction { id, description: a.label.clone() })
            .collect::<Vec<_>>(),
    );
}

/// One scroll "item" in points: about a line of body text.
const LINE: f64 = 40.0;

/// Clamps a finite scroll offset to a non-negative `f64`, folding `-0.0` to `0.0`.
#[inline]
#[doc(hidden)] pub fn clamp_scroll_offset(v: f64) -> f64 {
    if v <= 0.0 { 0.0 } else { v }
}

/// Checks `fence` against the runtime's active accessibility tree without mutating state.
///
/// Fences strictly on active tree generation (`reset_revision..=current`, not deactivated or reset
/// pending) and node presence in `sent`, so incremental label, value, caret, bounds, or scroll
/// updates within the same generation never drop valid screen-reader actions.
#[doc(hidden)] pub fn check_action_fence(
    view: SemanticView<'_>,
    target: AkId,
    fence: SemanticActionFence,
) -> Result<(), SemanticActionRejection> {
    let SemanticActionFence::Generation(requested) = fence else {
        return Ok(());
    };
    let Some(active_tree) = view.a11y() else {
        return Err(SemanticActionRejection::InactiveTree);
    };
    if active_tree.is_full_pending() || tree::view_changed(view) {
        return Err(SemanticActionRejection::ResetPending);
    }
    let current = active_tree.revision();
    if current.is_none() {
        return Err(SemanticActionRejection::InactiveTree);
    }
    if requested.is_none() || requested < active_tree.reset_revision() || requested > current {
        return Err(SemanticActionRejection::StaleRevision { requested, current });
    }
    if target == ROOT || !active_tree.contains_sent(target) {
        return Err(SemanticActionRejection::NodeUnmounted { target });
    }
    Ok(())
}

/// Re-verifies a queued accessibility action right before running it during frame drain so an
/// intervening deactivation, reactivation, or node unmount/replacement/occlusion drops it cleanly.
/// Logs rejected actions when `RUNE_A11Y_LOG` is enabled.
#[doc(hidden)] pub fn verify_queued_fence(view: SemanticView<'_>, queued: QueuedActionFence) -> bool {
    let reason = match check_action_fence(view, queued.target, queued.fence) {
        Err(reason) => Some(reason),
        Ok(()) => match view.index_of_id(queued.node_id) {
            Some(i) if view.allowed(i) && !view.subtree_exiting(i) => None,
            _ => Some(SemanticActionRejection::NodeUnmounted { target: queued.target }),
        },
    };
    if let Some(reason) = reason {
        if super::log() {
            eprintln!("rune: a11y drain: dropped action on {:?} ({reason:?})", queued.target);
        }
        return false;
    }
    true
}

/// Queues what `request` asks for its frame (unfenced), if it names an element that can do it.
/// Returns whether it queued anything (the host then draws a frame).
#[doc(hidden)] pub fn action(host: &mut SemanticHost<'_>, request: &ActionRequest) -> bool {
    action_fenced(host, request, SemanticActionFence::Unfenced).is_ok()
}

/// Queues `request` for the next frame after verifying `fence` and live element eligibility.
/// Rejects stale-generation, unmounted, replaced, reset, or unsupported requests cleanly
/// before mutating state.
#[doc(hidden)] pub fn action_fenced(
    host: &mut SemanticHost<'_>,
    request: &ActionRequest,
    fence: SemanticActionFence,
) -> Result<(), SemanticActionRejection> {
    let view = host.view();
    check_action_fence(view, request.target_node, fence)?;
    if request.target_node == ROOT {
        return Err(SemanticActionRejection::NodeUnmounted { target: request.target_node });
    }
    let (id, sub) = split_id(request.target_node);
    let Some(i) = view.index_of_id(id) else {
        return Err(SemanticActionRejection::NodeUnmounted { target: request.target_node });
    };
    if !view.allowed(i) || view.subtree_exiting(i) {
        return Err(SemanticActionRejection::NodeUnmounted { target: request.target_node });
    }
    let queued_fence = QueuedActionFence {
        target: request.target_node,
        node_id: id,
        fence,
    };
    let nodes = view.nodes();
    let n = &nodes[i];
    // `El::a11y_actions` owns every default action; `El::a11y_action` custom actions still run below.
    if sub == 0
        && request.action != Ak::CustomAction
        && n.a11y.more.as_deref().is_some_and(|m| m.proxy.actions.is_some())
    {
        let ok = request.target_tree == rune_a11y::TreeId::ROOT
            && explicit_a11y_allowed(view, i, request.action)
            && queue_delegate_to(host, i, request.action, Some(id), queued_fence);
        return if ok { Ok(()) } else { Err(SemanticActionRejection::Unsupported) };
    }
    let path = n.path.clone();
    let link = sub_link(sub);
    let handlers = n.handlers.get();
    let enabled = !view.node_disabled(i);
    let pressable = !view.node_press_disabled(i) && handlers.is_some_and(|h| h.on_press.is_some());
    let secondary = enabled && (handlers.is_some_and(|h| h.on_secondary_press.is_some()) || view.has_image_menu(i));
    let read_only = view.is_node_read_only(i);
    let (input, has_access) = (
        enabled && n.input.is_some(),
        enabled && n.input.as_ref().is_some_and(|inp| inp.access.is_some()),
    );
    let editable = has_access && !read_only;
    // How far each axis can actually travel; a scroll view with nothing to move offers no
    // action for that axis (see `node::build_node`, which advertises `ScrollLeft`/`ScrollRight`
    // only for an overflowing horizontal axis).
    let scroll_axes = view.scroll_state(n.id).map(|st| (st.max, st.x.max));
    let (expanded, steps, sets_value, scrolls) = (
        n.a11y.expanded,
        enabled && n.focus.step.is_some(),
        enabled && n.focus.set_value.is_some(),
        enabled && n.scroll.is_some(),
    );
    let focusable = view.can_focus(i);
    match (request.action, link) {
        (Ak::Click, Some(k)) if enabled => host.queue_a11y_link(path.to_string(), k, queued_fence),
        (Ak::ShowContextMenu, Some(k)) if enabled => {
            let Some((_, r)) = view.link_boxes_for(i, k, view.drawn_box(i)).into_iter().next() else {
                return Err(SemanticActionRejection::Unsupported);
            };
            let ev = view.pointer_event(i, r[0], r[3]).with_mouse();
            host.queue_a11y_link_secondary(path.to_string(), k, ev, queued_fence);
        }
        (Ak::Focus, Some(k)) if focusable => host.queue_a11y(path.to_string(), A11yAct::Focus(Some(k)), queued_fence),
        (Ak::Click, None) if pressable => host.queue_a11y_press(path.to_string(), queued_fence),
        (Ak::Click, None) if input => host.queue_a11y(path.to_string(), A11yAct::Focus(None), queued_fence),
        (Ak::Focus, None) if focusable => host.queue_a11y(path.to_string(), A11yAct::Focus(None), queued_fence),
        (Ak::Expand | Ak::Collapse, None) if enabled && pressable && expanded.is_some() => {
            if expanded == Some(request.action == Ak::Collapse) {
                host.queue_a11y_press(path.to_string(), queued_fence);
            } else {
                return Err(SemanticActionRejection::Unsupported);
            }
        }
        (Ak::ShowContextMenu, None) if secondary => {
            let r = view.drawn_box(i);
            let ev = view.pointer_event(i, r[0], r[3]).with_mouse();
            host.queue_a11y_secondary_press(path.to_string(), ev, queued_fence);
        }
        (Ak::CustomAction, None) if enabled => {
            let Some(ActionData::CustomAction(target_id)) = request.data else {
                return Err(SemanticActionRejection::Unsupported);
            };
            let Some(actions) = handlers.and_then(|h| h.custom_a11y_actions.as_deref()) else {
                return Err(SemanticActionRejection::Unsupported);
            };
            let ids = resolve_custom_action_ids(actions);
            let Some(pos) = ids.iter().position(|&aid| aid == target_id) else {
                return Err(SemanticActionRejection::Unsupported);
            };
            let action_id = actions[pos].id.clone();
            host.queue_a11y(path.to_string(), A11yAct::CustomAction(action_id), queued_fence);
        }
        (Ak::CustomAction, _) => return Err(SemanticActionRejection::Unsupported),
        (Ak::Increment, None) if steps => host.queue_a11y(path.to_string(), A11yAct::Step(1), queued_fence),
        (Ak::Decrement, None) if steps => host.queue_a11y(path.to_string(), A11yAct::Step(-1), queued_fence),
        (Ak::SetValue, None) if editable && matches!(request.data, Some(ActionData::Value(_))) => {
            let Some(ActionData::Value(v)) = &request.data else {
                return Err(SemanticActionRejection::Unsupported);
            };
            host.queue_a11y(path.to_string(), A11yAct::SetValue(rune_core::zeroize::Zeroizing::new(v.to_string())), queued_fence);
        }
        // A range control with `on_set_value` takes the target value directly, clamped to its range.
        (Ak::SetValue, None) if sets_value => {
            let Some(ActionData::NumericValue(target)) = request.data else {
                return Err(SemanticActionRejection::Unsupported);
            };
            if !target.is_finite() { return Err(SemanticActionRejection::Unsupported); }
            let clamped = match n.a11y.more.as_deref().and_then(|m| m.range) {
                Some(r) => {
                    let Some((min, max)) = r.usable_bounds() else {
                        return Err(SemanticActionRejection::Unsupported);
                    };
                    target.clamp(min, max)
                }
                None => target,
            };
            host.queue_a11y(path.to_string(), A11yAct::SetNumericValue(clamped), queued_fence);
        }
        // A slider with only `on_step` and a stated step takes a number as that many steps from
        // its last built value; any earlier queued steps on the same element are replaced so
        // repeated SetValue requests before a frame do not add up.
        (Ak::SetValue, None) if steps => {
            let Some(ActionData::NumericValue(target)) = request.data else {
                return Err(SemanticActionRejection::Unsupported);
            };
            if !target.is_finite() { return Err(SemanticActionRejection::Unsupported); }
            let Some(delta) = n.a11y.more.as_deref().and_then(|m| m.range).and_then(|r| {
                let step = r.usable_step()?;
                let target = target.clamp(r.min, r.max);
                Some(((target - r.value) / step).round().clamp(i32::MIN as f64, i32::MAX as f64) as i32)
            }) else { return Err(SemanticActionRejection::Unsupported) };
            let had_steps = host.clear_a11y_steps(&path);
            if delta == 0 {
                return if had_steps { Ok(()) } else { Err(SemanticActionRejection::Unsupported) };
            }
            host.queue_a11y(path.to_string(), A11yAct::Step(delta), queued_fence);
        }
        (Ak::ReplaceSelectedText, None) if editable => match &request.data {
            Some(ActionData::Value(v)) => host.queue_a11y(path.to_string(), A11yAct::Replace(rune_core::zeroize::Zeroizing::new(v.to_string())), queued_fence),
            _ => return Err(SemanticActionRejection::Unsupported),
        },
        (Ak::SetValue | Ak::ReplaceSelectedText, None) if has_access && read_only => {
            return Err(SemanticActionRejection::Unsupported);
        }
        (Ak::SetTextSelection, None) if has_access && !n.is_secure() => {
            let Some(ActionData::SetTextSelection(sel)) = &request.data else {
                return Err(SemanticActionRejection::Unsupported);
            };
            // A field past its runs: bytes of its value, on the field itself (`text::text_nodes`).
            if let Some(input) = n.input.as_deref()
                && split_id(sel.anchor.node) == (id, 0)
                && split_id(sel.focus.node) == (id, 0)
            {
                let Some((a, b)) = crate::runtime::hooks::a11y_field_select_bytes(
                    input, sel.anchor.character_index, sel.focus.character_index,
                ) else { return Err(SemanticActionRejection::Unsupported); };
                host.queue_a11y(path.to_string(), A11yAct::Select(a, b), queued_fence);
                return Ok(());
            }
            let Some((_, lines)) = text::node_lines_local(view, i) else {
                return Err(SemanticActionRejection::Unsupported);
            };
            let byte = |p: rune_a11y::TextPosition| {
                let (pid, line) = split_id(p.node);
                if pid != id || line == 0 || line >= tree::LINK_BASE { return None; }
                text::byte_at(&lines, line as usize - 1, p.character_index)
            };
            let (Some(a), Some(b)) = (byte(sel.anchor), byte(sel.focus)) else {
                return Err(SemanticActionRejection::Unsupported);
            };
            host.queue_a11y(path.to_string(), A11yAct::Select(a, b), queued_fence);
        }
        (Ak::SetTextSelection, None) if enabled && !n.is_secure() && view.is_caret_browsing_node(n) => {
            let Some(ActionData::SetTextSelection(sel)) = &request.data else {
                return Err(SemanticActionRejection::Unsupported);
            };
            let resolve = |p: rune_a11y::TextPosition| -> Option<(String, usize)> {
                let (pid, line) = split_id(p.node);
                if line == 0 || line >= tree::LINK_BASE { return None; }
                let ti = view.index_of_id(pid)?;
                if !view.caret_browsing_contains(i, ti) { return None; }
                let (_, lines) = text::node_lines_local(view, ti)?;
                let byte = text::byte_at(&lines, line as usize - 1, p.character_index)?;
                Some((nodes[ti].path.to_string(), byte))
            };
            let (Some((anchor_path, anchor)), Some((focus_path, focus))) = (resolve(sel.anchor), resolve(sel.focus)) else {
                return Err(SemanticActionRejection::Unsupported);
            };
            host.queue_a11y(
                path.to_string(),
                A11yAct::SelectText(Box::new(SelectTextAct {
                    anchor_path: anchor_path.into_boxed_str(),
                    anchor,
                    focus_path: focus_path.into_boxed_str(),
                    focus,
                })),
                queued_fence,
            );
        }
        (Ak::ScrollIntoView, _) => host.queue_a11y(path.to_string(), A11yAct::ScrollIntoView, queued_fence),
        (Ak::ScrollUp | Ak::ScrollDown | Ak::ScrollLeft | Ak::ScrollRight, None) if scrolls => {
            let pages = !matches!(request.data, Some(ActionData::ScrollUnit(ScrollUnit::Item)));
            let (x, y) = match request.action {
                Ak::ScrollUp => (0, -1),
                Ak::ScrollDown => (0, 1),
                Ak::ScrollLeft => (-1, 0),
                _ => (1, 0),
            };
            // Only an axis that can actually scroll takes the action.
            let can_scroll = scroll_axes.is_some_and(|(ymax, xmax)| if y != 0 { ymax > 0.0 } else { xmax > 0.0 });
            if !can_scroll { return Err(SemanticActionRejection::Unsupported); }
            host.queue_a11y(path.to_string(), A11yAct::Scroll { x, y, pages }, queued_fence);
        }
        (Ak::SetScrollOffset, None) if scrolls => match request.data {
            Some(ActionData::SetScrollOffset(p)) if p.x.is_finite() && p.y.is_finite() => {
                host.queue_a11y(
                    path.to_string(),
                    A11yAct::ScrollTo {
                        x: clamp_scroll_offset(p.x),
                        y: clamp_scroll_offset(p.y),
                        set_x: true,
                        set_y: true,
                    },
                    queued_fence,
                )
            }
            _ => return Err(SemanticActionRejection::Unsupported),
        },
        _ if sub == 0 => {
            return if queue_delegate_to(host, i, request.action, None, queued_fence) {
                Ok(())
            } else {
                Err(SemanticActionRejection::Unsupported)
            };
        }
        _ => return Err(SemanticActionRejection::Unsupported),
    }
    Ok(())
}

/// Queues a per-axis scroll-offset update (`None` leaves that axis untouched at its live runtime
/// offset, matching Windows UIA `IScrollProvider::SetScrollPercent` with `-1.0`), checking the
/// same staleness fence and node eligibility as [`action_fenced`].
#[cfg_attr(not(any(all(feature = "accessibility", target_os = "windows"), any(test, feature = "test-helpers"))), allow(dead_code))]
#[doc(hidden)] pub fn set_scroll_offset_fenced(
    host: &mut SemanticHost<'_>,
    target_tree: rune_a11y::TreeId,
    target_node: AkId,
    x: Option<f64>,
    y: Option<f64>,
    fence: SemanticActionFence,
) -> Result<(), SemanticActionRejection> {
    let view = host.view();
    check_action_fence(view, target_node, fence)?;
    if target_node == ROOT {
        return Err(SemanticActionRejection::NodeUnmounted { target: target_node });
    }
    let (id, sub) = split_id(target_node);
    if sub != 0 || target_tree != rune_a11y::TreeId::ROOT {
        return Err(SemanticActionRejection::Unsupported);
    }
    let Some(i) = view.index_of_id(id) else {
        return Err(SemanticActionRejection::NodeUnmounted { target: target_node });
    };
    if !view.allowed(i) || view.subtree_exiting(i) {
        return Err(SemanticActionRejection::NodeUnmounted { target: target_node });
    }
    let n = &view.nodes()[i];
    if n.a11y.more.as_deref().is_some_and(|m| m.proxy.actions.is_some()) {
        return Err(SemanticActionRejection::Unsupported);
    }
    if view.node_disabled(i) || n.scroll.is_none() {
        return Err(SemanticActionRejection::Unsupported);
    }
    if (x.is_none() && y.is_none()) || !x.is_none_or(f64::is_finite) || !y.is_none_or(f64::is_finite) {
        return Err(SemanticActionRejection::Unsupported);
    }
    let scroll_axes = view.scroll_state(n.id).map(|st| (st.max, st.x.max));
    if x.is_some() && y.is_none() && (!n.scroll_axes.x() || !scroll_axes.is_some_and(|(_, xmax)| xmax > 0.0)) {
        return Err(SemanticActionRejection::Unsupported);
    }
    if y.is_some() && x.is_none() && (!n.scroll_axes.y() || !scroll_axes.is_some_and(|(ymax, _)| ymax > 0.0)) {
        return Err(SemanticActionRejection::Unsupported);
    }
    let path = n.path.clone();
    let queued_fence = QueuedActionFence {
        target: target_node,
        node_id: id,
        fence,
    };
    host.queue_a11y(
        path.to_string(),
        A11yAct::ScrollTo {
            x: x.map_or(0.0, clamp_scroll_offset),
            y: y.map_or(0.0, clamp_scroll_offset),
            set_x: x.is_some(),
            set_y: y.is_some(),
        },
        queued_fence,
    );
    Ok(())
}

/// Nearest live, enabled, allowed strict ancestor of `i` with `El::on_a11y_action`.
#[doc(hidden)] pub fn action_ancestor(view: SemanticView<'_>, i: usize) -> Option<usize> {
    let nodes = view.nodes();
    std::iter::successors(nodes[i].parent(), |&j| nodes[j].parent())
        .take_while(|&j| view.allowed(j) && !view.subtree_exiting(j))
        .find(|&j| {
            let n = &nodes[j];
            !n.a11y.disabled && n.handlers.get().is_some_and(|h| h.on_a11y_action.is_some())
        })
}

fn explicit_a11y_allowed(view: SemanticView<'_>, i: usize, action: Ak) -> bool {
    let n = &view.nodes()[i];
    !tree::view_changed(view) && !n.inert() && !view.node_disabled(i) && node::in_tree(view, i)
        && n.a11y.more.as_deref().and_then(|m| m.proxy.actions)
            .is_some_and(|bits| EXPLICIT.into_iter().zip(bits).any(|(a, on)| a == action && on))
}

#[cfg_attr(not(any(target_arch = "wasm32", any(test, feature = "test-helpers"))), allow(dead_code))]
#[doc(hidden)] pub fn queue_delegate(host: &mut SemanticHost<'_>, i: usize, action: Ak) -> bool {
    let node_id = host.view().nodes()[i].id;
    let fence = QueuedActionFence {
        target: element_id(node_id),
        node_id,
        fence: SemanticActionFence::Unfenced,
    };
    queue_delegate_to(host, i, action, None, fence)
}

/// Queues a delegated accessibility action for node `i` if it is enabled, allowed, not
/// exiting, and has a live enabled ancestor with `El::on_a11y_action`.
fn queue_delegate_to(
    host: &mut SemanticHost<'_>,
    i: usize,
    action: Ak,
    proxy: Option<rune_motion::NodeId>,
    fence: QueuedActionFence,
) -> bool {
    let view = host.view();
    if !view.allowed(i) || view.subtree_exiting(i) {
        return false;
    }
    let n = &view.nodes()[i];
    if n.a11y.disabled || action_ancestor(view, i).is_none() {
        return false;
    }
    let path = n.path.clone();
    let target_key: Box<str> = n.key.as_deref().unwrap_or(path.as_str()).into();
    host.queue_a11y(path.to_string(), A11yAct::Delegate(Box::new(DelegateAct { target_key, action, proxy })), fence);
    true
}

/// Asks what an assistive client would of the element (or inline link) whose key is `key`,
/// for tests: it runs at the next frame, through the same handlers pointer and keyboard
/// input reach. False when nothing keyed so supports `action`.
#[doc(hidden)] pub fn accessibility_action(
    host: &mut SemanticHost<'_>,
    key: &str,
    ak: Ak,
    data: Option<ActionData>,
) -> bool {
    let snapshot = tree::accessibility_tree(host.view());
    let Some(target_node) = snapshot.nodes.iter().find(|(_, n)| n.author_id() == Some(key)).map(|(id, _)| *id) else {
        return false;
    };
    action(host, &ActionRequest { action: ak, target_tree: rune_a11y::TreeId::ROOT, target_node, data })
}

/// Runs a queued accessibility action in its frame.
#[doc(hidden)] pub fn run(
    host: &mut SemanticHost<'_>,
    app: &mut dyn AppDriver,
    path: String,
    act: A11yAct,
    tx: &mut Tx,
) -> bool {
    match act {
        A11yAct::Focus(link) => {
            host.log_event(|| format!("a11y focus {path}"));
            match link {
                Some(k) => host.set_focus_link(app, path, k),
                None => host.set_focus(app, Some(path), true),
            }
            true
        }
        A11yAct::Step(delta) => {
            let f = {
                let view = host.view();
                view.node_index(&path).and_then(|i| view.nodes()[i].focus.step.clone())
            };
            let Some(f) = f else { return false };
            host.log_event(|| format!("a11y step {delta} {path}"));
            f(app.states(), delta, tx);
            true
        }
        A11yAct::SetNumericValue(value) => {
            let f = {
                let view = host.view();
                view.node_index(&path).and_then(|i| view.nodes()[i].focus.set_value.clone())
            };
            let Some(f) = f else { return false };
            host.log_event(|| format!("a11y set_value {value} {path}"));
            f(app.states(), value, tx);
            true
        }
        A11yAct::SetValue(value) => crate::runtime::hooks::a11y_edit_set_value(host, app, path, value, tx),
        A11yAct::Replace(value) => crate::runtime::hooks::a11y_edit_replace(host, app, path, value, tx),
        A11yAct::Select(a, b) => crate::runtime::hooks::a11y_edit_select(host, app, path, a, b, tx),
        A11yAct::SelectText(sel) => {
            let SelectTextAct { anchor_path, anchor, focus_path, focus } = *sel;
            host.set_caret_browse_selection(app, &path, anchor_path.into_string(), anchor, focus_path.into_string(), focus)
        }
        A11yAct::ScrollIntoView => {
            tx.scroll_into_view(path);
            true
        }
        A11yAct::Scroll { x, y, pages } => {
            if x == 0 && y == 0 { return false; }
            let view = host.view();
            let Some(i) = view.node_index(&path) else { return false };
            let n = &view.nodes()[i];
            let axes = n.scroll_axes;
            let Some(st) = view.scroll_state(n.id) else { return false };
            let (dx, dy) = if pages { (f64::from(n.local.w) * 0.9, f64::from(n.local.h) * 0.9) } else { (LINE, LINE) };
            let delta_x = if x != 0 {
                if !axes.x() { return false; }
                let d = st.x.toward(-dx * f64::from(x));
                if !d.is_finite() { return false; }
                Some(d)
            } else {
                None
            };
            let delta_y = if y != 0 {
                if !axes.y() { return false; }
                let d = dy * f64::from(y);
                if !d.is_finite() { return false; }
                Some(d)
            } else {
                None
            };
            if delta_x.is_none() && delta_y.is_none() { return false; }
            tx.scroll_by_f64(path, delta_x, delta_y);
            true
        }
        A11yAct::ScrollTo { x, y, set_x, set_y } => {
            if (!set_x && !set_y) || (set_x && !x.is_finite()) || (set_y && !y.is_finite()) {
                return false;
            }
            match (set_x, set_y) {
                (true, true) => tx.scroll_to_instant_f64(path, clamp_scroll_offset(x), clamp_scroll_offset(y)),
                (true, false) => {
                    if !host.view().node_index(&path).is_some_and(|i| host.view().nodes()[i].scroll_axes.x()) {
                        return false;
                    }
                    tx.scroll_to_x_f64(path, clamp_scroll_offset(x));
                }
                (false, true) => {
                    if !host.view().node_index(&path).is_some_and(|i| host.view().nodes()[i].scroll_axes.y()) {
                        return false;
                    }
                    tx.scroll_to_y_f64(path, clamp_scroll_offset(y));
                }
                (false, false) => return false,
            }
            true
        }
        A11yAct::Delegate(del) => {
            let DelegateAct { target_key, action, proxy } = *del;
            let handlers = {
                let view = host.view();
                let nodes = view.nodes();
                let Some(i) = view.node_index(&path) else { return false };
                if !view.allowed(i) || nodes[i].a11y.disabled { return false; }
                if let Some(id) = proxy
                    && (nodes[i].id != id || !explicit_a11y_allowed(view, i, action))
                { return false; }
                std::iter::successors(nodes[i].parent(), |&j| nodes[j].parent())
                    .take_while(|&j| view.allowed(j) && !view.subtree_exiting(j))
                    .filter_map(|j| {
                        let n = &nodes[j];
                        (!n.a11y.disabled).then(|| n.handlers.get().and_then(|h| h.on_a11y_action.clone())).flatten()
                    })
                    .collect::<Vec<_>>()
            };
            if handlers.is_empty() { return false; }
            host.log_event(|| format!("a11y delegate {action:?} {target_key}"));
            handlers.into_iter().any(|f| Tx::took(f(app.states(), &target_key, action, tx), tx))
        }
        A11yAct::CustomAction(action_id) => {
            let handler = {
                let view = host.view();
                let Some(i) = view.node_index(&path) else { return false };
                if !view.allowed(i) || view.node_disabled(i) || view.subtree_exiting(i) { return false; }
                let Some(h) = view.nodes()[i]
                    .handlers
                    .get()
                    .and_then(|h| h.custom_a11y_actions.as_deref())
                    .and_then(|list| list.iter().find(|a| a.id == action_id))
                    .map(|a| a.handler.clone())
                else {
                    return false;
                };
                h
            };
            host.log_event(|| format!("a11y custom_action {action_id} {path}"));
            handler(app.states(), tx);
            true
        }
    }
}

#[doc(hidden)] pub fn edit_set_value(
    host: &mut SemanticHost<'_>,
    app: &mut dyn AppDriver,
    path: String,
    value: rune_core::zeroize::Zeroizing<String>,
    tx: &mut Tx,
) -> bool {
    if host.view().node_index(&path).is_some_and(|i| host.view().is_node_read_only(i)) { return false; }
    edit(host, app, path, tx, crate::InputCause::Replace, move |e| {
        let len = e.text.len();
        e.set_selection(0, len);
        e.paste(&value)
    })
}

#[doc(hidden)] pub fn edit_replace(
    host: &mut SemanticHost<'_>,
    app: &mut dyn AppDriver,
    path: String,
    value: rune_core::zeroize::Zeroizing<String>,
    tx: &mut Tx,
) -> bool {
    if host.view().node_index(&path).is_some_and(|i| host.view().is_node_read_only(i)) { return false; }
    edit(host, app, path, tx, crate::InputCause::Replace, move |e| e.paste(&value))
}

#[doc(hidden)] pub fn field_select_bytes_impl(input: &crate::el::InputSpec, anchor: usize, focus: usize) -> (usize, usize) {
    if input.edit.has_display_transforms() {
        let disp = input.edit.display_plain();
        let at = |b: usize| disp.floor_char_boundary(b.min(disp.len()));
        (at(anchor), at(focus))
    } else {
        let at = |b: usize| input.edit.display_index(input.edit.text.floor_char_boundary(b.min(input.edit.text.len())));
        (at(anchor), at(focus))
    }
}

#[doc(hidden)] pub fn edit_select(
    host: &mut SemanticHost<'_>,
    app: &mut dyn AppDriver,
    path: String,
    a: usize,
    b: usize,
    tx: &mut Tx,
) -> bool {
    edit(host, app, path, tx, crate::InputCause::Other, move |e| {
        let (a, b) = (e.model_index(a), e.model_index(b));
        e.set_selection(a, b);
        crate::edit::EditOutcome::default()
    })
}

/// Focuses field `path` (as a reader focuses it first) and edits it through its editor, so
/// its change and submit handlers run as for typing.
fn edit(
    host: &mut SemanticHost<'_>,
    app: &mut dyn AppDriver,
    path: String,
    tx: &mut Tx,
    cause: crate::InputCause,
    f: impl FnOnce(&mut crate::edit::TextEdit) -> crate::edit::EditOutcome,
) -> bool {
    let access = {
        let view = host.view();
        view.node_index(&path).and_then(|i| view.nodes()[i].input.as_deref()?.access.clone())
    };
    if access.is_some_and(|f| f(app.states()).is_none()) { return false; }
    if host.view().focus_path() != Some(path.as_str()) { host.set_focus(app, Some(path.clone()), true); }
    host.log_event(|| format!("a11y edit {path}"));
    host.with_focused(app, cause, f, tx)
}
