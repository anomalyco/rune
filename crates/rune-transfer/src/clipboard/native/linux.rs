//! Native clipboard backend selection and dispatch on Unix desktops.

use std::sync::Arc;

use zeroize::Zeroizing;

#[cfg(x11)]
use crate::clipboard::wayland;
use crate::clipboard::wayland::DataControlBoard;
#[cfg(x11)]
use crate::clipboard::x11::wire::X11Board;
use crate::clipboard::{Backend, ClipboardContent, ClipboardOffer, ClipboardWrite};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum SelectedBackend<W, X, A> {
    DataControl(W),
    WindowDevice(W),
    X11(X),
    Arboard(A),
}

/// Picks the native Linux/BSD clipboard backend in priority order:
/// 1. Wayland data-control (`ext_data_control_v1` / `zwlr_data_control_v1`),
/// 2. Wayland window `wl_data_device` fallback (GNOME without data-control, even when XWayland
///    also sets `DISPLAY`),
/// 3. Native X11 (`X11Board`, `#[cfg(x11)]`),
/// 4. `arboard` final fallback (`#[cfg(x11)]`).
fn select_backend<W, X, A>(
    open_data_control: impl FnOnce() -> Option<W>,
    open_window_device: impl FnOnce() -> Option<W>,
    open_x11: impl FnOnce() -> Option<X>,
    open_arboard: impl FnOnce() -> Option<A>,
) -> Option<SelectedBackend<W, X, A>> {
    if let Some(wl) = open_data_control() {
        return Some(SelectedBackend::DataControl(wl));
    }
    if let Some(wl) = open_window_device() {
        return Some(SelectedBackend::WindowDevice(wl));
    }
    if let Some(x) = open_x11() {
        return Some(SelectedBackend::X11(x));
    }
    open_arboard().map(SelectedBackend::Arboard)
}

/// Whether a cached X11 / `arboard` fallback backend should stay active in the clipboard worker.
///
/// On GNOME Wayland with XWayland (`WAYLAND_DISPLAY` and `DISPLAY` both set), an early clipboard
/// call before the first window binds `hold_clipboard()` can transiently open `X11` or `Arboard`.
/// Once a native Wayland window holds `wl_data_device`, returning `false` lets `WorkerSlot` drop
/// the XWayland fallback and reopen on `DataControlBoard::window_device()` — unless the fallback
/// still owns an active selection (`holds_selection == true`), which must keep serving until
/// ownership is released or replaced so the user's copied selection is not lost on upgrade.
#[cfg(any(x11, test))]
fn fallback_is_alive(
    backend_alive: bool,
    holds_selection: bool,
    wayland_window_device_ready: bool,
) -> bool {
    backend_alive && (holds_selection || !wayland_window_device_ready)
}

/// Releases `arboard` selection ownership only after `Backend::clear` succeeds so a failed wipe
/// never lets the worker drop an active fallback selection owner prematurely.
#[cfg(any(x11, test))]
fn clear_arboard_ownership(owns_selection: &mut bool, clear_result: &Result<(), String>) {
    if clear_result.is_ok() {
        *owns_selection = false;
    }
}

/// Resolves a Wayland primary-selection read, falling back to an on-demand X11 `PRIMARY` read
/// only when `DataControlBoard` is backed by a window's `wl_data_device` (GNOME, which cannot
/// read `PRIMARY` over `wl_data_device`) and returned `None`.
#[cfg(any(x11, test))]
fn read_wayland_primary<T>(
    is_window_device: bool,
    wayland_read: impl FnOnce() -> Option<T>,
    x11_fallback: impl FnOnce() -> Option<T>,
) -> Option<T> {
    if let Some(value) = wayland_read() {
        return Some(value);
    }
    if is_window_device {
        return x11_fallback();
    }
    None
}

pub(super) enum LinuxBoard {
    Wayland(DataControlBoard),
    #[cfg(x11)]
    X11(X11Board),
    #[cfg(x11)]
    Arboard {
        board: arboard::Clipboard,
        owns_selection: bool,
    },
}

