//! Host clipboard integration over `rune_transfer::clipboard`: wires `RuntimeCore`, `Tx`,
//! Wayland focused `wl_data_device` seat hooks, Linux primary selection, Android JNI bridge, and
//! `wasm32` DOM paste/write events without exposing runtime or seat internals to `rune-transfer`.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Once, mpsc};
#[cfg(not(target_arch = "wasm32"))]
use std::time::Duration;

#[cfg(any(test, feature = "test-hooks", target_arch = "wasm32"))]
#[allow(unused_imports)] use crate::Runtime;
use crate::Waker;
#[cfg(target_os = "linux")]
use rune_core::time::Instant;
#[cfg(target_os = "linux")]
use rune_core::zeroize::Zeroizing;

#[cfg(target_os = "linux")]
#[doc(hidden)] pub mod primary;
#[doc(hidden)] pub use rune_el::clipboard::requests;
#[cfg(any(target_os = "linux", test, feature = "test-hooks"))]
#[doc(hidden)] pub use rune_el::clipboard::tx;
#[doc(hidden)] pub mod watch;
#[cfg(target_arch = "wasm32")]
#[doc(hidden)] pub mod web;

#[cfg(not(target_arch = "wasm32"))]
#[doc(hidden)] pub use rune_transfer::clipboard::Notify;
#[cfg(target_os = "windows")]
#[doc(hidden)] pub use rune_transfer::clipboard::decode_utf16_nul;
pub use rune_transfer::clipboard::{
    ClipboardChange, ClipboardContent, ClipboardHandoffOutcome, ClipboardImage, ClipboardOffer,
    ClipboardOfferToken, ClipboardOwner, ClipboardReadCancel, ClipboardReadError,
    ClipboardReadOptions, ClipboardSubscription, ClipboardWrite, CopyError, CopyImageError,
    DEFAULT_HANDOFF_TIMEOUT, MAX_FORMAT_BYTES, MAX_IMAGE_BYTES, MAX_WEB_FILES, MemoryClipboard,
    SecretCopy, SecretState, WebFile, handoff_timeout, is_valid_mime, sanitize_html, save_targets,
    set_handoff_timeout,
};
#[doc(hidden)] pub use rune_transfer::clipboard::{
    CopyReply, Forms, Purpose, Reply, Request, Route, is_plain_text_mime,
};
#[cfg(any(test, feature = "test-hooks"))]
#[doc(hidden)] pub use rune_transfer::clipboard::valid_image_size;
#[cfg(all(
    unix,
    not(any(target_os = "macos", target_os = "ios", target_os = "android"))
))]
#[doc(hidden)] pub use rune_transfer::clipboard::{
    MIME_PASSWORD_HINT, match_mime, normalize_offered_types,
};
#[allow(unused_imports)]
#[doc(hidden)] pub use rune_transfer::clipboard::{mime, uri_list};
pub use requests::{ClipboardReadKind, ClipboardReadRequest};
pub use watch::{on_changed, on_changed_detail};

#[cfg(target_arch = "wasm32")]
pub use web::{
    clipboard_available_formats, clipboard_clear_offer_if, clipboard_read_find,
    clipboard_read_format, clipboard_read_primary, clipboard_read_primary_format,
    clipboard_write_find, clipboard_write_formats, clipboard_write_formats_with_token,
    set_keep_alive,
};

/// Registers host-owned platform callbacks in `rune-transfer` once.
#[doc(hidden)] pub fn ensure_host_hooks() {
    rune_host::app::ensure_host_hooks();
    #[cfg(any(target_os = "android", target_arch = "wasm32"))]
    rune_host::platform::target_hooks::ensure_registered();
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
    });
}

/// Browser file-handle helper ensuring the host JS bridge is registered before claiming handles.
#[cfg(target_arch = "wasm32")]
#[doc(hidden)] pub mod web_file {
    #[doc(hidden)] pub fn from_event(files: &rune_json::Value) -> Vec<super::WebFile> {
        super::ensure_host_hooks();
        rune_transfer::clipboard::web_file::from_event(files)
    }
}

#[doc(hidden)] pub struct ClipboardHooks {
    #[doc(hidden)] pub flush_memory: fn(&mut crate::runtime::RuntimeCore),
    #[cfg(not(target_arch = "wasm32"))]
    #[doc(hidden)] pub flush_core: fn(&Client, &mut crate::runtime::RuntimeCore),
    #[cfg(not(target_arch = "wasm32"))]
    #[doc(hidden)] pub receive: fn(&Client, &mut crate::runtime::RuntimeCore) -> bool,
}

