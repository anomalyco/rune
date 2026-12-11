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
use crate::clipboard::wayland::{ExternalSelection, external_selection, notify_external_selection};
use crate::clipboard::{
    Backend, ClipboardContent, ClipboardOffer, ClipboardWrite, Purpose, Reply, Request,
    SecretState,
};

#[test]
fn select_backend_prefers_data_control_then_window_device_then_x11_then_arboard() {
    let probed = RefCell::new(Vec::new());
    let picked = select_backend(
        || { probed.borrow_mut().push("data_control"); Some("dc") },
        || { probed.borrow_mut().push("window_device"); Some("wd") },
        || { probed.borrow_mut().push("x11"); Some("x11") },
        || { probed.borrow_mut().push("arboard"); Some("ab") },
    );
    assert_eq!(picked, Some(SelectedBackend::DataControl("dc")));
    assert_eq!(*probed.borrow(), vec!["data_control"]);

    let probed = RefCell::new(Vec::new());
    let picked = select_backend(
        || { probed.borrow_mut().push("data_control"); None::<&str> },
        || { probed.borrow_mut().push("window_device"); Some("wd") },
        || { probed.borrow_mut().push("x11"); Some("x11") },
        || { probed.borrow_mut().push("arboard"); Some("ab") },
    );
    assert_eq!(picked, Some(SelectedBackend::WindowDevice("wd")));
    assert_eq!(*probed.borrow(), vec!["data_control", "window_device"]);

    let probed = RefCell::new(Vec::new());
    let picked = select_backend(
        || { probed.borrow_mut().push("data_control"); None::<&str> },
        || { probed.borrow_mut().push("window_device"); None::<&str> },
        || { probed.borrow_mut().push("x11"); Some("x11") },
        || { probed.borrow_mut().push("arboard"); Some("ab") },
    );
    assert_eq!(picked, Some(SelectedBackend::X11("x11")));
    assert_eq!(*probed.borrow(), vec!["data_control", "window_device", "x11"]);

    let probed = RefCell::new(Vec::new());
    let picked = select_backend(
        || { probed.borrow_mut().push("data_control"); None::<&str> },
        || { probed.borrow_mut().push("window_device"); None::<&str> },
        || { probed.borrow_mut().push("x11"); None::<&str> },
        || { probed.borrow_mut().push("arboard"); Some("ab") },
    );
    assert_eq!(picked, Some(SelectedBackend::Arboard("ab")));
    assert_eq!(*probed.borrow(), vec!["data_control", "window_device", "x11", "arboard"]);

    let probed = RefCell::new(Vec::new());
    let picked = select_backend(
        || { probed.borrow_mut().push("data_control"); None::<&str> },
        || { probed.borrow_mut().push("window_device"); None::<&str> },
        || { probed.borrow_mut().push("x11"); None::<&str> },
        || { probed.borrow_mut().push("arboard"); None::<&str> },
    );
    assert_eq!(picked, None);
    assert_eq!(*probed.borrow(), vec!["data_control", "window_device", "x11", "arboard"]);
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

    let text = read_wayland_primary(
        false,
        || Some("from-data-control".to_owned()),
        || { *x11_calls.borrow_mut() += 1; Some("from-x11".to_owned()) },
    );
    assert_eq!(text.as_deref(), Some("from-data-control"));
    assert_eq!(*x11_calls.borrow(), 0);

    let text = read_wayland_primary(
        false,
        || None::<String>,
        || { *x11_calls.borrow_mut() += 1; Some("from-x11".to_owned()) },
    );
    assert_eq!(text, None);
    assert_eq!(*x11_calls.borrow(), 0);

    let text = read_wayland_primary(
        true,
        || None::<String>,
        || { *x11_calls.borrow_mut() += 1; Some("from-xwayland".to_owned()) },
    );
    assert_eq!(text.as_deref(), Some("from-xwayland"));
    assert_eq!(*x11_calls.borrow(), 1);

    let raw = read_wayland_primary(
        true,
        || None::<Vec<u8>>,
        || { *x11_calls.borrow_mut() += 1; Some(b"<b>hi</b>".to_vec()) },
    );
    assert_eq!(raw.as_deref(), Some(&b"<b>hi</b>"[..]));
    assert_eq!(*x11_calls.borrow(), 2);

    let raw = read_wayland_primary(
        true,
        || None::<Vec<u8>>,
        || { *x11_calls.borrow_mut() += 1; None },
    );
    assert_eq!(raw, None);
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
    own.reconcile_external(
        ExternalSelection { generation: 1, has_offer: true },
        &mut probes,
        |p| { *p += 1; Some(Zeroizing::new("other".to_owned())) },
        |_| None,
    );
    assert_eq!(probes, 0);
    assert!(own.owns_selection());

    own.reconcile_external(
        ExternalSelection { generation: 2, has_offer: true },
        &mut probes,
        |p| { *p += 1; Some(Zeroizing::new("echoed".to_owned())) },
        |_| None,
    );
    assert_eq!(probes, 1);
    assert!(own.owns_selection(), "initial focus echo of Arboard's own XWayland selection keeps ownership");

    own.reconcile_external(
        ExternalSelection { generation: 3, has_offer: true },
        &mut probes,
        |p| { *p += 1; Some(Zeroizing::new("external-take".to_owned())) },
        |_| None,
    );
    assert_eq!(probes, 2);
    assert!(!own.owns_selection());

    // External selection cleared (`has_offer == false`) clears ownership without probing arboard.
    own.record_write(&ClipboardWrite::new(ClipboardContent::from("to-clear")), 3);
    own.reconcile_external(
        ExternalSelection { generation: 4, has_offer: false },
        &mut probes,
        |p| { *p += 1; Some(Zeroizing::new("to-clear".to_owned())) },
        |_| None,
    );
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
        Arc::new(Self {
            window_device_ready: Arc::new(AtomicBool::new(false)),
            window_device_write_fails: Arc::new(AtomicBool::new(false)),
            x11_available,
            x11_holds_selection: Arc::new(AtomicBool::new(false)),
            arboard_clear_fails: Arc::new(AtomicBool::new(false)),
            arboard_text: Arc::new(Mutex::new(None)),
            external_selection: Arc::new(AtomicU64::new(0)),
            fallback_dropped: Arc::new(AtomicBool::new(false)),
            opens: Arc::new(AtomicUsize::new(0)),
            x11_primary_text: None,
        })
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
        self.env
            .arboard_text
            .lock()
            .unwrap()
            .clone()
            .map(Zeroizing::new)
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

    let lost_fired = Arc::new(AtomicBool::new(false));
    let lost_cb = Arc::clone(&lost_fired);
    let offer = ClipboardOffer::new().text("replacement").on_lost(move || {
        lost_cb.store(true, Ordering::Release);
    });
    let (reply, rx) = mpsc::channel();
    assert!(slot.send_write_direct(offer, reply));
    rx.recv_timeout(Duration::from_secs(2)).expect("write reply").expect("write ok");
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
    let prior_lost = Arc::new(AtomicBool::new(false));
    let prior_cb = Arc::clone(&prior_lost);
    let prior = ClipboardOffer::new().text("prior-arboard").on_lost(move || {
        prior_cb.store(true, Ordering::Release);
    });
    let (reply, rx) = mpsc::channel();
    assert!(slot.send_write_direct(prior, reply));
    rx.recv_timeout(Duration::from_secs(2)).expect("prior write").expect("prior ok");
    assert_eq!(read_slot_text(&slot).as_deref(), Some("prior-arboard"));

    // 2. Window device is ready, but its write fails (e.g. no Wayland input serial yet).
    env.window_device_ready.store(true, Ordering::Release);
    env.window_device_write_fails.store(true, Ordering::Release);

    let failed_lost = Arc::new(AtomicBool::new(false));
    let failed_cb = Arc::clone(&failed_lost);
    let replacement = ClipboardOffer::new().text("replacement-offer").on_lost(move || {
        failed_cb.store(true, Ordering::Release);
    });
    let (reply, rx) = mpsc::channel();
    assert!(slot.send_write_direct(replacement, reply));
    assert!(rx.recv_timeout(Duration::from_secs(2)).expect("failed reply").is_err());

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
    let good_lost = Arc::new(AtomicBool::new(false));
    let good_cb = Arc::clone(&good_lost);
    let good = ClipboardOffer::new().text("good-replacement").on_lost(move || {
        good_cb.store(true, Ordering::Release);
    });
    let (reply, rx) = mpsc::channel();
    assert!(slot.send_write_direct(good, reply));
    rx.recv_timeout(Duration::from_secs(2)).expect("good reply").expect("good ok");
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
