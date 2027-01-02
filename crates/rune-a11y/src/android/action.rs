//! Decoded Android `AccessibilityNodeProvider.performAction` request.

#![cfg_attr(all(target_os = "android", feature = "android"), allow(unsafe_code))]
#![cfg_attr(not(all(target_os = "android", feature = "android")), forbid(unsafe_code))]
#![deny(unsafe_op_in_unsafe_fn)]

#[cfg(all(target_os = "android", feature = "android"))]
use rune_core::android_ffi::{JNIEnv, jint, jobject};

#[cfg(all(target_os = "android", feature = "android"))]
use super::jni_ext::{
    Jni, bundle_contains_key, bundle_get_bool, bundle_get_char_sequence, bundle_get_float,
    bundle_get_int,
};
#[cfg(all(target_os = "android", feature = "android"))]
use super::util::{
    ACTION_ARGUMENT_EXTEND_SELECTION_BOOLEAN, ACTION_ARGUMENT_MOVEMENT_GRANULARITY_INT,
    ACTION_ARGUMENT_PROGRESS_VALUE, ACTION_ARGUMENT_SELECTION_END_INT,
    ACTION_ARGUMENT_SELECTION_START_INT, ACTION_ARGUMENT_SET_TEXT_CHARSEQUENCE,
    ACTION_NEXT_AT_MOVEMENT_GRANULARITY, ACTION_PREVIOUS_AT_MOVEMENT_GRANULARITY,
    ACTION_SET_PROGRESS, ACTION_SET_SELECTION, ACTION_SET_TEXT,
};

#[derive(Clone, Debug, PartialEq)]
pub(crate) enum PlatformActionInner {
    Simple {
        action: i32,
    },
    SetText {
        value: Box<str>,
    },
    SetTextSelection {
        anchor: i32,
        focus: i32,
    },
    CollapseTextSelection,
    TraverseText {
        granularity: i32,
        forward: bool,
        extend_selection: bool,
    },
    SetProgress {
        value: f32,
    },
}

/// Decoded Android accessibility action extracted from `performAction(virtualViewId, action, arguments)`.
#[derive(Clone, Debug, PartialEq)]
pub struct PlatformAction(pub(crate) PlatformActionInner);

impl PlatformAction {
    /// Decodes `action` and its optional `android.os.Bundle` `arguments` on the Android UI thread.
    ///
    /// Returns `None` if required arguments are absent or a JNI call throws (any pending Java
    /// exception is cleared before returning).
    ///
    /// # Safety
    /// `env` must be null or a valid `JNIEnv*` attached to the current thread, and `arguments`
    /// must be null or a live `android.os.Bundle` reference valid for this JNI call.
    #[cfg(all(target_os = "android", feature = "android"))]
    pub unsafe fn from_java(env: *mut JNIEnv, action: jint, arguments: jobject) -> Option<Self> {
        match action {
            ACTION_SET_SELECTION => {
                // SAFETY: caller guarantees `env` is valid for this JNI frame.
                let jni = unsafe { Jni::from_raw(env) }?;
                if arguments.is_null() {
                    return Some(Self(PlatformActionInner::CollapseTextSelection));
                }
                let has_start =
                    bundle_contains_key(jni, arguments, ACTION_ARGUMENT_SELECTION_START_INT)?;
                let has_end =
                    bundle_contains_key(jni, arguments, ACTION_ARGUMENT_SELECTION_END_INT)?;
                if !(has_start && has_end) {
                    return Some(Self(PlatformActionInner::CollapseTextSelection));
                }
                let anchor = bundle_get_int(jni, arguments, ACTION_ARGUMENT_SELECTION_START_INT)?;
                let focus = bundle_get_int(jni, arguments, ACTION_ARGUMENT_SELECTION_END_INT)?;
                Some(Self(PlatformActionInner::SetTextSelection { anchor, focus }))
            }
            ACTION_NEXT_AT_MOVEMENT_GRANULARITY | ACTION_PREVIOUS_AT_MOVEMENT_GRANULARITY => {
                if arguments.is_null() {
                    return None;
                }
                // SAFETY: caller guarantees `env` is valid for this JNI frame.
                let jni = unsafe { Jni::from_raw(env) }?;
                if !bundle_contains_key(jni, arguments, ACTION_ARGUMENT_MOVEMENT_GRANULARITY_INT)? {
                    return None;
                }
                let granularity =
                    bundle_get_int(jni, arguments, ACTION_ARGUMENT_MOVEMENT_GRANULARITY_INT)?;
                let forward = action == ACTION_NEXT_AT_MOVEMENT_GRANULARITY;
                let extend_selection =
                    bundle_get_bool(jni, arguments, ACTION_ARGUMENT_EXTEND_SELECTION_BOOLEAN)?;
                Some(Self(PlatformActionInner::TraverseText {
                    granularity,
                    forward,
                    extend_selection,
                }))
            }
            ACTION_SET_TEXT => {
                // SAFETY: caller guarantees `env` is valid for this JNI frame.
                let jni = unsafe { Jni::from_raw(env) }?;
                if arguments.is_null() {
                    return Some(Self::set_text_from_opt(None));
                }
                let value = bundle_get_char_sequence(
                    jni,
                    arguments,
                    ACTION_ARGUMENT_SET_TEXT_CHARSEQUENCE,
                )?;
                Some(Self::set_text_from_opt(value))
            }
            ACTION_SET_PROGRESS => {
                if arguments.is_null() {
                    return None;
                }
                // SAFETY: caller guarantees `env` is valid for this JNI frame.
                let jni = unsafe { Jni::from_raw(env) }?;
                if !bundle_contains_key(jni, arguments, ACTION_ARGUMENT_PROGRESS_VALUE)? {
                    return None;
                }
                let value = bundle_get_float(jni, arguments, ACTION_ARGUMENT_PROGRESS_VALUE)?;
                Some(Self(PlatformActionInner::SetProgress { value }))
            }
            _ => Some(Self(PlatformActionInner::Simple { action })),
        }
    }

    /// Builds a `SetText` action, matching Android `TextView` by treating a null/absent
    /// `CharSequence` argument as clearing the field to `""`.
    #[cfg(any(all(target_os = "android", feature = "android"), test))]
    #[inline]
    pub(crate) fn set_text_from_opt(value: Option<Box<str>>) -> Self {
        Self(PlatformActionInner::SetText {
            value: value.unwrap_or_else(|| Box::from("")),
        })
    }

    #[cfg(test)]
    pub(crate) fn simple(action: i32) -> Self {
        Self(PlatformActionInner::Simple { action })
    }

    #[cfg(test)]
    pub(crate) fn set_text_selection(anchor: i32, focus: i32) -> Self {
        Self(PlatformActionInner::SetTextSelection { anchor, focus })
    }

    #[cfg(test)]
    pub(crate) fn collapse_text_selection() -> Self {
        Self(PlatformActionInner::CollapseTextSelection)
    }

    #[cfg(test)]
    pub(crate) fn traverse_text(granularity: i32, forward: bool, extend_selection: bool) -> Self {
        Self(PlatformActionInner::TraverseText {
            granularity,
            forward,
            extend_selection,
        })
    }

    #[cfg(test)]
    pub(crate) fn set_progress(value: f32) -> Self {
        Self(PlatformActionInner::SetProgress { value })
    }
}