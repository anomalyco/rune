//! iOS (`UIKit`) hardware-keyboard Tab-exit capture and deferred first-responder handoff for
//! hosted [`NativeView`](super::super::NativeView) containers.

#![allow(unsafe_code)]

use std::cell::{Cell, RefCell};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::rc::{Rc, Weak};
use std::sync::atomic::{AtomicU64, Ordering};

use rune_core::fx::FxHashMap;
use rune_objc::foundation::NSThread;
use rune_objc::{
    AnyObject, BOOL, Retained, Sel, from_objc_bool, lookup_class, msg_send, msg_send_super,
};

use rune_host::platform::target_hooks::ios_keys::{
    HID_KEYBOARD_TAB, UI_KEY_MODIFIER_ALTERNATE, UI_KEY_MODIFIER_COMMAND, UI_KEY_MODIFIER_CONTROL,
    UI_KEY_MODIFIER_SHIFT,
};

use super::super::focus::{FocusDir, FocusInbox, PlatformFocusEvent, ResponderCommand};
use super::super::{NativeViewId, NativeViewInner};

const MAX_FOCUS_SCAN: usize = 256;

static NEXT_IOS_HOST_ID: AtomicU64 = AtomicU64::new(1);
type ContainerSlot = (NativeViewId, Rc<RefCell<Option<Weak<FocusInbox>>>>);

thread_local! {
    static CONTAINERS: RefCell<FxHashMap<usize, ContainerSlot>> =
        RefCell::new(FxHashMap::default());
    static DISPATCHERS: RefCell<FxHashMap<u64, Weak<IosDispatch>>> =
        RefCell::new(FxHashMap::default());
}

#[doc(hidden)] pub fn register_container(
    key: usize,
    id: NativeViewId,
    inbox: Rc<RefCell<Option<Weak<FocusInbox>>>>,
) {
    CONTAINERS.with(|m| {
        m.borrow_mut().insert(key, (id, inbox));
    });
}

#[doc(hidden)] pub fn unregister_container(key: usize) {
    drop(CONTAINERS.try_with(|m| m.borrow_mut().remove(&key)));
}

/// Reports unused plain `Tab` / `Shift+Tab` hardware-keyboard presses bubbling up from a hosted
/// `UIView` back to Rune so focus advances out of the container.
#[doc(hidden)] pub unsafe extern "C-unwind" fn container_presses_began(
    this: *mut AnyObject,
    _cmd: Sel,
    presses: *mut AnyObject,
    event: *mut AnyObject,
) {
    if this.is_null() {
        return;
    }
    let handled = catch_unwind(AssertUnwindSafe(|| {
        if presses.is_null() {
            return false;
        }
        // SAFETY: UIKit invokes `pressesBegan:withEvent:` on the main thread with a live `NSSet`;
        // `allObjects` returns a `+0` autoreleased `NSArray *` or `nil`.
        let all = unsafe {
            let raw: *mut AnyObject = msg_send![presses, allObjects];
            Retained::retain_raw(raw)
        };
        let Some(all) = all else {
            return false;
        };
        // SAFETY: main-thread inspection of `NSArray<UIPress *>` and `UIKey` properties.
        let tab_dir = unsafe {
            let count: usize = msg_send![&all, count];
            let mut found = None;
            for i in 0..count {
                let press: *mut AnyObject = msg_send![&all, objectAtIndex: i];
                if press.is_null() {
                    continue;
                }
                let key: *mut AnyObject = msg_send![press, key];
                if key.is_null() {
                    continue;
                }
                let code: isize = msg_send![key, keyCode];
                if code != HID_KEYBOARD_TAB {
                    continue;
                }
                let mods: isize = msg_send![key, modifierFlags];
                let blocked =
                    UI_KEY_MODIFIER_COMMAND | UI_KEY_MODIFIER_CONTROL | UI_KEY_MODIFIER_ALTERNATE;
                if mods & blocked == 0 {
                    found = Some(FocusDir::from_back(mods & UI_KEY_MODIFIER_SHIFT != 0));
                    break;
                }
            }
            found
        };
        let Some(dir) = tab_dir else {
            return false;
        };
        let entry = CONTAINERS.with(|m| m.borrow().get(&(this as usize)).cloned());
        let Some((view, slot)) = entry else {
            return false;
        };
        let inbox = slot.borrow().as_ref().and_then(Weak::upgrade);
        if let Some(inbox) = inbox {
            inbox.push(PlatformFocusEvent::TabbedOut { view, dir });
            return true;
        }
        false
    }))
    .unwrap_or(false);
    if !handled
        && let Some(superclass) = lookup_class(c"UIView")
    {
        // SAFETY: forwards unhandled presses to `-[UIView pressesBegan:withEvent:]` on main thread.
        unsafe {
            let (): () =
                msg_send_super![this, superclass, pressesBegan: presses, withEvent: event];
        }
    }
}

