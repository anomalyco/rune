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
/// the XWayland fallback and reopen on `DataControlBoard::window_device()`.
#[cfg(any(x11, test))]
fn fallback_is_alive(backend_alive: bool, wayland_window_device_ready: bool) -> bool {
    backend_alive && !wayland_window_device_ready
}

pub(super) enum LinuxBoard {
    Wayland(DataControlBoard),
    #[cfg(x11)]
    X11(X11Board),
    #[cfg(x11)]
    Arboard(arboard::Clipboard),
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
            SelectedBackend::Arboard(ab) => Some(Self::Arboard(ab)),
            #[cfg(not(x11))]
            SelectedBackend::X11(never) | SelectedBackend::Arboard(never) => match never {},
        }
    }
}

impl Backend for LinuxBoard {
    fn write(&mut self, copy: &ClipboardWrite) -> Result<(), String> {
        match self {
            Self::Wayland(b) => b.write(copy),
            #[cfg(x11)]
            Self::X11(b) => b.write(copy),
            #[cfg(x11)]
            Self::Arboard(b) => b.write(copy),
        }
    }
    fn write_offer(&mut self, offer: &ClipboardOffer, secret: bool) -> Result<(), String> {
        match self {
            Self::Wayland(b) => b.write_offer(offer, secret),
            #[cfg(x11)]
            Self::X11(b) => b.write_offer(offer, secret),
            #[cfg(x11)]
            Self::Arboard(b) => b.write_offer(offer, secret),
        }
    }
    fn text(&mut self) -> Option<Zeroizing<String>> {
        match self {
            Self::Wayland(b) => b.text(),
            #[cfg(x11)]
            Self::X11(b) => b.text(),
            #[cfg(x11)]
            Self::Arboard(b) => b.text(),
        }
    }
    fn content(&mut self, all: bool) -> Option<ClipboardContent> {
        match self {
            Self::Wayland(b) => b.content(all),
            #[cfg(x11)]
            Self::X11(b) => b.content(all),
            #[cfg(x11)]
            Self::Arboard(b) => b.content(all),
        }
    }
    fn available_formats(&mut self) -> Vec<String> {
        match self {
            Self::Wayland(b) => b.available_formats(),
            #[cfg(x11)]
            Self::X11(b) => b.available_formats(),
            #[cfg(x11)]
            Self::Arboard(b) => b.available_formats(),
        }
    }
    fn read_format(&mut self, mime: &str) -> Option<Vec<u8>> {
        match self {
            Self::Wayland(b) => b.read_format(mime),
            #[cfg(x11)]
            Self::X11(b) => b.read_format(mime),
            #[cfg(x11)]
            Self::Arboard(b) => b.read_format(mime),
        }
    }
    fn primary_text(&mut self) -> Option<String> {
        match self {
            Self::Wayland(b) => b.primary_text(),
            #[cfg(x11)]
            Self::X11(b) => b.primary_text(),
            #[cfg(x11)]
            Self::Arboard(b) => b.primary_text(),
        }
    }
    fn read_primary_format(&mut self, mime: &str) -> Option<Vec<u8>> {
        match self {
            Self::Wayland(b) => b.read_primary_format(mime),
            #[cfg(x11)]
            Self::X11(b) => b.read_primary_format(mime),
            #[cfg(x11)]
            Self::Arboard(b) => b.read_primary_format(mime),
        }
    }
    fn revision(&self) -> Option<u64> {
        match self {
            Self::Wayland(b) => b.revision(),
            #[cfg(x11)]
            Self::X11(b) => b.revision(),
            #[cfg(x11)]
            Self::Arboard(b) => b.revision(),
        }
    }
    fn clear(&mut self) -> Result<(), String> {
        match self {
            Self::Wayland(b) => b.clear(),
            #[cfg(x11)]
            Self::X11(b) => b.clear(),
            #[cfg(x11)]
            Self::Arboard(b) => Backend::clear(b),
        }
    }
    fn handles_own_lost_notice(&self) -> bool {
        match self {
            Self::Wayland(b) => b.handles_own_lost_notice(),
            #[cfg(x11)]
            Self::X11(b) => b.handles_own_lost_notice(),
            #[cfg(x11)]
            Self::Arboard(b) => b.handles_own_lost_notice(),
        }
    }
    fn holds_selection(&self) -> bool {
        match self {
            Self::Wayland(b) => b.holds_selection(),
            #[cfg(x11)]
            Self::X11(b) => b.holds_selection(),
            #[cfg(x11)]
            Self::Arboard(b) => b.holds_selection(),
        }
    }
    fn set_ownership_wake(&mut self, wake: Arc<dyn Fn() + Send + Sync>) {
        match self {
            Self::Wayland(b) => b.set_ownership_wake(wake),
            #[cfg(x11)]
            Self::X11(b) => b.set_ownership_wake(wake),
            #[cfg(x11)]
            Self::Arboard(b) => b.set_ownership_wake(wake),
        }
    }
    fn is_alive(&self) -> bool {
        match self {
            Self::Wayland(b) => b.is_alive(),
            #[cfg(x11)]
            Self::X11(b) => fallback_is_alive(b.is_alive(), wayland::has_clipboard()),
            #[cfg(x11)]
            Self::Arboard(b) => fallback_is_alive(b.is_alive(), wayland::has_clipboard()),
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

    use super::{SelectedBackend, fallback_is_alive, select_backend};
    use crate::clipboard::native::WorkerSlot;
    use crate::clipboard::{Backend, ClipboardWrite, Purpose, Reply, Request};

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
    fn fallback_is_alive_retires_xwayland_once_wayland_window_device_is_ready() {
        assert!(fallback_is_alive(true, false));
        assert!(!fallback_is_alive(false, false));
        assert!(!fallback_is_alive(true, true));
        assert!(!fallback_is_alive(false, true));
    }

    struct MockLinuxBoard {
        kind: SelectedBackend<&'static str, &'static str, &'static str>,
        window_device_ready: Arc<AtomicBool>,
    }

    impl Backend for MockLinuxBoard {
        fn write(&mut self, _: &ClipboardWrite) -> Result<(), String> { Ok(()) }
        fn text(&mut self) -> Option<Zeroizing<String>> {
            let label = match self.kind {
                SelectedBackend::DataControl(s)
                | SelectedBackend::WindowDevice(s)
                | SelectedBackend::X11(s)
                | SelectedBackend::Arboard(s) => s,
            };
            Some(Zeroizing::new(label.to_owned()))
        }
        fn revision(&self) -> Option<u64> { None }
        fn clear(&mut self) -> Result<(), String> { Ok(()) }
        fn is_alive(&self) -> bool {
            let ready = self.window_device_ready.load(Ordering::Acquire);
            match self.kind {
                SelectedBackend::DataControl(_) => true,
                SelectedBackend::WindowDevice(_) => ready,
                SelectedBackend::X11(_) | SelectedBackend::Arboard(_) => {
                    fallback_is_alive(true, ready)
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

    #[test]
    fn worker_upgrades_from_x11_fallback_to_wayland_window_device_and_recovers_on_release() {
        let window_device_ready = Arc::new(AtomicBool::new(false));
        let opens = Arc::new(AtomicUsize::new(0));
        let ready_open = Arc::clone(&window_device_ready);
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
            })
        });

        // Early read before first window calls hold_clipboard() opens X11 fallback.
        assert_eq!(read_slot_text(&slot).as_deref(), Some("x11-fallback"));
        assert_eq!(opens.load(Ordering::SeqCst), 1);

        // Once a native Wayland window holds wl_data_device, worker drops X11 and upgrades.
        window_device_ready.store(true, Ordering::Release);
        assert_eq!(read_slot_text(&slot).as_deref(), Some("wayland-window-device"));
        assert_eq!(opens.load(Ordering::SeqCst), 2);

        // Subsequent reads reuse the cached window_device without reopening.
        assert_eq!(read_slot_text(&slot).as_deref(), Some("wayland-window-device"));
        assert_eq!(opens.load(Ordering::SeqCst), 2);

        // If all windows close and unlink wl_data_device, worker does not stay stuck on it.
        window_device_ready.store(false, Ordering::Release);
        assert_eq!(read_slot_text(&slot).as_deref(), Some("x11-fallback"));
        assert_eq!(opens.load(Ordering::SeqCst), 3);

        slot.shutdown();
    }
}
