//! The OS clipboard: one worker thread over Wayland data-control / X11 / native OS boards, and
//! the per-OS reads and writes.

use super::*;

mod direct;
#[cfg(all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android"))))]
mod linux;

pub use direct::{
    clipboard_available_formats, clipboard_clear_offer_if, clipboard_read_find,
    clipboard_read_format, clipboard_read_primary, clipboard_read_primary_format,
    clipboard_write_find, clipboard_write_formats, clipboard_write_formats_with_token,
};
#[doc(hidden)]
pub use direct::{clear_wayland_focused_offer, try_write_wayland_focused};
#[cfg(all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android"))))]
use direct::reset_focused_offer_token;

/// Host hooks for the Linux primary-selection worker (owned by `rune`).
#[cfg(target_os = "linux")]
#[derive(Clone, Copy)]
pub struct PrimarySelectionHooks {
    pub wake: fn(),
    pub shutdown: fn(),
}

#[cfg(target_os = "linux")]
static PRIMARY_HOOKS: OnceLock<PrimarySelectionHooks> = OnceLock::new();

#[cfg(target_os = "linux")]
#[doc(hidden)]
pub fn register_primary_hooks(hooks: PrimarySelectionHooks) {
    PRIMARY_HOOKS.set(hooks).ok();
}

/// Thin OS primary-selection board used by `rune`'s Linux `rune-primary` worker. Prefers
/// Wayland data-control (`ext_data_control_v1` / `zwlr_data_control_v1`) and falls back to
/// Rune's first-party X11 (`libxcb`) selection worker when the `x11` feature is enabled.
#[cfg(target_os = "linux")]
#[doc(hidden)]
pub struct PrimaryBoard {
    inner: PrimaryBoardInner,
}

#[cfg(target_os = "linux")]
enum PrimaryBoardInner {
    Wayland(super::wayland::Clipboard),
    #[cfg(feature = "x11")]
    X11(super::x11::wire::X11Board),
}

#[cfg(target_os = "linux")]
impl PrimaryBoard {
    pub fn open() -> Option<Self> {
        if let Some(wl) = super::wayland::Clipboard::open() {
            return Some(Self { inner: PrimaryBoardInner::Wayland(wl) });
        }
        #[cfg(feature = "x11")]
        if let Some(x11) = super::x11::wire::X11Board::open_primary() {
            return Some(Self { inner: PrimaryBoardInner::X11(x11) });
        }
        None
    }

    pub fn write(&mut self, text: String) {
        match &mut self.inner {
            PrimaryBoardInner::Wayland(wl) => wl.write_primary(text),
            #[cfg(feature = "x11")]
            PrimaryBoardInner::X11(x11) => {
                x11.write_primary_text(text).ok();
            }
        }
    }

    pub fn write_offer(&mut self, offer: &ClipboardOffer) {
        match &mut self.inner {
            PrimaryBoardInner::Wayland(wl) => wl.write_primary_offer(offer),
            #[cfg(feature = "x11")]
            PrimaryBoardInner::X11(x11) => {
                x11.write_primary_offer(offer).ok();
            }
        }
    }

    pub fn read(&mut self) -> Option<String> {
        match &mut self.inner {
            PrimaryBoardInner::Wayland(wl) => wl.read_primary(),
            #[cfg(feature = "x11")]
            PrimaryBoardInner::X11(x11) => x11.primary_text(),
        }
    }

    pub fn holds_selection(&self) -> bool {
        match &self.inner {
            PrimaryBoardInner::Wayland(wl) => wl.holds_primary(),
            #[cfg(feature = "x11")]
            PrimaryBoardInner::X11(x11) => x11.holds_selection(),
        }
    }

    pub fn set_ownership_wake(&mut self, wake: Arc<dyn Fn() + Send + Sync>) {
        match &mut self.inner {
            PrimaryBoardInner::Wayland(wl) => wl.set_ownership_wake(wake),
            #[cfg(feature = "x11")]
            PrimaryBoardInner::X11(x11) => x11.set_ownership_wake(wake),
        }
    }

    pub fn is_alive(&self) -> bool {
        match &self.inner {
            PrimaryBoardInner::Wayland(wl) => wl.is_alive(),
            #[cfg(feature = "x11")]
            PrimaryBoardInner::X11(x11) => x11.is_alive(),
        }
    }
}

