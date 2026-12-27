//! Pure Android key-event, editor-action, and `InputConnection` translation.
//!
//! Compiles on every host target so Android keycode mapping, modifier translation,
//! dead-key handling, editor actions, and `InputConnection` edit dispatch are
//! verified by unit tests off-device.

mod keys;

use crate::edit::Ime;
use crate::runtime::{AppDriver, RuntimeCore};
use crate::{Key, KeyEvent, Mods, PhysicalInput, PhysicalKeyCode};

pub(crate) use keys::*;

/// Upper bound on synthetic Backspace/Delete key events queued by one
/// `InputConnection.deleteSurroundingText` call so a malformed IME request
/// cannot stall the UI thread.
pub(crate) const MAX_DELETE_SURROUNDING: usize = 4096;

/// Translated text or key action ready to apply to a Rune `RuntimeCore`.
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum TextInputAction {
    Ime(Ime),
    FinishCompositionFromIme,
    DeleteSurrounding { before: usize, after: usize },
    #[cfg_attr(not(any(target_os = "android", test)), allow(dead_code))]
    EditorAction(KeyEvent),
    KeyDown {
        event: KeyEvent,
        physical: Option<PhysicalKeyCode>,
        base: Option<char>,
        repeat: bool,
    },
}

impl TextInputAction {
    pub(crate) fn key_down(event: KeyEvent, repeat: bool) -> Self {
        Self::KeyDown { event, physical: None, base: None, repeat }
    }

    pub(crate) fn mapped_key_down(mapped: MappedKey, repeat: bool) -> Self {
        Self::KeyDown { event: mapped.event, physical: mapped.physical, base: mapped.base, repeat }
    }
}

/// Converts `InputConnection.setComposingText(text, newCursorPosition)` into a Rune `Ime::Preedit`.
///
/// Android defines `newCursorPosition <= 0` as relative to the start of the composing text and
/// `> 0` as relative to the end of the text minus one (so `1` places the caret after the full text).
pub(crate) fn composing_text_event(text: String, new_cursor_position: i32) -> Ime {
    if text.is_empty() {
        return Ime::Preedit(String::new(), None, Vec::new());
    }
    let pos = if new_cursor_position <= 0 { 0 } else { text.len() };
    Ime::Preedit(text, Some((pos, pos)), Vec::new())
}

/// Converts `InputConnection.commitText(text, newCursorPosition)` into a Rune `Ime::Commit`.
pub(crate) fn commit_text_event(text: String) -> Ime {
    Ime::Commit(text)
}

/// Clamps a `deleteSurroundingText` character count to a safe non-negative bound.
pub(crate) fn clamp_delete_count(count: i32) -> usize {
    count.clamp(0, MAX_DELETE_SURROUNDING as i32) as usize
}

fn finish_active_composition(rt: &mut RuntimeCore, app: Option<&mut dyn AppDriver>) {
    if rt.has_secure_focus() {
        return;
    }
    let composing = match app {
        Some(app) => rt.has_active_or_queued_ime_composition_for(app),
        None => rt.has_active_or_queued_ime_composition(),
    };
    if composing {
        rt.finish_composition();
    }
}

fn apply_text_input_inner(rt: &mut RuntimeCore, app: Option<&mut dyn AppDriver>, action: TextInputAction) -> bool {
    match action {
        TextInputAction::Ime(mut ev) => {
            if rt.has_secure_focus() {
                return match ev {
                    Ime::Commit(ref mut text) => rt.commit_secure_text(std::mem::take(text)),
                    _ => false,
                };
            }
            rt.ime(ev);
            true
        }
        TextInputAction::FinishCompositionFromIme => {
            if rt.has_secure_focus() {
                return false;
            }
            rt.finish_composition_from_ime();
            true
        }
        TextInputAction::DeleteSurrounding { before, after } => {
            if before == 0 && after == 0 {
                return false;
            }
            for _ in 0..before {
                rt.key(KeyEvent::from(Key::Backspace));
            }
            for _ in 0..after {
                rt.key(KeyEvent::from(Key::Delete));
            }
            true
        }
        TextInputAction::EditorAction(event) => {
            finish_active_composition(rt, app);
            rt.key(event);
            true
        }
        TextInputAction::KeyDown { event, physical, base, repeat } => {
            if matches!(event.key, Key::Media(_)) && !rt.media_keys() {
                return false;
            }
            let is_enter = matches!(event.key, Key::Enter);
            match (app, physical) {
                (Some(app), Some(key)) => {
                    if is_enter && !rt.has_secure_focus() && rt.has_active_or_queued_ime_composition_for(app) {
                        rt.finish_composition();
                    }
                    let text = match &event.key { Key::Text(t) => Some(t.clone()), _ => None };
                    let base_str = base.map(String::from);
                    let consumed_mods = crate::window::consumed_from(false, event.mods, text.as_deref(), base_str.as_deref());
                    let input = PhysicalInput::Key { key, mods: event.mods, pressed: true, repeat, text, consumed_mods };
                    rt.physical_then(app, input, Some(event), base, None)
                }
                (app, _) => {
                    if is_enter {
                        finish_active_composition(rt, app);
                    }
                    if repeat { rt.repeat_key(event); } else { rt.key(event); }
                    true
                }
            }
        }
    }
}

