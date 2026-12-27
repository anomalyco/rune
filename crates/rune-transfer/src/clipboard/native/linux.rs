//! Native clipboard backend selection and dispatch on Unix desktops.

use std::sync::Arc;

use rune_core::zeroize::Zeroizing;

#[cfg(feature = "x11")]
use crate::clipboard::wayland;
use crate::clipboard::wayland::DataControlBoard;
#[cfg(feature = "x11")]
use crate::clipboard::x11::wire::X11Board;
use crate::clipboard::{Backend, ClipboardContent, ClipboardOffer, ClipboardWrite};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum SelectedBackend<W, X> {
    DataControl(W),
    WindowDevice(W),
    X11(X),
}

/// Picks the native Linux/BSD clipboard backend in priority order:
/// 1. Wayland data-control (`ext_data_control_v1` / `zwlr_data_control_v1`),
/// 2. Wayland window `wl_data_device` fallback (GNOME without data-control, even when XWayland
///    also sets `DISPLAY`),
/// 3. Native X11 (`X11Board`, `#[cfg(x11)]`).
fn select_backend<W, X>(
    open_data_control: impl FnOnce() -> Option<W>,
    open_window_device: impl FnOnce() -> Option<W>,
    open_x11: impl FnOnce() -> Option<X>,
) -> Option<SelectedBackend<W, X>> {
    if let Some(wl) = open_data_control() {
        return Some(SelectedBackend::DataControl(wl));
    }
    if let Some(wl) = open_window_device() {
        return Some(SelectedBackend::WindowDevice(wl));
    }
    open_x11().map(SelectedBackend::X11)
}

/// Whether a cached X11 fallback backend should stay active in the clipboard worker.
///
/// On GNOME Wayland with XWayland (`WAYLAND_DISPLAY` and `DISPLAY` both set), an early clipboard
/// call before the first window binds `hold_clipboard()` can transiently open `X11`. Once a native
/// Wayland window holds `wl_data_device`, returning `false` lets `WorkerSlot` drop the XWayland
/// fallback and reopen on `DataControlBoard::window_device()` — unless `X11Board` still owns an
/// active selection (`holds_selection == true`), which must keep serving until `SelectionClear` or
/// a replacement write hands off ownership so the user's copied selection is not lost on upgrade.
#[cfg(any(feature = "x11", test))]
fn fallback_is_alive(
    backend_alive: bool,
    holds_selection: bool,
    wayland_window_device_ready: bool,
) -> bool {
    backend_alive && (holds_selection || !wayland_window_device_ready)
}

/// Attempts to hand off a replacement write from an active XWayland (`X11`) fallback to GNOME's
/// native `wl_data_device`.
///
/// Writes to `window_device` *before* replacing the fallback so a failed handoff (such as missing
/// input serial or timeout) preserves the prior fallback owner and its active selection.
#[cfg(any(feature = "x11", test))]
fn try_handoff_write<W>(
    open_window_device: impl FnOnce() -> Option<W>,
    write_window_device: impl FnOnce(&mut W) -> Result<(), String>,
) -> Option<Result<W, String>> {
    let mut wl = open_window_device()?;
    Some(match write_window_device(&mut wl) {
        Ok(()) => Ok(wl),
        Err(err) => Err(err),
    })
}

/// Resolves a Wayland primary-selection read, falling back to an on-demand X11 `PRIMARY` read
/// only when `DataControlBoard` is backed by a window's `wl_data_device` (GNOME, which cannot
/// read `PRIMARY` over `wl_data_device`) and returned `None`.
#[cfg(any(feature = "x11", test))]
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
    #[cfg(feature = "x11")]
    X11(X11Board),
}

impl LinuxBoard {
    pub(super) fn open() -> Option<Self> {
        #[cfg(feature = "x11")]
        let open_x11 = X11Board::open;
        #[cfg(not(feature = "x11"))]
        let open_x11 = || -> Option<std::convert::Infallible> { None };

        match select_backend(
            DataControlBoard::open,
            DataControlBoard::window_device,
            open_x11,
        )? {
            SelectedBackend::DataControl(wl) | SelectedBackend::WindowDevice(wl) => {
                Some(Self::Wayland(wl))
            }
            #[cfg(feature = "x11")]
            SelectedBackend::X11(x) => Some(Self::X11(x)),
            #[cfg(not(feature = "x11"))]
            SelectedBackend::X11(never) => match never {},
        }
    }
}

impl Backend for LinuxBoard {
    fn write(&mut self, copy: &ClipboardWrite) -> Result<(), String> {
        #[cfg(feature = "x11")]
        if matches!(self, Self::X11(_))
            && let Some(res) =
                try_handoff_write(DataControlBoard::window_device, |wl| wl.write(copy))
        {
            let wl = res?;
            *self = Self::Wayland(wl);
            super::reset_focused_offer_token();
            return Ok(());
        }
        let res = match self {
            Self::Wayland(b) => b.write(copy),
            #[cfg(feature = "x11")]
            Self::X11(b) => b.write(copy),
        };
        if res.is_ok() {
            super::reset_focused_offer_token();
        }
        res
    }

    fn write_offer(&mut self, offer: &ClipboardOffer, secret: bool) -> Result<(), String> {
        #[cfg(feature = "x11")]
        if matches!(self, Self::X11(_))
            && let Some(res) = try_handoff_write(DataControlBoard::window_device, |wl| {
                wl.write_offer(offer, secret)
            })
        {
            let wl = res?;
            *self = Self::Wayland(wl);
            super::reset_focused_offer_token();
            return Ok(());
        }
        let res = match self {
            Self::Wayland(b) => b.write_offer(offer, secret),
            #[cfg(feature = "x11")]
            Self::X11(b) => b.write_offer(offer, secret),
        };
        if res.is_ok() {
            super::reset_focused_offer_token();
        }
        res
    }