/// Queues a `Request` on the shared native clipboard worker.
#[doc(hidden)]
pub fn send_request(request: Request) -> bool {
    global_slot().send(request)
}

/// Queues a `Request` on the shared native clipboard worker only if it is already running.
#[doc(hidden)]
pub fn send_if_running(request: Request) {
    if let Some(slot) = WORKER.get() {
        slot.send_if_running(request);
    }
}

/// Queues a write on the shared native clipboard worker.
#[doc(hidden)]
pub fn send_write(copy: ClipboardWrite, notify: Option<Notify>) {
    global_slot().send_write(copy, notify, revision());
}

/// Outcome of attempting an iOS main-thread synchronous paste read during UIKit's active
/// user-initiated paste turn.
#[cfg(any(target_os = "ios", test))]
#[doc(hidden)]
pub enum IosSyncPaste {
    /// `UIPasteboard` was read synchronously on the calling thread and needs no worker hop.
    Immediate(Option<ClipboardContent>),
    /// Request was queued on the clipboard worker (either `Request::ReadPrefetched` for
    /// `own_pills` reconciliation or FIFO `Request::Read` behind an in-flight write).
    Queued,
}

/// Attempts an iOS main-thread synchronous paste read so iOS 16+ preserves user-initiated paste
/// authorization (`paste:` responder action / Cmd+V) and suppresses the "Allow Paste" alert.
///
/// Falls back to queuing standard FIFO `Request::Read` whenever writes are in flight; returns
/// `Immediate` when the worker is not running (skipping thread spawn for paste-only sessions);
/// or queues `Request::ReadPrefetched` when the worker is running so `Core` checks `own_pills`
/// without reading `UIPasteboard` off-thread.
#[cfg(target_os = "ios")]
#[doc(hidden)]
pub fn try_read_ios_paste_sync(
    purpose: Purpose,
    reply: mpsc::Sender<Reply>,
    wake: rune_core::Waker,
) -> IosSyncPaste {
    if let Some(slot) = WORKER.get() {
        slot.try_read_sync_with(purpose, reply, wake, ios::read_paste_sync)
    } else {
        let (content, _rev) = ios::read_paste_sync(purpose.forms());
        IosSyncPaste::Immediate(content)
    }
}

/// Notifies the shared clipboard worker that a focused Wayland write ran on winit's connection.
#[cfg(all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android"))))]
#[doc(hidden)]
pub fn note_external_write() {
    if let Some(slot) = WORKER.get() {
        slot.note_external_write();
    }
}

#[cfg(any(test, all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android")))))]
pub(super) use super::worker::SelectionOwnership;
#[cfg(test)]
pub(super) use super::worker::Worker;
pub(super) use super::worker::WorkerSlot;

static WORKER: OnceLock<WorkerSlot> = OnceLock::new();
#[cfg(any(target_os = "macos", target_os = "ios", target_os = "windows", all(unix, not(target_os = "android"))))]
#[doc(hidden)]
pub fn worker_started() -> bool { WORKER.get().is_some_and(WorkerSlot::is_running) }

fn build_global_slot() -> WorkerSlot {
    #[cfg(all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android"))))]
    { WorkerSlot::with_open(linux::LinuxBoard::open, true) }
    #[cfg(target_os = "macos")]
    { WorkerSlot::with_open(MacBoard::open, true) }
    #[cfg(target_os = "windows")]
    { WorkerSlot::with_open(WinBoard::open, true) }
    #[cfg(target_os = "ios")]
    { WorkerSlot::with_open(ios::open, true) }
    #[cfg(target_os = "android")]
    { WorkerSlot::with_open(android::open, true) }
}

fn global_slot() -> &'static WorkerSlot { WORKER.get_or_init(build_global_slot) }


/// Sets the process-wide idle keep-alive for the shared native clipboard worker (`App::clipboard_keep_alive`).
#[doc(hidden)]
pub fn set_keep_alive(keep_alive: Option<Duration>) {
    global_slot().set_keep_alive(keep_alive);
    #[cfg(target_os = "linux")]
    if let Some(h) = PRIMARY_HOOKS.get() { (h.wake)(); }
}

/// Current process-wide idle keep-alive for the shared native clipboard worker.
#[doc(hidden)]
pub fn keep_alive() -> Option<Duration> { WORKER.get().and_then(WorkerSlot::keep_alive) }

