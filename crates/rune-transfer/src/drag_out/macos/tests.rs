use super::escape::{EscapeDecision, consume_escape_on, detect_escape_on, step_escape_filter};
use super::pasteboard::{dragging_writers, pasteboard_items};
use super::promise::{NS_USER_CANCELLED_ERROR, promise_provider, promise_uti};
use super::session::{
    AsIvars, Ivars, SessionPhase, cancel_on_escape, drop_session, finish_session, mask, mask_for,
    mask_in, outcome, report, single,
};
use super::uti::mime_to_uti;
use crate::clipboard::macos::{array_pasteboard_items, static_nsstring};
use crate::drag_out::{DragItem, DragOperation, DragOutStart, DragOutcome, PromisedFile};
use rune_objc::app_kit::{
    NSDragOperation, NSDraggingContext, NSFilePromiseProvider, NSPasteboard,
    NSPasteboardTypeFileURL, NSPasteboardTypePNG,
};
use rune_objc::foundation::{NSArray, NSCocoaErrorDomain, NSError, NSOperationQueue, NSURL};
use rune_objc::{
    AnyObject, BOOL, NSString, RcBlock, Retained, Sel, autoreleasepool, from_objc_bool,
    lookup_class, msg_send, sel,
};
use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicBool, AtomicUsize, Ordering},
};

#[test]
fn the_mask_offers_what_the_item_allows() {
    assert_eq!(mask(&DragItem::new()), NSDragOperation::Copy);
    assert_eq!(
        mask(&DragItem::new().allow_move()),
        NSDragOperation::Copy | NSDragOperation::Move
    );
    assert_eq!(
        mask(&DragItem::new().operation(DragOperation::Move)),
        NSDragOperation::Move
    );
    assert_eq!(
        mask(
            &DragItem::new()
                .operation(DragOperation::Link)
                .allow(DragOperation::Copy)
        ),
        NSDragOperation::Link | NSDragOperation::Copy
    );
    assert_eq!(
        mask(&DragItem::new().allow(DragOperation::Ask)),
        NSDragOperation::Copy
    );
    assert_eq!(
        mask(&DragItem::new().operation(DragOperation::Ask)),
        NSDragOperation::None
    );
}

#[test]
fn nothing_is_offered_to_the_apps_own_windows() {
    let m = NSDragOperation::Copy | NSDragOperation::Link;
    assert_eq!(mask_in(m, NSDraggingContext::OutsideApplication, false), m);
    assert_eq!(
        mask_in(m, NSDraggingContext::WithinApplication, false),
        NSDragOperation::None
    );
    // `DragItem::within_app` offers the app's own windows the same operations.
    assert_eq!(mask_in(m, NSDraggingContext::WithinApplication, true), m);
    assert_eq!(mask_in(m, NSDraggingContext::OutsideApplication, true), m);
}

#[test]
fn modifier_keys_only_count_when_several_operations_are_offered() {
    assert!(single(mask(&DragItem::new())));
    assert!(!single(mask(&DragItem::new().allow(DragOperation::Link))));
    assert!(!single(mask(&DragItem::new().allow_move())));
}

#[test]
fn operations_map_to_outcomes() {
    assert_eq!(outcome(NSDragOperation::Copy), DragOutcome::Copied);
    assert_eq!(outcome(NSDragOperation::Move), DragOutcome::Moved);
    assert_eq!(outcome(NSDragOperation::Delete), DragOutcome::Moved);
    assert_eq!(outcome(NSDragOperation::Generic), DragOutcome::MovedInferred);
    assert_eq!(outcome(NSDragOperation::Link), DragOutcome::Linked);
    assert_eq!(outcome(NSDragOperation::None), DragOutcome::Cancelled);
}

impl AsIvars for Rc<Ivars> {
    fn as_ivars(&self) -> &Ivars {
        self
    }
}

fn ivars(log: &Rc<RefCell<Vec<DragOutcome>>>) -> Ivars {
    let log = log.clone();
    Ivars {
        done: RefCell::new(Some(Box::new(move |o| log.borrow_mut().push(o)))),
        mask: Cell::new(NSDragOperation::Copy),
        within_app: Cell::new(false),
        muted: RefCell::default(),
        passthrough: RefCell::default(),
        phase: Cell::new(SessionPhase::Active),
        cancelled: Arc::new(AtomicBool::new(false)),
        monitor: RefCell::default(),
        session: RefCell::default(),
        origin_view: Cell::new(0),
        bounds: Cell::new([0.0; 4]),
        press: Cell::new((0.0, 0.0)),
        backing: Cell::new(None),
    }
}

struct EscapeHarness {
    log: Rc<RefCell<Vec<DragOutcome>>>,
    kept: Rc<Ivars>,
    slot: RefCell<Option<Rc<Ivars>>>,
    eat: Cell<bool>,
    ts: Cell<Option<u64>>,
}

impl EscapeHarness {
    fn new() -> Self {
        let log = Rc::default();
        let kept = Rc::new(ivars(&log));
        let slot = RefCell::new(Some(Rc::clone(&kept)));
        Self {
            log,
            kept,
            slot,
            eat: Cell::new(false),
            ts: Cell::new(None),
        }
    }

