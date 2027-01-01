//! OLE `IDropTarget` registration for native Win32 popup `HWND`s.
//!
//! Reuses [`crate::platform::win32::drop_target`] so mapped, non-passive popups with live file or
//! text drop handlers intercept OLE drags directly instead of letting `DoDragDrop` walk up to the
//! owner window beneath them. Steps are pushed straight into [`Win32EventInbox`] in arrival order,
//! while the host waker is deferred onto the popup's message queue via [`WM_POPUP_DROP_WAKE`] so
//! host code never runs re-entrantly inside an OLE `IDropTarget` callback.

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use rune_win32::Win32::Foundation::HWND;
use rune_win32::Win32::UI::WindowsAndMessaging::{PostMessageW, WM_APP};

use crate::el::DropFeedback;
use crate::platform::win32::drop_target::{
    DropInterest, DropTarget, HwndDropOptions, install_hwnd_with, set_feedback_for,
    set_interest_for,
};
use crate::popup::PopupId;
use crate::popup::host::backend::PopupDropInterest;
use crate::window::FileStep;

use super::Win32PopupBackend;
use super::input::{PopupWindowData, Win32EventInbox};

/// Private message posted to a popup `HWND` to wake its [`Win32EventInbox`] after an OLE
/// `IDropTarget` callback returns.
pub(super) const WM_POPUP_DROP_WAKE: u32 = WM_APP + 1;

/// Per-popup OLE drop-target guard and coalesced deferred-wake flag stored inside
/// [`PopupWindowData`] so `WM_DESTROY` revokes the target immediately on external destruction.
#[derive(Default)]
pub(super) struct PopupDropSlot {
    guard: RefCell<Option<DropTarget>>,
    wake_pending: Cell<bool>,
}

impl PopupDropSlot {
    pub(super) fn key(&self) -> Option<(isize, u64)> {
        self.guard.borrow().as_ref().map(|g| (g.hwnd, g.token))
    }

    pub(super) fn set(&self, next: Option<DropTarget>) {
        // Release the `RefCell` borrow before dropping any previous guard (`RevokeDragDrop` and
        // COM cleanup run inside `DropTarget::drop`).
        let prev = std::mem::replace(&mut *self.guard.borrow_mut(), next);
        drop(prev);
    }

    pub(super) fn clear(&self) {
        let prev = self.guard.borrow_mut().take();
        self.wake_pending.set(false);
        drop(prev);
    }

    #[allow(unsafe_code)]
    fn schedule_wake(&self, hwnd: HWND) {
        if self.wake_pending.replace(true) {
            return;
        }
        // SAFETY: posts a payload-free private message to our own live UI-thread popup `HWND` so
        // the host waker runs outside the active OLE `IDropTarget` callback.
        let posted = unsafe { PostMessageW(hwnd, WM_POPUP_DROP_WAKE, 0, 0) } != 0;
        if !posted {
            self.wake_pending.set(false);
        }
    }

    pub(super) fn on_wake(&self, inbox: &Win32EventInbox) {
        self.wake_pending.set(false);
        inbox.wake();
    }
}

fn to_drop_interest(interest: PopupDropInterest) -> DropInterest {
    DropInterest {
        files: interest.files,
        text: interest.text,
    }
}

fn install_popup_drop_target(
    hwnd: HWND,
    data: &Rc<PopupWindowData>,
    interest: DropInterest,
) -> Option<DropTarget> {
    let weak_scale = Rc::downgrade(data);
    let scale: Rc<dyn Fn() -> f32> =
        Rc::new(move || weak_scale.upgrade().map_or(0.0, |d| d.scale.get()));

    let weak_step = Rc::downgrade(data);
    let on_step: Rc<dyn Fn(FileStep) -> bool> = Rc::new(move |step| {
        let Some(data) = weak_step.upgrade() else {
            return false;
        };
        if data.is_destroyed() || data.is_closing() {
            return false;
        }
        if !data.inbox().push_file_drop(data.id, step) {
            return false;
        }
        data.drop_target.schedule_wake(hwnd);
        true
    });

    install_hwnd_with(
        hwnd,
        HwndDropOptions {
            interest,
            scale: Some(scale),
            on_step: Some(on_step),
        },
    )
}

impl Win32PopupBackend {
    pub(super) fn apply_drop_interest(&mut self, id: PopupId, interest: PopupDropInterest) {
        let Some((hwnd, data)) = self
            .popups
            .get(&id)
            .map(|entry| (entry.hwnd, Rc::clone(&entry.window_data)))
        else {
            return;
        };
        if hwnd.is_null()
            || interest.is_empty()
            || data.passive
            || data.is_destroyed()
            || data.is_closing()
        {
            data.clear_drop_target();
            return;
        }
        let mapped = to_drop_interest(interest);
        if let Some((key, token)) = data.drop_target_key() {
            set_interest_for(key, token, mapped);
            return;
        }
        let guard = install_popup_drop_target(hwnd, &data, mapped);
        if data.is_destroyed() || data.is_closing() {
            drop(guard);
            return;
        }
        data.drop_target.set(guard);
    }

    pub(super) fn apply_drop_feedback(&mut self, id: PopupId, feedback: Option<&DropFeedback>) {
        let Some((key, token)) = self
            .popups
            .get(&id)
            .and_then(|entry| entry.window_data.drop_target_key())
        else {
            return;
        };
        set_feedback_for(key, token, feedback);
    }
}
