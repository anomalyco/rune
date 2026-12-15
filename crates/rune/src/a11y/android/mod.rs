//! Android accessibility (TalkBack) adapter, scroll pacing, per-role focusability rules, and
//! TalkBack semantics overlays (custom actions, collection positions, and pane titles).
//!
//! `focusable`, `semantics`, and `throttle` compile on every target so host unit tests exercise
//! the grouping policy, custom action ID mapping/routing, collection derivation, pane-title
//! tracking, and 100 ms scroll-pacing state machine without an Android emulator. The JNI bridge to
//! `accesskit_android::Adapter` compiles on `target_os = "android"` with `feature = "accessibility"`.

pub(crate) mod focusable;
#[cfg(test)]
mod focusable_tests;
pub(crate) mod semantics;
#[cfg(test)]
mod semantics_tests;
pub(crate) mod throttle;
#[cfg(test)]
mod throttle_tests;

#[cfg(all(feature = "accessibility", target_os = "android"))]
mod bridge {
    use std::time::Duration;

    use rune_a11y::{ActionHandler, ActionRequest, NodeId};
    use accesskit_android::jni::Env;
    use accesskit_android::jni::objects::JObject;
    use accesskit_android::jni::sys::{jfloat, jint};
    use accesskit_android::{PlatformAction, QueuedEvents};

    use crate::a11y::{AccessibilityLink, Actions, Activation};
    use crate::machine::{Attempt, Seq};
    use crate::runtime::RuntimeCore;
    use crate::time::Instant;

    use super::focusable::{AndroidTreeIndex, NodeQuery};
    use super::semantics::{FOCUS_ACCESSIBILITY, FOCUS_INPUT, PaneEvent};
    use super::throttle::{self, Effect, Event, State};

    const ACTION_FOCUS: jint = 1 << 0;
    const ACTION_ACCESSIBILITY_FOCUS: jint = 1 << 6;
    const ACTION_CLEAR_ACCESSIBILITY_FOCUS: jint = 1 << 7;

    /// Outcome of a frame or wake accessibility sync turn.
    pub(crate) struct SyncOutcome {
        /// Events that must be raised on the UI thread after releasing host borrows.
        pub(crate) events: Option<QueuedEvents>,
        /// Pane appearance/title/disappearance transitions to raise on API 28+ after releasing
        /// host borrows.
        pub(crate) pane_events: Vec<PaneEvent>,
        /// Delayed wake to schedule when scroll updates are held inside the 100 ms cooldown.
        pub(crate) wake_after: Option<(Attempt, Duration)>,
    }

    /// Per-view Android accessibility adapter bridging `AccessibilityLink`,
    /// `accesskit_android::Adapter`, per-role focusability and semantics indexing, and scroll
    /// pacing.
    pub(crate) struct Adapter {
        link: AccessibilityLink,
        activation: rune_a11y::ak_compat::CompatActivation<Activation>,
        actions: rune_a11y::ak_compat::CompatActions<Actions>,
        inner: accesskit_android::Adapter,
        index: AndroidTreeIndex,
        throttle: State,
        seq: Seq,
    }

    impl Adapter {
        pub(crate) fn new(wake: crate::Waker) -> Self {
            let link = AccessibilityLink::with_wake(wake);
            let activation = rune_a11y::ak_compat::CompatActivation(Activation(link.shared.clone()));
            let actions = rune_a11y::ak_compat::CompatActions(Actions(link.shared.clone()));
            Self {
                link,
                activation,
                actions,
                inner: accesskit_android::Adapter::default(),
                index: AndroidTreeIndex::default(),
                throttle: State::default(),
                seq: Seq::default(),
            }
        }

        /// Drains activation requests and actions queued by TalkBack into `rt`.
        pub(crate) fn receive(&mut self, rt: &mut RuntimeCore, name: &str) -> bool {
            self.link.receive(rt, name)
        }

