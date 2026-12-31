//! Per-dispatch Android IME sync coalescing and JNI delivery (`RuneView.setImeState` and
//! `RuneView.updateImeSelection`).
//!
//! `PendingImeSync` compiles on every host platform under `cfg(test)` so unit tests verify that a
//! non-restarting `Effect::SetIme { editor: Some(_), restart: false }` (such as tapping an
//! already-focused field to re-show the keyboard) delivers a companion `updateImeSelection`
//! alongside `setImeState`, while disabling or restarting `SetIme` suppresses it.

use crate::platform::android::editor::EditorConfig;
use crate::platform::android::ime_window::SelectionState;

/// Coalesced `RuneView.setImeState` payload queued during a single host dispatch.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct PendingImeState {
    pub(crate) editor: Option<EditorConfig>,
    pub(crate) bounds_px: Option<[i32; 4]>,
    pub(crate) restart: bool,
}

/// Coalesces `Effect::SetIme` and `WindowSync::update_selection` within one dispatch before
/// releasing the `HOST` `RefCell` borrow.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct PendingImeSync {
    ime: Option<PendingImeState>,
    selection: Option<SelectionState>,
}

impl PendingImeSync {
    /// Creates an empty dispatch sync state.
    #[inline]
    pub(crate) const fn new() -> Self {
        Self {
            ime: None,
            selection: None,
        }
    }

    /// Whether the queued `SetIme` closes IME or restarts input (so `RuneView.setImeState` will
    /// hide the keyboard or call `restartInput` with fresh `EditorInfo.initialSelStart/End`),
    /// making a companion `updateImeSelection` call invalid or redundant.
    #[inline]
    pub(crate) const fn suppresses_selection(&self) -> bool {
        matches!(
            self.ime,
            Some(PendingImeState { editor: None, .. } | PendingImeState { restart: true, .. })
        )
    }

    /// Records an `Effect::SetIme` for this dispatch, never downgrading an earlier `restart: true`
    /// in the same batch and clearing any queued selection update when disabling or restarting.
    pub(crate) fn record_set_ime(
        &mut self,
        editor: Option<EditorConfig>,
        bounds_px: Option<[i32; 4]>,
        restart: bool,
    ) {
        let prev = self.ime;
        let restart = prev.is_some_and(|p| p.restart) || restart;
        let bounds_px = editor.and_then(|next| {
            bounds_px.or_else(|| {
                prev.filter(|p| p.editor == Some(next))
                    .and_then(|p| p.bounds_px)
            })
        });
        self.ime = Some(PendingImeState {
            editor,
            bounds_px,
            restart,
        });
        if editor.is_none() || restart {
            self.selection = None;
        }
    }

    /// Records a post-frame `WindowSync::update_selection` while IME is active and no disabling or
    /// restarting `SetIme` is queued. Returns `true` if a selection update was queued.
    pub(crate) fn record_selection(
        &mut self,
        ime_active: bool,
        selection: Option<SelectionState>,
    ) -> bool {
        if !ime_active {
            self.selection = None;
            return false;
        }
        if self.suppresses_selection() {
            return false;
        }
        let Some(sel) = selection else {
            return false;
        };
        self.selection = Some(sel);
        true
    }

    /// Consumes the coalesced `setImeState` and `updateImeSelection` payloads to invoke in order.
    #[inline]
    pub(crate) fn take(self) -> (Option<PendingImeState>, Option<SelectionState>) {
        let selection = if self.suppresses_selection() {
            None
        } else {
            self.selection
        };
        (self.ime, selection)
    }
}

/// `RuneView.controlImeDismiss` phase codes matching `RuneImeDismissController`.
pub(crate) const IME_DISMISS_UPDATE: i32 = 0;
pub(crate) const IME_DISMISS_FINISH_HIDE: i32 = 1;
pub(crate) const IME_DISMISS_FINISH_SHOW: i32 = 2;
pub(crate) const IME_DISMISS_NOW: i32 = 4;