/// Called by the shared event-loop exit path, including overlay-only applications.
/// `clipboard::clear_secret_now`: the worker clears the last secret if it still holds the clipboard.
#[cfg(target_os = "windows")]
#[doc(hidden)]
pub fn clear_secret_now() {
    if let Some(slot) = WORKER.get() { slot.send_if_running(Request::Clear(None)); }
}

pub(super) fn save_targets(timeout: Duration) -> ClipboardHandoffOutcome {
    match WORKER.get() {
        Some(slot) => slot.save_targets(timeout),
        None => ClipboardHandoffOutcome::Skipped,
    }
}

#[doc(hidden)]
pub fn shutdown() {
    if let Some(slot) = WORKER.get() { slot.shutdown(); }
    #[cfg(target_os = "linux")]
    if let Some(h) = PRIMARY_HOOKS.get() { (h.shutdown)(); }
}

#[cfg(target_os = "macos")]
struct MacBoard;

#[cfg(target_os = "macos")]
impl MacBoard {
    fn open() -> Option<Self> {
        with_general_pasteboard(|_| ()).map(|()| Self)
    }
}

#[cfg(target_os = "macos")]
impl Backend for MacBoard {
    fn write(&mut self, copy: &ClipboardWrite) -> Result<(), String> {
        let unavailable = || "system pasteboard unavailable".to_string();
        if copy.clear_after.is_none() && copy.content.is_rich() {
            let content = copy.content.clone();
            let tiff = macos::prepare_content_tiff(&content);
            with_general_pasteboard(move |pb| macos::write_prepared(pb, &content, tiff.as_deref()))
                .ok_or_else(unavailable)?
        } else {
            let text = Zeroizing::new(copy.content.text().to_owned());
            let concealed = copy.clear_after.is_some();
            with_general_pasteboard(move |pb| macos::write_text(pb, &text, concealed))
                .ok_or_else(unavailable)?
        }
    }

    fn write_offer(&mut self, offer: &ClipboardOffer, secret: bool) -> Result<(), String> {
        let prepared = macos::prepare_offer(offer);
        with_general_pasteboard(move |pb| macos::write_prepared_offer(pb, &prepared, secret))
            .ok_or_else(|| "system pasteboard unavailable".to_string())?
    }

    fn text(&mut self) -> Option<Zeroizing<String>> {
        with_general_pasteboard(macos::read_text).flatten()
    }

    fn content(&mut self, all: bool) -> Option<ClipboardContent> {
        let raw = with_general_pasteboard(move |pb| macos::read_raw(pb, all))?;
        macos::finish_read(
            raw,
            |next| with_general_pasteboard(move |pb| macos::read_raw_image_from(pb, next)).flatten(),
            || with_general_pasteboard(macos::read_url).unwrap_or((None, None)),
        )
    }

    fn available_formats(&mut self) -> Vec<String> {
        with_general_pasteboard(macos::available_formats).unwrap_or_default()
    }

    fn read_format(&mut self, mime: &str) -> Option<Vec<u8>> {
        let key = mime.to_owned();
        let raw = with_general_pasteboard(move |pb| macos::read_format_raw(pb, &key))?;
        match raw {
            macos::RawFormat::Bytes(bytes) => Some(bytes),
            macos::RawFormat::Image(first) => {
                if let Some(img) = macos::decode_raw_image_chain(Some(first), |next| {
                    with_general_pasteboard(move |pb| macos::read_raw_image_from(pb, next))
                        .flatten()
                }) {
                    return Some(img.png().to_vec());
                }
                let fallback = mime.to_owned();
                with_general_pasteboard(move |pb| macos::read_format_custom(pb, &fallback))
                    .flatten()
            }
            macos::RawFormat::None => None,
        }
    }

    fn find_text(&mut self) -> Option<String> {
        with_find_pasteboard(macos::read_text)
            .flatten()
            .map(|z| z.as_str().to_owned())
            .filter(|s| !s.is_empty())
    }

    fn write_find_text(&mut self, text: &str) {
        let owned = text.to_owned();
        with_find_pasteboard(move |pb| {
            macos::write_text(pb, &owned, false).ok();
        });
    }

    fn revision(&self) -> Option<u64> {
        revision()
    }

    fn clear(&mut self) -> Result<(), String> {
        with_general_pasteboard(macos::clear)
            .ok_or_else(|| "system pasteboard unavailable".to_string())
    }
}

#[cfg(target_os = "windows")]
struct WinBoard;