impl LinuxBoard {
    pub(super) fn open() -> Option<Self> {
        #[cfg(x11)]
        let open_x11 = X11Board::open;
        #[cfg(not(x11))]
        let open_x11 = || -> Option<std::convert::Infallible> { None };

        #[cfg(x11)]
        let open_arboard = || arboard::Clipboard::new().ok();
        #[cfg(not(x11))]
        let open_arboard = || -> Option<std::convert::Infallible> { None };

        match select_backend(
            DataControlBoard::open,
            DataControlBoard::window_device,
            open_x11,
            open_arboard,
        )? {
            SelectedBackend::DataControl(wl) | SelectedBackend::WindowDevice(wl) => {
                Some(Self::Wayland(wl))
            }
            #[cfg(x11)]
            SelectedBackend::X11(x) => Some(Self::X11(x)),
            #[cfg(x11)]
            SelectedBackend::Arboard(board) => Some(Self::Arboard { board, owns_selection: false }),
            #[cfg(not(x11))]
            SelectedBackend::X11(never) | SelectedBackend::Arboard(never) => match never {},
        }
    }

    /// Upgrades an XWayland (`X11` or `Arboard`) fallback straight to GNOME's native
    /// `wl_data_device` when a new write is about to replace the selection anyway.
    #[cfg(x11)]
    fn upgrade_to_window_device(&mut self) {
        if matches!(self, Self::X11(_) | Self::Arboard { .. })
            && let Some(wl) = DataControlBoard::window_device()
        {
            *self = Self::Wayland(wl);
        }
    }
}

