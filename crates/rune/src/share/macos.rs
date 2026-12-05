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

use block2::RcBlock;
use objc2::rc::{Allocated, Retained};
use objc2::runtime::{AnyObject, NSObject};
use objc2::{DefinedClass, MainThreadMarker, MainThreadOnly, class, define_class, msg_send, sel};
use objc2_app_kit::NSWindow;
use objc2_core_foundation::{CGPoint, CGRect, CGSize};
use objc2_foundation::{NSString, NSURL};

use super::{Reply, Shown};

/// `NSRectEdgeMinY`: below the anchor in a flipped view, above it otherwise.
const MIN_Y_EDGE: usize = 1;
const KEY_DOWN_AND_UP: usize = (1 << 10) | (1 << 11);
const KEY_DOWN: usize = 10;
const KEY_UP: usize = 11;
const ESCAPE: u16 = 53;

define_class!(
    // SAFETY: `NSObject` has no subclassing requirements, and the class has no `Drop`.
    #[unsafe(super(NSObject))]
    #[thread_kind = MainThreadOnly]
    #[name = "RuneSharePickerDelegate"]
    #[ivars = RefCell<Option<Reply>>]
    struct Delegate;

    impl Delegate {
        #[unsafe(method(sharingServicePicker:didChooseSharingService:))]
        fn chose(&self, _picker: &AnyObject, service: Option<&AnyObject>) {
            let title = service.map(|service| {
                // SAFETY: the picker passes an `NSSharingService`, whose `title` takes no
                // arguments and returns a non-null `NSString`, retained here.
                let title: Retained<NSString> = unsafe { msg_send![service, title] };
                title.to_string()
            });
            self.answer(title);
        }
    }
);

impl Delegate {
    fn answer(&self, title: Option<String>) {
        if let Some(reply) = self.ivars().borrow_mut().take() {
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
    picker: Retained<AnyObject>,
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
    let handler = RcBlock::new(|event: *mut AnyObject| -> *mut AnyObject {
        if event.is_null() {
            return event;
        }
        std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            // SAFETY: AppKit passes a live key event on the main thread; `type`, `keyCode`,
            // `isARepeat` and `window` are its plain getters.
            let (kind, code, repeat, window) = unsafe {
                let kind: usize = msg_send![event, type];
                let code: u16 = msg_send![event, keyCode];
                let repeat: bool = if kind == KEY_DOWN { msg_send![event, isARepeat] } else { false };
                let window: *mut NSWindow = msg_send![event, window];
                (kind, code, repeat, window)
            };
            if code != ESCAPE || !(kind == KEY_DOWN || kind == KEY_UP) {
                return event;
            }
            // SAFETY: `window` is the live event's window or null; retaining it keeps it for the hold.
            let Some(window) = (unsafe { Retained::retain(window) }) else {
                return event;
            };
            if escape(window, kind == KEY_DOWN, repeat) {
                std::ptr::null_mut()
            } else {
                event
            }
        }))
        .unwrap_or_else(|_| {
            eprintln!("rune: share picker escape monitor panicked");
            event
        })
    });
    // SAFETY: the monitor copies the handler; `unwatch_if_idle` removes it with its token.
    let token: Option<Retained<AnyObject>> = unsafe {
        msg_send![
            class!(NSEvent),
            addLocalMonitorForEventsMatchingMask: KEY_DOWN_AND_UP,
            handler: &*handler
        ]
    };
    MONITOR.with(|m| *m.borrow_mut() = token);
}

fn unwatch_if_idle() {
    let idle = SHOWING.with(|s| s.borrow().is_empty()) && ESCAPED.with(|e| e.borrow().is_empty());
    if !idle {
        return;
    }
    if let Some(token) = MONITOR.with(|m| m.borrow_mut().take()) {
        // SAFETY: the token came from `addLocalMonitorForEventsMatchingMask:handler:`.
        unsafe {
            let _: () = msg_send![class!(NSEvent), removeMonitor: &*token];
        }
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
        drop(s.delegate.ivars().borrow_mut().take());
    }
    crate::platform::macos::run_later("share picker", move || {
        for Showing { picker, .. } in gone {
            // SAFETY: `respondsToSelector:` takes a selector and returns a `BOOL`; `close` takes
            // no arguments and answers the delegate (whose reply has already been taken).
            unsafe {
                let closes: bool = msg_send![&*picker, respondsToSelector: sel!(close)];
                if closes {
                    let _: () = msg_send![&*picker, close];
                }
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
        // SAFETY: `respondsToSelector:` takes a selector and returns a `BOOL`; `close` takes no
        // arguments and answers the delegate with no service.
        unsafe {
            let closes: bool = msg_send![&*picker, respondsToSelector: sel!(close)];
            if closes {
                let _: () = msg_send![&*picker, close];
            }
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
        // SAFETY: an array of `NSString` and `NSURL` items creates an `NSSharingServicePicker`;
        // `delegate` implements `sharingServicePicker:didChooseSharingService:`.
        let picker = unsafe {
            let items: Retained<AnyObject> = msg_send![class!(NSMutableArray), array];
            if let Some(ref item) = ns_text {
                let _: () = msg_send![&*items, addObject: &**item];
            }
            if let Some(ref item) = ns_url {
                let _: () = msg_send![&*items, addObject: &**item];
            }
            for item in &ns_files {
                let _: () = msg_send![&*items, addObject: &**item];
            }
            let picker: Allocated<AnyObject> = msg_send![class!(NSSharingServicePicker), alloc];
            let picker: Retained<AnyObject> = msg_send![picker, initWithItems: &*items];
            let _: () = msg_send![&*picker, setDelegate: &*delegate];
            picker
        };
        SHOWING.with(|showing| {
            showing.borrow_mut().push(Showing {
                picker: picker.clone(),
                delegate,
                host,
            });
        });
        watch_escape();
        // SAFETY: `bounds` is a rect and `isFlipped` a `BOOL` of the view, and the picker shows
        // relative to a rect in it on the main thread.
        unsafe {
            let bounds: CGRect = msg_send![&*view, bounds];
            let flipped: bool = msg_send![&*view, isFlipped];
            let [x, y, w, h] = anchor
                .unwrap_or([bounds.size.width as f32 / 2.0, bounds.size.height as f32 / 2.0, 0.0, 0.0])
                .map(f64::from);
            let y = if flipped { y } else { bounds.size.height - y - h };
            let rect = CGRect::new(CGPoint::new(x, y), CGSize::new(w.max(1.0), h.max(1.0)));
            let _: () = msg_send![
                &*picker,
                showRelativeToRect: rect,
                ofView: &*view,
                preferredEdge: MIN_Y_EDGE
            ];
        }
    });
}
