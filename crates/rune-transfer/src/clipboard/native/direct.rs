//! Synchronous clipboard calls and the focused Wayland write fast path.

use std::sync::mpsc;
use std::time::Duration;

use super::{global_slot, send_request};
#[cfg(all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android"))))]
use super::WORKER;
#[cfg(all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android"))))]
use crate::clipboard::wayland;
use crate::clipboard::{
    ClipboardOffer, ClipboardOfferToken, ClipboardWrite, CopyError, Request, is_valid_mime,
};

const DIRECT_TIMEOUT: Duration = Duration::from_secs(5);

/// Raw [`ClipboardOfferToken`] of the last non-secret offer published directly through a focused
/// Wayland `wl_data_device`, or `0` when none is active.
#[cfg(all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android"))))]
static FOCUSED_OFFER_TOKEN: std::sync::atomic::AtomicU64 =
    std::sync::atomic::AtomicU64::new(0);

#[cfg(all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android"))))]
pub(super) fn reset_focused_offer_token() {
    FOCUSED_OFFER_TOKEN.store(0, std::sync::atomic::Ordering::Release);
}

/// Attempts to write `copy` directly through winit's Wayland `wl_data_device` when focused,
/// avoiding spawning the clipboard worker or opening a second data-control connection.
#[doc(hidden)]
pub fn try_write_wayland_focused(copy: &ClipboardWrite) -> bool {
    #[cfg(all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android"))))]
    {
        if copy.is_secret() || copy.has_pending_image() || copy.has_own_pills() {
            return false;
        }
        let token = copy.offer_token().map_or(0, ClipboardOfferToken::get);
        let offer = match copy.clipboard_offer() {
            Some(offer) => offer.clone(),
            None => ClipboardOffer::from_content(copy.content()),
        };
        let ok = wayland::try_write_focused(&offer, false);
        if ok {
            FOCUSED_OFFER_TOKEN.store(token, std::sync::atomic::Ordering::Release);
        }
        ok
    }
    #[cfg(not(all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android")))))]
    {
        let _ = copy;
        false
    }
}

/// Withdraws a non-secret [`ClipboardOffer`] written via [`try_write_wayland_focused`] if the
/// window's `wl_data_device` still owns it and (when `expected` is `Some`) its token matches.
#[doc(hidden)]
pub fn clear_wayland_focused_offer(expected: Option<ClipboardOfferToken>) {
    #[cfg(all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android"))))]
    {
        use std::sync::atomic::Ordering;
        let matched = match expected {
            None => FOCUSED_OFFER_TOKEN.swap(0, Ordering::AcqRel) != 0,
            Some(token) => FOCUSED_OFFER_TOKEN
                .compare_exchange(token.get(), 0, Ordering::AcqRel, Ordering::Acquire)
                .is_ok(),
        };
        if matched && wayland::owns_clipboard() {
            let (reply, _rx) = mpsc::channel();
            let _ = wayland::send_clipboard(wayland::WaylandClipboardCmd::ClearIfOwned { reply });
        }
    }
    #[cfg(not(all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android")))))]
    let _ = expected;
}

/// The clipboard worker's answer to a synchronous call. Where the display's data device carries
/// or owns the clipboard (`clipboard::wayland`), the UI thread answers the worker, so a call made
/// on it pumps the device while it waits instead of waiting out the timeout.
fn direct_wait<T>(rx: &mpsc::Receiver<T>) -> Result<T, mpsc::RecvTimeoutError> {
    #[cfg(target_os = "macos")]
    {
        crate::clipboard::macos::recv_pumping(rx, DIRECT_TIMEOUT)
    }
    #[cfg(all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android"))))]
    if wayland::has_clipboard() || wayland::owns_clipboard() {
        let until = rune_core::time::now() + DIRECT_TIMEOUT;
        loop {
            match rx.recv_timeout(Duration::from_millis(5)) {
                Err(mpsc::RecvTimeoutError::Timeout) if rune_core::time::now() < until => wayland::pump_clipboard(),
                answer => return answer,
            }
        }
    }
    #[cfg(not(target_os = "macos"))]
    rx.recv_timeout(DIRECT_TIMEOUT)
}

/// Writes every MIME format in `offer` to the OS clipboard in one atomic copy through the shared
/// clipboard worker (or directly on winit's `wl_data_device` when called on the Wayland UI thread
/// with a live input serial). Prefer `Tx::copy_formats` inside UI
/// handlers so the event thread never waits on OS clipboard I/O.
pub fn clipboard_write_formats(offer: ClipboardOffer) -> Result<(), CopyError> {
    clipboard_write_formats_with_token(offer).map(|_| ())
}

