//! Deferred main-queue first-responder dispatcher and `NSWindow.firstResponder` KVO observer
//! for macOS hosted [`NativeView`](super::super::NativeView)s.

#![allow(unsafe_code)]

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::ffi::c_void;
use std::mem;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::ptr;
use std::rc::{Rc, Weak as RcWeak};
use std::sync::OnceLock;
use std::sync::atomic::{AtomicU64, Ordering};
use std::thread::ThreadId;

use rune_objc::app_kit::{NSView, NSWindow};
use rune_objc::foundation::{NSKeyValueObservingOptions, NSThread};
use rune_objc::{
    AnyObject, Class, Imp, NSString, Retained, Sel, Weak as ObjcWeak, lookup_class, msg_send,
    register_once, sel,
};

use super::super::focus::{FocusInbox, PlatformFocusEvent, ResponderCommand};
use super::super::{NativeViewId, NativeViewInner};
use super::focus::{is_guard_active, is_responder_inside_view, is_tab_stop, reclaim_to_content_view};

static NEXT_HOST_ID: AtomicU64 = AtomicU64::new(1);

thread_local! {
    /// Main-thread registry mapping per-window `host_id` to weak [`DispatchState`] so
    /// `main_queue::on_main` closures stay `Send + 'static` without wrapping ObjC pointers.
    static DISPATCHERS: RefCell<HashMap<u64, RcWeak<DispatchState>>> = RefCell::new(HashMap::new());
}

/// Per-window shared state accessed by the deferred main-queue runner and the KVO observer.
pub(super) struct DispatchState {
    host_id: u64,
    inbox: Rc<FocusInbox>,
    content_view: RefCell<Option<Retained<NSView>>>,
    host_view: RefCell<Option<Retained<NSView>>>,
    under_host_view: RefCell<Option<Retained<NSView>>>,
    slots: RefCell<Vec<(NativeViewId, RcWeak<NativeViewInner>)>>,
    pending: Cell<Option<ResponderCommand>>,
    armed: Cell<bool>,
    last_active_hosted: Cell<Option<NativeViewId>>,
}

impl DispatchState {
    pub(super) fn new(inbox: Rc<FocusInbox>) -> Rc<Self> {
        let host_id = NEXT_HOST_ID.fetch_add(1, Ordering::Relaxed);
        let state = Rc::new(Self {
            host_id,
            inbox,
            content_view: RefCell::new(None),
            host_view: RefCell::new(None),
            under_host_view: RefCell::new(None),
            slots: RefCell::new(Vec::new()),
            pending: Cell::new(None),
            armed: Cell::new(false),
            last_active_hosted: Cell::new(None),
        });
        let weak = Rc::downgrade(&state);
        DISPATCHERS.with(|map| {
            map.borrow_mut().insert(host_id, weak);
        });
        state
    }

    // TODO(rune-objc): take `Option<Retained<NSView>>` once `native_view/macos/mod.rs` migrates.
    pub(super) fn set_views(
        &self,
        content_view: Option<objc2::rc::Retained<objc2_app_kit::NSView>>,
        host_view: Option<objc2::rc::Retained<objc2_app_kit::NSView>>,
        under_host_view: Option<objc2::rc::Retained<objc2_app_kit::NSView>>,
    ) {
        let adopt = |v: Option<objc2::rc::Retained<objc2_app_kit::NSView>>| {
            v.and_then(|r| {
                let raw = objc2::rc::Retained::into_raw(r).cast::<NSView>();
                // SAFETY: transfers the `+1` retain count of a live `NSView` from `objc2`.
                unsafe { Retained::from_retained(raw) }
            })
        };
        *self.content_view.borrow_mut() = adopt(content_view);
        *self.host_view.borrow_mut() = adopt(host_view);
        *self.under_host_view.borrow_mut() = adopt(under_host_view);
    }

    pub(super) fn set_slots(&self, slots: Vec<(NativeViewId, RcWeak<NativeViewInner>)>) {
        *self.slots.borrow_mut() = slots;
    }

    pub(super) fn clear(&self) {
        self.pending.set(None);
        self.armed.set(false);
        self.last_active_hosted.set(None);
        self.slots.borrow_mut().clear();
        *self.host_view.borrow_mut() = None;
        *self.under_host_view.borrow_mut() = None;
        *self.content_view.borrow_mut() = None;
    }

    fn reclaim_from_hosts(&self, window: &NSWindow, content_view: &NSView) -> bool {
        let above = self.host_view.borrow().clone();
        let under = self.under_host_view.borrow().clone();
        if above.is_none() && under.is_none() {
            return reclaim_to_content_view(window, content_view, None);
        }
        above.as_deref().is_some_and(|h| reclaim_to_content_view(window, content_view, Some(h)))
            || under.as_deref().is_some_and(|u| reclaim_to_content_view(window, content_view, Some(u)))
    }

    /// Stores `cmd` (coalescing any older unexecuted command) and schedules a single main-queue
    /// turn so AppKit first-responder callbacks never re-enter an active frame or transaction.
    pub(super) fn schedule(&self, cmd: ResponderCommand) {
        self.pending.set(Some(cmd));
        if !self.armed.replace(true) {
            let id = self.host_id;
            crate::platform::main_queue::on_main(move || run_deferred(id));
        }
    }