        /// Runs scroll-paced tree synchronization at the end of a UI frame.
        pub(crate) fn sync_on_frame(&mut self, rt: &mut RuntimeCore, now: Instant) -> SyncOutcome {
            let scrolling = rt.a11y_scroll_active();
            self.apply_throttle(rt, Event::Frame { now, scrolling })
        }

        /// Runs a scheduled scroll-pacing wake for `attempt`.
        pub(crate) fn sync_on_wake(
            &mut self,
            rt: &mut RuntimeCore,
            attempt: Attempt,
            now: Instant,
        ) -> SyncOutcome {
            let scrolling = rt.a11y_scroll_active();
            self.apply_throttle(rt, Event::Wake { attempt, now, scrolling })
        }

        /// Drops any pending scroll-hold timer (on pause, surface detach, or shutdown).
        pub(crate) fn reset_throttle(&mut self) {
            drop(throttle::step(&mut self.seq, &mut self.throttle, Event::Reset));
        }

        fn apply_throttle(&mut self, rt: &mut RuntimeCore, event: Event) -> SyncOutcome {
            let mut outcome = SyncOutcome {
                events: None,
                pane_events: Vec::new(),
                wake_after: None,
            };
            for effect in throttle::step(&mut self.seq, &mut self.throttle, event) {
                match effect {
                    Effect::SyncNow => {
                        if let Some(update) = self.link.update(rt) {
                            outcome.pane_events = self.index.apply_update_and_pane_events(&update);
                            outcome.events = self.inner.update_if_active(|| rune_a11y::ak_compat::to_ak_tree_update(update));
                        }
                    }
                    Effect::WakeAfter { attempt, delay } => {
                        outcome.wake_after = Some((attempt, delay));
                    }
                }
            }
            outcome
        }

        /// Resolves the exact AccessKit [`NodeId`] mapped by `accesskit_android` for
        /// `virtual_view_id` via a side-effect-free `ACTION_FOCUS` probe on `self.inner`.
        fn resolve_exact_node_id(
            &mut self,
            env: &mut Env<'_>,
            virtual_view_id: jint,
        ) -> Option<NodeId> {
            struct NodeIdProbe(Option<NodeId>);
            impl rune_a11y::ak_compat::upstream::ActionHandler for NodeIdProbe {
                fn do_action(&mut self, request: rune_a11y::ak_compat::upstream::ActionRequest) {
                    self.0 = Some(rune_a11y::ak_compat::from_ak_node_id(request.target_node));
                }
            }
            let null = JObject::null();
            let probe_action = match PlatformAction::from_java(env, ACTION_FOCUS, &null) {
                Ok(action) => action?,
                Err(_) => {
                    if env.exception_check() {
                        env.exception_clear();
                    }
                    return None;
                }
            };
            let mut probe = NodeIdProbe(None);
            if let Some(events) =
                self.inner.perform_action(&mut probe, virtual_view_id, &probe_action)
            {
                drop(events);
            }
            probe.0
        }