/// Applies one translated Android text or key action to `rt`, returning whether the runtime
/// accepted work and needs a frame.
pub(crate) fn apply_text_input(rt: &mut RuntimeCore, action: TextInputAction) -> bool {
    apply_text_input_inner(rt, None, action)
}

/// Applies one translated Android text or key action with an [`AppDriver`] so hardware key
/// presses preserve `Tx::physical_key()` and `Tx::key_base()`.
pub(crate) fn apply_text_input_with_driver(rt: &mut RuntimeCore, app: &mut dyn AppDriver, action: TextInputAction) -> bool {
    apply_text_input_inner(rt, Some(app), action)
}

/// Applies one translated Android key release with an [`AppDriver`] so held-key tracking and
/// `on_key_up` handlers match the press's `Tx::physical_key()` and `Tx::key_base()`.
pub(crate) fn apply_key_up(rt: &mut RuntimeCore, app: &mut dyn AppDriver, mapped: MappedKey) -> bool {
    if matches!(mapped.event.key, Key::Media(_)) && !rt.media_keys() {
        return false;
    }
    if let Some(key) = mapped.physical {
        let mods = mapped.event.mods;
        let logical = rt.wants_key_up().then_some(mapped.event);
        let input = PhysicalInput::Key { key, mods, pressed: false, repeat: false, text: None, consumed_mods: Mods::default() };
        rt.physical_then(app, input, logical, mapped.base, None)
    } else {
        rt.key_up(app, mapped.event)
    }
}

#[cfg(target_os = "android")]
#[allow(unsafe_code)]
pub(super) mod jni {
    use std::ffi::c_void;
    use std::ptr;

    use rune_core::android_ffi::{
        JNI_FALSE, JNI_TRUE, JNIEnv, JNINativeMethod, jboolean, jbyteArray, jint, jintArray,
        jobject, jstring,
    };

    use super::{TextInputAction, map_editor_action, map_key};
    use crate::platform::android::ime_window::ImeEdit;
    use crate::platform::android::{bridge, host};

    pub(in crate::platform::android) fn native_methods() -> Vec<JNINativeMethod> {
        vec![
            bridge::jni_method(
                c"nativeCommitText",
                c"(Ljava/lang/String;)V",
                native_commit_text as *const () as *mut c_void,
            ),
            bridge::jni_method(
                c"nativeCommitContent",
                c"(Ljava/lang/String;[BLjava/lang/String;)Z",
                native_commit_content as *const () as *mut c_void,
            ),
            bridge::jni_method(
                c"nativeSetComposingText",
                c"(Ljava/lang/String;I)V",
                native_set_composing_text as *const () as *mut c_void,
            ),
            bridge::jni_method(
                c"nativeFinishComposingText",
                c"()V",
                native_finish_composing_text as *const () as *mut c_void,
            ),
            bridge::jni_method(
                c"nativeSetComposingRegion",
                c"(II)V",
                native_set_composing_region as *const () as *mut c_void,
            ),
            bridge::jni_method(
                c"nativeSetSelection",
                c"(II)V",
                native_set_selection as *const () as *mut c_void,
            ),
            bridge::jni_method(
                c"nativeDeleteSurroundingText",
                c"(II)V",
                native_delete_surrounding_text as *const () as *mut c_void,
            ),
            bridge::jni_method(
                c"nativeDeleteSurroundingTextInCodePoints",
                c"(II)V",
                native_delete_surrounding_text_in_code_points as *const () as *mut c_void,
            ),
            bridge::jni_method(
                c"nativeGetTextBeforeCursor",
                c"(I)Ljava/lang/String;",
                native_get_text_before_cursor as *const () as *mut c_void,
            ),
            bridge::jni_method(
                c"nativeGetTextAfterCursor",
                c"(I)Ljava/lang/String;",
                native_get_text_after_cursor as *const () as *mut c_void,
            ),
            bridge::jni_method(
                c"nativeGetSelectedText",
                c"()Ljava/lang/String;",
                native_get_selected_text as *const () as *mut c_void,
            ),
            bridge::jni_method(
                c"nativeGetWindowText",
                c"()Ljava/lang/String;",
                native_get_window_text as *const () as *mut c_void,
            ),
            bridge::jni_method(
                c"nativeGetSelection",
                c"()[I",
                native_get_selection as *const () as *mut c_void,
            ),
            bridge::jni_method(
                c"nativeEditorAction",
                c"(I)Z",
                native_editor_action as *const () as *mut c_void,
            ),
            bridge::jni_method(
                c"nativeKeyDown",
                c"(IIIIZ)Z",
                native_key_down as *const () as *mut c_void,
            ),
            bridge::jni_method(
                c"nativeKeyUp",
                c"(IIII)Z",
                native_key_up as *const () as *mut c_void,
            ),
        ]
    }

