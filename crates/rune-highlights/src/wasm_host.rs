//! Browser `wasm32-unknown-unknown` host executing `vendor/highlights.wasm` natively via the
//! browser's `WebAssembly` engine instead of compiling the generated Rust translation into the
//! main application module.
//!
//! - On the first non-`PLAIN`, non-`AUTO` highlight/session request, fetches `highlights.wasm`
//!   (configurable via [`crate::set_web_highlights_url`]) and compiles it with
//!   `WebAssembly.compileStreaming` (falling back to `Response.arrayBuffer` + `\0asm` header
//!   validation + `WebAssembly.compile` if streaming/MIME checks fail).
//! - While loading or after failure, [`Wasm::try_new`] returns `None` so callers transparently
//!   delegate to [`crate::Lang::AUTO`] with zero blank flash and zero panics.
//! - Once compiled, [`Wasm::try_new`] instantiates `WebAssembly.Instance` synchronously, stores
//!   the live JS handle in a thread-local table keyed by `u64`, and exposes a `Send` [`Wasm`]
//!   handle with `#![forbid(unsafe_code)]` and an identical public method surface to native.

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
    MAX_WASM_BYTES, MIN_WASM_BYTES, ModuleEffect, ModuleEvent, ModuleMachine,
    bump_ready_generation, is_valid_wasm_header,
};

/// Initial linear memory pages declared by `vendor/highlights.wasm`.
const INITIAL_PAGES: usize = 3;

#[derive(Default)]
struct LoaderState {
    machine: ModuleMachine<WebAssembly::Module>,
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
    highlight_stream: Function,
    mem_slot: Rc<RefCell<Option<WebAssembly::Memory>>>,
    _is_id_start: Closure<dyn Fn(i32, i32) -> i32>,
    _is_id_continue: Closure<dyn Fn(i32, i32) -> i32>,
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
    LOADER.with(|cell| {
        cell.borrow_mut().waker = Some(waker);
    });
}

fn run_effect(effect: Option<ModuleEffect>) {
    match effect {
        None => {}
        Some(ModuleEffect::StartFetch { attempt, url }) => {
            wasm_bindgen_futures::spawn_local(async move {
                let outcome = fetch_and_compile(url).await;
                let event = match outcome {
                    Some(module) => ModuleEvent::Loaded { attempt, module },
                    None => ModuleEvent::LoadFailed { attempt },
                };
                let next = LOADER.with(|cell| cell.borrow_mut().machine.step(event));
                run_effect(next);
            });
        }
        Some(ModuleEffect::NotifyReady) => {
            bump_ready_generation();
            let waker = LOADER.with(|cell| cell.borrow().waker.clone());
            if let Some(wake) = waker {
                wake();
            }
        }
    }
}

