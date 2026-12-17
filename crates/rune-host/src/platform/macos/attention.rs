//! macOS `NSApplication` user-attention request tracking (`requestUserAttention:` /
//! `cancelUserAttentionRequest:`).
//!
//! Vendored `winit::window::Window::request_user_attention` discards the `NSInteger` request ID
//! returned by `-[NSApplication requestUserAttention:]` and ignores `None`, making it impossible
//! to cancel an active `NSCriticalRequest` Dock bounce before application activation. This module
//! tracks each window's active AppKit request ID directly on the main thread so replacement
//! requests, `request_attention(None)` / `flash(false)`, and window hide/close cleanly cancel the
//! prior request.

use std::cell::Cell;

/// AppKit `NSRequestUserAttentionType::CriticalRequest` (`NSCriticalRequest = 0`).
#[doc(hidden)] pub const NS_CRITICAL_REQUEST: usize = 0;

/// AppKit `NSRequestUserAttentionType::InformationalRequest` (`NSInformationalRequest = 10`).
#[doc(hidden)] pub const NS_INFORMATIONAL_REQUEST: usize = 10;

/// Maps [`crate::Attention`] to AppKit's `NSRequestUserAttentionType` raw constant.
#[inline]
#[doc(hidden)] pub const fn request_type_raw(attention: crate::Attention) -> usize {
    match attention {
        crate::Attention::Critical => NS_CRITICAL_REQUEST,
        crate::Attention::Informational => NS_INFORMATIONAL_REQUEST,
    }
}

/// Abstract seam over AppKit's `-[NSApplication requestUserAttention:]` and
/// `-[NSApplication cancelUserAttentionRequest:]` so unit tests verify the request/replace/cancel
/// state machine on every platform without opening a GUI session.
#[doc(hidden)] pub trait AttentionOps {
    fn request_user_attention(&mut self, request_type: usize) -> isize;
    fn cancel_user_attention_request(&mut self, request_id: isize);
}

/// Tracks the active AppKit `NSInteger` user-attention request ID for one window.
///
/// - Requesting `Some(kind)` cancels any prior active request first, then issues
///   `requestUserAttention:` and records the returned ID when non-zero (AppKit returns `0` when
///   the request is ignored, for example because the application is already active).
/// - Clearing (`None`) or hiding/closing cancels the active request ID if one is recorded and
///   resets the slot to idle; subsequent cancels are no-ops.
#[derive(Debug, Default)]
#[doc(hidden)] pub struct UserAttention {
    #[doc(hidden)] pub active_request: Cell<Option<isize>>,
}

impl UserAttention {
    /// Returns the currently tracked AppKit request ID, if any.
    #[cfg(any(test, feature = "test-hooks"))]
    #[doc(hidden)] pub fn active_request_id(&self) -> Option<isize> {
        self.active_request.get()
    }

    /// Applies `attention` against `ops`, cancelling any prior active request before starting a
    /// new one or clearing cleanly on `None`.
    #[doc(hidden)] pub fn apply_with(
        &self,
        attention: Option<crate::Attention>,
        ops: &mut impl AttentionOps,
    ) {
        if let Some(previous) = self.active_request.take() {
            ops.cancel_user_attention_request(previous);
        }
        if let Some(kind) = attention {
            let id = ops.request_user_attention(request_type_raw(kind));
            if id != 0 {
                self.active_request.set(Some(id));
            }
        }
    }

    /// Cancels any active user-attention request against `ops` (no-op when idle).
    #[cfg(any(test, feature = "test-hooks"))]
    #[doc(hidden)] pub fn cancel_with(&self, ops: &mut impl AttentionOps) {
        self.apply_with(None, ops);
    }

    /// Applies `attention` directly to `NSApplication::sharedApplication` on the main thread.
    #[cfg(target_os = "macos")]
    #[allow(unsafe_code)]
    #[doc(hidden)] pub fn apply(&self, attention: Option<crate::Attention>) {
        if attention.is_none() && self.active_request.get().is_none() {
            return;
        }
        if !rune_objc::foundation::NSThread::is_main_thread() {
            return;
        }
        // SAFETY: Main thread verified via `NSThread::is_main_thread` above.
        let app = unsafe { rune_objc::app_kit::NSApplication::shared_application() };
        let mut backend = native::AppKitAttention(&app);
        self.apply_with(attention, &mut backend);
    }

    /// Cancels any active user-attention request on `NSApplication::sharedApplication` on the main
    /// thread (no-op when idle).
    #[cfg(target_os = "macos")]
    #[doc(hidden)] pub fn cancel(&self) {
        self.apply(None);
    }
}

#[cfg(target_os = "macos")]
mod native {
    use rune_objc::app_kit::{NSApplication, NSRequestUserAttentionType};

    use super::{AttentionOps, NS_CRITICAL_REQUEST, NS_INFORMATIONAL_REQUEST};

    const _: () = {
        assert!(NSRequestUserAttentionType::CriticalRequest.0 == NS_CRITICAL_REQUEST);
        assert!(NSRequestUserAttentionType::InformationalRequest.0 == NS_INFORMATIONAL_REQUEST);
    };

    #[doc(hidden)] pub struct AppKitAttention<'a>(#[doc(hidden)] pub &'a NSApplication);

    impl AttentionOps for AppKitAttention<'_> {
        fn request_user_attention(&mut self, request_type: usize) -> isize {
            let ty = match request_type {
                NS_CRITICAL_REQUEST => NSRequestUserAttentionType::CriticalRequest,
                NS_INFORMATIONAL_REQUEST => NSRequestUserAttentionType::InformationalRequest,
                other => NSRequestUserAttentionType(other),
            };
            self.0.request_user_attention(ty)
        }

        fn cancel_user_attention_request(&mut self, request_id: isize) {
            self.0.cancel_user_attention_request(request_id);
        }
    }
}