    unsafe extern "system" fn native_commit_text(
        env: *mut JNIEnv,
        _this: jobject,
        text: jstring,
    ) {
        bridge::jni_guard((), || {
            // SAFETY: `env` and `text` are valid JNI handles on the UI thread.
            let text = unsafe { bridge::from_jstring(env, text) }.unwrap_or_default();
            let _ = host::deliver_ime_edit(env, ImeEdit::CommitText(text));
        });
    }

    unsafe extern "system" fn native_commit_content(
        env: *mut JNIEnv,
        _this: jobject,
        mime: jstring,
        bytes: jbyteArray,
        link_uri: jstring,
    ) -> jboolean {
        bridge::jni_guard(JNI_FALSE, || {
            // SAFETY: `env` and `mime` are valid JNI handles on the UI thread.
            let Some(mime) = (unsafe { bridge::from_jstring(env, mime) }) else {
                return JNI_FALSE;
            };
            let Some(canonical) = crate::platform::android::commit_content::canonical_mime(&mime)
            else {
                return JNI_FALSE;
            };
            // SAFETY: `env` and `bytes` are valid JNI handles on the UI thread; bounded before allocation.
            let Some(data) = (unsafe {
                bridge::from_jbyte_array_bounded(
                    env,
                    bytes,
                    crate::platform::android::commit_content::MAX_CONTENT_BYTES,
                )
            }) else {
                return JNI_FALSE;
            };
            if data.is_empty() {
                return JNI_FALSE;
            }
            // SAFETY: `env` and optional `link_uri` are valid JNI handles on the UI thread.
            let link = unsafe { bridge::from_jstring(env, link_uri) };
            if host::deliver_commit_content(env, canonical, data, link.as_deref()) {
                JNI_TRUE
            } else {
                JNI_FALSE
            }
        })
    }

    unsafe extern "system" fn native_set_composing_text(
        env: *mut JNIEnv,
        _this: jobject,
        text: jstring,
        new_cursor_position: jint,
    ) {
        bridge::jni_guard((), || {
            // SAFETY: `env` and `text` are valid JNI handles on the UI thread.
            let text = unsafe { bridge::from_jstring(env, text) }.unwrap_or_default();
            let _ = host::deliver_ime_edit(
                env,
                ImeEdit::SetComposingText {
                    text,
                    new_cursor_position,
                },
            );
        });
    }

    unsafe extern "system" fn native_finish_composing_text(env: *mut JNIEnv, _this: jobject) {
        bridge::jni_guard((), || {
            let _ = host::deliver_ime_edit(env, ImeEdit::FinishComposingText);
        });
    }

    unsafe extern "system" fn native_set_composing_region(
        env: *mut JNIEnv,
        _this: jobject,
        start: jint,
        end: jint,
    ) {
        bridge::jni_guard((), || {
            let _ = host::deliver_ime_edit(env, ImeEdit::SetComposingRegion { start, end });
        });
    }

    unsafe extern "system" fn native_set_selection(
        env: *mut JNIEnv,
        _this: jobject,
        start: jint,
        end: jint,
    ) {
        bridge::jni_guard((), || {
            let _ = host::deliver_ime_edit(env, ImeEdit::SetSelection { start, end });
        });
    }

    unsafe extern "system" fn native_delete_surrounding_text(
        env: *mut JNIEnv,
        _this: jobject,
        before: jint,
        after: jint,
    ) {
        bridge::jni_guard((), || {
            let _ = host::deliver_ime_edit(
                env,
                ImeEdit::DeleteSurrounding {
                    before,
                    after,
                    in_code_points: false,
                },
            );
        });
    }

