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

    use accesskit::ActionHandler;
    use accesskit_android::jni::JNIEnv;
    use accesskit_android::jni::objects::JObject;
    use accesskit_android::jni::sys::{jfloat, jint};
    use accesskit_android::{PlatformAction, QueuedEvents};

    use crate::a11y::{AccessibilityLink, Actions, Activation};
    use crate::machine::{Attempt, Seq};
    use crate::runtime::RuntimeCore;
    use crate::time::Instant;

    use super::focusable::{AndroidTreeIndex, NodeQuery};
    use super::semantics::{FOCUS_INPUT, PaneEvent};
    use super::throttle::{self, Effect, Event, State};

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
        activation: Activation,
        actions: Actions,
        inner: accesskit_android::Adapter,
        index: AndroidTreeIndex,
        throttle: State,
        seq: Seq,
    }

    impl Adapter {
        pub(crate) fn new(wake: crate::Waker) -> Self {
            let link = AccessibilityLink::with_wake(wake);
            let activation = Activation(link.shared.clone());
            let actions = Actions(link.shared.clone());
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
                            outcome.events = self.inner.update_if_active(|| update);
                        }
                    }
                    Effect::WakeAfter { attempt, delay } => {
                        outcome.wake_after = Some((attempt, delay));
                    }
                }
            }
            outcome
        }

        pub(crate) fn create_accessibility_node_info<'local>(
            &mut self,
            env: &mut JNIEnv<'local>,
            host: &JObject,
            virtual_view_id: jint,
        ) -> JObject<'local> {
            self.inner.create_accessibility_node_info(
                &mut self.activation,
                env,
                host,
                virtual_view_id,
            )
        }

        pub(crate) fn find_focus<'local>(
            &mut self,
            env: &mut JNIEnv<'local>,
            host: &JObject,
            focus_type: jint,
        ) -> JObject<'local> {
            // The host root is passive on Android; do not report it as holding input focus
            // when no child control in Rune is focused.
            if focus_type == FOCUS_INPUT && self.index.focus_is_root() {
                return JObject::null();
            }
            self.inner.find_focus(&mut self.activation, env, host, focus_type)
        }

        pub(crate) fn perform_custom_action(
            &mut self,
            virtual_view_id: jint,
            action: jint,
        ) -> bool {
            let Some(request) = self.index.resolve_custom_action(virtual_view_id, action) else {
                return false;
            };
            self.actions.do_action(request);
            true
        }

        pub(crate) fn perform_action(
            &mut self,
            virtual_view_id: jint,
            raw_action: jint,
            action: &PlatformAction,
        ) -> Option<QueuedEvents> {
            let events = self.inner.perform_action(&mut self.actions, virtual_view_id, action)?;
            if raw_action == ACTION_ACCESSIBILITY_FOCUS {
                self.index.set_accessibility_focus(Some(virtual_view_id));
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
            virtual_view_id: Option<jint>,
            focus_type: jint,
            query: &NodeQuery<'_>,
        ) -> Option<String> {
            self.index
                .semantics_for_query(virtual_view_id, focus_type, query)
                .to_json()
        }
    }
}

#[cfg(all(feature = "accessibility", target_os = "android"))]
pub(crate) use bridge::{Adapter, SyncOutcome};