    fn detect(&self, event_time: Option<u64>, mouse_down: bool) {
        detect_escape_on(&self.slot, &self.eat, &self.ts, event_time, || mouse_down);
    }

    fn consume(
        &self,
        event_time: Option<u64>,
        pressed: bool,
        repeat: bool,
        mouse_down: bool,
    ) -> bool {
        consume_escape_on(
            &self.slot,
            &self.eat,
            &self.ts,
            event_time,
            pressed,
            repeat,
            || mouse_down,
        )
    }
}

#[test]
fn a_session_that_never_ended_reports_cancelled_once_on_drop() {
    let log = Rc::default();
    let iv = ivars(&log);
    let cancelled = Arc::clone(&iv.cancelled);
    drop(iv);
    assert_eq!(*log.borrow(), [DragOutcome::Cancelled]);
    assert!(
        cancelled.load(Ordering::Acquire),
        "dropped active session suppresses promises"
    );
}

#[test]
fn an_ended_session_does_not_report_again_on_drop() {
    let log = Rc::default();
    let iv = ivars(&log);
    let cancelled = Arc::clone(&iv.cancelled);
    let mut phase = iv.phase.get();
    let out = finish_session(&mut phase, NSDragOperation::Copy, &iv.cancelled).unwrap();
    iv.phase.set(phase);
    let done = iv.done.borrow_mut().take().unwrap();
    report(done, out);
    drop(iv);
    assert_eq!(*log.borrow(), [DragOutcome::Copied]);
    assert!(
        !cancelled.load(Ordering::Acquire),
        "accepted drop keeps async promises enabled after source drop"
    );
}

#[test]
fn escape_cancels_active_session_clears_mask_and_reports_cancelled_once() {
    let mut phase = SessionPhase::Active;
    let cancelled = AtomicBool::new(false);
    let offered = NSDragOperation::Copy | NSDragOperation::Move;
    assert_eq!(
        mask_for(phase, offered, NSDraggingContext::OutsideApplication, false),
        offered
    );
    assert_eq!(
        mask_for(phase, offered, NSDraggingContext::WithinApplication, false),
        NSDragOperation::None
    );
    assert_eq!(
        mask_for(phase, offered, NSDraggingContext::WithinApplication, true),
        offered
    );

    assert!(cancel_on_escape(&mut phase, &cancelled));
    assert_eq!(phase, SessionPhase::Escaped);
    assert!(cancelled.load(Ordering::Acquire));
    assert!(
        !cancel_on_escape(&mut phase, &cancelled),
        "repeat Escape transition is idempotent"
    );

    // Once escaped, no operation is offered to external or in-app destinations.
    assert_eq!(
        mask_for(phase, offered, NSDraggingContext::OutsideApplication, false),
        NSDragOperation::None
    );
    assert_eq!(
        mask_for(phase, offered, NSDraggingContext::WithinApplication, true),
        NSDragOperation::None
    );

    // Even if AppKit reports a non-None operation in a race, Escaped always settles Cancelled once.
    assert_eq!(
        finish_session(&mut phase, NSDragOperation::Copy, &cancelled),
        Some(DragOutcome::Cancelled)
    );
    assert_eq!(phase, SessionPhase::Ended);
    assert!(cancelled.load(Ordering::Acquire));
    assert_eq!(
        finish_session(&mut phase, NSDragOperation::None, &cancelled),
        None
    );
    assert_eq!(drop_session(&mut phase, &cancelled), None);
}

#[test]
fn unaccepted_end_cancels_promises_while_accepted_drop_leaves_them_enabled() {
    let mut phase = SessionPhase::Active;
    let cancelled = AtomicBool::new(false);
    assert_eq!(
        finish_session(&mut phase, NSDragOperation::None, &cancelled),
        Some(DragOutcome::Cancelled)
    );
    assert!(cancelled.load(Ordering::Acquire));

    let mut ok_phase = SessionPhase::Active;
    let ok_cancelled = AtomicBool::new(false);
    assert_eq!(
        finish_session(&mut ok_phase, NSDragOperation::Copy, &ok_cancelled),
        Some(DragOutcome::Copied)
    );
    assert!(!ok_cancelled.load(Ordering::Acquire));
    assert_eq!(drop_session(&mut ok_phase, &ok_cancelled), None);
    assert!(!ok_cancelled.load(Ordering::Acquire));
    assert!(!cancel_on_escape(&mut ok_phase, &ok_cancelled));
    assert!(!ok_cancelled.load(Ordering::Acquire));
}

