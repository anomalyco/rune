//! Browser `wasm32-unknown-unknown` host executing the lazily-fetched `spell.wasm` engine via
//! the browser's native `WebAssembly` runtime instead of compiling `rune-hunspell` into the main web
//! bundle.
//!
//! - On the first spellcheck request (when at least one web dictionary tag is configured), fetches
//!   `spell.wasm` (configurable via [`crate::set_web_spell_url`], default `"spell.wasm"`) in
//!   parallel with `.aff`/`.dic` files, bounded by an `AbortController` timeout matching the
//!   dictionary fetch deadline.
//! - Uses `WebAssembly.compileStreaming` when available and `Content-Length` is bounded within
//!   `MIN_WASM_BYTES..=MAX_WASM_BYTES` (`4 MiB`), falling back to a bounded
//!   `ReadableStreamDefaultReader` + `\0asm` header check + `WebAssembly.compile`.
//! - Enforces exact required exports and **zero** host imports before transitioning to ready.
//! - Runs under `#![forbid(unsafe_code)]`, re-acquiring `memory.buffer()` on every guest read and
//!   write (`memory.grow`-safe), freeing staged buffers via a drop guard that poisons the instance
//!   on `dealloc` failure, and clearing the cached instance on any trap or malformed wire response.

#![forbid(unsafe_code)]

use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::sync::atomic::{AtomicU64, Ordering};

use js_sys::{ArrayBuffer, Function, Object, Promise, Reflect, Uint8Array, WebAssembly};
use rune_core::{time::web_timers::{self, WebTimerCancel}, web_promise::JsFuture};
use wasm_bindgen::closure::Closure;
use wasm_bindgen::{JsCast, JsValue};
use web_sys::{
    AbortController, AbortSignal, Headers, ReadableStreamDefaultReader, RequestInit, RequestMode,
    Response, Window,
};

#[path = "bridge.rs"]
pub(crate) mod bridge;

use crate::wasm_state::{
    ALL_EXPORTS_MASK, MAX_WASM_BYTES, MIN_WASM_BYTES, ModuleEffect, ModuleEvent, ModuleMachine,
    is_supported_import, is_valid_wasm_header, required_export_bit,
};

/// Maximum decoded UTF-8 byte size accepted for a single `.aff` or `.dic` buffer (64 MiB: a
/// 32 MiB Latin-1 dictionary can expand up to 2x as UTF-8, matching Linux `rune-hunspell`).
const MAX_DECODED_BYTES: usize = 64 * 1024 * 1024;
/// Maximum UTF-8 byte length of a single checked or suggested word.
const MAX_WORD_BYTES: usize = 512;
/// Maximum UTF-8 byte length of a single learned word (matching Linux).
const MAX_LEARNED_WORD_BYTES: usize = 256;
/// Timeout for fetching and streaming `spell.wasm` (milliseconds, matching `.aff`/`.dic` fetches).
const FETCH_TIMEOUT_MS: i32 = 30_000;

/// Handle identifying a dictionary loaded inside a specific live `spell.wasm` instance.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct DictHandle {
    pub(crate) instance_gen: u64,
    pub(crate) dict_id: i32,
}

/// Failure modes returned by host-to-guest calls.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum GuestError {
    /// `spell.wasm` is not ready or the referenced instance generation is no longer live.
    Unavailable,
    /// Guest cleanly rejected the input (parse failure, invalid UTF-8, slot cap, or OOM).
    Rejected,
    /// Guest trapped, returned out-of-bounds pointers, failed `dealloc`, or emitted malformed
    /// wire bytes; the cached instance for the reported `instance_gen` has already been cleared.
    Trapped(u64),
}

enum GuestCallError {
    Rejected,
    Trap,
}

struct JsInstance {
    gen_id: u64,
    poisoned: Cell<bool>,
    memory: WebAssembly::Memory,
    alloc: Function,
    dealloc: Function,
    out_ptr: Function,
    load_dict: Function,
    free_dict: Function,
    check_word: Function,
    suggest: Function,
    add_word: Function,
}

static NEXT_INSTANCE_GEN: AtomicU64 = AtomicU64::new(1);

