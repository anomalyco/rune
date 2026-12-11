use std::cell::RefCell;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::time::Duration;

use zeroize::Zeroizing;

use super::{
    ArboardOwnership, SelectedBackend, clear_arboard_ownership, fallback_is_alive,
    read_wayland_primary, select_backend, try_handoff_write,
};
use crate::clipboard::native::WorkerSlot;
use crate::clipboard::wayland::{
    DataControlBoard, ExternalSelection, WaylandClipboardCmd, external_selection,
    notify_external_selection,
};
use crate::clipboard::{
    Backend, ClipboardContent, ClipboardImage, ClipboardOffer, ClipboardWrite, CopyError, Purpose,
    Reply, Request, SecretState,
};

#[test]
fn select_backend_prefers_data_control_then_window_device_then_x11_then_arboard() {
    let run = |dc: Option<&'static str>,
               wd: Option<&'static str>,
               x11: Option<&'static str>,
               ab: Option<&'static str>| {
        let probed = RefCell::new(Vec::new());
        let picked = select_backend(
            || { probed.borrow_mut().push("data_control"); dc },
            || { probed.borrow_mut().push("window_device"); wd },
            || { probed.borrow_mut().push("x11"); x11 },
            || { probed.borrow_mut().push("arboard"); ab },
        );
        (picked, probed.into_inner())
    };
    assert_eq!(run(Some("dc"), Some("wd"), Some("x11"), Some("ab")), (Some(SelectedBackend::DataControl("dc")), vec!["data_control"]));
    assert_eq!(run(None, Some("wd"), Some("x11"), Some("ab")), (Some(SelectedBackend::WindowDevice("wd")), vec!["data_control", "window_device"]));
    assert_eq!(run(None, None, Some("x11"), Some("ab")), (Some(SelectedBackend::X11("x11")), vec!["data_control", "window_device", "x11"]));
    assert_eq!(run(None, None, None, Some("ab")), (Some(SelectedBackend::Arboard("ab")), vec!["data_control", "window_device", "x11", "arboard"]));
    assert_eq!(run(None, None, None, None), (None, vec!["data_control", "window_device", "x11", "arboard"]));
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

    assert_eq!(read_wayland_primary(false, || Some("from-data-control".to_owned()), || { bump(); Some("from-x11".to_owned()) }).as_deref(), Some("from-data-control"));
    assert_eq!(*x11_calls.borrow(), 0);
    assert_eq!(read_wayland_primary(false, || None::<String>, || { bump(); Some("from-x11".to_owned()) }), None);
    assert_eq!(*x11_calls.borrow(), 0);
    assert_eq!(read_wayland_primary(true, || None::<String>, || { bump(); Some("from-xwayland".to_owned()) }).as_deref(), Some("from-xwayland"));
    assert_eq!(*x11_calls.borrow(), 1);
    assert_eq!(read_wayland_primary(true, || None::<Vec<u8>>, || { bump(); Some(b"<b>hi</b>".to_vec()) }).as_deref(), Some(&b"<b>hi</b>"[..]));
    assert_eq!(*x11_calls.borrow(), 2);
    assert_eq!(read_wayland_primary(true, || None::<Vec<u8>>, || { bump(); None }), None);
    assert_eq!(*x11_calls.borrow(), 3);
}

#[test]
fn clear_arboard_ownership_resets_only_after_clear_succeeds() {
    let mut owns_selection = true;
    clear_arboard_ownership(&mut owns_selection, &Err("clear failed".to_owned()));
    assert!(owns_selection);

    clear_arboard_ownership(&mut owns_selection, &Ok(()));
    assert!(!owns_selection);
}

#[test]
fn try_handoff_write_returns_replacement_only_after_write_succeeds() {
    assert_eq!(try_handoff_write(|| None::<&str>, |_| Ok(())), None);

    let failed = try_handoff_write(|| Some("wl-window"), |_| Err("no input serial".to_owned()));
    assert_eq!(failed, Some(Err("no input serial".to_owned())));

    let succeeded = try_handoff_write(|| Some("wl-window"), |_| Ok(()));
    assert_eq!(succeeded, Some(Ok("wl-window")));
}