/// Encodes a runtime interactive keyboard-dismiss command (and/or latched `OnDrag` dismiss
/// request) into a `(phase, value)` pair for `RuneView.controlImeDismiss(II)V`.
///
/// A `Finish { dismiss: true, .. }` command already hides the IME after its settle animation, so
/// it takes precedence over `dismiss_requested` to avoid cutting the animation short.
pub(crate) fn encode_ime_dismiss_command(
    cmd: Option<crate::runtime::InteractiveKeyboardCommand>,
    dismiss_requested: bool,
    scale: f32,
) -> Option<(i32, i32)> {
    use crate::runtime::InteractiveKeyboardCommand;
    match cmd {
        Some(InteractiveKeyboardCommand::Update { inset }) => {
            let s = if scale.is_finite() && scale > 0.0 { scale } else { 1.0 };
            let px = if inset.is_finite() && inset > 0.0 {
                (inset * s).round().clamp(0.0, i32::MAX as f32) as i32
            } else {
                0
            };
            Some((IME_DISMISS_UPDATE, px))
        }
        Some(InteractiveKeyboardCommand::Finish { dismiss, duration_secs }) => {
            let ms = if duration_secs.is_finite() && duration_secs > 0.0 {
                (duration_secs * 1000.0).round().clamp(0.0, 500.0) as i32
            } else {
                0
            };
            let phase = if dismiss { IME_DISMISS_FINISH_HIDE } else { IME_DISMISS_FINISH_SHOW };
            Some((phase, ms))
        }
        None if dismiss_requested => Some((IME_DISMISS_NOW, 0)),
        None => None,
    }
}

#[cfg(target_os = "android")]
mod jni_bridge {
    #![allow(unsafe_code)]

    use std::ptr;
    use std::sync::Mutex;

    use rune_core::android_ffi::{JNI_FALSE, JNI_TRUE, JNIEnv, jmethodID, jvalue};

    use crate::platform::android::bridge::{
        LocalRef, call_void_4_ints, jni_clear_exception, to_jstring_ref,
    };
    use crate::platform::android::editor::EditorConfig;
    use crate::platform::android::ime_window::SelectionState;

    use super::super::ViewBridge;
    use super::PendingImeSync;

    struct ImeTarget {
        obj: LocalRef,
        set_ime_state: jmethodID,
        update_ime_selection: jmethodID,
        control_ime_dismiss: jmethodID,
    }

    /// Pending `controlImeDismiss`, `setImeState`, and `updateImeSelection` JNI calls paired with
    /// a local ref promoted under the bridge lock so earlier Java callbacks (such as selection UI)
    /// cannot tear down the global ref before delivery.
    #[derive(Default)]
    pub(in super::super) struct PendingImeCalls {
        sync: PendingImeSync,
        dismiss: Option<(i32, i32)>,
        target: Option<ImeTarget>,
    }

    impl PendingImeCalls {
        pub(in super::super) const fn new() -> Self {
            Self {
                sync: PendingImeSync::new(),
                dismiss: None,
                target: None,
            }
        }

        /// SAFETY: `env` must be the UI thread's valid `JNIEnv*`.
        unsafe fn ensure_target(&mut self, env: *mut JNIEnv, bridge: &Mutex<Option<ViewBridge>>) {
            if self.target.is_some() {
                return;
            }
            let guard = bridge.lock().unwrap_or_else(|e| e.into_inner());
            let Some(v) = guard.as_ref() else { return };
            // SAFETY: `env` is the UI thread's `JNIEnv*` and `v.obj` is live under the lock.
            let Some(obj) = (unsafe { LocalRef::promote(env, v.obj) }) else {
                return;
            };
            self.target = Some(ImeTarget {
                obj,
                set_ime_state: v.set_ime_state,
                update_ime_selection: v.update_ime_selection,
                control_ime_dismiss: v.control_ime_dismiss,
            });
        }

        /// Drains any pending interactive or `OnDrag` keyboard-dismiss command from `stack`.
        ///
        /// SAFETY: `env` must be the UI thread's valid `JNIEnv*`.
        pub(in super::super) unsafe fn record_dismiss_from_stack(
            &mut self,
            env: *mut JNIEnv,
            bridge: &Mutex<Option<ViewBridge>>,
            stack: &mut crate::platform::android::stack::PageStack,
            scale: f32,
        ) {
            let (cmd, dismiss_requested) = stack.take_keyboard_dismiss();
            if let Some(encoded) = super::encode_ime_dismiss_command(cmd, dismiss_requested, scale) {
                self.dismiss = Some(encoded);
                // SAFETY: forwarded from caller.
                unsafe { self.ensure_target(env, bridge) };
            }
        }

