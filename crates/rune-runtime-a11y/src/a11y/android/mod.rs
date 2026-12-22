//! Android accessibility (TalkBack) adapter, scroll pacing, per-role focusability rules, and
//! TalkBack semantics overlays (custom actions, collection positions, and pane titles).
//!
//! `focusable`, `semantics`, and `throttle` compile on every target so host unit tests exercise
//! the grouping policy, custom action ID mapping/routing, collection derivation, pane-title
//! tracking, and 100 ms scroll-pacing state machine without an Android emulator. The JNI bridge to
//! `rune_a11y::android::Adapter` compiles on `target_os = "android"` with `feature = "accessibility"`.

#[doc(hidden)] pub mod focusable;
#[doc(hidden)] pub mod semantics;
#[doc(hidden)] pub mod throttle;

#[cfg(all(feature = "accessibility", target_os = "android"))]
#[allow(unsafe_code)]
mod bridge {
    use std::ptr;
    use std::time::Duration;

    use rune_core::android_ffi::{JNIEnv, jfloat, jint, jobject};
    use rune_a11y::ActionHandler;
    use rune_a11y::android::{PlatformAction, QueuedEvents};

    use crate::a11y::{AccessibilityLink, Actions, Activation};
    use crate::machine::{Attempt, Seq};
    use crate::runtime::RuntimeCore;
    use crate::time::Instant;

    use super::focusable::{AndroidTreeIndex, NodeQuery};
    use super::semantics::{FOCUS_ACCESSIBILITY, FOCUS_INPUT, PaneEvent};
    use super::throttle::{self, Effect, Event, State};

    const ACTION_ACCESSIBILITY_FOCUS: jint = 1 << 6;
    const ACTION_CLEAR_ACCESSIBILITY_FOCUS: jint = 1 << 7;

