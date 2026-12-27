//! Live `libxcb` X11 clipboard worker loop and [`X11Board`] backend.

#![allow(unsafe_code)]

use std::os::fd::AsRawFd;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, mpsc};
use std::time::Duration;


use rune_core::zeroize::Zeroizing;

use super::protocol::{READ_TIMEOUT, WIRE_READ_TIMEOUT, X11State};
use super::{x11_display_available, x11_handoff_join_bound, x11_wait_write_reply};
use crate::clipboard::html;
use crate::clipboard::native::SelectionOwnership;
use crate::clipboard::offer::{
    ClipboardOffer, MAX_FORMAT_BYTES, MIME_HTML, MIME_PNG, MIME_TEXT_UTF8, SelectionKind,
    assemble_offered_content, decode_primary_text,
};
use crate::clipboard::{
    Backend, ClipboardContent, ClipboardHandoffOutcome, ClipboardReadError, ClipboardReadOptions,
    ClipboardWrite, MAX_IMAGE_BYTES,
};
use crate::pipe::unix::{
    DoneFlag, SignalOnDrop, StopSignal, THREAD_JOIN_BOUND, join_bounded,
};

struct WriteOfferCmd {
    offer: ClipboardOffer,
    secret: bool,
    cancelled: Arc<AtomicBool>,
    reply: mpsc::Sender<Result<(), String>>,
}

struct ReadFormatCmd {
    kind: SelectionKind,
    mime: String,
    options: ClipboardReadOptions,
    reply: mpsc::Sender<Result<Vec<u8>, ClipboardReadError>>,
}

struct ReadTargetCmd {
    requested: String,
    target: String,
    max_bytes: usize,
    reply: mpsc::Sender<Option<Vec<u8>>>,
}

struct SaveTargetsCmd {
    timeout: Duration,
    reply: mpsc::Sender<ClipboardHandoffOutcome>,
}

enum Cmd {
    WriteOffer(Box<WriteOfferCmd>),
    AvailableFormats { reply: mpsc::Sender<Vec<String>> },
    ReadFormat(Box<ReadFormatCmd>),
    ReadTarget(Box<ReadTargetCmd>),
    Clear { reply: mpsc::Sender<Result<(), String>> },
    ClearIfOwned { reply: mpsc::Sender<Result<bool, String>> },
    SaveTargets(Box<SaveTargetsCmd>),
    Shutdown,
}

#[cfg(target_pointer_width = "64")]
const _: () = assert!(std::mem::size_of::<Cmd>() <= 24);

fn run_loop(
    mut state: X11State,
    rx: mpsc::Receiver<Cmd>,
    wake: Arc<StopSignal>,
    ownership: Arc<SelectionOwnership>,
) {
    let xfd = state.conn.as_raw_fd();
    let wfd = wake.poll_fd();
    loop {
        while let Ok(Some(ev)) = state.conn.poll_for_event() {
            state.handle_event(ev);
        }
        ownership.set_active(state.has_active_work());
        let mut should_exit = false;
        while let Ok(cmd) = rx.try_recv() {
            match cmd {
                Cmd::WriteOffer(cmd) => {
                    let WriteOfferCmd { offer, secret, cancelled, reply } = *cmd;
                    if cancelled.swap(true, Ordering::AcqRel) {
                        continue;
                    }
                    let res = state.write_offer(offer, secret);
                    ownership.set_active(state.has_active_work());
                    reply.send(res).ok();
                }
                Cmd::AvailableFormats { reply } => {
                    reply.send(state.available_formats_for(state.atoms.clipboard)).ok();
                }
                Cmd::ReadFormat(cmd) => {
                    let ReadFormatCmd { kind, mime, options, reply } = *cmd;
                    reply.send(state.read_format_for_with(kind, &mime, &options)).ok();
                }
                Cmd::ReadTarget(cmd) => {
                    let ReadTargetCmd { requested, target, max_bytes, reply } = *cmd;
                    reply.send(state.read_target_for(&requested, &target, max_bytes)).ok();
                }
                Cmd::Clear { reply } => {
                    let res = state.clear();
                    ownership.set_active(state.has_active_work());
                    reply.send(res).ok();
                }
                Cmd::ClearIfOwned { reply } => {
                    let res = state.clear_if_owned();
                    ownership.set_active(state.has_active_work());
                    reply.send(res).ok();
                }
                Cmd::SaveTargets(cmd) => {
                    let SaveTargetsCmd { timeout, reply } = *cmd;
                    let outcome = state.save_targets(timeout);
                    ownership.set_active(state.has_active_work());
                    reply.send(outcome).ok();
                }
                Cmd::Shutdown => {
                    should_exit = true;
                    break;
                }
            }
        }
        if should_exit {
            break;
        }
        state.prune_stale_incrs();
        ownership.set_active(state.has_active_work());
        state.conn.flush().ok();
        let mut pfds = [
            libc::pollfd { fd: xfd, events: libc::POLLIN, revents: 0 },
            libc::pollfd { fd: wfd, events: libc::POLLIN, revents: 0 },
        ];
        let poll_timeout = state.next_incr_timeout_ms();
        // SAFETY: both descriptors remain open for the lifetime of this loop.
        let ret = unsafe { libc::poll(pfds.as_mut_ptr(), 2, poll_timeout) };
        if ret < 0 {
            if std::io::Error::last_os_error().kind() == std::io::ErrorKind::Interrupted {
                continue;
            }
            break;
        }
        if pfds[1].revents != 0 {
            wake.drain();
        }
        if pfds[0].revents & (libc::POLLERR | libc::POLLHUP | libc::POLLNVAL) != 0 {
            break;
        }
    }
    let _ = state.save_targets_on_exit();
    ownership.set_active(false);
    state.conn.destroy_window(state.window).ok();
    state.conn.flush().ok();
}