#[doc(hidden)] pub static CLIPBOARD_HOOK: crate::runtime::hooks::HookSlot<ClipboardHooks> =
    crate::runtime::hooks::HookSlot::new();

#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
#[doc(hidden)] pub fn new_client_impl(
    wake: Waker,
) -> Box<dyn crate::overlay::runtime_hooks::shell_presenters::ClipboardClient> {
    let mut client = Client::default();
    client.connect(wake);
    Box::new(client)
}

#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
#[doc(hidden)] pub fn shutdown_impl() {
    ensure_host_hooks();
    rune_transfer::clipboard::shutdown();
}

/// Registers the OS and memory clipboard hooks on first clipboard API, `text_input`,
/// `El::selectable`, or `El::on_paste*` use.
#[inline]
#[doc(hidden)] pub fn register_clipboard() {
    if CLIPBOARD_HOOK.get().is_some() {
        return;
    }
    register_clipboard_cold();
}

#[cold]
#[inline(never)]
#[doc(hidden)] pub fn register_clipboard_cold() {
    rune_host::app::ensure_host_hooks();
    #[cfg(target_os = "macos")]
    crate::overlay::runtime_hooks::shell_presenters::register_tiff_to_png();
    #[cfg(not(target_arch = "wasm32"))]
    crate::app::shell_hooks::register_clipboard_set_keep_alive(set_keep_alive_impl);
    #[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
    crate::overlay::runtime_hooks::shell_presenters::register_clipboard_host(
        crate::overlay::runtime_hooks::shell_presenters::ClipboardHostHooks {
            new_client: new_client_impl,
            shutdown: shutdown_impl,
            #[cfg(all(
                unix,
                not(any(target_os = "macos", target_os = "ios", target_os = "android"))
            ))]
            ensure_host_hooks,
            #[cfg(target_os = "windows")]
            clear_secret_now: rune_transfer::clipboard::clear_secret_now,
        },
    );
    CLIPBOARD_HOOK.register(ClipboardHooks {
        flush_memory: flush_memory_impl,
        #[cfg(not(target_arch = "wasm32"))]
        flush_core: Client::flush_core_impl,
        #[cfg(not(target_arch = "wasm32"))]
        receive: Client::receive_core_impl,
    });
}

#[cfg(not(target_arch = "wasm32"))]
#[inline(always)]
#[doc(hidden)] pub fn clipboard_hooks() -> Option<&'static ClipboardHooks> {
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
#[doc(hidden)] pub fn clipboard_hook_registered() -> bool {
    CLIPBOARD_HOOK.get().is_some()
        || crate::el::used::clipboard_used()
        || crate::runtime::api::clipboard::memory::is_registered()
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
#[doc(hidden)] pub fn ensure_wayland_ready(include_primary: bool) {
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
    clipboard_write_formats_with_token(offer).map(|_| ())
}

/// Like [`clipboard_write_formats`], returning an opaque [`ClipboardOfferToken`] for conditional
/// withdrawal via [`clipboard_clear_offer_if`] or [`Tx::clear_clipboard_offer_if`](crate::Tx::clear_clipboard_offer_if).
#[cfg(not(target_arch = "wasm32"))]
pub fn clipboard_write_formats_with_token(offer: ClipboardOffer) -> Result<ClipboardOfferToken, CopyError> {
    register_clipboard();
    ensure_host_hooks();
    ensure_wayland_ready(false);
    rune_transfer::clipboard::clipboard_write_formats_with_token(offer)
}

/// Withdraws the non-secret [`ClipboardOffer`] identified by `token` only if it is still the
/// active owned clipboard offer. Prefer [`Tx::clear_clipboard_offer_if`](crate::Tx::clear_clipboard_offer_if) inside UI handlers.
#[cfg(not(target_arch = "wasm32"))]
pub fn clipboard_clear_offer_if(token: ClipboardOfferToken) {
    rune_transfer::clipboard::clipboard_clear_offer_if(token);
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

/// Reads plain UTF-8 text from the macOS shared Find pasteboard (`NSPasteboardNameFind`) through
/// the shared clipboard worker. Returns `None` when empty or on non-macOS platforms. Prefer
/// [`Tx::read_find`](crate::Tx::read_find) inside UI handlers so the event thread never waits on
/// OS pasteboard I/O.
#[cfg(not(target_arch = "wasm32"))]
pub fn clipboard_read_find() -> Option<String> {
    register_clipboard();
    ensure_host_hooks();
    rune_transfer::clipboard::clipboard_read_find()
}

/// Writes plain UTF-8 text to the macOS shared Find pasteboard (`NSPasteboardNameFind`) through
/// the shared clipboard worker. No-op on non-macOS platforms. Prefer
/// [`Tx::copy_find`](crate::Tx::copy_find) inside UI handlers.
#[cfg(not(target_arch = "wasm32"))]
pub fn clipboard_write_find(text: &str) {
    register_clipboard();
    ensure_host_hooks();
    rune_transfer::clipboard::clipboard_write_find(text);
}

#[cfg(not(target_arch = "wasm32"))]
#[doc(hidden)] pub fn set_keep_alive_impl(keep_alive: Option<Duration>) {
    ensure_host_hooks();
    rune_transfer::clipboard::set_keep_alive(keep_alive);
}