#[test]
fn arboard_ownership_clears_on_external_selection_and_foreign_reads() {
    let mut own = ArboardOwnership::new(0);
    assert!(!own.owns_selection());

    // Text write sets ownership; matching reads preserve it; foreign reads clear it.
    own.record_write(&ClipboardWrite::new(ClipboardContent::from("ours")), 0);
    assert!(own.owns_selection());
    own.observe_text(Some("ours"));
    assert!(own.owns_selection());
    own.observe_content(false, Some(&ClipboardContent::from("ours")));
    assert!(own.owns_selection());
    own.observe_text(Some("from-other-app"));
    assert!(!own.owns_selection());

    // Wayland external selection reconciliation: same generation is a no-op; matching echo on
    // focus enter preserves ownership; foreign content or external clear drops ownership.
    own.record_write_offer(&ClipboardOffer::new().text("echoed"), 1);
    let mut probes = 0usize;
    let probe = |own: &mut ArboardOwnership, generation, has_offer, reply: &str, probes: &mut usize| {
        own.reconcile_external(
            ExternalSelection { generation, has_offer },
            probes,
            |p| { *p += 1; Some(Zeroizing::new(reply.to_owned())) },
            |_| None,
        );
    };
    probe(&mut own, 1, true, "other", &mut probes);
    assert_eq!(probes, 0);
    assert!(own.owns_selection());

    probe(&mut own, 2, true, "echoed", &mut probes);
    assert_eq!(probes, 1);
    assert!(own.owns_selection(), "initial focus echo of Arboard's own XWayland selection keeps ownership");

    probe(&mut own, 3, true, "external-take", &mut probes);
    assert_eq!(probes, 2);
    assert!(!own.owns_selection());

    // External selection cleared (`has_offer == false`) clears ownership without probing arboard.
    own.record_write(&ClipboardWrite::new(ClipboardContent::from("to-clear")), 3);
    probe(&mut own, 4, false, "to-clear", &mut probes);
    assert_eq!(probes, 2);
    assert!(!own.owns_selection());

    // Rich content (HTML / files): matching reads keep ownership; external replacement clears it.
    let html = ClipboardContent::new("hi").with_html("<b>hi</b>");
    own.record_write(&ClipboardWrite::new(html.clone()), 4);
    own.observe_content(false, Some(&html));
    assert!(own.owns_selection());
    own.observe_content(false, Some(&ClipboardContent::from("hi")));
    assert!(!own.owns_selection());

    let files = ClipboardContent::default().with_files([PathBuf::from("/tmp/a.txt")]);
    own.record_write(&ClipboardWrite::new(files), 4);
    own.observe_content(false, None);
    assert!(own.owns_selection(), "all=false skips file reads so None must not clear file ownership");
    own.reconcile_external(
        ExternalSelection { generation: 5, has_offer: true },
        &mut probes,
        |_| None,
        |_| Some(ClipboardContent::from("foreign-text")),
    );
    assert!(!own.owns_selection());

    // Failed clear preserves ownership; successful clear and external write release it.
    own.record_write(&ClipboardWrite::new(ClipboardContent::from("secret")), 5);
    own.record_clear(&Err("boom".to_owned()));
    assert!(own.owns_selection());
    own.record_clear(&Ok(()));
    assert!(!own.owns_selection());

    own.record_write(&ClipboardWrite::new(ClipboardContent::from("superseded")), 5);
    own.note_external_write();
    assert!(!own.owns_selection());

    // Wayland external-selection notification bumps monotonic generation without spawning worker.
    let before = external_selection();
    notify_external_selection(true);
    let after = external_selection();
    assert!(after.generation > before.generation);
}

#[derive(Default)]
struct MockEnv {
    window_device_ready: Arc<AtomicBool>,
    window_device_write_fails: Arc<AtomicBool>,
    x11_available: bool,
    x11_holds_selection: Arc<AtomicBool>,
    arboard_clear_fails: Arc<AtomicBool>,
    arboard_text: Arc<Mutex<Option<String>>>,
    external_selection: Arc<AtomicU64>,
    fallback_dropped: Arc<AtomicBool>,
    opens: Arc<AtomicUsize>,
    x11_primary_text: Option<&'static str>,
}

impl MockEnv {
    fn new(x11_available: bool) -> Arc<Self> {
        Arc::new(Self { x11_available, ..Self::default() })
    }

    fn load_external(&self) -> ExternalSelection {
        let packed = self.external_selection.load(Ordering::Acquire);
        ExternalSelection { generation: packed >> 1, has_offer: (packed & 1) != 0 }
    }

