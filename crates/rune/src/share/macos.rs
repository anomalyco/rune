//! The share sheet on macOS: an `NSSharingServicePicker` beside the anchor in the window's
//! content view, which macOS shows as a popover. The picker answers when the user chooses a
//! service, with its title, or dismisses the popover (a click outside it), with none. It opens
//! from a run-loop block after the winit handler returns (`platform::macos::run_later`), so every
//! window keeps drawing while it shows. Escape closes it, with none: the popover never becomes key,
//! so a local event monitor, installed while a picker shows, takes Escape in the window under it
//! before AppKit dispatches it, and neither that press, its repeats nor its release reach the app.
//! A runtime that answers its share itself, as when its window hides, closes or loses its GPU
//! surface (`RuntimeCore::cancel_shares`), closes and forgets its pickers.

#![allow(unsafe_code)]

use std::cell::RefCell;
use std::ffi::{CStr, c_void};
use std::mem;
use std::ptr::{self, NonNull};
use std::sync::OnceLock;

use rune_objc::app_kit::{
    NSEvent, NSEventMask, NSEventType, NSSharingService, NSSharingServicePicker, NSView, NSWindow,
};
use rune_objc::foundation::{NSMutableArray, NSRectEdge, NSThread, NSURL};
use rune_objc::runtime::objc_getProtocol;
use rune_objc::{
    AnyObject, CGPoint, CGRect, CGSize, Class, Imp, NSString, RcBlock, Retained, Sel, class,
    ivar_ptr_mut, msg_send, msg_send_super, register_once, sel,
};

use super::{Reply, Shown};

const ESCAPE: u16 = 53;
const REPLY_IVAR: &CStr = c"_reply";

type DelegateState = RefCell<Option<Reply>>;

/// Borrows the boxed `DelegateState` stored in `RuneSharePickerDelegate`'s `_reply` ivar.
///
/// # Safety
///
/// `this` must be a live `RuneSharePickerDelegate` instance on the main thread whose `_reply`
/// slot is null or holds a pointer created by `Box::into_raw(Box::new(DelegateState))`.
unsafe fn delegate_state<'a>(this: *mut AnyObject) -> Option<&'a DelegateState> {
    // SAFETY: `_reply` is declared as a `*mut c_void` ivar on `RuneSharePickerDelegate`.
    let slot = unsafe { ivar_ptr_mut::<*mut c_void>(this, REPLY_IVAR) }?;
    // SAFETY: `slot` points inside live `this`; dereference is bounded by `'a` on the main thread.
    let raw = unsafe { ptr::read(slot) };
    // SAFETY: Non-null `raw` was produced by `Box::into_raw` and lives until `delegate_dealloc`.
    unsafe { raw.cast::<DelegateState>().as_ref() }
}

fn answer(this: *mut AnyObject, title: Option<String>) {
    // SAFETY: Invoked on the main thread from a live `RuneSharePickerDelegate`.
    let reply = unsafe { delegate_state(this) }.and_then(|cell| cell.borrow_mut().take());
    if let Some(reply) = reply {
        reply.send(Ok(title));
    }
    let answered = this.addr();
    crate::platform::macos::run_later("share picker", move || {
        SHOWING.with(|showing| {
            showing.borrow_mut().retain(|s| s.delegate.as_ptr().addr() != answered);
        });
        unwatch_if_idle();
    });
}

unsafe extern "C-unwind" fn delegate_chose(
    this: *mut AnyObject,
    _cmd: Sel,
    _picker: *mut NSSharingServicePicker,
    service: *mut NSSharingService,
) {
    let caught = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        // SAFETY: AppKit passes null or a live `NSSharingService` for this delegate callback.
        let title = unsafe { service.as_ref() }.map(|s| s.title().to_string_utf8());
        answer(this, title);
    }));
    if caught.is_err() {
        eprintln!("rune: share picker delegate panicked");
    }
}