#[test]
fn escape_filter_swallows_drag_cancel_press_repeats_and_release_only() {
    let mut eat_up = false;
    assert_eq!(
        step_escape_filter(None, &mut eat_up, true, false),
        EscapeDecision::PassThrough
    );
    assert_eq!(
        step_escape_filter(None, &mut eat_up, false, false),
        EscapeDecision::PassThrough
    );

    // Pressing Escape during an active drag consumes and requests cancellation.
    assert_eq!(
        step_escape_filter(Some(SessionPhase::Active), &mut eat_up, true, false),
        EscapeDecision::Consume {
            cancel_active: true
        },
    );
    assert!(eat_up);

    // Auto-repeat while still Escaped or after Ended is swallowed; release clears the latch.
    assert_eq!(
        step_escape_filter(Some(SessionPhase::Escaped), &mut eat_up, true, true),
        EscapeDecision::Consume {
            cancel_active: false
        },
    );
    assert_eq!(
        step_escape_filter(Some(SessionPhase::Ended), &mut eat_up, true, true),
        EscapeDecision::Consume {
            cancel_active: false
        },
    );
    assert_eq!(
        step_escape_filter(Some(SessionPhase::Ended), &mut eat_up, false, false),
        EscapeDecision::Consume {
            cancel_active: false
        },
    );
    assert!(!eat_up);

    // Next Escape after the drag ended passes through normally.
    assert_eq!(
        step_escape_filter(Some(SessionPhase::Ended), &mut eat_up, true, false),
        EscapeDecision::PassThrough,
    );

    // Lost KeyUp recovery: a fresh non-repeat Escape press after Ended clears a stale latch.
    eat_up = true;
    assert_eq!(
        step_escape_filter(Some(SessionPhase::Ended), &mut eat_up, true, false),
        EscapeDecision::PassThrough,
    );
    assert!(!eat_up);
}

#[test]
fn escape_filter_passes_fresh_non_repeat_escape_through_while_escaped() {
    let mut eat_up = true;
    // Auto-repeat of the cancelling press is consumed while Escaped.
    assert_eq!(
        step_escape_filter(Some(SessionPhase::Escaped), &mut eat_up, true, true),
        EscapeDecision::Consume {
            cancel_active: false
        },
    );
    assert!(eat_up);
    // Matching KeyUp clears the latch and is consumed.
    assert_eq!(
        step_escape_filter(Some(SessionPhase::Escaped), &mut eat_up, false, false),
        EscapeDecision::Consume {
            cancel_active: false
        },
    );
    assert!(!eat_up);
    // A fresh non-repeat Escape press while still Escaped must pass through to the app.
    assert_eq!(
        step_escape_filter(Some(SessionPhase::Escaped), &mut eat_up, true, false),
        EscapeDecision::PassThrough,
    );
    assert!(!eat_up);
    // Its repeats and release also pass through once unlatched.
    assert_eq!(
        step_escape_filter(Some(SessionPhase::Escaped), &mut eat_up, true, true),
        EscapeDecision::PassThrough,
    );
    assert_eq!(
        step_escape_filter(Some(SessionPhase::Escaped), &mut eat_up, false, false),
        EscapeDecision::PassThrough,
    );
    // Even if the cancelling KeyUp was lost, a fresh non-repeat press in Escaped clears the
    // stale latch and passes through instead of swallowing future Escapes.
    eat_up = true;
    assert_eq!(
        step_escape_filter(Some(SessionPhase::Escaped), &mut eat_up, true, false),
        EscapeDecision::PassThrough,
    );
    assert!(!eat_up);
}

#[test]
fn stale_drag_auto_cleans_and_passes_escape_through_when_mouse_button_is_up() {
    // 1. Stale Active session encountered via `consume_escape_on` with mouse button up.
    let h = EscapeHarness::new();
    assert!(!h.consume(Some(20), true, false, false));
    assert!(
        h.slot.borrow().is_some(),
        "stale Source must stay alive in LIVE until next drag"
    );
    assert_eq!(h.kept.phase.get(), SessionPhase::Ended);
    assert!(h.kept.cancelled.load(Ordering::Acquire));
    assert!(h.kept.done.borrow().is_none());
    assert!(!h.eat.get());
    assert_eq!(*h.log.borrow(), [DragOutcome::Cancelled]);
    assert_eq!(
        mask_for(
            h.kept.phase.get(),
            NSDragOperation::Copy,
            NSDraggingContext::OutsideApplication,
            false
        ),
        NSDragOperation::None
    );
    // Late AppKit `ended` callback (e.g. after a slide-back animation) is a safe no-op.
    h.kept.finish(NSDragOperation::Copy);
    h.kept.finish(NSDragOperation::None);
    assert_eq!(h.kept.phase.get(), SessionPhase::Ended);
    assert!(h.kept.cancelled.load(Ordering::Acquire));
    assert_eq!(*h.log.borrow(), [DragOutcome::Cancelled]);
    // Subsequent replacement in `begin_in` and drop do not double-report.
    if let Some(prev) = h.slot.take() {
        prev.cancel_stale();
    }
    drop(h.kept);
    assert_eq!(
        *h.log.borrow(),
        [DragOutcome::Cancelled],
        "drop after stale cleanup must not double-report"
    );

    // 2. Stale Active session encountered via `detect_escape_on` (local monitor) with mouse up.
    let h2 = EscapeHarness::new();
    h2.detect(Some(30), false);
    assert!(
        h2.slot.borrow().is_some(),
        "stale Source must stay alive in LIVE until next drag"
    );
    assert_eq!(h2.kept.phase.get(), SessionPhase::Ended);
    assert!(h2.kept.cancelled.load(Ordering::Acquire));
    assert!(h2.kept.done.borrow().is_none());
    assert!(!h2.eat.get());
    assert_eq!(h2.ts.get(), None);
    assert_eq!(*h2.log.borrow(), [DragOutcome::Cancelled]);
    // Late AppKit `ended` callback is a safe no-op while the inert Source stays in LIVE.
    h2.kept.finish(NSDragOperation::Copy);
    assert_eq!(h2.kept.phase.get(), SessionPhase::Ended);
    assert!(h2.kept.cancelled.load(Ordering::Acquire));
    assert_eq!(*h2.log.borrow(), [DragOutcome::Cancelled]);
    // The same Escape press reaches winit and passes through cleanly.
    assert!(!h2.consume(Some(30), true, false, false));
    if let Some(prev) = h2.slot.take() {
        prev.cancel_stale();
    }
    drop(h2.kept);
    assert_eq!(*h2.log.borrow(), [DragOutcome::Cancelled]);
}

