//! First-party Android TalkBack [`Adapter`] owning [`crate::A11yTree`] and [`NodeIdMap`].

#![cfg_attr(all(target_os = "android", feature = "android"), allow(unsafe_code))]
#![cfg_attr(not(all(target_os = "android", feature = "android")), forbid(unsafe_code))]
#![deny(unsafe_op_in_unsafe_fn)]

#[cfg(all(target_os = "android", feature = "android"))]
use core::ptr;

#[cfg(all(target_os = "android", feature = "android"))]
use rune_core::android_ffi::{JNIEnv, jint, jobject, jvalue};

use crate::geometry::Point;
use crate::long_text::{drawn_state, long_text, long_text_selection};
use crate::model::{Node, NodeId, TreeId, TreeInfo, TreeUpdate, UpdateKind};
use crate::roles::{
    Action, ActionData, ActionHandler, ActionRequest, ActivationHandler, Orientation, Role,
    ScrollUnit, TextSelection,
};
use crate::tree::{A11yTree, BridgeChangeHandler, NodeRef, NoopChangeHandler, SharedA11yTree};

use super::action::{PlatformAction, PlatformActionInner};
use super::changes::{
    ChangeScratch, enqueue_focus_event_if_applicable, enqueue_window_content_changed, update_tree,
    with_change_handler,
};
use super::event::{QueuedEvent, QueuedEvents};
#[cfg(all(target_os = "android", feature = "android"))]
use super::jni_ext::{Jni, get_package_name, jbool};
use super::node::NodeWrapper;
#[cfg(all(target_os = "android", feature = "android"))]
use super::node::add_action;
use super::text_nav::{traverse_long_text, traverse_text_runs};
#[cfg(all(target_os = "android", feature = "android"))]
use super::util::{FOCUS_ACCESSIBILITY, FOCUS_INPUT};
use super::util::{
    ACTION_ACCESSIBILITY_FOCUS, ACTION_CLEAR_ACCESSIBILITY_FOCUS, ACTION_CLICK, ACTION_FOCUS,
    ACTION_SCROLL_BACKWARD, ACTION_SCROLL_FORWARD, EVENT_VIEW_ACCESSIBILITY_FOCUS_CLEARED,
    EVENT_VIEW_ACCESSIBILITY_FOCUSED, EVENT_VIEW_CLICKED, EVENT_VIEW_HOVER_ENTER,
    EVENT_VIEW_HOVER_EXIT, HOST_VIEW_ID, MOTION_ACTION_HOVER_ENTER, MOTION_ACTION_HOVER_EXIT,
    MOTION_ACTION_HOVER_MOVE, NodeIdMap, android_filter as filter, is_android_exposed,
};

const PLACEHOLDER_ROOT_ID: NodeId = NodeId(0);

struct ActivationHandlerRef<'a, H: ?Sized>(&'a mut H);
impl<H: ActivationHandler + ?Sized> ActivationHandler for ActivationHandlerRef<'_, H> {
    fn request_initial_tree(&mut self) -> Option<TreeUpdate> { self.0.request_initial_tree() }
}

struct ActionHandlerRef<'a, H: ?Sized>(&'a mut H);
impl<H: ActionHandler + ?Sized> ActionHandler for ActionHandlerRef<'_, H> {
    fn do_action(&mut self, request: ActionRequest) { self.0.do_action(request); }
}

trait SelectionFactory {
    fn build(&mut self, node: &NodeRef<'_>) -> Option<TextSelection>;
}
struct SelectionOnce<F, Extra>(Option<F>, Option<Extra>);
impl<F: FnOnce(&NodeRef<'_>) -> Option<(TextSelection, Extra)>, Extra> SelectionFactory
    for SelectionOnce<F, Extra>
{
    fn build(&mut self, node: &NodeRef<'_>) -> Option<TextSelection> {
        let (selection, extra) = self.0.take().unwrap()(node)?;
        self.1 = Some(extra);
        Some(selection)
    }
}

fn exposed_node<'a>(tree: &'a A11yTree, node_id: NodeId) -> Option<NodeRef<'a>> {
    let node = tree.node_by_id(node_id)?;
    is_android_exposed(&node).then_some(node)
}

