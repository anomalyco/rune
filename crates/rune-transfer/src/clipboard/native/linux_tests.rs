use std::cell::RefCell;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, mpsc};
use std::time::Duration;

use rune_core::zeroize::Zeroizing;

use super::{
    SelectedBackend, fallback_is_alive, read_wayland_primary, select_backend, try_handoff_write,
};
use crate::clipboard::native::WorkerSlot;
use crate::clipboard::wayland::{
    DataControlBoard, WaylandClipboardCmd, notify_external_selection,
};
use crate::clipboard::{
    Backend, ClipboardContent, ClipboardOffer, ClipboardWrite, CopyError, Purpose, Reply, Request,
};

#[test]
fn select_backend_prefers_data_control_then_window_device_then_x11() {
    let run = |dc: Option<&'static str>, wd: Option<&'static str>, x11: Option<&'static str>| {
        let probed = RefCell::new(Vec::new());
        let picked = select_backend(
            || {
                probed.borrow_mut().push("data_control");
                dc
            },
            || {
                probed.borrow_mut().push("window_device");
                wd
            },
            || {
                probed.borrow_mut().push("x11");
                x11
            },
        );
        (picked, probed.into_inner())
    };
    assert_eq!(
        run(Some("dc"), Some("wd"), Some("x11")),
        (Some(SelectedBackend::DataControl("dc")), vec!["data_control"]),
    );
    assert_eq!(
        run(None, Some("wd"), Some("x11")),
        (Some(SelectedBackend::WindowDevice("wd")), vec!["data_control", "window_device"]),
    );
    assert_eq!(
        run(None, None, Some("x11")),
        (Some(SelectedBackend::X11("x11")), vec!["data_control", "window_device", "x11"]),
    );
    assert_eq!(
        run(None, None, None),
        (None, vec!["data_control", "window_device", "x11"]),
    );
}

#[test]
fn fallback_is_alive_retires_xwayland_only_when_idle_and_window_device_is_ready() {
    assert!(fallback_is_alive(true, false, false));
    assert!(fallback_is_alive(true, true, false));
    assert!(!fallback_is_alive(false, false, false));
    assert!(!fallback_is_alive(false, true, false));

    assert!(!fallback_is_alive(true, false, true));
    assert!(fallback_is_alive(true, true, true));
    assert!(!fallback_is_alive(false, false, true));
    assert!(!fallback_is_alive(false, true, true));
}

#[test]
fn read_wayland_primary_falls_back_to_x11_only_on_window_device_miss() {
    let x11_calls = RefCell::new(0usize);
    let bump = || *x11_calls.borrow_mut() += 1;

    assert_eq!(
        read_wayland_primary(
            false,
            || Some("from-data-control".to_owned()),
            || {
                bump();
                Some("from-x11".to_owned())
            }
        )
        .as_deref(),
        Some("from-data-control"),
    );
    assert_eq!(*x11_calls.borrow(), 0);
    assert_eq!(
        read_wayland_primary(
            false,
            || None::<String>,
            || {
                bump();
                Some("from-x11".to_owned())
            }
        ),
        None,
    );
    assert_eq!(*x11_calls.borrow(), 0);
    assert_eq!(
        read_wayland_primary(
            true,
            || None::<String>,
            || {
                bump();
                Some("from-xwayland".to_owned())
            }
        )
        .as_deref(),
        Some("from-xwayland"),
    );
    assert_eq!(*x11_calls.borrow(), 1);
    assert_eq!(
        read_wayland_primary(
            true,
            || None::<Vec<u8>>,
            || {
                bump();
                Some(b"<b>hi</b>".to_vec())
            }
        )
        .as_deref(),
        Some(&b"<b>hi</b>"[..]),
    );
    assert_eq!(*x11_calls.borrow(), 2);
    assert_eq!(
        read_wayland_primary(
            true,
            || None::<Vec<u8>>,
            || {
                bump();
                None
            }
        ),
        None,
    );
    assert_eq!(*x11_calls.borrow(), 3);
}

