use std::sync::{Arc, Mutex};

use crate::app::WindowRequest;
use crate::platform::reopen::{self, Candidate};
use crate::window::WakeEvent;
use crate::window::handle::requests::BoundRequestCapture;
use crate::window::handle::{BoundSink, WindowHandle};

use super::drain_reopen_requests_with;

fn tag(event: &WakeEvent) -> &'static str {
    match event {
        WakeEvent::Window(_, WindowRequest::Close) => "close",
        WakeEvent::Window(_, WindowRequest::Hide) => "hide",
        WakeEvent::Window(_, WindowRequest::Show) => "show",
        WakeEvent::Window(_, WindowRequest::Open(_)) => "open",
        WakeEvent::Focus(_) => "focus",
        WakeEvent::Position(_, _) => "pos",
        WakeEvent::App(_) => "app",
        WakeEvent::AppColorScheme => "scheme",
        WakeEvent::FileDrop => "drop",
        _ => "other",
    }
}

fn bound_handle(key: &str, slot: usize, forwarded: &Arc<Mutex<Vec<(usize, &'static str)>>>) -> WindowHandle {
    let handle = WindowHandle::new(key);
    let sink = Arc::clone(forwarded);
    handle.bind_sink(
        BoundSink::Test(Arc::new(move |ev| {
            sink.lock().unwrap().push((slot, tag(&ev)));
        })),
        slot,
        false,
    );
    handle
}

#[test]
fn capture_holds_window_requests_in_order_and_passes_unrelated_wakes_through() {
    let forwarded = Arc::new(Mutex::new(Vec::new()));
    let extra = bound_handle("extra", 1, &forwarded);

    let capture = BoundRequestCapture::start();
    extra.set_position((10, 20));
    extra.open();
    extra.focus();
    extra.hide();
    extra.close();
    extra.send(WakeEvent::App);
    extra.send(|_| WakeEvent::AppColorScheme);
    extra.send(|_| WakeEvent::FileDrop);

    assert_eq!(
        *forwarded.lock().unwrap(),
        vec![(1, "app"), (1, "scheme"), (1, "drop")],
        "non-window-lifecycle wakes must bypass capture",
    );

    let taken: Vec<_> = capture.take().into_iter().map(|(_, slot, ev)| (slot, tag(&ev))).collect();
    assert_eq!(taken, vec![(1, "pos"), (1, "open"), (1, "focus"), (1, "hide"), (1, "close")]);
    assert!(capture.take().is_empty());

    drop(capture);
    assert_eq!(forwarded.lock().unwrap().len(), 3, "taken events are not re-sent on drop");
}

#[test]
fn capture_forwards_untaken_events_on_drop_and_nested_scopes() {
    let forwarded = Arc::new(Mutex::new(Vec::new()));
    let extra = bound_handle("extra", 2, &forwarded);

    {
        let outer = BoundRequestCapture::start();
        extra.show();
        {
            let _inner = BoundRequestCapture::start();
            extra.close();
        }
        assert!(forwarded.lock().unwrap().is_empty(), "inner drop merges into outer capture");
        drop(outer);
    }

    assert_eq!(*forwarded.lock().unwrap(), vec![(2, "show"), (2, "close")]);

    // Unwinding also restores the thread-local and forwards untaken events.
    forwarded.lock().unwrap().clear();
    let res = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let _guard = BoundRequestCapture::start();
        extra.hide();
        panic!("boom");
    }));
    assert!(res.is_err());
    assert_eq!(*forwarded.lock().unwrap(), vec![(2, "hide")]);
}