fn exposed_node_for_virtual_view<'a>(
    tree: &'a A11yTree,
    node_id_map: &NodeIdMap,
    virtual_view_id: i32,
) -> Option<NodeRef<'a>> {
    if virtual_view_id == HOST_VIEW_ID {
        return Some(tree.root());
    }
    let node_id = node_id_map.get(virtual_view_id)?;
    exposed_node(tree, node_id)
}

#[derive(Debug, Default)]
enum State {
    #[default]
    Inactive,
    Placeholder(SharedA11yTree),
    Active(SharedA11yTree),
}

impl State {
    #[inline(never)]
    fn get_or_init_tree(&mut self, activation_handler: &mut dyn ActivationHandler) -> SharedA11yTree {
        if matches!(self, Self::Inactive) {
            *self = match activation_handler.request_initial_tree() {
                Some(initial_state) => {
                    Self::Active(SharedA11yTree::new(A11yTree::new(initial_state, true)))
                }
                None => {
                    let placeholder_update = TreeUpdate {
                        nodes: vec![(PLACEHOLDER_ROOT_ID, Node::new(Role::Window))],
                        tree: Some(TreeInfo::new(PLACEHOLDER_ROOT_ID)),
                        tree_id: TreeId::ROOT,
                        focus: PLACEHOLDER_ROOT_ID,
                        kind: UpdateKind::Full,
                    };
                    Self::Placeholder(SharedA11yTree::new(A11yTree::new(placeholder_update, true)))
                }
            };
        }
        match self {
            Self::Placeholder(tree) | Self::Active(tree) => tree.clone(),
            Self::Inactive => unreachable!("state initialized above"),
        }
    }

    fn active_shared(&self) -> Option<&SharedA11yTree> {
        match self {
            Self::Active(tree) => Some(tree),
            Self::Inactive | Self::Placeholder(_) => None,
        }
    }
}

/// First-party Android accessibility adapter bridging [`A11yTree`] to Android's
/// `AccessibilityNodeProvider` directly over raw `rune_core::android_ffi`.
#[derive(Debug, Default)]
pub struct Adapter {
    node_id_map: NodeIdMap,
    change_scratch: ChangeScratch,
    state: State,
    accessibility_focus: Option<i32>,
    hover_target: Option<i32>,
}

impl Adapter {
    /// Returns a handle to the active canonical [`SharedA11yTree`], if any.
    #[inline]
    pub fn active_tree(&self) -> Option<&SharedA11yTree> {
        self.state.active_shared()
    }

    /// Resolves the active tree [`NodeId`] mapped to `virtual_view_id` in `O(1)` time without
    /// touching JNI.
    #[inline]
    pub fn node_id_for_virtual_view(&self, virtual_view_id: i32) -> Option<NodeId> {
let tree = self.state.active_shared()?.read();
        Some(exposed_node_for_virtual_view(&tree, &self.node_id_map, virtual_view_id)?.id())
    }

    /// Resolves the Android virtual view ID currently mapped to `node_id`, if any.
    #[inline]
    pub fn virtual_view_id_for_node(&self, node_id: NodeId) -> Option<i32> {
let tree = self.state.active_shared()?.read();
        let node = exposed_node(&tree, node_id)?;
        if node.is_root() {
            return Some(HOST_VIEW_ID);
        }
        self.node_id_map.get_java_id(node_id)
    }

    /// Returns the active-descendant-resolved focused [`NodeId`] in the active tree, if any.
    #[inline]
    pub fn focus_node_id(&self) -> Option<NodeId> {
        Some(self.state.active_shared()?.read().focus_in_tree().id())
    }