        pub(crate) fn create_accessibility_node_info<'local>(
            &mut self,
            env: &mut Env<'local>,
            host: &JObject,
            virtual_view_id: jint,
        ) -> JObject<'local> {
            let info = match self.inner.create_accessibility_node_info(
                &mut self.activation,
                env,
                host,
                virtual_view_id,
            ) {
                Ok(info) => info,
                Err(_) => {
                    if env.exception_check() {
                        env.exception_clear();
                    }
                    return JObject::null();
                }
            };
            if !info.as_raw().is_null()
                && virtual_view_id >= 0
                && let Some(node_id) = self.resolve_exact_node_id(env, virtual_view_id)
            {
                self.index.bind_virtual_view(virtual_view_id, node_id);
            }
            info
        }

        pub(crate) fn find_focus<'local>(
            &mut self,
            env: &mut Env<'local>,
            host: &JObject,
            focus_type: jint,
        ) -> JObject<'local> {
            // The host root is passive on Android; do not report it as holding input focus
            // when no child control in Rune is focused.
            if focus_type == FOCUS_INPUT && self.index.focus_is_root() {
                return JObject::null();
            }
            let info = match self.inner.find_focus(&mut self.activation, env, host, focus_type) {
                Ok(info) => info,
                Err(_) => {
                    if env.exception_check() {
                        env.exception_clear();
                    }
                    return JObject::null();
                }
            };
            if !info.as_raw().is_null()
                && focus_type == FOCUS_ACCESSIBILITY
                && let Some(vvid) = self.index.accessibility_focus()
                && vvid >= 0
                && let Some(node_id) = self.resolve_exact_node_id(env, vvid)
            {
                self.index.bind_virtual_view(vvid, node_id);
            }
            info
        }

        pub(crate) fn perform_custom_action(
            &mut self,
            env: &mut Env<'_>,
            virtual_view_id: jint,
            action: jint,
        ) -> bool {
            let Some(node_id) = self.resolve_exact_node_id(env, virtual_view_id) else {
                return false;
            };
            if virtual_view_id >= 0 {
                self.index.bind_virtual_view(virtual_view_id, node_id);
            }
            let Some(request) = self.index.resolve_custom_action_for_node(node_id, action) else {
                return false;
            };
            self.actions.0.do_action(request);
            true
        }

        pub(crate) fn perform_action(
            &mut self,
            env: &mut Env<'_>,
            virtual_view_id: jint,
            raw_action: jint,
            action: &PlatformAction,
        ) -> Option<QueuedEvents> {
            let events = self.inner.perform_action(&mut self.actions, virtual_view_id, action)?;
            if raw_action == ACTION_ACCESSIBILITY_FOCUS {
                self.index.set_accessibility_focus(Some(virtual_view_id));
                if virtual_view_id >= 0
                    && let Some(node_id) = self.resolve_exact_node_id(env, virtual_view_id)
                {
                    self.index.bind_virtual_view(virtual_view_id, node_id);
                }
            } else if raw_action == ACTION_CLEAR_ACCESSIBILITY_FOCUS
                && self.index.accessibility_focus() == Some(virtual_view_id)
            {
                self.index.set_accessibility_focus(None);
            }
            Some(events)
        }

        pub(crate) fn on_hover_event(
            &mut self,
            action: jint,
            x: jfloat,
            y: jfloat,
        ) -> Option<QueuedEvents> {
            self.inner.on_hover_event(&mut self.activation, action, x, y)
        }

        pub(crate) fn node_semantics_json(
            &mut self,
            env: &mut Env<'_>,
            virtual_view_id: Option<jint>,
            focus_type: jint,
            query: &NodeQuery<'_>,
        ) -> Option<String> {
            if focus_type != FOCUS_INPUT {
                let effective_vvid = if focus_type == FOCUS_ACCESSIBILITY {
                    self.index.accessibility_focus()
                } else {
                    virtual_view_id
                };
                if let Some(vvid) = effective_vvid
                    && let Some(node_id) = self.resolve_exact_node_id(env, vvid)
                {
                    if vvid >= 0 {
                        self.index.bind_virtual_view(vvid, node_id);
                    }
                    return self.index.semantics_for_node(node_id).to_json();
                }
            }
            self.index
                .semantics_for_query(virtual_view_id, focus_type, query)
                .to_json()
        }
    }
}

#[cfg(all(feature = "accessibility", target_os = "android"))]
pub(crate) use bridge::{Adapter, SyncOutcome};

#[cfg_attr(
    not(any(all(target_os = "android", feature = "accessibility"), test)),
    allow(dead_code)
)]
pub(super) fn push_json_str(out: &mut String, s: &str) {
    use std::fmt::Write as _;
    out.push('"');
    for c in s.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\u{08}' => out.push_str("\\b"),
            '\u{0c}' => out.push_str("\\f"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if c < '\u{20}' => {
                write!(out, "\\u{:04x}", c as u32).ok();
            }
            c => out.push(c),
        }
    }
    out.push('"');
}