        /// SAFETY: `env` must be the UI thread's valid `JNIEnv*`.
        pub(in super::super) unsafe fn record_set_ime(
            &mut self,
            env: *mut JNIEnv,
            bridge: &Mutex<Option<ViewBridge>>,
            editor: Option<EditorConfig>,
            bounds_px: Option<[i32; 4]>,
            restart: bool,
        ) {
            self.sync.record_set_ime(editor, bounds_px, restart);
            // SAFETY: forwarded from caller.
            unsafe { self.ensure_target(env, bridge) };
        }

        /// SAFETY: `env` must be the UI thread's valid `JNIEnv*`.
        pub(in super::super) unsafe fn record_selection(
            &mut self,
            env: *mut JNIEnv,
            bridge: &Mutex<Option<ViewBridge>>,
            ime_active: bool,
            selection: Option<SelectionState>,
        ) {
            if self.sync.record_selection(ime_active, selection) {
                // SAFETY: forwarded from caller.
                unsafe { self.ensure_target(env, bridge) };
            }
        }

        /// Runs any queued `setImeState` and `updateImeSelection` after releasing the `HOST`
        /// `RefCell` borrow so synchronous Java callbacks cannot re-enter a borrowed `HOST`.
        ///
        /// SAFETY: `env` must be the UI thread's valid `JNIEnv*` and `HOST` must not be borrowed.
        pub(in super::super) unsafe fn flush(self, env: *mut JNIEnv) {
            let (ime, selection) = self.sync.take();
            let dismiss = self.dismiss;
            let Some(target) = self.target else { return };
            // Deliver `controlImeDismiss` before `setImeState` so `RuneImeDismissController`
            // marks `isSettlingToHidden()` before a companion blur hides the IME.
            if let Some((phase, value)) = dismiss
                && !target.control_ime_dismiss.is_null()
            {
                let args = [jvalue { i: phase }, jvalue { i: value }];
                // SAFETY: `env` is the UI thread's `JNIEnv*` and `target.obj` is an owned local ref.
                unsafe {
                    if let Some(call) = (**env).CallVoidMethodA {
                        call(env, target.obj.obj(), target.control_ime_dismiss, args.as_ptr());
                        jni_clear_exception(env);
                    }
                }
            }
            if let Some(ime) = ime {
                let (
                    enabled,
                    input_type,
                    ime_options,
                    autofill_hint,
                    autofill_off,
                    accepts_content,
                ) = match ime.editor {
                    Some(cfg) => (
                        true,
                        cfg.input_type,
                        cfg.ime_options,
                        cfg.autofill_hint(),
                        cfg.autofill_off(),
                        cfg.accepts_content,
                    ),
                    None => (false, 0, 0, None, false, false),
                };
                let [left, top, right, bottom] = if enabled {
                    ime.bounds_px.unwrap_or([0, 0, 0, 0])
                } else {
                    [0, 0, 0, 0]
                };
                // SAFETY: `env` is the UI thread's `JNIEnv*` and `target.obj` is an owned local ref.
                unsafe {
                    let hint_ref = autofill_hint.and_then(|h| to_jstring_ref(env, h));
                    let args = [
                        jvalue {
                            z: if enabled { JNI_TRUE } else { JNI_FALSE },
                        },
                        jvalue {
                            z: if ime.restart { JNI_TRUE } else { JNI_FALSE },
                        },
                        jvalue { i: input_type },
                        jvalue { i: ime_options },
                        jvalue {
                            l: hint_ref.as_ref().map_or(ptr::null_mut(), LocalRef::obj),
                        },
                        jvalue {
                            z: if autofill_off { JNI_TRUE } else { JNI_FALSE },
                        },
                        jvalue { i: left },
                        jvalue { i: top },
                        jvalue { i: right },
                        jvalue { i: bottom },
                        jvalue {
                            z: if accepts_content { JNI_TRUE } else { JNI_FALSE },
                        },
                    ];
                    if let Some(call) = (**env).CallVoidMethodA {
                        call(env, target.obj.obj(), target.set_ime_state, args.as_ptr());
                        jni_clear_exception(env);
                    }
                }
            }
            if let Some(sel) = selection {
                // SAFETY: `env` is the UI thread's `JNIEnv*` and `target.obj` is an owned local ref.
                unsafe {
                    call_void_4_ints(
                        env,
                        target.obj.obj(),
                        target.update_ime_selection,
                        sel.sel_start,
                        sel.sel_end,
                        sel.composing_start,
                        sel.composing_end,
                    );
                }
            }
        }
    }
}

#[cfg(target_os = "android")]
pub(super) use self::jni_bridge::PendingImeCalls;