    /// Applies an incremental or full [`TreeUpdate`] if the adapter has been activated by an
    /// assistive client, returning any Android [`QueuedEvents`] to raise on the UI thread.
    #[inline]
    pub fn update_if_active(&mut self, update_factory: impl FnOnce() -> TreeUpdate) -> Option<QueuedEvents> {
        let mut factory = Some(update_factory);
        self.update_if_active_inner(&mut || factory.take().unwrap()())
    }

    #[inline(never)]
    fn update_if_active_inner(&mut self, update_factory: &mut dyn FnMut() -> TreeUpdate) -> Option<QueuedEvents> {
        let mut events = Vec::new();
        match &mut self.state {
            State::Inactive => return None,
            State::Placeholder(_) => {
                let update = update_factory();
                update.tree.as_ref()?;
                self.node_id_map.clear();
                let tree = A11yTree::new(update, true);
                enqueue_window_content_changed(&mut events);
                if let Some(focus) = tree.focus() {
                    enqueue_focus_event_if_applicable(&mut events, &mut self.node_id_map, &focus);
                }
                self.state = State::Active(SharedA11yTree::new(tree));
            }
            State::Active(shared) => {
                let mut tree = shared.write();
                update_tree(
                    &mut events,
                    &mut self.node_id_map,
                    &mut self.change_scratch,
                    &mut self.accessibility_focus,
                    &mut self.hover_target,
                    &mut tree,
                    update_factory(),
                );
            }
        }
        (!events.is_empty()).then_some(QueuedEvents(events))
    }

    /// Commits a full tree build directly onto `shared`, adopting `shared` in `O(1)` on
    /// `Placeholder -> Active` or diffing in place when already `Active`.
    pub fn commit_shared_full(
        &mut self,
        shared: &mut SharedA11yTree,
        apply_reset: &mut dyn FnMut(&mut A11yTree),
        apply_diff: &mut dyn FnMut(&mut A11yTree, &mut dyn BridgeChangeHandler),
    ) -> Option<QueuedEvents> {
        let mut events = Vec::new();
        match &mut self.state {
            State::Inactive => {
                apply_reset(&mut shared.write());
                return None;
            }
            State::Placeholder(_) => {
                self.node_id_map.clear();
                {
                    let mut tree = shared.write();
                    apply_reset(&mut tree);
                    tree.set_host_focused(true);
                }
                enqueue_window_content_changed(&mut events);
                if let Some(focus) = shared.read().focus() {
                    enqueue_focus_event_if_applicable(&mut events, &mut self.node_id_map, &focus);
                }
                self.state = State::Active(shared.clone());
            }
            State::Active(active) => {
                if !active.ptr_eq(shared) {
                    *shared = active.clone();
                }
                let mut tree = active.write();
                with_change_handler(
                    &mut events,
                    &mut self.node_id_map,
                    &mut self.change_scratch,
                    &mut self.accessibility_focus,
                    &mut self.hover_target,
                    &mut tree,
                    apply_diff,
                );
            }
        }
        (!events.is_empty()).then_some(QueuedEvents(events))
    }

    /// Commits an incremental, scroll-only, or focus-only transaction directly onto `shared`.
    pub fn commit_shared_delta(
        &mut self,
        shared: &mut SharedA11yTree,
        apply: &mut dyn FnMut(&mut A11yTree, &mut dyn BridgeChangeHandler),
    ) -> Option<QueuedEvents> {
        let mut events = Vec::new();
        match &mut self.state {
            State::Inactive | State::Placeholder(_) => {
                apply(&mut shared.write(), &mut NoopChangeHandler);
                return None;
            }
            State::Active(active) => {
                if !active.ptr_eq(shared) {
                    *shared = active.clone();
                }
                let mut tree = active.write();
                with_change_handler(
                    &mut events,
                    &mut self.node_id_map,
                    &mut self.change_scratch,
                    &mut self.accessibility_focus,
                    &mut self.hover_target,
                    &mut tree,
                    apply,
                );
            }
        }
        (!events.is_empty()).then_some(QueuedEvents(events))
    }

