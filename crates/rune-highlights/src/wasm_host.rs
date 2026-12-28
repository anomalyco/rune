//! Browser `wasm32-unknown-unknown` host executing `vendor/highlights.wasm` natively via the
//! browser's `WebAssembly` engine instead of compiling the generated Rust translation into the
//! main application module.
//!
//! - On the first non-`PLAIN`, non-`AUTO` highlight/session request, fetches `highlights.wasm`
//!   (configurable via [`crate::set_web_highlights_url`]), reads it with `Response.arrayBuffer`,
//!   checks the `\0asm` header, adds a fuel counter with `instrumentHighlightsFuel` (`web.js`),
//!   compiles it with `WebAssembly.compile`, and validates all required exports and imports before
//!   transitioning to ready.
//! - Fuel: every function entry and loop iteration of the instrumented module spends one unit of
//!   its exported `fuel` global, which [`Wasm::invoke`] refills before every call from
//!   [`crate::rt::fuel_budget`] (the same budget as native). A lexer that never returns traps
//!   instead of freezing the page; the Worker in `web.js` does the same.
//! - Zero shadow copy: never mirrors `WebAssembly.Memory` into a host `Vec<u8>`. Validates every
//!   guest `(ptr, len)` range against `WebAssembly.Memory` BEFORE reserving local scratch (`<= 64 KiB`
//!   hysteresis via fallible `try_reserve`), writes staged input directly to guest linear memory,
//!   and reports true `guest_byte_len(&inst.memory)` from [`Wasm::memory_bytes`].
//! - Memory isolation: caches only the compiled `WebAssembly.Module` and instantiates a fresh,
//!   isolated `WebAssembly.Instance` per live session or main-thread fallback call (vendored
//!   `highlights.wasm` tracks its live allocator init in global 83, so cross-document/cross-mode
//!   instance reuse would collide with one-shot offset `65536`). Dropping a session or freezing it
//!   via `freeze_if_ready()` immediately frees its `WebAssembly.Instance` (`0` resident main-thread
//!   Wasm instances at rest).

use std::cell::RefCell;
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use js_sys::{ArrayBuffer, Function, Object, Reflect, Uint8Array, WebAssembly};
use rune_core::fx::FxHashMap;
use rune_core::web_promise::{JsFuture, spawn_local};
use wasm_bindgen::closure::Closure;
use wasm_bindgen::prelude::wasm_bindgen;
use wasm_bindgen::{JsCast, JsValue};
use web_sys::{RequestInit, RequestMode, Response};

use crate::rt::PAGE;
use crate::web_state::{
    ALL_EXPORTS_MASK, MAX_WASM_BYTES, MIN_WASM_BYTES, ModuleEffect, ModuleEvent, ModuleMachine,
    bump_ready_generation, is_supported_import, is_valid_wasm_header, required_export_bit,
};

#[wasm_bindgen(module = "/src/web.js")]
extern "C" {
    #[wasm_bindgen(js_name = instrumentHighlightsFuel)]
    fn instrument_highlights_fuel(bytes: &Uint8Array) -> JsValue;
}

/// Maximum scratch capacity (`64 KiB`) retained on `Wasm` across small staging/line reads.
const SCRATCH_MAX_KEEP: usize = 64 * 1024;

/// High-level module availability reported to `Highlighter::highlight_checked`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ModuleStatus {
    /// Not yet fetched or fetch/compilation is still in flight.
    Pending,
    /// Compiled and validated `WebAssembly.Module` is ready.
    Ready,
    /// Fetch or validation permanently failed until URL reconfiguration.
    Failed,
}

#[derive(Default)]
struct LoaderState {
    machine: ModuleMachine<WebAssembly::Module>,
    waker: Option<Arc<dyn Fn() + Send + Sync + 'static>>,
}

