//! Public macOS `libxpc` and `libdispatch` transport for the opt-in privileged updater helper.
//!
//! Uses strictly public Apple APIs (`xpc_connection_set_peer_code_signing_requirement`,
//! `xpc_connection_get_euid`, `xpc_connection_get_pid`, `xpc_dictionary_dup_fd`, and standard
//! `libdispatch` / Clang block ABI from `libSystem`). Links zero `AppKit`, `Foundation`,
//! `CoreServices`, or `libobjc`, and calls zero private Apple SPI.

#![allow(unsafe_code)]

use std::ffi::{CStr, CString, c_char, c_int, c_ulong, c_void};
use std::os::fd::{FromRawFd as _, OwnedFd, RawFd};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::ptr::{self, NonNull};
use std::sync::{Arc, mpsc};
use std::time::Duration;

use super::config::{
    MAX_ERROR_LEN, MAX_META_FIELD_LEN, MAX_SIG_B64_LEN, MAX_VERSION_LEN, validate_mac_identifier,
};
use super::protocol::{
    ALLOWED_REPLY_KEYS, Ed25519ArchiveSig, HelperError, HelperErrorCode, HelperStateKind,
    HelperStatus, MAX_DICT_KEYS, PROTOCOL_VERSION, Reply, Request, TOKEN_LEN, TxToken,
    allowed_request_keys,
};

const XPC_CONNECTION_MACH_SERVICE_LISTENER: u64 = 1 << 0;
const XPC_CONNECTION_MACH_SERVICE_PRIVILEGED: u64 = 1 << 1;
const BLOCK_HAS_COPY_DISPOSE: c_int = 1 << 25;
const DISPATCH_TIME_NOW: u64 = 0;
const MAX_OP_LEN: usize = 32;
const MAX_KIND_LEN: usize = 32;
const MAX_CODE_LEN: usize = 64;

#[repr(C)]
struct Opaque([u8; 0]);

#[repr(C)]
struct BlockDescriptor {
    reserved: c_ulong,
    size: c_ulong,
    copy_helper: Option<unsafe extern "C" fn(*mut c_void, *const c_void)>,
    dispose_helper: Option<unsafe extern "C" fn(*mut c_void)>,
}

#[repr(C)]
struct SimpleBlockDescriptor {
    reserved: c_ulong,
    size: c_ulong,
}

struct HandlerBox(Box<dyn Fn(*mut c_void) + Send + Sync + 'static>);

#[repr(C)]
struct XpcHandlerBlock {
    isa: *const Opaque,
    flags: c_int,
    reserved: c_int,
    invoke: unsafe extern "C" fn(*const XpcHandlerBlock, *mut c_void),
    descriptor: *const BlockDescriptor,
    data: *const HandlerBox,
}

unsafe extern "C" fn handler_copy(dst: *mut c_void, src: *const c_void) {
    // SAFETY: `_Block_copy` passes a freshly allocated `dst` and valid `src` `XpcHandlerBlock`
    // whose `data` pointer comes from a live `Arc<HandlerBox>`.
    unsafe {
        let src_b = &*src.cast::<XpcHandlerBlock>();
        let dst_b = &mut *dst.cast::<XpcHandlerBlock>();
        Arc::increment_strong_count(src_b.data);
        dst_b.data = src_b.data;
    }
}

unsafe extern "C" fn handler_dispose(src: *mut c_void) {
    // SAFETY: `_Block_release` calls `dispose_helper` once when a heap block's refcount hits 0,
    // balancing the single `Arc::increment_strong_count` performed in `handler_copy`.
    unsafe {
        let src_b = &*src.cast::<XpcHandlerBlock>();
        Arc::decrement_strong_count(src_b.data);
    }
}

unsafe extern "C" fn handler_invoke(block: *const XpcHandlerBlock, event: *mut c_void) {
    // SAFETY: `block` is a live `XpcHandlerBlock` holding a strong `Arc` ref to `HandlerBox`.
    // `catch_unwind` prevents any Rust panic from unwinding across the C FFI boundary.
    let res = catch_unwind(AssertUnwindSafe(|| unsafe {
        let handler = &*(*block).data;
        (handler.0)(event);
    }));
    drop(res);
}

static HANDLER_DESCRIPTOR: BlockDescriptor = BlockDescriptor {
    reserved: 0,
    size: size_of::<XpcHandlerBlock>() as c_ulong,
    copy_helper: Some(handler_copy),
    dispose_helper: Some(handler_dispose),
};

struct KeyCheckCtx<'a> {
    allowed: &'a [&'static str],
    rejected: Option<String>,
}