#[cfg(target_os = "windows")]
impl WinBoard {
    fn open() -> Option<Self> {
        Some(Self)
    }
}

#[cfg(target_os = "windows")]
impl Backend for WinBoard {
    fn write(&mut self, copy: &ClipboardWrite) -> Result<(), String> {
        let content = &copy.content;
        if copy.clear_after.is_none() && content.is_rich() {
            let custom_or_multi = content.custom_types().next().is_some()
                || (!content.files().is_empty()
                    && (!content.text().is_empty()
                        || content.html().is_some()
                        || content.image().is_some()))
                || (content.image().is_some()
                    && (!content.text().is_empty() || content.html().is_some()))
                || content.rtf().is_some()
                || content.url().is_some();
            if custom_or_multi {
                return super::windows::win32::write_offer(
                    &ClipboardOffer::from_content(content),
                    false,
                );
            }
            return match prepare_one_form(copy)? {
                OneForm::Files(files) => super::windows::win32::write_files(files),
                OneForm::Image {
                    png,
                    width,
                    height,
                    rgba,
                } => super::windows::win32::write_image(png, width, height, &rgba),
                OneForm::Html(html, text) => super::windows::win32::write_html(html, text),
                OneForm::Text(text) => super::windows::win32::write_text(text, false),
            };
        }
        super::windows::win32::write_text(content.text(), copy.clear_after.is_some())
    }

    fn write_offer(&mut self, offer: &ClipboardOffer, secret: bool) -> Result<(), String> {
        super::windows::win32::write_offer(offer, secret)
    }

    fn text(&mut self) -> Option<Zeroizing<String>> {
        super::windows::win32::read_text()
    }

    /// Text, HTML, and with `all` an image, files, URL, and advertised MIME formats; RTF
    /// isn't read here. Reads `PNG` verbatim or decodes `CF_DIBV5`/`CF_DIB` directly
    /// (including legacy 1/4/8bpp, RLE8/RLE4, and OS/2 core DIBs).
    fn content(&mut self, all: bool) -> Option<ClipboardContent> {
        let text = self.text();
        let html = super::windows::win32::read_html();
        let image = if all {
            match super::windows::win32::read_image() {
                super::windows::win32::ImageRead::Image(img) => Some(img),
                super::windows::win32::ImageRead::None => None,
            }
        } else {
            None
        };
        let files = if all {
            super::windows::win32::read_files()
        } else {
            Vec::new()
        };
        let url = if all && files.is_empty() {
            super::windows::win32::read_url()
        } else {
            None
        };
        let offered_types = if all {
            super::windows::win32::available_formats()
        } else {
            Vec::new()
        };
        ClipboardContent::from_read_forms(ReadForms {
            text,
            html,
            image,
            files,
            url,
            offered_types,
            ..ReadForms::default()
        })
    }

    fn available_formats(&mut self) -> Vec<String> {
        super::windows::win32::available_formats()
    }

    fn read_format(&mut self, mime: &str) -> Option<Vec<u8>> {
        super::windows::win32::read_format(mime)
    }

    fn revision(&self) -> Option<u64> {
        revision()
    }

    fn clear(&mut self) -> Result<(), String> {
        super::windows::win32::clear()
    }
}

/// Windows single-form write selector: files, else image (`PNG` + `CF_DIBV5`), else HTML beside
/// plain text (`CF_HTML`), else plain text.
///
/// An image write never falls through to plain text when pixel extraction fails: returning an
/// error leaves the existing clipboard contents untouched instead of wiping them with empty text.
#[cfg(target_os = "windows")]
pub(super) enum OneForm<'a> {
    Files(&'a [std::path::PathBuf]),
    Image { png: &'a [u8], width: u32, height: u32, rgba: std::borrow::Cow<'a, [u8]> },
    Html(&'a str, &'a str),
    Text(&'a str),
}

#[cfg(target_os = "windows")]
pub(super) fn prepare_one_form(copy: &ClipboardWrite) -> Result<OneForm<'_>, String> {
    let content = &copy.content;
    if !content.files().is_empty() { return Ok(OneForm::Files(content.files())); }
    if let Some(image) = content.image() {
        let (width, height, rgba) = extract_image_rgba(image, copy.encoded_rgba.as_ref())?;
        return Ok(OneForm::Image { png: image.png(), width, height, rgba });
    }
    match content.html() {
        Some(html) => Ok(OneForm::Html(html, content.text())),
        None => Ok(OneForm::Text(content.text())),
    }
}