struct JsInstance {
    memory: WebAssembly::Memory,
    fuel: WebAssembly::Global,
    input_ptr: usize,
    live_stage: Function,
    live_init_doc: Function,
    live_apply_edits: Function,
    live_run: Function,
    live_line_count: Function,
    live_line_len: Function,
    live_line_byte_len: Function,
    live_line_text_ptr: Function,
    live_line_flags: Function,
    live_line_tok_ptr: Function,
    live_line_tok_count: Function,
    live_changes_ptr: Function,
    live_stats: Function,
    highlight: Function,
    // Kept for parity with `vendor/highlights.wasm`'s full 15-function export surface.
    #[allow(dead_code)]
    highlight_stream: Function,
    mem_slot: Rc<RefCell<Option<WebAssembly::Memory>>>,
    _is_id_start: Closure<dyn Fn(i32, i32) -> i32>,
    _is_id_continue: Closure<dyn Fn(i32, i32) -> i32>,
    _fence_language: Closure<dyn Fn(i32, i32) -> i32>,
    _fence_lex: Closure<dyn Fn(i32, i32, i32, i32, i32, i32) -> i32>,
    _lex_line: Closure<dyn Fn(i32, i32, i32, i32, i32) -> i32>,
}

impl JsInstance {
    fn detach_mem_slot(&self) {
        if let Ok(mut slot) = self.mem_slot.try_borrow_mut() {
            *slot = None;
        }
    }
}

static NEXT_INSTANCE_ID: AtomicU64 = AtomicU64::new(1);

thread_local! {
    static LOADER: RefCell<LoaderState> = RefCell::new(LoaderState::default());
    static INSTANCES: RefCell<FxHashMap<u64, JsInstance>> = RefCell::new(FxHashMap::default());
}

pub(crate) fn set_url(url: &str) {
    let effect = LOADER.with(|cell| {
        cell.borrow_mut()
            .machine
            .step(ModuleEvent::SetUrl(url.to_owned()))
    });
    run_effect(effect);
}

pub(crate) fn set_waker(waker: Arc<dyn Fn() + Send + Sync + 'static>) {
    LOADER.with(|cell| cell.borrow_mut().waker = Some(waker));
}

pub(crate) fn has_waker() -> bool {
    LOADER.with(|cell| cell.borrow().waker.is_some())
}

pub(crate) fn notify_waker() {
    let waker = LOADER.with(|cell| cell.borrow().waker.clone());
    if let Some(wake) = waker {
        wake();
    }
}

fn read_stamped_highlights_url() -> Option<String> {
    let window = web_sys::window()?;
    let map = Reflect::get(&window, &JsValue::from_str("__runeAssetUrls")).ok()?;
    if !map.is_object() {
        return None;
    }
    Reflect::get(&map, &JsValue::from_str("highlights.wasm"))
        .ok()
        .and_then(|v| v.as_string())
}

fn apply_stamped_if_needed() {
    if LOADER.with(|cell| cell.borrow().machine.can_apply_stamped_url())
        && let Some(url) = read_stamped_highlights_url()
    {
        LOADER.with(|cell| {
            cell.borrow_mut().machine.apply_stamped_url(Some(&url));
        });
    }
}

/// Ensures `highlights.wasm` fetch/compilation has been requested and returns its current status.
pub(crate) fn request_module_status() -> ModuleStatus {
    apply_stamped_if_needed();
    let (status, effect) = LOADER.with(|cell| {
        let mut loader = cell.borrow_mut();
        if loader.machine.ready_module().is_some() {
            return (ModuleStatus::Ready, None);
        }
        if loader.machine.is_failed() {
            return (ModuleStatus::Failed, None);
        }
        let eff = loader.machine.step(ModuleEvent::Request);
        (ModuleStatus::Pending, eff)
    });
    run_effect(effect);
    status
}

fn run_effect(effect: Option<ModuleEffect>) {
    match effect {
        None => {}
        Some(ModuleEffect::StartFetch { attempt, url }) => {
            spawn_local(async move {
                let event = match fetch_and_compile(url).await {
                    Some(module) => ModuleEvent::Loaded { attempt, module },
                    None => ModuleEvent::LoadFailed { attempt },
                };
                let next = LOADER.with(|cell| cell.borrow_mut().machine.step(event));
                run_effect(next);
            });
        }
        Some(ModuleEffect::NotifyReady) => {
            let ready_mod = LOADER.with(|cell| cell.borrow().machine.ready_module().cloned());
            if let Some(module) = ready_mod {
                crate::bridge::start_with_module(module);
            }
            bump_ready_generation();
            notify_waker();
        }
        Some(ModuleEffect::ResetForNewUrl) => {
            crate::bridge::reset();
        }
    }
}

fn reflect_str(obj: &JsValue, key: &str) -> Option<String> {
    Reflect::get(obj, &JsValue::from_str(key))
        .ok()
        .and_then(|v| v.as_string())
}