    fn text(&mut self) -> Option<Zeroizing<String>> {
        match self {
            Self::Wayland(b) => b.text(),
            #[cfg(feature = "x11")]
            Self::X11(b) => b.text(),
        }
    }

    fn content(&mut self, all: bool) -> Option<ClipboardContent> {
        match self {
            Self::Wayland(b) => b.content(all),
            #[cfg(feature = "x11")]
            Self::X11(b) => b.content(all),
        }
    }

    fn available_formats(&mut self) -> Vec<String> {
        match self {
            Self::Wayland(b) => b.available_formats(),
            #[cfg(feature = "x11")]
            Self::X11(b) => b.available_formats(),
        }
    }

    fn read_format(&mut self, mime: &str) -> Option<Vec<u8>> {
        match self {
            Self::Wayland(b) => b.read_format(mime),
            #[cfg(feature = "x11")]
            Self::X11(b) => b.read_format(mime),
        }
    }

    fn read_format_with(&mut self, mime: &str, opts: &crate::clipboard::ClipboardReadOptions) -> Result<Vec<u8>, crate::clipboard::ClipboardReadError> {
        match self {
            Self::Wayland(b) => b.read_format_with(mime, opts),
            #[cfg(feature = "x11")]
            Self::X11(b) => b.read_format_with(mime, opts),
        }
    }

    fn read_primary_format_with(&mut self, mime: &str, opts: &crate::clipboard::ClipboardReadOptions) -> Result<Vec<u8>, crate::clipboard::ClipboardReadError> {
        match self {
            #[cfg(feature = "x11")]
            Self::Wayland(b) => match b.read_primary_format_with(mime, opts) {
                Err(crate::clipboard::ClipboardReadError::Unavailable) if b.is_window_device() => {
                    X11Board::read_primary_format_once_with(mime, opts)
                }
                other => other,
            },
            #[cfg(not(feature = "x11"))]
            Self::Wayland(b) => b.read_primary_format_with(mime, opts),
            #[cfg(feature = "x11")]
            Self::X11(b) => b.read_primary_format_with(mime, opts),
        }
    }

    fn primary_text(&mut self) -> Option<String> {
        match self {
            #[cfg(feature = "x11")]
            Self::Wayland(b) => read_wayland_primary(
                b.is_window_device(),
                || b.primary_text(),
                X11Board::read_primary_text_once,
            ),
            #[cfg(not(feature = "x11"))]
            Self::Wayland(b) => b.primary_text(),
            #[cfg(feature = "x11")]
            Self::X11(b) => b.primary_text(),
        }
    }

    fn read_primary_format(&mut self, mime: &str) -> Option<Vec<u8>> {
        match self {
            #[cfg(feature = "x11")]
            Self::Wayland(b) => read_wayland_primary(
                b.is_window_device(),
                || b.read_primary_format(mime),
                || X11Board::read_primary_format_once(mime),
            ),
            #[cfg(not(feature = "x11"))]
            Self::Wayland(b) => b.read_primary_format(mime),
            #[cfg(feature = "x11")]
            Self::X11(b) => b.read_primary_format(mime),
        }
    }

    fn revision(&self) -> Option<u64> {
        match self {
            Self::Wayland(b) => b.revision(),
            #[cfg(feature = "x11")]
            Self::X11(b) => b.revision(),
        }
    }

    fn clear(&mut self) -> Result<(), String> {
        match self {
            Self::Wayland(b) => b.clear(),
            #[cfg(feature = "x11")]
            Self::X11(b) => b.clear(),
        }
    }

    fn clear_if_owned(&mut self) -> Result<bool, String> {
        match self {
            Self::Wayland(b) => b.clear_if_owned(),
            #[cfg(feature = "x11")]
            Self::X11(b) => b.clear_if_owned(),
        }
    }

    fn handles_own_lost_notice(&self) -> bool {
        match self {
            Self::Wayland(b) => b.handles_own_lost_notice(),
            #[cfg(feature = "x11")]
            Self::X11(b) => b.handles_own_lost_notice(),
        }
    }

    fn holds_selection(&self) -> bool {
        match self {
            Self::Wayland(b) => b.holds_selection(),
            #[cfg(feature = "x11")]
            Self::X11(b) => b.holds_selection(),
        }
    }

    fn set_ownership_wake(&mut self, wake: Arc<dyn Fn() + Send + Sync>) {
        match self {
            Self::Wayland(b) => b.set_ownership_wake(wake),
            #[cfg(feature = "x11")]
            Self::X11(b) => b.set_ownership_wake(wake),
        }
    }

    fn save_targets(&mut self, timeout: std::time::Duration) -> crate::clipboard::ClipboardHandoffOutcome {
        match self {
            Self::Wayland(_) => crate::clipboard::ClipboardHandoffOutcome::Skipped,
            #[cfg(feature = "x11")]
            Self::X11(b) => b.save_targets(timeout),
        }
    }

    fn is_alive(&self) -> bool {
        match self {
            Self::Wayland(b) => b.is_alive(),
            #[cfg(feature = "x11")]
            Self::X11(b) => {
                fallback_is_alive(b.is_alive(), b.holds_selection(), wayland::has_clipboard())
            }
        }
    }
}

#[cfg(test)]
#[path = "linux_tests.rs"]
mod tests;
