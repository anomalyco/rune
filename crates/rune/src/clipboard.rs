//! Host clipboard integration over `rune_transfer::clipboard`: wires `RuntimeCore`, `Tx`,
//! Wayland focused `wl_data_device` seat hooks, Linux primary selection, Android JNI bridge, and
//! `wasm32` DOM paste/write events without exposing runtime or seat internals to `rune-transfer`.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Once, mpsc};
#[cfg(not(target_arch = "wasm32"))]
use std::time::Duration;

#[cfg(any(test, target_arch = "wasm32"))]
use crate::Runtime;
use crate::Waker;
#[cfg(target_os = "linux")]
use rune_core::time::Instant;
#[cfg(target_os = "linux")]
use rune_core::zeroize::Zeroizing;

#[cfg(target_os = "linux")]
mod primary;
pub(crate) use rune_el::clipboard::requests;
#[cfg(any(target_os = "linux", test))]
pub(crate) use rune_el::clipboard::tx;
pub(crate) mod watch;
#[cfg(target_arch = "wasm32")]
mod web;

#[cfg(not(target_arch = "wasm32"))]
pub(crate) use rune_transfer::clipboard::Notify;
#[cfg(target_os = "windows")]
pub(crate) use rune_transfer::clipboard::decode_utf16_nul;
#[cfg(target_os = "macos")]
static TIFF_TO_PNG_HOOK: crate::runtime::hooks::HookSlot<fn(&[u8]) -> Option<ClipboardImage>> =
    crate::runtime::hooks::HookSlot::new();

/// Registers the macOS TIFF-to-PNG transcoder hook on first file-drop target or clipboard use so
/// plain apps without drop targets or clipboard usage dead-strip ImageIO TIFF transcoding.
#[cfg(target_os = "macos")]
#[inline]
pub(crate) fn register_tiff_to_png() {
    if TIFF_TO_PNG_HOOK.get().is_some() {
        return;
    }
    register_tiff_to_png_cold();
}

#[cfg(target_os = "macos")]
#[cold]
#[inline(never)]
fn register_tiff_to_png_cold() {
    TIFF_TO_PNG_HOOK.register(rune_transfer::clipboard::tiff_to_png);
}

#[cfg(target_os = "macos")]
pub(crate) fn tiff_to_png_via_hook(tiff: &[u8]) -> Option<ClipboardImage> {
    if TIFF_TO_PNG_HOOK.get().is_none()
        && (crate::el::used::USED_TIFF_TO_PNG.load(Ordering::Relaxed)
            || crate::el::used::clipboard_used())
    {
        register_tiff_to_png_cold();
    }
    if let Some(&convert) = TIFF_TO_PNG_HOOK.get() {
        convert(tiff)
    } else {
        #[cfg(test)]
        {
            rune_transfer::clipboard::tiff_to_png(tiff)
        }
        #[cfg(not(test))]
        {
            None
        }
    }
}
pub use rune_transfer::clipboard::{
    ClipboardContent, ClipboardImage, ClipboardOffer, ClipboardSubscription, ClipboardWrite,
    CopyError, CopyImageError, MAX_FORMAT_BYTES, MAX_IMAGE_BYTES, MAX_WEB_FILES, MemoryClipboard,
    SecretCopy, SecretState, WebFile, is_valid_mime, sanitize_html,
};
pub(crate) use rune_transfer::clipboard::{
    CopyReply, Forms, Purpose, Reply, Request, Route, is_plain_text_mime,
};
#[cfg(test)]
pub(crate) use rune_transfer::clipboard::valid_image_size;
#[cfg(all(
    unix,
    not(any(target_os = "macos", target_os = "ios", target_os = "android"))
))]
pub(crate) use rune_transfer::clipboard::{
    MIME_PASSWORD_HINT, match_mime, normalize_offered_types,
};
#[allow(unused_imports)]
pub(crate) use rune_transfer::clipboard::{mime, uri_list};
pub use requests::{ClipboardReadKind, ClipboardReadRequest};
pub use watch::on_changed;

#[cfg(target_arch = "wasm32")]
pub use web::{
    clipboard_available_formats, clipboard_read_format, clipboard_read_primary,
    clipboard_read_primary_format, clipboard_write_formats, set_keep_alive,
};