pub(super) fn next_instance_gen() -> u64 {
    let gen_id = NEXT_INSTANCE_GEN.fetch_add(1, Ordering::Relaxed);
    if gen_id == 0 {
        NEXT_INSTANCE_GEN.fetch_add(1, Ordering::Relaxed)
    } else {
        gen_id
    }
}

thread_local! {
    static LOADER: RefCell<ModuleMachine<WebAssembly::Module>> = RefCell::new(ModuleMachine::new());
    static INSTANCE: RefCell<Option<JsInstance>> = const { RefCell::new(None) };
}

struct GuestBuf<'a> {
    inst: &'a JsInstance,
    ptr: u32,
    len: u32,
}

impl<'a> GuestBuf<'a> {
    fn alloc_and_write(inst: &'a JsInstance, bytes: &[u8]) -> Result<Self, GuestCallError> {
        if bytes.is_empty() {
            return Ok(Self {
                inst,
                ptr: 0,
                len: 0,
            });
        }
        let len = u32::try_from(bytes.len()).map_err(|_| GuestCallError::Rejected)?;
        let ptr = to_u32(call1(&inst.alloc, js_u32(len)).map_err(|()| GuestCallError::Trap)?)
            .map_err(|()| GuestCallError::Trap)?;
        if ptr == 0 {
            return Err(GuestCallError::Rejected);
        }
        let guard = Self { inst, ptr, len };
        write_guest_bytes(&inst.memory, ptr, bytes).map_err(|()| GuestCallError::Trap)?;
        Ok(guard)
    }
}

impl Drop for GuestBuf<'_> {
    fn drop(&mut self) {
        if self.ptr != 0
            && self.len != 0
            && call2(&self.inst.dealloc, js_u32(self.ptr), js_u32(self.len)).is_err()
        {
            // Mark the instance poisoned so `with_instance` clears `INSTANCE` right after this
            // borrow ends and reports `GuestError::Trapped(gen_id)`.
            self.inst.poisoned.set(true);
        }
    }
}

struct FetchTimeoutGuard {
    active: Rc<Cell<bool>>,
    timer: Option<WebTimerCancel>,
    controller: AbortController,
    on_timeout: Option<Closure<dyn FnMut()>>,
}

impl FetchTimeoutGuard {
    fn new(window: &Window, timeout_ms: i32) -> Option<Self> {
        let controller = AbortController::new().ok()?;
        let active = Rc::new(Cell::new(true));
        let (cb_active, abort_ctrl) = (Rc::clone(&active), controller.clone());
        let cb = Closure::<dyn FnMut()>::new(move || {
            if cb_active.replace(false) { abort_ctrl.abort(); }
        });
        let timer = web_timers::set_timeout(window.as_ref(), cb.as_ref(), timeout_ms);
        let on_timeout = timer.is_some().then_some(cb);
        Some(Self { active, timer, controller, on_timeout })
    }

    fn signal(&self) -> AbortSignal { self.controller.signal() }

    fn abort(&self) { self.controller.abort(); }
}

impl Drop for FetchTimeoutGuard {
    fn drop(&mut self) {
        let was_active = self.active.replace(false);
        let cancelled = self.timer.take().is_none_or(|t| !was_active || t.cancel());
        if let Some(cb) = self.on_timeout.take() { web_timers::drop_or_disarm_closure(cancelled, cb); }
    }
}

fn clear_cached_instance() {
    INSTANCE.with(|cell| {
        if let Ok(mut slot) = cell.try_borrow_mut() {
            *slot = None;
        }
    });
}

pub(crate) fn set_url(url: &str) {
    let effect = LOADER.with(|cell| cell.borrow_mut().step(ModuleEvent::SetUrl(url.to_owned())));
    run_effect(effect);
}

/// Returns `true` if `spell.wasm` is already compiled and validated; otherwise starts lazy
/// fetching (if unloaded) and returns `false`.
pub(crate) fn ensure_requested() -> bool {
    if let Some(url) = LOADER.with(|c| c.borrow().can_apply_stamped_url()).then(bridge::read_stamped_spell_url).flatten() {
        LOADER.with(|c| c.borrow_mut().apply_stamped_url(Some(&url)));
    }
    let (ready, effect) = LOADER.with(|cell| {
        let mut machine = cell.borrow_mut();
        if machine.ready_module().is_some() {
            return (true, None);
        }
        (false, machine.step(ModuleEvent::Request))
    });
    run_effect(effect);
    ready
}