/// Sets the process-wide idle keep-alive for the shared native clipboard worker (`App::clipboard_keep_alive`).
#[cfg(not(target_arch = "wasm32"))]
#[doc(hidden)]
pub fn set_keep_alive(keep_alive: Option<Duration>) {
    register_clipboard();
    set_keep_alive_impl(keep_alive);
}

/// Current process-wide idle keep-alive for the shared native clipboard worker.
#[cfg(not(target_arch = "wasm32"))]
#[doc(hidden)]
pub fn keep_alive() -> Option<Duration> {
    rune_transfer::clipboard::keep_alive()
}

#[cfg(all(
    any(test, feature = "test-hooks"),
    unix,
    not(any(target_os = "macos", target_os = "ios", target_os = "android"))
))]
#[doc(hidden)] pub fn native_worker_started() -> bool {
    rune_transfer::clipboard::native_worker_started()
}

#[cfg(any(test, feature = "test-hooks", target_arch = "wasm32"))]
#[doc(hidden)] pub use crate::runtime::api::clipboard::memory::paste_purpose;
#[doc(hidden)] pub use crate::runtime::api::clipboard::memory::paste_queued_purpose;

#[cfg(not(target_arch = "wasm32"))]
#[doc(hidden)] pub struct ClientInner {
    #[doc(hidden)] pub sender: mpsc::Sender<Reply>,
    #[doc(hidden)] pub replies: mpsc::Receiver<Reply>,
    /// A secret copy's state changed on the worker: run a frame so the app's poll sees it.
    #[doc(hidden)] pub changed: Arc<AtomicBool>,
}

#[doc(hidden)] pub struct Client {
    #[cfg(not(target_arch = "wasm32"))]
    #[doc(hidden)] pub inner: std::cell::OnceCell<ClientInner>,
    #[cfg(not(target_arch = "wasm32"))]
    #[doc(hidden)] pub wake: Option<Waker>,
    #[cfg(target_arch = "wasm32")]
    #[doc(hidden)] pub sender: mpsc::Sender<Reply>,
    #[cfg(target_arch = "wasm32")]
    #[doc(hidden)] pub replies: mpsc::Receiver<Reply>,
    #[cfg(target_arch = "wasm32")]
    #[doc(hidden)] pub wake: Waker,
    #[cfg(target_arch = "wasm32")]
    #[doc(hidden)] pub changed: Arc<AtomicBool>,
    /// Monotonic web clipboard write generation for superseding pending async image encodes.
    #[cfg(target_arch = "wasm32")]
    #[doc(hidden)] pub latest_write: std::rc::Rc<std::cell::Cell<u64>>,
    #[cfg(any(test, feature = "test-hooks"))]
    #[doc(hidden)] pub memory: Option<MemoryClipboard>,
}