    /// Schedules a `Reclaim` only when no newer `Enter` command is queued.
    pub(super) fn schedule_reclaim_if_idle(&self, view: Option<NativeViewId>) {
        if matches!(self.pending.get(), Some(ResponderCommand::Enter { .. })) {
            return;
        }
        self.schedule(ResponderCommand::Reclaim { view });
    }

    /// Executes the latest pending command synchronously on the main thread.
    pub(super) fn flush(&self) {
        self.armed.set(false);
        let Some(cmd) = self.pending.take() else {
            return;
        };
        if !NSThread::is_main_thread() {
            return;
        }
        let Some(content_view) = self.content_view.borrow().clone() else {
            if let ResponderCommand::Enter { view, seq, .. } = cmd {
                self.inbox.push(PlatformFocusEvent::Refused { view, seq });
            }
            return;
        };
        let Some(window) = content_view.window() else {
            if let ResponderCommand::Enter { view, seq, .. } = cmd {
                self.inbox.push(PlatformFocusEvent::Refused { view, seq });
            }
            return;
        };
        match cmd {
            ResponderCommand::Enter { view, dir, seq } => {
                let inner = self
                    .slots
                    .borrow()
                    .iter()
                    .find(|(id, _)| *id == view)
                    .and_then(|(_, w)| w.upgrade());
                let accepted = inner
                    .is_some_and(|slot| slot.backend.enter_in_window(&window, &content_view, dir));
                if accepted {
                    self.last_active_hosted.set(Some(view));
                    self.inbox.push(PlatformFocusEvent::Entered { view, seq });
                } else {
                    self.last_active_hosted.set(None);
                    let _restored = self.reclaim_from_hosts(&window, &content_view);
                    self.inbox.push(PlatformFocusEvent::Refused { view, seq });
                }
            }
            ResponderCommand::Reclaim { view } => {
                let target_clip: Option<Retained<NSView>> = view.and_then(|target| {
                    self.slots
                        .borrow()
                        .iter()
                        .find(|(id, _)| *id == target)
                        .and_then(|(_, w)| w.upgrade())
                        .and_then(|slot| slot.backend.clip_retained())
                });
                let restored = match target_clip.as_deref() {
                    Some(clip) => reclaim_to_content_view(&window, &content_view, Some(clip)),
                    None => self.reclaim_from_hosts(&window, &content_view),
                };
                if restored {
                    self.last_active_hosted.set(None);
                }
            }
        }
    }

    /// Whether `window.firstResponder` currently resides inside either the above or under host.
    pub(super) fn has_hosted_first_responder(&self) -> bool {
        if !NSThread::is_main_thread() {
            return false;
        }
        let Some(content_view) = self.content_view.borrow().clone() else {
            return false;
        };
        let Some(win) = content_view.window() else {
            return false;
        };
        let resp = win.first_responder();
        self.host_view
            .borrow()
            .as_deref()
            .is_some_and(|h| is_responder_inside_view(resp.as_deref(), h))
            || self
                .under_host_view
                .borrow()
                .as_deref()
                .is_some_and(|u| is_responder_inside_view(resp.as_deref(), u))
    }

    /// Called by [`FirstResponderWatch`] when `NSWindow.firstResponder` changes outside Rune's
    /// own `enter` / `reclaim` guards.
    fn note_window_first_responder_changed(&self, window: &NSWindow) {
        if is_guard_active() {
            return;
        }
        let resp = window.first_responder();
        if resp.as_deref().is_some_and(|r| is_tab_stop(r.as_any_object())) {
            // Sentinel transitions report `TabbedOut` directly from `becomeFirstResponder`.
            return;
        }
        let slots: Vec<(NativeViewId, RcWeak<NativeViewInner>)> = self.slots.borrow().clone();
        let mut found = None;
        for (id, weak) in slots {
            let Some(inner) = weak.upgrade() else {
                continue;
            };
            if inner.backend.contains_active_responder(resp.as_deref()) {
                inner.backend.relink_key_views();
                found = Some(id);
                break;
            }
        }
        if let Some(id) = found {
            if self.last_active_hosted.replace(Some(id)) != Some(id) {
                self.inbox.push(PlatformFocusEvent::ClickedIn { view: id });
            }
        } else {
            self.last_active_hosted.set(None);
        }
    }
}

impl Drop for DispatchState {
    fn drop(&mut self) {
        let id = self.host_id;
        let _ignored = DISPATCHERS.try_with(|map| {
            map.borrow_mut().remove(&id);
        });
    }
}

fn run_deferred(host_id: u64) {
    let state = DISPATCHERS.with(|map| {
        let mut map = map.borrow_mut();
        let found = map.get(&host_id).and_then(RcWeak::upgrade);
        if found.is_none() {
            map.remove(&host_id);
        }
        found
    });
    if let Some(state) = state {
        state.flush();
    }
}