pub(crate) fn is_ready() -> bool {
    LOADER.with(|cell| cell.borrow().ready_module().is_some())
}

pub(crate) fn is_failed() -> bool {
    LOADER.with(|cell| cell.borrow().is_failed())
}

fn run_effect(effect: Option<ModuleEffect>) {
    match effect {
        None => {}
        Some(ModuleEffect::StartFetch { attempt, url }) => {
            rune_core::web_promise::spawn_local(async move {
                let outcome = fetch_and_compile(url).await;
                let event = match outcome {
                    Some(module) => ModuleEvent::Loaded { attempt, module },
                    None => ModuleEvent::LoadFailed { attempt },
                };
                let next = LOADER.with(|cell| cell.borrow_mut().step(event));
                run_effect(next);
            });
        }
        Some(ModuleEffect::ModuleReady) => {
            if let Some(module) = LOADER.with(|cell| cell.borrow().ready_module().cloned()) {
                bridge::start_with_module(module);
            }
            crate::web::on_module_ready();
        }
        Some(ModuleEffect::ModuleFailed) => {
            bridge::dispose();
            clear_cached_instance();
            crate::web::on_module_failed();
        }
        Some(ModuleEffect::ResetForNewUrl) => {
            bridge::reset();
            clear_cached_instance();
            crate::web::on_module_reset();
        }
    }
}

fn supports_compile_streaming() -> bool {
    let global = js_sys::global();
    let Ok(wasm_ns) = Reflect::get(&global, &JsValue::from_str("WebAssembly")) else {
        return false;
    };
    if !wasm_ns.is_object() {
        return false;
    }
    Reflect::get(&wasm_ns, &JsValue::from_str("compileStreaming"))
        .is_ok_and(|v| v.is_instance_of::<Function>())
}

fn validate_compiled_module(module: &WebAssembly::Module) -> bool {
    let exports = WebAssembly::Module::exports(module);
    let mut mask = 0u32;
    for i in 0..exports.length() {
        let entry = exports.get(i);
        let Some(name) = Reflect::get(&entry, &JsValue::from_str("name"))
            .ok()
            .and_then(|v| v.as_string())
        else {
            continue;
        };
        let Some(kind) = Reflect::get(&entry, &JsValue::from_str("kind"))
            .ok()
            .and_then(|v| v.as_string())
        else {
            continue;
        };
        mask |= required_export_bit(&name, &kind);
    }
    if mask != ALL_EXPORTS_MASK {
        return false;
    }

    let imports = WebAssembly::Module::imports(module);
    for i in 0..imports.length() {
        let entry = imports.get(i);
        let module_name = Reflect::get(&entry, &JsValue::from_str("module"))
            .ok()
            .and_then(|v| v.as_string())
            .unwrap_or_default();
        let name = Reflect::get(&entry, &JsValue::from_str("name"))
            .ok()
            .and_then(|v| v.as_string())
            .unwrap_or_default();
        let kind = Reflect::get(&entry, &JsValue::from_str("kind"))
            .ok()
            .and_then(|v| v.as_string())
            .unwrap_or_default();
        if !is_supported_import(&module_name, &name, &kind) {
            return false;
        }
    }
    true
}

fn cancel_response_body(response: &Response) {
    if let Some(body) = response.body() {
        drop(body.cancel());
    }
}

fn is_html_content_type(headers: &Headers) -> bool {
    let Ok(Some(raw)) = headers.get("content-type") else {
        return false;
    };
    let mime = raw
        .split_once(';')
        .map_or(raw.as_str(), |(head, _)| head)
        .trim();
    mime.eq_ignore_ascii_case("text/html") || mime.eq_ignore_ascii_case("application/xhtml+xml")
}

