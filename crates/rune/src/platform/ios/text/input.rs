//! Hidden `RuneTextInput` (`UIView` conforming to `UITextInput`, `UIKeyInput`, and
//! `UITextInputTraits`), plus `RuneTextPosition` (`UITextPosition`), `RuneTextRange`
//! (`UITextRange`), and [`TextInputHost`] managing responder lifecycle on `RuneView`.

#![allow(unsafe_code)]

use std::cell::{Cell, RefCell};
use std::ffi::{CStr, c_void};
use std::ptr;
use std::sync::{Arc, OnceLock};

use objc2::msg_send;
use objc2::rc::{Retained, Weak};
use objc2::runtime::{AnyClass, AnyObject, AnyProtocol, Bool};
use objc2_core_foundation::{CGPoint, CGRect, CGSize};
use objc2_foundation::NSString;

use crate::platform::ios::display_link::WakeSlot;
use crate::platform::ios::host::objc::rune_subclass;
use crate::platform::ios::presses;

use super::session::{SessionEffect, SessionId};
use super::traits::TextTraits;

mod editing;
mod navigation;
mod positions;

const INPUT_BRIDGE_IVAR: &CStr = c"_runeTextBridge";

pub(super) struct TextInputBridge {
    pub(super) slot: Arc<WakeSlot>,
    pub(super) session_id: SessionId,
    pub(super) retired: Cell<bool>,
    pub(super) traits: Cell<TextTraits>,
    pub(super) input_delegate: RefCell<Option<Weak<AnyObject>>>,
    pub(super) marked_text_style: RefCell<Option<Retained<AnyObject>>>,
    pub(super) tokenizer: RefCell<Option<Retained<AnyObject>>>,
}

impl TextInputBridge {
    pub(super) fn upgrade_live(&self) -> Option<Retained<AnyObject>> {
        if self.retired.get() {
            return None;
        }
        self.slot.upgrade()
    }

    pub(super) fn delegate(&self) -> Option<Retained<AnyObject>> {
        self.input_delegate
            .borrow()
            .as_ref()
            .and_then(Weak::load)
    }
}

fn rune_text_input_class() -> &'static AnyClass {
    static CLASS: OnceLock<&'static AnyClass> = OnceLock::new();
    rune_subclass(&CLASS, c"RuneTextInput", c"UIView", |builder| {
        builder.add_ivar::<*mut c_void>(INPUT_BRIDGE_IVAR);
        if let Some(proto) = AnyProtocol::get(c"UITextInputTraits") {
            let _ = builder.add_protocol(proto);
        }
        if let Some(proto) = AnyProtocol::get(c"UIKeyInput") {
            let _ = builder.add_protocol(proto);
        }
        if let Some(proto) = AnyProtocol::get(c"UITextInput") {
            let _ = builder.add_protocol(proto);
        }
        // SAFETY: all method encodings and signatures match UIKit's `UIView`, `UIResponder`,
        // `UITextInputTraits`, `UIKeyInput`, and `UITextInput` ABI contracts.
        unsafe {
            editing::register_methods(builder);
            navigation::register_methods(builder);
        }
    })
}

pub(super) unsafe fn bridge_ptr(obj: &AnyObject) -> *mut TextInputBridge {
    let Some(ivar) = obj.class().instance_variable(INPUT_BRIDGE_IVAR) else {
        return ptr::null_mut();
    };
    let raw: *mut c_void = unsafe { *ivar.load::<*mut c_void>(obj) };
    raw.cast::<TextInputBridge>()
}

pub(super) unsafe fn set_bridge_ptr(obj: &mut AnyObject, ptr: *mut TextInputBridge) {
    if let Some(ivar) = obj.class().instance_variable(INPUT_BRIDGE_IVAR) {
        unsafe { *ivar.load_mut::<*mut c_void>(obj) = ptr.cast::<c_void>() };
    }
}

pub(super) unsafe fn with_bridge<R>(
    this: *mut AnyObject,
    f: impl FnOnce(&TextInputBridge) -> R,
) -> Option<R> {
    if this.is_null() {
        return None;
    }
    let ptr = unsafe { bridge_ptr(&*this) };
    if ptr.is_null() {
        return None;
    }
    Some(f(unsafe { &*ptr }))
}

pub(super) unsafe fn read_ns_string(raw: *mut NSString) -> String {
    if raw.is_null() {
        String::new()
    } else {
        unsafe { (&*raw).to_string() }
    }
}