    unsafe extern "system" fn native_delete_surrounding_text_in_code_points(
        env: *mut JNIEnv,
        _this: jobject,
        before: jint,
        after: jint,
    ) {
        bridge::jni_guard((), || {
            let _ = host::deliver_ime_edit(
                env,
                ImeEdit::DeleteSurrounding {
                    before,
                    after,
                    in_code_points: true,
                },
            );
        });
    }

    unsafe fn return_opt_jstring(env: *mut JNIEnv, text: Option<String>) -> jstring {
        let Some(s) = text else {
            return ptr::null_mut();
        };
        // SAFETY: `env` is a valid UI-thread `JNIEnv*`.
        unsafe { bridge::to_jstring(env, &s) }.unwrap_or(ptr::null_mut())
    }

    unsafe extern "system" fn native_get_text_before_cursor(
        env: *mut JNIEnv,
        _this: jobject,
        n: jint,
    ) -> jstring {
        bridge::jni_guard(ptr::null_mut(), || {
            let text = host::query_ime_window(|w| w.text_before_cursor(n)).flatten();
            // SAFETY: `env` is a valid UI-thread `JNIEnv*`.
            unsafe { return_opt_jstring(env, text) }
        })
    }

    unsafe extern "system" fn native_get_text_after_cursor(
        env: *mut JNIEnv,
        _this: jobject,
        n: jint,
    ) -> jstring {
        bridge::jni_guard(ptr::null_mut(), || {
            let text = host::query_ime_window(|w| w.text_after_cursor(n)).flatten();
            // SAFETY: `env` is a valid UI-thread `JNIEnv*`.
            unsafe { return_opt_jstring(env, text) }
        })
    }

    unsafe extern "system" fn native_get_selected_text(
        env: *mut JNIEnv,
        _this: jobject,
    ) -> jstring {
        bridge::jni_guard(ptr::null_mut(), || {
            let text = host::query_ime_window(|w| w.selected_text()).flatten();
            // SAFETY: `env` is a valid UI-thread `JNIEnv*`.
            unsafe { return_opt_jstring(env, text) }
        })
    }

    unsafe extern "system" fn native_get_window_text(
        env: *mut JNIEnv,
        _this: jobject,
    ) -> jstring {
        bridge::jni_guard(ptr::null_mut(), || {
            let text = host::query_ime_window(|w| w.window_text()).flatten();
            // SAFETY: `env` is a valid UI-thread `JNIEnv*`.
            unsafe { return_opt_jstring(env, text) }
        })
    }

    unsafe extern "system" fn native_get_selection(
        env: *mut JNIEnv,
        _this: jobject,
    ) -> jintArray {
        bridge::jni_guard(ptr::null_mut(), || {
            let Some(sel) = host::query_ime_window(|w| w.selection_state()).flatten() else {
                return ptr::null_mut();
            };
            // SAFETY: `env` is a valid UI-thread `JNIEnv*`.
            unsafe { bridge::to_jint_array(env, &sel.to_array()) }.unwrap_or(ptr::null_mut())
        })
    }

    unsafe extern "system" fn native_editor_action(
        env: *mut JNIEnv,
        _this: jobject,
        action_code: jint,
    ) -> jboolean {
        bridge::jni_guard(JNI_FALSE, || {
            let Some(event) = map_editor_action(action_code) else {
                return JNI_FALSE;
            };
            if host::deliver_text_input(env, TextInputAction::EditorAction(event)) {
                JNI_TRUE
            } else {
                JNI_FALSE
            }
        })
    }

    unsafe extern "system" fn native_key_down(
        env: *mut JNIEnv,
        _this: jobject,
        key_code: jint,
        meta_state: jint,
        unicode_char: jint,
        unmodified_char: jint,
        repeat: jboolean,
    ) -> jboolean {
        bridge::jni_guard(JNI_FALSE, || {
            let Some(mapped) = map_key(key_code, meta_state, unicode_char, unmodified_char) else {
                return JNI_FALSE;
            };
            if host::deliver_text_input(env, TextInputAction::mapped_key_down(mapped, repeat != JNI_FALSE)) {
                JNI_TRUE
            } else {
                JNI_FALSE
            }
        })
    }

    unsafe extern "system" fn native_key_up(
        env: *mut JNIEnv,
        _this: jobject,
        key_code: jint,
        meta_state: jint,
        unicode_char: jint,
        unmodified_char: jint,
    ) -> jboolean {
        bridge::jni_guard(JNI_FALSE, || {
            let Some(mapped) = map_key(key_code, meta_state, unicode_char, unmodified_char) else {
                return JNI_FALSE;
            };
            if host::deliver_key_up(env, mapped) {
                JNI_TRUE
            } else {
                JNI_FALSE
            }
        })
    }
}