fn declared_content_length(headers: &Headers) -> Option<u64> {
    let Ok(Some(raw)) = headers.get("content-length") else {
        return None;
    };
    raw.split(',')
        .filter_map(|part| part.trim().parse::<u64>().ok())
        .max()
}

async fn read_response_bounded(
    response: &Response,
    limit: usize,
    timeout: Option<&FetchTimeoutGuard>,
) -> Option<Vec<u8>> {
    let signal = timeout.map(FetchTimeoutGuard::signal);
    if signal.as_ref().is_some_and(AbortSignal::aborted) {
        cancel_response_body(response);
        return None;
    }
    let Some(body) = response.body() else {
        let ab_promise = response.array_buffer().ok()?;
        let buf: ArrayBuffer = JsFuture::from(ab_promise).await.ok()?.dyn_into().ok()?;
        if signal.as_ref().is_some_and(AbortSignal::aborted) {
            return None;
        }
        let total = buf.byte_length() as usize;
        if total < MIN_WASM_BYTES || total > limit {
            return None;
        }
        let mut out = vec![0u8; total];
        Uint8Array::new(&buf).copy_to(&mut out);
        return Some(out);
    };
    let reader: ReadableStreamDefaultReader = body.get_reader().dyn_into().ok()?;
    let mut out = Vec::new();
    loop {
        if signal.as_ref().is_some_and(AbortSignal::aborted) {
            drop(reader.cancel());
            reader.release_lock();
            return None;
        }
        let chunk_val = match JsFuture::from(reader.read()).await {
            Ok(v) => v,
            Err(_) => {
                drop(reader.cancel());
                reader.release_lock();
                return None;
            }
        };
        let done = Reflect::get(&chunk_val, &JsValue::from_str("done"))
            .ok()
            .and_then(|v| v.as_bool())
            .unwrap_or(false);
        if done {
            reader.release_lock();
            break;
        }
        let Ok(val) = Reflect::get(&chunk_val, &JsValue::from_str("value")) else {
            drop(reader.cancel());
            reader.release_lock();
            return None;
        };
        if val.is_undefined() || val.is_null() {
            continue;
        }
        let Ok(chunk) = val.dyn_into::<Uint8Array>() else {
            drop(reader.cancel());
            reader.release_lock();
            return None;
        };
        let chunk_len = chunk.length() as usize;
        if out.len().saturating_add(chunk_len) > limit {
            if let Some(guard) = timeout {
                guard.abort();
            }
            drop(reader.cancel());
            reader.release_lock();
            return None;
        }
        if chunk_len > 0 {
            let prev = out.len();
            out.resize(prev + chunk_len, 0);
            chunk.copy_to(&mut out[prev..]);
        }
    }
    Some(out)
}

async fn fetch_and_compile(url: String) -> Option<WebAssembly::Module> {
    let window = web_sys::window()?;
    let timeout = FetchTimeoutGuard::new(&window, FETCH_TIMEOUT_MS);
    let init = RequestInit::new();
    init.set_method("GET");
    init.set_mode(RequestMode::Cors);
    if let Some(ref guard) = timeout {
        let signal = guard.signal();
        init.set_signal(Some(&signal));
    }

    let fetch_promise = window.fetch_with_str_and_init(&url, &init);
    let resp_val = JsFuture::from(fetch_promise).await.ok()?;
    let response: Response = resp_val.dyn_into().ok()?;
    if !response.ok() {
        cancel_response_body(&response);
        return None;
    }

    let headers = response.headers();
    if is_html_content_type(&headers) {
        if let Some(ref guard) = timeout {
            guard.abort();
        }
        cancel_response_body(&response);
        return None;
    }

    // Enforce `MAX_WASM_BYTES` before streaming compilation: reject oversized or undersized
    // declared `Content-Length` immediately, use `compileStreaming` only when a bounded
    // `Content-Length` is declared, and read unknown/chunked bodies through a bounded stream
    // reader enforcing `MAX_WASM_BYTES` before calling `WebAssembly.compile`.
    let content_len = declared_content_length(&headers);
    if let Some(len) = content_len {
        if len < MIN_WASM_BYTES as u64 || len > MAX_WASM_BYTES as u64 {
            if let Some(ref guard) = timeout {
                guard.abort();
            }
            cancel_response_body(&response);
            return None;
        }
        if supports_compile_streaming()
            && let Ok(cloned) = response.clone()
        {
            let cloned_val: &JsValue = cloned.as_ref();
            let resolved = Promise::resolve(cloned_val);
            let stream_promise = WebAssembly::compile_streaming(&resolved);
            if let Ok(val) = JsFuture::from(stream_promise).await
                && let Ok(module) = val.dyn_into::<WebAssembly::Module>()
            {
                cancel_response_body(&response);
                return validate_compiled_module(&module).then_some(module);
            }
            cancel_response_body(&cloned);
            if timeout
                .as_ref()
                .is_some_and(|guard| guard.signal().aborted())
            {
                cancel_response_body(&response);
                return None;
            }
        }
    }

    let bytes = read_response_bounded(&response, MAX_WASM_BYTES, timeout.as_ref()).await?;
    // Network transfer is complete; disarm the fetch timeout before offline Wasm compilation.
    drop(timeout);
    if !is_valid_wasm_header(&bytes, bytes.len()) {
        return None;
    }
    let js_bytes = Uint8Array::from(bytes.as_slice());
    let compile_promise = WebAssembly::compile(js_bytes.as_ref());
    let module = JsFuture::from(compile_promise)
        .await
        .ok()?
        .dyn_into::<WebAssembly::Module>()
        .ok()?;
    validate_compiled_module(&module).then_some(module)
}

