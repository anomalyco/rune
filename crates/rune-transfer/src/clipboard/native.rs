//! The OS clipboard: one worker thread over Wayland data-control / X11 / arboard, and the
//! per-OS reads and writes.

use super::*;

mod direct;
#[cfg(x11)]
mod image;
#[cfg(all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android"))))]
mod linux;

pub use direct::{
    clipboard_available_formats, clipboard_read_format, clipboard_read_primary,
    clipboard_read_primary_format, clipboard_write_formats,
};
#[doc(hidden)]
pub use direct::try_write_wayland_focused;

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

/// Thin OS primary-selection board used by `rune`'s Linux `rune-primary` worker so `rune` does
/// not need direct `arboard` dependencies. Prefers Wayland data-control (`ext_data_control_v1` /
/// `zwlr_data_control_v1`) and falls back to X11 (`arboard`) when the `x11` feature is enabled.
#[cfg(target_os = "linux")]
#[doc(hidden)]
pub struct PrimaryBoard {
    inner: PrimaryBoardInner,
}

#[cfg(target_os = "linux")]
enum PrimaryBoardInner {
    Wayland(super::wayland::Clipboard),
    #[cfg(not(wayland_only))]
    X11 {
        board: arboard::Clipboard,
        owns_selection: bool,
    },
}

#[cfg(target_os = "linux")]
impl PrimaryBoard {
    pub fn open() -> Option<Self> {
        if let Some(wl) = super::wayland::Clipboard::open() {
            return Some(Self { inner: PrimaryBoardInner::Wayland(wl) });
        }
        #[cfg(not(wayland_only))]
        if let Ok(board) = arboard::Clipboard::new() {
            return Some(Self {
                inner: PrimaryBoardInner::X11 {
                    board,
                    owns_selection: false,
                },
            });
        }
        None
    }

    pub fn write(&mut self, text: String) {
        match &mut self.inner {
            PrimaryBoardInner::Wayland(wl) => wl.write_primary(text),
            #[cfg(not(wayland_only))]
            PrimaryBoardInner::X11 { board, owns_selection } => {
                use arboard::{LinuxClipboardKind, SetExtLinux};
                if board.set().clipboard(LinuxClipboardKind::Primary).text(text).is_ok() {
                    *owns_selection = true;
                }
            }
        }
    }

    pub fn read(&mut self) -> Option<String> {
        match &mut self.inner {
            PrimaryBoardInner::Wayland(wl) => wl.read_primary(),
            #[cfg(not(wayland_only))]
            PrimaryBoardInner::X11 { board, .. } => {
                use arboard::{GetExtLinux, LinuxClipboardKind};
                board.get().clipboard(LinuxClipboardKind::Primary).text().ok().filter(|t| !t.is_empty())
            }
        }
    }

    pub fn holds_selection(&self) -> bool {
        match &self.inner {
            PrimaryBoardInner::Wayland(wl) => wl.holds_primary(),
            #[cfg(not(wayland_only))]
            PrimaryBoardInner::X11 { owns_selection, .. } => *owns_selection,
        }
    }

    pub fn set_ownership_wake(&mut self, wake: Arc<dyn Fn() + Send + Sync>) {
        match &mut self.inner {
            PrimaryBoardInner::Wayland(wl) => wl.set_ownership_wake(wake),
            #[cfg(not(wayland_only))]
            PrimaryBoardInner::X11 { .. } => {}
        }
    }

