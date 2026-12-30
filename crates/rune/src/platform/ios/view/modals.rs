//! Deferred modal sheet presentation and answer delivery for `RuneView` (document/photo pickers,
//! share sheets, dictionary look-up, and opt-in Apple Pay).

#![allow(unsafe_code)]

use std::sync::Arc;

use rune_objc::{AnyObject, Retained};

use crate::file_dialog::DialogOutcome;
use crate::platform::ios::display_link::WakeSlot;
use crate::platform::ios::files::{self, ActivePicker, SecurityScopedGuard};
use crate::platform::ios::machine::Event;
use crate::platform::ios::photos::{self, ActivePhotoPicker};
use crate::platform::ios::picker::IosModalPick;

use super::{ViewCell, cell_ptr, lookup, share, step_view_retained};

pub(super) enum ActiveModalPicker {
    Document(ActivePicker),
    Photos(ActivePhotoPicker),
}

impl ActiveModalPicker {
    pub(super) fn id(&self) -> u64 {
        match self {
            Self::Document(p) => p.id,
            Self::Photos(p) => p.id,
        }
    }

    fn is_pending(&self) -> bool {
        match self {
            Self::Document(p) => p.is_pending(),
            Self::Photos(p) => p.is_pending(),
        }
    }

    pub(super) fn dismiss_and_cleanup(self) {
        match self {
            Self::Document(p) => p.dismiss_and_cleanup(),
            Self::Photos(p) => p.dismiss_and_cleanup(),
        }
    }
}

#[derive(Default)]
pub(super) struct PendingModal {
    pub(super) pick: Option<(Arc<WakeSlot>, IosModalPick)>,
    pub(super) share: Option<crate::share::Shown>,
    pub(super) auth: Option<crate::auth_session::Shown>,
    pub(super) look_up: Option<crate::LookUpRequest>,
    #[cfg(feature = "pay")]
    pub(super) payment: Option<(Arc<WakeSlot>, u64, crate::PaymentRequest)>,
}

impl PendingModal {
    pub(super) fn merge(&mut self, other: Self) {
        if self.pick.is_none() {
            self.pick = other.pick;
        }
        if self.share.is_none() {
            self.share = other.share;
        }
        if self.auth.is_none() {
            self.auth = other.auth;
        }
        if self.look_up.is_none() {
            self.look_up = other.look_up;
        }
        #[cfg(feature = "pay")]
        if self.payment.is_none() {
            self.payment = other.payment;
        }
    }

    pub(super) fn clear(&mut self) {
        self.pick = None;
        self.share = None;
        self.auth = None;
        self.look_up = None;
        #[cfg(feature = "pay")]
        {
            self.payment = None;
        }
    }
}

