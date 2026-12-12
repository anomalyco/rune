//! Browser `wasm32-unknown-unknown` host executing `vendor/highlights.wasm` natively via the
//! browser's `WebAssembly` engine instead of compiling the generated Rust translation into the
//! main application module.
//!
//! - On the first non-`PLAIN`, non-`AUTO` highlight/session request, fetches `highlights.wasm`
//!   (configurable via [`crate::set_web_highlights_url`]), compiles it with
//!   `WebAssembly.compileStreaming` when available (falling back to `Response.arrayBuffer` +
//!   `\0asm` header validation + `WebAssembly.compile` if streaming/MIME checks fail), and
//!   validates all required exports and imports before transitioning to ready.
//! - Zero shadow copy: never mirrors `WebAssembly.Memory` into a host `Vec<u8>`. Writes staged
//!   input directly to guest linear memory (keeping only small `<= 64 KiB` hysteresis scratch
//!   buffers for batched edits and per-line UTF-8 / token slice reads) and reports true
//!   `guest_byte_len(&inst.memory)` from [`Wasm::memory_bytes`].
//! - Single pooled `WebAssembly.Instance` (`IDLE_INSTANCE`, dropped whenever
//!   `guest_byte_len > 2 MiB`): shared across `Highlighter::highlight` fallback calls and newly
//!   opened `HighlightSession`s, and reclaimed immediately when a settled session calls
//!   `freeze_if_ready()` or `clear_idle_instance()` runs at rest.

use std::cell::RefCell;
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use js_sys::{ArrayBuffer, Function, Object, Promise, Reflect, Uint8Array, WebAssembly};
use rustc_hash::FxHashMap;
use wasm_bindgen::closure::Closure;
use wasm_bindgen::{JsCast, JsValue};
use wasm_bindgen_futures::JsFuture;
use web_sys::{RequestInit, RequestMode, Response};

use crate::rt::PAGE;
use crate::web_state::{
    ALL_EXPORTS_MASK, MAX_WASM_BYTES, MIN_WASM_BYTES, ModuleEffect, ModuleEvent, ModuleMachine,
    WORKER_RECYCLE_MEMORY_BYTES, bump_ready_generation, is_supported_import, is_valid_wasm_header,
    required_export_bit,
};

/// Maximum scratch capacity (`64 KiB`) retained on `Wasm` across small staging/line reads.
const SCRATCH_MAX_KEEP: usize = 64 * 1024;

/// Maximum guest linear memory (`2 MiB`) an idle recycled `WebAssembly.Instance` may retain.
const IDLE_MAX_BYTES: usize = WORKER_RECYCLE_MEMORY_BYTES;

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
    module_gen: u64,
    waker: Option<Arc<dyn Fn() + Send + Sync + 'static>>,
}

struct JsInstance {
    memory: WebAssembly::Memory,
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
    /// Single reusable `WebAssembly.Instance` slot (`<= 2 MiB` linear memory) shared across
    /// one-shot `Highlighter` fallback calls and newly opened `HighlightSession`s.
    static IDLE_INSTANCE: RefCell<Option<(u64, JsInstance)>> = const { RefCell::new(None) };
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

/// Drops any parked idle `WebAssembly.Instance` so resting apps retain zero resident instances.
pub(crate) fn clear_idle_instance() {
    let old = IDLE_INSTANCE.with(|cell| cell.try_borrow_mut().ok().and_then(|mut s| s.take()));
    if let Some((_, inst)) = old {
        inst.detach_mem_slot();
    }
}

/// Ensures `highlights.wasm` fetch/compilation has been requested and returns its current status.
pub(crate) fn request_module_status() -> ModuleStatus {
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
            wasm_bindgen_futures::spawn_local(async move {
                let event = match fetch_and_compile(url).await {
                    Some(module) => ModuleEvent::Loaded { attempt, module },
                    None => ModuleEvent::LoadFailed { attempt },
                };
                let next = LOADER.with(|cell| cell.borrow_mut().machine.step(event));
                run_effect(next);
            });
        }
        Some(ModuleEffect::NotifyReady) => {
            let ready_mod = LOADER.with(|cell| {
                let mut loader = cell.borrow_mut();
                loader.module_gen = loader.module_gen.wrapping_add(1).max(1);
                loader.machine.ready_module().cloned()
            });
            clear_idle_instance();
            if let Some(module) = ready_mod {
                crate::bridge::start_with_module(module);
            }
            bump_ready_generation();
            notify_waker();
        }
        Some(ModuleEffect::ResetForNewUrl) => {
            LOADER.with(|cell| {
                let mut loader = cell.borrow_mut();
                loader.module_gen = loader.module_gen.wrapping_add(1).max(1);
            });
            clear_idle_instance();
            crate::bridge::reset();
        }
    }
}