#[test]
fn live_drag_escape_swallows_cancelling_press_and_release_but_passes_fresh_escape() {
    let h = EscapeHarness::new();

    // Local monitor observes Escape during a live drag (mouse button down).
    h.detect(Some(10), true);
    assert_eq!(h.kept.phase.get(), SessionPhase::Escaped);
    assert!(h.kept.cancelled.load(Ordering::Acquire));
    assert!(h.eat.get());
    assert_eq!(h.ts.get(), Some(10));
    assert!(
        h.log.borrow().is_empty(),
        "live Escaped session waits for ended or mouse-up"
    );

    // If AppKit also forwards that exact cancelling KeyDown to winit, it is swallowed once.
    assert!(h.consume(Some(10), true, false, true));
    assert_eq!(h.ts.get(), None);
    assert!(h.eat.get());

    // Auto-repeat and matching release are swallowed while still Escaped.
    assert!(h.consume(Some(11), true, true, true));
    assert!(h.consume(Some(12), false, false, true));
    assert!(!h.eat.get());

    // A fresh non-repeat Escape press while still Escaped passes through (even with mouse down).
    h.detect(Some(13), true);
    assert!(
        !h.eat.get(),
        "second Escape in Escaped state must not re-arm latch"
    );
    assert!(!h.consume(Some(13), true, false, true));

    // Releasing the mouse while Escaped auto-cleans the session on the next Escape event,
    // while still swallowing a latched matching KeyUp if Escape was held across mouse-up.
    h.eat.set(true);
    assert!(h.consume(Some(14), false, false, false));
    assert!(
        h.slot.borrow().is_some(),
        "cancelled Source must stay alive in LIVE until next drag"
    );
    assert_eq!(h.kept.phase.get(), SessionPhase::Ended);
    assert!(h.kept.cancelled.load(Ordering::Acquire));
    assert!(!h.eat.get());
    assert_eq!(*h.log.borrow(), [DragOutcome::Cancelled]);
    // Late AppKit `ended` callback after mouse-up is a safe no-op.
    h.kept.finish(NSDragOperation::Copy);
    assert_eq!(*h.log.borrow(), [DragOutcome::Cancelled]);
    assert!(!h.consume(Some(15), true, false, false));
}

#[test]
fn a_panicking_end_callback_does_not_unwind() {
    report(Box::new(|_| panic!("boom")), DragOutcome::Cancelled);
}

#[test]
fn mime_to_uti_maps_standard_and_custom_types() {
    assert_eq!(
        mime_to_uti("image/png").map(|s| s.to_string()).as_deref(),
        Some("public.png")
    );
    assert_eq!(
        mime_to_uti("text/html").map(|s| s.to_string()).as_deref(),
        Some("public.html")
    );
    let gnome_a = mime_to_uti("x-special/gnome-copied-files")
        .expect("gnome UTI")
        .to_string();
    let gnome_b = mime_to_uti("x-special/gnome-copied-files")
        .expect("deterministic UTI")
        .to_string();
    assert_eq!(gnome_a, gnome_b, "dynamic UTI must be deterministic");
    assert!(
        gnome_a.starts_with("dyn."),
        "unregistered MIME should synthesize dyn.* UTI, got {gnome_a}"
    );
    let kde = mime_to_uti("application/x-kde-cutselection")
        .expect("kde UTI")
        .to_string();
    assert!(kde.starts_with("dyn."), "got {kde}");
    assert_ne!(gnome_a, kde);
    let uri_list = mime_to_uti("text/uri-list")
        .expect("uri-list UTI")
        .to_string();
    assert!(!uri_list.is_empty());
}

fn start_for(item: DragItem) -> DragOutStart {
    DragOutStart {
        path: "row".into(),
        item,
        rect: [0.0, 0.0, 100.0, 24.0],
        bounds: [0.0, 0.0, 100.0, 24.0],
        press: (10.0, 10.0),
    }
}