/// Live X11 clipboard backend owning a private `libxcb` connection on a background `poll(2)`
/// thread (zero idle polling).
pub(in crate::clipboard) struct X11Board {
    tx: mpsc::Sender<Cmd>,
    wake: Arc<StopSignal>,
    done: DoneFlag,
    ownership: Arc<SelectionOwnership>,
    thread: Option<std::thread::JoinHandle<()>>,
}

impl X11Board {
    pub(in crate::clipboard) fn open() -> Option<Self> {
        Self::open_selection(SelectionKind::Clipboard)
    }

    #[cfg(target_os = "linux")]
    pub(in crate::clipboard) fn open_primary() -> Option<Self> {
        Self::open_selection(SelectionKind::Primary)
    }

    fn open_selection(kind: SelectionKind) -> Option<Self> {
        if !x11_display_available(std::env::var_os("DISPLAY").as_deref()) {
            return None;
        }
        let wake = Arc::new(StopSignal::new()?);
        let ownership = Arc::new(SelectionOwnership::default());
        let (tx, rx) = mpsc::channel();
        let (ready_tx, ready_rx) = mpsc::channel();
        let (done_wait, done_signal) = DoneFlag::new();
        let wake_bg = Arc::clone(&wake);
        let ownership_bg = Arc::clone(&ownership);
        let thread_name = match kind {
            SelectionKind::Clipboard => "rune-x11-clip",
            SelectionKind::Primary => "rune-x11-prim",
        };
        let thread = std::thread::Builder::new()
            .name(thread_name.into())
            .spawn(move || {
                let _signal = SignalOnDrop(done_signal);
                let Some(state) = X11State::connect_selection(kind) else {
                    ready_tx.send(false).ok();
                    return;
                };
                ready_tx.send(true).ok();
                run_loop(state, rx, wake_bg, ownership_bg);
            })
            .ok()?;
        if ready_rx.recv_timeout(Duration::from_secs(2)).ok() != Some(true) {
            let _ = join_bounded(thread, &done_wait, THREAD_JOIN_BOUND);
            return None;
        }
        Some(Self { tx, wake, done: done_wait, ownership, thread: Some(thread) })
    }

    #[cfg(target_os = "linux")]
    pub(in crate::clipboard) fn write_primary_text(&mut self, text: String) -> Result<(), String> {
        let offer = ClipboardOffer::new().text(text);
        self.write_primary_offer(&offer)
    }

    #[cfg(target_os = "linux")]
    pub(in crate::clipboard) fn write_primary_offer(&mut self, offer: &ClipboardOffer) -> Result<(), String> {
        self.write_offer(offer, false)
    }