/// Owns the currently attached hidden `RuneTextInput` subview for one `RuneView`.
#[derive(Default)]
pub(in crate::platform::ios) struct TextInputHost {
    current: Option<(SessionId, Retained<AnyObject>)>,
}

impl TextInputHost {
    /// Returns a strongly retained handle to the attached `RuneTextInput` subview iff it belongs
    /// to `session_id`.
    #[cfg(feature = "accessibility")]
    pub(in crate::platform::ios) fn current_responder_for(
        &self,
        session_id: SessionId,
    ) -> Option<Retained<AnyObject>> {
        self.current
            .as_ref()
            .filter(|(cur_id, _)| *cur_id == session_id)
            .map(|(_, responder)| Retained::clone(responder))
    }

    /// Returns `true` when the active `RuneTextInput` subview currently holds UIKit first
    /// responder (so `RuneView` must not steal first responder on touch-down).
    pub(in crate::platform::ios) unsafe fn is_first_responder(&self) -> bool {
        let Some((_, responder)) = self.current.as_ref() else {
            return false;
        };
        let is_first: Bool = unsafe { msg_send![&**responder, isFirstResponder] };
        is_first.as_bool()
    }

    /// Creates a fresh hidden `RuneTextInput` attached to `view` for `(id, traits)`.
    unsafe fn spawn_responder(
        view: &AnyObject,
        slot: Arc<WakeSlot>,
        id: SessionId,
        traits: TextTraits,
    ) -> Option<Retained<AnyObject>> {
        let cls = rune_text_input_class();
        let frame = CGRect {
            origin: CGPoint { x: 0.0, y: 0.0 },
            size: CGSize {
                width: 0.0,
                height: 0.0,
            },
        };
        let alloc: *mut AnyObject = unsafe { msg_send![cls, alloc] };
        let raw: *mut AnyObject = unsafe { msg_send![alloc, initWithFrame: frame] };
        let responder = unsafe { Retained::from_raw(raw)? };
        let bridge = Box::into_raw(Box::new(TextInputBridge {
            slot,
            session_id: id,
            retired: Cell::new(false),
            traits: Cell::new(traits),
            input_delegate: RefCell::new(None),
            marked_text_style: RefCell::new(None),
            tokenizer: RefCell::new(None),
        }));
        unsafe {
            set_bridge_ptr(&mut *Retained::as_ptr(&responder).cast_mut(), bridge);
            let _: () = msg_send![&*responder, setUserInteractionEnabled: false];
            let _: () = msg_send![&*responder, setOpaque: false];
            let _: () = msg_send![&*responder, setIsAccessibilityElement: false];
            let _: () = msg_send![&*responder, setAccessibilityElementsHidden: true];
            let _: () = msg_send![view, addSubview: &*responder];
        }
        Some(responder)
    }
}

