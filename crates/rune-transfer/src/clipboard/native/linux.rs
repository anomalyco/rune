//! Native clipboard backend selection and dispatch on Unix desktops.

#[cfg(any(x11, test))]
use std::hash::{BuildHasher, RandomState};
use std::sync::Arc;

use zeroize::Zeroizing;

#[cfg(x11)]
use crate::clipboard::wayland;
use crate::clipboard::wayland::DataControlBoard;
#[cfg(any(x11, test))]
use crate::clipboard::wayland::ExternalSelection;
#[cfg(x11)]
use crate::clipboard::x11::wire::X11Board;
#[cfg(any(x11, test))]
use crate::clipboard::ClipboardImage;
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

/// Attempts to hand off a replacement write from an active XWayland (`X11` / `Arboard`) fallback
/// to GNOME's native `wl_data_device`.
///
/// Writes to `window_device` *before* replacing the fallback so a failed handoff (such as missing
/// input serial or timeout) preserves the prior fallback owner and its active selection.
#[cfg(any(x11, test))]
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

#[cfg(any(x11, test))]
fn hash_image_rgba(keys: &RandomState, width: u32, height: u32, rgba: &[u8]) -> u64 {
    keys.hash_one((width, height, rgba))
}

#[cfg(any(x11, test))]
fn hash_clipboard_image(
    keys: &RandomState,
    image: &ClipboardImage,
    pre_encoded: Option<&(u32, u32, Arc<[u8]>)>,
) -> Option<u64> {
    if let Some((w, h, bytes)) = pre_encoded
        && (*w, *h) == image.size()
        && usize::try_from(*w)
            .ok()
            .and_then(|w| usize::try_from(*h).ok().and_then(|h| w.checked_mul(h)?.checked_mul(4)))
            == Some(bytes.len())
    {
        return Some(hash_image_rgba(keys, *w, *h, bytes));
    }
    #[cfg(feature = "png")]
    {
        let rgba = rune_image::png_rgba8(image.png()).ok()?;
        Some(hash_image_rgba(keys, rgba.width(), rgba.height(), rgba.as_raw()))
    }
    #[cfg(not(feature = "png"))]
    {
        let _ = (keys, image);
        None
    }
}

#[cfg(any(x11, test))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum WrittenKind {
    /// Plain text (including secrets: only a keyed hash is stored, never plaintext).
    Text(u64),
    /// HTML plus its plain-text companion (`arboard` writes both).
    Html { html: u64, text: u64 },
    /// Image dimensions and keyed hash over `(width, height, rgba)` written via
    /// `arboard::Clipboard::set_image`.
    Image { width: u32, height: u32, pixels: Option<u64> },
    /// File-list keyed hash written via `arboard::Set::file_list`.
    Files(u64),
}

#[cfg(any(x11, test))]
impl WrittenKind {
    fn from_write(keys: &RandomState, copy: &ClipboardWrite) -> Self {
        let content = copy.content();
        if copy.is_secret() || !content.is_rich() {
            return Self::Text(keys.hash_one(content.text()));
        }
        if !content.files().is_empty() {
            return Self::Files(keys.hash_one(content.files()));
        }
        if let Some(image) = content.image() {
            let (width, height) = image.size();
            #[cfg(x11)]
            let pre_encoded = copy.encoded_rgba.as_ref();
            #[cfg(not(x11))]
            let pre_encoded = None;
            let pixels = hash_clipboard_image(keys, image, pre_encoded);
            return Self::Image { width, height, pixels };
        }
        if let Some(html) = content.html().filter(|h| !h.is_empty()) {
            return Self::Html {
                html: keys.hash_one(html),
                text: keys.hash_one(content.text()),
            };
        }
        Self::Text(keys.hash_one(content.text()))
    }

    fn matches_text(self, keys: &RandomState, text: Option<&str>) -> bool {
        match self {
            Self::Text(expected) | Self::Html { text: expected, .. } => {
                text.is_some_and(|t| keys.hash_one(t) == expected)
            }
            Self::Image { .. } | Self::Files(_) => text.is_none_or(str::is_empty),
        }
    }