    /// Performs an on-demand X11 `PRIMARY` selection read for `mime` on the caller's thread
    /// without starting a persistent X11 worker thread (used when GNOME's `wl_data_device`
    /// window backend handles `CLIPBOARD` while XWayland still exposes `PRIMARY`).
    pub(in crate::clipboard) fn read_primary_format_once(mime: &str) -> Option<Vec<u8>> {
        Self::read_primary_format_once_with(mime, &ClipboardReadOptions::new()).ok()
    }

    pub(in crate::clipboard) fn read_primary_format_once_with(
        mime: &str,
        opts: &ClipboardReadOptions,
    ) -> Result<Vec<u8>, ClipboardReadError> {
        if opts.is_cancelled() {
            return Err(ClipboardReadError::Cancelled);
        }
        if !x11_display_available(std::env::var_os("DISPLAY").as_deref()) {
            return Err(ClipboardReadError::Unavailable);
        }
        let mut state = X11State::connect().ok_or(ClipboardReadError::Unavailable)?;
        let res = state.read_format_for_with(SelectionKind::Primary, mime, opts);
        state.conn.destroy_window(state.window).ok();
        state.conn.flush().ok();
        res
    }

    /// Performs an on-demand X11 `PRIMARY` selection plain-text read on the caller's thread.
    pub(in crate::clipboard) fn read_primary_text_once() -> Option<String> {
        Self::read_primary_format_once(MIME_TEXT_UTF8).and_then(decode_primary_text)
    }

    fn send(&self, cmd: Cmd) -> bool {
        let ok = self.tx.send(cmd).is_ok();
        if ok {
            self.wake.signal();
        }
        ok
    }

    fn read_kind(&self, kind: SelectionKind, mime: &str) -> Option<Vec<u8>> {
        self.read_kind_with(kind, mime, &ClipboardReadOptions::new()).ok()
    }

    fn read_kind_with(&self, kind: SelectionKind, mime: &str, opts: &ClipboardReadOptions) -> Result<Vec<u8>, ClipboardReadError> {
        if opts.is_cancelled() {
            return Err(ClipboardReadError::Cancelled);
        }
        let (reply, rx) = mpsc::channel();
        if !self.send(Cmd::ReadFormat(Box::new(ReadFormatCmd {
            kind,
            mime: mime.to_owned(),
            options: opts.clone(),
            reply,
        }))) {
            return Err(ClipboardReadError::Failed);
        }
        opts.recv_cancellable(&rx, WIRE_READ_TIMEOUT)
    }

    fn read_target(&self, requested: &str, target: &str, max_bytes: usize) -> Option<Vec<u8>> {
        let (reply, rx) = mpsc::channel();
        if !self.send(Cmd::ReadTarget(Box::new(ReadTargetCmd {
            requested: requested.to_owned(),
            target: target.to_owned(),
            max_bytes,
            reply,
        }))) {
            return None;
        }
        rx.recv_timeout(WIRE_READ_TIMEOUT).ok().flatten()
    }
}

impl Drop for X11Board {
    fn drop(&mut self) {
        let _ = self.send(Cmd::Shutdown);
        if let Some(thread) = self.thread.take() {
            let bound = x11_handoff_join_bound(crate::clipboard::handoff_timeout(), THREAD_JOIN_BOUND);
            let _ = join_bounded(thread, &self.done, bound);
        }
    }
}

impl Backend for X11Board {
    fn write(&mut self, copy: &ClipboardWrite) -> Result<(), String> {
        let offer = if copy.is_secret() {
            ClipboardOffer::new().text(copy.content().text())
        } else {
            ClipboardOffer::from_content(copy.content())
        };
        self.write_offer(&offer, copy.is_secret())
    }

    fn write_offer(&mut self, offer: &ClipboardOffer, secret: bool) -> Result<(), String> {
        let cancelled = Arc::new(AtomicBool::new(false));
        let (reply, rx) = mpsc::channel();
        if !self.send(Cmd::WriteOffer(Box::new(WriteOfferCmd {
            offer: offer.clone(),
            secret,
            cancelled: Arc::clone(&cancelled),
            reply,
        }))) {
            offer.fire_lost();
            return Err("X11 clipboard worker stopped".into());
        }
        x11_wait_write_reply(offer, &cancelled, &rx, READ_TIMEOUT)
    }