    /// Builds an `android.view.accessibility.AccessibilityNodeInfo` for `virtual_view_id`, or
    /// returns null if no matching node exists or a JNI call fails (clearing any Java exception).
    ///
    /// # Safety
    /// `env` must be null or a valid UI-thread `JNIEnv*`, and `host` must be null or a live
    /// `android.view.View` reference valid for this JNI call.
    #[cfg(all(target_os = "android", feature = "android"))]
    #[inline]
    pub unsafe fn create_accessibility_node_info<H: ActivationHandler + ?Sized>(
        &mut self,
        activation_handler: &mut H,
        env: *mut JNIEnv,
        host: jobject,
        virtual_view_id: jint,
    ) -> jobject {
        if env.is_null() || host.is_null() {
            return ptr::null_mut();
        }
        // SAFETY: caller guarantees `env` is a valid UI-thread `JNIEnv*`.
        let Some(jni) = (unsafe { Jni::from_raw(env) }) else {
            return ptr::null_mut();
        };
        self.create_accessibility_node_info_inner(&mut ActivationHandlerRef(activation_handler), jni, host, virtual_view_id)
    }

    #[cfg(all(target_os = "android", feature = "android"))]
    #[inline(never)]
    fn create_accessibility_node_info_inner(&mut self, activation_handler: &mut dyn ActivationHandler, jni: Jni<'_>, host: jobject, virtual_view_id: jint) -> jobject {
        let snapshot = {
            let shared = self.state.get_or_init_tree(activation_handler);
            let tree = shared.read();
            let Some(node) =
                exposed_node_for_virtual_view(&tree, &self.node_id_map, virtual_view_id)
            else {
                return ptr::null_mut();
            };
            NodeWrapper(&node).snapshot_node_info(&mut self.node_id_map)
        };

        let Some(cls) = jni.find_class(c"android/view/accessibility/AccessibilityNodeInfo") else {
            return ptr::null_mut();
        };
        let Some(info) = jni.call_static_obj(
            cls.raw(),
            c"obtain",
            c"(Landroid/view/View;I)Landroid/view/accessibility/AccessibilityNodeInfo;",
            &[jvalue { l: host }, jvalue { i: virtual_view_id }],
        ) else {
            return ptr::null_mut();
        };
        if info.is_null() { return ptr::null_mut(); }
        let Some(pkg) = get_package_name(jni, host) else { return ptr::null_mut(); };
        if !jni.call_void(info.raw(), c"setPackageName", c"(Ljava/lang/CharSequence;)V", &[jvalue { l: pkg.raw() }]) {
            return ptr::null_mut();
        }
        if !snapshot.populate_jni(jni, host, info.raw()) {
            return ptr::null_mut();
        }
        let is_a11y_focused = self.accessibility_focus == Some(virtual_view_id);
        if !jni.call_void(info.raw(), c"setAccessibilityFocused", c"(Z)V", &[jvalue { z: jbool(is_a11y_focused) }]) {
            return ptr::null_mut();
        }
        let focus_action = if is_a11y_focused { ACTION_CLEAR_ACCESSIBILITY_FOCUS } else { ACTION_ACCESSIBILITY_FOCUS };
        if !add_action(jni, info.raw(), focus_action) { return ptr::null_mut(); }
        info.into_raw()
    }

    /// Builds an `AccessibilityNodeInfo` for the node holding `focus_type` (`FOCUS_INPUT` or
    /// `FOCUS_ACCESSIBILITY`), or returns null.
    ///
    /// # Safety
    /// `env` must be null or a valid UI-thread `JNIEnv*`, and `host` must be null or a live
    /// `android.view.View` reference valid for this JNI call.
    #[cfg(all(target_os = "android", feature = "android"))]
    #[inline]
    pub unsafe fn find_focus<H: ActivationHandler + ?Sized>(
        &mut self,
        activation_handler: &mut H,
        env: *mut JNIEnv,
        host: jobject,
        focus_type: jint,
    ) -> jobject {
        let Some(virtual_view_id) = self.find_focus_virtual_view_id(&mut ActivationHandlerRef(activation_handler), focus_type) else {
            return ptr::null_mut();
        };
        // SAFETY: caller upholds `env` and `host` invariants.
        unsafe { self.create_accessibility_node_info(activation_handler, env, host, virtual_view_id) }
    }