#[test]
fn try_handoff_write_returns_replacement_only_after_write_succeeds() {
    assert_eq!(try_handoff_write(|| None::<&str>, |_| Ok(())), None);

    let failed = try_handoff_write(|| Some("wl-window"), |_| Err("no input serial".to_owned()));
    assert_eq!(failed, Some(Err("no input serial".to_owned())));

    let succeeded = try_handoff_write(|| Some("wl-window"), |_| Ok(()));
    assert_eq!(succeeded, Some(Ok("wl-window")));

    // Compatibility hook remains safe to call without spawning a worker.
    notify_external_selection(true);
}

#[derive(Default)]
struct MockEnv {
    window_device_ready: Arc<AtomicBool>,
    window_device_write_fails: Arc<AtomicBool>,
    x11_available: bool,
    x11_holds_selection: Arc<AtomicBool>,
    fallback_dropped: Arc<AtomicBool>,
    opens: Arc<AtomicUsize>,
    x11_primary_text: Option<&'static str>,
}

impl MockEnv {
    fn new(x11_available: bool) -> Arc<Self> {
        Arc::new(Self { x11_available, ..Self::default() })
    }

    fn slot(self: &Arc<Self>) -> WorkerSlot {
        let env = Arc::clone(self);
        WorkerSlot::new(move || {
            env.opens.fetch_add(1, Ordering::SeqCst);
            let ready = env.window_device_ready.load(Ordering::Acquire);
            let kind = select_backend(
                || None,
                || ready.then_some("wayland-window-device"),
                || env.x11_available.then_some("x11-fallback"),
            )?;
            Some(MockLinuxBoard { kind, env: Arc::clone(&env) })
        })
    }
}

struct MockLinuxBoard {
    kind: SelectedBackend<&'static str, &'static str>,
    env: Arc<MockEnv>,
}

impl Drop for MockLinuxBoard {
    fn drop(&mut self) {
        if matches!(self.kind, SelectedBackend::X11(_)) {
            self.env.fallback_dropped.store(true, Ordering::Release);
        }
    }
}

impl MockLinuxBoard {
    fn try_handoff(&mut self, offer: Option<&ClipboardOffer>) -> Option<Result<(), String>> {
        if !matches!(self.kind, SelectedBackend::X11(_)) {
            return None;
        }
        let res = try_handoff_write(
            || {
                self.env
                    .window_device_ready
                    .load(Ordering::Acquire)
                    .then_some("wayland-window-device")
            },
            |_| {
                if self.env.window_device_write_fails.load(Ordering::Acquire) {
                    if let Some(offer) = offer {
                        offer.fire_lost();
                    }
                    Err("no Wayland input to own the clipboard with yet".to_owned())
                } else {
                    if let Some(offer) = offer {
                        offer.fire_lost();
                    }
                    Ok(())
                }
            },
        )?;
        match res {
            Ok(label) => {
                self.env.fallback_dropped.store(true, Ordering::Release);
                self.env.x11_holds_selection.store(false, Ordering::Release);
                self.kind = SelectedBackend::WindowDevice(label);
                Some(Ok(()))
            }
            Err(err) => Some(Err(err)),
        }
    }
}

impl Backend for MockLinuxBoard {
    fn write(&mut self, _copy: &ClipboardWrite) -> Result<(), String> {
        if let Some(res) = self.try_handoff(None) {
            return res;
        }
        if matches!(self.kind, SelectedBackend::X11(_)) {
            self.env.x11_holds_selection.store(true, Ordering::Release);
        }
        Ok(())
    }

    fn write_offer(&mut self, offer: &ClipboardOffer, _: bool) -> Result<(), String> {
        if let Some(res) = self.try_handoff(Some(offer)) {
            return res;
        }
        if matches!(self.kind, SelectedBackend::WindowDevice(_)) {
            offer.fire_lost();
        }
        if matches!(self.kind, SelectedBackend::X11(_)) {
            self.env.x11_holds_selection.store(true, Ordering::Release);
        }
        Ok(())
    }