fn read_guest_bytes(memory: &WebAssembly::Memory, ptr: u32, len: u32) -> Result<Vec<u8>, ()> {
    if len == 0 {
        return Ok(Vec::new());
    }
    let end = ptr.checked_add(len).ok_or(())?;
    let buf = memory.buffer();
    let view = Uint8Array::new(&buf);
    if end > view.length() {
        return Err(());
    }
    let mut out = vec![0u8; len as usize];
    view.subarray(ptr, end).copy_to(&mut out);
    Ok(out)
}

fn write_guest_bytes(memory: &WebAssembly::Memory, ptr: u32, src: &[u8]) -> Result<(), ()> {
    if src.is_empty() {
        return Ok(());
    }
    let len = u32::try_from(src.len()).map_err(|_| ())?;
    let end = ptr.checked_add(len).ok_or(())?;
    let buf = memory.buffer();
    let view = Uint8Array::new(&buf);
    if end > view.length() {
        return Err(());
    }
    view.subarray(ptr, end).copy_from(src);
    Ok(())
}

fn get_export_fn(exports: &Object, name: &str) -> Option<Function> {
    Reflect::get(exports, &JsValue::from_str(name))
        .ok()?
        .dyn_into()
        .ok()
}

fn instantiate_module(module: &WebAssembly::Module) -> Option<JsInstance> {
    // Zero host imports: `spell.wasm` is completely self-contained.
    let imports = Object::new();
    let instance = WebAssembly::Instance::new(module, &imports).ok()?;
    let exports = instance.exports();
    let memory: WebAssembly::Memory = Reflect::get(&exports, &JsValue::from_str("memory"))
        .ok()?
        .dyn_into()
        .ok()?;
    let gen_id = next_instance_gen();
    Some(JsInstance {
        gen_id,
        poisoned: Cell::new(false),
        memory,
        alloc: get_export_fn(&exports, "alloc")?,
        dealloc: get_export_fn(&exports, "dealloc")?,
        out_ptr: get_export_fn(&exports, "out_ptr")?,
        load_dict: get_export_fn(&exports, "load_dict")?,
        free_dict: get_export_fn(&exports, "free_dict")?,
        check_word: get_export_fn(&exports, "check_word")?,
        suggest: get_export_fn(&exports, "suggest")?,
        add_word: get_export_fn(&exports, "add_word")?,
    })
}

fn ensure_instance() -> Result<(), GuestError> {
    if INSTANCE.with(|cell| cell.borrow().is_some()) {
        return Ok(());
    }
    let module = LOADER.with(|cell| cell.borrow().ready_module().cloned());
    let Some(module) = module else {
        return Err(GuestError::Unavailable);
    };
    let inst = instantiate_module(&module).ok_or(GuestError::Unavailable)?;
    INSTANCE.with(|cell| {
        *cell.borrow_mut() = Some(inst);
    });
    Ok(())
}