    fn text(&mut self) -> Option<Zeroizing<String>> {
        self.read_format(MIME_TEXT_UTF8)
            .and_then(|b| String::from_utf8(b).ok())
            .map(Zeroizing::new)
    }

    fn content(&mut self, all: bool) -> Option<ClipboardContent> {
        let offered = self.available_formats();
        assemble_offered_content(offered, all, |requested, matched| {
            let max_bytes = match requested {
                MIME_HTML => html::MAX_RICH_BYTES,
                MIME_PNG => MAX_IMAGE_BYTES,
                _ => MAX_FORMAT_BYTES,
            };
            self.read_target(requested, matched, max_bytes)
        })
    }

    fn available_formats(&mut self) -> Vec<String> {
        let (reply, rx) = mpsc::channel();
        if !self.send(Cmd::AvailableFormats { reply }) {
            return Vec::new();
        }
        rx.recv_timeout(WIRE_READ_TIMEOUT).unwrap_or_default()
    }

    fn read_format(&mut self, mime: &str) -> Option<Vec<u8>> {
        self.read_kind(SelectionKind::Clipboard, mime)
    }

    fn primary_text(&mut self) -> Option<String> {
        self.read_primary_format(MIME_TEXT_UTF8)
            .and_then(decode_primary_text)
    }

    fn read_format_with(&mut self, mime: &str, opts: &ClipboardReadOptions) -> Result<Vec<u8>, ClipboardReadError> {
        self.read_kind_with(SelectionKind::Clipboard, mime, opts)
    }

    fn read_primary_format(&mut self, mime: &str) -> Option<Vec<u8>> {
        self.read_kind(SelectionKind::Primary, mime)
    }

    fn read_primary_format_with(&mut self, mime: &str, opts: &ClipboardReadOptions) -> Result<Vec<u8>, ClipboardReadError> {
        self.read_kind_with(SelectionKind::Primary, mime, opts)
    }

    fn revision(&self) -> Option<u64> {
        None
    }

    fn clear(&mut self) -> Result<(), String> {
        let (reply, rx) = mpsc::channel();
        if !self.send(Cmd::Clear { reply }) {
            return Err("X11 clipboard worker stopped".into());
        }
        rx.recv_timeout(READ_TIMEOUT).unwrap_or_else(|_| Err("X11 clipboard clear timed out".into()))
    }

    fn clear_if_owned(&mut self) -> Result<bool, String> {
        let (reply, rx) = mpsc::channel();
        if !self.send(Cmd::ClearIfOwned { reply }) {
            return Err("X11 clipboard worker stopped".into());
        }
        rx.recv_timeout(READ_TIMEOUT).unwrap_or_else(|_| Err("X11 clipboard clear timed out".into()))
    }

    fn handles_own_lost_notice(&self) -> bool {
        true
    }

    fn holds_selection(&self) -> bool {
        self.ownership.is_active()
    }

    fn set_ownership_wake(&mut self, wake: Arc<dyn Fn() + Send + Sync>) {
        self.ownership.set_wake(wake);
    }

    fn save_targets(&mut self, timeout: Duration) -> ClipboardHandoffOutcome {
        if timeout.is_zero() {
            return ClipboardHandoffOutcome::Skipped;
        }
        let (reply, rx) = mpsc::channel();
        if !self.send(Cmd::SaveTargets(Box::new(SaveTargetsCmd { timeout, reply }))) {
            return ClipboardHandoffOutcome::Skipped;
        }
        let wait = crate::clipboard::process::clamp_handoff_timeout(timeout)
            .saturating_add(Duration::from_millis(100));
        match rx.recv_timeout(wait) {
            Ok(outcome) => outcome,
            Err(mpsc::RecvTimeoutError::Timeout) => ClipboardHandoffOutcome::TimedOut,
            Err(mpsc::RecvTimeoutError::Disconnected) => ClipboardHandoffOutcome::Skipped,
        }
    }

    fn is_alive(&self) -> bool {
        !self.done.is_done()
    }
}