    fn text(&mut self) -> Option<Zeroizing<String>> {
        match self.kind {
            SelectedBackend::DataControl(s)
            | SelectedBackend::WindowDevice(s)
            | SelectedBackend::X11(s) => Some(Zeroizing::new(s.to_owned())),
        }
    }

    fn primary_text(&mut self) -> Option<String> {
        match self.kind {
            SelectedBackend::DataControl(_) => Some("data-control-primary".to_owned()),
            SelectedBackend::WindowDevice(_) => read_wayland_primary(
                true,
                || None,
                || self.env.x11_primary_text.map(str::to_owned),
            ),
            SelectedBackend::X11(_) => self.env.x11_primary_text.map(str::to_owned),
        }
    }

    fn read_primary_format(&mut self, mime: &str) -> Option<Vec<u8>> {
        match self.kind {
            SelectedBackend::DataControl(_) => Some(format!("dc:{mime}").into_bytes()),
            SelectedBackend::WindowDevice(_) => read_wayland_primary(
                true,
                || None,
                || {
                    self.env
                        .x11_primary_text
                        .map(|t| format!("{mime}:{t}").into_bytes())
                },
            ),
            SelectedBackend::X11(_) => self
                .env
                .x11_primary_text
                .map(|t| format!("{mime}:{t}").into_bytes()),
        }
    }

    fn revision(&self) -> Option<u64> {
        None
    }

    fn clear(&mut self) -> Result<(), String> {
        if matches!(self.kind, SelectedBackend::X11(_)) {
            self.env.x11_holds_selection.store(false, Ordering::Release);
        }
        Ok(())
    }

    fn handles_own_lost_notice(&self) -> bool {
        true
    }

    fn holds_selection(&self) -> bool {
        match self.kind {
            SelectedBackend::X11(_) => self.env.x11_holds_selection.load(Ordering::Acquire),
            _ => false,
        }
    }

    fn is_alive(&self) -> bool {
        let ready = self.env.window_device_ready.load(Ordering::Acquire);
        match self.kind {
            SelectedBackend::DataControl(_) => true,
            SelectedBackend::WindowDevice(_) => ready,
            SelectedBackend::X11(_) => fallback_is_alive(true, self.holds_selection(), ready),
        }
    }
}

fn read_slot_text(slot: &WorkerSlot) -> Option<String> {
    let (reply, rx) = mpsc::channel();
    assert!(slot.send(Request::Read {
        purpose: Purpose::Read(1),
        reply,
        wake: Arc::new(|| {}),
    }));
    match rx.recv_timeout(Duration::from_secs(2)).expect("read reply") {
        Reply::Content { content, .. } => {
            let text = content.text().to_owned();
            (!text.is_empty()).then_some(text)
        }
        _ => panic!("unexpected reply"),
    }
}

fn read_slot_primary_text(slot: &WorkerSlot) -> Option<String> {
    let (reply, rx) = mpsc::channel();
    assert!(slot.send(Request::ReadPrimaryDirect { reply }));
    rx.recv_timeout(Duration::from_secs(2)).expect("primary text reply")
}

fn read_slot_primary_format(slot: &WorkerSlot, mime: &str) -> Option<Vec<u8>> {
    let (reply, rx) = mpsc::channel();
    assert!(slot.send(Request::ReadPrimaryFormatDirect { mime: mime.to_owned(), reply }));
    rx.recv_timeout(Duration::from_secs(2)).expect("primary format reply")
}

fn tracked_offer(text: &str) -> (ClipboardOffer, Arc<AtomicBool>) {
    let lost = Arc::new(AtomicBool::new(false));
    let cb = Arc::clone(&lost);
    let offer = ClipboardOffer::new().text(text).on_lost(move || {
        cb.store(true, Ordering::Release);
    });
    (offer, lost)
}