fn validate_compiled_module(module: &WebAssembly::Module) -> bool {
    let exports = WebAssembly::Module::exports(module);
    let mut mask = 0u32;
    for i in 0..exports.length() {
        let entry = exports.get(i);
        if let (Some(name), Some(kind)) = (reflect_str(&entry, "name"), reflect_str(&entry, "kind"))
        {
            mask |= required_export_bit(&name, &kind);
        }
    }
    if mask != ALL_EXPORTS_MASK {
        return false;
    }

    let imports = WebAssembly::Module::imports(module);
    for i in 0..imports.length() {
        let entry = imports.get(i);
        let module_name = reflect_str(&entry, "module").unwrap_or_default();
        let name = reflect_str(&entry, "name").unwrap_or_default();
        let kind = reflect_str(&entry, "kind").unwrap_or_default();
        if !is_supported_import(&module_name, &name, &kind) {
            return false;
        }
    }
    true
}

async fn fetch_and_compile(url: String) -> Option<WebAssembly::Module> {
    let window = web_sys::window()?;
    let init = RequestInit::new();
    init.set_method("GET");
    init.set_mode(RequestMode::Cors);

    let resp_val = JsFuture::from(window.fetch_with_str_and_init(&url, &init))
        .await
        .ok()?;
    let response: Response = resp_val.dyn_into().ok()?;
    if !response.ok() {
        return None;
    }

    let ab_promise = response.array_buffer().ok()?;
    let buf: ArrayBuffer = JsFuture::from(ab_promise).await.ok()?.dyn_into().ok()?;
    if !has_valid_wasm_header(&buf) {
        return None;
    }
    let instrumented: Uint8Array = instrument_highlights_fuel(&Uint8Array::new(buf.as_ref())).dyn_into().ok()?;
    let module = JsFuture::from(WebAssembly::compile(instrumented.as_ref()))
        .await
        .ok()?
        .dyn_into::<WebAssembly::Module>()
        .ok()?;
    validate_compiled_module(&module).then_some(module)
}

fn has_valid_wasm_header(buf: &ArrayBuffer) -> bool {
    let total = buf.byte_length() as usize;
    if total < MIN_WASM_BYTES || total > MAX_WASM_BYTES {
        return false;
    }
    let mut magic = [0u8; 4];
    Uint8Array::new_with_byte_offset_and_length(buf.as_ref(), 0, 4).copy_to(&mut magic);
    is_valid_wasm_header(&magic, total)
}

fn read_guest_id_check(
    mem_slot: &Rc<RefCell<Option<WebAssembly::Memory>>>,
    ptr: i32,
    len: i32,
    check: fn(&mut [u8], i32, i32) -> i32,
) -> i32 {
    let Ok(guard) = mem_slot.try_borrow() else { return 0 };
    let Some(memory) = guard.as_ref() else { return 0 };
    let (at, byte_len) = (ptr as u32, len as u32);
    if byte_len == 0 {
        return 0;
    }
    let buf = memory.buffer();
    let view = Uint8Array::new(&buf);
    let Some(end) = at.checked_add(byte_len).filter(|&e| e <= view.length()) else {
        return 0;
    };
    let slice = view.subarray(at, end);
    if byte_len <= 4 {
        let mut scratch = [0u8; 4];
        let n = byte_len as usize;
        slice.copy_to(&mut scratch[..n]);
        check(&mut scratch[..n], 0, len)
    } else {
        let mut scratch = Vec::new();
        if scratch.try_reserve_exact(byte_len as usize).is_err() {
            return 0;
        }
        scratch.resize(byte_len as usize, 0);
        slice.copy_to(&mut scratch);
        check(&mut scratch, 0, len)
    }
}

fn get_export_fn(exports: &Object, name: &str) -> Option<Function> {
    Reflect::get(exports, &JsValue::from_str(name))
        .ok()?
        .dyn_into()
        .ok()
}