/// Registers host-owned platform callbacks in `rune-transfer` once.
pub(crate) fn ensure_host_hooks() {
    crate::ensure_el_hooks();
    static INIT: Once = Once::new();
    INIT.call_once(|| {
        #[cfg(all(
            unix,
            not(any(target_os = "macos", target_os = "ios", target_os = "android"))
        ))]
        rune_transfer::clipboard::wayland::register_window_device_hooks(
            rune_transfer::clipboard::wayland::WaylandWindowDeviceHooks {
                has_clipboard: crate::platform::wayland::drop::has_clipboard,
                owns_clipboard: crate::platform::wayland::drop::owns_clipboard,
                send_clipboard: crate::platform::wayland::drop::send_clipboard,
                try_write_focused: crate::platform::wayland::drop::try_write_focused,
                pump_clipboard: crate::platform::wayland::drop::pump_clipboard,
            },
        );
        #[cfg(target_os = "linux")]
        rune_transfer::clipboard::native::register_primary_hooks(
            rune_transfer::clipboard::native::PrimarySelectionHooks {
                wake: primary::wake,
                shutdown: primary::shutdown,
            },
        );
        #[cfg(target_os = "android")]
        rune_transfer::clipboard::android::register_hooks(
            rune_transfer::clipboard::android::AndroidClipboardHooks {
                available: crate::platform::android::bridge::clipboard_available,
                write_text: crate::platform::android::bridge::clipboard_write_text,
                write_image: crate::platform::android::bridge::clipboard_write_image,
                write_html: crate::platform::android::bridge::clipboard_write_html,
                read_text: crate::platform::android::bridge::clipboard_read_text,
                read_content: crate::platform::android::bridge::clipboard_read_content,
                revision: crate::platform::android::bridge::clipboard_revision,
                clear: crate::platform::android::bridge::clipboard_clear,
            },
        );
        #[cfg(target_arch = "wasm32")]
        web::register_web_file_ops();
    });
}

/// Browser file-handle helper ensuring the host JS bridge is registered before claiming handles.
#[cfg(target_arch = "wasm32")]
pub(crate) mod web_file {
    pub(crate) fn from_event(files: &rune_json::Value) -> Vec<super::WebFile> {
        super::ensure_host_hooks();
        rune_transfer::clipboard::web_file::from_event(files)
    }
}

struct ClipboardHooks {
    flush_memory: fn(&mut crate::runtime::RuntimeCore),
    #[cfg(not(target_arch = "wasm32"))]
    flush_core: fn(&Client, &mut crate::runtime::RuntimeCore),
    #[cfg(not(target_arch = "wasm32"))]
    receive: fn(&Client, &mut crate::runtime::RuntimeCore) -> bool,
    #[cfg(target_os = "windows")]
    clear_secret_now: fn(),
}

static CLIPBOARD_HOOK: crate::runtime::hooks::HookSlot<ClipboardHooks> =
    crate::runtime::hooks::HookSlot::new();

#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
fn new_client_impl(
    wake: Waker,
) -> Box<dyn crate::overlay::runtime_hooks::shell_presenters::ClipboardClient> {
    let mut client = Client::default();
    client.connect(wake);
    Box::new(client)
}

#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
fn shutdown_impl() {
    ensure_host_hooks();
    rune_transfer::clipboard::shutdown();
}

/// Registers the OS and memory clipboard hooks on first clipboard API, `text_input`,
/// `El::selectable`, or `El::on_paste*` use.
#[inline]
pub(crate) fn register_clipboard() {
    if CLIPBOARD_HOOK.get().is_some() {
        return;
    }
    register_clipboard_cold();
}

#[cold]
#[inline(never)]
fn register_clipboard_cold() {
    crate::ensure_el_hooks();
    #[cfg(target_os = "macos")]
    register_tiff_to_png();
    #[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
    crate::overlay::runtime_hooks::shell_presenters::register_clipboard_host(
        crate::overlay::runtime_hooks::shell_presenters::ClipboardHostHooks {
            new_client: new_client_impl,
            shutdown: shutdown_impl,
        },
    );
    CLIPBOARD_HOOK.register(ClipboardHooks {
        flush_memory: flush_memory_impl,
        #[cfg(not(target_arch = "wasm32"))]
        flush_core: Client::flush_core_impl,
        #[cfg(not(target_arch = "wasm32"))]
        receive: Client::receive_core_impl,
        #[cfg(target_os = "windows")]
        clear_secret_now: rune_transfer::clipboard::clear_secret_now,
    });
}