fn write_slot_direct(slot: &WorkerSlot, offer: ClipboardOffer) -> Result<(), CopyError> {
    let (reply, rx) = mpsc::channel();
    assert!(slot.send_write_direct(offer, crate::clipboard::ClipboardOfferToken::next(), reply));
    rx.recv_timeout(Duration::from_secs(2)).expect("write reply")
}

#[test]
fn worker_upgrades_from_x11_fallback_to_wayland_window_device_and_recovers_on_release() {
    let mut env = MockEnv::new(true);
    Arc::get_mut(&mut env).unwrap().x11_primary_text = Some("xwayland-primary");
    let slot = env.slot();

    assert_eq!(read_slot_text(&slot).as_deref(), Some("x11-fallback"));
    assert_eq!(env.opens.load(Ordering::SeqCst), 1);

    env.window_device_ready.store(true, Ordering::Release);
    assert_eq!(read_slot_text(&slot).as_deref(), Some("wayland-window-device"));
    assert_eq!(env.opens.load(Ordering::SeqCst), 2);
    assert!(env.fallback_dropped.load(Ordering::Acquire));

    assert_eq!(read_slot_text(&slot).as_deref(), Some("wayland-window-device"));
    assert_eq!(read_slot_primary_text(&slot).as_deref(), Some("xwayland-primary"));
    assert_eq!(
        read_slot_primary_format(&slot, "text/html").as_deref(),
        Some(&b"text/html:xwayland-primary"[..]),
    );
    assert_eq!(env.opens.load(Ordering::SeqCst), 2);

    env.window_device_ready.store(false, Ordering::Release);
    assert_eq!(read_slot_text(&slot).as_deref(), Some("x11-fallback"));
    assert_eq!(env.opens.load(Ordering::SeqCst), 3);

    slot.shutdown();
}

#[test]
fn worker_keeps_active_x11_selection_owner_until_released_before_upgrade() {
    let env = MockEnv::new(true);
    env.x11_holds_selection.store(true, Ordering::Release);
    let slot = env.slot();

    assert_eq!(read_slot_text(&slot).as_deref(), Some("x11-fallback"));
    assert_eq!(env.opens.load(Ordering::SeqCst), 1);

    env.window_device_ready.store(true, Ordering::Release);
    assert_eq!(read_slot_text(&slot).as_deref(), Some("x11-fallback"));
    assert_eq!(env.opens.load(Ordering::SeqCst), 1);
    assert!(!env.fallback_dropped.load(Ordering::Acquire));

    env.x11_holds_selection.store(false, Ordering::Release);
    assert_eq!(read_slot_text(&slot).as_deref(), Some("wayland-window-device"));
    assert_eq!(env.opens.load(Ordering::SeqCst), 2);
    assert!(env.fallback_dropped.load(Ordering::Acquire));

    slot.shutdown();
}

#[test]
fn worker_failed_wayland_handoff_preserves_x11_selection_and_upgrades_on_success() {
    let env = MockEnv::new(true);
    let slot = env.slot();

    let (prior, prior_lost) = tracked_offer("prior-x11");
    write_slot_direct(&slot, prior).expect("prior ok");
    assert!(env.x11_holds_selection.load(Ordering::Acquire));

    env.window_device_ready.store(true, Ordering::Release);
    env.window_device_write_fails.store(true, Ordering::Release);

    let (replacement, failed_lost) = tracked_offer("replacement-offer");
    assert!(write_slot_direct(&slot, replacement).is_err());

    assert!(failed_lost.load(Ordering::Acquire));
    assert!(!prior_lost.load(Ordering::Acquire));
    assert!(!env.fallback_dropped.load(Ordering::Acquire));
    assert_eq!(read_slot_text(&slot).as_deref(), Some("x11-fallback"));

    slot.send_write(ClipboardWrite::new(ClipboardContent::from("failed-write")), None, None);
    assert_eq!(read_slot_text(&slot).as_deref(), Some("x11-fallback"));
    assert!(!env.fallback_dropped.load(Ordering::Acquire));

    env.window_device_write_fails.store(false, Ordering::Release);
    let (good, good_lost) = tracked_offer("good-replacement");
    write_slot_direct(&slot, good).expect("good ok");
    assert!(good_lost.load(Ordering::Acquire));
    assert!(env.fallback_dropped.load(Ordering::Acquire));
    assert_eq!(read_slot_text(&slot).as_deref(), Some("wayland-window-device"));

    slot.shutdown();
}