    #[cfg(all(target_os = "android", feature = "android"))]
    #[inline(never)]
    fn find_focus_virtual_view_id(&mut self, activation_handler: &mut dyn ActivationHandler, focus_type: jint) -> Option<jint> {
        match focus_type {
            FOCUS_INPUT => {
                let shared = self.state.get_or_init_tree(activation_handler);
                let tree = shared.read();
                let focus_id = tree.focus_in_tree().id();
                let node = exposed_node(&tree, focus_id)?;
                Some(self.node_id_map.get_or_create_java_id(&node))
            }
            FOCUS_ACCESSIBILITY => {
                let id = self.accessibility_focus?;
                let shared = self.state.get_or_init_tree(activation_handler);
                let tree = shared.read();
                exposed_node_for_virtual_view(&tree, &self.node_id_map, id)?;
                Some(id)
            }
            _ => None,
        }
    }

    fn perform_simple_action(
        &mut self,
        action_handler: &mut dyn ActionHandler,
        virtual_view_id: i32,
        action: i32,
    ) -> Option<QueuedEvents> {
let shared = self.state.active_shared()?.clone();
        let tree = shared.read();
        if action == ACTION_CLEAR_ACCESSIBILITY_FOCUS {
            let valid = self.accessibility_focus == Some(virtual_view_id)
                || exposed_node_for_virtual_view(&tree, &self.node_id_map, virtual_view_id)
                    .is_some();
            if !valid {
                return None;
            }
            if self.accessibility_focus == Some(virtual_view_id) {
                self.accessibility_focus = None;
            }
            return Some(QueuedEvents(vec![
                QueuedEvent::InvalidateHost,
                QueuedEvent::Simple {
                    virtual_view_id,
                    event_type: EVENT_VIEW_ACCESSIBILITY_FOCUS_CLEARED,
                },
            ]));
        }
        let node = exposed_node_for_virtual_view(&tree, &self.node_id_map, virtual_view_id)?;
        let (target_node, target_tree) = tree.locate_node(node.id())?;
        let mut events = Vec::new();
        let request = match action {
            ACTION_CLICK => ActionRequest {
                action: if node.is_focusable(&filter)
                    && !node.is_focused()
                    && !node.is_clickable(&filter)
                {
                    Action::Focus
                } else {
                    Action::Click
                },
                target_tree,
                target_node,
                data: None,
            },
            ACTION_FOCUS => ActionRequest {
                action: Action::Focus,
                target_tree,
                target_node,
                data: None,
            },
            ACTION_SCROLL_BACKWARD | ACTION_SCROLL_FORWARD => {
                let backward = action == ACTION_SCROLL_BACKWARD;
                let is_range_control =
                    node.supports_increment(&filter) || node.supports_decrement(&filter);
                let resolved = if is_range_control {
                    if backward { Action::Decrement } else { Action::Increment }
                } else if let Some(orientation) = node.orientation() {
                    match orientation {
                        Orientation::Horizontal => {
                            if backward { Action::ScrollLeft } else { Action::ScrollRight }
                        }
                        Orientation::Vertical => {
                            if backward { Action::ScrollUp } else { Action::ScrollDown }
                        }
                    }
                } else if backward {
                    if node.supports_action(Action::ScrollUp, &filter) {
                        Action::ScrollUp
                    } else {
                        Action::ScrollLeft
                    }
                } else if node.supports_action(Action::ScrollDown, &filter) {
                    Action::ScrollDown
                } else {
                    Action::ScrollRight
                };
                ActionRequest {
                    action: resolved,
                    target_tree,
                    target_node,
                    data: (!is_range_control).then_some(ActionData::ScrollUnit(ScrollUnit::Page)),
                }
            }
            ACTION_ACCESSIBILITY_FOCUS => {
                self.accessibility_focus = Some(virtual_view_id);
                events.push(QueuedEvent::InvalidateHost);
                events.push(QueuedEvent::Simple {
                    virtual_view_id,
                    event_type: EVENT_VIEW_ACCESSIBILITY_FOCUSED,
                });
                return Some(QueuedEvents(events));
            }
            _ => return None,
        };
        drop(tree);
        action_handler.do_action(request);
        if action == ACTION_CLICK {
            events.push(QueuedEvent::Simple {
                virtual_view_id,
                event_type: EVENT_VIEW_CLICKED,
            });
        }
        Some(QueuedEvents(events))
    }

