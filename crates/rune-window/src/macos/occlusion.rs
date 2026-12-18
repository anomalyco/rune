//! macOS `NSWindowDelegate` occlusion and miniaturize/deminiaturize callbacks.

#![allow(unsafe_code)]

use rune_objc::app_kit::NSWindowOcclusionState;
use rune_objc::foundation::NSNotification;
use rune_objc::{AnyObject, ClassBuilder, Sel, sel};

use super::event_loop::RunLoop;
use super::objc::{ENC_VOID_1, add_m};
use super::window_delegate::{RuneWindowDelegate, del_ref};
use crate::event::WindowEvent;

type FnNotif = unsafe extern "C-unwind" fn(*mut AnyObject, Sel, *mut NSNotification);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum OcclusionCallback {
    Changed,
    Miniaturized,
    Deminiaturized,
}

/// Resolves whether a macOS occlusion or miniaturize callback should emit
/// `WindowEvent::Occluded(bool)` given the **live** window state at dispatch time.
///
/// - Closing windows emit nothing (dropping stale deferred callbacks after `windowWillClose:`).
/// - `windowDidChangeOcclusionState:` reports `!visible` directly (AppKit can leave
///   `isMiniaturized` true briefly into deminiaturize while `occlusionState` is already visible).
/// - `windowDidMiniaturize:` reports `true` while minimized or occluded (even when
///   `occlusionState` lags `isMiniaturized`), and degrades to `false` if a deferred callback runs
///   after the window already finished deminiaturizing visibly.
/// - `windowDidDeminiaturize:` only emits `false` when `visible && !minimized`; it never emits a
///   spurious `Occluded(true)` before WindowServer publishes `Visible`, and a deferred callback
///   landing after another minimize while `Visible` lingers does not emit `Occluded(false)`.
const fn occlusion_event(
    kind: OcclusionCallback,
    visible: bool,
    minimized: bool,
    closing: bool,
) -> Option<bool> {
    if closing {
        return None;
    }
    match kind {
        OcclusionCallback::Changed => Some(!visible),
        OcclusionCallback::Miniaturized => Some(!visible || minimized),
        OcclusionCallback::Deminiaturized => {
            if visible && !minimized { Some(false) } else { None }
        }
    }
}

/// Dispatches an occlusion notification using live AppKit state. When AppKit invokes a delegate
/// callback re-entrantly (for example synchronously inside `-[NSWindow deminiaturize:]` during
/// `WakeEvent::Reopen`), defers a closure that re-reads live state on dispatch rather than
/// capturing a stale `Occluded(true)` snapshot that could land after a newer `Occluded(false)`.
fn dispatch_occlusion(d: &RuneWindowDelegate, kind: OcclusionCallback) {
    if d.state().closing.get() {
        return;
    }
    if !d.state().app_delegate.event_handler_in_use() {
        let effective = d.effective_window();
        let visible = effective.is_visible()
            && effective.occlusion_state().contains(NSWindowOcclusionState::Visible);
        let minimized = d.window().is_miniaturized();
        if let Some(occluded) = occlusion_event(kind, visible, minimized, false) {
            d.state()
                .app_delegate
                .handle_window_event(d.id(), WindowEvent::Occluded(occluded));
        }
        return;
    }
    let cloned = d.retain();
    RunLoop::main(d.mtm()).queue_closure(move || dispatch_occlusion(&cloned, kind));
}

unsafe extern "C-unwind" fn imp_did_change_occlusion(
    this: *mut AnyObject,
    _cmd: Sel,
    _: *mut NSNotification,
) {
    // SAFETY: Valid `RuneWindowDelegate` receiver on the main thread.
    if let Some(d) = unsafe { del_ref(this) } {
        dispatch_occlusion(d, OcclusionCallback::Changed);
    }
}

unsafe extern "C-unwind" fn imp_did_miniaturize(
    this: *mut AnyObject,
    _cmd: Sel,
    _: *mut NSNotification,
) {
    // SAFETY: Valid `RuneWindowDelegate` receiver on the main thread.
    if let Some(d) = unsafe { del_ref(this) } {
        dispatch_occlusion(d, OcclusionCallback::Miniaturized);
    }
}

unsafe extern "C-unwind" fn imp_did_deminiaturize(
    this: *mut AnyObject,
    _cmd: Sel,
    _: *mut NSNotification,
) {
    // SAFETY: Valid `RuneWindowDelegate` receiver on the main thread.
    if let Some(d) = unsafe { del_ref(this) } {
        dispatch_occlusion(d, OcclusionCallback::Deminiaturized);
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
            imp_did_deminiaturize,
            FnNotif,
            ENC_VOID_1
        );
    }
}

#[cfg(test)]
mod tests {
    use super::{OcclusionCallback, occlusion_event};

    #[test]
    fn occlusion_event_drops_closing_and_never_emits_occluded_on_deminiaturize() {
        for kind in [
            OcclusionCallback::Changed,
            OcclusionCallback::Miniaturized,
            OcclusionCallback::Deminiaturized,
        ] {
            for visible in [false, true] {
                for minimized in [false, true] {
                    assert_eq!(occlusion_event(kind, visible, minimized, true), None);
                }
            }
        }

        // `windowDidChangeOcclusionState:` trusts live `Visible` even while `isMiniaturized` lingers.
        assert_eq!(occlusion_event(OcclusionCallback::Changed, true, true, false), Some(false));
        assert_eq!(occlusion_event(OcclusionCallback::Changed, true, false, false), Some(false));
        assert_eq!(occlusion_event(OcclusionCallback::Changed, false, true, false), Some(true));
        assert_eq!(occlusion_event(OcclusionCallback::Changed, false, false, false), Some(true));

        // `windowDidMiniaturize:` reports occluded while minimized/hidden, but clears if a
        // deferred callback arrives after the window already deminiaturized visibly.
        assert_eq!(occlusion_event(OcclusionCallback::Miniaturized, true, true, false), Some(true));
        assert_eq!(occlusion_event(OcclusionCallback::Miniaturized, false, true, false), Some(true));
        assert_eq!(occlusion_event(OcclusionCallback::Miniaturized, false, false, false), Some(true));
        assert_eq!(occlusion_event(OcclusionCallback::Miniaturized, true, false, false), Some(false));

        // `windowDidDeminiaturize:` emits uncover only when visible and not minimized (so a
        // deferred callback landing after re-minimize while `Visible` lingers does not uncover).
        assert_eq!(occlusion_event(OcclusionCallback::Deminiaturized, true, false, false), Some(false));
        assert_eq!(occlusion_event(OcclusionCallback::Deminiaturized, true, true, false), None);
        assert_eq!(occlusion_event(OcclusionCallback::Deminiaturized, false, false, false), None);
        assert_eq!(occlusion_event(OcclusionCallback::Deminiaturized, false, true, false), None);
    }
}
