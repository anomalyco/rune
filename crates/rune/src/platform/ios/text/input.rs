//! Hidden `RuneTextInput` (`UIView` conforming to `UITextInput`, `UIKeyInput`, and
//! `UITextInputTraits`), plus `RuneTextPosition` (`UITextPosition`), `RuneTextRange`
//! (`UITextRange`), and [`TextInputHost`] managing responder lifecycle on `RuneView`.

#![allow(unsafe_code)]

use std::cell::{Cell, RefCell};
use std::ffi::{CStr, c_void};
use std::ptr;
use std::sync::{Arc, OnceLock};

use rune_objc::{
    AnyObject, BOOL, CGRect, Class, NO, Retained, Weak, YES, from_objc_bool, ivar_ptr_mut,
    msg_send,
};

use crate::platform::ios::display_link::WakeSlot;
use crate::platform::ios::host::objc::{lookup_protocol, read_nsstring_opt, rune_subclass};
use crate::platform::ios::presses;
use crate::platform::ios::view::{mutate_text_session, query_text_session};

use super::session::{SessionEffect, SessionId};
use super::traits::{TextTraits, UI_WRITING_TOOLS_BEHAVIOR_NONE, UI_WRITING_TOOLS_RESULT_DEFAULT};
use super::writing_tools::WritingToolsCoordinatorHost;

mod editing;
mod navigation;
mod positions;

const INPUT_BRIDGE_IVAR: &CStr = c"_runeTextBridge";

pub(super) struct TextInputBridge {
    pub(super) slot: Arc<WakeSlot>,
    pub(super) session_id: SessionId,
    pub(super) retired: Cell<bool>,
    pub(super) suppress_option_ime: Cell<bool>,
    pub(super) in_will_change: Cell<bool>,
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

fn rune_text_input_class() -> &'static Class {
    static CLASS: OnceLock<&'static Class> = OnceLock::new();
    rune_subclass(&CLASS, c"RuneTextInput", c"UIView", |builder| {
        if let Some(proto) = lookup_protocol(c"UITextInputTraits") {
            let _ = builder.add_protocol(proto);
        }
        if let Some(proto) = lookup_protocol(c"UIKeyInput") {
            let _ = builder.add_protocol(proto);
        }
        if let Some(proto) = lookup_protocol(c"UITextInput") {
            let _ = builder.add_protocol(proto);
        }
        // SAFETY: all ivar/method encodings and signatures match UIKit's `UIView`, `UIResponder`,
        // `UITextInputTraits`, `UIKeyInput`, and `UITextInput` ABI contracts.
        unsafe {
            builder.add_ivar::<*mut c_void>(INPUT_BRIDGE_IVAR, c"^v");
            editing::register_methods(builder);
            navigation::register_methods(builder);
            super::adaptive_glyph::register_methods(builder);
        }
    })
}

pub(super) unsafe fn bridge_ptr(obj: &AnyObject) -> *mut TextInputBridge {
    // SAFETY: `_runeTextBridge` is registered as `*mut c_void` on `RuneTextInput`.
    let Some(slot) =
        (unsafe { ivar_ptr_mut::<*mut c_void>(ptr::from_ref(obj).cast_mut(), INPUT_BRIDGE_IVAR) })
    else {
        return ptr::null_mut();
    };
    // SAFETY: `slot` points to the initialized `*mut c_void` ivar.
    unsafe { slot.read() }.cast::<TextInputBridge>()
}

