//! Wayland clipboard backend over `ext_data_control_v1` / `zwlr_data_control_v1` (compiled on
//! all Linux/BSD builds, both default and `wayland_only`), or, on compositors without them
//! (GNOME), over the `wl_data_device` a window holds (`platform::wayland::drop`).

#[cfg(any(x11, test))]
use std::sync::atomic::AtomicU64;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, mpsc};
use std::time::Duration;

use zeroize::Zeroizing;

pub(in crate::clipboard) mod protocol;
mod wire;

use super::native::SelectionOwnership;
use super::offer::{
    ClipboardOffer, MAX_FORMAT_BYTES, MIME_TEXT_UTF8, SelectionKind, assemble_offered_content,
    decode_primary_text,
};
use super::{Backend, ClipboardContent, ClipboardWrite};
use WaylandClipboardCmd as ClipboardCmd;
use crate::pipe::unix::{
    DoneFlag, SignalOnDrop, StopSignal, THREAD_JOIN_BOUND, join_bounded,
};
use wire::{Cmd, READ_TIMEOUT, connect_data_control, run_loop};

/// What the clipboard worker (`clipboard::wayland`) asks of a window's `wl_data_device` on
/// compositors without data-control (GNOME); the host UI thread answers on its display queue.
pub enum WaylandClipboardCmd {
    /// Owns the selection with these formats, served on request.
    Write {
        offer: ClipboardOffer,
        secret: bool,
        cancelled: Arc<AtomicBool>,
        reply: mpsc::Sender<Result<(), String>>,
    },
    /// The selection's formats.
    Formats { reply: mpsc::Sender<Vec<String>> },
    /// The selection in `mime`, read on a worker thread.
    Read { mime: String, max_bytes: usize, reply: mpsc::Sender<Option<Vec<u8>>> },
    /// Gives up the selection (a secret's time ran out).
    Clear { reply: mpsc::Sender<Result<(), String>> },
}

/// Host-provided seat/window `wl_data_device` hooks on Wayland, keeping seat ownership inside `rune`.
#[derive(Clone, Copy)]
pub struct WaylandWindowDeviceHooks {
    pub has_clipboard: fn() -> bool,
    pub owns_clipboard: fn() -> bool,
    pub send_clipboard: fn(WaylandClipboardCmd) -> bool,
    pub try_write_focused: fn(&ClipboardOffer, bool) -> bool,
    pub pump_clipboard: fn(),
}

static WINDOW_HOOKS: std::sync::OnceLock<WaylandWindowDeviceHooks> = std::sync::OnceLock::new();

/// Registers the host's Wayland `wl_data_device` clipboard callbacks.
#[doc(hidden)]
pub fn register_window_device_hooks(hooks: WaylandWindowDeviceHooks) {
    WINDOW_HOOKS.set(hooks).ok();
}

pub(super) fn has_clipboard() -> bool {
    WINDOW_HOOKS.get().is_some_and(|h| (h.has_clipboard)())
}

pub(super) fn owns_clipboard() -> bool {
    WINDOW_HOOKS.get().is_some_and(|h| (h.owns_clipboard)())
}

pub(super) fn send_clipboard(cmd: WaylandClipboardCmd) -> bool {
    WINDOW_HOOKS.get().is_some_and(|h| (h.send_clipboard)(cmd))
}

pub(super) fn try_write_focused(offer: &ClipboardOffer, secret: bool) -> bool {
    WINDOW_HOOKS.get().is_some_and(|h| (h.try_write_focused)(offer, secret))
}

pub(super) fn pump_clipboard() {
    if let Some(h) = WINDOW_HOOKS.get() {
        (h.pump_clipboard)();
    }
}

/// Packed external `wl_data_device.selection` state observed when Rune's `wl_data_device` does
/// not own the selection: bit 0 is `has_offer`, upper 63 bits hold a monotonic generation.
#[cfg(any(x11, test))]
static EXTERNAL_SELECTION: AtomicU64 = AtomicU64::new(0);

#[cfg(any(x11, test))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct ExternalSelection {
    pub(super) generation: u64,
    pub(super) has_offer: bool,
}

#[cfg(any(x11, test))]
impl ExternalSelection {
    fn unpack(packed: u64) -> Self {
        Self { generation: packed >> 1, has_offer: (packed & 1) != 0 }
    }
}