    /// Outcome of a frame or wake accessibility sync turn.
    #[doc(hidden)] pub struct SyncOutcome {
        /// Events that must be raised on the UI thread after releasing host borrows.
        #[doc(hidden)] pub events: Option<QueuedEvents>,
        /// Pane appearance/title/disappearance transitions to raise on API 28+ after releasing
        /// host borrows.
        #[doc(hidden)] pub pane_events: Vec<PaneEvent>,
        /// Delayed wake to schedule when scroll updates are held inside the 100 ms cooldown.
        #[doc(hidden)] pub wake_after: Option<(Attempt, Duration)>,
    }

    /// Per-view Android accessibility adapter bridging `AccessibilityLink`,
    /// `rune_a11y::android::Adapter`, per-role focusability and semantics indexing, and scroll
    /// pacing.
    #[doc(hidden)] pub struct Adapter {
        #[doc(hidden)] pub link: AccessibilityLink,
        activation: Activation,
        actions: Actions,
        inner: rune_a11y::android::Adapter,
        #[doc(hidden)] pub index: AndroidTreeIndex,
        #[doc(hidden)] pub throttle: State,
        #[doc(hidden)] pub seq: Seq,
    }

    impl Adapter {
        #[doc(hidden)] pub fn new(wake: crate::Waker) -> Self {
            let link = AccessibilityLink::with_wake(wake);
            let activation = Activation(link.shared.clone());
            let actions = Actions(link.shared.clone());
            Self {
                link,
                activation,
                actions,
                inner: rune_a11y::android::Adapter::default(),
                index: AndroidTreeIndex::default(),
                throttle: State::default(),
                seq: Seq::default(),
            }
        }

        /// Drains activation requests and actions queued by TalkBack into `rt`.
        #[doc(hidden)] pub fn receive(&mut self, rt: &mut RuntimeCore, name: &str) -> bool {
            self.link.receive(rt, name)
        }

        /// Runs scroll-paced tree synchronization at the end of a UI frame.
        #[doc(hidden)] pub fn sync_on_frame(&mut self, rt: &mut RuntimeCore, now: Instant) -> SyncOutcome {
            let scrolling = rt.a11y_scroll_active();
            self.apply_throttle(rt, Event::Frame { now, scrolling })
        }

        /// Runs a scheduled scroll-pacing wake for `attempt`.
        #[doc(hidden)] pub fn sync_on_wake(
            &mut self,
            rt: &mut RuntimeCore,
            attempt: Attempt,
            now: Instant,
        ) -> SyncOutcome {
            let scrolling = rt.a11y_scroll_active();
            self.apply_throttle(rt, Event::Wake { attempt, now, scrolling })
        }

        /// Drops any pending scroll-hold timer (on pause, surface detach, or shutdown).
        #[doc(hidden)] pub fn reset_throttle(&mut self) {
            drop(throttle::step(&mut self.seq, &mut self.throttle, Event::Reset));
        }

        fn apply_throttle(&mut self, rt: &mut RuntimeCore, event: Event) -> SyncOutcome {
            let mut outcome = SyncOutcome {
                events: None,
                pane_events: Vec::new(),
                wake_after: None,
            };
            struct AndroidCommit<'a> {
                inner: &'a mut rune_a11y::android::Adapter,
                index: &'a mut AndroidTreeIndex,
                events: &'a mut Option<QueuedEvents>,
                pane_events: &'a mut Vec<PaneEvent>,
            }
            impl crate::a11y::tree::TreeCommitTarget for AndroidCommit<'_> {
                fn commit_full(
                    &mut self,
                    shared: &mut rune_a11y::SharedA11yTree,
                    apply_reset: &mut dyn FnMut(&mut rune_a11y::A11yTree),
                    apply_diff: &mut dyn FnMut(&mut rune_a11y::A11yTree, &mut dyn rune_a11y::BridgeChangeHandler),
                ) {
                    *self.events = self.inner.commit_shared_full(shared, apply_reset, apply_diff);
                    *self.pane_events = self.index.sync_shared_and_pane_events(shared.clone());
                }

                fn commit_delta(
                    &mut self,
                    shared: &mut rune_a11y::SharedA11yTree,
                    apply: &mut dyn FnMut(&mut rune_a11y::A11yTree, &mut dyn rune_a11y::BridgeChangeHandler),
                ) {
                    let mut delta = self.index.begin_delta(shared);
                    *self.events = self.inner.commit_shared_delta(shared, &mut |tree, inner| {
                        let mut tee = super::focusable::TeeChangeHandler::new(inner, &mut delta);
                        apply(tree, &mut tee);
                    });
                    *self.pane_events = self
                        .index
                        .sync_shared_delta_and_pane_events(shared.clone(), delta);
                }
            }
            for effect in throttle::step(&mut self.seq, &mut self.throttle, event) {
                match effect {
                    Effect::SyncNow => {
                        let mut commit = AndroidCommit {
                            inner: &mut self.inner,
                            index: &mut self.index,
                            events: &mut outcome.events,
                            pane_events: &mut outcome.pane_events,
                        };
                        let _ = self.link.sync_in_place(rt, &mut commit);
                    }
                    Effect::WakeAfter { attempt, delay } => {
                        outcome.wake_after = Some((attempt, delay));
                    }
                }
            }
            outcome
        }

        /// Builds an `AccessibilityNodeInfo` for `virtual_view_id`.
        ///
        /// # Safety
        /// `env` must be a valid UI-thread `JNIEnv*` and `host` a live `RuneView` reference.
        #[doc(hidden)] pub unsafe fn create_accessibility_node_info(
            &mut self,
            env: *mut JNIEnv,
            host: jobject,
            virtual_view_id: jint,
        ) -> jobject {
            // SAFETY: caller guarantees `env` and `host` are valid UI-thread JNI handles.
            let info = unsafe {
                self.inner.create_accessibility_node_info(
                    &mut self.activation,
                    env,
                    host,
                    virtual_view_id,
                )
            };
            if !info.is_null()
                && virtual_view_id >= 0
                && let Some(node_id) = self.inner.node_id_for_virtual_view(virtual_view_id)
            {
                self.index.bind_virtual_view(virtual_view_id, node_id);
            }
            info
        }

        /// Builds an `AccessibilityNodeInfo` for `focus_type`.
        ///
        /// # Safety
        /// `env` must be a valid UI-thread `JNIEnv*` and `host` a live `RuneView` reference.
        #[doc(hidden)] pub unsafe fn find_focus(
            &mut self,
            env: *mut JNIEnv,
            host: jobject,
            focus_type: jint,
        ) -> jobject {
            // The host root is passive on Android; do not report it as holding input focus
            // when no child control in Rune is focused.
            if focus_type == FOCUS_INPUT && self.index.focus_is_root() {
                return ptr::null_mut();
            }
            // SAFETY: caller guarantees `env` and `host` are valid UI-thread JNI handles.
            let info = unsafe { self.inner.find_focus(&mut self.activation, env, host, focus_type) };
            if !info.is_null() {
                if focus_type == FOCUS_ACCESSIBILITY
                    && let Some(vvid) = self.index.accessibility_focus()
                    && vvid >= 0
                    && let Some(node_id) = self.inner.node_id_for_virtual_view(vvid)
                {
                    self.index.bind_virtual_view(vvid, node_id);
                } else if focus_type == FOCUS_INPUT
                    && let Some(node_id) = self.inner.focus_node_id()
                    && let Some(vvid) = self.inner.virtual_view_id_for_node(node_id)
                    && vvid >= 0
                {
                    self.index.bind_virtual_view(vvid, node_id);
                }
            }
            info
        }

        #[doc(hidden)] pub fn perform_custom_action(&mut self, virtual_view_id: jint, action: jint) -> bool {
            let Some(node_id) = self.inner.node_id_for_virtual_view(virtual_view_id) else {
                return false;
            };
            if virtual_view_id >= 0 {
                self.index.bind_virtual_view(virtual_view_id, node_id);
            }
            let Some(request) = self.index.resolve_custom_action_for_node(node_id, action) else {
                return false;
            };
            self.actions.do_action(request);
            true
        }

        #[doc(hidden)] pub fn perform_action(
            &mut self,
            virtual_view_id: jint,
            raw_action: jint,
            action: &PlatformAction,
        ) -> Option<QueuedEvents> {
            let events = self
                .inner
                .perform_action(&mut self.actions, virtual_view_id, action)?;
            if raw_action == ACTION_ACCESSIBILITY_FOCUS {
                self.index.set_accessibility_focus(Some(virtual_view_id));
                if virtual_view_id >= 0
                    && let Some(node_id) = self.inner.node_id_for_virtual_view(virtual_view_id)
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

        #[doc(hidden)] pub fn on_hover_event(
            &mut self,
            action: jint,
            x: jfloat,
            y: jfloat,
        ) -> Option<QueuedEvents> {
            self.inner
                .on_hover_event(&mut self.activation, action, x, y)
        }

        #[doc(hidden)] pub fn node_semantics_json(
            &mut self,
            virtual_view_id: Option<jint>,
            focus_type: jint,
            query: &NodeQuery<'_>,
        ) -> Option<String> {
            if focus_type == FOCUS_INPUT {
                if let Some(node_id) = self.inner.focus_node_id() {
                    if self.inner.node_id_for_virtual_view(rune_a11y::android::HOST_VIEW_ID)
                        == Some(node_id)
                    {
                        return None;
                    }
                    if let Some(vvid) = self.inner.virtual_view_id_for_node(node_id)
                        && vvid >= 0
                    {
                        self.index.bind_virtual_view(vvid, node_id);
                    }
                    return self.index.semantics_for_node(node_id).to_json();
                }
            } else {
                let effective_vvid = if focus_type == FOCUS_ACCESSIBILITY {
                    self.index.accessibility_focus()
                } else {
                    virtual_view_id
                };
                if let Some(vvid) = effective_vvid
                    && let Some(node_id) = self.inner.node_id_for_virtual_view(vvid)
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
#[doc(hidden)] pub use bridge::{Adapter, SyncOutcome};

#[cfg_attr(
    not(any(all(target_os = "android", feature = "accessibility"), any(test, feature = "test-helpers"))),
    allow(dead_code)
)]
#[doc(hidden)] pub fn push_json_str(out: &mut String, s: &str) {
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