    fn bump_external(&self, has_offer: bool) {
        let updated = self.external_selection.try_update(Ordering::AcqRel, Ordering::Acquire, |cur| {
            let next_gen = (cur >> 1).wrapping_add(1);
            Some((next_gen << 1) | u64::from(has_offer))
        });
        assert!(updated.is_ok());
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
                || Some("arboard-fallback"),
            )?;
            Some(MockLinuxBoard {
                kind,
                arboard_ownership: ArboardOwnership::new(env.load_external().generation),
                env: Arc::clone(&env),
            })
        })
    }
}

struct MockLinuxBoard {
    kind: SelectedBackend<&'static str, &'static str, &'static str>,
    arboard_ownership: ArboardOwnership,
    env: Arc<MockEnv>,
}

impl Drop for MockLinuxBoard {
    fn drop(&mut self) {
        if matches!(self.kind, SelectedBackend::X11(_) | SelectedBackend::Arboard(_)) {
            self.env.fallback_dropped.store(true, Ordering::Release);
        }
    }
}

impl MockLinuxBoard {
    fn read_arboard_text(&self) -> Option<Zeroizing<String>> {
        self.env.arboard_text.lock().unwrap().clone().map(Zeroizing::new)
    }

    fn try_handoff(
        &mut self,
        offer: Option<&ClipboardOffer>,
    ) -> Option<Result<(), String>> {
        if !matches!(self.kind, SelectedBackend::X11(_) | SelectedBackend::Arboard(_)) {
            return None;
        }
        let res = try_handoff_write(
            || self.env.window_device_ready.load(Ordering::Acquire).then_some("wayland-window-device"),
            |_| {
                if self.env.window_device_write_fails.load(Ordering::Acquire) {
                    if let Some(offer) = offer {
                        offer.fire_lost();
                    }
                    Err("no Wayland input to own the clipboard with yet".to_owned())
                } else {
                    if let Some(offer) = offer {
                        // Firing the offer's lost notice proves Core kept it attached after handoff.
                        offer.fire_lost();
                    }
                    Ok(())
                }
            },
        )?;
        match res {
            Ok(label) => {
                // Old fallback owner is dropped strictly after the replacement write succeeds.
                self.env.fallback_dropped.store(true, Ordering::Release);
                self.arboard_ownership.note_external_write();
                self.kind = SelectedBackend::WindowDevice(label);
                Some(Ok(()))
            }
            Err(err) => Some(Err(err)),
        }
    }
}