#[inline(always)]
fn clipboard_hooks() -> Option<&'static ClipboardHooks> {
    if let Some(h) = CLIPBOARD_HOOK.get() {
        return Some(h);
    }
    if crate::el::used::clipboard_used() {
        register_clipboard_cold();
        return CLIPBOARD_HOOK.get();
    }
    None
}

#[inline(always)]
pub(crate) fn clipboard_hook_registered() -> bool {
    CLIPBOARD_HOOK.get().is_some() || crate::el::used::clipboard_used()
}

/// Creates an in-memory clipboard for tests or isolated runtimes.
pub fn memory() -> MemoryClipboard {
    register_clipboard();
    rune_transfer::clipboard::memory()
}

/// The OS clipboard's current change counter, when the platform exposes one without reading
/// the clipboard's contents.
pub fn revision() -> Option<u64> {
    register_clipboard();
    ensure_host_hooks();
    rune_transfer::clipboard::revision()
}

#[cfg(not(target_arch = "wasm32"))]
#[inline]
fn ensure_wayland_ready(include_primary: bool) {
    #[cfg(all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android"))))]
    if let Some(display_ptr) = crate::platform::wayland::teardown::ready_display() {
        if include_primary && crate::runtime::hooks::selection_registered() {
            crate::platform::wayland::primary_selection::wire::ensure_for_display_ptr(display_ptr);
        }
        crate::platform::wayland::drop::ensure_clipboard_for_display_ptr(display_ptr);
    }
    #[cfg(not(all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android")))))]
    let _ = include_primary;
}

/// Writes every MIME format in `offer` to the OS clipboard in one atomic copy through the shared
/// clipboard worker (or directly on winit's `wl_data_device` when called on the Wayland UI thread
/// with a live input serial). Prefer [`Tx::copy_formats`](crate::Tx::copy_formats) inside UI
/// handlers so the event thread never waits on OS clipboard I/O.
#[cfg(not(target_arch = "wasm32"))]
pub fn clipboard_write_formats(offer: ClipboardOffer) -> Result<(), CopyError> {
    register_clipboard();
    ensure_host_hooks();
    ensure_wayland_ready(false);
    rune_transfer::clipboard::clipboard_write_formats(offer)
}

/// Lists the MIME types currently offered by the OS clipboard through the shared clipboard worker.
/// Prefer [`Tx::clipboard_formats`](crate::Tx::clipboard_formats) inside UI handlers so the event
/// thread never waits on OS clipboard I/O.
#[cfg(not(target_arch = "wasm32"))]
pub fn clipboard_available_formats() -> Vec<String> {
    register_clipboard();
    ensure_host_hooks();
    rune_transfer::clipboard::clipboard_available_formats()
}

/// Reads the raw bytes for `mime` from the OS clipboard through the shared clipboard worker.
/// Prefer [`Tx::read_clipboard_format`](crate::Tx::read_clipboard_format) inside UI handlers so
/// the event thread never waits on OS clipboard I/O.
#[cfg(not(target_arch = "wasm32"))]
pub fn clipboard_read_format(mime: &str) -> Option<Vec<u8>> {
    register_clipboard();
    ensure_host_hooks();
    rune_transfer::clipboard::clipboard_read_format(mime)
}

/// Reads plain text from the Linux primary selection (`PRIMARY`) through the shared clipboard
/// worker. Returns `None` on platforms without a primary selection (Windows, macOS, Android, iOS).
/// Prefer [`Tx::read_primary_selection`](crate::Tx::read_primary_selection) inside UI handlers so
/// the event thread never waits on OS clipboard I/O.
#[cfg(not(target_arch = "wasm32"))]
pub fn clipboard_read_primary() -> Option<String> {
    register_clipboard();
    ensure_host_hooks();
    rune_transfer::clipboard::clipboard_read_primary()
}