unsafe extern "C-unwind" fn delegate_dealloc(this: *mut AnyObject, _cmd: Sel) {
    // SAFETY: `this` is being deallocated; clear `_reply` before dropping the boxed state and
    // forwarding to `-[NSObject dealloc]`.
    unsafe {
        if let Some(slot) = ivar_ptr_mut::<*mut c_void>(this, REPLY_IVAR) {
            let raw = ptr::replace(slot, ptr::null_mut());
            if !raw.is_null() {
                drop(Box::from_raw(raw.cast::<DelegateState>()));
            }
        }
        let (): () = msg_send_super![this, class!(NSObject), dealloc];
    }
}

fn delegate_class() -> &'static Class {
    static CLS: OnceLock<&'static Class> = OnceLock::new();
    register_once(&CLS, class!(NSObject), c"RuneSharePickerDelegate", |builder| {
        // SAFETY: `^v` matches the opaque `*mut c_void` pointer stored in `_reply`.
        assert!(unsafe { builder.add_ivar::<*mut c_void>(REPLY_IVAR, c"^v") });
        // SAFETY: `delegate_chose` matches `void (*)(id, SEL, id, id)`.
        let chose_imp = unsafe {
            mem::transmute::<
                unsafe extern "C-unwind" fn(
                    *mut AnyObject,
                    Sel,
                    *mut NSSharingServicePicker,
                    *mut NSSharingService,
                ),
                Imp,
            >(delegate_chose)
        };
        // SAFETY: `delegate_dealloc` matches `void (*)(id, SEL)`.
        let dealloc_imp = unsafe {
            mem::transmute::<unsafe extern "C-unwind" fn(*mut AnyObject, Sel), Imp>(
                delegate_dealloc,
            )
        };
        // SAFETY: Selector encodings match the registered function pointers.
        unsafe {
            let _ = builder.add_method(
                sel!(sharingServicePicker:didChooseSharingService:),
                chose_imp,
                c"v@:@@",
            );
            let _ = builder.add_method(sel!(dealloc), dealloc_imp, c"v@:");
        }
        // SAFETY: `objc_getProtocol` accepts a NUL-terminated ASCII protocol name.
        let proto = unsafe { objc_getProtocol(c"NSSharingServicePickerDelegate".as_ptr()) };
        // SAFETY: Non-null protocol pointer is a process-global descriptor.
        if let Some(proto) = unsafe { proto.as_ref() } {
            let _ = builder.add_protocol(proto);
        }
    })
}

#[derive(Clone)]
struct Delegate(Retained<AnyObject>);

impl Delegate {
    fn new(reply: Reply) -> Self {
        let cls = delegate_class();
        // SAFETY: `RuneSharePickerDelegate` subclasses `NSObject`; `alloc`/`init` returns `+1`.
        let obj = unsafe {
            let alloc: *mut AnyObject = msg_send![cls, alloc];
            let raw: *mut AnyObject = msg_send![alloc, init];
            Retained::from_retained(raw)
        }
        .expect("RuneSharePickerDelegate init returned nil");
        let boxed = Box::into_raw(Box::new(RefCell::new(Some(reply)))).cast::<c_void>();
        // SAFETY: `_reply` is zero-initialized on `alloc` and released in `delegate_dealloc`.
        unsafe {
            let slot = ivar_ptr_mut::<*mut c_void>(obj.as_ptr(), REPLY_IVAR)
                .expect("missing _reply ivar");
            ptr::write(slot, boxed);
        }
        Self(obj)
    }

    fn as_ptr(&self) -> *mut AnyObject {
        self.0.as_ptr()
    }

    fn as_any_object(&self) -> &AnyObject {
        &self.0
    }

    fn take_reply(&self) -> Option<Reply> {
        // SAFETY: `self.0` is a live `RuneSharePickerDelegate` on the main thread.
        unsafe { delegate_state(self.0.as_ptr()) }.and_then(|cell| cell.borrow_mut().take())
    }

    fn open(&self) -> bool {
        // SAFETY: `self.0` is a live `RuneSharePickerDelegate` on the main thread.
        unsafe { delegate_state(self.0.as_ptr()) }.is_some_and(|cell| cell.borrow().is_some())
    }
}

#[derive(Clone)]
struct Showing {
    picker: Retained<NSSharingServicePicker>,
    delegate: Delegate,
    host: Retained<NSWindow>,
}