fn write_items_to_private_pasteboard(pb: &NSPasteboard, item: DragItem, expected_count: usize) {
    let items = pasteboard_items(&start_for(item));
    assert_eq!(items.len(), expected_count);
    let ptrs: Vec<*const AnyObject> = items.iter().map(|i| i.as_objc_ptr().cast_const()).collect();
    pb.clear_contents();
    // SAFETY: every element in `items` is a live `NSPasteboardItem` conforming to `NSPasteboardWriting`.
    let ok = unsafe {
        let objects = NSArray::from_ptrs(&ptrs);
        pb.write_objects(&objects)
    };
    assert!(ok);
}

#[test]
fn pasteboard_items_round_trip_custom_mime_data_on_private_pasteboard() {
    let Some(pb) = crate::clipboard::macos::test_pasteboard::unique() else {
        return;
    };
    let item = DragItem::new()
        .data("text/uri-list", "sftp://host/file.txt\r\n")
        .data("x-special/gnome-copied-files", "copy\nsftp://host/file.txt")
        .data("application/x-kde-cutselection", b"0".as_slice())
        .data("application/x-rune-test-id", b"drag-42".as_slice());
    write_items_to_private_pasteboard(&pb, item, 1);
    for (mime, expected) in [
        ("text/uri-list", b"sftp://host/file.txt\r\n".as_slice()),
        (
            "x-special/gnome-copied-files",
            b"copy\nsftp://host/file.txt".as_slice(),
        ),
        ("application/x-kde-cutselection", b"0".as_slice()),
        ("application/x-rune-test-id", b"drag-42".as_slice()),
    ] {
        let uti = mime_to_uti(mime).expect("UTI");
        let got = pb.data_for_type(&uti).expect("round-tripped data").to_vec();
        assert_eq!(got, expected, "mismatch for {mime} ({uti})");
    }
}

#[test]
fn pasteboard_items_let_custom_data_override_builtin_png_and_ride_on_first_file() {
    let Some(pb) = crate::clipboard::macos::test_pasteboard::unique() else {
        return;
    };
    let item = DragItem::new()
        .file("/tmp/first.txt")
        .file("/tmp/second.txt")
        .png(b"builtin-png".as_slice())
        .data("image/png", b"override-png".as_slice())
        .data("application/x-kde-cutselection", b"0".as_slice());
    write_items_to_private_pasteboard(&pb, item, 2);
    let written = array_pasteboard_items(&pb);
    assert_eq!(written.len(), 2);
    let first = &written[0];
    let second = &written[1];
    let kde_uti = mime_to_uti("application/x-kde-cutselection").expect("kde UTI");
    // SAFETY: `NSPasteboardTypePNG` and `NSPasteboardTypeFileURL` are immutable AppKit statics.
    let (ty_png, ty_file_url) = unsafe {
        (
            static_nsstring(NSPasteboardTypePNG),
            static_nsstring(NSPasteboardTypeFileURL),
        )
    };
    assert_eq!(
        first.data_for_type(&ty_png).map(|d| d.to_vec()),
        Some(b"override-png".to_vec())
    );
    assert!(first.string_for_type(&ty_file_url).is_some());
    assert_eq!(
        first.data_for_type(&kde_uti).map(|d| d.to_vec()),
        Some(b"0".to_vec())
    );
    assert!(second.string_for_type(&ty_file_url).is_some());
    assert!(
        second.data_for_type(&kde_uti).is_none(),
        "custom data rides on the first item only"
    );
}

#[test]
fn promise_uti_resolves_mime_extension_and_fallback() {
    let by_mime = PromisedFile::bytes("blob.bin", || Ok(Vec::new())).mime("application/pdf");
    assert_eq!(promise_uti(&by_mime).to_string(), "com.adobe.pdf");

    let by_ext = PromisedFile::bytes("photo.png", || Ok(Vec::new()));
    assert_eq!(promise_uti(&by_ext).to_string(), "public.png");

    let fallback = PromisedFile::bytes("README", || Ok(Vec::new()));
    assert_eq!(promise_uti(&fallback).to_string(), "public.data");
}

fn invoke_write_promise(
    provider: &NSFilePromiseProvider,
    dest_url: &NSURL,
    on_done: impl Fn(*mut NSError) + 'static,
) {
    // SAFETY: `provider` is a live `NSFilePromiseProvider`; `delegate` returns a weak/+0 pointer.
    let delegate_raw: *mut AnyObject = unsafe { msg_send![provider, delegate] };
    // SAFETY: `delegate_raw` is null or a valid live delegate retained via `userInfo`.
    let delegate = unsafe { Retained::retain_raw(delegate_raw) }.expect("delegate");
    let block: RcBlock<dyn Fn(*mut NSError) + 'static> = RcBlock::new(on_done);
    // SAFETY: calling our delegate's write selector with a live file URL and completion block.
    unsafe {
        let (): () = msg_send![
            &delegate,
            filePromiseProvider: provider.as_ptr(),
            writePromiseToURL: dest_url.as_ptr(),
            completionHandler: block.as_ptr()
        ];
    }
}