/// Reads raw bytes for `mime` from the Linux primary selection (`PRIMARY`) through the shared
/// clipboard worker. Returns `None` on platforms without a primary selection. Prefer
/// [`Tx::read_primary_selection_format`](crate::Tx::read_primary_selection_format) inside UI
/// handlers so the event thread never waits on OS clipboard I/O.
#[cfg(not(target_arch = "wasm32"))]
pub fn clipboard_read_primary_format(mime: &str) -> Option<Vec<u8>> {
    register_clipboard();
    ensure_host_hooks();
    rune_transfer::clipboard::clipboard_read_primary_format(mime)
}

/// Sets the process-wide idle keep-alive for the shared native clipboard worker (`App::clipboard_keep_alive`).
#[cfg(not(target_arch = "wasm32"))]
#[doc(hidden)]
pub fn set_keep_alive(keep_alive: Option<Duration>) {
    register_clipboard();
    ensure_host_hooks();
    rune_transfer::clipboard::set_keep_alive(keep_alive);
}

/// Current process-wide idle keep-alive for the shared native clipboard worker.
#[cfg(not(target_arch = "wasm32"))]
#[doc(hidden)]
pub fn keep_alive() -> Option<Duration> {
    rune_transfer::clipboard::keep_alive()
}

/// Wipes the secret Rune copied last, if the clipboard still holds it, from outside any handler
/// (the session locking, `platform::win32::session_lock`). Nothing was copied yet: nothing to do.
#[cfg(target_os = "windows")]
pub(crate) fn clear_secret_now() {
    if let Some(h) = clipboard_hooks() {
        (h.clear_secret_now)();
    }
}

#[cfg(all(
    test,
    unix,
    not(any(target_os = "macos", target_os = "ios", target_os = "android"))
))]
pub(crate) fn native_worker_started() -> bool {
    rune_transfer::clipboard::native_worker_started()
}

#[cfg(any(test, target_arch = "wasm32"))]
fn paste_purpose(rt: &crate::runtime::RuntimeCore, target: Option<String>) -> Purpose {
    let forms = rt.paste_forms(target.as_deref());
    Purpose::Paste(target, forms)
}

fn paste_queued_purpose(
    rt: &crate::runtime::RuntimeCore,
    req: crate::runtime::PasteRequest,
) -> Purpose {
    let forms = rt.paste_forms(req.target.as_deref());
    Purpose::PasteQueued { id: req.id, forms }
}

#[cfg(not(target_arch = "wasm32"))]
struct ClientInner {
    sender: mpsc::Sender<Reply>,
    replies: mpsc::Receiver<Reply>,
    /// A secret copy's state changed on the worker: run a frame so the app's poll sees it.
    changed: Arc<AtomicBool>,
}

pub(crate) struct Client {
    #[cfg(not(target_arch = "wasm32"))]
    inner: std::cell::OnceCell<ClientInner>,
    #[cfg(not(target_arch = "wasm32"))]
    wake: Option<Waker>,
    #[cfg(target_arch = "wasm32")]
    sender: mpsc::Sender<Reply>,
    #[cfg(target_arch = "wasm32")]
    replies: mpsc::Receiver<Reply>,
    #[cfg(target_arch = "wasm32")]
    wake: Waker,
    #[cfg(target_arch = "wasm32")]
    changed: Arc<AtomicBool>,
    /// Monotonic web clipboard write generation for superseding pending async image encodes.
    #[cfg(target_arch = "wasm32")]
    latest_write: std::rc::Rc<std::cell::Cell<u64>>,
    #[cfg(test)]
    memory: Option<MemoryClipboard>,
}

impl Default for Client {
    fn default() -> Self {
        #[cfg(not(target_arch = "wasm32"))]
        {
            Self {
                inner: std::cell::OnceCell::new(),
                wake: None,
                #[cfg(test)]
                memory: None,
            }
        }
        #[cfg(target_arch = "wasm32")]
        {
            let (sender, replies) = mpsc::channel();
            Self {
                sender,
                replies,
                wake: Arc::new(|| {}),
                changed: Arc::default(),
                latest_write: std::rc::Rc::new(std::cell::Cell::new(0)),
                #[cfg(test)]
                memory: None,
            }
        }
    }
}