#[repr(C)]
struct ApplierBlock {
    isa: *const Opaque,
    flags: c_int,
    reserved: c_int,
    invoke: unsafe extern "C" fn(*const ApplierBlock, *const c_char, *mut c_void) -> bool,
    descriptor: *const SimpleBlockDescriptor,
    ctx: *mut c_void,
}

unsafe extern "C" fn applier_invoke(
    block: *const ApplierBlock,
    key: *const c_char,
    _value: *mut c_void,
) -> bool {
    let res = catch_unwind(AssertUnwindSafe(|| {
        if key.is_null() {
            return false;
        }
        // SAFETY: `xpc_dictionary_apply` runs synchronously while `KeyCheckCtx` is borrowed
        // exclusively on the caller's stack and passes a valid NUL-terminated `key`.
        unsafe {
            let ctx = &mut *(*block).ctx.cast::<KeyCheckCtx<'_>>();
            let Ok(key_str) = CStr::from_ptr(key).to_str() else {
                ctx.rejected = Some("<non-utf8>".to_owned());
                return false;
            };
            if !ctx.allowed.contains(&key_str) {
                ctx.rejected = Some(key_str.chars().take(64).collect());
                return false;
            }
            true
        }
    }));
    res.unwrap_or(false)
}

static APPLIER_DESCRIPTOR: SimpleBlockDescriptor = SimpleBlockDescriptor {
    reserved: 0,
    size: size_of::<ApplierBlock>() as c_ulong,
};

unsafe extern "C" {
    static _NSConcreteStackBlock: Opaque;
    static _xpc_type_connection: Opaque;
    static _xpc_type_dictionary: Opaque;
    static _xpc_type_error: Opaque;
    static _xpc_type_bool: Opaque;
    static _xpc_type_uint64: Opaque;
    static _xpc_type_string: Opaque;
    static _xpc_type_data: Opaque;
    static _xpc_type_fd: Opaque;
    static _xpc_error_connection_interrupted: Opaque;
    static _xpc_error_connection_invalid: Opaque;
    static _xpc_error_peer_code_signing_requirement: Opaque;
    static _dispatch_source_type_timer: Opaque;

    fn xpc_retain(object: *mut c_void) -> *mut c_void;
    fn xpc_release(object: *mut c_void);
    fn xpc_get_type(object: *mut c_void) -> *const Opaque;

    fn xpc_dictionary_create(
        keys: *const *const c_char,
        values: *const *mut c_void,
        count: usize,
    ) -> *mut c_void;
    fn xpc_dictionary_create_reply(original: *mut c_void) -> *mut c_void;
    fn xpc_dictionary_get_count(xdict: *mut c_void) -> usize;
    fn xpc_dictionary_get_value(xdict: *mut c_void, key: *const c_char) -> *mut c_void;
    fn xpc_dictionary_apply(xdict: *mut c_void, applier: *const c_void) -> bool;
    fn xpc_dictionary_set_bool(xdict: *mut c_void, key: *const c_char, value: bool);
    fn xpc_dictionary_set_uint64(xdict: *mut c_void, key: *const c_char, value: u64);
    fn xpc_dictionary_set_string(xdict: *mut c_void, key: *const c_char, value: *const c_char);
    fn xpc_dictionary_set_data(
        xdict: *mut c_void,
        key: *const c_char,
        bytes: *const c_void,
        length: usize,
    );
    fn xpc_dictionary_set_fd(xdict: *mut c_void, key: *const c_char, fd: c_int);
    fn xpc_dictionary_dup_fd(xdict: *mut c_void, key: *const c_char) -> c_int;

    fn xpc_bool_get_value(xbool: *mut c_void) -> bool;
    fn xpc_uint64_get_value(xuint: *mut c_void) -> u64;
    fn xpc_string_get_length(xstring: *mut c_void) -> usize;
    fn xpc_string_get_string_ptr(xstring: *mut c_void) -> *const c_char;
    fn xpc_data_get_length(xdata: *mut c_void) -> usize;
    fn xpc_data_get_bytes_ptr(xdata: *mut c_void) -> *const c_void;

    fn xpc_connection_create_mach_service(
        name: *const c_char,
        targetq: *mut c_void,
        flags: u64,
    ) -> *mut c_void;
    #[cfg(test)]
    fn xpc_connection_create(name: *const c_char, targetq: *mut c_void) -> *mut c_void;
    fn xpc_connection_set_target_queue(connection: *mut c_void, targetq: *mut c_void);
    fn xpc_connection_set_event_handler(connection: *mut c_void, handler: *const c_void);
    fn xpc_connection_set_peer_code_signing_requirement(
        connection: *mut c_void,
        requirement: *const c_char,
    ) -> c_int;
    fn xpc_connection_activate(connection: *mut c_void);
    fn xpc_connection_cancel(connection: *mut c_void);
    fn xpc_connection_send_message(connection: *mut c_void, message: *mut c_void);
    fn xpc_connection_send_message_with_reply(
        connection: *mut c_void,
        message: *mut c_void,
        replyq: *mut c_void,
        handler: *const c_void,
    );
    fn xpc_connection_get_euid(connection: *mut c_void) -> libc::uid_t;
    fn xpc_connection_get_pid(connection: *mut c_void) -> libc::pid_t;

    fn dispatch_queue_create(label: *const c_char, attr: *const c_void) -> *mut c_void;
    fn dispatch_release(object: *mut c_void);
    fn dispatch_resume(object: *mut c_void);
    fn dispatch_set_context(object: *mut c_void, context: *mut c_void);
    fn dispatch_source_create(
        ty: *const Opaque,
        handle: usize,
        mask: c_ulong,
        queue: *mut c_void,
    ) -> *mut c_void;
    fn dispatch_source_set_timer(source: *mut c_void, start: u64, interval: u64, leeway: u64);
    fn dispatch_source_set_event_handler_f(
        source: *mut c_void,
        handler: unsafe extern "C" fn(*mut c_void),
    );
    fn dispatch_main() -> !;
}

