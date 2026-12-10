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
use std::ptr::NonNull;

use block2::RcBlock;
use objc2::rc::Retained;
use objc2::runtime::{AnyObject, NSObject, ProtocolObject};
use objc2::{AnyThread, DefinedClass, MainThreadMarker, MainThreadOnly, define_class, msg_send, sel};
use objc2_app_kit::{
    NSEvent, NSEventMask, NSEventType, NSSharingService, NSSharingServicePicker,
    NSSharingServicePickerDelegate, NSWindow,
};
use objc2_core_foundation::{CGPoint, CGRect, CGSize};
use objc2_foundation::{NSMutableArray, NSObjectProtocol, NSRectEdge, NSString, NSURL};

use super::{Reply, Shown};

const ESCAPE: u16 = 53;

define_class!(
    // SAFETY: `NSObject` has no subclassing requirements, and the class has no `Drop`.
    #[unsafe(super(NSObject))]
    #[thread_kind = MainThreadOnly]
    #[name = "RuneSharePickerDelegate"]
    #[ivars = RefCell<Option<Reply>>]
    struct Delegate;

    // SAFETY: `Delegate` inherits from `NSObject`, which implements `NSObjectProtocol`.
    unsafe impl NSObjectProtocol for Delegate {}

    // SAFETY: `Delegate` is `MainThreadOnly`; AppKit invokes this delegate method on the main
    // thread and the signature matches `NSSharingServicePickerDelegate`.
    unsafe impl NSSharingServicePickerDelegate for Delegate {
        #[unsafe(method(sharingServicePicker:didChooseSharingService:))]
        fn chose(&self, _picker: &NSSharingServicePicker, service: Option<&NSSharingService>) {
            self.answer(service.map(|service| service.title().to_string()));
        }
    }
);

impl Delegate {
    fn answer(&self, title: Option<String>) {
        let reply = self.ivars().borrow_mut().take();
        if let Some(reply) = reply {
            reply.send(Ok(title));
        }
        let answered: *const Delegate = self;
        crate::platform::macos::run_later("share picker", move || {
            SHOWING.with(|showing| showing.borrow_mut().retain(|s| !std::ptr::eq(&*s.delegate, answered)));
            unwatch_if_idle();
        });
    }

    fn open(&self) -> bool {
        self.ivars().borrow().is_some()
    }
}

#[derive(Clone)]
struct Showing {
    picker: Retained<NSSharingServicePicker>,
    delegate: Retained<Delegate>,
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
            let kind = ev.r#type();
            let code = ev.keyCode();
            let is_down = kind == NSEventType::KeyDown;
            if code != ESCAPE || !(is_down || kind == NSEventType::KeyUp) {
                return event.as_ptr();
            }
            let repeat = is_down && ev.isARepeat();
            let Some(mtm) = MainThreadMarker::new() else {
                return event.as_ptr();
            };
            let Some(window) = ev.window(mtm) else {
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
    let token = unsafe {
        NSEvent::addLocalMonitorForEventsMatchingMask_handler(
            NSEventMask::KeyDown | NSEventMask::KeyUp,
            &handler,
        )
    };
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
        unsafe { NSEvent::removeMonitor(&token) };
    }
}

/// Takes out the pickers showing `sharing`'s shares and drops their replies, so they answer
/// nothing more, then closes them a run-loop pass later.
pub(crate) fn forget(sharing: &super::Sharing) {
    let ours = |s: &Showing| s.delegate.ivars().borrow().as_ref().is_some_and(|r| r.of(sharing));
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
        let old = s.delegate.ivars().borrow_mut().take();
        drop(old);
    }
    crate::platform::macos::run_later("share picker", move || {
        for Showing { picker, .. } in gone {
            // `-[NSSharingServicePicker close]` requires macOS 13+.
            if picker.respondsToSelector(sel!(close)) {
                picker.close();
            }
        }
        ESCAPED.with(|escaped| escaped.borrow_mut().retain(|w| w.isVisible()));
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
        // `-[NSSharingServicePicker close]` requires macOS 13+.
        if picker.respondsToSelector(sel!(close)) {
            picker.close();
        }
    }
    ESCAPED.with(|escaped| escaped.borrow_mut().push(window));
    true
}

/// Shows `shown` over `window`'s content view once the current winit handler returns. A window
/// hidden or closed by then answers `None`.
pub(crate) fn show(shown: Shown, window: &winit::window::Window) {
    let Shown { share, anchor, reply } = shown;
    let (Some(mtm), Some(view)) = (MainThreadMarker::new(), crate::platform::macos::content_view(window)) else {
        reply.send(Err(super::ShareError::Failed("the window has no view to show the picker in".into())));
        return;
    };
    crate::platform::macos::run_later("share picker", move || {
        let Some(host) = view.window().filter(|w| w.isVisible()) else {
            reply.send(Ok(None));
            return;
        };
        // SAFETY: `init` is `NSObject`'s designated initializer, sent to an allocated `Delegate`
        // whose ivars are set.
        let delegate: Retained<Delegate> = unsafe {
            msg_send![super(mtm.alloc::<Delegate>().set_ivars(RefCell::new(Some(reply)))), init]
        };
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
            .and_then(|url| NSURL::URLWithString(&NSString::from_str(url)));
        let ns_files: Vec<Retained<NSURL>> = share
            .files
            .iter()
            .filter_map(|f| f.to_str())
            .map(|file| NSURL::fileURLWithPath(&NSString::from_str(file)))
            .collect();
        let cap = usize::from(ns_text.is_some()) + usize::from(ns_url.is_some()) + ns_files.len();
        let items = NSMutableArray::<AnyObject>::arrayWithCapacity(cap);
        if let Some(ref item) = ns_text {
            items.addObject(item);
        }
        if let Some(ref item) = ns_url {
            items.addObject(item);
        }
        for item in &ns_files {
            items.addObject(item);
        }
        // SAFETY: every element in `items` is an `NSString` or `NSURL`, both conforming to
        // `NSPasteboardWriting` as required by `-[NSSharingServicePicker initWithItems:]`.
        let picker = unsafe {
            NSSharingServicePicker::initWithItems(NSSharingServicePicker::alloc(), &items)
        };
        picker.setDelegate(Some(ProtocolObject::from_ref(&*delegate)));
        SHOWING.with(|showing| {
            showing.borrow_mut().push(Showing {
                picker: picker.clone(),
                delegate,
                host,
            });
        });
        watch_escape();
        let bounds = view.bounds();
        let flipped = view.isFlipped();
        let [x, y, w, h] = anchor
            .unwrap_or([bounds.size.width as f32 / 2.0, bounds.size.height as f32 / 2.0, 0.0, 0.0])
            .map(f64::from);
        let y = if flipped { y } else { bounds.size.height - y - h };
        let rect = CGRect::new(CGPoint::new(x, y), CGSize::new(w.max(1.0), h.max(1.0)));
        picker.showRelativeToRect_ofView_preferredEdge(rect, &view, NSRectEdge::MinY);
    });
}