    pub fn is_alive(&self) -> bool {
        match &self.inner {
            PrimaryBoardInner::Wayland(wl) => wl.is_alive(),
            #[cfg(not(wayland_only))]
            PrimaryBoardInner::X11 { .. } => true,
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
#[cfg(any(target_os = "macos", target_os = "windows", all(unix, not(any(target_os = "ios", target_os = "android")))))]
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

#[doc(hidden)]
pub fn shutdown() {
    if let Some(slot) = WORKER.get() { slot.shutdown(); }
    #[cfg(x11)]
    image::shutdown();
    #[cfg(target_os = "linux")]
    if let Some(h) = PRIMARY_HOOKS.get() { (h.shutdown)(); }
}

#[cfg(target_os = "macos")]
struct MacBoard;

#[cfg(target_os = "macos")]
impl MacBoard {
    fn open() -> Option<Self> {
        general_pasteboard().map(|_| Self)
    }
}

#[cfg(target_os = "macos")]
impl Backend for MacBoard {
    fn write(&mut self, copy: &ClipboardWrite) -> Result<(), String> {
        let pb = general_pasteboard().ok_or_else(|| "system pasteboard unavailable".to_string())?;
        if copy.clear_after.is_none() && copy.content.is_rich() {
            macos::write(&pb, &copy.content)
        } else {
            macos::write_text(&pb, copy.content.text(), copy.clear_after.is_some())
        }
    }

    fn write_offer(&mut self, offer: &ClipboardOffer, secret: bool) -> Result<(), String> {
        general_pasteboard()
            .ok_or_else(|| "system pasteboard unavailable".to_string())
            .and_then(|pb| macos::write_offer_secret(&pb, offer, secret))
    }

    fn text(&mut self) -> Option<Zeroizing<String>> {
        general_pasteboard().and_then(|pb| macos::read_text(&pb))
    }

    fn content(&mut self, all: bool) -> Option<ClipboardContent> {
        general_pasteboard().and_then(|pb| macos::read(&pb, all))
    }

    fn available_formats(&mut self) -> Vec<String> {
        general_pasteboard()
            .map(|pb| macos::available_formats(&pb))
            .unwrap_or_default()
    }

    fn read_format(&mut self, mime: &str) -> Option<Vec<u8>> {
        general_pasteboard().and_then(|pb| macos::read_format(&pb, mime))
    }

    fn revision(&self) -> Option<u64> {
        revision()
    }

    fn clear(&mut self) -> Result<(), String> {
        general_pasteboard()
            .ok_or_else(|| "system pasteboard unavailable".to_string())
            .map(|pb| macos::clear(&pb))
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

#[cfg(x11)]
impl Backend for arboard::Clipboard {
    fn write(&mut self, copy: &ClipboardWrite) -> Result<(), String> {
        write(self, copy)
    }

    fn write_offer(&mut self, offer: &ClipboardOffer, _secret: bool) -> Result<(), String> {
        self.write(&ClipboardWrite::new(offer.to_content()))
    }

    fn text(&mut self) -> Option<Zeroizing<String>> {
        self.get_text().ok().map(Zeroizing::new)
    }

    /// Text, HTML, and with `all` an image and files; RTF isn't read here. Reads `image/png` via
    /// Wayland data-control (`ext_data_control_v1` / `zwlr_data_control_v1`) or native X11
    /// (`x11rb`) without `arboard/image-data`.
    fn content(&mut self, all: bool) -> Option<ClipboardContent> {
        let text = self.text();
        let html = self.get().html().ok();
        let image = if all {
            image::read_linux_clipboard_image()
        } else {
            None
        };
        let files = if all {
            self.get().file_list().unwrap_or_default()
        } else {
            Vec::new()
        };
        ClipboardContent::from_read_forms(ReadForms {
            text,
            html,
            image,
            files,
            ..ReadForms::default()
        })
    }

    fn available_formats(&mut self) -> Vec<String> {
        self.content(true)
            .map(|c| ClipboardOffer::from_content(&c).format_names())
            .unwrap_or_default()
    }

    fn read_format(&mut self, mime: &str) -> Option<Vec<u8>> {
        self.content(true)
            .and_then(|c| ClipboardOffer::from_content(&c).resolve(mime))
    }

    fn primary_text(&mut self) -> Option<String> {
        #[cfg(target_os = "linux")]
        {
            use arboard::{GetExtLinux, LinuxClipboardKind};
            self.get()
                .clipboard(LinuxClipboardKind::Primary)
                .text()
                .ok()
                .filter(|t| !t.is_empty())
        }
        #[cfg(not(target_os = "linux"))]
        {
            None
        }
    }

    fn read_primary_format(&mut self, mime: &str) -> Option<Vec<u8>> {
        is_plain_text_mime(mime)
            .then(|| self.primary_text().map(String::into_bytes))
            .flatten()
    }

    fn revision(&self) -> Option<u64> {
        None
    }

    fn clear(&mut self) -> Result<(), String> {
        arboard::Clipboard::clear(self).map_err(|e| e.to_string())
    }
}

#[cfg(x11)]
fn write(cb: &mut arboard::Clipboard, copy: &ClipboardWrite) -> Result<(), String> {
    if copy.clear_after.is_none() && copy.content.is_rich() {
        return write_one_form(cb, copy);
    }
    write_text(cb, copy).map_err(|e| e.to_string())
}

/// Windows and Linux hold one of Rune's forms per write: the files, else the image, else HTML
/// beside the text (CF_HTML, `text/html`), else the text. RTF isn't written.
///
/// An image write never falls through to `set_text` when pixel extraction fails: returning an
/// error leaves the existing clipboard contents untouched instead of wiping them with empty text.
#[cfg(any(target_os = "windows", x11))]
pub(super) enum OneForm<'a> {
    Files(&'a [std::path::PathBuf]),
    Image { png: &'a [u8], width: u32, height: u32, rgba: std::borrow::Cow<'a, [u8]> },
    Html(&'a str, &'a str),
    Text(&'a str),
}

#[cfg(any(target_os = "windows", x11))]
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

#[cfg(x11)]
fn write_one_form(cb: &mut arboard::Clipboard, copy: &ClipboardWrite) -> Result<(), String> {
    let error = |e: arboard::Error| e.to_string();
    match prepare_one_form(copy)? {
        OneForm::Files(files) => cb.set().file_list(files).map_err(error),
        OneForm::Image {
            png,
            width,
            height,
            rgba,
        } => {
            let _ = (width, height, rgba);
            image::write_linux_clipboard_image(png)
        }
        OneForm::Html(html, text) => cb.set().html(html, Some(text)).map_err(error),
        OneForm::Text(text) => cb.set_text(text).map_err(error),
    }
}

/// Returns straight-alpha sRGB RGBA8 for `image`, borrowing the pre-encoded buffer carried by
/// `ClipboardWrite` when it matches so `Tx::copy_image` skips decoding its freshly encoded PNG.
#[cfg(any(target_os = "windows", x11))]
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

#[cfg(x11)]
fn write_text(cb: &mut arboard::Clipboard, copy: &ClipboardWrite) -> Result<(), arboard::Error> {
    let text = copy.content.text();
    if copy.clear_after.is_none() {
        return cb.set_text(text);
    }
    use arboard::SetExtLinux;
    cb.set().exclude_from_history().text(text)
}

/// The system pasteboard, or `None` when this process has no window server session (over ssh
/// to a Mac no one is logged in to), where `+generalPasteboard` returns nil.
#[cfg(target_os = "macos")]
#[allow(unsafe_code)]
pub(super) fn general_pasteboard() -> Option<objc2::rc::Retained<objc2_app_kit::NSPasteboard>> {
    use objc2::ClassType;
    // SAFETY: a class method with no arguments that returns the shared pasteboard or nil.
    unsafe { objc2::msg_send![objc2_app_kit::NSPasteboard::class(), generalPasteboard] }
}

#[allow(unsafe_code)]
pub(super) fn revision() -> Option<u64> {
    #[cfg(target_os = "macos")]
    { return general_pasteboard().map(|pb| pb.changeCount() as u64); }
    #[cfg(target_os = "ios")]
    { return ios::revision(); }
    #[cfg(target_os = "windows")]
    // SAFETY: `GetClipboardSequenceNumber` takes no pointers and is safe to call from any thread.
    { return Some(unsafe { windows_sys::Win32::System::DataExchange::GetClipboardSequenceNumber() } as u64); }
    #[cfg(target_os = "android")]
    { return super::android::revision(); }
    #[cfg(all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android"))))]
    { return super::watch::linux_revision(); }
    #[allow(unreachable_code)]
    None
}