fn with_handler_block<R>(
    cb: impl Fn(*mut c_void) + Send + Sync + 'static,
    f: impl FnOnce(*const c_void) -> R,
) -> R {
    let arc = Arc::new(HandlerBox(Box::new(cb)));
    let block = XpcHandlerBlock {
        // SAFETY: `_NSConcreteStackBlock` is a static `libSystem` class descriptor.
        isa: &raw const _NSConcreteStackBlock,
        flags: BLOCK_HAS_COPY_DISPOSE,
        reserved: 0,
        invoke: handler_invoke,
        descriptor: &raw const HANDLER_DESCRIPTOR,
        data: Arc::as_ptr(&arc),
    };
    let out = f((&raw const block).cast::<c_void>());
    drop(arc);
    out
}

/// RAII owner of a retained `xpc_object_t`.
pub struct XpcObject(NonNull<c_void>);

// SAFETY: `libxpc` objects use atomic reference counting and are thread-safe to retain/release/send.
unsafe impl Send for XpcObject {}
// SAFETY: `XpcObject` only exposes operations that `libxpc` documents as thread-safe or scoped.
unsafe impl Sync for XpcObject {}

impl XpcObject {
    /// Takes ownership of a `+1` retained `xpc_object_t`.
    ///
    /// # Safety
    /// `raw` must be null or a valid `+1` retained `xpc_object_t` not owned elsewhere.
    pub unsafe fn from_owned(raw: *mut c_void) -> Option<Self> {
        NonNull::new(raw).map(Self)
    }

    /// Retains a borrowed `+0` `xpc_object_t`.
    ///
    /// # Safety
    /// `raw` must be null or a live `xpc_object_t` for the duration of this call.
    pub unsafe fn retain(raw: *mut c_void) -> Option<Self> {
        if raw.is_null() {
            return None;
        }
        // SAFETY: caller guarantees `raw` is a live `xpc_object_t`.
        NonNull::new(unsafe { xpc_retain(raw) }).map(Self)
    }

    pub fn as_ptr(&self) -> *mut c_void {
        self.0.as_ptr()
    }
}

impl Clone for XpcObject {
    fn clone(&self) -> Self {
        // SAFETY: `self.0` is a live retained `xpc_object_t`.
        unsafe { xpc_retain(self.0.as_ptr()) };
        Self(self.0)
    }
}

impl Drop for XpcObject {
    fn drop(&mut self) {
        // SAFETY: `self.0` holds one owned retain count released exactly once here.
        unsafe { xpc_release(self.0.as_ptr()) };
    }
}

