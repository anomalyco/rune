//! What assistive technology asks of an element (AccessKit action requests), run through the
//! handlers a pointer or keyboard user reaches: a click presses it, an increment steps it as
//! an arrow key does, a new value goes through the field's editor and its change handler.
//!
//! Incoming requests can carry a [`SemanticActionFence`] (`NodeCurrent` or `Exact`) checked on
//! the runtime side at both intake and execution time so stale actions targeting unmounted,
//! replaced, reset, or re-revisioned nodes are rejected before mutating state.

use accesskit::{Action as Ak, ActionData, ActionRequest, NodeId as AkId, ScrollUnit};

use super::node;
use super::semantic::{QueuedActionFence, SemanticActionFence, SemanticActionRejection};
use super::text;
use super::tree::{self, ROOT, element_id, split_id, sub_link};
use crate::el::Tx;
use crate::runtime::AppDriver;
use crate::runtime::semantic::{SemanticHost, SemanticView};

/// Explicit element actions supported by `El::a11y_actions`.
pub(crate) const EXPLICIT: [Ak; 2] = [Ak::Click, Ak::Focus];

/// An action request resolved against the tree it named, run at the next frame.
pub(crate) enum A11yAct {
    /// Focus the element, or one of its text's links.
    Focus(Option<usize>),
    Step(i32),
    SetNumericValue(f64),
    SetValue(zeroize::Zeroizing<String>),
    Replace(zeroize::Zeroizing<String>),
    /// Anchor and focus, in the field's display bytes.
    Select(usize, usize),
    /// Caret-browsing selection across one or two mounted selectable texts.
    SelectText { anchor_path: String, anchor: usize, focus_path: String, focus: usize },
    ScrollIntoView,
    /// Pages (or, with `false`, lines) down and right.
    Scroll { x: i32, y: i32, pages: bool },
    ScrollTo(f32, f32),
    /// Delegate an unhandled element action to the nearest ancestor `El::on_a11y_action`.
    Delegate { target_key: String, action: Ak, proxy: Option<rune_motion::NodeId> },
    /// Run a custom accessibility action registered via `El::a11y_action`.
    CustomAction(String),
}