/// Like [`clipboard_write_formats`], returning an opaque [`ClipboardOfferToken`] that can later be
/// passed to [`clipboard_clear_offer_if`] or `Tx::clear_clipboard_offer_if` to withdraw only this
/// exact offer.
pub fn clipboard_write_formats_with_token(
    offer: ClipboardOffer,
) -> Result<ClipboardOfferToken, CopyError> {
    if offer.is_empty() {
        offer.fire_lost();
        return Err(CopyError::Failed("clipboard offer is empty".into()));
    }
    let token = ClipboardOfferToken::next();
    #[cfg(all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android"))))]
    if wayland::try_write_focused(&offer, false) {
        FOCUSED_OFFER_TOKEN.store(token.get(), std::sync::atomic::Ordering::Release);
        if let Some(slot) = WORKER.get() {
            slot.note_external_write();
        }
        return Ok(token);
    }
    let (reply, rx) = mpsc::channel();
    if !global_slot().send_write_direct(offer.clone(), token, reply) {
        offer.fire_lost();
        return Err(CopyError::Failed("clipboard worker stopped".into()));
    }
    direct_wait(&rx)
        .unwrap_or_else(|_| {
            offer.fire_lost();
            Err(CopyError::Failed("clipboard write timed out".into()))
        })
        .map(|()| token)
}

/// Withdraws the non-secret [`ClipboardOffer`] identified by `token` only if it is still the
/// active owned clipboard offer. Stale tokens (after a newer in-app copy or an external
/// replacement) do nothing. Prefer `Tx::clear_clipboard_offer_if` inside UI handlers.
pub fn clipboard_clear_offer_if(token: ClipboardOfferToken) {
    clear_wayland_focused_offer(Some(token));
    super::send_if_running(Request::ClearOffer(Some(token)));
}

/// Lists the MIME types currently offered by the OS clipboard through the shared clipboard worker.
/// Prefer `Tx::clipboard_formats` inside UI handlers so the event
/// thread never waits on OS clipboard I/O.
pub fn clipboard_available_formats() -> Vec<String> {
    let (reply, rx) = mpsc::channel();
    if !send_request(Request::FormatsDirect { reply }) {
        return Vec::new();
    }
    direct_wait(&rx).unwrap_or_default()
}

/// Reads the raw bytes for `mime` from the OS clipboard through the shared clipboard worker.
/// Prefer `Tx::read_clipboard_format` inside UI handlers so
/// the event thread never waits on OS clipboard I/O.
pub fn clipboard_read_format(mime: &str) -> Option<Vec<u8>> {
    if !is_valid_mime(mime) {
        return None;
    }
    let (reply, rx) = mpsc::channel();
    if !send_request(Request::ReadFormatDirect { mime: mime.to_owned(), reply }) {
        return None;
    }
    direct_wait(&rx).ok().flatten()
}

/// Reads plain text from the Linux primary selection (`PRIMARY`) through the shared clipboard
/// worker. Returns `None` on platforms without a primary selection (Windows, macOS, Android, iOS).
/// Prefer `Tx::read_primary_selection` inside UI handlers so
/// the event thread never waits on OS clipboard I/O.
pub fn clipboard_read_primary() -> Option<String> {
    #[cfg(target_os = "linux")]
    {
        let (reply, rx) = mpsc::channel();
        if !send_request(Request::ReadPrimaryDirect { reply }) {
            return None;
        }
        direct_wait(&rx).ok().flatten()
    }
    #[cfg(not(target_os = "linux"))]
    {
        None
    }
}

/// Reads raw bytes for `mime` from the Linux primary selection (`PRIMARY`) through the shared
/// clipboard worker. Returns `None` on platforms without a primary selection. Prefer
/// `Tx::read_primary_selection_format` inside UI
/// handlers so the event thread never waits on OS clipboard I/O.
pub fn clipboard_read_primary_format(mime: &str) -> Option<Vec<u8>> {
    if !is_valid_mime(mime) {
        return None;
    }
    #[cfg(target_os = "linux")]
    {
        let (reply, rx) = mpsc::channel();
        if !send_request(Request::ReadPrimaryFormatDirect { mime: mime.to_owned(), reply }) {
            return None;
        }
        direct_wait(&rx).ok().flatten()
    }
    #[cfg(not(target_os = "linux"))]
    {
        None
    }
}

/// Reads plain UTF-8 text from the macOS shared Find pasteboard (`NSPasteboardNameFind`) through
/// the shared clipboard worker. Returns `None` when empty or on non-macOS platforms. Prefer
/// `Tx::read_find` inside UI handlers so the event thread never waits on OS pasteboard I/O.
pub fn clipboard_read_find() -> Option<String> {
    #[cfg(target_os = "macos")]
    {
        let (reply, rx) = mpsc::channel();
        if !send_request(Request::ReadFindDirect { reply }) {
            return None;
        }
        direct_wait(&rx).ok().flatten()
    }
    #[cfg(not(target_os = "macos"))]
    {
        None
    }
}

/// Writes plain UTF-8 text to the macOS shared Find pasteboard (`NSPasteboardNameFind`) through
/// the shared clipboard worker. No-op on non-macOS platforms. Prefer `Tx::copy_find` inside UI
/// handlers.
pub fn clipboard_write_find(text: &str) {
    #[cfg(target_os = "macos")]
    {
        send_request(Request::WriteFind { text: text.to_owned() });
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = text;
    }
}