/// RAII owner of a serial `libdispatch` queue.
pub struct DispatchQueue(NonNull<c_void>);

// SAFETY: `dispatch_queue_t` is atomically reference-counted and safe to pass across threads.
unsafe impl Send for DispatchQueue {}
// SAFETY: `dispatch_queue_t` handles concurrent target/submit calls safely.
unsafe impl Sync for DispatchQueue {}

impl DispatchQueue {
    pub fn new_serial(label: &str) -> Result<Self, HelperError> {
        let c_label = CString::new(label)
            .map_err(|_| HelperError::invalid_request("dispatch queue label contains NUL"))?;
        // SAFETY: `c_label` is NUL-terminated; null `attr` creates a serial queue.
        let raw = unsafe { dispatch_queue_create(c_label.as_ptr(), ptr::null()) };
        NonNull::new(raw)
            .map(Self)
            .ok_or_else(|| HelperError::internal("dispatch_queue_create returned null"))
    }

    pub fn as_ptr(&self) -> *mut c_void {
        self.0.as_ptr()
    }
}

impl Drop for DispatchQueue {
    fn drop(&mut self) {
        // SAFETY: `self.0` holds one owned retain count from `dispatch_queue_create`.
        unsafe { dispatch_release(self.0.as_ptr()) };
    }
}

mod codec;
pub use codec::{classify_xpc_error, decode_reply, decode_request, encode_reply, encode_request};
#[cfg(test)]
use codec::set_str;

/// Safely cancels an unactivated `xpc_connection_t` without triggering `libxpc`'s
/// "connection released while suspended / missing event handler" trap.
fn cancel_unactivated(conn: &XpcObject) {
    with_handler_block(|_event| {}, |block| {
        // SAFETY: `conn` is a live unactivated `xpc_connection_t`; `libxpc` copies `block`.
        unsafe { xpc_connection_set_event_handler(conn.as_ptr(), block) };
    });
    // SAFETY: `conn` now has an event handler; cancel before activating so no messages are
    // ever sent or received, then activate so `libxpc` completes cancellation cleanly.
    unsafe {
        xpc_connection_cancel(conn.as_ptr());
        xpc_connection_activate(conn.as_ptr());
    }
}

/// Applies a public code-signing requirement to an unactivated XPC connection.
pub fn set_peer_requirement(conn: &XpcObject, requirement: &str) -> Result<(), HelperError> {
    if requirement.is_empty() {
        return Err(HelperError::invalid_request(
            "XPC peer code-signing requirement must not be empty",
        ));
    }
    let c_req = CString::new(requirement)
        .map_err(|_| HelperError::invalid_request("peer requirement contains NUL"))?;
    // SAFETY: `conn` is a live, unactivated `xpc_connection_t`; `c_req` is NUL-terminated and
    // copied by `libxpc` before returning.
    let rc = unsafe { xpc_connection_set_peer_code_signing_requirement(conn.as_ptr(), c_req.as_ptr()) };
    if rc != 0 {
        return Err(HelperError::unauthorized(format!(
            "xpc_connection_set_peer_code_signing_requirement failed (errno {rc})"
        )));
    }
    Ok(())
}

/// Authenticated, timeout-bounded XPC client connected to the privileged `LaunchDaemon`.
pub struct XpcClient {
    conn: XpcObject,
    queue: DispatchQueue,
    prepare_timeout: Duration,
    control_timeout: Duration,
}

impl XpcClient {
    /// Connects to a privileged Mach service, setting `peer_requirement` before activation.
    pub fn connect(
        service_name: &str,
        peer_requirement: &str,
        prepare_timeout: Duration,
        control_timeout: Duration,
    ) -> Result<Self, HelperError> {
        validate_mac_identifier(service_name).map_err(HelperError::invalid_request)?;
        if prepare_timeout.is_zero() || control_timeout.is_zero() {
            return Err(HelperError::invalid_request("XPC timeouts must be non-zero"));
        }
        let c_name = CString::new(service_name)
            .map_err(|_| HelperError::invalid_request("service name contains NUL"))?;
        let queue = DispatchQueue::new_serial("dev.rune.update.xpc-client")?;
        // SAFETY: `c_name` is NUL-terminated; `queue` is a live serial dispatch queue.
        let conn = unsafe {
            XpcObject::from_owned(xpc_connection_create_mach_service(
                c_name.as_ptr(),
                queue.as_ptr(),
                XPC_CONNECTION_MACH_SERVICE_PRIVILEGED,
            ))
        }
        .ok_or_else(|| HelperError::internal("xpc_connection_create_mach_service returned null"))?;
        if let Err(err) = set_peer_requirement(&conn, peer_requirement) {
            cancel_unactivated(&conn);
            return Err(err);
        }
        with_handler_block(|_event| {}, |block| {
            // SAFETY: `conn` is a live unactivated connection; `libxpc` copies `block`.
            unsafe { xpc_connection_set_event_handler(conn.as_ptr(), block) };
        });
        // SAFETY: `conn` has its peer requirement and event handler installed.
        unsafe { xpc_connection_activate(conn.as_ptr()) };
        Ok(Self {
            conn,
            queue,
            prepare_timeout,
            control_timeout,
        })
    }