impl Backend for LinuxBoard {
    fn write(&mut self, copy: &ClipboardWrite) -> Result<(), String> {
        #[cfg(x11)]
        self.upgrade_to_window_device();
        match self {
            Self::Wayland(b) => b.write(copy),
            #[cfg(x11)]
            Self::X11(b) => b.write(copy),
            #[cfg(x11)]
            Self::Arboard { board, owns_selection } => {
                let res = board.write(copy);
                if res.is_ok() {
                    *owns_selection = true;
                }
                res
            }
        }
    }
    fn write_offer(&mut self, offer: &ClipboardOffer, secret: bool) -> Result<(), String> {
        #[cfg(x11)]
        self.upgrade_to_window_device();
        match self {
            Self::Wayland(b) => b.write_offer(offer, secret),
            #[cfg(x11)]
            Self::X11(b) => b.write_offer(offer, secret),
            #[cfg(x11)]
            Self::Arboard { board, owns_selection } => {
                let res = board.write_offer(offer, secret);
                if res.is_ok() {
                    *owns_selection = true;
                }
                res
            }
        }
    }
    fn text(&mut self) -> Option<Zeroizing<String>> {
        match self {
            Self::Wayland(b) => b.text(),
            #[cfg(x11)]
            Self::X11(b) => b.text(),
            #[cfg(x11)]
            Self::Arboard { board, .. } => board.text(),
        }
    }
    fn content(&mut self, all: bool) -> Option<ClipboardContent> {
        match self {
            Self::Wayland(b) => b.content(all),
            #[cfg(x11)]
            Self::X11(b) => b.content(all),
            #[cfg(x11)]
            Self::Arboard { board, .. } => board.content(all),
        }
    }
    fn available_formats(&mut self) -> Vec<String> {
        match self {
            Self::Wayland(b) => b.available_formats(),
            #[cfg(x11)]
            Self::X11(b) => b.available_formats(),
            #[cfg(x11)]
            Self::Arboard { board, .. } => board.available_formats(),
        }
    }
    fn read_format(&mut self, mime: &str) -> Option<Vec<u8>> {
        match self {
            Self::Wayland(b) => b.read_format(mime),
            #[cfg(x11)]
            Self::X11(b) => b.read_format(mime),
            #[cfg(x11)]
            Self::Arboard { board, .. } => board.read_format(mime),
        }
    }
    fn primary_text(&mut self) -> Option<String> {
        match self {
            #[cfg(x11)]
            Self::Wayland(b) => read_wayland_primary(
                b.is_window_device(),
                || b.primary_text(),
                X11Board::read_primary_text_once,
            ),
            #[cfg(not(x11))]
            Self::Wayland(b) => b.primary_text(),
            #[cfg(x11)]
            Self::X11(b) => b.primary_text(),
            #[cfg(x11)]
            Self::Arboard { board, .. } => board.primary_text(),
        }
    }
    fn read_primary_format(&mut self, mime: &str) -> Option<Vec<u8>> {
        match self {
            #[cfg(x11)]
            Self::Wayland(b) => read_wayland_primary(
                b.is_window_device(),
                || b.read_primary_format(mime),
                || X11Board::read_primary_format_once(mime),
            ),
            #[cfg(not(x11))]
            Self::Wayland(b) => b.read_primary_format(mime),
            #[cfg(x11)]
            Self::X11(b) => b.read_primary_format(mime),
            #[cfg(x11)]
            Self::Arboard { board, .. } => board.read_primary_format(mime),
        }
    }
    fn revision(&self) -> Option<u64> {
        match self {
            Self::Wayland(b) => b.revision(),
            #[cfg(x11)]
            Self::X11(b) => b.revision(),
            #[cfg(x11)]
            Self::Arboard { board, .. } => board.revision(),
        }
    }
    fn clear(&mut self) -> Result<(), String> {
        match self {
            Self::Wayland(b) => b.clear(),
            #[cfg(x11)]
            Self::X11(b) => b.clear(),
            #[cfg(x11)]
            Self::Arboard { board, owns_selection } => {
                let res = Backend::clear(board);
                clear_arboard_ownership(owns_selection, &res);
                res
            }
        }
    }
    fn handles_own_lost_notice(&self) -> bool {
        match self {
            Self::Wayland(b) => b.handles_own_lost_notice(),
            #[cfg(x11)]
            Self::X11(b) => b.handles_own_lost_notice(),
            #[cfg(x11)]
            Self::Arboard { board, .. } => board.handles_own_lost_notice(),
        }
    }
    fn prepare_for_overwrite(&mut self) {
        #[cfg(x11)]
        self.upgrade_to_window_device();
    }
    fn note_external_write(&mut self) {
        #[cfg(x11)]
        if let Self::Arboard { owns_selection, .. } = self {
            *owns_selection = false;
        }
    }
    fn holds_selection(&self) -> bool {
        match self {
            Self::Wayland(b) => b.holds_selection(),
            #[cfg(x11)]
            Self::X11(b) => b.holds_selection(),
            #[cfg(x11)]
            Self::Arboard { owns_selection, .. } => *owns_selection,
        }
    }
    fn set_ownership_wake(&mut self, wake: Arc<dyn Fn() + Send + Sync>) {
        match self {
            Self::Wayland(b) => b.set_ownership_wake(wake),
            #[cfg(x11)]
            Self::X11(b) => b.set_ownership_wake(wake),
            #[cfg(x11)]
            Self::Arboard { board, .. } => board.set_ownership_wake(wake),
        }
    }
    fn is_alive(&self) -> bool {
        match self {
            Self::Wayland(b) => b.is_alive(),
            #[cfg(x11)]
            Self::X11(b) => {
                fallback_is_alive(b.is_alive(), b.holds_selection(), wayland::has_clipboard())
            }
            #[cfg(x11)]
            Self::Arboard { board, owns_selection } => {
                fallback_is_alive(board.is_alive(), *owns_selection, wayland::has_clipboard())
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
    use std::sync::{Arc, mpsc};
    use std::time::Duration;

    use zeroize::Zeroizing;

    use super::{
        SelectedBackend, clear_arboard_ownership, fallback_is_alive, read_wayland_primary,
        select_backend,
    };
    use crate::clipboard::native::WorkerSlot;
    use crate::clipboard::{
        Backend, ClipboardContent, ClipboardOffer, ClipboardWrite, Purpose, Reply, Request,
        SecretState,
    };

    #[test]
    fn select_backend_prefers_data_control_then_window_device_then_x11_then_arboard() {
        // 1. Wayland compositor with data-control + XWayland: picks DataControl immediately.
        let probed = RefCell::new(Vec::new());
        let picked = select_backend(
            || { probed.borrow_mut().push("data_control"); Some("dc") },
            || { probed.borrow_mut().push("window_device"); Some("wd") },
            || { probed.borrow_mut().push("x11"); Some("x11") },
            || { probed.borrow_mut().push("arboard"); Some("ab") },
        );
        assert_eq!(picked, Some(SelectedBackend::DataControl("dc")));
        assert_eq!(*probed.borrow(), vec!["data_control"]);

        // 2. GNOME Wayland with XWayland (no data-control, window_device + X11 both ready):
        //    picks WindowDevice without touching X11 or arboard.
        let probed = RefCell::new(Vec::new());
        let picked = select_backend(
            || { probed.borrow_mut().push("data_control"); None::<&str> },
            || { probed.borrow_mut().push("window_device"); Some("wd") },
            || { probed.borrow_mut().push("x11"); Some("x11") },
            || { probed.borrow_mut().push("arboard"); Some("ab") },
        );
        assert_eq!(picked, Some(SelectedBackend::WindowDevice("wd")));
        assert_eq!(*probed.borrow(), vec!["data_control", "window_device"]);

        // 3. Native X11 session or Wayland before first window holds wl_data_device: picks X11.
        let probed = RefCell::new(Vec::new());
        let picked = select_backend(
            || { probed.borrow_mut().push("data_control"); None::<&str> },
            || { probed.borrow_mut().push("window_device"); None::<&str> },
            || { probed.borrow_mut().push("x11"); Some("x11") },
            || { probed.borrow_mut().push("arboard"); Some("ab") },
        );
        assert_eq!(picked, Some(SelectedBackend::X11("x11")));
        assert_eq!(*probed.borrow(), vec!["data_control", "window_device", "x11"]);

        // 4. Only arboard available: final fallback.
        let probed = RefCell::new(Vec::new());
        let picked = select_backend(
            || { probed.borrow_mut().push("data_control"); None::<&str> },
            || { probed.borrow_mut().push("window_device"); None::<&str> },
            || { probed.borrow_mut().push("x11"); None::<&str> },
            || { probed.borrow_mut().push("arboard"); Some("ab") },
        );
        assert_eq!(picked, Some(SelectedBackend::Arboard("ab")));
        assert_eq!(*probed.borrow(), vec!["data_control", "window_device", "x11", "arboard"]);

        // 5. None available: probes in full priority order and returns None.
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
        // Without window_device ready, alive fallback stays alive regardless of selection state.
        assert!(fallback_is_alive(true, false, false));
        assert!(fallback_is_alive(true, true, false));
        assert!(!fallback_is_alive(false, false, false));
        assert!(!fallback_is_alive(false, true, false));

        // Once window_device is ready, retire only when no active selection is held.
        assert!(!fallback_is_alive(true, false, true));
        assert!(fallback_is_alive(true, true, true));
        assert!(!fallback_is_alive(false, false, true));
        assert!(!fallback_is_alive(false, true, true));
    }

    #[test]
    fn read_wayland_primary_falls_back_to_x11_only_on_window_device_miss() {
        let x11_calls = RefCell::new(0usize);

        // 1. Data-control board with PRIMARY value: uses Wayland directly, never touches X11.
        let text = read_wayland_primary(
            false,
            || Some("from-data-control".to_owned()),
            || {
                *x11_calls.borrow_mut() += 1;
                Some("from-x11".to_owned())
            },
        );
        assert_eq!(text.as_deref(), Some("from-data-control"));
        assert_eq!(*x11_calls.borrow(), 0);

        // 2. Data-control board with empty PRIMARY: stays None, never probes X11.
        let text = read_wayland_primary(
            false,
            || None::<String>,
            || {
                *x11_calls.borrow_mut() += 1;
                Some("from-x11".to_owned())
            },
        );
        assert_eq!(text, None);
        assert_eq!(*x11_calls.borrow(), 0);

        // 3. Window-device board (GNOME) where wl_data_device returns None: falls back to X11.
        let text = read_wayland_primary(
            true,
            || None::<String>,
            || {
                *x11_calls.borrow_mut() += 1;
                Some("from-xwayland".to_owned())
            },
        );
        assert_eq!(text.as_deref(), Some("from-xwayland"));
        assert_eq!(*x11_calls.borrow(), 1);

        // 4. Window-device board (GNOME) preserves raw PRIMARY format bytes via X11 fallback.
        let raw = read_wayland_primary(
            true,
            || None::<Vec<u8>>,
            || {
                *x11_calls.borrow_mut() += 1;
                Some(b"<b>hi</b>".to_vec())
            },
        );
        assert_eq!(raw.as_deref(), Some(&b"<b>hi</b>"[..]));
        assert_eq!(*x11_calls.borrow(), 2);

        // 5. Window-device board when X11 fallback is unavailable (no DISPLAY / empty): None.
        let raw = read_wayland_primary(
            true,
            || None::<Vec<u8>>,
            || {
                *x11_calls.borrow_mut() += 1;
                None
            },
        );
        assert_eq!(raw, None);
        assert_eq!(*x11_calls.borrow(), 3);
    }

    struct MockLinuxBoard {
        kind: SelectedBackend<&'static str, &'static str, &'static str>,
        window_device_ready: Arc<AtomicBool>,
        x11_holds_selection: Arc<AtomicBool>,
        arboard_owns_selection: bool,
        arboard_clear_fails: Arc<AtomicBool>,
        fallback_dropped: Arc<AtomicBool>,
        x11_primary_text: Option<&'static str>,
    }

    impl Drop for MockLinuxBoard {
        fn drop(&mut self) {
            if matches!(self.kind, SelectedBackend::X11(_) | SelectedBackend::Arboard(_)) {
                self.fallback_dropped.store(true, Ordering::Release);
            }
        }
    }

    impl Backend for MockLinuxBoard {
        fn write(&mut self, _: &ClipboardWrite) -> Result<(), String> {
            self.prepare_for_overwrite();
            if matches!(self.kind, SelectedBackend::Arboard(_)) {
                self.arboard_owns_selection = true;
            }
            Ok(())
        }
        fn write_offer(&mut self, offer: &ClipboardOffer, _: bool) -> Result<(), String> {
            self.prepare_for_overwrite();
            if matches!(self.kind, SelectedBackend::WindowDevice(_)) {
                // Firing the offer's lost notice proves Core kept it attached after upgrade.
                offer.fire_lost();
            }
            if matches!(self.kind, SelectedBackend::Arboard(_)) {
                self.arboard_owns_selection = true;
            }
            Ok(())
        }
        fn text(&mut self) -> Option<Zeroizing<String>> {
            let label = match self.kind {
                SelectedBackend::DataControl(s)
                | SelectedBackend::WindowDevice(s)
                | SelectedBackend::X11(s)
                | SelectedBackend::Arboard(s) => s,
            };
            Some(Zeroizing::new(label.to_owned()))
        }
        fn primary_text(&mut self) -> Option<String> {
            match self.kind {
                SelectedBackend::DataControl(_) => Some("data-control-primary".to_owned()),
                SelectedBackend::WindowDevice(_) => read_wayland_primary(
                    true,
                    || None,
                    || self.x11_primary_text.map(str::to_owned),
                ),
                SelectedBackend::X11(_) | SelectedBackend::Arboard(_) => {
                    self.x11_primary_text.map(str::to_owned)
                }
            }
        }
        fn read_primary_format(&mut self, mime: &str) -> Option<Vec<u8>> {
            match self.kind {
                SelectedBackend::DataControl(_) => Some(format!("dc:{mime}").into_bytes()),
                SelectedBackend::WindowDevice(_) => read_wayland_primary(
                    true,
                    || None,
                    || self.x11_primary_text.map(|t| format!("{mime}:{t}").into_bytes()),
                ),
                SelectedBackend::X11(_) | SelectedBackend::Arboard(_) => {
                    self.x11_primary_text.map(|t| format!("{mime}:{t}").into_bytes())
                }
            }
        }
        fn revision(&self) -> Option<u64> { None }
        fn clear(&mut self) -> Result<(), String> {
            match self.kind {
                SelectedBackend::Arboard(_) => {
                    let res = if self.arboard_clear_fails.load(Ordering::Acquire) {
                        Err("arboard clear failed".to_owned())
                    } else {
                        Ok(())
                    };
                    clear_arboard_ownership(&mut self.arboard_owns_selection, &res);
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
        fn prepare_for_overwrite(&mut self) {
            if matches!(self.kind, SelectedBackend::X11(_) | SelectedBackend::Arboard(_))
                && self.window_device_ready.load(Ordering::Acquire)
            {
                self.fallback_dropped.store(true, Ordering::Release);
                self.arboard_owns_selection = false;
                self.kind = SelectedBackend::WindowDevice("wayland-window-device");
            }
        }
        fn note_external_write(&mut self) {
            if matches!(self.kind, SelectedBackend::Arboard(_)) {
                self.arboard_owns_selection = false;
            }
        }
        fn holds_selection(&self) -> bool {
            match self.kind {
                SelectedBackend::X11(_) => self.x11_holds_selection.load(Ordering::Acquire),
                SelectedBackend::Arboard(_) => self.arboard_owns_selection,
                _ => false,
            }
        }
        fn is_alive(&self) -> bool {
            let ready = self.window_device_ready.load(Ordering::Acquire);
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
        let window_device_ready = Arc::new(AtomicBool::new(false));
        let x11_holds_selection = Arc::new(AtomicBool::new(false));
        let x11_dropped = Arc::new(AtomicBool::new(false));
        let opens = Arc::new(AtomicUsize::new(0));
        let ready_open = Arc::clone(&window_device_ready);
        let holds_open = Arc::clone(&x11_holds_selection);
        let dropped_open = Arc::clone(&x11_dropped);
        let opens_cb = Arc::clone(&opens);
        let slot = WorkerSlot::new(move || {
            opens_cb.fetch_add(1, Ordering::SeqCst);
            let ready = ready_open.load(Ordering::Acquire);
            let kind = select_backend(
                || None,
                || ready.then_some("wayland-window-device"),
                || Some("x11-fallback"),
                || Some("arboard-fallback"),
            )?;
            Some(MockLinuxBoard {
                kind,
                window_device_ready: Arc::clone(&ready_open),
                x11_holds_selection: Arc::clone(&holds_open),
                arboard_owns_selection: false,
                arboard_clear_fails: Arc::new(AtomicBool::new(false)),
                fallback_dropped: Arc::clone(&dropped_open),
                x11_primary_text: Some("xwayland-primary"),
            })
        });

        // Early read before first window calls hold_clipboard() opens X11 fallback.
        assert_eq!(read_slot_text(&slot).as_deref(), Some("x11-fallback"));
        assert_eq!(opens.load(Ordering::SeqCst), 1);

        // Once a native Wayland window holds wl_data_device, worker drops X11 and upgrades.
        window_device_ready.store(true, Ordering::Release);
        assert_eq!(read_slot_text(&slot).as_deref(), Some("wayland-window-device"));
        assert_eq!(opens.load(Ordering::SeqCst), 2);
        assert!(x11_dropped.load(Ordering::Acquire));

        // Subsequent clipboard and PRIMARY reads reuse window_device without losing PRIMARY.
        assert_eq!(read_slot_text(&slot).as_deref(), Some("wayland-window-device"));
        assert_eq!(read_slot_primary_text(&slot).as_deref(), Some("xwayland-primary"));
        assert_eq!(
            read_slot_primary_format(&slot, "text/html").as_deref(),
            Some(&b"text/html:xwayland-primary"[..]),
        );
        assert_eq!(opens.load(Ordering::SeqCst), 2);

        // If all windows close and unlink wl_data_device, worker does not stay stuck on it.
        window_device_ready.store(false, Ordering::Release);
        assert_eq!(read_slot_text(&slot).as_deref(), Some("x11-fallback"));
        assert_eq!(opens.load(Ordering::SeqCst), 3);

        slot.shutdown();
    }

    #[test]
    fn worker_keeps_active_x11_selection_owner_until_released_before_upgrade() {
        let window_device_ready = Arc::new(AtomicBool::new(false));
        let x11_holds_selection = Arc::new(AtomicBool::new(true));
        let x11_dropped = Arc::new(AtomicBool::new(false));
        let opens = Arc::new(AtomicUsize::new(0));
        let ready_open = Arc::clone(&window_device_ready);
        let holds_open = Arc::clone(&x11_holds_selection);
        let dropped_open = Arc::clone(&x11_dropped);
        let opens_cb = Arc::clone(&opens);
        let slot = WorkerSlot::new(move || {
            opens_cb.fetch_add(1, Ordering::SeqCst);
            let ready = ready_open.load(Ordering::Acquire);
            let kind = select_backend(
                || None,
                || ready.then_some("wayland-window-device"),
                || Some("x11-fallback"),
                || Some("arboard-fallback"),
            )?;
            Some(MockLinuxBoard {
                kind,
                window_device_ready: Arc::clone(&ready_open),
                x11_holds_selection: Arc::clone(&holds_open),
                arboard_owns_selection: false,
                arboard_clear_fails: Arc::new(AtomicBool::new(false)),
                fallback_dropped: Arc::clone(&dropped_open),
                x11_primary_text: None,
            })
        });

        // Early operation opens X11 fallback, which currently owns the X11 selection.
        assert_eq!(read_slot_text(&slot).as_deref(), Some("x11-fallback"));
        assert_eq!(opens.load(Ordering::SeqCst), 1);

        // First window binds wl_data_device, but X11 still owns an active selection:
        // worker must NOT drop X11Board or discard ownership during upgrade.
        window_device_ready.store(true, Ordering::Release);
        assert_eq!(read_slot_text(&slot).as_deref(), Some("x11-fallback"));
        assert_eq!(opens.load(Ordering::SeqCst), 1);
        assert!(!x11_dropped.load(Ordering::Acquire));

        // Once X11 selection ownership is released, worker retires X11 and upgrades cleanly.
        x11_holds_selection.store(false, Ordering::Release);
        assert_eq!(read_slot_text(&slot).as_deref(), Some("wayland-window-device"));
        assert_eq!(opens.load(Ordering::SeqCst), 2);
        assert!(x11_dropped.load(Ordering::Acquire));

        slot.shutdown();
    }

    #[test]
    fn worker_keeps_active_arboard_selection_owner_until_cleared_before_upgrade() {
        let window_device_ready = Arc::new(AtomicBool::new(false));
        let x11_holds_selection = Arc::new(AtomicBool::new(false));
        let arboard_dropped = Arc::new(AtomicBool::new(false));
        let opens = Arc::new(AtomicUsize::new(0));
        let ready_open = Arc::clone(&window_device_ready);
        let holds_open = Arc::clone(&x11_holds_selection);
        let dropped_open = Arc::clone(&arboard_dropped);
        let opens_cb = Arc::clone(&opens);
        let slot = WorkerSlot::new(move || {
            opens_cb.fetch_add(1, Ordering::SeqCst);
            let ready = ready_open.load(Ordering::Acquire);
            let kind = select_backend(
                || None,
                || ready.then_some("wayland-window-device"),
                || None,
                || Some("arboard-fallback"),
            )?;
            Some(MockLinuxBoard {
                kind,
                window_device_ready: Arc::clone(&ready_open),
                x11_holds_selection: Arc::clone(&holds_open),
                arboard_owns_selection: false,
                arboard_clear_fails: Arc::new(AtomicBool::new(false)),
                fallback_dropped: Arc::clone(&dropped_open),
                x11_primary_text: None,
            })
        });

        // Early write before first window binds wl_data_device opens Arboard and takes ownership.
        let (write, secret) =
            ClipboardWrite::secret("arboard-fallback".to_owned(), Duration::from_secs(60));
        slot.send_write(write, None, None);
        assert_eq!(read_slot_text(&slot).as_deref(), Some("arboard-fallback"));
        assert_eq!(opens.load(Ordering::SeqCst), 1);

        // Once wl_data_device is ready, Arboard ownership blocks premature upgrade.
        window_device_ready.store(true, Ordering::Release);
        assert_eq!(read_slot_text(&slot).as_deref(), Some("arboard-fallback"));
        assert_eq!(opens.load(Ordering::SeqCst), 1);
        assert!(!arboard_dropped.load(Ordering::Acquire));

        // Clearing releases Arboard ownership, letting the worker retire Arboard and upgrade.
        secret.clear_now();
        assert_eq!(read_slot_text(&slot).as_deref(), Some("wayland-window-device"));
        assert_eq!(opens.load(Ordering::SeqCst), 2);
        assert!(arboard_dropped.load(Ordering::Acquire));

        slot.shutdown();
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
    fn worker_keeps_arboard_when_clear_fails_and_upgrades_on_overwrite() {
        let window_device_ready = Arc::new(AtomicBool::new(false));
        let x11_holds_selection = Arc::new(AtomicBool::new(false));
        let arboard_clear_fails = Arc::new(AtomicBool::new(true));
        let arboard_dropped = Arc::new(AtomicBool::new(false));
        let opens = Arc::new(AtomicUsize::new(0));
        let ready_open = Arc::clone(&window_device_ready);
        let holds_open = Arc::clone(&x11_holds_selection);
        let clear_fails_open = Arc::clone(&arboard_clear_fails);
        let dropped_open = Arc::clone(&arboard_dropped);
        let opens_cb = Arc::clone(&opens);
        let slot = WorkerSlot::new(move || {
            opens_cb.fetch_add(1, Ordering::SeqCst);
            let ready = ready_open.load(Ordering::Acquire);
            let kind = select_backend(
                || None,
                || ready.then_some("wayland-window-device"),
                || None,
                || Some("arboard-fallback"),
            )?;
            Some(MockLinuxBoard {
                kind,
                window_device_ready: Arc::clone(&ready_open),
                x11_holds_selection: Arc::clone(&holds_open),
                arboard_owns_selection: false,
                arboard_clear_fails: Arc::clone(&clear_fails_open),
                fallback_dropped: Arc::clone(&dropped_open),
                x11_primary_text: None,
            })
        });

        let (write, secret) =
            ClipboardWrite::secret("arboard-fallback".to_owned(), Duration::from_secs(60));
        slot.send_write(write, None, None);
        assert_eq!(read_slot_text(&slot).as_deref(), Some("arboard-fallback"));
        assert_eq!(opens.load(Ordering::SeqCst), 1);

        // Window device becomes ready, then clear fails: Arboard must keep ownership.
        window_device_ready.store(true, Ordering::Release);
        secret.clear_now();
        assert_eq!(read_slot_text(&slot).as_deref(), Some("arboard-fallback"));
        assert!(matches!(secret.state(), SecretState::Failed(_)));
        assert_eq!(opens.load(Ordering::SeqCst), 1);
        assert!(!arboard_dropped.load(Ordering::Acquire));

        // A new write overwrites the selection anyway, upgrading straight to window_device
        // before Core checks handles_own_lost_notice().
        let lost_fired = Arc::new(AtomicBool::new(false));
        let lost_cb = Arc::clone(&lost_fired);
        let offer = ClipboardOffer::new().text("replacement").on_lost(move || {
            lost_cb.store(true, Ordering::Release);
        });
        let (reply, rx) = mpsc::channel();
        assert!(slot.send_write_direct(offer, reply));
        rx.recv_timeout(Duration::from_secs(2)).expect("write reply").expect("write ok");
        assert!(arboard_dropped.load(Ordering::Acquire));
        assert!(lost_fired.load(Ordering::Acquire));
        assert_eq!(read_slot_text(&slot).as_deref(), Some("wayland-window-device"));

        slot.shutdown();
    }

    #[test]
    fn worker_upgrades_active_arboard_on_regular_write_and_supersede() {
        // 1. Overwriting an active Arboard selection with a regular write upgrades immediately.
        let window_device_ready = Arc::new(AtomicBool::new(false));
        let x11_holds_selection = Arc::new(AtomicBool::new(false));
        let arboard_dropped = Arc::new(AtomicBool::new(false));
        let ready_open = Arc::clone(&window_device_ready);
        let holds_open = Arc::clone(&x11_holds_selection);
        let dropped_open = Arc::clone(&arboard_dropped);
        let slot = WorkerSlot::new(move || {
            let ready = ready_open.load(Ordering::Acquire);
            let kind = select_backend(
                || None,
                || ready.then_some("wayland-window-device"),
                || None,
                || Some("arboard-fallback"),
            )?;
            Some(MockLinuxBoard {
                kind,
                window_device_ready: Arc::clone(&ready_open),
                x11_holds_selection: Arc::clone(&holds_open),
                arboard_owns_selection: false,
                arboard_clear_fails: Arc::new(AtomicBool::new(false)),
                fallback_dropped: Arc::clone(&dropped_open),
                x11_primary_text: None,
            })
        });

        slot.send_write(ClipboardWrite::new(ClipboardContent::from("first")), None, None);
        assert_eq!(read_slot_text(&slot).as_deref(), Some("arboard-fallback"));

        window_device_ready.store(true, Ordering::Release);
        assert_eq!(read_slot_text(&slot).as_deref(), Some("arboard-fallback"));
        assert!(!arboard_dropped.load(Ordering::Acquire));

        slot.send_write(ClipboardWrite::new(ClipboardContent::from("second")), None, None);
        assert_eq!(read_slot_text(&slot).as_deref(), Some("wayland-window-device"));
        assert!(arboard_dropped.load(Ordering::Acquire));
        slot.shutdown();

        // 2. An external focused Wayland write (SupersedeWrite) releases Arboard ownership so
        //    the next request retires Arboard and upgrades.
        let window_device_ready = Arc::new(AtomicBool::new(false));
        let x11_holds_selection = Arc::new(AtomicBool::new(false));
        let arboard_dropped = Arc::new(AtomicBool::new(false));
        let opens = Arc::new(AtomicUsize::new(0));
        let ready_open = Arc::clone(&window_device_ready);
        let holds_open = Arc::clone(&x11_holds_selection);
        let dropped_open = Arc::clone(&arboard_dropped);
        let opens_cb = Arc::clone(&opens);
        let slot = WorkerSlot::new(move || {
            opens_cb.fetch_add(1, Ordering::SeqCst);
            let ready = ready_open.load(Ordering::Acquire);
            let kind = select_backend(
                || None,
                || ready.then_some("wayland-window-device"),
                || None,
                || Some("arboard-fallback"),
            )?;
            Some(MockLinuxBoard {
                kind,
                window_device_ready: Arc::clone(&ready_open),
                x11_holds_selection: Arc::clone(&holds_open),
                arboard_owns_selection: false,
                arboard_clear_fails: Arc::new(AtomicBool::new(false)),
                fallback_dropped: Arc::clone(&dropped_open),
                x11_primary_text: None,
            })
        });

        slot.send_write(ClipboardWrite::new(ClipboardContent::from("early")), None, None);
        assert_eq!(read_slot_text(&slot).as_deref(), Some("arboard-fallback"));
        assert_eq!(opens.load(Ordering::SeqCst), 1);

        window_device_ready.store(true, Ordering::Release);
        assert_eq!(read_slot_text(&slot).as_deref(), Some("arboard-fallback"));
        assert!(!arboard_dropped.load(Ordering::Acquire));

        slot.note_external_write();
        assert_eq!(read_slot_text(&slot).as_deref(), Some("wayland-window-device"));
        assert_eq!(opens.load(Ordering::SeqCst), 2);
        assert!(arboard_dropped.load(Ordering::Acquire));

        slot.shutdown();
    }
}
