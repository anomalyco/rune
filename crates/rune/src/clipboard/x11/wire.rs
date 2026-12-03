//! Live `x11rb` X11 clipboard worker loop and [`X11Board`] backend.

#![allow(unsafe_code)]

use std::os::fd::AsRawFd;
use std::sync::{Arc, mpsc};
use std::time::Duration;

use x11rb::connection::Connection;
use x11rb::protocol::xproto::ConnectionExt as _;
use zeroize::Zeroizing;

use super::protocol::{READ_TIMEOUT, X11State};
use crate::clipboard::html;
use crate::clipboard::offer::{
    ClipboardOffer, MAX_FORMAT_BYTES, MIME_HTML, MIME_PNG, MIME_TEXT_PLAIN, MIME_TEXT_UTF8,
    MIME_URI_LIST, SelectionKind, decode_primary_text, parse_uri_list_paths,
};
use crate::clipboard::{Backend, ClipboardContent, ClipboardImage, ClipboardWrite, MAX_IMAGE_BYTES};
use crate::platform::wayland::pipe::unix::{
    DoneFlag, SignalOnDrop, StopSignal, THREAD_JOIN_BOUND, join_bounded,
};

enum Cmd {
    WriteOffer { offer: ClipboardOffer, secret: bool, reply: mpsc::Sender<Result<(), String>> },
    AvailableFormats { reply: mpsc::Sender<Vec<String>> },
    ReadFormat { kind: SelectionKind, mime: String, max_bytes: usize, reply: mpsc::Sender<Option<Vec<u8>>> },
    Clear { reply: mpsc::Sender<Result<(), String>> },
    Shutdown,
}