/// Presents pending modals after releasing `cell.pump` and `cell.inner` so UIKit re-entrancy
/// during modal presentation can never double-borrow or block.
pub(super) unsafe fn present_pending(
    view: &Retained<AnyObject>,
    cell: *const ViewCell,
    pending: PendingModal,
) {
    if let Some((slot, req)) = pending.pick {
        let id = req.id();
        let presented = match req {
            IosModalPick::Document(doc) => {
                // SAFETY: `view` is strongly retained on the main thread and `cell.inner` is unborrowed.
                unsafe { files::present_picker(&**view, slot, doc) }.map(ActiveModalPicker::Document)
            }
            IosModalPick::Photos(photo) => {
                // SAFETY: `view` is strongly retained on the main thread and `cell.inner` is unborrowed.
                unsafe { photos::present_photo_picker(&**view, slot, photo) }
                    .map(ActiveModalPicker::Photos)
            }
        };
        match presented {
            Ok(active) => {
                if active.is_pending() {
                    // SAFETY: `cell` remains owned by `view` on the main thread.
                    if let Ok(mut guard) = (unsafe { (*cell).inner.try_borrow_mut() })
                        && let Some(inner) = guard.as_mut()
                    {
                        if inner.state.destroyed {
                            drop(guard);
                            active.dismiss_and_cleanup();
                        } else {
                            inner.active_picker = Some(active);
                        }
                    } else {
                        active.dismiss_and_cleanup();
                    }
                }
            }
            Err(outcome) => {
                // SAFETY: `view` is strongly retained on the main thread and unborrowed.
                unsafe { deliver_file_dialog_answer(view, id, outcome, Vec::new()) };
            }
        }
    }
    if let Some(shown) = pending.share {
        // SAFETY: `view` is strongly retained on the main thread and `cell.inner` is unborrowed.
        unsafe { share::present(&**view, shown) };
    }
    if let Some(shown) = pending.auth {
        // SAFETY: `view` is strongly retained on the main thread and `cell.inner` is unborrowed.
        unsafe { crate::platform::ios::browser::present_auth_session(&**view, shown) };
    }
    if let Some(req) = pending.look_up {
        // SAFETY: `view` is strongly retained on the main thread and `cell.inner` is unborrowed.
        unsafe { lookup::present(&**view, req) };
    }
    #[cfg(feature = "pay")]
    if let Some((slot, id, request)) = pending.payment {
        // SAFETY: `view` is strongly retained on the main thread and `cell.inner` is unborrowed.
        match unsafe { crate::platform::ios::pay::present_payment(slot, id, request) } {
            Ok(active) => {
                if active.is_pending() {
                    // SAFETY: `cell` remains owned by `view` on the main thread.
                    if let Ok(mut guard) = (unsafe { (*cell).inner.try_borrow_mut() })
                        && let Some(inner) = guard.as_mut()
                    {
                        if inner.state.destroyed {
                            drop(guard);
                            active.dismiss_and_cleanup();
                        } else {
                            inner.active_payment = Some(active);
                        }
                    } else {
                        active.dismiss_and_cleanup();
                    }
                }
            }
            Err(result) => {
                // SAFETY: `view` is strongly retained on the main thread and unborrowed.
                unsafe { deliver_payment_answer(view, id, result) };
            }
        }
    }
}

/// Delivers a completed or cancelled iOS document picker outcome back to `RuneView`, storing
/// path-based security-scoped URL guards and waking the runtime so the callback runs next frame.
pub(in crate::platform::ios) unsafe fn deliver_file_dialog_answer(
    view: &Retained<AnyObject>,
    id: u64,
    outcome: DialogOutcome,
    path_guards: Vec<SecurityScopedGuard>,
) {
    // SAFETY: `view` is a strongly retained live `RuneView` on the main thread.
    let cell = unsafe { cell_ptr(&**view) };
    if cell.is_null() {
        return;
    }
    {
        // SAFETY: `cell` stays alive while `view` is retained on the main thread.
        let Ok(mut guard) = (unsafe { (*cell).inner.try_borrow_mut() }) else {
            return;
        };
        let Some(inner) = guard.as_mut() else {
            return;
        };
        if inner.active_picker.as_ref().is_some_and(|p| p.id() == id) {
            inner.active_picker = None;
        }
        for scope in path_guards {
            let path = scope.path().clone();
            inner.security_scopes.track(path, scope);
        }
        inner.app.answer_file_dialog(id, outcome);
    }
    // SAFETY: `view` is strongly retained on the main thread; wake so the callback runs next frame.
    unsafe { step_view_retained(view, Event::Wake) };
}

/// Delivers a completed, cancelled, or failed Apple Pay outcome back to `RuneView` and wakes the
/// runtime so the callback runs next frame.
#[cfg(feature = "pay")]
pub(in crate::platform::ios) unsafe fn deliver_payment_answer(
    view: &Retained<AnyObject>,
    id: u64,
    result: crate::PaymentResult,
) {
    // SAFETY: `view` is a strongly retained live `RuneView` on the main thread.
    let cell = unsafe { cell_ptr(&**view) };
    if cell.is_null() {
        return;
    }
    {
        // SAFETY: `cell` stays alive while `view` is retained on the main thread.
        let Ok(mut guard) = (unsafe { (*cell).inner.try_borrow_mut() }) else {
            return;
        };
        let Some(inner) = guard.as_mut() else {
            return;
        };
        if inner.active_payment.as_ref().is_some_and(|p| p.id == id) {
            inner.active_payment = None;
        }
        inner.app.answer_payment(id, result);
    }
    // SAFETY: `view` is strongly retained on the main thread; wake so the callback runs next frame.
    unsafe { step_view_retained(view, Event::Wake) };
}