impl Default for Client {
    fn default() -> Self {
        #[cfg(not(target_arch = "wasm32"))]
        {
            Self {
                inner: std::cell::OnceCell::new(),
                wake: None,
                #[cfg(any(test, feature = "test-hooks"))]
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
                #[cfg(any(test, feature = "test-hooks"))]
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
    #[doc(hidden)] pub fn inner(&self) -> &ClientInner {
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
    #[doc(hidden)] pub fn wake_clone(&self) -> Waker {
        self.wake.clone().unwrap_or_else(|| Arc::new(|| {}))
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[doc(hidden)] pub fn fire_wake(&self) {
        if let Some(wake) = &self.wake {
            wake();
        }
    }

    /// Routes this client's flushes and reads to `clipboard` instead of the OS worker, without
    /// attaching it to the runtime (so `latch_requests` leaves requests queued until `flush_core`).
    #[cfg(any(test, feature = "test-hooks"))]
    #[doc(hidden)] pub fn use_memory(&mut self, clipboard: &MemoryClipboard) {
        register_clipboard();
        self.memory = Some(clipboard.clone());
    }

    #[cfg(any(test, feature = "test-hooks"))]
    #[doc(hidden)] pub fn read_core(&self, rt: &crate::runtime::RuntimeCore) {
        register_clipboard();
        let purpose = paste_purpose(rt, rt.paste_target());
        let mem = rt.memory_clipboard();
        #[cfg(any(test, feature = "test-hooks"))]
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
    #[doc(hidden)] pub fn read_for(&self, purpose: Purpose) {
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
    #[doc(hidden)] pub fn flush_core(&self, rt: &mut crate::runtime::RuntimeCore) {
        if rt.has_memory_clipboard() {
            flush_memory(rt);
            return;
        }
        let Some(h) = clipboard_hooks() else {
            return;
        };
        (h.flush_core)(self, rt);
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[doc(hidden)] pub fn flush_core_impl(&self, rt: &mut crate::runtime::RuntimeCore) {
        if rt.has_memory_clipboard() {
            return flush_memory_impl(rt);
        }
        #[cfg(any(test, feature = "test-hooks"))]
        if let Some(m) = &self.memory {
            return flush_to_memory(rt, m);
        }
        self.flush_native_impl(rt);
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[doc(hidden)] pub fn flush_native_impl(&self, rt: &mut crate::runtime::RuntimeCore) {
        ensure_host_hooks();
        ensure_wayland_ready(true);
        #[cfg(target_os = "linux")]
        self.flush_primary(rt);
        let pending = rt.take_clipboard_requests();
        if pending.clear_secret {
            rune_transfer::clipboard::native::send_if_running(Request::Clear(None));
        }
        pending.clear_offer.for_each(|token| {
            rune_transfer::clipboard::native::clear_wayland_focused_offer(token);
            rune_transfer::clipboard::native::send_if_running(Request::ClearOffer(token));
        });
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
        if let Some(text) = pending.find_copy {
            #[cfg(target_os = "macos")]
            rune_transfer::clipboard::native::send_request(Request::WriteFind { text });
            #[cfg(not(target_os = "macos"))]
            let _ = text;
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
                    let msg = match req.options {
                        Some(options) => Request::ReadFormatWith {
                            id: req.id,
                            mime,
                            options,
                            reply: inner.sender.clone(),
                            wake: self.wake_clone(),
                        },
                        None => Request::ReadFormat {
                            id: req.id,
                            mime,
                            reply: inner.sender.clone(),
                            wake: self.wake_clone(),
                        },
                    };
                    rune_transfer::clipboard::native::send_request(msg);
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
                        let msg = match req.options {
                            Some(options) => Request::ReadPrimaryFormatWith {
                                id: req.id,
                                mime,
                                options,
                                reply: inner.sender.clone(),
                                wake: self.wake_clone(),
                            },
                            None => Request::ReadPrimaryFormat {
                                id: req.id,
                                mime,
                                reply: inner.sender.clone(),
                                wake: self.wake_clone(),
                            },
                        };
                        rune_transfer::clipboard::native::send_request(msg);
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
                #[cfg(target_os = "macos")]
                ClipboardReadKind::Find => {
                    let inner = self.inner();
                    rune_transfer::clipboard::native::send_request(Request::ReadFind {
                        id: req.id,
                        reply: inner.sender.clone(),
                        wake: self.wake_clone(),
                    });
                }
                #[cfg(not(target_os = "macos"))]
                ClipboardReadKind::Find => {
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
                _ => {}
            }
        }
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[inline]
    #[doc(hidden)] pub fn receive_core(&self, rt: &mut crate::runtime::RuntimeCore) -> bool {
        let Some(h) = clipboard_hooks() else {
            return false;
        };
        (h.receive)(self, rt)
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[doc(hidden)] pub fn receive_core_impl(&self, rt: &mut crate::runtime::RuntimeCore) -> bool {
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
    #[doc(hidden)] pub fn receive_core(&self, rt: &mut crate::runtime::RuntimeCore) -> bool {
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

    #[cfg(any(test, feature = "test-hooks"))]
    #[inline]
    fn use_memory(&mut self, clipboard: &MemoryClipboard) { Self::use_memory(self, clipboard); }

    #[cfg(any(test, feature = "test-hooks"))]
    #[inline]
    fn read_core(&self, rt: &crate::runtime::RuntimeCore) { Self::read_core(self, rt); }
}

#[doc(hidden)] pub use crate::runtime::api::clipboard::memory::{
    deliver, flush_impl as flush_memory_impl, flush_to as flush_to_memory,
};

/// Applies a runtime's clipboard requests to its memory clipboard, if it has one. Runs after
/// every frame, so headless runtimes write too.
#[inline]
#[doc(hidden)] pub fn flush_memory(rt: &mut crate::runtime::RuntimeCore) {
    crate::runtime::api::clipboard::memory::flush(rt);
}