fn instantiate_wasm(module: &WebAssembly::Module) -> Option<Wasm> {
    let mem_slot: Rc<RefCell<Option<WebAssembly::Memory>>> = Rc::new(RefCell::new(None));
    let start_mem = Rc::clone(&mem_slot);
    let is_id_start = Closure::<dyn Fn(i32, i32) -> i32>::new(move |ptr: i32, len: i32| {
        read_guest_id_check(&start_mem, ptr, len, crate::env::is_id_start)
    });
    let cont_mem = Rc::clone(&mem_slot);
    let is_id_continue = Closure::<dyn Fn(i32, i32) -> i32>::new(move |ptr: i32, len: i32| {
        read_guest_id_check(&cont_mem, ptr, len, crate::env::is_id_continue)
    });
    let fence_language = Closure::<dyn Fn(i32, i32) -> i32>::new(|_, _| 0);
    let fence_lex = Closure::<dyn Fn(i32, i32, i32, i32, i32, i32) -> i32>::new(|_, _, _, _, _, _| 0);
    let lex_line = Closure::<dyn Fn(i32, i32, i32, i32, i32) -> i32>::new(|_, _, _, _, _| 0);

    let env_obj = Object::new();
    Reflect::set(&env_obj, &JsValue::from_str("is_id_start"), is_id_start.as_ref()).ok()?;
    Reflect::set(&env_obj, &JsValue::from_str("is_id_continue"), is_id_continue.as_ref()).ok()?;
    Reflect::set(&env_obj, &JsValue::from_str("fence_language"), fence_language.as_ref()).ok()?;
    Reflect::set(&env_obj, &JsValue::from_str("fence_lex"), fence_lex.as_ref()).ok()?;
    Reflect::set(&env_obj, &JsValue::from_str("lex_line"), lex_line.as_ref()).ok()?;
    let imports = Object::new();
    Reflect::set(&imports, &JsValue::from_str("env"), &env_obj).ok()?;

    let instance = WebAssembly::Instance::new(module, &imports).ok()?;
    let exports = instance.exports();
    let memory: WebAssembly::Memory = Reflect::get(&exports, &JsValue::from_str("memory"))
        .ok()?
        .dyn_into()
        .ok()?;
    let input_ptr_global = Reflect::get(&exports, &JsValue::from_str("inputPtr")).ok()?;
    let input_ptr = Reflect::get(&input_ptr_global, &JsValue::from_str("value"))
        .ok()?
        .as_f64()
        .filter(|n| n.is_finite() && *n >= 0.0 && *n <= f64::from(u32::MAX))
        .map(|n| n as u32 as usize)?;
    let fuel: WebAssembly::Global = Reflect::get(&exports, &JsValue::from_str("fuel"))
        .ok()?
        .dyn_into()
        .ok()?;
    let raw = memory.buffer();
    let view = Uint8Array::new(&raw);
    let (start, end) = validate_guest_range(
        view.length() as usize,
        crate::rt::ALIAS_TABLE_OFFSET,
        crate::rt::ALIAS_TABLE_LEN,
    )?;
    let mut table = [0u8; crate::rt::ALIAS_TABLE_LEN];
    let sub = view.subarray(start, end);
    sub.copy_to(&mut table);
    if !crate::rt::disable_embedded_aliases_in_table(&mut table) {
        return None;
    }
    sub.copy_from(&table);
    *mem_slot.borrow_mut() = Some(memory.clone());

    let js_inst = JsInstance {
        memory,
        fuel,
        input_ptr,
        live_stage: get_export_fn(&exports, "liveStage")?,
        live_init_doc: get_export_fn(&exports, "liveInitDoc")?,
        live_apply_edits: get_export_fn(&exports, "liveApplyEdits")?,
        live_run: get_export_fn(&exports, "liveRun")?,
        live_line_count: get_export_fn(&exports, "liveLineCount")?,
        live_line_len: get_export_fn(&exports, "liveLineLen")?,
        live_line_byte_len: get_export_fn(&exports, "liveLineByteLen")?,
        live_line_text_ptr: get_export_fn(&exports, "liveLineTextPtr")?,
        live_line_flags: get_export_fn(&exports, "liveLineFlags")?,
        live_line_tok_ptr: get_export_fn(&exports, "liveLineTokPtr")?,
        live_line_tok_count: get_export_fn(&exports, "liveLineTokCount")?,
        live_changes_ptr: get_export_fn(&exports, "liveChangesPtr")?,
        live_stats: get_export_fn(&exports, "liveStats")?,
        highlight: get_export_fn(&exports, "highlight")?,
        highlight_stream: get_export_fn(&exports, "highlightStream")?,
        mem_slot,
        _is_id_start: is_id_start,
        _is_id_continue: is_id_continue,
        _fence_language: fence_language,
        _fence_lex: fence_lex,
        _lex_line: lex_line,
    };

    let mut id = NEXT_INSTANCE_ID.fetch_add(1, Ordering::Relaxed);
    if id == 0 {
        id = NEXT_INSTANCE_ID.fetch_add(1, Ordering::Relaxed);
    }
    INSTANCES.with(|cell| {
        cell.borrow_mut().insert(id, js_inst);
    });
    Some(Wasm {
        id,
        stage_buf: Vec::new(),
        line_buf: Vec::new(),
        aux_buf: Vec::new(),
        poisoned: false,
    })
}