#[test]
fn promise_provider_delegate_selectors_lazy_cancel_write_and_error() {
    // 1. Cancelled drag (dropped provider) never invokes writer.
    let cancel_calls = Arc::new(AtomicUsize::new(0));
    let cancel_calls_c = Arc::clone(&cancel_calls);
    let cancel_promise = PromisedFile::bytes("../../never.txt", move || {
        cancel_calls_c.fetch_add(1, Ordering::SeqCst);
        Ok(b"nope".to_vec())
    });
    let queue = NSOperationQueue::new();
    let active = Arc::new(AtomicBool::new(false));
    let provider = promise_provider(&cancel_promise, queue.clone(), Arc::clone(&active));
    // SAFETY: `provider` is a live `NSFilePromiseProvider`; `delegate` returns a weak/+0 pointer.
    let delegate_raw: *mut AnyObject = unsafe { msg_send![&provider, delegate] };
    // SAFETY: `delegate_raw` is null or a valid live delegate retained via `userInfo`.
    let delegate =
        unsafe { Retained::retain_raw(delegate_raw) }.expect("delegate retained via userInfo");
    let responds = |s: Sel| {
        // SAFETY: `delegate` is a live `RuneFilePromiseDelegate` instance.
        let ok: BOOL = unsafe { msg_send![&delegate, respondsToSelector: s] };
        from_objc_bool(ok)
    };
    assert!(responds(sel!(filePromiseProvider:fileNameForType:)));
    assert!(responds(sel!(filePromiseProvider:writePromiseToURL:completionHandler:)));
    assert!(responds(sel!(operationQueueForFilePromiseProvider:)));
    // SAFETY: `provider` is a live `NSFilePromiseProvider`; `fileType` returns an `NSString *`.
    let uti_raw: *const AnyObject = unsafe { msg_send![&provider, fileType] };
    // SAFETY: `uti_raw` is a valid `NSString *` returned by `fileType`.
    let uti = unsafe { NSString::retain_ptr(uti_raw) }.expect("fileType");
    let reported_name = autoreleasepool(|| {
        // SAFETY: invoking our own `NSFilePromiseProviderDelegate` selector with live objects.
        let raw: *const AnyObject = unsafe {
            msg_send![
                &delegate,
                filePromiseProvider: provider.as_ptr(),
                fileNameForType: uti.as_objc_ptr()
            ]
        };
        // SAFETY: `raw` is a valid autoreleased `NSString *` retained before the pool drains.
        unsafe { NSString::retain_ptr(raw) }.expect("fileNameForType")
    });
    assert_eq!(reported_name.to_string(), "never.txt");
    drop(delegate);
    drop(provider);
    assert_eq!(
        cancel_calls.load(Ordering::SeqCst),
        0,
        "cancel must never invoke writer"
    );

    // 2. Write succeeds lazily once and passes null NSError to completionHandler.
    let tmp = std::env::temp_dir().join(format!("rune-mac-promise-ok-{}.txt", std::process::id()));
    std::fs::remove_file(&tmp).ok();
    let write_calls = Arc::new(AtomicUsize::new(0));
    let write_calls_c = Arc::clone(&write_calls);
    let ok_promise = PromisedFile::new("ok.txt", move |dest| {
        write_calls_c.fetch_add(1, Ordering::SeqCst);
        std::fs::write(dest, b"hello mac")
    });
    let provider = promise_provider(&ok_promise, queue.clone(), Arc::clone(&active));
    let dest_url =
        NSURL::file_url_with_path(&NSString::from_str(&tmp.to_string_lossy())).expect("dest URL");
    let got_err: Arc<Mutex<Option<bool>>> = Arc::new(Mutex::new(None));
    let got_err_c = Arc::clone(&got_err);
    invoke_write_promise(&provider, &dest_url, move |err| {
        *got_err_c.lock().unwrap() = Some(!err.is_null());
    });
    assert_eq!(*got_err.lock().unwrap(), Some(false));
    assert_eq!(write_calls.load(Ordering::SeqCst), 1);
    assert_eq!(std::fs::read(&tmp).unwrap(), b"hello mac");
    std::fs::remove_file(&tmp).ok();

    // 3. Failing writer reports non-null NSError and calls on_error once.
    let err_logged = Arc::new(AtomicUsize::new(0));
    let err_logged_c = Arc::clone(&err_logged);
    let fail_promise = PromisedFile::new("fail.txt", |_| {
        Err(std::io::Error::new(
            std::io::ErrorKind::PermissionDenied,
            "denied",
        ))
    })
    .on_error(move |_| {
        err_logged_c.fetch_add(1, Ordering::SeqCst);
    });
    let provider = promise_provider(&fail_promise, queue, active);
    let got_err2: Arc<Mutex<Option<String>>> = Arc::new(Mutex::new(None));
    let got_err2_c = Arc::clone(&got_err2);
    invoke_write_promise(&provider, &dest_url, move |err| {
        // SAFETY: when non-null, `err` points to the live `NSError` created by our delegate.
        let msg = unsafe { err.as_ref().map(|e| e.localized_description().to_string()) };
        *got_err2_c.lock().unwrap() = msg;
    });
    assert!(
        got_err2
            .lock()
            .unwrap()
            .as_deref()
            .is_some_and(|s| s.contains("denied"))
    );
    assert_eq!(err_logged.load(Ordering::SeqCst), 1);
}