#[test]
fn worker_reports_no_clipboard_gracefully_when_wayland_and_x11_unavailable() {
    let env = MockEnv::new(false);
    let slot = env.slot();

    let (offer, lost) = tracked_offer("orphan");
    let err = write_slot_direct(&slot, offer).expect_err("unavailable clipboard must return Err");
    assert!(matches!(err, CopyError::Failed(ref msg) if msg.contains("no clipboard")));
    assert!(lost.load(Ordering::Acquire));
    assert_eq!(read_slot_text(&slot), None);
    assert_eq!(read_slot_primary_text(&slot), None);
    assert_eq!(read_slot_primary_format(&slot, "text/plain"), None);

    slot.shutdown();
}

#[test]
fn wayland_window_device_write_cancels_queued_cmd_on_timeout() {
    let (tx, rx) = mpsc::channel();
    let (offer, lost) = tracked_offer("timed-out");

    let res = DataControlBoard::write_window_device(
        &offer,
        false,
        |cmd| tx.send(cmd).is_ok(),
        Duration::from_millis(5),
    );
    assert!(res.is_err());
    assert!(lost.load(Ordering::Acquire));

    // Late dequeue sees `cancelled` set and skips applying the selection.
    let WaylandClipboardCmd::Write { cancelled, reply, .. } = rx.try_recv().expect("queued write")
    else {
        panic!("expected WaylandClipboardCmd::Write");
    };
    assert!(cancelled.load(Ordering::Acquire));
    assert!(cancelled.swap(true, Ordering::AcqRel));
    drop(reply);

    // A write dequeued before timeout is claimed by the consumer and returns its reply.
    let (tx2, rx2) = mpsc::channel();
    let consumer = std::thread::spawn(move || {
        let WaylandClipboardCmd::Write { cancelled, reply, .. } = rx2.recv().unwrap() else {
            panic!("expected WaylandClipboardCmd::Write");
        };
        assert!(!cancelled.swap(true, Ordering::AcqRel));
        reply.send(Ok(())).ok();
    });
    let ok = DataControlBoard::write_window_device(
        &ClipboardOffer::new().text("fresh"),
        false,
        |cmd| tx2.send(cmd).is_ok(),
        Duration::from_secs(2),
    );
    assert!(ok.is_ok());
    consumer.join().unwrap();
}

#[test]
fn wayland_window_device_write_awaits_claimed_reply_after_timeout() {
    let run_claimed = |label: &str, finish: fn(mpsc::Sender<Result<(), String>>)| {
        let (offer, lost) = tracked_offer(label);
        let mut handle = None;
        let res = DataControlBoard::write_window_device(
            &offer,
            false,
            |cmd| {
                let WaylandClipboardCmd::Write { cancelled, reply, .. } = cmd else {
                    panic!("expected WaylandClipboardCmd::Write");
                };
                assert!(!cancelled.swap(true, Ordering::AcqRel));
                handle = Some(std::thread::spawn(move || {
                    std::thread::sleep(Duration::from_millis(25));
                    finish(reply);
                }));
                true
            },
            Duration::ZERO,
        );
        handle.unwrap().join().unwrap();
        (res, lost.load(Ordering::Acquire))
    };

    // Consumer claims the write before the initial wait times out, then finishes applying the
    // selection later: write must wait for and return the consumer's definitive Ok(()).
    let (res, lost) = run_claimed("claimed", |reply| reply.send(Ok(())).unwrap());
    assert_eq!(res, Ok(()));
    assert!(!lost);

    // If a claimed consumer drops `reply` without answering, report an error and fire `on_lost`.
    let (err, closed_lost) = run_claimed("closed", drop);
    assert!(err.is_err());
    assert!(closed_lost);
}