#[test]
fn reopen_drain_applies_window_handle_close_before_picking_target() {
    struct FakeWindow {
        keep_running: bool,
        finished: bool,
        visible: bool,
        hidden_at: Option<u64>,
        main: bool,
        on_close: Option<WindowHandle>,
    }

    impl FakeWindow {
        fn candidate(&self) -> Candidate {
            Candidate {
                reopenable: !self.finished,
                visible: self.visible,
                minimized: false,
                hidden_at: self.hidden_at,
                main: self.main,
            }
        }
    }

    for extra_keep_running in [false, true] {
        let forwarded = Arc::new(Mutex::new(Vec::new()));
        let extra = bound_handle("extra", 1, &forwarded);
        let third = bound_handle("third", 2, &forwarded);

        let mut windows = vec![
            FakeWindow { keep_running: true, finished: false, visible: false, hidden_at: Some(1), main: true, on_close: None },
            FakeWindow { keep_running: extra_keep_running, finished: false, visible: true, hidden_at: None, main: false, on_close: Some(third) },
            FakeWindow { keep_running: false, finished: false, visible: true, hidden_at: None, main: false, on_close: None },
        ];
        let before: Vec<_> = windows.iter().map(FakeWindow::candidate).collect();
        assert!(reopen::has_visible(&before));

        let capture = BoundRequestCapture::start();
        // `on_reopen` closes `extra` and returns `false`; `extra`'s `on_close` cascades to `third`.
        extra.close();

        let mut next_stamp = 2u64;
        drain_reopen_requests_with(
            &mut windows,
            &capture,
            |_| false,
            |_| {},
            |_| false,
            |ws, slot, ev| {
                if matches!(ev, WakeEvent::Window(_, WindowRequest::Close)) {
                    let w = &mut ws[slot];
                    w.visible = false;
                    if w.keep_running {
                        w.hidden_at = Some(next_stamp);
                        next_stamp += 1;
                    } else {
                        w.finished = true;
                    }
                    if let Some(next) = w.on_close.take() {
                        next.close();
                    }
                }
            },
        );
        drop(capture);

        let after: Vec<_> = windows.iter().map(FakeWindow::candidate).collect();
        assert_eq!(
            reopen::target_after_hooks(&before, &after),
            Some(0),
            "main window must come back when extra_keep_running={extra_keep_running}",
        );
        assert!(forwarded.lock().unwrap().is_empty(), "no duplicate close remains in the event loop");
    }
}

#[test]
fn reopen_drain_reruns_after_window_tx_and_forwards_when_exiting_or_bounded() {
    let forwarded = Arc::new(Mutex::new(Vec::new()));
    let a = bound_handle("a", 0, &forwarded);

    // A delivered `Tx::in_window` triggers another `apply_pending` pass.
    let capture = BoundRequestCapture::start();
    let mut state = (0usize, true);
    drain_reopen_requests_with(
        &mut state,
        &capture,
        |_| false,
        |s| s.0 += 1,
        |s| std::mem::take(&mut s.1),
        |_, _, _| {},
    );
    drop(capture);
    assert_eq!(state.0, 2);

    // Exiting mid-batch forwards the rest of the batch straight to the sink without re-capturing.
    let capture = BoundRequestCapture::start();
    a.hide();
    a.close();
    let mut exiting = false;
    let mut seen = Vec::new();
    drain_reopen_requests_with(
        &mut exiting,
        &capture,
        |e| *e,
        |_| {},
        |_| false,
        |e, slot, ev| {
            seen.push((slot, tag(&ev)));
            *e = true;
        },
    );
    drop(capture);
    assert_eq!(seen, vec![(0, "hide")]);
    assert_eq!(*forwarded.lock().unwrap(), vec![(0, "close")]);

    // Self-requeuing loop stops at the pass bound and forwards the remaining event on drop.
    forwarded.lock().unwrap().clear();
    let capture = BoundRequestCapture::start();
    a.hide();
    let mut count = 0usize;
    drain_reopen_requests_with(
        &mut count,
        &capture,
        |_| false,
        |_| {},
        |_| false,
        |c, _, _| {
            *c += 1;
            a.hide();
        },
    );
    drop(capture);
    assert_eq!(count, 8);
    assert_eq!(*forwarded.lock().unwrap(), vec![(0, "hide")]);
}