fn guest_byte_len(memory: &WebAssembly::Memory) -> usize {
    let buf = memory.buffer();
    if let Some(ab) = buf.dyn_ref::<ArrayBuffer>() {
        ab.byte_length() as usize
    } else {
        Uint8Array::new(&buf).length() as usize
    }
}

fn validate_guest_range(guest_len: usize, start: usize, len: usize) -> Option<(u32, u32)> {
    let end = start.checked_add(len)?;
    if end > guest_len {
        return None;
    }
    Some((u32::try_from(start).ok()?, u32::try_from(end).ok()?))
}

fn ensure_guest_capacity_checked(memory: &WebAssembly::Memory, needed_bytes: usize) -> bool {
    let cur_bytes = guest_byte_len(memory);
    if needed_bytes <= cur_bytes {
        return true;
    }
    let Ok(delta) = u32::try_from(needed_bytes.div_ceil(PAGE).saturating_sub(cur_bytes.div_ceil(PAGE)))
    else {
        return false;
    };
    delta == 0 || memory.grow(delta) != u32::MAX
}

fn write_guest_bytes_checked(memory: &WebAssembly::Memory, start: usize, bytes: &[u8]) -> bool {
    if bytes.is_empty() {
        return true;
    }
    let buf = memory.buffer();
    let view = Uint8Array::new(&buf);
    let Some((start_u32, end_u32)) = validate_guest_range(view.length() as usize, start, bytes.len())
    else {
        return false;
    };
    view.subarray(start_u32, end_u32).copy_from(bytes);
    true
}

fn prepare_scratch_fallible(buf: &mut Vec<u8>, len: usize) -> Option<&mut [u8]> {
    if len <= SCRATCH_MAX_KEEP && buf.capacity() > SCRATCH_MAX_KEEP {
        buf.clear();
        buf.shrink_to(SCRATCH_MAX_KEEP);
    }
    if len > buf.len() {
        buf.try_reserve(len - buf.len()).ok()?;
    }
    buf.resize(len, 0);
    Some(&mut buf[..len])
}

fn shrink_scratch_after_use(buf: &mut Vec<u8>) {
    buf.clear();
    if buf.capacity() > SCRATCH_MAX_KEEP {
        buf.shrink_to(SCRATCH_MAX_KEEP);
    }
}

fn js_i32(val: i32) -> JsValue {
    JsValue::from_f64(f64::from(val))
}

fn to_i32(val: JsValue) -> i32 {
    val.as_f64()
        .map(|n| n as i32)
        .unwrap_or_else(|| crate::rt::trap())
}

fn with_instance<R>(id: u64, f: impl FnOnce(&JsInstance) -> R) -> R {
    INSTANCES.with(|cell| {
        let map = cell.borrow();
        let inst = map.get(&id).unwrap_or_else(|| crate::rt::trap());
        f(inst)
    })
}

/// Validates `(start, len)` against current guest memory FIRST, then fallibly reserves `buf` and
/// copies only the validated range.
fn read_guest_into(id: u64, buf: &mut Vec<u8>, start: usize, len: usize) -> Option<&[u8]> {
    if len == 0 {
        return Some(&[]);
    }
    let ok = with_instance(id, |inst| {
        let raw = inst.memory.buffer();
        let view = Uint8Array::new(&raw);
        let (s, e) = validate_guest_range(view.length() as usize, start, len)?;
        let dst = prepare_scratch_fallible(buf, len)?;
        view.subarray(s, e).copy_to(dst);
        Some(())
    });
    ok.map(|()| &buf[..len])
}