    /// Sends a request and waits at most `timeout` for a validated reply.
    pub fn send(
        &self,
        req: &Request,
        archive_fd: Option<RawFd>,
        timeout: Duration,
    ) -> Result<Reply, HelperError> {
        let msg = encode_request(req, archive_fd)?;
        let (tx, rx) = mpsc::sync_channel::<Result<Reply, HelperError>>(1);
        with_handler_block(
            move |event| {
                // SAFETY: `libxpc` delivers a live `xpc_object_t` reply or error for the callback.
                let decoded = unsafe { decode_reply(event) };
                tx.try_send(decoded).ok();
            },
            |block| {
                // SAFETY: `conn`, `msg`, and `queue` are live; `libxpc` copies `block`.
                unsafe {
                    xpc_connection_send_message_with_reply(
                        self.conn.as_ptr(),
                        msg.as_ptr(),
                        self.queue.as_ptr(),
                        block,
                    );
                }
            },
        );
        match rx.recv_timeout(timeout) {
            Ok(res) => res,
            Err(mpsc::RecvTimeoutError::Timeout) => {
                // SAFETY: `self.conn` is a live connection; cancel so hung replies cannot linger.
                unsafe { xpc_connection_cancel(self.conn.as_ptr()) };
                Err(HelperError::timeout(format!(
                    "XPC '{}' timed out after {}s",
                    req.op_name(),
                    timeout.as_secs()
                )))
            }
            Err(mpsc::RecvTimeoutError::Disconnected) => {
                Err(HelperError::io("XPC reply handler dropped without replying"))
            }
        }
    }

    pub fn status(&self) -> Result<HelperStatus, HelperError> {
        match self.send(&Request::Status, None, self.control_timeout)? {
            Reply::Status(st) => Ok(st),
            Reply::Error(e) => Err(e),
            _ => Err(HelperError::invalid_request("unexpected reply to status")),
        }
    }

    pub fn prepare(
        &self,
        archive_fd: RawFd,
        version: &str,
        ed25519: Option<Ed25519ArchiveSig>,
    ) -> Result<TxToken, HelperError> {
        let req = Request::Prepare {
            version: version.to_owned(),
            ed25519,
        };
        match self.send(&req, Some(archive_fd), self.prepare_timeout)? {
            Reply::Prepared { token } => Ok(token),
            Reply::Error(e) => Err(e),
            _ => Err(HelperError::invalid_request("unexpected reply to prepare")),
        }
    }

    pub fn cancel(&self, token: TxToken) -> Result<(), HelperError> {
        self.expect_ok(&Request::Cancel { token })
    }

    pub fn swap(&self, token: TxToken) -> Result<(), HelperError> {
        self.expect_ok(&Request::Swap { token })
    }

    pub fn commit(&self, token: TxToken) -> Result<(), HelperError> {
        self.expect_ok(&Request::Commit { token })
    }

    pub fn rollback(&self, token: TxToken) -> Result<(), HelperError> {
        self.expect_ok(&Request::Rollback { token })
    }

    pub fn commit_pending(&self, version: &str) -> Result<(), HelperError> {
        self.expect_ok(&Request::CommitPending {
            version: version.to_owned(),
        })
    }

    fn expect_ok(&self, req: &Request) -> Result<(), HelperError> {
        match self.send(req, None, self.control_timeout)? {
            Reply::Ok => Ok(()),
            Reply::Error(e) => Err(e),
            _ => Err(HelperError::invalid_request("unexpected reply kind")),
        }
    }
}