async fn fetch_and_compile(url: String) -> Option<WebAssembly::Module> {
    let window = web_sys::window()?;
    let init = RequestInit::new();
    init.set_method("GET");
    init.set_mode(RequestMode::Cors);

    let fetch_promise = window.fetch_with_str_and_init(&url, &init);
    let resp_val = JsFuture::from(fetch_promise).await.ok()?;
    let response: Response = resp_val.dyn_into().ok()?;
    if !response.ok() {
        return None;
    }

    // Prefer streaming compilation on a cloned response so a MIME-type rejection (for example a
    // static file server returning `application/octet-stream`) falls back to `arrayBuffer` +
    // `WebAssembly.compile` without issuing a second network request.
    if let Ok(cloned) = response.clone() {
        let cloned_val: &JsValue = cloned.as_ref();
        let resolved = Promise::resolve(cloned_val);
        let stream_promise = WebAssembly::compile_streaming(&resolved);
        if let Ok(val) = JsFuture::from(stream_promise).await
            && let Ok(module) = val.dyn_into::<WebAssembly::Module>()
        {
            return Some(module);
        }
    }

    // Fallback: buffer the response, enforce the `\0asm` binary header and size bounds (rejecting
    // misrouted HTML/SPA error pages), then compile asynchronously.
    let ab_promise = response.array_buffer().ok()?;
    let buf: ArrayBuffer = JsFuture::from(ab_promise).await.ok()?.dyn_into().ok()?;
    if !has_valid_wasm_header(&buf) {
        return None;
    }
    let compile_promise = WebAssembly::compile(buf.as_ref());
    JsFuture::from(compile_promise)
        .await
        .ok()?
        .dyn_into::<WebAssembly::Module>()
        .ok()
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
    let Ok(guard) = mem_slot.try_borrow() else {
        return 0;
    };
    let Some(memory) = guard.as_ref() else {
        return 0;
    };
    let at = ptr as u32;
    let byte_len = len as u32;
    if byte_len == 0 {
        return 0;
    }
    let buf = memory.buffer();
    let view = Uint8Array::new(&buf);
    let total = view.length();
    let Some(end) = at.checked_add(byte_len) else {
        return 0;
    };
    if end > total {
        return 0;
    }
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

    let env_obj = Object::new();
    Reflect::set(
        &env_obj,
        &JsValue::from_str("is_id_start"),
        is_id_start.as_ref(),
    )
    .ok()?;
    Reflect::set(
        &env_obj,
        &JsValue::from_str("is_id_continue"),
        is_id_continue.as_ref(),
    )
    .ok()?;

    let imports = Object::new();
    Reflect::set(&imports, &JsValue::from_str("env"), &env_obj).ok()?;

    let instance = WebAssembly::Instance::new(module, &imports).ok()?;
    let exports = instance.exports();
    let memory: WebAssembly::Memory = Reflect::get(&exports, &JsValue::from_str("memory"))
        .ok()?
        .dyn_into()
        .ok()?;
    *mem_slot.borrow_mut() = Some(memory.clone());

    let mut mem = Vec::new();
    pull_all(&memory, &mut mem);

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

    let mut id = NEXT_INSTANCE_ID.fetch_add(1, Ordering::Relaxed);
    if id == 0 {
        id = NEXT_INSTANCE_ID.fetch_add(1, Ordering::Relaxed);
    }
    INSTANCES.with(|cell| {
        cell.borrow_mut().insert(id, js_inst);
    });
    Some(Wasm {
        id,
        mem,
        mem_dirty: false,
        staged: None,
    })
}

fn guest_byte_len(memory: &WebAssembly::Memory) -> usize {
    let buf = memory.buffer();
    Uint8Array::new(&buf).length() as usize
}

fn resize_mem_bounded(mem: &mut Vec<u8>, target: usize) {
    if target <= mem.len() {
        mem.truncate(target);
        return;
    }
    if target > mem.capacity() {
        let extra = target - mem.len();
        let slack = ((target / 4).min(32 * PAGE) / PAGE) * PAGE;
        let target_extra = extra.saturating_add(slack);
        if mem.try_reserve_exact(target_extra).is_err() {
            mem.reserve_exact(extra);
        }
    }
    mem.resize(target, 0);
}

fn sync_guest_len(memory: &WebAssembly::Memory, mem: &mut Vec<u8>) {
    let guest_len = guest_byte_len(memory);
    if guest_len != mem.len() {
        resize_mem_bounded(mem, guest_len);
    }
}

fn ensure_guest_capacity(memory: &WebAssembly::Memory, needed_bytes: usize) {
    let cur_bytes = guest_byte_len(memory);
    if needed_bytes <= cur_bytes {
        return;
    }
    let cur_pages = cur_bytes.div_ceil(PAGE);
    let need_pages = needed_bytes.div_ceil(PAGE);
    let delta =
        u32::try_from(need_pages.saturating_sub(cur_pages)).unwrap_or_else(|_| crate::rt::trap());
    if delta > 0 {
        let _prev_pages = memory.grow(delta);
    }
}

fn push_range(memory: &WebAssembly::Memory, mem: &[u8], start: usize, len: usize) {
    if len == 0 {
        return;
    }
    let end = start.checked_add(len).unwrap_or_else(|| crate::rt::trap());
    if end > mem.len() {
        crate::rt::trap();
    }
    ensure_guest_capacity(memory, end);
    let buf = memory.buffer();
    let start_u32 = u32::try_from(start).unwrap_or_else(|_| crate::rt::trap());
    let end_u32 = u32::try_from(end).unwrap_or_else(|_| crate::rt::trap());
    Uint8Array::new(&buf)
        .subarray(start_u32, end_u32)
        .copy_from(&mem[start..end]);
}