fn run_loop(mut state: X11State, rx: mpsc::Receiver<Cmd>, wake: Arc<StopSignal>) {
    let xfd = state.conn.stream().as_raw_fd();
    let wfd = wake.poll_fd();
    loop {
        while let Ok(Some(ev)) = state.conn.poll_for_event() {
            state.handle_event(ev);
        }
        let mut should_exit = false;
        while let Ok(cmd) = rx.try_recv() {
            match cmd {
                Cmd::WriteOffer { offer, secret, reply } => {
                    reply.send(state.write_offer(offer, secret)).ok();
                }
                Cmd::AvailableFormats { reply } => {
                    reply.send(state.available_formats_for(state.atoms.clipboard)).ok();
                }
                Cmd::ReadFormat { kind, mime, max_bytes, reply } => {
                    reply.send(state.read_format_for(kind, &mime, max_bytes)).ok();
                }
                Cmd::Clear { reply } => {
                    reply.send(state.clear()).ok();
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
        state.conn.flush().ok();
        let mut pfds = [
            libc::pollfd { fd: xfd, events: libc::POLLIN, revents: 0 },
            libc::pollfd { fd: wfd, events: libc::POLLIN, revents: 0 },
        ];
        // SAFETY: both descriptors remain open for the lifetime of this loop.
        let ret = unsafe { libc::poll(pfds.as_mut_ptr(), 2, -1) };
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
    state.save_targets_on_exit();
    state.conn.destroy_window(state.window).ok();
    state.conn.flush().ok();
}

/// Live X11 clipboard backend owning a private `x11rb` connection on a background `poll(2)`
/// thread (zero idle polling).
pub(in crate::clipboard) struct X11Board {
    tx: mpsc::Sender<Cmd>,
    wake: Arc<StopSignal>,
    done: DoneFlag,
    thread: Option<std::thread::JoinHandle<()>>,
}

impl X11Board {
    pub(in crate::clipboard) fn open() -> Option<Self> {
        let wake = Arc::new(StopSignal::new()?);
        let (tx, rx) = mpsc::channel();
        let (ready_tx, ready_rx) = mpsc::channel();
        let (done_wait, done_signal) = DoneFlag::new();
        let wake_bg = Arc::clone(&wake);
        let thread = std::thread::Builder::new()
            .name("rune-x11-clip".into())
            .spawn(move || {
                let _signal = SignalOnDrop(done_signal);
                let Some(state) = X11State::connect() else {
                    ready_tx.send(false).ok();
                    return;
                };
                ready_tx.send(true).ok();
                run_loop(state, rx, wake_bg);
            })
            .ok()?;
        if ready_rx.recv_timeout(Duration::from_secs(2)).ok() != Some(true) {
            let _ = join_bounded(thread, &done_wait, THREAD_JOIN_BOUND);
            return None;
        }
        Some(Self { tx, wake, done: done_wait, thread: Some(thread) })
    }

    fn send(&self, cmd: Cmd) -> bool {
        let ok = self.tx.send(cmd).is_ok();
        if ok {
            self.wake.signal();
        }
        ok
    }

    fn read_kind(&self, kind: SelectionKind, mime: &str) -> Option<Vec<u8>> {
        let (reply, rx) = mpsc::channel();
        if !self.send(Cmd::ReadFormat { kind, mime: mime.to_owned(), max_bytes: MAX_FORMAT_BYTES, reply }) {
            return None;
        }
        rx.recv_timeout(READ_TIMEOUT).ok().flatten()
    }
}

impl Drop for X11Board {
    fn drop(&mut self) {
        let _ = self.send(Cmd::Shutdown);
        if let Some(thread) = self.thread.take() {
            let _ = join_bounded(thread, &self.done, THREAD_JOIN_BOUND);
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
        let (reply, rx) = mpsc::channel();
        if !self.send(Cmd::WriteOffer { offer: offer.clone(), secret, reply }) {
            offer.fire_lost();
            return Err("X11 clipboard worker stopped".into());
        }
        rx.recv_timeout(READ_TIMEOUT).unwrap_or_else(|_| {
            offer.fire_lost();
            Err("X11 clipboard write timed out".into())
        })
    }

    fn text(&mut self) -> Option<Zeroizing<String>> {
        self.read_format(MIME_TEXT_UTF8)
            .or_else(|| self.read_format(MIME_TEXT_PLAIN))
            .and_then(|b| String::from_utf8(b).ok())
            .map(Zeroizing::new)
    }

    fn content(&mut self, all: bool) -> Option<ClipboardContent> {
        let offered = self.available_formats();
        let text = self.text();
        let html = self
            .read_format(MIME_HTML)
            .filter(|b| !b.is_empty() && b.len() <= html::MAX_RICH_BYTES)
            .and_then(|b| String::from_utf8(b).ok());
        let image = all
            .then(|| self.read_format(MIME_PNG))
            .flatten()
            .filter(|b| b.len() <= MAX_IMAGE_BYTES)
            .and_then(ClipboardImage::from_png);
        let files = all
            .then(|| self.read_format(MIME_URI_LIST))
            .flatten()
            .map(|b| parse_uri_list_paths(&b))
            .unwrap_or_default();
        if text.is_none() && html.is_none() && image.is_none() && files.is_empty() {
            return None;
        }
        let mut content = ClipboardContent::from(text.unwrap_or_default()).with_files(files);
        if let Some(html) = html {
            content = content.with_html(html);
        }
        if let Some(image) = image {
            content = content.with_image(image);
        }
        if all {
            content = content.with_offered_types(offered);
        }
        Some(content)
    }

    fn available_formats(&mut self) -> Vec<String> {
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
            .or_else(|| self.read_primary_format("UTF8_STRING"))
            .or_else(|| self.read_primary_format(MIME_TEXT_PLAIN))
            .and_then(decode_primary_text)
    }

    fn read_primary_format(&mut self, mime: &str) -> Option<Vec<u8>> {
        self.read_kind(SelectionKind::Primary, mime)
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

    fn handles_own_lost_notice(&self) -> bool {
        true
    }
}