impl Drop for XpcClient {
    fn drop(&mut self) {
        // SAFETY: `self.conn` is a live `xpc_connection_t`; cancelling releases its event handler.
        unsafe { xpc_connection_cancel(self.conn.as_ptr()) };
    }
}

/// Callbacks invoked serially on the listener's dedicated `libdispatch` queue.
pub trait XpcServerHandler: Send + Sync + 'static {
    /// Returns a unique connection ID, or `None` to reject when at the connection cap.
    fn on_connect(&self) -> Option<u64>;
    /// Handles a single decoded request from `(conn_id, euid, pid)`.
    fn on_request(
        &self,
        conn_id: u64,
        euid: u32,
        pid: i32,
        req: Request,
        archive_fd: Option<OwnedFd>,
    ) -> Reply;
    /// Called once when `conn_id` becomes invalid or disconnects.
    fn on_disconnect(&self, conn_id: u64);
    /// Called periodically by the watchdog timer; returning `true` exits the daemon cleanly.
    fn on_tick(&self) -> bool;
}

struct TimerCtx {
    handler: Arc<dyn XpcServerHandler>,
}

unsafe extern "C" fn timer_fire(ctx: *mut c_void) {
    let res = catch_unwind(AssertUnwindSafe(|| {
        // SAFETY: `ctx` is a leaked `Box<TimerCtx>` owned for the lifetime of `dispatch_main()`.
        let should_exit = unsafe { (*ctx.cast::<TimerCtx>()).handler.on_tick() };
        if should_exit {
            std::process::exit(0);
        }
    }));
    drop(res);
}