thread_local! {
    static SHOWING: RefCell<Vec<Showing>> = const { RefCell::new(Vec::new()) };
    static ESCAPED: RefCell<Vec<Retained<NSWindow>>> = const { RefCell::new(Vec::new()) };
    static MONITOR: RefCell<Option<Retained<AnyObject>>> = const { RefCell::new(None) };
}

fn watch_escape() {
    if MONITOR.with(|m| m.borrow().is_some()) {
        return;
    }
    let handler = RcBlock::new(|event: NonNull<NSEvent>| -> *mut NSEvent {
        std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            // SAFETY: AppKit passes a live key `NSEvent` on the main thread for this callback.
            let ev = unsafe { event.as_ref() };
            let kind = ev.event_type();
            let code = ev.key_code();
            let is_down = kind == NSEventType::KeyDown;
            if code != ESCAPE || !(is_down || kind == NSEventType::KeyUp) {
                return event.as_ptr();
            }
            let repeat = is_down && ev.is_a_repeat();
            if !NSThread::is_main_thread() {
                return event.as_ptr();
            }
            let Some(window) = ev.window() else {
                return event.as_ptr();
            };
            if escape(window, is_down, repeat) {
                std::ptr::null_mut()
            } else {
                event.as_ptr()
            }
        }))
        .unwrap_or_else(|_| {
            eprintln!("rune: share picker escape monitor panicked");
            event.as_ptr()
        })
    });
    // SAFETY: `handler` returns either the live incoming `event` pointer or null; AppKit copies
    // the block and `unwatch_if_idle` removes the returned token.
    let token =
        unsafe { NSEvent::add_local_monitor(NSEventMask::KeyDown | NSEventMask::KeyUp, &handler) };
    MONITOR.with(|m| *m.borrow_mut() = token);
}

fn unwatch_if_idle() {
    let idle = SHOWING.with(|s| s.borrow().is_empty()) && ESCAPED.with(|e| e.borrow().is_empty());
    if !idle {
        return;
    }
    let token = MONITOR.with(|m| m.borrow_mut().take());
    if let Some(token) = token {
        // SAFETY: the token came from `addLocalMonitorForEventsMatchingMask:handler:`.
        unsafe { NSEvent::remove_monitor(&token) };
    }
}

/// Takes out the pickers showing `sharing`'s shares and drops their replies, so they answer
/// nothing more, then closes them a run-loop pass later.
pub(crate) fn forget(sharing: &super::Sharing) {
    let ours = |s: &Showing| {
        // SAFETY: `s.delegate` is a live `RuneSharePickerDelegate` on the main thread.
        unsafe { delegate_state(s.delegate.as_ptr()) }
            .is_some_and(|cell| cell.borrow().as_ref().is_some_and(|r| r.of(sharing)))
    };
    let gone: Vec<Showing> = SHOWING.with(|showing| {
        let mut showing = showing.borrow_mut();
        let (gone, kept) = std::mem::take(&mut *showing).into_iter().partition(ours);
        *showing = kept;
        gone
    });
    if gone.is_empty() {
        return;
    }
    for s in &gone {
        drop(s.delegate.take_reply());
    }
    crate::platform::macos::run_later("share picker", move || {
        for Showing { picker, .. } in gone {
            // `NSSharingServicePicker::close` checks `respondsToSelector:` for macOS 13+.
            let _ = picker.close();
        }
        ESCAPED.with(|escaped| escaped.borrow_mut().retain(|w| w.is_visible()));
        unwatch_if_idle();
    });
}