fn push_all(memory: &WebAssembly::Memory, mem: &[u8]) {
    push_range(memory, mem, 0, mem.len());
}

fn pull_all(memory: &WebAssembly::Memory, mem: &mut Vec<u8>) {
    let buf = memory.buffer();
    let view = Uint8Array::new(&buf);
    let guest_len = view.length() as usize;
    resize_mem_bounded(mem, guest_len);
    if guest_len > 0 {
        view.copy_to(mem);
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

fn call0(func: &Function) -> JsValue {
    func.call0(&JsValue::UNDEFINED)
        .unwrap_or_else(|_| crate::rt::trap())
}

fn call1(func: &Function, a0: i32) -> JsValue {
    func.call1(&JsValue::UNDEFINED, &js_i32(a0))
        .unwrap_or_else(|_| crate::rt::trap())
}

fn call2(func: &Function, a0: i32, a1: i32) -> JsValue {
    func.call2(&JsValue::UNDEFINED, &js_i32(a0), &js_i32(a1))
        .unwrap_or_else(|_| crate::rt::trap())
}

fn call3(func: &Function, a0: i32, a1: i32, a2: i32) -> JsValue {
    func.call3(&JsValue::UNDEFINED, &js_i32(a0), &js_i32(a1), &js_i32(a2))
        .unwrap_or_else(|_| crate::rt::trap())
}

fn with_instance<R>(id: u64, f: impl FnOnce(&JsInstance) -> R) -> R {
    if id == 0 {
        crate::rt::trap();
    }
    INSTANCES.with(|cell| {
        let map = cell.borrow();
        let inst = map.get(&id).unwrap_or_else(|| crate::rt::trap());
        f(inst)
    })
}

/// Handle to one live browser `WebAssembly.Instance` of `vendor/highlights.wasm` plus its host
/// mirror of linear memory.
///
/// Storing the JS instance handle in a thread-local table keyed by `id` keeps `Wasm` `Send` under
/// `#![forbid(unsafe_code)]`, preserving `HighlightSession: Send` across all targets.
pub struct Wasm {
    id: u64,
    pub mem: Vec<u8>,
    mem_dirty: bool,
    staged: Option<(usize, usize)>,
}

const _: fn() = || {
    fn assert_send<T: Send>() {}
    assert_send::<Wasm>();
};

impl Drop for Wasm {
    fn drop(&mut self) {
        if self.id == 0 {
            return;
        }
        INSTANCES.with(|cell| {
            if let Ok(mut map) = cell.try_borrow_mut()
                && let Some(inst) = map.remove(&self.id)
                && let Ok(mut slot) = inst.mem_slot.try_borrow_mut()
            {
                *slot = None;
            }
        });
    }
}

impl Default for Wasm {
    fn default() -> Self {
        Self::new()
    }
}

impl Wasm {
    /// Synchronously instantiates a live `WebAssembly.Instance` when `highlights.wasm` is already
    /// compiled and ready; otherwise kicks off streaming compilation (if unloaded) and returns
    /// `None` so callers can delegate to [`crate::Lang::AUTO`].
    pub(crate) fn try_new() -> Option<Wasm> {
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

    /// Creates a `Wasm` handle backed by a compiled browser `WebAssembly.Instance` when ready, or
    /// an unbacked zeroed buffer (kicking off async compilation) whose exported calls trap.
    ///
    /// [`crate::Highlighter`] and [`crate::HighlightSession`] use [`Self::try_new`] so callers
    /// degrade to [`crate::Lang::AUTO`] instead of allocating or trapping while loading.
    pub fn new() -> Wasm {
        Self::try_new().unwrap_or_else(|| Wasm {
            id: 0,
            mem: vec![0u8; INITIAL_PAGES * PAGE],
            mem_dirty: false,
            staged: None,
        })
    }

    pub fn live_stage(&mut self, a0: i32) -> i32 {
        let ptr = with_instance(self.id, |inst| {
            let ptr = to_i32(call1(&inst.live_stage, a0));
            sync_guest_len(&inst.memory, &mut self.mem);
            ptr
        });
        self.mem_dirty = true;
        self.staged = Some((ptr as u32 as usize, a0 as u32 as usize));
        ptr
    }

    pub fn live_init_doc(&mut self, a0: i32, a1: i32, a2: i32) {
        self.staged = None;
        let start = a0 as u32 as usize;
        let len = a1 as u32 as usize;
        with_instance(self.id, |inst| {
            push_range(&inst.memory, &self.mem, start, len);
            drop(call3(&inst.live_init_doc, a0, a1, a2));
            sync_guest_len(&inst.memory, &mut self.mem);
        });
        self.mem_dirty = true;
    }

    pub fn live_apply_edits(&mut self, a0: i32, a1: i32) {
        let ptr = a0 as u32 as usize;
        let staged = self.staged.take();
        with_instance(self.id, |inst| {
            match staged {
                Some((sptr, slen)) if sptr == ptr => {
                    push_range(&inst.memory, &self.mem, sptr, slen)
                }
                _ => push_all(&inst.memory, &self.mem),
            }
            drop(call2(&inst.live_apply_edits, a0, a1));
            sync_guest_len(&inst.memory, &mut self.mem);
        });
        self.mem_dirty = true;
    }

    pub fn live_run(&mut self, a0: i32, a1: i32, a2: i32) -> i32 {
        let res = with_instance(self.id, |inst| {
            let res = to_i32(call3(&inst.live_run, a0, a1, a2));
            sync_guest_len(&inst.memory, &mut self.mem);
            res
        });
        self.mem_dirty = true;
        res
    }

    pub fn live_line_count(&mut self) -> i32 {
        with_instance(self.id, |inst| to_i32(call0(&inst.live_line_count)))
    }

    pub fn live_line_len(&mut self, a0: i32) -> i32 {
        with_instance(self.id, |inst| to_i32(call1(&inst.live_line_len, a0)))
    }

    pub fn live_line_byte_len(&mut self, a0: i32) -> i32 {
        with_instance(self.id, |inst| to_i32(call1(&inst.live_line_byte_len, a0)))
    }

    pub fn live_line_text_ptr(&mut self, a0: i32) -> i32 {
        with_instance(self.id, |inst| {
            if self.mem_dirty {
                pull_all(&inst.memory, &mut self.mem);
                self.mem_dirty = false;
            }
            to_i32(call1(&inst.live_line_text_ptr, a0))
        })
    }

    pub fn live_line_flags(&mut self, a0: i32) -> i32 {
        with_instance(self.id, |inst| to_i32(call1(&inst.live_line_flags, a0)))
    }

    pub fn live_line_tok_ptr(&mut self, a0: i32) -> i32 {
        with_instance(self.id, |inst| {
            if self.mem_dirty {
                pull_all(&inst.memory, &mut self.mem);
                self.mem_dirty = false;
            }
            to_i32(call1(&inst.live_line_tok_ptr, a0))
        })
    }

    pub fn live_line_tok_count(&mut self, a0: i32) -> i32 {
        with_instance(self.id, |inst| to_i32(call1(&inst.live_line_tok_count, a0)))
    }

    pub fn live_changes_ptr(&mut self) -> i32 {
        with_instance(self.id, |inst| {
            if self.mem_dirty {
                pull_all(&inst.memory, &mut self.mem);
                self.mem_dirty = false;
            }
            to_i32(call0(&inst.live_changes_ptr))
        })
    }

    pub fn live_stats(&mut self, a0: i32) -> i32 {
        with_instance(self.id, |inst| to_i32(call1(&inst.live_stats, a0)))
    }

    pub fn highlight(&mut self) {
        self.staged = None;
        with_instance(self.id, |inst| {
            push_all(&inst.memory, &self.mem);
            drop(call0(&inst.highlight));
            pull_all(&inst.memory, &mut self.mem);
        });
        self.mem_dirty = false;
    }

    pub fn highlight_stream(&mut self, a0: i32) {
        self.staged = None;
        with_instance(self.id, |inst| {
            push_all(&inst.memory, &self.mem);
            drop(call1(&inst.highlight_stream, a0));
            pull_all(&inst.memory, &mut self.mem);
        });
        self.mem_dirty = false;
    }
}
