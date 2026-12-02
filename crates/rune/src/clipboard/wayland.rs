//! Wayland clipboard backend over `ext_data_control_v1` / `zwlr_data_control_v1` (compiled on
//! all Linux/BSD builds, both default and `wayland_only`), or, on compositors without them
//! (GNOME), over the `wl_data_device` a window holds (`platform::wayland::drop`).

use std::sync::{Arc, mpsc};
use std::time::Duration;

use zeroize::Zeroizing;

mod wire;

use super::html;
use super::offer::{
    ClipboardOffer, MAX_FORMAT_BYTES, MIME_HTML, MIME_PNG, MIME_TEXT_PLAIN, MIME_TEXT_UTF8,
    MIME_URI_LIST, SelectionKind, decode_primary_text, parse_uri_list_paths,
};
use super::{Backend, ClipboardContent, ClipboardImage, ClipboardWrite, MAX_IMAGE_BYTES};
use crate::platform::wayland::drop::{ClipboardCmd, has_clipboard, send_clipboard};
use crate::platform::wayland::pipe::unix::{
    DoneFlag, SignalOnDrop, StopSignal, THREAD_JOIN_BOUND, join_bounded,
};
use wire::{Cmd, READ_TIMEOUT, connect_data_control, run_loop};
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
    thread: Option<std::thread::JoinHandle<()>>,
}

impl DataControlBoard {
    /// The clipboard through the `wl_data_device` a window holds, on compositors without
    /// data-control (GNOME): the UI thread owns and reads the selection for it.
    pub(super) fn window_device() -> Option<Self> {
        has_clipboard().then_some(Self { worker: None })
    }

    /// Asks the window's data device and waits for its answer.
    fn ask<T>(cmd: impl FnOnce(mpsc::Sender<T>) -> ClipboardCmd) -> Option<T> {
        let (reply, rx) = mpsc::channel();
        if !send_clipboard(cmd(reply)) {
            return None;
        }
        rx.recv_timeout(READ_TIMEOUT).ok()
    }

    pub(super) fn open() -> Option<Self> {
        std::env::var_os("WAYLAND_DISPLAY")?;
        let wake = Arc::new(StopSignal::new()?);
        let (tx, rx) = mpsc::channel();
        let (ready_tx, ready_rx) = mpsc::channel();
        let (done_wait, done_signal) = DoneFlag::new();
        let wake_bg = Arc::clone(&wake);
        let thread = std::thread::Builder::new()
            .name("rune-wl-clip".into())
            .spawn(move || {
                let _signal = SignalOnDrop(done_signal);
                let Some((conn, globals, queue, state)) = connect_data_control() else {
                    ready_tx.send(false).ok();
                    return;
                };
                ready_tx.send(true).ok();
                run_loop(conn, globals, queue, state, rx, wake_bg);
            })
            .ok()?;
        if ready_rx.recv_timeout(Duration::from_secs(2)).ok() != Some(true) {
            let _ = join_bounded(thread, &done_wait, THREAD_JOIN_BOUND);
            return None;
        }
        Some(Self { worker: Some(Worker { tx, wake, done: done_wait, thread: Some(thread) }) })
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
            let mime = mime.to_owned();
            return (kind == SelectionKind::Clipboard)
                .then(|| Self::ask(|reply| ClipboardCmd::Read { mime, max_bytes: MAX_FORMAT_BYTES, reply }))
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
        let _ = self.send(Cmd::Shutdown);
        if let Some(worker) = &mut self.worker
            && let Some(thread) = worker.thread.take()
        {
            let _ = join_bounded(thread, &worker.done, THREAD_JOIN_BOUND);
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
        if self.worker.is_none() {
            let owned = offer.clone();
            return Self::ask(|reply| ClipboardCmd::Write { offer: owned, secret, reply }).unwrap_or_else(|| {
                offer.fire_lost();
                Err("Wayland clipboard write timed out".into())
            });
        }
        let (reply, rx) = mpsc::channel();
        if !self.send(Cmd::WriteOffer { offer: offer.clone(), secret, reply }) {
            offer.fire_lost();
            return Err("Wayland clipboard worker stopped".into());
        }
        rx.recv_timeout(READ_TIMEOUT).unwrap_or_else(|_| {
            offer.fire_lost();
            Err("Wayland clipboard write timed out".into())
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
}

/// Primary-selection fallback over `wl-clipboard-rs` when built without the `x11` feature.
#[cfg(wayland_only)]
pub(super) struct Clipboard;

#[cfg(wayland_only)]
impl Clipboard {
    pub(super) fn open() -> Option<Self> {
        wl_clipboard_rs::utils::is_primary_selection_supported().ok().map(|_| Self)
    }

    #[cfg_attr(not(target_os = "linux"), allow(dead_code))]
    pub(super) fn write_primary(&self, text: String) {
        use wl_clipboard_rs::copy::{self, MimeSource, MimeType, Source};
        let mut options = copy::Options::new();
        options.clipboard(copy::ClipboardType::Primary);
        let src = MimeSource { source: Source::Bytes(text.into_bytes().into()), mime_type: MimeType::Text };
        options.copy_multi(vec![src]).ok();
    }

    #[cfg_attr(not(target_os = "linux"), allow(dead_code))]
    pub(super) fn read_primary(&self) -> Option<String> {
        use std::io::Read;
        use wl_clipboard_rs::paste::{self, Seat};
        let (mut pipe, _) = paste::get_contents(paste::ClipboardType::Primary, Seat::Unspecified, paste::MimeType::Text).ok()?;
        let mut bytes = Vec::new();
        pipe.read_to_end(&mut bytes).ok()?;
        String::from_utf8(bytes).ok().filter(|t| !t.is_empty())
    }
}

/// `paths` as a `text/uri-list`: one `file://` URI per line, each byte outside RFC 3986's
/// unreserved set and `/` percent-encoded.
#[cfg_attr(not(test), allow(dead_code))]
pub(super) fn uri_list(paths: &[std::path::PathBuf]) -> String {
    use std::fmt::Write as _;
    use std::os::unix::ffi::OsStrExt as _;
    let mut out = String::new();
    for path in paths {
        let Ok(path) = std::path::absolute(path) else { continue };
        out.push_str("file://");
        for &b in path.as_os_str().as_bytes() {
            if b.is_ascii_alphanumeric() || matches!(b, b'/' | b'-' | b'.' | b'_' | b'~') {
                out.push(b as char);
            } else {
                write!(out, "%{b:02X}").ok();
            }
        }
        out.push_str("\r\n");
    }
    out
}

#[cfg(test)]
#[path = "wayland_tests.rs"]
mod tests;