/// Starts a privileged Mach service listener enforcing `peer_requirement` on the listener and
/// runs `dispatch_main()` (never returns on success).
pub fn run_mach_service_listener(
    service_name: &str,
    peer_requirement: &str,
    tick_interval: Duration,
    handler: Arc<dyn XpcServerHandler>,
) -> Result<(), HelperError> {
    validate_mac_identifier(service_name).map_err(HelperError::invalid_request)?;
    let c_name = CString::new(service_name)
        .map_err(|_| HelperError::invalid_request("service name contains NUL"))?;
    let queue = Arc::new(DispatchQueue::new_serial("dev.rune.update.helper")?);
    // SAFETY: `c_name` is NUL-terminated; `queue` is a live serial dispatch queue.
    let listener = unsafe {
        XpcObject::from_owned(xpc_connection_create_mach_service(
            c_name.as_ptr(),
            queue.as_ptr(),
            XPC_CONNECTION_MACH_SERVICE_LISTENER,
        ))
    }
    .ok_or_else(|| HelperError::internal("failed to create XPC Mach service listener"))?;

    // Enforce the peer code-signing requirement on the listener before activation so `libxpc`
    // drops any peer that does not satisfy it (and we also guard each peer's activation below).
    if let Err(err) = set_peer_requirement(&listener, peer_requirement) {
        cancel_unactivated(&listener);
        return Err(err);
    }

    let q_for_peers = Arc::clone(&queue);
    let h_for_peers = Arc::clone(&handler);
    with_handler_block(
        move |event| {
            if event.is_null() {
                return;
            }
            // SAFETY: `event` is a live `xpc_object_t` delivered to the listener handler.
            let ty = unsafe { xpc_get_type(event) };
            if ty != &raw const _xpc_type_connection {
                return;
            }
            // SAFETY: `event` is a live incoming peer `xpc_connection_t`.
            let Some(peer) = (unsafe { XpcObject::retain(event) }) else {
                return;
            };
            let Some(conn_id) = h_for_peers.on_connect() else {
                // SAFETY: `peer` is a live unactivated peer connection; cancel to refuse it.
                unsafe { xpc_connection_cancel(peer.as_ptr()) };
                return;
            };
            // SAFETY: `peer` and `q_for_peers` are live; route all peer events onto the serial queue.
            unsafe { xpc_connection_set_target_queue(peer.as_ptr(), q_for_peers.as_ptr()) };
            let peer_for_cb = peer.clone();
            let h_for_cb = Arc::clone(&h_for_peers);
            let disconnected = Arc::new(std::sync::atomic::AtomicBool::new(false));
            with_handler_block(
                move |msg| {
                    if msg.is_null() {
                        return;
                    }
                    // SAFETY: `msg` is a live `xpc_object_t` delivered on the serial queue.
                    let mty = unsafe { xpc_get_type(msg) };
                    if mty == &raw const _xpc_type_error {
                        if !disconnected.swap(true, std::sync::atomic::Ordering::AcqRel) {
                            h_for_cb.on_disconnect(conn_id);
                        }
                        // SAFETY: `peer_for_cb` is a live connection; cancel breaks the handler cycle.
                        unsafe { xpc_connection_cancel(peer_for_cb.as_ptr()) };
                        return;
                    }
                    if mty != &raw const _xpc_type_dictionary {
                        // SAFETY: cancel hostile peer sending non-dictionary messages.
                        unsafe { xpc_connection_cancel(peer_for_cb.as_ptr()) };
                        return;
                    }
                    // SAFETY: `peer_for_cb` is a live `xpc_connection_t`; `get_euid`/`get_pid` are public.
                    let (euid, pid) = unsafe {
                        (
                            xpc_connection_get_euid(peer_for_cb.as_ptr()),
                            xpc_connection_get_pid(peer_for_cb.as_ptr()),
                        )
                    };
                    // SAFETY: `msg` is a live `XPC_TYPE_DICTIONARY`.
                    let reply = match unsafe { decode_request(msg) } {
                        Ok((req, fd)) => h_for_cb.on_request(conn_id, euid, pid, req, fd),
                        Err(err) => Reply::Error(err),
                    };
                    // SAFETY: `msg` is a live `XPC_TYPE_DICTIONARY` received from `peer_for_cb`.
                    if let Ok(Some(reply_obj)) = unsafe { encode_reply(Some(msg), &reply) } {
                        // SAFETY: `peer_for_cb` and `reply_obj` are live `libxpc` objects.
                        unsafe {
                            xpc_connection_send_message(peer_for_cb.as_ptr(), reply_obj.as_ptr());
                        }
                    }
                },
                |block| {
                    // SAFETY: `peer` is unactivated; `libxpc` copies `block`.
                    unsafe { xpc_connection_set_event_handler(peer.as_ptr(), block) };
                },
            );
            // SAFETY: `peer` has its target queue and event handler configured.
            unsafe { xpc_connection_activate(peer.as_ptr()) };
        },
        |block| {
            // SAFETY: `listener` is unactivated; `libxpc` copies `block`.
            unsafe { xpc_connection_set_event_handler(listener.as_ptr(), block) };
        },
    );

    let interval_ns = u64::try_from(tick_interval.as_nanos())
        .unwrap_or(1_000_000_000)
        .max(100_000_000);
    // SAFETY: `_dispatch_source_type_timer` is a static libdispatch descriptor; `queue` is live.
    let timer = unsafe {
        dispatch_source_create(&raw const _dispatch_source_type_timer, 0, 0, queue.as_ptr())
    };
    if timer.is_null() {
        // SAFETY: `listener` is live; cancel before returning error.
        unsafe { xpc_connection_cancel(listener.as_ptr()) };
        return Err(HelperError::internal("dispatch_source_create(timer) returned null"));
    }
    let ctx = Box::into_raw(Box::new(TimerCtx { handler }));
    // SAFETY: `timer` is a newly created, suspended timer source; `ctx` stays valid until exit.
    unsafe {
        dispatch_set_context(timer, ctx.cast::<c_void>());
        dispatch_source_set_timer(timer, DISPATCH_TIME_NOW, interval_ns, interval_ns / 4);
        dispatch_source_set_event_handler_f(timer, timer_fire);
        dispatch_resume(timer);
        xpc_connection_activate(listener.as_ptr());
    }
    // Keep `listener`, `queue`, and `timer` alive for the lifetime of `dispatch_main()`.
    std::mem::forget((listener, queue));
    // SAFETY: enters the libdispatch main event loop and never returns.
    unsafe { dispatch_main() }
}

#[cfg(test)]
#[allow(clippy::undocumented_unsafe_blocks)]
mod tests {
    use super::*;
    use std::io::{Read as _, Write as _};
    use std::os::fd::AsRawFd as _;