fn with_instance<R>(
    expected_gen: Option<u64>,
    f: impl FnOnce(&JsInstance) -> Result<R, GuestCallError>,
) -> Result<R, GuestError> {
    if expected_gen.is_none() {
        ensure_instance()?;
    }
    let res = INSTANCE.with(|cell| {
        let guard = cell.borrow();
        let Some(inst) = guard.as_ref() else {
            return Err(GuestError::Unavailable);
        };
        if let Some(wanted) = expected_gen
            && inst.gen_id != wanted
        {
            return Err(GuestError::Unavailable);
        }
        let outcome = f(inst);
        if inst.poisoned.get() {
            return Err(GuestError::Trapped(inst.gen_id));
        }
        match outcome {
            Ok(val) => Ok(val),
            Err(GuestCallError::Rejected) => Err(GuestError::Rejected),
            Err(GuestCallError::Trap) => Err(GuestError::Trapped(inst.gen_id)),
        }
    });
    if let Err(GuestError::Trapped(_)) = res {
        clear_cached_instance();
    }
    res
}

fn js_u32(v: u32) -> JsValue {
    JsValue::from_f64(f64::from(v))
}

fn js_i32(v: i32) -> JsValue {
    JsValue::from_f64(f64::from(v))
}

fn to_u32(val: JsValue) -> Result<u32, ()> {
    let n = val.as_f64().ok_or(())?;
    if !n.is_finite() {
        return Err(());
    }
    Ok(n as i64 as u32)
}

fn to_i32(val: JsValue) -> Result<i32, ()> {
    let n = val.as_f64().ok_or(())?;
    if !n.is_finite() || n < f64::from(i32::MIN) || n > f64::from(i32::MAX) || n.fract() != 0.0 {
        return Err(());
    }
    Ok(n as i32)
}

fn call0(func: &Function) -> Result<JsValue, ()> {
    func.call0(&JsValue::UNDEFINED).map_err(|_| ())
}

fn call1(func: &Function, a0: JsValue) -> Result<JsValue, ()> {
    func.call1(&JsValue::UNDEFINED, &a0).map_err(|_| ())
}

fn call2(func: &Function, a0: JsValue, a1: JsValue) -> Result<JsValue, ()> {
    func.call2(&JsValue::UNDEFINED, &a0, &a1).map_err(|_| ())
}

fn call3(func: &Function, a0: JsValue, a1: JsValue, a2: JsValue) -> Result<JsValue, ()> {
    func.call3(&JsValue::UNDEFINED, &a0, &a1, &a2)
        .map_err(|_| ())
}

fn call4(
    func: &Function,
    a0: JsValue,
    a1: JsValue,
    a2: JsValue,
    a3: JsValue,
) -> Result<JsValue, ()> {
    func.call4(&JsValue::UNDEFINED, &a0, &a1, &a2, &a3)
        .map_err(|_| ())
}

/// Parses a decoded UTF-8 Hunspell `.aff`/`.dic` pair inside `spell.wasm` and returns its
/// instance-scoped [`DictHandle`].
pub(crate) fn load_dict(aff: &str, dic: &str) -> Result<DictHandle, GuestError> {
    if aff.is_empty()
        || dic.is_empty()
        || aff.len() > MAX_DECODED_BYTES
        || dic.len() > MAX_DECODED_BYTES
    {
        return Err(GuestError::Rejected);
    }
    with_instance(None, |inst| {
        let aff_buf = GuestBuf::alloc_and_write(inst, aff.as_bytes())?;
        let dic_buf = GuestBuf::alloc_and_write(inst, dic.as_bytes())?;
        let dict_id = to_i32(
            call4(
                &inst.load_dict,
                js_u32(aff_buf.ptr),
                js_u32(aff_buf.len),
                js_u32(dic_buf.ptr),
                js_u32(dic_buf.len),
            )
            .map_err(|()| GuestCallError::Trap)?,
        )
        .map_err(|()| GuestCallError::Trap)?;
        if dict_id < 0 {
            return Err(GuestCallError::Rejected);
        }
        Ok(DictHandle {
            instance_gen: inst.gen_id,
            dict_id,
        })
    })
}