impl Backend for MockLinuxBoard {
    fn write(&mut self, copy: &ClipboardWrite) -> Result<(), String> {
        if let Some(res) = self.try_handoff(None) {
            return res;
        }
        if matches!(self.kind, SelectedBackend::Arboard(_)) {
            let gen_before = self.env.load_external().generation;
            *self.env.arboard_text.lock().unwrap() = Some(copy.content().text().to_owned());
            self.arboard_ownership.record_write(copy, gen_before);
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
        if matches!(self.kind, SelectedBackend::Arboard(_)) {
            let gen_before = self.env.load_external().generation;
            *self.env.arboard_text.lock().unwrap() = Some(offer.to_content().text().to_owned());
            self.arboard_ownership.record_write_offer(offer, gen_before);
        }
        Ok(())
    }
    fn text(&mut self) -> Option<Zeroizing<String>> {
        match self.kind {
            SelectedBackend::DataControl(s)
            | SelectedBackend::WindowDevice(s)
            | SelectedBackend::X11(s) => Some(Zeroizing::new(s.to_owned())),
            SelectedBackend::Arboard(s) => {
                let text = self.read_arboard_text();
                self.arboard_ownership
                    .observe_text(text.as_deref().map(String::as_str));
                text.or_else(|| Some(Zeroizing::new(s.to_owned())))
            }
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
            SelectedBackend::X11(_) | SelectedBackend::Arboard(_) => {
                self.env.x11_primary_text.map(str::to_owned)
            }
        }
    }
    fn read_primary_format(&mut self, mime: &str) -> Option<Vec<u8>> {
        match self.kind {
            SelectedBackend::DataControl(_) => Some(format!("dc:{mime}").into_bytes()),
            SelectedBackend::WindowDevice(_) => read_wayland_primary(
                true,
                || None,
                || self.env.x11_primary_text.map(|t| format!("{mime}:{t}").into_bytes()),
            ),
            SelectedBackend::X11(_) | SelectedBackend::Arboard(_) => {
                self.env.x11_primary_text.map(|t| format!("{mime}:{t}").into_bytes())
            }
        }
    }
    fn revision(&self) -> Option<u64> { None }
    fn clear(&mut self) -> Result<(), String> {
        match self.kind {
            SelectedBackend::Arboard(_) => {
                let res = if self.env.arboard_clear_fails.load(Ordering::Acquire) {
                    Err("arboard clear failed".to_owned())
                } else {
                    *self.env.arboard_text.lock().unwrap() = None;
                    Ok(())
                };
                self.arboard_ownership.record_clear(&res);
                res
            }
            _ => Ok(()),
        }
    }
    fn handles_own_lost_notice(&self) -> bool {
        matches!(
            self.kind,
            SelectedBackend::DataControl(_)
                | SelectedBackend::WindowDevice(_)
                | SelectedBackend::X11(_)
        )
    }
    fn note_external_write(&mut self) {
        if matches!(self.kind, SelectedBackend::Arboard(_)) {
            self.arboard_ownership.note_external_write();
        }
    }
    fn refresh_ownership(&mut self) {
        if matches!(self.kind, SelectedBackend::Arboard(_)) {
            let ext = self.env.load_external();
            let mut arboard_text = &*self.env.arboard_text;
            self.arboard_ownership.reconcile_external(
                ext,
                &mut arboard_text,
                |t| t.lock().unwrap().clone().map(Zeroizing::new),
                |t| t.lock().unwrap().clone().map(ClipboardContent::from),
            );
        }
    }
    fn holds_selection(&self) -> bool {
        match self.kind {
            SelectedBackend::X11(_) => self.env.x11_holds_selection.load(Ordering::Acquire),
            SelectedBackend::Arboard(_) => self.arboard_ownership.owns_selection(),
            _ => false,
        }
    }
    fn is_alive(&self) -> bool {
        let ready = self.env.window_device_ready.load(Ordering::Acquire);
        match self.kind {
            SelectedBackend::DataControl(_) => true,
            SelectedBackend::WindowDevice(_) => ready,
            SelectedBackend::X11(_) | SelectedBackend::Arboard(_) => {
                fallback_is_alive(true, self.holds_selection(), ready)
            }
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
    assert!(slot.send_write_direct(offer, reply));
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
fn worker_keeps_active_arboard_selection_owner_until_cleared_before_upgrade() {
    let env = MockEnv::new(false);
    let slot = env.slot();

    let (write, secret) =
        ClipboardWrite::secret("arboard-fallback".to_owned(), Duration::from_secs(60));
    slot.send_write(write, None, None);
    assert_eq!(read_slot_text(&slot).as_deref(), Some("arboard-fallback"));
    assert_eq!(env.opens.load(Ordering::SeqCst), 1);

    env.window_device_ready.store(true, Ordering::Release);
    assert_eq!(read_slot_text(&slot).as_deref(), Some("arboard-fallback"));
    assert_eq!(env.opens.load(Ordering::SeqCst), 1);
    assert!(!env.fallback_dropped.load(Ordering::Acquire));

    secret.clear_now();
    assert_eq!(read_slot_text(&slot).as_deref(), Some("wayland-window-device"));
    assert_eq!(env.opens.load(Ordering::SeqCst), 2);
    assert!(env.fallback_dropped.load(Ordering::Acquire));

    slot.shutdown();
}

#[test]
fn worker_keeps_arboard_when_clear_fails_and_upgrades_on_overwrite() {
    let env = MockEnv::new(false);
    env.arboard_clear_fails.store(true, Ordering::Release);
    let slot = env.slot();

    let (write, secret) =
        ClipboardWrite::secret("arboard-fallback".to_owned(), Duration::from_secs(60));
    slot.send_write(write, None, None);
    assert_eq!(read_slot_text(&slot).as_deref(), Some("arboard-fallback"));
    assert_eq!(env.opens.load(Ordering::SeqCst), 1);

    env.window_device_ready.store(true, Ordering::Release);
    secret.clear_now();
    assert_eq!(read_slot_text(&slot).as_deref(), Some("arboard-fallback"));
    assert!(matches!(secret.state(), SecretState::Failed(_)));
    assert_eq!(env.opens.load(Ordering::SeqCst), 1);
    assert!(!env.fallback_dropped.load(Ordering::Acquire));

    let (offer, lost_fired) = tracked_offer("replacement");
    write_slot_direct(&slot, offer).expect("write ok");
    assert!(env.fallback_dropped.load(Ordering::Acquire));
    assert!(lost_fired.load(Ordering::Acquire));
    assert_eq!(read_slot_text(&slot).as_deref(), Some("wayland-window-device"));

    slot.shutdown();
}

#[test]
fn worker_upgrades_active_arboard_on_regular_write_and_supersede() {
    let env = MockEnv::new(false);
    let slot = env.slot();

    slot.send_write(ClipboardWrite::new(ClipboardContent::from("first")), None, None);
    assert_eq!(read_slot_text(&slot).as_deref(), Some("first"));

    env.window_device_ready.store(true, Ordering::Release);
    assert_eq!(read_slot_text(&slot).as_deref(), Some("first"));
    assert!(!env.fallback_dropped.load(Ordering::Acquire));

    slot.send_write(ClipboardWrite::new(ClipboardContent::from("second")), None, None);
    assert_eq!(read_slot_text(&slot).as_deref(), Some("wayland-window-device"));
    assert!(env.fallback_dropped.load(Ordering::Acquire));
    slot.shutdown();

    let env = MockEnv::new(false);
    let slot = env.slot();

    slot.send_write(ClipboardWrite::new(ClipboardContent::from("early")), None, None);
    assert_eq!(read_slot_text(&slot).as_deref(), Some("early"));
    assert_eq!(env.opens.load(Ordering::SeqCst), 1);

    env.window_device_ready.store(true, Ordering::Release);
    assert_eq!(read_slot_text(&slot).as_deref(), Some("early"));
    assert!(!env.fallback_dropped.load(Ordering::Acquire));

    slot.note_external_write();
    assert_eq!(read_slot_text(&slot).as_deref(), Some("wayland-window-device"));
    assert_eq!(env.opens.load(Ordering::SeqCst), 2);
    assert!(env.fallback_dropped.load(Ordering::Acquire));

    slot.shutdown();
}

#[test]
fn worker_failed_wayland_handoff_preserves_arboard_selection_and_ownership() {
    let env = MockEnv::new(false);
    let slot = env.slot();

    // 1. Early offer write opens Arboard and tracks prior selection + on_lost notice.
    let (prior, prior_lost) = tracked_offer("prior-arboard");
    write_slot_direct(&slot, prior).expect("prior ok");
    assert_eq!(read_slot_text(&slot).as_deref(), Some("prior-arboard"));

    // 2. Window device is ready, but its write fails (e.g. no Wayland input serial yet).
    env.window_device_ready.store(true, Ordering::Release);
    env.window_device_write_fails.store(true, Ordering::Release);

    let (replacement, failed_lost) = tracked_offer("replacement-offer");
    assert!(write_slot_direct(&slot, replacement).is_err());

    // Failed handoff fires only the replacement offer's on_lost and preserves Arboard ownership.
    assert!(failed_lost.load(Ordering::Acquire));
    assert!(!prior_lost.load(Ordering::Acquire));
    assert!(!env.fallback_dropped.load(Ordering::Acquire));
    assert_eq!(read_slot_text(&slot).as_deref(), Some("prior-arboard"));

    // Regular write handoff failure also keeps the prior Arboard owner and selection intact.
    slot.send_write(ClipboardWrite::new(ClipboardContent::from("failed-write")), None, None);
    assert_eq!(read_slot_text(&slot).as_deref(), Some("prior-arboard"));
    assert!(!prior_lost.load(Ordering::Acquire));
    assert!(!env.fallback_dropped.load(Ordering::Acquire));

    // 3. Once wl_data_device write succeeds, Arboard drops strictly after replacement succeeds.
    env.window_device_write_fails.store(false, Ordering::Release);
    let (good, good_lost) = tracked_offer("good-replacement");
    write_slot_direct(&slot, good).expect("good ok");
    assert!(prior_lost.load(Ordering::Acquire));
    assert!(good_lost.load(Ordering::Acquire));
    assert!(env.fallback_dropped.load(Ordering::Acquire));
    assert_eq!(read_slot_text(&slot).as_deref(), Some("wayland-window-device"));

    slot.shutdown();
}

#[test]
fn worker_clears_arboard_ownership_when_external_app_takes_clipboard() {
    // 1. Wayland wl_data_device.selection event: focus echo preserves Arboard; external takeover
    //    clears owns_selection so the worker drops Arboard and upgrades immediately.
    let env = MockEnv::new(false);
    let slot = env.slot();
    slot.send_write(ClipboardWrite::new(ClipboardContent::from("rune-copy")), None, None);
    assert_eq!(read_slot_text(&slot).as_deref(), Some("rune-copy"));

    env.window_device_ready.store(true, Ordering::Release);
    env.bump_external(true);
    assert!(slot.send(Request::Wake));
    assert_eq!(read_slot_text(&slot).as_deref(), Some("rune-copy"));
    assert!(!env.fallback_dropped.load(Ordering::Acquire));

    // Another app takes the clipboard and compositor emits a fresh selection offer.
    *env.arboard_text.lock().unwrap() = Some("external-copy".to_owned());
    env.bump_external(true);
    assert!(slot.send(Request::Wake));
    assert_eq!(read_slot_text(&slot).as_deref(), Some("wayland-window-device"));
    assert!(env.fallback_dropped.load(Ordering::Acquire));
    assert_eq!(env.opens.load(Ordering::SeqCst), 2);
    slot.shutdown();

    // 2. External selection clear (`has_offer == false`) clears Arboard ownership and lets
    //    keep-alive retire the worker once idle.
    let env = MockEnv::new(false);
    let slot = env.slot();
    slot.set_keep_alive(Some(Duration::from_millis(25)));
    slot.send_write(ClipboardWrite::new(ClipboardContent::from("rune-copy")), None, None);
    assert_eq!(read_slot_text(&slot).as_deref(), Some("rune-copy"));

    env.window_device_ready.store(true, Ordering::Release);
    env.bump_external(false);
    assert!(slot.send(Request::Wake));
    assert!(slot.wait_idle(Duration::from_secs(2)), "worker should retire after external clear");
    assert!(env.fallback_dropped.load(Ordering::Acquire));
    slot.shutdown();

    // 3. External take detected purely via read path (no Wayland selection event yet).
    let env = MockEnv::new(false);
    let slot = env.slot();
    slot.send_write(ClipboardWrite::new(ClipboardContent::from("rune-copy")), None, None);
    assert_eq!(read_slot_text(&slot).as_deref(), Some("rune-copy"));
    env.window_device_ready.store(true, Ordering::Release);

    *env.arboard_text.lock().unwrap() = Some("foreign-text".to_owned());
    assert_eq!(read_slot_text(&slot).as_deref(), Some("foreign-text"));
    // First read cleared owns_selection; next request drops Arboard and upgrades to window_device.
    assert_eq!(read_slot_text(&slot).as_deref(), Some("wayland-window-device"));
    assert!(env.fallback_dropped.load(Ordering::Acquire));
    assert_eq!(env.opens.load(Ordering::SeqCst), 2);
    slot.shutdown();
}

#[test]
fn arboard_ownership_hashes_image_pixels_to_detect_same_size_takeover() {
    let mut own = ArboardOwnership::new(0);
    let red = ClipboardImage::from_rgba(2, 1, &[255, 0, 0, 255, 255, 0, 0, 255]).unwrap();
    let same = ClipboardImage::from_rgba(2, 1, &[255, 0, 0, 255, 255, 0, 0, 255]).unwrap();
    let blue = ClipboardImage::from_rgba(2, 1, &[0, 0, 255, 255, 0, 0, 255, 255]).unwrap();
    let red_content = ClipboardContent::default().with_image(red);
    let same_content = ClipboardContent::default().with_image(same);
    let blue_content = ClipboardContent::default().with_image(blue);

    own.record_write(&ClipboardWrite::new(red_content), 1);
    own.observe_content(false, None);
    assert!(own.owns_selection());
    own.observe_content(true, Some(&same_content));
    assert!(own.owns_selection(), "matching 2x1 pixels keep ownership");

    // Same dimensions (2x1) with different pixels clears ownership on external selection.
    own.reconcile_external(
        ExternalSelection { generation: 2, has_offer: true },
        &mut (),
        |_| None,
        |_| Some(blue_content.clone()),
    );
    assert!(!own.owns_selection(), "same-size different-pixel external image must clear ownership");

    // Also clears directly via observe_content(true, ...) without a Wayland selection event.
    own.record_write(&ClipboardWrite::new(same_content), 2);
    own.observe_content(true, Some(&blue_content));
    assert!(!own.owns_selection());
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