impl Client {
    pub fn connect(&mut self, wake: Waker) {
        #[cfg(not(target_arch = "wasm32"))]
        {
            self.wake = Some(wake);
        }
        #[cfg(target_arch = "wasm32")]
        {
            self.wake = wake;
        }
    }

    #[cfg(not(target_arch = "wasm32"))]
    fn inner(&self) -> &ClientInner {
        self.inner.get_or_init(|| {
            let (sender, replies) = mpsc::channel();
            ClientInner {
                sender,
                replies,
                changed: Arc::default(),
            }
        })
    }

    #[cfg(not(target_arch = "wasm32"))]
    fn wake_clone(&self) -> Waker {
        self.wake.clone().unwrap_or_else(|| Arc::new(|| {}))
    }

    #[cfg(not(target_arch = "wasm32"))]
    fn fire_wake(&self) {
        if let Some(wake) = &self.wake {
            wake();
        }
    }

    /// Routes this client's flushes and reads to `clipboard` instead of the OS worker, without
    /// attaching it to the runtime (so `latch_requests` leaves requests queued until `flush_core`).
    #[cfg(test)]
    pub(crate) fn use_memory(&mut self, clipboard: &MemoryClipboard) {
        register_clipboard();
        self.memory = Some(clipboard.clone());
    }

    #[cfg(test)]
    pub(crate) fn read_core(&self, rt: &crate::runtime::RuntimeCore) {
        register_clipboard();
        let purpose = paste_purpose(rt, rt.paste_target());
        let mem = rt.memory_clipboard();
        #[cfg(test)]
        let mem = mem.or(self.memory.as_ref());
        if let Some(m) = mem {
            #[cfg(not(target_arch = "wasm32"))]
            let sender = &self.inner().sender;
            #[cfg(target_arch = "wasm32")]
            let sender = &self.sender;
            if let Some(reply) = m.answer(purpose)
                && sender.send(reply).is_ok()
            {
                #[cfg(not(target_arch = "wasm32"))]
                self.fire_wake();
                #[cfg(target_arch = "wasm32")]
                (self.wake)();
            }
            return;
        }
        self.read_for(purpose);
    }