/// Releases `handle` inside its live `spell.wasm` instance, if still current.
pub(crate) fn free_dict(handle: DictHandle) -> Result<(), GuestError> {
    with_instance(Some(handle.instance_gen), |inst| {
        call1(&inst.free_dict, js_i32(handle.dict_id)).map_err(|()| GuestCallError::Trap)?;
        Ok(())
    })
}

/// Checks whether `word` is accepted by `handle` (`Ok(true)` = correct, `Ok(false)` = misspelled).
pub(crate) fn check_word(handle: DictHandle, word: &str) -> Result<bool, GuestError> {
    if word.is_empty() || word.len() > MAX_WORD_BYTES {
        return Err(GuestError::Rejected);
    }
    with_instance(Some(handle.instance_gen), |inst| {
        let word_buf = GuestBuf::alloc_and_write(inst, word.as_bytes())?;
        let res = to_i32(
            call3(
                &inst.check_word,
                js_i32(handle.dict_id),
                js_u32(word_buf.ptr),
                js_u32(word_buf.len),
            )
            .map_err(|()| GuestCallError::Trap)?,
        )
        .map_err(|()| GuestCallError::Trap)?;
        match res {
            1 => Ok(true),
            0 => Ok(false),
            _ => Err(GuestCallError::Rejected),
        }
    })
}

/// Adds a plain learned word to `handle`.
pub(crate) fn add_word(handle: DictHandle, word: &str) -> Result<bool, GuestError> {
    if word.is_empty() || word.len() > MAX_LEARNED_WORD_BYTES {
        return Err(GuestError::Rejected);
    }
    with_instance(Some(handle.instance_gen), |inst| {
        let word_buf = GuestBuf::alloc_and_write(inst, word.as_bytes())?;
        let res = to_i32(
            call3(
                &inst.add_word,
                js_i32(handle.dict_id),
                js_u32(word_buf.ptr),
                js_u32(word_buf.len),
            )
            .map_err(|()| GuestCallError::Trap)?,
        )
        .map_err(|()| GuestCallError::Trap)?;
        match res {
            1 => Ok(true),
            0 => Ok(false),
            _ => Err(GuestCallError::Rejected),
        }
    })
}

/// Queries up to `max_suggestions` replacement suggestions for `word` from `handle` and decodes
/// the guest's compact length-prefixed UTF-8 wire buffer.
pub(crate) fn suggest(
    handle: DictHandle,
    word: &str,
    max_suggestions: u32,
) -> Result<Vec<String>, GuestError> {
    if word.is_empty() || word.len() > MAX_WORD_BYTES || max_suggestions == 0 {
        return Ok(Vec::new());
    }
    let raw = with_instance(Some(handle.instance_gen), |inst| {
        let word_buf = GuestBuf::alloc_and_write(inst, word.as_bytes())?;
        let out_len = to_u32(
            call4(
                &inst.suggest,
                js_i32(handle.dict_id),
                js_u32(word_buf.ptr),
                js_u32(word_buf.len),
                js_u32(max_suggestions),
            )
            .map_err(|()| GuestCallError::Trap)?,
        )
        .map_err(|()| GuestCallError::Trap)?;
        if out_len == 0 {
            return Ok(Vec::new());
        }
        if out_len as usize > crate::wire::MAX_WIRE_BYTES {
            return Err(GuestCallError::Trap);
        }
        let ptr = to_u32(call0(&inst.out_ptr).map_err(|()| GuestCallError::Trap)?)
            .map_err(|()| GuestCallError::Trap)?;
        read_guest_bytes(&inst.memory, ptr, out_len).map_err(|()| GuestCallError::Trap)
    })?;
    if raw.is_empty() {
        return Ok(Vec::new());
    }
    crate::wire::decode_suggestions(&raw).map_err(|_| {
        clear_cached_instance();
        GuestError::Trapped(handle.instance_gen)
    })
}