/// Called by `platform::wayland::drop`'s `wl_data_device.selection` handler whenever the
/// compositor delivers a selection event while Rune's `wl_data_device` does not own the
/// selection. Advances the external-selection generation and wakes the clipboard worker only if it
/// is already running (never spawning a thread).
#[doc(hidden)]
pub fn notify_external_selection(_has_offer: bool) {
    #[cfg(any(x11, test))]
    {
        EXTERNAL_SELECTION
            .try_update(Ordering::AcqRel, Ordering::Acquire, |cur| {
                let next_gen = (cur >> 1).wrapping_add(1);
                Some((next_gen << 1) | u64::from(_has_offer))
            })
            .ok();
        super::native::send_if_running(super::Request::Wake);
    }
}

#[cfg(any(x11, test))]
pub(super) fn external_selection() -> ExternalSelection {
    ExternalSelection::unpack(EXTERNAL_SELECTION.load(Ordering::Acquire))
}

/// Live Wayland data-control clipboard backend supporting `ext_data_control_v1` and
/// `zwlr_data_control_v1` with lazy MIME serving and immediate `cancelled` notices.
pub(super) struct DataControlBoard {
    /// The data-control connection's thread; `None` on a window's data device (`window_device`).
    worker: Option<Worker>,
}

struct Worker {
    tx: mpsc::Sender<Cmd>,
    wake: Arc<StopSignal>,
    done: DoneFlag,
    ownership: Arc<SelectionOwnership>,
    thread: Option<std::thread::JoinHandle<()>>,
}

impl DataControlBoard {
    /// The clipboard through the `wl_data_device` a window holds, on compositors without
    /// data-control (GNOME): the UI thread owns and reads the selection for it.
    pub(super) fn window_device() -> Option<Self> {
        has_clipboard().then_some(Self { worker: None })
    }

    /// Whether this board routes through a window's `wl_data_device` rather than a Wayland
    /// data-control connection (compositors without `ext_data_control_v1` / `zwlr_data_control_v1`,
    /// such as GNOME).
    #[cfg(any(x11, test))]
    pub(super) fn is_window_device(&self) -> bool {
        self.worker.is_none()
    }

    /// Asks the window's data device and waits for its answer.
    fn ask<T>(cmd: impl FnOnce(mpsc::Sender<T>) -> ClipboardCmd) -> Option<T> {
        let (reply, rx) = mpsc::channel();
        if !send_clipboard(cmd(reply)) {
            return None;
        }
        rx.recv_timeout(READ_TIMEOUT).ok()
    }

    /// Sends a queued `wl_data_device` write and cancels it on timeout so a late dequeue on the UI
    /// thread never replaces the OS clipboard after failure was already reported.
    pub(super) fn write_window_device(
        offer: &ClipboardOffer,
        secret: bool,
        send: impl FnOnce(ClipboardCmd) -> bool,
        timeout: Duration,
    ) -> Result<(), String> {
        let cancelled = Arc::new(AtomicBool::new(false));
        let (reply, rx) = mpsc::channel();
        if !send(ClipboardCmd::Write {
            offer: offer.clone(),
            secret,
            cancelled: Arc::clone(&cancelled),
            reply,
        }) {
            offer.fire_lost();
            return Err("Wayland clipboard write timed out".into());
        }
        Self::wait_write_reply(offer, &cancelled, &rx, timeout)
    }

    fn wait_write_reply(
        offer: &ClipboardOffer,
        cancelled: &AtomicBool,
        rx: &mpsc::Receiver<Result<(), String>>,
        timeout: Duration,
    ) -> Result<(), String> {
        match rx.recv_timeout(timeout) {
            Ok(res) => res,
            Err(mpsc::RecvTimeoutError::Timeout) => {
                // Atomically claim cancellation: if the consumer already claimed the command,
                // await its definitive reply instead of reporting a spurious timeout.
                if cancelled.swap(true, Ordering::AcqRel) {
                    return rx.recv().unwrap_or_else(|_| {
                        offer.fire_lost();
                        Err("Wayland clipboard write channel closed".into())
                    });
                }
                offer.fire_lost();
                Err("Wayland clipboard write timed out".into())
            }
            Err(mpsc::RecvTimeoutError::Disconnected) => {
                cancelled.store(true, Ordering::Release);
                offer.fire_lost();
                Err("Wayland clipboard write channel closed".into())
            }
        }
    }