    #[cfg(not(target_arch = "wasm32"))]
    fn read_for(&self, purpose: Purpose) {
        ensure_host_hooks();
        let inner = self.inner();
        rune_transfer::clipboard::native::send_request(Request::Read {
            purpose,
            reply: inner.sender.clone(),
            wake: self.wake_clone(),
        });
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[inline]
    pub(crate) fn flush_core(&self, rt: &mut crate::runtime::RuntimeCore) {
        let Some(h) = clipboard_hooks() else {
            return;
        };
        (h.flush_core)(self, rt);
    }

    #[cfg(not(target_arch = "wasm32"))]
    fn flush_core_impl(&self, rt: &mut crate::runtime::RuntimeCore) {
        if rt.has_memory_clipboard() {
            return flush_memory_impl(rt);
        }
        #[cfg(test)]
        if let Some(m) = &self.memory {
            return flush_to_memory(rt, m);
        }
        self.flush_native_impl(rt);
    }

    #[cfg(not(target_arch = "wasm32"))]
    fn flush_native_impl(&self, rt: &mut crate::runtime::RuntimeCore) {
        ensure_host_hooks();
        ensure_wayland_ready(true);
        #[cfg(target_os = "linux")]
        self.flush_primary(rt);
        let pending = rt.take_clipboard_requests();
        if pending.clear_secret {
            rune_transfer::clipboard::native::send_if_running(Request::Clear(None));
        }
        if let Some(mut copy) = rt.copy_request.take() {
            if rune_transfer::clipboard::native::try_write_wayland_focused(&copy) {
                #[cfg(all(
                    unix,
                    not(any(target_os = "macos", target_os = "ios", target_os = "android"))
                ))]
                rune_transfer::clipboard::native::note_external_write();
                if let Some(id) = copy.copy_image_id()
                    && self
                        .inner()
                        .sender
                        .send(Reply::CopyImage { id, result: Ok(()) })
                        .is_ok()
                {
                    self.fire_wake();
                }
            } else {
                let inner = self.inner();
                let wake = self.wake_clone();
                if let Some(id) = copy.copy_image_id() {
                    copy.attach_copy_reply(CopyReply {
                        id,
                        sender: inner.sender.clone(),
                        wake: wake.clone(),
                    });
                }
                rune_transfer::clipboard::native::send_write(
                    copy,
                    Some(Notify {
                        changed: inner.changed.clone(),
                        wake,
                    }),
                );
            }
        }
        for paste in pending.pastes {
            self.read_for(paste_queued_purpose(rt, paste));
        }
        for req in pending.reads {
            match req.kind {
                ClipboardReadKind::Content => self.read_for(Purpose::Read(req.id)),
                ClipboardReadKind::Formats => {
                    let inner = self.inner();
                    rune_transfer::clipboard::native::send_request(Request::Formats {
                        id: req.id,
                        reply: inner.sender.clone(),
                        wake: self.wake_clone(),
                    });
                }
                ClipboardReadKind::Format { mime } => {
                    let inner = self.inner();
                    rune_transfer::clipboard::native::send_request(Request::ReadFormat {
                        id: req.id,
                        mime,
                        reply: inner.sender.clone(),
                        wake: self.wake_clone(),
                    });
                }
                #[cfg(target_os = "linux")]
                ClipboardReadKind::PrimarySelection => {
                    let inner = self.inner();
                    rune_transfer::clipboard::native::send_request(Request::ReadPrimary {
                        id: req.id,
                        reply: inner.sender.clone(),
                        wake: self.wake_clone(),
                    });
                }
                #[cfg(not(target_os = "linux"))]
                ClipboardReadKind::PrimarySelection => {
                    if self
                        .inner()
                        .sender
                        .send(Reply::PrimaryText {
                            id: req.id,
                            text: None,
                        })
                        .is_ok()
                    {
                        self.fire_wake();
                    }
                }
                #[cfg(target_os = "linux")]
                ClipboardReadKind::PrimarySelectionFormat { mime } => {
                    let inner = self.inner();
                    if !is_valid_mime(&mime) {
                        if inner
                            .sender
                            .send(Reply::FormatData {
                                id: req.id,
                                data: None,
                            })
                            .is_ok()
                        {
                            self.fire_wake();
                        }
                    } else {
                        rune_transfer::clipboard::native::send_request(
                            Request::ReadPrimaryFormat {
                                id: req.id,
                                mime,
                                reply: inner.sender.clone(),
                                wake: self.wake_clone(),
                            },
                        );
                    }
                }
                #[cfg(not(target_os = "linux"))]
                ClipboardReadKind::PrimarySelectionFormat { mime: _ } => {
                    if self
                        .inner()
                        .sender
                        .send(Reply::FormatData {
                            id: req.id,
                            data: None,
                        })
                        .is_ok()
                    {
                        self.fire_wake();
                    }
                }
                _ => {}
            }
        }
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[inline]
    pub(crate) fn receive_core(&self, rt: &mut crate::runtime::RuntimeCore) -> bool {
        let Some(h) = clipboard_hooks() else {
            return false;
        };
        (h.receive)(self, rt)
    }

    #[cfg(not(target_arch = "wasm32"))]
    fn receive_core_impl(&self, rt: &mut crate::runtime::RuntimeCore) -> bool {
        let mut received = false;
        if let Some(inner) = self.inner.get() {
            received |= inner.changed.swap(false, Ordering::SeqCst);
            for reply in inner.replies.try_iter() {
                received |= deliver(rt, reply);
            }
        }
        // The primary selection's text is wanted: the next frame builds it (`serve_primary`).
        #[cfg(target_os = "linux")]
        {
            received |= rt.primary_selection_wanted();
        }
        received
    }

    #[cfg(target_arch = "wasm32")]
    pub(crate) fn receive_core(&self, rt: &mut crate::runtime::RuntimeCore) -> bool {
        let mut received = self.changed.swap(false, Ordering::SeqCst);
        for reply in self.replies.try_iter() {
            received |= deliver(rt, reply);
        }
        received
    }
}

#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
impl crate::overlay::runtime_hooks::shell_presenters::ClipboardClient for Client {
    #[inline]
    fn connect(&mut self, wake: Waker) { Self::connect(self, wake); }