/// Depth-first collection of visible descendants that report `canBecomeFirstResponder == YES`.
///
/// # Safety
/// Caller guarantees UIKit main thread and a live `UIView`.
#[doc(hidden)] pub unsafe fn collect_ios_responders(root: &AnyObject, out: &mut Vec<Retained<AnyObject>>) {
    // SAFETY: caller guarantees UIKit main thread and a live `UIView`.
    unsafe {
        let subs: *mut AnyObject = msg_send![root, subviews];
        let Some(subs) = subs.as_ref() else {
            return;
        };
        let count: usize = msg_send![subs, count];
        for i in 0..count {
            if out.len() >= MAX_FOCUS_SCAN {
                return;
            }
            let child: *mut AnyObject = msg_send![subs, objectAtIndex: i];
            let Some(child) = Retained::retain_raw(child) else {
                continue;
            };
            let hidden: BOOL = msg_send![&child, isHidden];
            if from_objc_bool(hidden) {
                continue;
            }
            let can: BOOL = msg_send![&child, canBecomeFirstResponder];
            if from_objc_bool(can) {
                out.push(child);
            } else {
                collect_ios_responders(&child, out);
            }
        }
    }
}

/// Whether `root` or any descendant `UIView` currently holds UIKit first responder.
///
/// # Safety
/// Caller guarantees UIKit main thread and a live `UIView`.
#[doc(hidden)] pub unsafe fn has_first_responder_descendant(root: &AnyObject) -> bool {
    // SAFETY: caller guarantees UIKit main thread and a live `UIView`.
    unsafe {
        let is_first: BOOL = msg_send![root, isFirstResponder];
        if from_objc_bool(is_first) {
            return true;
        }
        let subs: *mut AnyObject = msg_send![root, subviews];
        let Some(subs) = subs.as_ref() else {
            return false;
        };
        let count: usize = msg_send![subs, count];
        for i in 0..count {
            let child: *mut AnyObject = msg_send![subs, objectAtIndex: i];
            if let Some(child) = child.as_ref()
                && has_first_responder_descendant(child)
            {
                return true;
            }
        }
        false
    }
}

/// Gives UIKit first responder to the first (`Forward`) or last (`Backward`) responsive descendant
/// of `container`, falling back to its first direct subview (e.g. `WKWebView`).
///
/// # Safety
/// Caller guarantees UIKit main thread and live `UIView` references.
#[doc(hidden)] pub unsafe fn enter_ios_container(
    clip: &AnyObject,
    container: &AnyObject,
    dir: FocusDir,
) -> bool {
    // SAFETY: main-thread `UIView` / `UIResponder` checks and `becomeFirstResponder`.
    unsafe {
        let hidden: BOOL = msg_send![clip, isHidden];
        let interactive: BOOL = msg_send![clip, isUserInteractionEnabled];
        if from_objc_bool(hidden) || !from_objc_bool(interactive) {
            return false;
        }
        let mut candidates = Vec::new();
        collect_ios_responders(container, &mut candidates);
        if candidates.is_empty() {
            let subs: *mut AnyObject = msg_send![container, subviews];
            if let Some(subs) = subs.as_ref() {
                let first: *mut AnyObject = msg_send![subs, firstObject];
                if let Some(first) = Retained::retain_raw(first) {
                    candidates.push(first);
                }
            }
        }
        let ordered: Box<dyn Iterator<Item = usize>> = if dir.is_backward() {
            Box::new((0..candidates.len()).rev())
        } else {
            Box::new(0..candidates.len())
        };
        for idx in ordered {
            let ok: BOOL = msg_send![&candidates[idx], becomeFirstResponder];
            if from_objc_bool(ok) || has_first_responder_descendant(container) {
                return true;
            }
        }
        false
    }
}