fn escape(window: Retained<NSWindow>, pressed: bool, repeat: bool) -> bool {
    let mine = |w: &NSWindow| std::ptr::eq(w, &*window);
    let held = ESCAPED.with(|escaped| {
        let mut escaped = escaped.borrow_mut();
        let held = escaped.iter().any(|w| mine(w));
        if !pressed || !repeat {
            escaped.retain(|w| !mine(w));
        }
        held
    });
    if !pressed || repeat {
        if !pressed && held {
            crate::platform::macos::run_later("share picker", unwatch_if_idle);
        }
        return held;
    }
    let open: Vec<Showing> = SHOWING.with(|showing| {
        showing
            .borrow()
            .iter()
            .filter(|s| mine(&s.host) && s.delegate.open())
            .cloned()
            .collect()
    });
    if open.is_empty() {
        return false;
    }
    for Showing { picker, .. } in open {
        // `NSSharingServicePicker::close` checks `respondsToSelector:` for macOS 13+.
        let _ = picker.close();
    }
    ESCAPED.with(|escaped| escaped.borrow_mut().push(window));
    true
}

/// Shows `shown` over `window`'s content view once the current winit handler returns. A window
/// hidden or closed by then answers `None`.
pub(crate) fn show(shown: Shown, window: &winit::window::Window) {
    let Shown { share, anchor, reply } = shown;
    // TODO(rune-objc): remove cast once `platform::macos::content_view` returns `rune_objc::Retained`.
    let view = if NSThread::is_main_thread() {
        crate::platform::macos::content_view(window).and_then(|v| {
            // SAFETY: `objc2::rc::Retained::into_raw` transfers the exact `+1` retain count of
            // the live `NSView` into `rune_objc::Retained::from_retained`.
            unsafe { Retained::from_retained(objc2::rc::Retained::into_raw(v).cast::<NSView>()) }
        })
    } else {
        None
    };
    let Some(view) = view else {
        reply.send(Err(super::ShareError::Failed("the window has no view to show the picker in".into())));
        return;
    };
    crate::platform::macos::run_later("share picker", move || {
        let Some(host) = view.window().filter(|w| w.is_visible()) else {
            reply.send(Ok(None));
            return;
        };
        let delegate = Delegate::new(reply);
        let text = [share.title.as_deref(), share.text.as_deref()]
            .into_iter()
            .flatten()
            .filter(|t| !t.is_empty())
            .collect::<Vec<_>>()
            .join("\n");
        let ns_text = (!text.is_empty()).then(|| NSString::from_str(&text));
        let ns_url = share
            .url
            .as_deref()
            .and_then(|url| NSURL::with_string(&NSString::from_str(url)));
        let ns_files: Vec<Retained<NSURL>> = share
            .files
            .iter()
            .filter_map(|f| f.to_str())
            .map(|file| NSURL::file_url_with_path(&NSString::from_str(file)))
            .collect();
        let cap = usize::from(ns_text.is_some()) + usize::from(ns_url.is_some()) + ns_files.len();
        let items = NSMutableArray::with_capacity(cap);
        if let Some(ref item) = ns_text {
            // SAFETY: `NSString` is toll-free bridged to a live Objective-C `NSString` instance.
            items.add_object(unsafe { &*item.as_objc_ptr() });
        }
        if let Some(ref item) = ns_url {
            items.add_object(item.as_any_object());
        }
        for item in &ns_files {
            items.add_object(item.as_any_object());
        }
        // SAFETY: every element in `items` is an `NSString` or `NSURL`, both conforming to
        // `NSPasteboardWriting` as required by `-[NSSharingServicePicker initWithItems:]`.
        let picker = unsafe { NSSharingServicePicker::with_items(&items) };
        // SAFETY: `delegate` conforms to `NSSharingServicePickerDelegate` and is kept alive by
        // `SHOWING` alongside `picker`.
        unsafe { picker.set_delegate(Some(delegate.as_any_object())) };
        SHOWING.with(|showing| {
            showing.borrow_mut().push(Showing {
                picker: picker.clone(),
                delegate,
                host,
            });
        });
        watch_escape();
        let bounds = view.bounds();
        let flipped = view.is_flipped();
        let [x, y, w, h] = anchor
            .unwrap_or([bounds.size.width as f32 / 2.0, bounds.size.height as f32 / 2.0, 0.0, 0.0])
            .map(f64::from);
        let y = if flipped { y } else { bounds.size.height - y - h };
        let rect = CGRect::new(CGPoint::new(x, y), CGSize::new(w.max(1.0), h.max(1.0)));
        picker.show_relative_to_rect(rect, &view, NSRectEdge::MinY);
    });
}