/// Handle to one isolated browser `WebAssembly.Instance` of `vendor/highlights.wasm` with zero
/// full-arena host shadow copy.
///
/// Storing the JS instance handle in a thread-local table keyed by `id` keeps `Wasm` `Send` under
/// `#![forbid(unsafe_code)]`, preserving `HighlightSession: Send` across all targets.
pub(crate) struct Wasm {
    id: u64,
    stage_buf: Vec<u8>,
    line_buf: Vec<u8>,
    aux_buf: Vec<u8>,
    poisoned: bool,
}

const _: fn() = || {
    fn assert_send<T: Send>() {}
    assert_send::<Wasm>();
};

impl Drop for Wasm {
    fn drop(&mut self) {
        if let Some(inst) =
            INSTANCES.with(|c| c.try_borrow_mut().ok().and_then(|mut m| m.remove(&self.id)))
        {
            inst.detach_mem_slot();
        }
    }
}

impl Wasm {
    /// Synchronously instantiates a fresh, memory-isolated `WebAssembly.Instance` when
    /// `highlights.wasm` is already compiled and validated; otherwise starts fetching and compiling it
    /// (if unloaded) and returns `None` so callers delegate to [`crate::Lang::AUTO`].
    pub(crate) fn try_new() -> Option<Wasm> {
        apply_stamped_if_needed();
        let (module, effect) = LOADER.with(|cell| {
            let mut loader = cell.borrow_mut();
            if let Some(module) = loader.machine.ready_module() {
                return (Some(module.clone()), None);
            }
            (None, loader.machine.step(ModuleEvent::Request))
        });
        if let Some(module) = module {
            return instantiate_wasm(&module);
        }
        run_effect(effect);
        None
    }

    fn trap_poisoned(&mut self) -> ! {
        self.poisoned = true;
        crate::rt::trap()
    }

    fn invoke(&mut self, f: impl FnOnce(&JsInstance) -> Result<JsValue, JsValue>) -> JsValue {
        if self.poisoned {
            crate::rt::trap();
        }
        let result = with_instance(self.id, |inst| {
            let budget = crate::rt::fuel_budget(guest_byte_len(&inst.memory)).min(i64::from(i32::MAX));
            inst.fuel.set_value(&JsValue::from_f64(budget as f64));
            f(inst)
        });
        match result {
            Ok(v) => v,
            Err(_) => self.trap_poisoned(),
        }
    }

    /// True right after a call trapped because it ran out of fuel (until the next call refuels).
    pub(crate) fn out_of_fuel(&self) -> bool {
        with_instance(self.id, |inst| inst.fuel.value().as_f64().is_some_and(|v| v < 0.0))
    }

    fn call0_i32(&mut self, select: fn(&JsInstance) -> &Function) -> i32 {
        to_i32(self.invoke(|inst| select(inst).call0(&JsValue::UNDEFINED)))
    }

    fn call1_i32(&mut self, select: fn(&JsInstance) -> &Function, a0: i32) -> i32 {
        to_i32(self.invoke(|inst| select(inst).call1(&JsValue::UNDEFINED, &js_i32(a0))))
    }

    /// True linear memory owned by the browser `WebAssembly.Memory` plus small local scratch.
    pub(crate) fn memory_bytes(&self) -> usize {
        with_instance(self.id, |inst| guest_byte_len(&inst.memory))
            .saturating_add(self.rust_heap_bytes())
    }

    /// Rust-allocator heap bytes owned directly by this wrapper (excluding browser-owned
    /// `WebAssembly.Memory` linear memory so `procwatch::Gauge::heap` only counts Rust heap).
    pub(crate) fn rust_heap_bytes(&self) -> usize {
        self.stage_buf
            .capacity()
            .saturating_add(self.line_buf.capacity())
            .saturating_add(self.aux_buf.capacity())
    }

    /// Copies `bytes` directly into guest linear memory at `ptr` (zero intermediate host mirror),
    /// poisoning the instance if `ptr..ptr+bytes.len()` is out of guest bounds.
    pub(crate) fn write_staged(&mut self, ptr: usize, bytes: &[u8]) {
        if self.poisoned {
            crate::rt::trap();
        }
        let ok = with_instance(self.id, |inst| write_guest_bytes_checked(&inst.memory, ptr, bytes));
        if !ok {
            self.trap_poisoned();
        }
    }