    fn matches_content(
        self,
        keys: &RandomState,
        all: bool,
        content: Option<&ClipboardContent>,
    ) -> bool {
        match self {
            Self::Text(expected) => content.is_some_and(|c| {
                c.html().is_none()
                    && (!all || (c.image().is_none() && c.files().is_empty()))
                    && keys.hash_one(c.text()) == expected
            }),
            Self::Html { html, text } => content.is_some_and(|c| {
                c.html().is_some_and(|h| keys.hash_one(h) == html)
                    && keys.hash_one(c.text()) == text
            }),
            Self::Image { width, height, pixels } => {
                if all {
                    content.is_some_and(|c| {
                        c.text().is_empty()
                            && c.html().is_none()
                            && c.files().is_empty()
                            && c.image().is_some_and(|img| {
                                img.size() == (width, height)
                                    && pixels.is_some_and(|expected| {
                                        hash_clipboard_image(keys, img, None) == Some(expected)
                                    })
                            })
                    })
                } else {
                    content.is_none_or(|c| c.text().is_empty() && c.html().is_none())
                }
            }
            Self::Files(expected) => {
                if all {
                    content.is_some_and(|c| {
                        !c.files().is_empty()
                            && keys.hash_one(c.files()) == expected
                            && c.text().is_empty()
                            && c.html().is_none()
                            && c.image().is_none()
                    })
                } else {
                    content.is_none_or(|c| c.text().is_empty() && c.html().is_none())
                }
            }
        }
    }
}

/// Tracks whether an `arboard` fallback still owns the OS selection, clearing ownership when
/// `clear()` succeeds, a focused Wayland write supersedes it, a read observes foreign content, or
/// a Wayland `wl_data_device.selection` event reports an external takeover or clear.
#[cfg(any(x11, test))]
pub(super) struct ArboardOwnership {
    keys: RandomState,
    owns_selection: bool,
    written: Option<WrittenKind>,
    seen_external_gen: u64,
}

#[cfg(any(x11, test))]
impl ArboardOwnership {
    fn new(external_gen: u64) -> Self {
        Self {
            keys: RandomState::new(),
            owns_selection: false,
            written: None,
            seen_external_gen: external_gen,
        }
    }

    fn owns_selection(&self) -> bool {
        self.owns_selection
    }

    fn record_write(&mut self, copy: &ClipboardWrite, external_gen: u64) {
        self.owns_selection = true;
        self.written = Some(WrittenKind::from_write(&self.keys, copy));
        self.seen_external_gen = external_gen;
    }

    fn record_write_offer(&mut self, offer: &ClipboardOffer, external_gen: u64) {
        self.record_write(&ClipboardWrite::new(offer.to_content()), external_gen);
    }

    fn record_clear(&mut self, clear_result: &Result<(), String>) {
        clear_arboard_ownership(&mut self.owns_selection, clear_result);
        if !self.owns_selection {
            self.written = None;
        }
    }

    fn note_external_write(&mut self) {
        self.owns_selection = false;
        self.written = None;
    }

    fn observe_text(&mut self, text: Option<&str>) {
        if !self.owns_selection {
            return;
        }
        let still_ours = self.written.is_some_and(|w| w.matches_text(&self.keys, text));
        if !still_ours {
            self.owns_selection = false;
            self.written = None;
        }
    }

    fn observe_content(&mut self, all: bool, content: Option<&ClipboardContent>) {
        if !self.owns_selection {
            return;
        }
        let still_ours = self
            .written
            .is_some_and(|w| w.matches_content(&self.keys, all, content));
        if !still_ours {
            self.owns_selection = false;
            self.written = None;
        }
    }

    fn reconcile_external<T>(
        &mut self,
        external: ExternalSelection,
        source: &mut T,
        read_text: impl FnOnce(&mut T) -> Option<Zeroizing<String>>,
        read_content_all: impl FnOnce(&mut T) -> Option<ClipboardContent>,
    ) {
        if !self.owns_selection {
            self.seen_external_gen = external.generation;
            return;
        }
        if external.generation == self.seen_external_gen {
            return;
        }
        self.seen_external_gen = external.generation;
        if !external.has_offer {
            self.owns_selection = false;
            self.written = None;
            return;
        }
        match self.written {
            Some(WrittenKind::Text(_)) => {
                let text = read_text(source);
                self.observe_text(text.as_deref().map(String::as_str));
            }
            Some(WrittenKind::Html { .. } | WrittenKind::Image { .. } | WrittenKind::Files(_)) => {
                let content = read_content_all(source);
                self.observe_content(true, content.as_ref());
            }
            None => {
                self.owns_selection = false;
            }
        }
    }
}

pub(super) enum LinuxBoard {
    Wayland(DataControlBoard),
    #[cfg(x11)]
    X11(X11Board),
    #[cfg(x11)]
    Arboard {
        board: arboard::Clipboard,
        ownership: ArboardOwnership,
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
            SelectedBackend::Arboard(board) => Some(Self::Arboard {
                board,
                ownership: ArboardOwnership::new(wayland::external_selection().generation),
            }),
            #[cfg(not(x11))]
            SelectedBackend::X11(never) | SelectedBackend::Arboard(never) => match never {},
        }
    }
}