    fn open_with<F>(connect: F) -> Option<Self>
    where
        F: FnOnce(
                Arc<SelectionOwnership>,
                Arc<StopSignal>,
            ) -> Option<(
                wayland_client::Connection,
                wayland_client::globals::GlobalList,
                wayland_client::EventQueue<wire::WlState>,
                wire::WlState,
            )> + Send
            + 'static,
    {
        let wake = Arc::new(StopSignal::new()?);
        let ownership = Arc::new(SelectionOwnership::default());
        let (tx, rx) = mpsc::channel();
        let (ready_tx, ready_rx) = mpsc::channel();
        let (done_wait, done_signal) = DoneFlag::new();
        let wake_bg = Arc::clone(&wake);
        let ownership_bg = Arc::clone(&ownership);
        let thread = std::thread::Builder::new()
            .name("rune-wl-clip".into())
            .spawn(move || {
                let _signal = SignalOnDrop(done_signal);
                let Some((conn, globals, queue, state)) =
                    connect(ownership_bg, Arc::clone(&wake_bg))
                else {
                    ready_tx.send(false).ok();
                    return;
                };
                ready_tx.send(true).ok();
                run_loop(conn, globals, queue, state, rx, wake_bg);
            })
            .ok()?;
        if ready_rx.recv_timeout(Duration::from_secs(2)).ok() != Some(true) {
            join_bounded(thread, &done_wait, THREAD_JOIN_BOUND);
            return None;
        }
        Some(Self {
            worker: Some(Worker { tx, wake, done: done_wait, ownership, thread: Some(thread) }),
        })
    }

    pub(super) fn open() -> Option<Self> {
        std::env::var_os("WAYLAND_DISPLAY")?;
        Self::open_with(connect_data_control)
    }

    #[cfg(any(target_os = "linux", test))]
    pub(super) fn open_primary() -> Option<Self> {
        std::env::var_os("WAYLAND_DISPLAY")?;
        Self::open_with(|ownership, wake| {
            connect_data_control(ownership, wake)
                .filter(|(_, _, _, state)| state.supports_primary_selection())
        })
    }

    #[cfg(x11)]
    pub(super) fn read_clipboard_format_once(mime: &str, max_bytes: usize) -> Option<Vec<u8>> {
        wire::read_format_once(SelectionKind::Clipboard, mime, max_bytes)
    }

    #[cfg(test)]
    pub(super) fn open_with_connection(conn: wayland_client::Connection) -> Option<Self> {
        Self::open_with(move |ownership, wake| wire::connect_data_control_on(conn, ownership, wake))
    }

    #[cfg(test)]
    pub(super) fn open_primary_with_connection(conn: wayland_client::Connection) -> Option<Self> {
        Self::open_with(move |ownership, wake| {
            wire::connect_data_control_on(conn, ownership, wake)
                .filter(|(_, _, _, state)| state.supports_primary_selection())
        })
    }

    fn write_kind(
        &mut self,
        kind: SelectionKind,
        offer: &ClipboardOffer,
        secret: bool,
    ) -> Result<(), String> {
        if self.worker.is_none() {
            if kind != SelectionKind::Clipboard {
                offer.fire_lost();
                return Err("Wayland window device does not write primary selection".into());
            }
            return Self::write_window_device(offer, secret, send_clipboard, READ_TIMEOUT);
        }
        let cancelled = Arc::new(AtomicBool::new(false));
        let (reply, rx) = mpsc::channel();
        if !self.send(Cmd::WriteOffer {
            kind,
            offer: offer.clone(),
            secret,
            cancelled: Arc::clone(&cancelled),
            reply,
        }) {
            offer.fire_lost();
            return Err("Wayland clipboard worker stopped".into());
        }
        Self::wait_write_reply(offer, &cancelled, &rx, READ_TIMEOUT)
    }

    #[cfg(any(target_os = "linux", test))]
    pub(super) fn write_primary_text(&mut self, text: String) -> Result<(), String> {
        let offer = ClipboardOffer::new().text(text);
        self.write_kind(SelectionKind::Primary, &offer, false)
    }

    fn send(&self, cmd: Cmd) -> bool {
        let Some(worker) = &self.worker else { return false };
        let ok = worker.tx.send(cmd).is_ok();
        if ok {
            worker.wake.signal();
        }
        ok
    }

    fn read_kind(&self, kind: SelectionKind, mime: &str) -> Option<Vec<u8>> {
        if self.worker.is_none() {
            // The window's device reads the clipboard; Rune reads the primary selection natively.
            // Copy `mime` only when a clipboard read is actually sent: primary reads return `None`.
            return (kind == SelectionKind::Clipboard)
                .then(|| Self::ask(|reply| ClipboardCmd::Read { mime: mime.to_owned(), max_bytes: MAX_FORMAT_BYTES, reply }))
                .flatten()
                .flatten();
        }
        let (reply, rx) = mpsc::channel();
        if !self.send(Cmd::ReadFormat { kind, mime: mime.to_owned(), max_bytes: MAX_FORMAT_BYTES, reply }) {
            return None;
        }
        rx.recv_timeout(READ_TIMEOUT).ok().flatten()
    }
}