    /// Validates `(ptr, len)` against current guest memory FIRST, then returns a small scratch
    /// staging buffer for callers assembling multi-part payloads (such as `live_apply_edits`)
    /// before calling [`commit_staged`](Self::commit_staged).
    pub(crate) fn stage_slice_mut(&mut self, ptr: usize, len: usize) -> &mut [u8] {
        if self.poisoned {
            crate::rt::trap();
        }
        let valid = with_instance(self.id, |inst| {
            validate_guest_range(guest_byte_len(&inst.memory), ptr, len).is_some()
        });
        if !valid {
            self.trap_poisoned();
        }
        if prepare_scratch_fallible(&mut self.stage_buf, len).is_none() {
            self.trap_poisoned();
        }
        &mut self.stage_buf[..len]
    }

    /// Copies the staged scratch buffer into guest linear memory at `ptr` and shrinks scratch
    /// back down to `<= 64 KiB` hysteresis, poisoning on any bounds failure.
    pub(crate) fn commit_staged(&mut self, ptr: usize, len: usize) {
        if self.poisoned || len > self.stage_buf.len() {
            self.trap_poisoned();
        }
        let ok = with_instance(self.id, |inst| {
            write_guest_bytes_checked(&inst.memory, ptr, &self.stage_buf[..len])
        });
        shrink_scratch_after_use(&mut self.stage_buf);
        if !ok {
            self.trap_poisoned();
        }
    }

    /// Reads `len` bytes at `start` directly from guest `WebAssembly.Memory` into `aux_buf`,
    /// validating bounds before allocating.
    pub(crate) fn read_guest(&mut self, start: usize, len: usize) -> Option<&[u8]> {
        if self.poisoned {
            return None;
        }
        read_guest_into(self.id, &mut self.aux_buf, start, len)
    }

    /// Reads `N` fixed bytes directly onto the stack (zero heap allocation).
    pub(crate) fn read_guest_fixed<const N: usize>(&self, start: usize) -> Option<[u8; N]> {
        if self.poisoned {
            return None;
        }
        let mut out = [0u8; N];
        let ok = with_instance(self.id, |inst| {
            let buf = inst.memory.buffer();
            let view = Uint8Array::new(&buf);
            let (s, e) = validate_guest_range(view.length() as usize, start, N)?;
            view.subarray(s, e).copy_to(&mut out);
            Some(())
        });
        ok.map(|()| out)
    }

    /// Reads one line's UTF-8 text directly from guest `WebAssembly.Memory` into `line_buf`,
    /// validating bounds before allocating.
    pub(crate) fn read_line_bytes(&mut self, ptr: usize, len: usize) -> Option<&[u8]> {
        if self.poisoned {
            return None;
        }
        read_guest_into(self.id, &mut self.line_buf, ptr, len)
    }

    /// Validates both `(text_ptr, text_len)` and `(tok_ptr, tok_len)` against guest linear memory
    /// FIRST, then reads both in a single `WebAssembly.Memory.buffer` view into `line_buf` and
    /// `aux_buf` (typically `< 200 B` per line).
    pub(crate) fn read_line_and_tokens(
        &mut self,
        text_ptr: usize,
        text_len: usize,
        tok_ptr: usize,
        tok_len: usize,
    ) -> Option<(&[u8], &[u8])> {
        if self.poisoned {
            return None;
        }
        let ok = with_instance(self.id, |inst| {
            let buf = inst.memory.buffer();
            let view = Uint8Array::new(&buf);
            let guest_len = view.length() as usize;
            let (ts, te) = validate_guest_range(guest_len, text_ptr, text_len)?;
            let (ks, ke) = validate_guest_range(guest_len, tok_ptr, tok_len)?;
            let text_dst = prepare_scratch_fallible(&mut self.line_buf, text_len)?;
            let tok_dst = prepare_scratch_fallible(&mut self.aux_buf, tok_len)?;
            if text_len > 0 {
                view.subarray(ts, te).copy_to(text_dst);
            }
            if tok_len > 0 {
                view.subarray(ks, ke).copy_to(tok_dst);
            }
            Some(())
        });
        ok.map(|()| (&self.line_buf[..text_len], &self.aux_buf[..tok_len]))
    }