#[test]
fn promise_provider_suppresses_write_when_session_cancelled_by_escape() {
    let tmp = std::env::temp_dir().join(format!("rune-mac-promise-esc-{}.txt", std::process::id()));
    std::fs::remove_file(&tmp).ok();

    let write_calls = Arc::new(AtomicUsize::new(0));
    let write_calls_c = Arc::clone(&write_calls);
    let err_calls = Arc::new(AtomicUsize::new(0));
    let err_calls_c = Arc::clone(&err_calls);
    let promise = PromisedFile::new("escaped.txt", move |dest| {
        write_calls_c.fetch_add(1, Ordering::SeqCst);
        std::fs::write(dest, b"should never be written")
    })
    .on_error(move |_| {
        err_calls_c.fetch_add(1, Ordering::SeqCst);
    });

    let queue = NSOperationQueue::new();
    let cancelled = Arc::new(AtomicBool::new(false));
    let provider = promise_provider(&promise, queue, Arc::clone(&cancelled));

    // Escape flips the session's shared cancellation flag before drop fulfillment.
    let mut phase = SessionPhase::Active;
    assert!(cancel_on_escape(&mut phase, &cancelled));

    let dest_url =
        NSURL::file_url_with_path(&NSString::from_str(&tmp.to_string_lossy())).expect("dest URL");
    let seen: Arc<Mutex<Option<(String, isize)>>> = Arc::new(Mutex::new(None));
    let seen_c = Arc::clone(&seen);
    invoke_write_promise(&provider, &dest_url, move |err| {
        // SAFETY: `err` is the live `NSError` created by `cancelled_nserror()`.
        let info = unsafe { err.as_ref().map(|e| (e.domain().to_string(), e.code())) };
        *seen_c.lock().unwrap() = info;
    });
    // SAFETY: `NSCocoaErrorDomain` is an immutable Foundation static.
    let expected_domain = unsafe { static_nsstring(NSCocoaErrorDomain) }.to_string();
    assert_eq!(
        *seen.lock().unwrap(),
        Some((expected_domain, NS_USER_CANCELLED_ERROR))
    );
    assert_eq!(
        write_calls.load(Ordering::SeqCst),
        0,
        "Escape-cancelled promise must never run writer"
    );
    assert_eq!(
        err_calls.load(Ordering::SeqCst),
        0,
        "Escape cancel must not fire on_error"
    );
    assert!(
        !tmp.exists(),
        "Escape-cancelled promise must not write destination file"
    );
}

#[test]
fn dragging_writers_include_promised_files_alongside_eager_items() {
    let item = DragItem::new()
        .text("caption")
        .promise_bytes("first.pdf", || Ok(b"1".to_vec()))
        .promise_bytes("second.txt", || Ok(b"2".to_vec()));
    let cancelled = Arc::new(AtomicBool::new(false));
    let writers = dragging_writers(&start_for(item), &cancelled);
    assert_eq!(
        writers.len(),
        3,
        "1 pasteboard item + 2 file promise providers"
    );
}

#[test]
fn promise_uti_maps_folder_mime_to_public_folder_while_mime_to_uti_stays_data() {
    for (name, mime) in [
        ("photos", PromisedFile::FOLDER_MIME),
        ("photos", "INODE/DIRECTORY"),
        ("photos", "inode/directory;charset=utf-8"),
        ("archive.2026", PromisedFile::FOLDER_MIME),
    ] {
        let folder = PromisedFile::new(name, |dest| std::fs::create_dir(dest)).mime(mime);
        assert_eq!(
            promise_uti(&folder).to_string(),
            "public.folder",
            "expected public.folder for name={name:?} mime={mime:?}"
        );
    }

    let raw = mime_to_uti("inode/directory").expect("inode/directory UTI");
    let raw_str = raw.to_string();
    assert!(
        raw_str.starts_with("dyn."),
        "mime_to_uti must stay on dyn.* public.data, got {raw_str}"
    );
    assert_ne!(raw_str, "public.folder");
    if let Some(cls) = lookup_class(c"UTType") {
        let conforms = autoreleasepool(|| {
            let data_id = NSString::from_str("public.data");
            // SAFETY: `UTType` is Apple's `UniformTypeIdentifiers` class; `typeWithIdentifier:`
            // returns an autoreleased `UTType *` or nil, `conformsToType:` returns `BOOL` for a
            // non-nil `UTType *`, and `autoreleasepool` bounds the temporary objects.
            unsafe {
                let raw_ut_ptr: *mut AnyObject =
                    msg_send![cls, typeWithIdentifier: raw.as_objc_ptr()];
                let data_ut_ptr: *mut AnyObject =
                    msg_send![cls, typeWithIdentifier: data_id.as_objc_ptr()];
                match (
                    Retained::retain_raw(raw_ut_ptr),
                    Retained::retain_raw(data_ut_ptr),
                ) {
                    (Some(r), Some(d)) => {
                        let ok: BOOL = msg_send![&r, conformsToType: d.as_ptr()];
                        from_objc_bool(ok)
                    }
                    _ => false,
                }
            }
        });
        assert!(conforms, "expected {raw_str} to conform to public.data");
    }
}

