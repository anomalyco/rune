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
#[path = "linux_tests.rs"]
mod tests;