    /// Runs one-shot `highlight()` directly against guest memory and returns the raw 8-byte
    /// `(utf16_end, token_type)` record slice in `aux_buf`.
    pub(crate) fn highlight_records(&mut self, lang: crate::Lang, src: &str) -> &[u8] {
        if self.poisoned
            || lang.0 == 0
            || lang.is_disabled()
            || (lang.0 as usize) >= crate::langs::NAME_COUNT
        {
            crate::rt::trap();
        }
        let input_ptr = with_instance(self.id, |inst| inst.input_ptr);
        let len = src.len();
        let Some(need) = input_ptr
            .checked_add(len)
            .and_then(|n| n.checked_add(crate::SLACK))
            .and_then(|n| n.div_ceil(PAGE).checked_mul(PAGE))
        else {
            self.trap_poisoned();
        };
        let Ok(len_u32) = u32::try_from(len) else {
            self.trap_poisoned();
        };
        let mut header = [0u8; 6];
        header[0] = lang.0;
        header[1] = crate::RECORDS;
        header[2..6].copy_from_slice(&len_u32.to_le_bytes());

        let wrote = with_instance(self.id, |inst| {
            ensure_guest_capacity_checked(&inst.memory, need)
                && write_guest_bytes_checked(&inst.memory, 0, &header)
                && write_guest_bytes_checked(&inst.memory, input_ptr, src.as_bytes())
                && write_guest_bytes_checked(&inst.memory, input_ptr + len, &[0u8])
        });
        if !wrote {
            self.trap_poisoned();
        }
        drop(self.invoke(|inst| inst.highlight.call0(&JsValue::UNDEFINED)));

        let Some(out_hdr) = self.read_guest_fixed::<8>(6) else {
            self.trap_poisoned();
        };
        let out_ptr = u32::from_le_bytes([out_hdr[0], out_hdr[1], out_hdr[2], out_hdr[3]]) as usize;
        let out_len = u32::from_le_bytes([out_hdr[4], out_hdr[5], out_hdr[6], out_hdr[7]]) as usize;
        if read_guest_into(self.id, &mut self.aux_buf, out_ptr, out_len).is_none() {
            self.trap_poisoned();
        }
        &self.aux_buf[..out_len]
    }

    pub(crate) fn live_stage(&mut self, a0: i32) -> i32 { self.call1_i32(|i| &i.live_stage, a0) }
    pub(crate) fn live_line_count(&mut self) -> i32 { self.call0_i32(|i| &i.live_line_count) }
    pub(crate) fn live_line_len(&mut self, a0: i32) -> i32 { self.call1_i32(|i| &i.live_line_len, a0) }
    pub(crate) fn live_line_byte_len(&mut self, a0: i32) -> i32 { self.call1_i32(|i| &i.live_line_byte_len, a0) }
    pub(crate) fn live_line_text_ptr(&mut self, a0: i32) -> i32 { self.call1_i32(|i| &i.live_line_text_ptr, a0) }
    pub(crate) fn live_line_flags(&mut self, a0: i32) -> i32 { self.call1_i32(|i| &i.live_line_flags, a0) }
    pub(crate) fn live_line_tok_ptr(&mut self, a0: i32) -> i32 { self.call1_i32(|i| &i.live_line_tok_ptr, a0) }
    pub(crate) fn live_line_tok_count(&mut self, a0: i32) -> i32 { self.call1_i32(|i| &i.live_line_tok_count, a0) }
    pub(crate) fn live_changes_ptr(&mut self) -> i32 { self.call0_i32(|i| &i.live_changes_ptr) }
    pub(crate) fn live_stats(&mut self, a0: i32) -> i32 { self.call1_i32(|i| &i.live_stats, a0) }

    pub(crate) fn live_init_doc(&mut self, a0: i32, a1: i32, a2: i32) {
        if !u8::try_from(a2).is_ok_and(|id| {
            id != 0
                && !crate::is_disabled_lang_id(id)
                && (id as usize) < crate::langs::NAME_COUNT
        }) {
            crate::rt::trap();
        }
        drop(self.invoke(|i| i.live_init_doc.call3(&JsValue::UNDEFINED, &js_i32(a0), &js_i32(a1), &js_i32(a2))));
    }

    pub(crate) fn live_apply_edits(&mut self, a0: i32, a1: i32) {
        drop(self.invoke(|i| i.live_apply_edits.call2(&JsValue::UNDEFINED, &js_i32(a0), &js_i32(a1))));
    }

    pub(crate) fn live_run(&mut self, a0: i32, a1: i32, a2: i32) -> i32 {
        to_i32(self.invoke(|i| i.live_run.call3(&JsValue::UNDEFINED, &js_i32(a0), &js_i32(a1), &js_i32(a2))))
    }
}