/// Returns straight-alpha sRGB RGBA8 for `image`, borrowing the pre-encoded buffer carried by
/// `ClipboardWrite` when it matches so `Tx::copy_image` skips decoding its freshly encoded PNG.
#[cfg(target_os = "windows")]
fn extract_image_rgba<'a>(
    image: &ClipboardImage,
    pre: Option<&'a (u32, u32, Arc<[u8]>)>,
) -> Result<(u32, u32, std::borrow::Cow<'a, [u8]>), String> {
    if let Some((w, h, bytes)) = pre
        && (*w, *h) == image.size()
        && usize::try_from(*w)
            .ok()
            .and_then(|w| usize::try_from(*h).ok().and_then(|h| w.checked_mul(h)?.checked_mul(4)))
            == Some(bytes.len())
    {
        return Ok((*w, *h, std::borrow::Cow::Borrowed(bytes)));
    }
    #[cfg(feature = "png")]
    {
        let rgba = image.to_rgba().ok_or_else(|| "failed to decode clipboard image".to_string())?;
        Ok((rgba.width(), rgba.height(), std::borrow::Cow::Owned(rgba.into_raw())))
    }
    #[cfg(not(feature = "png"))]
    {
        Err("clipboard image decoding requires rune's `png` feature".to_string())
    }
}

/// Runs `f` with the shared system pasteboard inside `macos::with_pasteboard` (main-thread
/// confined while the main loop runs, serialized, and wrapped in an `autoreleasepool`). Returns
/// `None` when this process has no window server session (over ssh to a Mac no one is logged in
/// to), where `+generalPasteboard` returns nil.
#[cfg(target_os = "macos")]
#[allow(unsafe_code)]
pub(super) fn with_general_pasteboard<R: Send + 'static>(
    f: impl FnOnce(&rune_objc::app_kit::NSPasteboard) -> R + Send + 'static,
) -> Option<R> {
    use rune_objc::app_kit::NSPasteboard;
    use rune_objc::{Retained, class, msg_send};
    macos::with_pasteboard(move || {
        // SAFETY: `+[NSPasteboard generalPasteboard]` takes no arguments and returns the shared
        // pasteboard (+0) or nil; `with_pasteboard` confines/serializes access and provides an
        // `autoreleasepool`.
        let raw: *mut NSPasteboard = unsafe { msg_send![class!(NSPasteboard), generalPasteboard] };
        // SAFETY: `raw` is null or a valid `NSPasteboard` instance; retain for the closure.
        let pb = unsafe { Retained::retain_raw(raw) }?;
        Some(f(&pb))
    })
}

/// Runs `f` with the shared macOS Find pasteboard (`NSPasteboardNameFind`) inside
/// `macos::with_pasteboard`, or returns `None` without a window server session.
#[cfg(target_os = "macos")]
#[allow(unsafe_code)]
fn with_find_pasteboard<R: Send + 'static>(
    f: impl FnOnce(&rune_objc::app_kit::NSPasteboard) -> R + Send + 'static,
) -> Option<R> {
    use rune_objc::NSString;
    use rune_objc::app_kit::{NSPasteboard, NSPasteboardNameFind};
    macos::with_pasteboard(move || {
        // SAFETY: `NSPasteboardNameFind` is an immutable AppKit `NSString *` static.
        let name = unsafe { NSString::retain_ptr(NSPasteboardNameFind) }?;
        let pb = NSPasteboard::with_name(&name)?;
        Some(f(&pb))
    })
}

#[allow(unsafe_code)]
pub(super) fn revision() -> Option<u64> {
    #[cfg(target_os = "macos")]
    { return with_general_pasteboard(|pb| pb.change_count() as u64); }
    #[cfg(target_os = "ios")]
    { return ios::revision(); }
    #[cfg(target_os = "windows")]
    // SAFETY: `GetClipboardSequenceNumber` takes no pointers and is safe to call from any thread.
    { return Some(unsafe { rune_win32::Win32::System::DataExchange::GetClipboardSequenceNumber() } as u64); }
    #[cfg(target_os = "android")]
    { return super::android::revision(); }
    #[cfg(all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android"))))]
    { return super::watch::linux_revision(); }
    #[allow(unreachable_code)]
    None
}