    #[test]
    fn xpc_request_and_reply_roundtrip_and_strict_rejection() {
        let tmp = std::env::temp_dir().join(format!("rune-xpc-test-{}", std::process::id()));
        let mut f = std::fs::OpenOptions::new()
            .create(true)
            .truncate(true)
            .read(true)
            .write(true)
            .open(&tmp)
            .unwrap();
        f.write_all(b"hello-archive").unwrap();

        let sig = Ed25519ArchiveSig {
            app: "example".into(),
            artifact: "desktop".into(),
            channel: "stable".into(),
            sequence: 42,
            target_key: "macos-arm64".into(),
            signature_b64: "AAAA".into(),
        };
        let req = Request::Prepare {
            version: "2.0.0".into(),
            ed25519: Some(sig),
        };
        let encoded = encode_request(&req, Some(f.as_raw_fd())).unwrap();
        let (decoded, dup_fd) = unsafe { decode_request(encoded.as_ptr()) }.unwrap();
        assert_eq!(decoded, req);
        let dup_fd = dup_fd.unwrap();
        let flags = unsafe { libc::fcntl(dup_fd.as_raw_fd(), libc::F_GETFD) };
        assert_ne!(flags & libc::FD_CLOEXEC, 0);
        let mut dup_file = std::fs::File::from(dup_fd);
        let mut buf = Vec::new();
        use std::io::Seek as _;
        dup_file.seek(std::io::SeekFrom::Start(0)).unwrap();
        dup_file.read_to_end(&mut buf).unwrap();
        assert_eq!(buf, b"hello-archive");
        std::fs::remove_file(&tmp).ok();

        // Unknown key rejected.
        let bad = encode_request(&Request::Status, None).unwrap();
        set_str(bad.as_ptr(), c"extra_path", "/etc/passwd").unwrap();
        let err = unsafe { decode_request(bad.as_ptr()) }.unwrap_err();
        assert_eq!(err.code, HelperErrorCode::InvalidRequest);

        // Wrong protocol_version rejected.
        let bad_ver = encode_request(&Request::Status, None).unwrap();
        unsafe { xpc_dictionary_set_uint64(bad_ver.as_ptr(), c"protocol_version".as_ptr(), 99) };
        let err = unsafe { decode_request(bad_ver.as_ptr()) }.unwrap_err();
        assert_eq!(err.code, HelperErrorCode::ProtocolMismatch);

        // Wrong token length rejected.
        let bad_tok = encode_request(&Request::Swap { token: TxToken::from_bytes([7; 16]) }, None).unwrap();
        unsafe {
            xpc_dictionary_set_data(bad_tok.as_ptr(), c"token".as_ptr(), b"short".as_ptr().cast(), 5);
        }
        assert_eq!(
            unsafe { decode_request(bad_tok.as_ptr()) }.unwrap_err().code,
            HelperErrorCode::InvalidRequest
        );

        // Reply round-trip.
        let rep = Reply::Status(HelperStatus {
            state: HelperStateKind::Swapped,
            installed_version: "1.0.0".into(),
            pending_version: Some("2.0.0".into()),
            helper_version: "0.1.0".into(),
        });
        let rep_obj = unsafe { encode_reply(None, &rep) }.unwrap().unwrap();
        assert_eq!(unsafe { decode_reply(rep_obj.as_ptr()) }.unwrap(), rep);
    }

    #[test]
    fn anonymous_connection_accepts_valid_requirement_and_rejects_invalid() {
        let q = DispatchQueue::new_serial("dev.rune.update.xpc-test").unwrap();
        let conn = unsafe { XpcObject::from_owned(xpc_connection_create(ptr::null(), q.as_ptr())) }.unwrap();
        let req = crate::privileged::build_privileged_requirement(
            "com.example.app",
            &crate::trust::MacTeamPolicy::TeamId("ABCDE12345".into()),
            false,
        )
        .unwrap();
        assert!(set_peer_requirement(&conn, &req).is_ok());
        cancel_unactivated(&conn);

        let conn_notarized =
            unsafe { XpcObject::from_owned(xpc_connection_create(ptr::null(), q.as_ptr())) }.unwrap();
        let req_notarized = crate::privileged::build_privileged_requirement(
            "com.example.app",
            &crate::trust::MacTeamPolicy::TeamId("ABCDE12345".into()),
            true,
        )
        .unwrap();
        let notarized_res = set_peer_requirement(&conn_notarized, &req_notarized);
        eprintln!("xpc set_peer_requirement(and notarized) = {notarized_res:?}");
        cancel_unactivated(&conn_notarized);

        let conn_bad =
            unsafe { XpcObject::from_owned(xpc_connection_create(ptr::null(), q.as_ptr())) }.unwrap();
        assert!(set_peer_requirement(&conn_bad, "not a valid requirement (((").is_err());
        cancel_unactivated(&conn_bad);
    }
}