impl Backend for LinuxBoard {
    fn write(&mut self, copy: &ClipboardWrite) -> Result<(), String> {
        #[cfg(x11)]
        if matches!(self, Self::X11(_) | Self::Arboard { .. })
            && let Some(res) =
                try_handoff_write(DataControlBoard::window_device, |wl| wl.write(copy))
        {
            let wl = res?;
            *self = Self::Wayland(wl);
            return Ok(());
        }
        match self {
            Self::Wayland(b) => b.write(copy),
            #[cfg(x11)]
            Self::X11(b) => b.write(copy),
            #[cfg(x11)]
            Self::Arboard { board, ownership } => {
                let gen_before = wayland::external_selection().generation;
                let res = board.write(copy);
                if res.is_ok() {
                    ownership.record_write(copy, gen_before);
                }
                res
            }
        }
    }
    fn write_offer(&mut self, offer: &ClipboardOffer, secret: bool) -> Result<(), String> {
        #[cfg(x11)]
        if matches!(self, Self::X11(_) | Self::Arboard { .. })
            && let Some(res) = try_handoff_write(DataControlBoard::window_device, |wl| {
                wl.write_offer(offer, secret)
            })
        {
            let wl = res?;
            *self = Self::Wayland(wl);
            return Ok(());
        }
        match self {
            Self::Wayland(b) => b.write_offer(offer, secret),
            #[cfg(x11)]
            Self::X11(b) => b.write_offer(offer, secret),
            #[cfg(x11)]
            Self::Arboard { board, ownership } => {
                let gen_before = wayland::external_selection().generation;
                let res = board.write_offer(offer, secret);
                if res.is_ok() {
                    ownership.record_write_offer(offer, gen_before);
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
            Self::Arboard { board, ownership } => {
                let res = board.text();
                ownership.observe_text(res.as_deref().map(String::as_str));
                res
            }
        }
    }
    fn content(&mut self, all: bool) -> Option<ClipboardContent> {
        match self {
            Self::Wayland(b) => b.content(all),
            #[cfg(x11)]
            Self::X11(b) => b.content(all),
            #[cfg(x11)]
            Self::Arboard { board, ownership } => {
                let res = board.content(all);
                ownership.observe_content(all, res.as_ref());
                res
            }
        }
    }
    fn available_formats(&mut self) -> Vec<String> {
        match self {
            Self::Wayland(b) => b.available_formats(),
            #[cfg(x11)]
            Self::X11(b) => b.available_formats(),
            #[cfg(x11)]
            Self::Arboard { board, ownership } => {
                let content = board.content(true);
                ownership.observe_content(true, content.as_ref());
                content
                    .map(|c| ClipboardOffer::from_content(&c).format_names())
                    .unwrap_or_default()
            }
        }
    }
    fn read_format(&mut self, mime: &str) -> Option<Vec<u8>> {
        match self {
            Self::Wayland(b) => b.read_format(mime),
            #[cfg(x11)]
            Self::X11(b) => b.read_format(mime),
            #[cfg(x11)]
            Self::Arboard { board, ownership } => {
                let content = board.content(true);
                ownership.observe_content(true, content.as_ref());
                content.and_then(|c| ClipboardOffer::from_content(&c).resolve(mime))
            }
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
            Self::Arboard { board, ownership } => {
                let res = Backend::clear(board);
                ownership.record_clear(&res);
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
    fn note_external_write(&mut self) {
        #[cfg(x11)]
        if let Self::Arboard { ownership, .. } = self {
            ownership.note_external_write();
        }
    }
    fn refresh_ownership(&mut self) {
        #[cfg(x11)]
        if let Self::Arboard { board, ownership } = self {
            ownership.reconcile_external(
                wayland::external_selection(),
                board,
                Backend::text,
                |b| b.content(true),
            );
        }
    }
    fn holds_selection(&self) -> bool {
        match self {
            Self::Wayland(b) => b.holds_selection(),
            #[cfg(x11)]
            Self::X11(b) => b.holds_selection(),
            #[cfg(x11)]
            Self::Arboard { ownership, .. } => ownership.owns_selection(),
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
            Self::Arboard { board, ownership } => fallback_is_alive(
                board.is_alive(),
                ownership.owns_selection(),
                wayland::has_clipboard(),
            ),
        }
    }
}

#[cfg(test)]
#[path = "linux_tests.rs"]
mod tests;