fn reflect_str(obj: &JsValue, key: &str) -> Option<String> {
    Reflect::get(obj, &JsValue::from_str(key))
        .ok()
        .and_then(|v| v.as_string())
}

fn supports_compile_streaming() -> bool {
    let global = js_sys::global();
    let Ok(wasm_ns) = Reflect::get(&global, &JsValue::from_str("WebAssembly")) else {
        return false;
    };
    wasm_ns.is_object()
        && Reflect::get(&wasm_ns, &JsValue::from_str("compileStreaming"))
            .is_ok_and(|v| v.is_instance_of::<Function>())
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

    // Prefer streaming compilation on a cloned response when the host exposes
    // `WebAssembly.compileStreaming`, falling back to `arrayBuffer` + `WebAssembly.compile`
    // without a second network request if MIME checks reject or streaming is absent.
    if supports_compile_streaming()
        && let Ok(cloned) = response.clone()
    {
        let resolved = Promise::resolve(cloned.as_ref());
        if let Ok(val) = JsFuture::from(WebAssembly::compile_streaming(&resolved)).await
            && let Ok(module) = val.dyn_into::<WebAssembly::Module>()
        {
            return validate_compiled_module(&module).then_some(module);
        }
    }

    let ab_promise = response.array_buffer().ok()?;
    let buf: ArrayBuffer = JsFuture::from(ab_promise).await.ok()?.dyn_into().ok()?;
    if !has_valid_wasm_header(&buf) {
        return None;
    }
    let module = JsFuture::from(WebAssembly::compile(buf.as_ref()))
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
        let mut scratch = vec![0u8; byte_len as usize];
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

fn register_instance(module_gen: u64, js_inst: JsInstance) -> Wasm {
    let mut id = NEXT_INSTANCE_ID.fetch_add(1, Ordering::Relaxed);
    if id == 0 {
        id = NEXT_INSTANCE_ID.fetch_add(1, Ordering::Relaxed);
    }
    INSTANCES.with(|cell| {
        cell.borrow_mut().insert(id, js_inst);
    });
    Wasm {
        id,
        module_gen,
        stage_buf: Vec::new(),
        line_buf: Vec::new(),
        aux_buf: Vec::new(),
        poisoned: false,
        mid_line: false,
    }
}

fn instantiate_wasm(module: &WebAssembly::Module, module_gen: u64) -> Option<Wasm> {
    let mem_slot: Rc<RefCell<Option<WebAssembly::Memory>>> = Rc::new(RefCell::new(None));
    let start_mem = Rc::clone(&mem_slot);
    let is_id_start = Closure::<dyn Fn(i32, i32) -> i32>::new(move |ptr: i32, len: i32| {
        read_guest_id_check(&start_mem, ptr, len, crate::env::is_id_start)
    });
    let cont_mem = Rc::clone(&mem_slot);
    let is_id_continue = Closure::<dyn Fn(i32, i32) -> i32>::new(move |ptr: i32, len: i32| {
        read_guest_id_check(&cont_mem, ptr, len, crate::env::is_id_continue)
    });

    let env_obj = Object::new();
    Reflect::set(&env_obj, &JsValue::from_str("is_id_start"), is_id_start.as_ref()).ok()?;
    Reflect::set(&env_obj, &JsValue::from_str("is_id_continue"), is_id_continue.as_ref()).ok()?;
    let imports = Object::new();
    Reflect::set(&imports, &JsValue::from_str("env"), &env_obj).ok()?;

    let instance = WebAssembly::Instance::new(module, &imports).ok()?;
    let exports = instance.exports();
    let memory: WebAssembly::Memory = Reflect::get(&exports, &JsValue::from_str("memory"))
        .ok()?
        .dyn_into()
        .ok()?;
    *mem_slot.borrow_mut() = Some(memory.clone());

    let js_inst = JsInstance {
        memory,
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
    };
    Some(register_instance(module_gen, js_inst))
}

fn guest_byte_len(memory: &WebAssembly::Memory) -> usize {
    let buf = memory.buffer();
    if let Some(ab) = buf.dyn_ref::<ArrayBuffer>() {
        ab.byte_length() as usize
    } else {
        Uint8Array::new(&buf).length() as usize
    }
}

fn ensure_guest_capacity(memory: &WebAssembly::Memory, needed_bytes: usize) {
    let cur_bytes = guest_byte_len(memory);
    if needed_bytes <= cur_bytes {
        return;
    }
    let delta = u32::try_from(needed_bytes.div_ceil(PAGE).saturating_sub(cur_bytes.div_ceil(PAGE)))
        .unwrap_or_else(|_| crate::rt::trap());
    if delta > 0 && memory.grow(delta) == u32::MAX {
        crate::rt::trap();
    }
}

fn write_guest_bytes(memory: &WebAssembly::Memory, start: usize, bytes: &[u8]) {
    if bytes.is_empty() {
        return;
    }
    let end = start.checked_add(bytes.len()).unwrap_or_else(|| crate::rt::trap());
    let buf = memory.buffer();
    let view = Uint8Array::new(&buf);
    if end > view.length() as usize {
        crate::rt::trap();
    }
    let start_u32 = u32::try_from(start).unwrap_or_else(|_| crate::rt::trap());
    let end_u32 = u32::try_from(end).unwrap_or_else(|_| crate::rt::trap());
    view.subarray(start_u32, end_u32).copy_from(bytes);
}

fn copy_from_view(view: &Uint8Array, start: usize, dst: &mut [u8]) -> bool {
    if dst.is_empty() {
        return true;
    }
    let Some(end) = start.checked_add(dst.len()).filter(|&e| e <= view.length() as usize) else {
        return false;
    };
    let (Ok(s), Ok(e)) = (u32::try_from(start), u32::try_from(end)) else {
        return false;
    };
    view.subarray(s, e).copy_to(dst);
    true
}

fn prepare_scratch(buf: &mut Vec<u8>, len: usize) -> &mut [u8] {
    if len <= SCRATCH_MAX_KEEP && buf.capacity() > SCRATCH_MAX_KEEP {
        buf.clear();
        buf.shrink_to(SCRATCH_MAX_KEEP);
    }
    buf.resize(len, 0);
    &mut buf[..len]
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

fn read_guest_into(id: u64, buf: &mut Vec<u8>, start: usize, len: usize) -> Option<&[u8]> {
    if len == 0 {
        return Some(&[]);
    }
    let dst = prepare_scratch(buf, len);
    let ok = with_instance(id, |inst| {
        let raw = inst.memory.buffer();
        copy_from_view(&Uint8Array::new(&raw), start, dst)
    });
    ok.then_some(&buf[..len])
}

/// Handle to one live browser `WebAssembly.Instance` of `vendor/highlights.wasm` with zero
/// full-arena host shadow copy.
///
/// Storing the JS instance handle in a thread-local table keyed by `id` keeps `Wasm` `Send` under
/// `#![forbid(unsafe_code)]`, preserving `HighlightSession: Send` across all targets. On `Drop`,
/// clean instances with `<= 2 MiB` linear memory recycle into `IDLE_INSTANCE` so consecutive
/// sessions and one-shot calls share one `WebAssembly.Instance`.
pub(crate) struct Wasm {
    id: u64,
    module_gen: u64,
    stage_buf: Vec<u8>,
    line_buf: Vec<u8>,
    aux_buf: Vec<u8>,
    poisoned: bool,
    mid_line: bool,
}

const _: fn() = || {
    fn assert_send<T: Send>() {}
    assert_send::<Wasm>();
};

impl Drop for Wasm {
    fn drop(&mut self) {
        let Some(inst) = INSTANCES.with(|c| c.try_borrow_mut().ok().and_then(|mut m| m.remove(&self.id))) else {
            return;
        };
        let current_gen = LOADER.with(|c| {
            c.try_borrow()
                .ok()
                .filter(|l| l.machine.ready_module().is_some())
                .map(|l| l.module_gen)
        });
        let can_recycle = !self.poisoned
            && !self.mid_line
            && current_gen == Some(self.module_gen)
            && guest_byte_len(&inst.memory) <= IDLE_MAX_BYTES;
        if can_recycle {
            let parked = IDLE_INSTANCE.with(|cell| {
                if let Ok(mut slot) = cell.try_borrow_mut()
                    && slot.is_none()
                {
                    *slot = Some((self.module_gen, inst));
                    return Ok(());
                }
                Err(inst)
            });
            if let Err(extra) = parked {
                extra.detach_mem_slot();
            }
        } else {
            inst.detach_mem_slot();
        }
    }
}

impl Wasm {
    /// Acquires a live `WebAssembly.Instance` from `IDLE_INSTANCE` (or instantiates one
    /// synchronously when `highlights.wasm` is compiled and validated); otherwise starts streaming
    /// compilation (if unloaded) and returns `None` so callers delegate to [`crate::Lang::AUTO`].
    pub(crate) fn try_new() -> Option<Wasm> {
        let (ready, effect) = LOADER.with(|cell| {
            let mut loader = cell.borrow_mut();
            if let Some(module) = loader.machine.ready_module() {
                return (Some((module.clone(), loader.module_gen)), None);
            }
            (None, loader.machine.step(ModuleEvent::Request))
        });
        if let Some((module, module_gen)) = ready {
            let recycled = IDLE_INSTANCE.with(|cell| {
                let mut slot = cell.borrow_mut();
                match slot.take() {
                    Some((inst_gen, inst))
                        if inst_gen == module_gen
                            && guest_byte_len(&inst.memory) <= IDLE_MAX_BYTES =>
                    {
                        Some(inst)
                    }
                    Some((_, stale)) => {
                        stale.detach_mem_slot();
                        None
                    }
                    None => None,
                }
            });
            if let Some(inst) = recycled {
                return Some(register_instance(module_gen, inst));
            }
            return instantiate_wasm(&module, module_gen);
        }
        run_effect(effect);
        None
    }

    fn invoke(&mut self, f: impl FnOnce(&JsInstance) -> Result<JsValue, JsValue>) -> JsValue {
        match with_instance(self.id, f) {
            Ok(v) => v,
            Err(_) => {
                self.poisoned = true;
                crate::rt::trap()
            }
        }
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
            .saturating_add(self.stage_buf.capacity())
            .saturating_add(self.line_buf.capacity())
            .saturating_add(self.aux_buf.capacity())
    }

    /// Records whether this live session is currently paused inside a sub-line `live_run` slice.
    pub(crate) fn set_mid_line(&mut self, mid_line: bool) {
        self.mid_line = mid_line;
    }

    /// Copies `bytes` directly into guest linear memory at `ptr` (zero intermediate host mirror).
    pub(crate) fn write_staged(&mut self, ptr: usize, bytes: &[u8]) {
        with_instance(self.id, |inst| write_guest_bytes(&inst.memory, ptr, bytes));
    }

    /// Returns a small scratch staging buffer for callers assembling multi-part payloads (such as
    /// `live_apply_edits`) before calling [`commit_staged`](Self::commit_staged).
    pub(crate) fn stage_slice_mut(&mut self, _ptr: usize, len: usize) -> &mut [u8] {
        prepare_scratch(&mut self.stage_buf, len)
    }

    /// Copies the staged scratch buffer into guest linear memory at `ptr` and shrinks scratch
    /// back down to `<= 64 KiB` hysteresis.
    pub(crate) fn commit_staged(&mut self, ptr: usize, len: usize) {
        if len > self.stage_buf.len() {
            self.poisoned = true;
            crate::rt::trap();
        }
        with_instance(self.id, |inst| {
            write_guest_bytes(&inst.memory, ptr, &self.stage_buf[..len]);
        });
        shrink_scratch_after_use(&mut self.stage_buf);
    }

    /// Reads `len` bytes at `start` directly from guest `WebAssembly.Memory` into `aux_buf`.
    pub(crate) fn read_guest(&mut self, start: usize, len: usize) -> Option<&[u8]> {
        read_guest_into(self.id, &mut self.aux_buf, start, len)
    }

    /// Reads `N` fixed bytes directly onto the stack (zero heap allocation).
    pub(crate) fn read_guest_fixed<const N: usize>(&self, start: usize) -> Option<[u8; N]> {
        let mut out = [0u8; N];
        let ok = with_instance(self.id, |inst| {
            let buf = inst.memory.buffer();
            copy_from_view(&Uint8Array::new(&buf), start, &mut out)
        });
        ok.then_some(out)
    }

    /// Reads one line's UTF-8 text directly from guest `WebAssembly.Memory` into `line_buf`.
    pub(crate) fn read_line_bytes(&mut self, ptr: usize, len: usize) -> Option<&[u8]> {
        read_guest_into(self.id, &mut self.line_buf, ptr, len)
    }

    /// Reads one line's UTF-8 text and raw token records in a single `WebAssembly.Memory.buffer`
    /// view directly into `line_buf` and `aux_buf` (typically `< 200 B` per line).
    pub(crate) fn read_line_and_tokens(
        &mut self,
        text_ptr: usize,
        text_len: usize,
        tok_ptr: usize,
        tok_len: usize,
    ) -> Option<(&[u8], &[u8])> {
        let text_dst = prepare_scratch(&mut self.line_buf, text_len);
        let tok_dst = prepare_scratch(&mut self.aux_buf, tok_len);
        let ok = with_instance(self.id, |inst| {
            let buf = inst.memory.buffer();
            let view = Uint8Array::new(&buf);
            copy_from_view(&view, text_ptr, text_dst) && copy_from_view(&view, tok_ptr, tok_dst)
        });
        ok.then_some((&self.line_buf[..text_len], &self.aux_buf[..tok_len]))
    }

    /// Runs one-shot `highlight()` directly against guest memory and returns the raw 8-byte
    /// `(utf16_end, token_type)` record slice in `aux_buf`.
    pub(crate) fn highlight_records(&mut self, lang: crate::Lang, src: &str) -> &[u8] {
        let len = src.len();
        let need = (1 + (len + crate::SLACK).div_ceil(PAGE)) * PAGE;
        let len_u32 = u32::try_from(len).unwrap_or_else(|_| crate::rt::trap());
        let mut header = [0u8; 6];
        header[0] = lang.0;
        header[1] = crate::RECORDS;
        header[2..6].copy_from_slice(&len_u32.to_le_bytes());

        with_instance(self.id, |inst| {
            ensure_guest_capacity(&inst.memory, need);
            write_guest_bytes(&inst.memory, 0, &header);
            write_guest_bytes(&inst.memory, crate::INPUT, src.as_bytes());
            write_guest_bytes(&inst.memory, crate::INPUT + len, &[0u8]);
        });
        drop(self.invoke(|inst| inst.highlight.call0(&JsValue::UNDEFINED)));

        let Some(out_hdr) = self.read_guest_fixed::<8>(6) else {
            self.poisoned = true;
            crate::rt::trap();
        };
        let out_ptr = u32::from_le_bytes([out_hdr[0], out_hdr[1], out_hdr[2], out_hdr[3]]) as usize;
        let out_len = u32::from_le_bytes([out_hdr[4], out_hdr[5], out_hdr[6], out_hdr[7]]) as usize;
        match read_guest_into(self.id, &mut self.aux_buf, out_ptr, out_len) {
            Some(bytes) => bytes,
            None => {
                self.poisoned = true;
                crate::rt::trap()
            }
        }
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
        self.mid_line = false;
        drop(self.invoke(|i| i.live_init_doc.call3(&JsValue::UNDEFINED, &js_i32(a0), &js_i32(a1), &js_i32(a2))));
    }

    pub(crate) fn live_apply_edits(&mut self, a0: i32, a1: i32) {
        drop(self.invoke(|i| i.live_apply_edits.call2(&JsValue::UNDEFINED, &js_i32(a0), &js_i32(a1))));
    }

    pub(crate) fn live_run(&mut self, a0: i32, a1: i32, a2: i32) -> i32 {
        to_i32(self.invoke(|i| i.live_run.call3(&JsValue::UNDEFINED, &js_i32(a0), &js_i32(a1), &js_i32(a2))))
    }
}