    fn set_text(
        &mut self,
        action_handler: &mut dyn ActionHandler,
        virtual_view_id: i32,
        value: &str,
    ) -> Option<QueuedEvents> {
        let shared = self.state.active_shared()?.clone();
        let tree = shared.read();
        let node = exposed_node_for_virtual_view(&tree, &self.node_id_map, virtual_view_id)?;
        if !NodeWrapper(&node).supports_set_text() {
            return None;
        }
        let (target_node, target_tree) = tree.locate_node(node.id())?;
        drop(tree);
        action_handler.do_action(ActionRequest {
            action: Action::SetValue,
            target_tree,
            target_node,
            data: Some(ActionData::Value(Box::from(value))),
        });
        Some(QueuedEvents(Vec::new()))
    }

    fn set_progress(
        &mut self,
        action_handler: &mut dyn ActionHandler,
        virtual_view_id: i32,
        value: f32,
    ) -> Option<QueuedEvents> {
        let shared = self.state.active_shared()?.clone();
        let tree = shared.read();
        let target = self.node_id_map.get(virtual_view_id)?;
        let node = exposed_node(&tree, target)?;
        let (target_node, target_tree) = tree.locate_node(target)?;
        if !node.supports_action(Action::SetValue, &filter) || node.numeric_value().is_none() {
            return None;
        }
        drop(tree);
        action_handler.do_action(ActionRequest {
            action: Action::SetValue,
            target_tree,
            target_node,
            data: Some(ActionData::NumericValue(f64::from(value))),
        });
        Some(QueuedEvents(Vec::new()))
    }

