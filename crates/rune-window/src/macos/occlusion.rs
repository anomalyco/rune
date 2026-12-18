//! macOS `NSWindowDelegate` occlusion and miniaturize/deminiaturize callbacks.

#![allow(unsafe_code)]

use rune_objc::app_kit::NSWindowOcclusionState;
use rune_objc::foundation::NSNotification;
use rune_objc::{AnyObject, ClassBuilder, Sel, sel};

use super::objc::{ENC_VOID_1, add_m};
use super::window_delegate::del_ref;
use crate::event::WindowEvent;

type FnNotif = unsafe extern "C-unwind" fn(*mut AnyObject, Sel, *mut NSNotification);

unsafe extern "C-unwind" fn imp_did_change_occlusion(
    this: *mut AnyObject,
    _cmd: Sel,
    _: *mut NSNotification,
) {
    // SAFETY: Valid `RuneWindowDelegate` receiver on the main thread.
    if let Some(d) = unsafe { del_ref(this) } {
        let visible = d
            .effective_window()
            .occlusion_state()
            .contains(NSWindowOcclusionState::Visible);
        d.queue_event(WindowEvent::Occluded(!visible));
    }
}

unsafe extern "C-unwind" fn imp_did_miniaturize(
    this: *mut AnyObject,
    _cmd: Sel,
    _: *mut NSNotification,
) {
    // SAFETY: Valid `RuneWindowDelegate` receiver on the main thread.
    if let Some(d) = unsafe { del_ref(this) } {
        d.queue_event(WindowEvent::Occluded(true));
    }
}

/// Registers `windowDidChangeOcclusionState:`, `windowDidMiniaturize:`, and
/// `windowDidDeminiaturize:` on `RuneWindowDelegate`'s class builder.
///
/// # Safety
/// `builder` must be the live `ClassBuilder` for `RuneWindowDelegate` with matching `del_ref` layout.
pub(super) unsafe fn register(builder: &mut ClassBuilder) {
    // SAFETY: Each IMP matches `FnNotif` and `ENC_VOID_1` (`v@:@`).
    unsafe {
        add_m!(
            builder,
            sel!(windowDidChangeOcclusionState:),
            imp_did_change_occlusion,
            FnNotif,
            ENC_VOID_1
        );
        add_m!(
            builder,
            sel!(windowDidMiniaturize:),
            imp_did_miniaturize,
            FnNotif,
            ENC_VOID_1
        );
        add_m!(
            builder,
            sel!(windowDidDeminiaturize:),
            imp_did_change_occlusion,
            FnNotif,
            ENC_VOID_1
        );
    }
}