pub(super) unsafe fn set_bridge_ptr(obj: &AnyObject, value: *mut TextInputBridge) {
    // SAFETY: `_runeTextBridge` is registered as `*mut c_void` on `RuneTextInput`.
    if let Some(slot) =
        unsafe { ivar_ptr_mut::<*mut c_void>(ptr::from_ref(obj).cast_mut(), INPUT_BRIDGE_IVAR) }
    {
        // SAFETY: `slot` points to the `*mut c_void` ivar.
        unsafe { slot.write(value.cast::<c_void>()) };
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

pub(super) unsafe fn read_ns_string(raw: *mut AnyObject) -> String {
    // SAFETY: caller guarantees `raw` is null or a live `NSString *`.
    unsafe { read_nsstring_opt(raw) }.unwrap_or_default()
}

pub(super) unsafe fn read_text_range_for(
    obj: *mut AnyObject,
    expected: SessionId,
) -> Option<(usize, usize)> {
    // SAFETY: caller guarantees `obj` is null or a live Objective-C object on the main thread.
    unsafe { positions::read_range_for(obj, expected) }
}

/// Owns the currently attached hidden `RuneTextInput` subview for one `RuneView`.
#[derive(Default)]
pub(in crate::platform::ios) struct TextInputHost {
    current: Option<(SessionId, Retained<AnyObject>)>,
    writing_tools: Option<(SessionId, WritingToolsCoordinatorHost)>,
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
        // SAFETY: `responder` is a live main-thread `RuneTextInput`.
        let is_first: BOOL = unsafe { msg_send![&**responder, isFirstResponder] };
        from_objc_bool(is_first)
    }

    /// Updates whether the active `RuneTextInput` ignores UIKit text-input mutations while an
    /// `ime_option_as_alt` Option key is held.
    pub(in crate::platform::ios) fn set_suppress_option_ime(&self, suppress: bool) {
        let Some((_, responder)) = self.current.as_ref() else {
            return;
        };
        // SAFETY: `responder` is a live main-thread `RuneTextInput` retained by `self.current`.
        unsafe {
            let _ = with_bridge(responder.as_ptr(), |b| {
                b.suppress_option_ime.set(suppress);
            });
        }
    }

    /// Creates a fresh hidden `RuneTextInput` attached to `view` for `(id, traits)`.
    unsafe fn spawn_responder(
        view: &AnyObject,
        slot: Arc<WakeSlot>,
        id: SessionId,
        traits: TextTraits,
    ) -> Option<Retained<AnyObject>> {
        let cls = rune_text_input_class();
        let frame = CGRect::default();
        let alloc: *mut AnyObject = unsafe { msg_send![cls, alloc] };
        let raw: *mut AnyObject = unsafe { msg_send![alloc, initWithFrame: frame] };
        // SAFETY: `raw` is null or a +1 owned `RuneTextInput` from `initWithFrame:`.
        let responder = unsafe { Retained::from_retained(raw)? };
        let bridge = Box::into_raw(Box::new(TextInputBridge {
            slot,
            session_id: id,
            retired: Cell::new(false),
            suppress_option_ime: Cell::new(false),
            in_will_change: Cell::new(false),
            traits: Cell::new(traits),
            input_delegate: RefCell::new(None),
            marked_text_style: RefCell::new(None),
            tokenizer: RefCell::new(None),
        }));
        unsafe {
            set_bridge_ptr(&responder, bridge);
            let _: () = msg_send![&*responder, setUserInteractionEnabled: NO];
            let _: () = msg_send![&*responder, setOpaque: NO];
            let _: () = msg_send![&*responder, setIsAccessibilityElement: NO];
            let _: () = msg_send![&*responder, setAccessibilityElementsHidden: YES];
            let _: () = msg_send![view, addSubview: responder.as_ptr()];
        }
        Some(responder)
    }
}

/// Clears any cached Writing Tools context for `id` whose revision no longer matches
/// `current_revision` and stops the coordinator outside `host_cell` and `cell.inner` borrows.
pub(in crate::platform::ios) unsafe fn invalidate_stale_writing_tools(
    host_cell: &RefCell<TextInputHost>,
    id: SessionId,
    current_revision: Option<u64>,
) {
    let (responder, taken_wt) = {
        let Ok(mut host) = host_cell.try_borrow_mut() else {
            return;
        };
        let is_stale = host.writing_tools.as_ref().is_some_and(|(cur_id, wt)| {
            // SAFETY: main thread; pure Rust check with no Objective-C calls.
            *cur_id == id && unsafe { wt.is_context_stale(current_revision) }
        });
        if !is_stale {
            return;
        }
        let responder = host
            .current
            .as_ref()
            .filter(|(cur_id, _)| *cur_id == id)
            .map(|(_, obj)| Retained::clone(obj));
        (responder, host.writing_tools.take().map(|(_, wt)| wt))
    };
    let Some(mut wt) = taken_wt else {
        return;
    };
    // SAFETY: main thread with no `cell.inner` or `host_cell` borrow held.
    unsafe { wt.invalidate_if_stale(current_revision) };
    if let Ok(mut host) = host_cell.try_borrow_mut()
        && host.current.as_ref().is_some_and(|(cur_id, _)| *cur_id == id)
        && host.writing_tools.is_none()
    {
        host.writing_tools = Some((id, wt));
    } else if let Some(responder) = responder {
        // SAFETY: session rotated reentrantly during `stopWritingTools`; detach stale coordinator.
        unsafe { wt.detach(&responder) };
    } else {
        // SAFETY: main thread teardown of an orphaned coordinator.
        unsafe { wt.retire_and_stop() };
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
                let (taken, old_wt) = {
                    let Ok(mut host) = host_cell.try_borrow_mut() else {
                        continue;
                    };
                    let old_wt = if host.writing_tools.as_ref().is_some_and(|(cur_id, _)| *cur_id == id) {
                        host.writing_tools.take().map(|(_, wt)| wt)
                    } else {
                        None
                    };
                    let taken = if host.current.as_ref().is_some_and(|(cur_id, _)| *cur_id == id) {
                        host.current.take().map(|(_, obj)| obj)
                    } else {
                        None
                    };
                    (taken, old_wt)
                };
                if let Some(old) = taken {
                    // Mark retired FIRST before any UIKit message can fire back into `old`.
                    // SAFETY: `old` is a live retained `RuneTextInput` on the main thread.
                    unsafe {
                        let _ = with_bridge(old.as_ptr(), |b| {
                            b.retired.set(true);
                        });
                    }
                    if let Some(mut wt) = old_wt {
                        // SAFETY: `old` is a live retained `RuneTextInput` on the main thread; no borrows held.
                        unsafe { wt.detach(&old) };
                    }
                    retired_to_remove.push((old, resign));
                } else if let Some(mut wt) = old_wt {
                    // SAFETY: main thread teardown of an orphaned coordinator.
                    unsafe { wt.retire_and_stop() };
                }
            }
            SessionEffect::OpenResponder { id, traits } => {
                // SAFETY: main thread with live `view`; no `cell.inner` or `host_cell` borrow held.
                let Some(responder) =
                    (unsafe { TextInputHost::spawn_responder(view, Arc::clone(slot), id, traits) })
                else {
                    continue;
                };
                let new_wt = if traits.writing_tools_enabled() {
                    // SAFETY: `responder` and `view` are live main-thread `UIView`s; no borrows held.
                    unsafe {
                        WritingToolsCoordinatorHost::attach(
                            &responder,
                            view,
                            Arc::clone(slot),
                            id,
                            traits,
                        )
                    }
                } else {
                    None
                };
                let (prev, prev_wt) = {
                    let Ok(mut host) = host_cell.try_borrow_mut() else {
                        if let Some(mut wt) = new_wt {
                            // SAFETY: `responder` is a live main-thread `RuneTextInput`.
                            unsafe { wt.detach(&responder) };
                        }
                        // SAFETY: `responder` was just attached to `view` on the main thread.
                        unsafe {
                            let _: () = msg_send![&*responder, removeFromSuperview];
                        }
                        continue;
                    };
                    let prev_wt = host.writing_tools.take();
                    if let Some(wt) = new_wt {
                        host.writing_tools = Some((id, wt));
                    }
                    (host.current.replace((id, Retained::clone(&responder))), prev_wt)
                };
                if let Some((old_id, old)) = prev {
                    // SAFETY: `old` is a live retained `RuneTextInput` on the main thread.
                    unsafe {
                        let _ = with_bridge(old.as_ptr(), |b| {
                            b.retired.set(true);
                        });
                    }
                    if let Some((wt_id, mut wt)) = prev_wt {
                        if wt_id == old_id {
                            // SAFETY: `old` is a live retained `RuneTextInput`; no borrows held.
                            unsafe { wt.detach(&old) };
                        } else {
                            // SAFETY: main thread teardown of an older session's coordinator.
                            unsafe { wt.retire_and_stop() };
                        }
                    }
                    retired_to_remove.push((old, false));
                } else if let Some((_, mut wt)) = prev_wt {
                    // SAFETY: main thread teardown of an orphaned coordinator.
                    unsafe { wt.retire_and_stop() };
                }
                // SAFETY: neither `cell.inner` nor `host_cell` is borrowed during UIKit's
                // synchronous `becomeFirstResponder` callbacks.
                let _: BOOL = unsafe { msg_send![&*responder, becomeFirstResponder] };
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
                    // SAFETY: `responder` is a live main-thread `RuneTextInput` with no borrows held.
                    let became: BOOL = unsafe { msg_send![&*responder, becomeFirstResponder] };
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
                    // SAFETY: `responder` is a live main-thread `RuneTextInput`.
                    let was_first: BOOL = unsafe { msg_send![&*responder, isFirstResponder] };
                    if from_objc_bool(was_first) {
                        // SAFETY: `responder` is a live main-thread `RuneTextInput`.
                        let resigned: BOOL = unsafe { msg_send![&*responder, resignFirstResponder] };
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
                let (responder, existing_wt) = {
                    let Ok(mut host) = host_cell.try_borrow_mut() else {
                        continue;
                    };
                    let responder = host
                        .current
                        .as_ref()
                        .filter(|(cur_id, _)| *cur_id == id)
                        .map(|(_, obj)| Retained::clone(obj));
                    let existing_wt = if responder.is_some()
                        && host.writing_tools.as_ref().is_some_and(|(cur_id, _)| *cur_id == id)
                    {
                        host.writing_tools.take().map(|(_, wt)| wt)
                    } else {
                        None
                    };
                    (responder, existing_wt)
                };
                if let Some(responder) = responder {
                    // SAFETY: `responder` is a live retained `RuneTextInput` on the main thread.
                    unsafe {
                        let _ = with_bridge(responder.as_ptr(), |b| {
                            b.traits.set(traits);
                        });
                    }
                    let mut updated_wt = if traits.writing_tools_enabled() {
                        match existing_wt {
                            Some(wt) => {
                                // SAFETY: main thread, no borrows held; updates coordinator policy.
                                unsafe { wt.update_traits(traits) };
                                Some(wt)
                            }
                            None => {
                                // SAFETY: `responder` and `view` are live main-thread `UIView`s; no borrows held.
                                unsafe {
                                    WritingToolsCoordinatorHost::attach(
                                        &responder,
                                        view,
                                        Arc::clone(slot),
                                        id,
                                        traits,
                                    )
                                }
                            }
                        }
                    } else {
                        if let Some(mut wt) = existing_wt {
                            // SAFETY: `responder` is a live retained `RuneTextInput`; no borrows held.
                            unsafe { wt.detach(&responder) };
                        }
                        None
                    };
                    if let Ok(mut host) = host_cell.try_borrow_mut()
                        && host.current.as_ref().is_some_and(|(cur_id, _)| *cur_id == id)
                    {
                        if let Some(wt) = updated_wt.take() {
                            host.writing_tools = Some((id, wt));
                        }
                    }
                    if let Some(mut stale) = updated_wt {
                        // SAFETY: session rotated reentrantly during `attach`; detach stale coordinator.
                        unsafe { stale.detach(&responder) };
                    }
                    // SAFETY: `responder` is a live retained `RuneTextInput`; no borrows held.
                    let _: () = unsafe { msg_send![&*responder, reloadInputViews] };
                }
            }
            SessionEffect::DisableWritingTools { id } => {
                let (responder, old_wt) = {
                    let Ok(mut host) = host_cell.try_borrow_mut() else {
                        continue;
                    };
                    let responder = host
                        .current
                        .as_ref()
                        .filter(|(cur_id, _)| *cur_id == id)
                        .map(|(_, obj)| Retained::clone(obj));
                    let old_wt = if host
                        .writing_tools
                        .as_ref()
                        .is_some_and(|(cur_id, _)| *cur_id == id)
                    {
                        host.writing_tools.take().map(|(_, wt)| wt)
                    } else {
                        None
                    };
                    (responder, old_wt)
                };
                if let Some(responder) = responder {
                    // SAFETY: `responder` is a live retained `RuneTextInput` on the main thread.
                    unsafe {
                        let _ = with_bridge(responder.as_ptr(), |b| {
                            let mut traits = b.traits.get();
                            traits.writing_tools_behavior = UI_WRITING_TOOLS_BEHAVIOR_NONE;
                            traits.allowed_writing_tools_result_options =
                                UI_WRITING_TOOLS_RESULT_DEFAULT;
                            b.traits.set(traits);
                        });
                    }
                    if let Some(mut wt) = old_wt {
                        // SAFETY: `responder` is a live retained `RuneTextInput`; no borrows held.
                        unsafe { wt.detach(&responder) };
                    }
                } else if let Some(mut wt) = old_wt {
                    // SAFETY: main thread teardown of an orphaned coordinator.
                    unsafe { wt.retire_and_stop() };
                }
            }
            SessionEffect::DisableAdaptiveImageGlyph { id } => {
                let responder = host_cell.try_borrow().ok().and_then(|host| {
                    host.current
                        .as_ref()
                        .filter(|(cur_id, _)| *cur_id == id)
                        .map(|(_, obj)| Retained::clone(obj))
                });
                if let Some(responder) = responder {
                    // SAFETY: `responder` is a live retained `RuneTextInput` on the main thread.
                    unsafe {
                        let _ = with_bridge(responder.as_ptr(), |b| {
                            let mut traits = b.traits.get();
                            traits.supports_adaptive_image_glyph = false;
                            b.traits.set(traits);
                        });
                    }
                }
            }
            SessionEffect::NotifyDocumentChanged { id } => {
                let has_wt = host_cell.try_borrow().ok().is_some_and(|h| {
                    h.writing_tools
                        .as_ref()
                        .is_some_and(|(cur_id, _)| *cur_id == id)
                });
                if has_wt {
                    let current_rev = slot.upgrade().and_then(|v| {
                        // SAFETY: `v` is a strongly retained live `RuneView` on the main thread.
                        unsafe { query_text_session(&v, id, |s| s.doc.text_revision()) }
                    });
                    // SAFETY: main thread with no `cell.inner` or `host_cell` borrow held.
                    unsafe { invalidate_stale_writing_tools(host_cell, id, current_rev) };
                }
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
                        with_bridge(responder.as_ptr(), |b| b.delegate())
                            .flatten()
                    };
                    if let Some(delegate) = delegate {
                        let live_view = slot.upgrade();
                        unsafe {
                            // Present the pre-reconcile shadow document during `*WillChange:` and
                            // ignore re-entrant `setSelectedTextRange:` collapses (for example when
                            // UIKit accepts a pending autocorrection inside `selectionWillChange:`),
                            // then restore the reconciled document before `*DidChange:`.
                            let prev_doc = live_view
                                .as_ref()
                                .and_then(|v| query_text_session(v, id, |s| s.take_prev_doc()))
                                .flatten();
                            let mut restored = None;
                            if let (Some(v), Some(prev)) = (live_view.as_ref(), prev_doc) {
                                let prev_rev = prev.text_revision();
                                mutate_text_session(v, id, |doc| {
                                    if prev.is_composing() == doc.is_composing() {
                                        let next = std::mem::replace(doc, prev);
                                        restored = Some((next, prev_rev));
                                    }
                                    Vec::new()
                                });
                            }
                            let _ = with_bridge(responder.as_ptr(), |b| b.in_will_change.set(true));
                            let _: () =
                                msg_send![&*delegate, selectionWillChange: responder.as_ptr()];
                            let _: () = msg_send![&*delegate, textWillChange: responder.as_ptr()];
                            let _ = with_bridge(responder.as_ptr(), |b| b.in_will_change.set(false));
                            if let (Some(v), Some((next, prev_rev))) = (live_view.as_ref(), restored) {
                                mutate_text_session(v, id, |doc| {
                                    if doc.text_revision() == prev_rev {
                                        *doc = next;
                                    }
                                    Vec::new()
                                });
                            }
                            let _: () = msg_send![&*delegate, textDidChange: responder.as_ptr()];
                            let _: () =
                                msg_send![&*delegate, selectionDidChange: responder.as_ptr()];
                        }
                    }
                }
            }
        }
    }

    // Tear down retired responders AFTER any new responder became first responder so the
    // keyboard transitions smoothly between fields without dismissing and re-presenting.
    for (old, resign) in retired_to_remove {
        // SAFETY: `old` is a live retained `RuneTextInput` on the main thread.
        let was_first: BOOL = unsafe { msg_send![&*old, isFirstResponder] };
        if resign && from_objc_bool(was_first) {
            // SAFETY: `old` is a live retained `RuneTextInput` on the main thread.
            let _: BOOL = unsafe { msg_send![&*old, resignFirstResponder] };
        }
        unsafe {
            let _: () = msg_send![&*old, removeFromSuperview];
        }
        if resign && from_objc_bool(was_first) && allow_reclaim_view_responder {
            let window: *mut AnyObject = unsafe { msg_send![view, window] };
            if !window.is_null() {
                unsafe { presses::ensure_first_responder(view as *const AnyObject as *mut AnyObject) };
            }
        }
    }
}