    #[inline]
    fn set_text_selection_common<F, Extra>(
        &mut self,
        action_handler: &mut dyn ActionHandler,
        events: &mut Vec<QueuedEvent>,
        virtual_view_id: i32,
        selection_factory: F,
    ) -> Option<Extra>
    where
        F: FnOnce(&NodeRef<'_>) -> Option<(TextSelection, Extra)>,
    {
        let mut state = SelectionOnce(Some(selection_factory), None);
        self.set_text_selection_inner(action_handler, events, virtual_view_id, &mut state)?;
        state.1
    }

    #[inline(never)]
    fn set_text_selection_inner(&mut self, action_handler: &mut dyn ActionHandler, events: &mut Vec<QueuedEvent>, virtual_view_id: i32, selection_factory: &mut dyn SelectionFactory) -> Option<()> {
        let shared = self.state.active_shared()?.clone();
        let mut tree = shared.write();
        let (node_id, tree_id, focus_id, selection, new_node) = {
            let node = exposed_node_for_virtual_view(&tree, &self.node_id_map, virtual_view_id)?;
            let (node_id, tree_id) = tree.locate_node(node.id())?;
            let focus_id = tree.focus_id_in_tree();
            // TalkBack expects text selection updates immediately, so we apply an optimistic update
            // only when the node actually supports `SetTextSelection`.
            if !node.supports_action(Action::SetTextSelection, &filter) {
                return None;
            }
            let selection = selection_factory.build(&node)?;
            let mut updated = node.data().clone();
            updated.set_text_selection(selection);
            (node_id, tree_id, focus_id, selection, updated)
        };
        let update = TreeUpdate {
            nodes: vec![(node_id, new_node)],
            tree: None,
            tree_id,
            focus: focus_id,
            kind: UpdateKind::Incremental,
        };
        update_tree(
            events,
            &mut self.node_id_map,
            &mut self.change_scratch,
            &mut self.accessibility_focus,
            &mut self.hover_target,
            &mut tree,
            update,
        );
        drop(tree);
        action_handler.do_action(ActionRequest {
            action: Action::SetTextSelection,
            target_tree: tree_id,
            target_node: node_id,
            data: Some(ActionData::SetTextSelection(selection)),
        });
        Some(())
    }

    fn set_text_selection(
        &mut self,
        action_handler: &mut dyn ActionHandler,
        virtual_view_id: i32,
        anchor: i32,
        focus: i32,
    ) -> Option<QueuedEvents> {
        let anchor_idx = usize::try_from(anchor).ok()?;
        let focus_idx = usize::try_from(focus).ok()?;
        let mut events = Vec::new();
        self.set_text_selection_common(action_handler, &mut events, virtual_view_id, |node| {
            if node.supports_text_ranges() {
                let a = node.text_position_from_global_utf16_index(anchor_idx)?;
                let f = node.text_position_from_global_utf16_index(focus_idx)?;
                return Some((TextSelection { anchor: a.to_raw(), focus: f.to_raw() }, ()));
            }
            let (lt, _) = long_text(node)?;
            let drawn = drawn_state(node, lt);
            let a = lt.from_utf16_with(anchor_idx, drawn.content_key);
            let f = lt.from_utf16_with(focus_idx, drawn.content_key);
            Some((long_text_selection(node.id(), a, f), ()))
        })?;
        Some(QueuedEvents(events))
    }

    fn collapse_text_selection(
        &mut self,
        action_handler: &mut dyn ActionHandler,
        virtual_view_id: i32,
    ) -> Option<QueuedEvents> {
        let mut events = Vec::new();
        self.set_text_selection_common(action_handler, &mut events, virtual_view_id, |node| {
            if node.supports_text_ranges() {
                let pos = node.text_selection_focus()?.to_raw();
                return Some((TextSelection { anchor: pos, focus: pos }, ()));
            }
            let (lt, sel) = long_text(node)?;
            let pos = lt.clamp(sel.focus.character_index);
            Some((long_text_selection(node.id(), pos, pos), ()))
        })?;
        Some(QueuedEvents(events))
    }

    fn traverse_text(
        &mut self,
        action_handler: &mut dyn ActionHandler,
        virtual_view_id: i32,
        granularity: i32,
        forward: bool,
        extend_selection: bool,
    ) -> Option<QueuedEvents> {
        let mut events = Vec::new();
        let (segment_start, segment_end) =
            self.set_text_selection_common(action_handler, &mut events, virtual_view_id, |node| {
                if node.supports_text_ranges() {
                    traverse_text_runs(node, granularity, forward, extend_selection)
                } else {
                    traverse_long_text(node, granularity, forward, extend_selection)
                }
            })?;
        events.push(QueuedEvent::TextTraversed {
            virtual_view_id,
            granularity,
            forward,
            segment_start: segment_start.min(i32::MAX as usize) as i32,
            segment_end: segment_end.min(i32::MAX as usize) as i32,
        });
        Some(QueuedEvents(events))
    }

    /// Performs `action` on `virtual_view_id`, returning queued Android events if handled.
    #[inline]
    pub fn perform_action<H: ActionHandler + ?Sized>(&mut self, action_handler: &mut H, virtual_view_id: i32, action: &PlatformAction) -> Option<QueuedEvents> {
        self.perform_action_inner(&mut ActionHandlerRef(action_handler), virtual_view_id, action)
    }

    #[inline(never)]
    fn perform_action_inner(&mut self, action_handler: &mut dyn ActionHandler, virtual_view_id: i32, action: &PlatformAction) -> Option<QueuedEvents> {
        match &action.0 {
            PlatformActionInner::Simple { action } => {
                self.perform_simple_action(action_handler, virtual_view_id, *action)
            }
            PlatformActionInner::SetText { value } => {
                self.set_text(action_handler, virtual_view_id, value)
            }
            PlatformActionInner::SetTextSelection { anchor, focus } => {
                self.set_text_selection(action_handler, virtual_view_id, *anchor, *focus)
            }
            PlatformActionInner::CollapseTextSelection => {
                self.collapse_text_selection(action_handler, virtual_view_id)
            }
            PlatformActionInner::TraverseText {
                granularity,
                forward,
                extend_selection,
            } => self.traverse_text(
                action_handler,
                virtual_view_id,
                *granularity,
                *forward,
                *extend_selection,
            ),
            PlatformActionInner::SetProgress { value } => {
                self.set_progress(action_handler, virtual_view_id, *value)
            }
        }
    }

    fn virtual_view_at_point(
        &mut self,
        activation_handler: &mut dyn ActivationHandler,
        x: f32,
        y: f32,
    ) -> Option<i32> {
        let shared = self.state.get_or_init_tree(activation_handler);
        let tree = shared.read();
        let root = tree.root();
        let point = root.transform().inverse() * Point::new(f64::from(x), f64::from(y));
        let node = root.node_at_point(point, &filter)?;
        Some(self.node_id_map.get_or_create_java_id(&node))
    }

    /// Handles an Android explore-by-touch hover event (`ACTION_HOVER_ENTER`/`MOVE`/`EXIT`).
    #[inline]
    pub fn on_hover_event<H: ActivationHandler + ?Sized>(&mut self, activation_handler: &mut H, action: i32, x: f32, y: f32) -> Option<QueuedEvents> {
        self.on_hover_event_inner(&mut ActivationHandlerRef(activation_handler), action, x, y)
    }

    #[inline(never)]
    fn on_hover_event_inner(&mut self, activation_handler: &mut dyn ActivationHandler, action: i32, x: f32, y: f32) -> Option<QueuedEvents> {
        let mut events = Vec::new();
        match action {
            MOTION_ACTION_HOVER_ENTER | MOTION_ACTION_HOVER_MOVE => {
                let new_id = self.virtual_view_at_point(activation_handler, x, y);
                if self.hover_target != new_id {
                    if let Some(virtual_view_id) = new_id {
                        events.push(QueuedEvent::Simple {
                            virtual_view_id,
                            event_type: EVENT_VIEW_HOVER_ENTER,
                        });
                    }
                    if let Some(virtual_view_id) = self.hover_target {
                        events.push(QueuedEvent::Simple {
                            virtual_view_id,
                            event_type: EVENT_VIEW_HOVER_EXIT,
                        });
                    }
                    self.hover_target = new_id;
                }
            }
            MOTION_ACTION_HOVER_EXIT => {
                if let Some(virtual_view_id) = self.hover_target.take() {
                    events.push(QueuedEvent::Simple {
                        virtual_view_id,
                        event_type: EVENT_VIEW_HOVER_EXIT,
                    });
                }
            }
            _ => return None,
        }
        Some(QueuedEvents(events))
    }

    #[cfg(test)]
    pub(crate) fn mapped_node_count(&self) -> usize {
        self.node_id_map.len()
    }

    #[cfg(test)]
    pub(crate) fn register_virtual_view_for_test(&mut self, node_id: NodeId) -> i32 {
        self.node_id_map.get_or_create_for_id(node_id)
    }

    #[cfg(test)]
    #[inline]
    pub(crate) fn activate_for_test<H: ActivationHandler + ?Sized>(&mut self, handler: &mut H) {
        let _ = self.state.get_or_init_tree(&mut ActivationHandlerRef(handler));
    }

    #[cfg(test)]
    pub(crate) fn accessibility_focus_for_test(&self) -> Option<i32> {
        self.accessibility_focus
    }

    #[cfg(test)]
    pub(crate) fn hover_target_for_test(&self) -> Option<i32> {
        self.hover_target
    }
}