impl std::fmt::Debug for A11yAct {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Focus(link) => f.debug_tuple("Focus").field(link).finish(),
            Self::Step(delta) => f.debug_tuple("Step").field(delta).finish(),
            Self::SetNumericValue(value) => f.debug_tuple("SetNumericValue").field(value).finish(),
            Self::SetValue(_) => f.debug_tuple("SetValue").field(&"[redacted]").finish(),
            Self::Replace(_) => f.debug_tuple("Replace").field(&"[redacted]").finish(),
            Self::Select(a, b) => f.debug_tuple("Select").field(a).field(b).finish(),
            Self::SelectText { anchor_path, anchor, focus_path, focus } => f.debug_struct("SelectText").field("anchor_path", anchor_path).field("anchor", anchor).field("focus_path", focus_path).field("focus", focus).finish(),
            Self::ScrollIntoView => f.write_str("ScrollIntoView"),
            Self::Scroll { x, y, pages } => f.debug_struct("Scroll").field("x", x).field("y", y).field("pages", pages).finish(),
            Self::ScrollTo(x, y) => f.debug_tuple("ScrollTo").field(x).field(y).finish(),
            Self::Delegate { target_key, action, .. } => f.debug_struct("Delegate").field("target_key", target_key).field("action", action).finish(),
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
pub(crate) fn resolve_custom_action_ids(actions: &[crate::el::CustomA11yAction]) -> Vec<i32> {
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
pub(super) fn push_custom_actions(handlers: Option<&crate::el::Handlers>, node: &mut accesskit::Node) {
    let Some(actions) = handlers.and_then(|h| h.custom_a11y_actions.as_deref()).filter(|a| !a.is_empty()) else { return };
    let ids = resolve_custom_action_ids(actions);
    node.add_action(Ak::CustomAction);
    node.set_custom_actions(
        actions.iter().zip(ids)
            .map(|(a, id)| accesskit::CustomAction { id, description: a.label.clone() })
            .collect::<Vec<_>>(),
    );
}

/// One scroll "item" in points: about a line of body text.
const LINE: f32 = 40.0;

/// Checks `fence` against the runtime's active accessibility tree without mutating state.
pub(crate) fn check_action_fence(
    view: SemanticView<'_>,
    target: AkId,
    fence: SemanticActionFence,
) -> Result<(), SemanticActionRejection> {
    match fence {
        SemanticActionFence::Unfenced => Ok(()),
        SemanticActionFence::NodeCurrent(requested) => {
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
            if target == ROOT {
                return Err(SemanticActionRejection::NodeUnmounted { target });
            }
            let Some(node_revision) = active_tree.sent_revision(target) else {
                return Err(SemanticActionRejection::NodeUnmounted { target });
            };
            if node_revision > requested {
                return Err(SemanticActionRejection::NodeReRevisioned {
                    target,
                    requested,
                    node_revision,
                });
            }
            Ok(())
        }
        SemanticActionFence::Exact(requested) => {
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
            if requested.is_none() || requested != current {
                return Err(SemanticActionRejection::StaleRevision { requested, current });
            }
            if target == ROOT || active_tree.sent_revision(target).is_none() {
                return Err(SemanticActionRejection::NodeUnmounted { target });
            }
            let (id, _) = split_id(target);
            let Some(i) = view.index_of_id(id) else {
                return Err(SemanticActionRejection::NodeUnmounted { target });
            };
            if !view.allowed(i) || view.subtree_exiting(i) {
                return Err(SemanticActionRejection::NodeUnmounted { target });
            }
            if active_tree.has_unpublished_commit(view.commits(), view.live_text_gen()) {
                return Err(SemanticActionRejection::UnpublishedCommit { current });
            }
            Ok(())
        }
    }
}

/// Re-verifies a queued accessibility action right before running it during frame drain so an
/// intervening deactivation, reactivation, commit, or node replacement rejects it cleanly.
pub(crate) fn verify_queued_fence(view: SemanticView<'_>, queued: QueuedActionFence) -> bool {
    if check_action_fence(view, queued.target, queued.fence).is_err() {
        return false;
    }
    let Some(i) = view.index_of_id(queued.node_id) else {
        return false;
    };
    view.allowed(i) && !view.subtree_exiting(i)
}

/// Queues what `request` asks for its frame (unfenced), if it names an element that can do it.
/// Returns whether it queued anything (the host then draws a frame).
pub(crate) fn action(host: &mut SemanticHost<'_>, request: &ActionRequest) -> bool {
    action_fenced(host, request, SemanticActionFence::Unfenced).is_ok()
}

/// Queues `request` for the next frame after verifying `fence` and live element eligibility.
/// Rejects stale, unmounted, replaced, reset, re-revisioned, or unsupported requests cleanly
/// before mutating state.
pub(crate) fn action_fenced(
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
        let ok = request.target_tree == accesskit::TreeId::ROOT
            && explicit_a11y_allowed(view, i, request.action)
            && queue_delegate_to(host, i, request.action, Some(id), queued_fence);
        return if ok { Ok(()) } else { Err(SemanticActionRejection::Unsupported) };
    }
    let path = n.path.clone();
    let link = sub_link(sub);
    let handlers = n.handlers.get();
    let enabled = !view.node_disabled(i);
    let pressable = enabled && handlers.is_some_and(|h| h.on_press.is_some());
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
        (Ak::Click, Some(k)) if enabled => host.queue_a11y_link(path, k, queued_fence),
        (Ak::ShowContextMenu, Some(k)) if enabled => {
            let Some((_, r)) = view.link_boxes_for(i, k, view.drawn_box(i)).into_iter().next() else {
                return Err(SemanticActionRejection::Unsupported);
            };
            let ev = view.pointer_event(i, r[0], r[3]).with_mouse();
            host.queue_a11y_link_secondary(path, k, ev, queued_fence);
        }
        (Ak::Focus, Some(k)) if focusable => host.queue_a11y(path, A11yAct::Focus(Some(k)), queued_fence),
        (Ak::Click, None) if pressable => host.queue_a11y_press(path, queued_fence),
        (Ak::Click, None) if input => host.queue_a11y(path, A11yAct::Focus(None), queued_fence),
        (Ak::Focus, None) if focusable => host.queue_a11y(path, A11yAct::Focus(None), queued_fence),
        (Ak::Expand | Ak::Collapse, None) if pressable && expanded.is_some() => {
            if expanded == Some(request.action == Ak::Collapse) {
                host.queue_a11y_press(path, queued_fence);
            } else {
                return Err(SemanticActionRejection::Unsupported);
            }
        }
        (Ak::ShowContextMenu, None) if secondary => {
            let r = view.drawn_box(i);
            let ev = view.pointer_event(i, r[0], r[3]).with_mouse();
            host.queue_a11y_secondary_press(path, ev, queued_fence);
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
            host.queue_a11y(path, A11yAct::CustomAction(action_id), queued_fence);
        }
        (Ak::CustomAction, _) => return Err(SemanticActionRejection::Unsupported),
        (Ak::Increment, None) if steps => host.queue_a11y(path, A11yAct::Step(1), queued_fence),
        (Ak::Decrement, None) if steps => host.queue_a11y(path, A11yAct::Step(-1), queued_fence),
        (Ak::SetValue, None) if editable && matches!(request.data, Some(ActionData::Value(_))) => {
            let Some(ActionData::Value(v)) = &request.data else {
                return Err(SemanticActionRejection::Unsupported);
            };
            host.queue_a11y(path, A11yAct::SetValue(zeroize::Zeroizing::new(v.to_string())), queued_fence);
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
            host.queue_a11y(path, A11yAct::SetNumericValue(clamped), queued_fence);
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
            host.queue_a11y(path, A11yAct::Step(delta), queued_fence);
        }
        (Ak::ReplaceSelectedText, None) if editable => match &request.data {
            Some(ActionData::Value(v)) => host.queue_a11y(path, A11yAct::Replace(zeroize::Zeroizing::new(v.to_string())), queued_fence),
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
                let (a, b) = if input.edit.has_display_transforms() {
                    let disp = input.edit.display_plain();
                    let at = |b: usize| disp.floor_char_boundary(b.min(disp.len()));
                    (at(sel.anchor.character_index), at(sel.focus.character_index))
                } else {
                    let at = |b: usize| input.edit.display_index(input.edit.text.floor_char_boundary(b.min(input.edit.text.len())));
                    (at(sel.anchor.character_index), at(sel.focus.character_index))
                };
                host.queue_a11y(path, A11yAct::Select(a, b), queued_fence);
                return Ok(());
            }
            let Some((_, lines)) = text::node_lines(view, i) else {
                return Err(SemanticActionRejection::Unsupported);
            };
            let byte = |p: accesskit::TextPosition| {
                let (pid, line) = split_id(p.node);
                if pid != id || line == 0 || line >= tree::LINK_BASE { return None; }
                text::byte_at(&lines, line as usize - 1, p.character_index)
            };
            let (Some(a), Some(b)) = (byte(sel.anchor), byte(sel.focus)) else {
                return Err(SemanticActionRejection::Unsupported);
            };
            host.queue_a11y(path, A11yAct::Select(a, b), queued_fence);
        }
        (Ak::SetTextSelection, None) if enabled && !n.is_secure() && view.is_caret_browsing_node(n) => {
            let Some(ActionData::SetTextSelection(sel)) = &request.data else {
                return Err(SemanticActionRejection::Unsupported);
            };
            let resolve = |p: accesskit::TextPosition| -> Option<(String, usize)> {
                let (pid, line) = split_id(p.node);
                if line == 0 || line >= tree::LINK_BASE { return None; }
                let ti = view.index_of_id(pid)?;
                if !view.caret_browsing_contains(i, ti) { return None; }
                let (_, lines) = text::node_lines(view, ti)?;
                let byte = text::byte_at(&lines, line as usize - 1, p.character_index)?;
                Some((nodes[ti].path.clone(), byte))
            };
            let (Some((anchor_path, anchor)), Some((focus_path, focus))) = (resolve(sel.anchor), resolve(sel.focus)) else {
                return Err(SemanticActionRejection::Unsupported);
            };
            host.queue_a11y(path, A11yAct::SelectText { anchor_path, anchor, focus_path, focus }, queued_fence);
        }
        (Ak::ScrollIntoView, _) => host.queue_a11y(path, A11yAct::ScrollIntoView, queued_fence),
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
            host.queue_a11y(path, A11yAct::Scroll { x, y, pages }, queued_fence);
        }
        (Ak::SetScrollOffset, None) if scrolls => match request.data {
            Some(ActionData::SetScrollOffset(p)) => host.queue_a11y(path, A11yAct::ScrollTo(p.x as f32, p.y as f32), queued_fence),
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

/// Nearest live, enabled, allowed strict ancestor of `i` with `El::on_a11y_action`.
pub(crate) fn action_ancestor(view: SemanticView<'_>, i: usize) -> Option<usize> {
    let nodes = view.nodes();
    std::iter::successors(nodes[i].parent, |&j| nodes[j].parent)
        .take_while(|&j| view.allowed(j) && !view.subtree_exiting(j))
        .find(|&j| {
            let n = &nodes[j];
            !n.a11y.disabled && n.handlers.get().is_some_and(|h| h.on_a11y_action.is_some())
        })
}

fn explicit_a11y_allowed(view: SemanticView<'_>, i: usize, action: Ak) -> bool {
    let n = &view.nodes()[i];
    !tree::view_changed(view) && !n.inert && !view.node_disabled(i) && node::in_tree(view, i)
        && n.a11y.more.as_deref().and_then(|m| m.proxy.actions)
            .is_some_and(|bits| EXPLICIT.into_iter().zip(bits).any(|(a, on)| a == action && on))
}

#[cfg_attr(not(any(target_arch = "wasm32", test)), allow(dead_code))]
pub(crate) fn queue_delegate(host: &mut SemanticHost<'_>, i: usize, action: Ak) -> bool {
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
    let target_key = n.key.clone().unwrap_or_else(|| path.clone());
    host.queue_a11y(path, A11yAct::Delegate { target_key, action, proxy }, fence);
    true
}

/// Asks what an assistive client would of the element (or inline link) whose key is `key`,
/// for tests: it runs at the next frame, through the same handlers pointer and keyboard
/// input reach. False when nothing keyed so supports `action`.
pub(crate) fn accessibility_action(
    host: &mut SemanticHost<'_>,
    key: &str,
    ak: Ak,
    data: Option<ActionData>,
) -> bool {
    let snapshot = tree::accessibility_tree(host.view());
    let Some(target_node) = snapshot.nodes.iter().find(|(_, n)| n.author_id() == Some(key)).map(|(id, _)| *id) else {
        return false;
    };
    action(host, &ActionRequest { action: ak, target_tree: accesskit::TreeId::ROOT, target_node, data })
}

/// Runs a queued accessibility action in its frame.
pub(crate) fn run(
    host: &mut SemanticHost<'_>,
    app: &mut dyn AppDriver,
    path: String,
    act: A11yAct,
    tx: &mut Tx,
) -> bool {
    match act {
        A11yAct::Focus(link) => {
            host.log_event(|| format!("a11y focus {path}"));
            host.set_focus(app, Some(path), true);
            if let Some(k) = link { host.set_link_focus(k); }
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
        A11yAct::SetValue(value) => {
            if host.view().node_index(&path).is_some_and(|i| host.view().is_node_read_only(i)) { return false; }
            edit(host, app, path, tx, move |e| {
                let len = e.text.len();
                e.set_selection(0, len);
                e.paste(&value)
            })
        }
        A11yAct::Replace(value) => {
            if host.view().node_index(&path).is_some_and(|i| host.view().is_node_read_only(i)) { return false; }
            edit(host, app, path, tx, move |e| e.paste(&value))
        }
        A11yAct::Select(a, b) => edit(host, app, path, tx, move |e| {
            let (a, b) = (e.model_index(a), e.model_index(b));
            e.set_selection(a, b);
            crate::edit::EditOutcome::default()
        }),
        A11yAct::SelectText { anchor_path, anchor, focus_path, focus } => {
            host.set_caret_browse_selection(app, &path, anchor_path, anchor, focus_path, focus)
        }
        A11yAct::ScrollIntoView => {
            tx.scroll_into_view(path);
            true
        }
        A11yAct::Scroll { x, y, pages } => {
            let view = host.view();
            let Some(i) = view.node_index(&path) else { return false };
            let Some(st) = view.scroll_state(view.nodes()[i].id) else { return false };
            if pages && x == 0 {
                tx.scroll_page(path, y);
            } else {
                let r = view.drawn()[i];
                let (dx, dy) = if pages { (r[2] * 0.9, r[3] * 0.9) } else { (LINE, LINE) };
                let nx = (st.x.offset + st.x.toward(-f64::from(dx) * f64::from(x))) as f32;
                let ny = st.offset as f32 + dy * y as f32;
                tx.scroll_to_instant(path, nx, ny);
            }
            true
        }
        A11yAct::ScrollTo(x, y) => {
            tx.scroll_to_instant(path, x, y);
            true
        }
        A11yAct::Delegate { target_key, action, proxy } => {
            let handlers = {
                let view = host.view();
                let nodes = view.nodes();
                let Some(i) = view.node_index(&path) else { return false };
                if !view.allowed(i) || nodes[i].a11y.disabled { return false; }
                if let Some(id) = proxy
                    && (nodes[i].id != id || !explicit_a11y_allowed(view, i, action))
                { return false; }
                std::iter::successors(nodes[i].parent, |&j| nodes[j].parent)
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

/// Focuses field `path` (as a reader focuses it first) and edits it through its editor, so
/// its change and submit handlers run as for typing.
fn edit(
    host: &mut SemanticHost<'_>,
    app: &mut dyn AppDriver,
    path: String,
    tx: &mut Tx,
    f: impl FnOnce(&mut crate::edit::TextEdit) -> crate::edit::EditOutcome,
) -> bool {
    let access = {
        let view = host.view();
        view.node_index(&path)
            .and_then(|i| view.nodes()[i].input.as_deref())
            .and_then(|inp| inp.access.clone())
    };
    if access.is_some_and(|f| f(app.states()).is_none()) {
        return false;
    }
    if host.view().focus_path() != Some(path.as_str()) {
        host.set_focus(app, Some(path.clone()), true);
    }
    host.log_event(|| format!("a11y edit {path}"));
    host.with_focused(app, f, tx)
}