/// Deferred main-queue UIKit first-responder dispatcher shared per `RuneView`.
#[doc(hidden)] pub struct IosDispatch {
    host_id: u64,
    inbox: Rc<FocusInbox>,
    #[doc(hidden)] pub parent: RefCell<Option<Retained<AnyObject>>>,
    #[doc(hidden)] pub host: RefCell<Option<Retained<AnyObject>>>,
    #[doc(hidden)] pub slots: RefCell<Vec<(NativeViewId, Weak<NativeViewInner>)>>,
    pending: Cell<Option<ResponderCommand>>,
    armed: Cell<bool>,
}

impl IosDispatch {
    #[doc(hidden)] pub fn new(inbox: Rc<FocusInbox>) -> Rc<Self> {
        let host_id = NEXT_IOS_HOST_ID.fetch_add(1, Ordering::Relaxed);
        let state = Rc::new(Self {
            host_id,
            inbox,
            parent: RefCell::new(None),
            host: RefCell::new(None),
            slots: RefCell::new(Vec::new()),
            pending: Cell::new(None),
            armed: Cell::new(false),
        });
        let weak = Rc::downgrade(&state);
        DISPATCHERS.with(|m| {
            m.borrow_mut().insert(host_id, weak);
        });
        state
    }

    #[doc(hidden)] pub fn clear(&self) {
        self.pending.set(None);
        self.armed.set(false);
        self.slots.borrow_mut().clear();
        *self.host.borrow_mut() = None;
        *self.parent.borrow_mut() = None;
    }

    #[doc(hidden)] pub fn has_pending_enter(&self) -> bool {
        matches!(self.pending.get(), Some(ResponderCommand::Enter { .. }))
    }

    #[doc(hidden)] pub fn schedule(&self, cmd: ResponderCommand) {
        self.pending.set(Some(cmd));
        if !self.armed.replace(true) {
            let id = self.host_id;
            crate::platform::main_queue::on_main(move || {
                let found = DISPATCHERS.with(|m| {
                    let mut m = m.borrow_mut();
                    let s = m.get(&id).and_then(Weak::upgrade);
                    if s.is_none() {
                        m.remove(&id);
                    }
                    s
                });
                if let Some(s) = found {
                    s.flush();
                }
            });
        }
    }

    fn flush(&self) {
        self.armed.set(false);
        let Some(cmd) = self.pending.take() else {
            return;
        };
        if !NSThread::is_main_thread() {
            return;
        }
        match cmd {
            ResponderCommand::Enter { view, dir, seq } => {
                let slot = self
                    .slots
                    .borrow()
                    .iter()
                    .find(|(i, _)| *i == view)
                    .and_then(|(_, w)| w.upgrade());
                if slot.is_some_and(|s| s.backend.enter(dir)) {
                    self.inbox.push(PlatformFocusEvent::Entered { view, seq });
                } else {
                    self.reclaim(None);
                    self.inbox.push(PlatformFocusEvent::Refused { view, seq });
                }
            }
            ResponderCommand::Reclaim { view } => self.reclaim(view),
        }
    }

    fn reclaim(&self, view: Option<NativeViewId>) {
        let Some(parent) = self.parent.borrow().clone() else {
            return;
        };
        let scope = view
            .and_then(|v| {
                self.slots
                    .borrow()
                    .iter()
                    .find(|(i, _)| *i == v)
                    .and_then(|(_, w)| w.upgrade())
            })
            .and_then(|s| s.backend.clip_clone())
            .or_else(|| self.host.borrow().clone());
        let Some(scope) = scope else {
            return;
        };
        // SAFETY: only call `becomeFirstResponder` on `RuneView` when a hosted view still holds
        // it so we never steal first responder from Rune's own `UITextInput` responder.
        unsafe {
            if has_first_responder_descendant(&scope) {
                let _: BOOL = msg_send![&parent, becomeFirstResponder];
            }
        }
    }
}

impl Drop for IosDispatch {
    fn drop(&mut self) {
        let id = self.host_id;
        drop(DISPATCHERS.try_with(|m| m.borrow_mut().remove(&id)));
    }
}