struct KvoContext {
    thread: ThreadId,
    window: ObjcWeak<NSWindow>,
    dispatch: RcWeak<DispatchState>,
}

unsafe extern "C-unwind" fn first_responder_kvo_changed(
    _: *mut AnyObject,
    _: Sel,
    _key_path: *mut AnyObject,
    _object: *mut AnyObject,
    _change: *mut AnyObject,
    context: *mut c_void,
) {
    if context.is_null() {
        return;
    }
    drop(catch_unwind(AssertUnwindSafe(|| {
        // SAFETY: `context` was boxed by `FirstResponderWatch::attach` and stays valid until
        // `FirstResponderWatch::drop` removes this KVO observer before freeing it.
        let ctx = unsafe { &*(context.cast::<KvoContext>()) };
        if std::thread::current().id() != ctx.thread {
            return;
        }
        // `objc_loadWeakRetained` returns `None` as soon as `NSWindow` enters `dealloc`.
        let Some(window) = ctx.window.load() else {
            return;
        };
        let Some(dispatch) = ctx.dispatch.upgrade() else {
            return;
        };
        dispatch.note_window_first_responder_changed(&window);
    })));
}

fn kvo_observer_object() -> Option<Retained<AnyObject>> {
    static CLASS: OnceLock<&'static Class> = OnceLock::new();
    type ObserveFn = unsafe extern "C-unwind" fn(
        *mut AnyObject,
        Sel,
        *mut AnyObject,
        *mut AnyObject,
        *mut AnyObject,
        *mut c_void,
    );
    let ns_object = lookup_class(c"NSObject")?;
    let class = register_once(&CLASS, ns_object, c"RuneNativeViewFirstResponderObserver", |builder| {
        // SAFETY: selector signature matches `observeValueForKeyPath:ofObject:change:context:`.
        unsafe {
            let imp = mem::transmute::<ObserveFn, Imp>(first_responder_kvo_changed);
            let _ = builder.add_method(
                sel!(observeValueForKeyPath:ofObject:change:context:),
                imp,
                c"v@:@@@^v",
            );
        }
    });
    // SAFETY: `+[NSObject new]` returns a `+1` retained instance of our observer class.
    let raw: *mut AnyObject = unsafe { msg_send![class, new] };
    // SAFETY: `raw` is `+1` retained per the `new` method family.
    unsafe { Retained::from_retained(raw) }
}

/// Scoped KVO observer watching `NSWindow.firstResponder` for direct user clicks (or app-driven
/// `makeFirstResponder:`) into hosted native views.
pub(super) struct FirstResponderWatch {
    window_ptr: usize,
    target: ObjcWeak<NSWindow>,
    key_path: NSString,
    observer: Retained<AnyObject>,
    context: *mut KvoContext,
}

impl FirstResponderWatch {
    /// Registers a KVO observer on `window` for `"firstResponder"`.
    // TODO(rune-objc): take `&NSWindow` once `native_view/macos/mod.rs` migrates.
    pub(super) fn attach(
        window: &objc2::rc::Retained<objc2_app_kit::NSWindow>,
        dispatch: &Rc<DispatchState>,
    ) -> Option<Self> {
        // SAFETY: both `NSWindow` types are align-1 ZST wrappers around `NSWindow`.
        let window = unsafe { &*objc2::rc::Retained::as_ptr(window).cast::<NSWindow>() };
        let observer = kvo_observer_object()?;
        let key_path = NSString::from_str("firstResponder");
        let target = ObjcWeak::new(window);
        let context = Box::into_raw(Box::new(KvoContext {
            thread: std::thread::current().id(),
            window: ObjcWeak::new(window),
            dispatch: Rc::downgrade(dispatch),
        }));
        // SAFETY: `window` is a live `NSWindow` on the main thread; `Drop` removes the exact
        // observer, key path, and context before freeing `context`.
        unsafe {
            window.add_observer_for_key_path(
                &observer,
                &key_path,
                NSKeyValueObservingOptions::empty(),
                context.cast::<c_void>(),
            );
        }
        Some(Self {
            window_ptr: ptr::from_ref(window) as usize,
            target,
            key_path,
            observer,
            context,
        })
    }

    // TODO(rune-objc): take `*const NSWindow` once `native_view/macos/mod.rs` migrates.
    #[inline]
    pub(super) fn watches_ptr(&self, window: *const objc2_app_kit::NSWindow) -> bool {
        self.window_ptr == window as usize
    }

    #[inline]
    pub(super) fn watches_raw(&self, window: *const AnyObject) -> bool {
        self.window_ptr == window as usize
    }
}

impl Drop for FirstResponderWatch {
    fn drop(&mut self) {
        if let Some(target) = self.target.load() {
            // SAFETY: matches the registration in `FirstResponderWatch::attach`.
            unsafe {
                target.remove_observer_for_key_path_context(
                    &self.observer,
                    &self.key_path,
                    self.context.cast::<c_void>(),
                );
            }
        }
        // SAFETY: observer was removed above (or target has already deallocated); free `context`.
        unsafe {
            drop(Box::from_raw(self.context));
        }
    }
}