impl Drop for DataControlBoard {
    fn drop(&mut self) {
        self.send(Cmd::Shutdown);
        if let Some(worker) = &mut self.worker
            && let Some(thread) = worker.thread.take()
        {
            join_bounded(thread, &worker.done, THREAD_JOIN_BOUND);
        }
    }
}

impl Backend for DataControlBoard {
    fn write(&mut self, copy: &ClipboardWrite) -> Result<(), String> {
        let offer = if copy.is_secret() {
            ClipboardOffer::new().text(copy.content().text())
        } else {
            ClipboardOffer::from_content(copy.content())
        };
        self.write_offer(&offer, copy.is_secret())
    }

    fn write_offer(&mut self, offer: &ClipboardOffer, secret: bool) -> Result<(), String> {
        self.write_kind(SelectionKind::Clipboard, offer, secret)
    }

    fn text(&mut self) -> Option<Zeroizing<String>> {
        self.read_format(MIME_TEXT_UTF8)
            .and_then(|b| String::from_utf8(b).ok())
            .map(Zeroizing::new)
    }

    fn content(&mut self, all: bool) -> Option<ClipboardContent> {
        let offered = self.available_formats();
        if offered.is_empty() {
            return None;
        }
        assemble_offered_content(offered, all, |_, matched| self.read_format(matched))
    }

    fn available_formats(&mut self) -> Vec<String> {
        if self.worker.is_none() {
            return Self::ask(|reply| ClipboardCmd::Formats { reply }).unwrap_or_default();
        }
        let (reply, rx) = mpsc::channel();
        if !self.send(Cmd::AvailableFormats { reply }) {
            return Vec::new();
        }
        rx.recv_timeout(READ_TIMEOUT).unwrap_or_default()
    }

    fn read_format(&mut self, mime: &str) -> Option<Vec<u8>> {
        self.read_kind(SelectionKind::Clipboard, mime)
    }

    fn primary_text(&mut self) -> Option<String> {
        self.read_primary_format(MIME_TEXT_UTF8)
            .and_then(decode_primary_text)
    }

    fn read_primary_format(&mut self, mime: &str) -> Option<Vec<u8>> {
        self.read_kind(SelectionKind::Primary, mime)
    }

    fn revision(&self) -> Option<u64> {
        None
    }

    fn clear(&mut self) -> Result<(), String> {
        if self.worker.is_none() {
            return Self::ask(|reply| ClipboardCmd::Clear { reply }).unwrap_or_else(|| Err("Wayland clipboard clear timed out".into()));
        }
        let (reply, rx) = mpsc::channel();
        if !self.send(Cmd::Clear { reply }) {
            return Err("Wayland clipboard worker stopped".into());
        }
        rx.recv_timeout(READ_TIMEOUT).unwrap_or_else(|_| Err("Wayland clipboard clear timed out".into()))
    }

    fn handles_own_lost_notice(&self) -> bool {
        true
    }

    fn holds_selection(&self) -> bool {
        self.worker.as_ref().is_some_and(|w| w.ownership.is_active())
    }

    fn set_ownership_wake(&mut self, wake: Arc<dyn Fn() + Send + Sync>) {
        if let Some(worker) = &self.worker {
            worker.ownership.set_wake(wake);
        }
    }

    fn is_alive(&self) -> bool {
        match &self.worker {
            Some(w) => !w.done.is_done(),
            None => has_clipboard(),
        }
    }
}

/// In-process Wayland primary-selection board over `ext_data_control_v1` / `zwlr_data_control_v1`.
#[cfg(target_os = "linux")]
pub(super) struct Clipboard(DataControlBoard);

#[cfg(target_os = "linux")]
impl Clipboard {
    pub(super) fn open() -> Option<Self> {
        DataControlBoard::open_primary().map(Self)
    }

    pub(super) fn write_primary(&mut self, text: String) {
        self.0.write_primary_text(text).ok();
    }

    pub(super) fn read_primary(&mut self) -> Option<String> {
        self.0.primary_text()
    }

    pub(super) fn holds_primary(&self) -> bool {
        self.0.holds_selection()
    }

    pub(super) fn set_ownership_wake(&mut self, wake: Arc<dyn Fn() + Send + Sync>) {
        self.0.set_ownership_wake(wake);
    }

    pub(super) fn is_alive(&self) -> bool {
        self.0.is_alive()
    }
}

#[cfg(test)]
#[path = "wayland_tests.rs"]
mod tests;