/// Applies `SessionEffect`s on the UIKit main thread AFTER releasing `cell.inner`.
///
/// Retires any outgoing responder BEFORE moving first responder so synchronous UIKit callbacks
/// (`unmarkText`, `insertText:`, `deleteBackward`, `resignFirstResponder`) sent to the old
/// responder during transition reach nothing.
pub(in crate::platform::ios) unsafe fn apply_effects(
    host_cell: &RefCell<TextInputHost>,
    view: &AnyObject,
    slot: &Arc<WakeSlot>,
    effects: Vec<SessionEffect>,
    allow_reclaim_view_responder: bool,
) {
    if effects.is_empty() {
        return;
    }
    let mut retired_to_remove: Vec<(Retained<AnyObject>, bool)> = Vec::new();

    for effect in effects {
        match effect {
            SessionEffect::RetireResponder { id, resign } => {
                let taken = {
                    let Ok(mut host) = host_cell.try_borrow_mut() else {
                        continue;
                    };
                    if host.current.as_ref().is_some_and(|(cur_id, _)| *cur_id == id) {
                        host.current.take().map(|(_, obj)| obj)
                    } else {
                        None
                    }
                };
                if let Some(old) = taken {
                    // Mark retired FIRST before any UIKit message can fire back into `old`.
                    unsafe {
                        let _ = with_bridge(Retained::as_ptr(&old).cast_mut(), |b| {
                            b.retired.set(true);
                        });
                    }
                    retired_to_remove.push((old, resign));
                }
            }
            SessionEffect::OpenResponder { id, traits } => {
                let Some(responder) =
                    (unsafe { TextInputHost::spawn_responder(view, Arc::clone(slot), id, traits) })
                else {
                    continue;
                };
                let prev = {
                    let Ok(mut host) = host_cell.try_borrow_mut() else {
                        unsafe {
                            let _: () = msg_send![&*responder, removeFromSuperview];
                        }
                        continue;
                    };
                    host.current.replace((id, Retained::clone(&responder)))
                };
                if let Some((_, old)) = prev {
                    unsafe {
                        let _ = with_bridge(Retained::as_ptr(&old).cast_mut(), |b| {
                            b.retired.set(true);
                        });
                    }
                    retired_to_remove.push((old, false));
                }
                // SAFETY: neither `cell.inner` nor `host_cell` is borrowed during UIKit's
                // synchronous `becomeFirstResponder` callbacks.
                let _: Bool = unsafe { msg_send![&*responder, becomeFirstResponder] };
            }
            SessionEffect::ReopenResponder { id } => {
                let responder = {
                    let Ok(host) = host_cell.try_borrow() else {
                        continue;
                    };
                    host.current
                        .as_ref()
                        .filter(|(cur_id, _)| *cur_id == id)
                        .map(|(_, obj)| Retained::clone(obj))
                };
                if let Some(responder) = responder {
                    let became: Bool = unsafe { msg_send![&*responder, becomeFirstResponder] };
                    _ = became;
                }
            }
            SessionEffect::DismissResponder { id } => {
                let responder = {
                    let Ok(host) = host_cell.try_borrow() else {
                        continue;
                    };
                    host.current
                        .as_ref()
                        .filter(|(cur_id, _)| *cur_id == id)
                        .map(|(_, obj)| Retained::clone(obj))
                };
                if let Some(responder) = responder {
                    let was_first: Bool = unsafe { msg_send![&*responder, isFirstResponder] };
                    if was_first.as_bool() {
                        let resigned: Bool = unsafe { msg_send![&*responder, resignFirstResponder] };
                        _ = resigned;
                        if allow_reclaim_view_responder {
                            let window: *mut AnyObject = unsafe { msg_send![view, window] };
                            if !window.is_null() {
                                unsafe {
                                    presses::ensure_first_responder(
                                        view as *const AnyObject as *mut AnyObject,
                                    );
                                }
                            }
                        }
                    }
                }
            }
            SessionEffect::ReloadTraits { id, traits } => {
                let responder = {
                    let Ok(host) = host_cell.try_borrow() else {
                        continue;
                    };
                    host.current
                        .as_ref()
                        .filter(|(cur_id, _)| *cur_id == id)
                        .map(|(_, obj)| Retained::clone(obj))
                };
                if let Some(responder) = responder {
                    unsafe {
                        let _ = with_bridge(Retained::as_ptr(&responder).cast_mut(), |b| {
                            b.traits.set(traits);
                        });
                        let _: () = msg_send![&*responder, reloadInputViews];
                    }
                }
            }
            SessionEffect::NotifyDocumentChanged { id } => {
                let responder = {
                    let Ok(host) = host_cell.try_borrow() else {
                        continue;
                    };
                    host.current
                        .as_ref()
                        .filter(|(cur_id, _)| *cur_id == id)
                        .map(|(_, obj)| Retained::clone(obj))
                };
                if let Some(responder) = responder {
                    let delegate = unsafe {
                        with_bridge(Retained::as_ptr(&responder).cast_mut(), |b| b.delegate())
                            .flatten()
                    };
                    if let Some(delegate) = delegate {
                        unsafe {
                            let _: () = msg_send![&*delegate, selectionWillChange: &*responder];
                            let _: () = msg_send![&*delegate, textWillChange: &*responder];
                            let _: () = msg_send![&*delegate, textDidChange: &*responder];
                            let _: () = msg_send![&*delegate, selectionDidChange: &*responder];
                        }
                    }
                }
            }
        }
    }

    // Tear down retired responders AFTER any new responder became first responder so the
    // keyboard transitions smoothly between fields without dismissing and re-presenting.
    for (old, resign) in retired_to_remove {
        let was_first: Bool = unsafe { msg_send![&*old, isFirstResponder] };
        if resign && was_first.as_bool() {
            let _: Bool = unsafe { msg_send![&*old, resignFirstResponder] };
        }
        unsafe {
            let _: () = msg_send![&*old, removeFromSuperview];
        }
        if resign && was_first.as_bool() && allow_reclaim_view_responder {
            let window: *mut AnyObject = unsafe { msg_send![view, window] };
            if !window.is_null() {
                unsafe { presses::ensure_first_responder(view as *const AnyObject as *mut AnyObject) };
            }
        }
    }
}