#[test]
fn promise_provider_handles_mixed_file_and_folder_promises() {
    let root =
        std::env::temp_dir().join(format!("rune-mac-promise-mixed-{}", std::process::id()));
    std::fs::remove_dir_all(&root).ok();
    std::fs::create_dir_all(&root).expect("create temp dir");

    let file_promise = PromisedFile::new("report.pdf", |dest| std::fs::write(dest, b"hi"))
        .mime("application/pdf");
    let folder_promise = PromisedFile::new("bundle.2026", |dest| {
        std::fs::create_dir(dest)?;
        std::fs::write(dest.join("inside.txt"), b"nested")
    })
    .mime(PromisedFile::FOLDER_MIME);

    let queue = NSOperationQueue::new();
    let cancelled = Arc::new(AtomicBool::new(false));
    let file_provider = promise_provider(&file_promise, queue.clone(), Arc::clone(&cancelled));
    let folder_provider = promise_provider(&folder_promise, queue, cancelled);

    let file_type = |provider: &NSFilePromiseProvider| -> String {
        autoreleasepool(|| {
            // SAFETY: `provider` is a live `NSFilePromiseProvider`; `fileType` returns an
            // `NSString *` retained before the pool drains.
            let raw: *const AnyObject = unsafe { msg_send![provider, fileType] };
            // SAFETY: `raw` is a valid `NSString *` returned by `fileType`.
            unsafe { NSString::retain_ptr(raw) }
                .expect("fileType")
                .to_string()
        })
    };
    assert_eq!(file_type(&file_provider), "com.adobe.pdf");
    assert_eq!(file_type(&folder_provider), "public.folder");

    let file_dest = root.join("report.pdf");
    let folder_dest = root.join("bundle.2026");
    let file_url = NSURL::file_url_with_path(&NSString::from_str(&file_dest.to_string_lossy()))
        .expect("file URL");
    let folder_url =
        NSURL::file_url_with_path(&NSString::from_str(&folder_dest.to_string_lossy()))
            .expect("folder URL");

    let file_err: Arc<Mutex<Option<bool>>> = Arc::new(Mutex::new(None));
    let file_err_c = Arc::clone(&file_err);
    invoke_write_promise(&file_provider, &file_url, move |err| {
        *file_err_c.lock().unwrap() = Some(!err.is_null());
    });
    let folder_err: Arc<Mutex<Option<bool>>> = Arc::new(Mutex::new(None));
    let folder_err_c = Arc::clone(&folder_err);
    invoke_write_promise(&folder_provider, &folder_url, move |err| {
        *folder_err_c.lock().unwrap() = Some(!err.is_null());
    });

    assert_eq!(*file_err.lock().unwrap(), Some(false));
    assert_eq!(*folder_err.lock().unwrap(), Some(false));
    assert_eq!(std::fs::read(&file_dest).unwrap(), b"hi");
    assert!(folder_dest.is_dir());
    assert_eq!(std::fs::read(folder_dest.join("inside.txt")).unwrap(), b"nested");

    std::fs::remove_dir_all(&root).ok();
}

#[test]
fn screen_frame_for_location_flips_hotspot_and_stacks_extra_items() {
    // 120x24 image with hotspot (12, 8) at press (50, 40) -> top-left frame [38, 32, 120, 24].
    // In bottom-left screen coords at loc (300, 500): x = 300 - 12 = 288, y = 500 - 16 = 484.
    assert_eq!(
        super::screen_frame_for_location((300.0, 500.0), [38.0, 32.0, 120.0, 24.0], (50.0, 40.0), 0),
        [288.0, 484.0, 120.0, 24.0],
    );
    // Second item trails 3 pt down-right (+3 x, -3 y); capped at 4 steps (12 pt).
    assert_eq!(
        super::screen_frame_for_location((300.0, 500.0), [38.0, 32.0, 120.0, 24.0], (50.0, 40.0), 1),
        [291.0, 481.0, 120.0, 24.0],
    );
    assert_eq!(
        super::screen_frame_for_location((300.0, 500.0), [38.0, 32.0, 120.0, 24.0], (50.0, 40.0), 9),
        [300.0, 472.0, 120.0, 24.0],
    );
    // Without an active session/view, set_drag_image is a clean no-op.
    let img = crate::drag_out::DragImage::rgba(2, 2, &[255; 16]).unwrap();
    assert!(!super::set_drag_image(|| None, &img));
}