    #[inline]
    fn flush_core(&self, rt: &mut crate::runtime::RuntimeCore) { Self::flush_core(self, rt); }

    #[inline]
    fn receive_core(&self, rt: &mut crate::runtime::RuntimeCore) -> bool { Self::receive_core(self, rt) }

    #[cfg(test)]
    #[inline]
    fn use_memory(&mut self, clipboard: &MemoryClipboard) { Self::use_memory(self, clipboard); }

    #[cfg(test)]
    #[inline]
    fn read_core(&self, rt: &crate::runtime::RuntimeCore) { Self::read_core(self, rt); }
}

fn deliver(rt: &mut crate::runtime::RuntimeCore, reply: Reply) -> bool {
    match reply {
        Reply::Content {
            purpose: Purpose::Paste(target, _),
            content,
        } => {
            rt.paste_result(target, content);
            true
        }
        Reply::Content {
            purpose: Purpose::PasteQueued { id, .. },
            content,
        } => rt.paste_result_queued(id, Some(content)),
        Reply::PasteEmpty { id } => rt.paste_result_queued(id, None),
        Reply::Content {
            purpose: Purpose::Read(id),
            content,
        } => rt.read_result(id, content),
        Reply::PrimaryText { id, text } => rt.primary_read_result(id, text),
        Reply::CopyImage { id, result } => rt.copy_image_result(id, result),
        Reply::Formats { id, formats } => rt.formats_result(id, formats),
        Reply::FormatData { id, data } => rt.format_read_result(id, data),
    }
}

/// Applies a runtime's clipboard requests to its memory clipboard, if it has one. Runs after
/// every frame, so headless runtimes write too.
#[inline]
pub(crate) fn flush_memory(rt: &mut crate::runtime::RuntimeCore) {
    let Some(h) = clipboard_hooks() else {
        return;
    };
    (h.flush_memory)(rt);
}

fn flush_memory_impl(rt: &mut crate::runtime::RuntimeCore) {
    let Some(m) = rt.memory_clipboard().cloned() else {
        return;
    };
    flush_to_memory(rt, &m);
}

fn flush_to_memory(rt: &mut crate::runtime::RuntimeCore, m: &MemoryClipboard) {
    let pending = rt.take_clipboard_requests();
    if pending.clear_secret {
        m.handle(Request::Clear(None));
    }
    if let Some(mut copy) = rt.copy_request.take() {
        copy.bind(Route::Memory(m.clone()));
        let copy_rx = copy.copy_image_id().map(|id| {
            let (tx, rx) = mpsc::channel();
            copy.attach_copy_reply(CopyReply {
                id,
                sender: tx,
                wake: Arc::new(|| {}),
            });
            rx
        });
        m.handle(Request::Write(copy, None));
        if let Some(rx) = copy_rx {
            for reply in rx.try_iter() {
                let _ = deliver(rt, reply);
            }
        }
    }
    for paste in pending.pastes {
        if let Some(reply) = m.answer(paste_queued_purpose(rt, paste)) {
            let _ = deliver(rt, reply);
        }
    }
    for req in pending.reads {
        match req.kind {
            ClipboardReadKind::Content => {
                if let Some(reply) = m.answer(Purpose::Read(req.id)) {
                    let _ = deliver(rt, reply);
                }
            }
            ClipboardReadKind::Formats => {
                let _ = deliver(
                    rt,
                    Reply::Formats {
                        id: req.id,
                        formats: m.available_formats(),
                    },
                );
            }
            ClipboardReadKind::Format { mime } => {
                let _ = deliver(
                    rt,
                    Reply::FormatData {
                        id: req.id,
                        data: m.read_format(&mime),
                    },
                );
            }
            ClipboardReadKind::PrimarySelection => {
                let _ = deliver(
                    rt,
                    Reply::PrimaryText {
                        id: req.id,
                        text: m.primary_text(),
                    },
                );
            }
            ClipboardReadKind::PrimarySelectionFormat { mime } => {
                let _ = deliver(
                    rt,
                    Reply::FormatData {
                        id: req.id,
                        data: m.read_primary_format(&mime),
                    },
                );
            }
            _ => {}
        }
    }
}

#[cfg(test)]
mod offer_tests;
#[cfg(test)]
mod tests;
