//! Browser `wasm32-unknown-unknown` host executing the lazily-fetched `mermaid.wasm` engine via
//! the browser's native `WebAssembly` runtime instead of compiling all 17 Mermaid diagram parsers,
//! Sugiyama layout, edge routing, and SVG serialization into the main web bundle.
//!
//! - On the first supported Mermaid diagram request, fetches `mermaid.wasm` (configurable via
//!   [`crate::set_web_mermaid_url`]), compiles it with `WebAssembly.compileStreaming` when
//!   available (falling back to `Response.arrayBuffer` + `\0asm` header validation +
//!   `WebAssembly.compile` if streaming or MIME checks fail), and validates every required export
//!   and host import before transitioning to ready.
//! - While loading or after failure, render entry points return
//!   `Err(MermaidError::ModuleUnavailable)` (so `Option`-returning APIs return `None` and
//!   `Markdown` shows the clean code block with zero blank flash), then upgrade in place when
//!   `mermaid.wasm` loads, bumps [`crate::web_ready_generation`], and fires the callback
//!   registered via [`crate::set_web_waker`].
//! - Runs under `#![forbid(unsafe_code)]`, copying bytes across guest linear memory via
//!   bounds-checked `js_sys::Uint8Array` views and servicing synchronous `env.measure_text` and
//!   `env.measure_lines` callbacks from Rune's text measurer.

use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::sync::Arc;

use js_sys::{ArrayBuffer, Function, Object, Promise, Reflect, Uint8Array, WebAssembly};
use rune::{Color, Span, TextStyle};
use wasm_bindgen::closure::Closure;
use wasm_bindgen::{JsCast, JsValue};
use wasm_bindgen_futures::JsFuture;
use web_sys::{Headers, ReadableStreamDefaultReader, RequestInit, RequestMode, Response};

use crate::DiagramStyle;
use crate::canvas::Scene;
use crate::canvas::model::Hover;
use crate::error::MermaidError;
use crate::steady_mem::SteadyMemory;
use crate::web_state::{
    ALL_EXPORTS_MASK, MAX_WASM_BYTES, MIN_WASM_BYTES, ModuleEffect, ModuleEvent, ModuleMachine,
    bump_ready_generation, is_supported_import, is_valid_wasm_header, required_export_bit,
};
use crate::wire::{
    FLAG_GROWING, FLAG_SVG_FRAMED, MAX_CODE_RANGES, MAX_MEASURED_LINES, MAX_SRC_BYTES,
    MAX_STR_BYTES, MAX_WIRE_BYTES, decode_scene_result, decode_svg_result, encode_style_request,
};

#[derive(Default)]
struct LoaderState {
    machine: ModuleMachine<WebAssembly::Module>,
    waker: Option<Arc<dyn Fn() + Send + Sync + 'static>>,
}

struct JsInstance {
    memory: WebAssembly::Memory,
    alloc: Function,
    dealloc: Function,
    out_ptr: Function,
    render_scene: Function,
    render_svg: Function,
    is_supported: Function,
    mem_slot: Rc<RefCell<Option<WebAssembly::Memory>>>,
    _measure_text: Closure<dyn Fn(u32, u32, u32, u32, u32) -> u64>,
    _measure_lines: Closure<dyn Fn(u32, u32, u32, u32, u32) -> u32>,
}

thread_local! {
    static LOADER: RefCell<LoaderState> = RefCell::new(LoaderState::default());
    static INSTANCE: RefCell<Option<JsInstance>> = const { RefCell::new(None) };
    static ACTIVE_FONT: Cell<Option<TextStyle>> = const { Cell::new(None) };
}

struct FontGuard(Option<TextStyle>);

impl Drop for FontGuard {
    fn drop(&mut self) {
        ACTIVE_FONT.set(self.0);
    }
}

struct GuestBuf<'a> {
    inst: &'a JsInstance,
    ptr: u32,
    len: u32,
}

impl<'a> GuestBuf<'a> {
    fn alloc_and_write(inst: &'a JsInstance, bytes: &[u8]) -> Result<Self, ()> {
        if bytes.is_empty() {
            return Ok(Self {
                inst,
                ptr: 0,
                len: 0,
            });
        }
        let len = u32::try_from(bytes.len()).map_err(|_| ())?;
        let ptr = to_u32(call1(&inst.alloc, len)?)?;
        if ptr == 0 {
            return Err(());
        }
        let guard = Self { inst, ptr, len };
        write_guest_bytes(&inst.memory, ptr, bytes)?;
        Ok(guard)
    }
}

impl Drop for GuestBuf<'_> {
    fn drop(&mut self) {
        if self.ptr != 0 && self.len != 0 {
            drop(call2(&self.inst.dealloc, self.ptr, self.len));
        }
    }
}

fn clear_cached_instance() {
    INSTANCE.with(|cell| {
        if let Ok(mut slot) = cell.try_borrow_mut()
            && let Some(inst) = slot.take()
            && let Ok(mut mem) = inst.mem_slot.try_borrow_mut()
        {
            *mem = None;
        }
    });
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

pub(crate) fn is_ready() -> bool {
    LOADER.with(|cell| cell.borrow().machine.ready_module().is_some())
}

pub(crate) fn is_failed() -> bool {
    LOADER.with(|cell| cell.borrow().machine.is_failed())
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
        Some(ModuleEffect::NotifyStateChanged) => {
            clear_cached_instance();
            bump_ready_generation();
            let waker = LOADER.with(|cell| cell.borrow().waker.clone());
            if let Some(wake) = waker {
                wake();
            }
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

async fn read_response_bounded(response: &Response, limit: usize) -> Option<Vec<u8>> {
    let Some(body) = response.body() else {
        let ab_promise = response.array_buffer().ok()?;
        let buf: ArrayBuffer = JsFuture::from(ab_promise).await.ok()?.dyn_into().ok()?;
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
    let init = RequestInit::new();
    init.set_method("GET");
    init.set_mode(RequestMode::Cors);

    let fetch_promise = window.fetch_with_str_and_init(&url, &init);
    let resp_val = JsFuture::from(fetch_promise).await.ok()?;
    let response: Response = resp_val.dyn_into().ok()?;
    if !response.ok() {
        return None;
    }

    let headers = response.headers();
    if is_html_content_type(&headers) {
        return None;
    }

    // Enforce `MAX_WASM_BYTES` before streaming compilation: reject oversized or undersized
    // declared `Content-Length` immediately, use `compileStreaming` only when a bounded
    // `Content-Length` is declared, and read unknown/chunked bodies through a bounded stream
    // reader enforcing `MAX_WASM_BYTES` before calling `WebAssembly.compile`.
    let content_len = declared_content_length(&headers);
    if let Some(len) = content_len {
        if len < MIN_WASM_BYTES as u64 || len > MAX_WASM_BYTES as u64 {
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
                return validate_compiled_module(&module).then_some(module);
            }
        }
    }

    let bytes = read_response_bounded(&response, MAX_WASM_BYTES).await?;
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

fn decode_measure_style(bytes: &[u8]) -> Option<(TextStyle, Option<f32>)> {
    if bytes.len() != 24 {
        return None;
    }
    let f = |i: usize| f32::from_le_bytes([bytes[i], bytes[i + 1], bytes[i + 2], bytes[i + 3]]);
    let u = |i: usize| u32::from_le_bytes([bytes[i], bytes[i + 1], bytes[i + 2], bytes[i + 3]]);
    let size = f(0);
    let weight = f(4);
    let line_height = f(8);
    let italic = u(12) != 0;
    let has_max_w = u(16) != 0;
    let max_w_val = f(20);
    if !size.is_finite()
        || size <= 0.0
        || !weight.is_finite()
        || weight < 0.0
        || !line_height.is_finite()
    {
        return None;
    }
    let line_height = line_height.max(0.0);
    let max_w = if has_max_w {
        if !max_w_val.is_finite() {
            return None;
        }
        Some(max_w_val)
    } else {
        None
    };
    let base = ACTIVE_FONT
        .get()
        .unwrap_or_else(|| TextStyle::new(13.0, 400.0).lh(18.0));
    Some((
        TextStyle {
            size,
            weight,
            line_height,
            italic,
            ..base
        },
        max_w,
    ))
}

fn host_measure_text(
    mem_slot: &Rc<RefCell<Option<WebAssembly::Memory>>>,
    text_ptr: u32,
    text_len: u32,
    spans_ptr: u32,
    spans_count: u32,
    style_ptr: u32,
) -> u64 {
    if text_len as usize > MAX_STR_BYTES || spans_count as usize > MAX_CODE_RANGES {
        return 0;
    }
    let (text_bytes, span_bytes, style_bytes) = {
        let Ok(guard) = mem_slot.try_borrow() else {
            return 0;
        };
        let Some(memory) = guard.as_ref() else {
            return 0;
        };
        let Ok(style_bytes) = read_guest_bytes(memory, style_ptr, 24) else {
            return 0;
        };
        let Ok(text_bytes) = read_guest_bytes(memory, text_ptr, text_len) else {
            return 0;
        };
        let span_byte_len = match spans_count.checked_mul(12) {
            Some(n) => n,
            None => return 0,
        };
        let Ok(span_bytes) = read_guest_bytes(memory, spans_ptr, span_byte_len) else {
            return 0;
        };
        (text_bytes, span_bytes, style_bytes)
    };
    let Some((font, max_w)) = decode_measure_style(&style_bytes) else {
        return 0;
    };
    let Ok(text) = std::str::from_utf8(&text_bytes) else {
        return 0;
    };
    let mut spans = Vec::with_capacity(spans_count as usize);
    for chunk in span_bytes.chunks_exact(12) {
        let start = u32::from_le_bytes([chunk[0], chunk[1], chunk[2], chunk[3]]) as usize;
        let end = u32::from_le_bytes([chunk[4], chunk[5], chunk[6], chunk[7]]) as usize;
        let span_size = f32::from_le_bytes([chunk[8], chunk[9], chunk[10], chunk[11]]);
        if start <= end
            && end <= text.len()
            && text.is_char_boundary(start)
            && text.is_char_boundary(end)
            && span_size.is_finite()
            && span_size > 0.0
        {
            spans.push(Span::new(start, end).mono().size(span_size));
        }
    }
    let (w, h) = rune::text::measure(text, &spans, font, max_w);
    u64::from(w.to_bits()) | (u64::from(h.to_bits()) << 32)
}

fn host_measure_lines(
    mem_slot: &Rc<RefCell<Option<WebAssembly::Memory>>>,
    text_ptr: u32,
    text_len: u32,
    style_ptr: u32,
    out_ptr: u32,
    out_cap: u32,
) -> u32 {
    if text_len as usize > MAX_STR_BYTES {
        return 0;
    }
    let (text_bytes, style_bytes) = {
        let Ok(guard) = mem_slot.try_borrow() else {
            return 0;
        };
        let Some(memory) = guard.as_ref() else {
            return 0;
        };
        let Ok(style_bytes) = read_guest_bytes(memory, style_ptr, 24) else {
            return 0;
        };
        let Ok(text_bytes) = read_guest_bytes(memory, text_ptr, text_len) else {
            return 0;
        };
        (text_bytes, style_bytes)
    };
    let Some((font, max_w)) = decode_measure_style(&style_bytes) else {
        return 0;
    };
    let Ok(text) = std::str::from_utf8(&text_bytes) else {
        return 0;
    };
    let lines = rune::text::measure_lines(text, font, max_w);
    let total = lines.len().min(MAX_MEASURED_LINES);
    let write_n = total.min(out_cap as usize);
    if write_n > 0 {
        let mut packed = Vec::with_capacity(write_n * 12);
        for (range, baseline) in lines.iter().take(write_n) {
            packed.extend_from_slice(&(range.start as u32).to_le_bytes());
            packed.extend_from_slice(&(range.end as u32).to_le_bytes());
            packed.extend_from_slice(&baseline.to_le_bytes());
        }
        let Ok(guard) = mem_slot.try_borrow() else {
            return 0;
        };
        let Some(memory) = guard.as_ref() else {
            return 0;
        };
        if write_guest_bytes(memory, out_ptr, &packed).is_err() {
            return 0;
        }
    }
    total as u32
}

fn get_export_fn(exports: &Object, name: &str) -> Option<Function> {
    Reflect::get(exports, &JsValue::from_str(name))
        .ok()?
        .dyn_into()
        .ok()
}

fn instantiate_module(module: &WebAssembly::Module) -> Option<JsInstance> {
    let mem_slot: Rc<RefCell<Option<WebAssembly::Memory>>> = Rc::new(RefCell::new(None));
    let mt_mem = Rc::clone(&mem_slot);
    let measure_text = Closure::<dyn Fn(u32, u32, u32, u32, u32) -> u64>::new(
        move |text_ptr: u32, text_len: u32, spans_ptr: u32, spans_count: u32, style_ptr: u32| {
            host_measure_text(
                &mt_mem,
                text_ptr,
                text_len,
                spans_ptr,
                spans_count,
                style_ptr,
            )
        },
    );
    let ml_mem = Rc::clone(&mem_slot);
    let measure_lines = Closure::<dyn Fn(u32, u32, u32, u32, u32) -> u32>::new(
        move |text_ptr: u32, text_len: u32, style_ptr: u32, out_ptr: u32, out_cap: u32| {
            host_measure_lines(&ml_mem, text_ptr, text_len, style_ptr, out_ptr, out_cap)
        },
    );

    let env_obj = Object::new();
    Reflect::set(
        &env_obj,
        &JsValue::from_str("measure_text"),
        measure_text.as_ref(),
    )
    .ok()?;
    Reflect::set(
        &env_obj,
        &JsValue::from_str("measure_lines"),
        measure_lines.as_ref(),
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

    Some(JsInstance {
        memory,
        alloc: get_export_fn(&exports, "alloc")?,
        dealloc: get_export_fn(&exports, "dealloc")?,
        out_ptr: get_export_fn(&exports, "out_ptr")?,
        render_scene: get_export_fn(&exports, "render_scene")?,
        render_svg: get_export_fn(&exports, "render_svg")?,
        is_supported: get_export_fn(&exports, "is_supported")?,
        mem_slot,
        _measure_text: measure_text,
        _measure_lines: measure_lines,
    })
}

fn ensure_instance() -> Result<(), MermaidError> {
    if INSTANCE.with(|cell| cell.borrow().is_some()) {
        return Ok(());
    }
    let (module, effect) = LOADER.with(|cell| {
        let mut loader = cell.borrow_mut();
        if let Some(module) = loader.machine.ready_module() {
            return (Some(module.clone()), None);
        }
        (None, loader.machine.step(ModuleEvent::Request))
    });
    if let Some(module) = module {
        let inst = instantiate_module(&module).ok_or(MermaidError::InternalError)?;
        INSTANCE.with(|cell| {
            *cell.borrow_mut() = Some(inst);
        });
        return Ok(());
    }
    run_effect(effect);
    Err(MermaidError::ModuleUnavailable)
}

fn js_u32(v: u32) -> JsValue {
    JsValue::from_f64(f64::from(v))
}

fn to_u32(val: JsValue) -> Result<u32, ()> {
    let n = val.as_f64().ok_or(())?;
    if !n.is_finite() {
        return Err(());
    }
    Ok(n as i64 as u32)
}

fn call0(func: &Function) -> Result<JsValue, ()> {
    func.call0(&JsValue::UNDEFINED).map_err(|_| ())
}

fn call1(func: &Function, a0: u32) -> Result<JsValue, ()> {
    func.call1(&JsValue::UNDEFINED, &js_u32(a0)).map_err(|_| ())
}

fn call2(func: &Function, a0: u32, a1: u32) -> Result<JsValue, ()> {
    func.call2(&JsValue::UNDEFINED, &js_u32(a0), &js_u32(a1))
        .map_err(|_| ())
}

fn call3(func: &Function, a0: u32, a1: u32, a2: u32) -> Result<JsValue, ()> {
    func.call3(&JsValue::UNDEFINED, &js_u32(a0), &js_u32(a1), &js_u32(a2))
        .map_err(|_| ())
}

fn call5(func: &Function, a0: u32, a1: u32, a2: u32, a3: u32, a4: u32) -> Result<JsValue, ()> {
    func.call5(
        &JsValue::UNDEFINED,
        &js_u32(a0),
        &js_u32(a1),
        &js_u32(a2),
        &js_u32(a3),
        &js_u32(a4),
    )
    .map_err(|_| ())
}

fn with_instance<R>(f: impl FnOnce(&JsInstance) -> Result<R, ()>) -> Result<R, MermaidError> {
    ensure_instance()?;
    let res = INSTANCE.with(|cell| {
        let guard = cell.borrow();
        let Some(inst) = guard.as_ref() else {
            return Err(());
        };
        f(inst)
    });
    match res {
        Ok(val) => Ok(val),
        Err(()) => {
            // Drop any trapped or desynchronized guest instance so the next call starts clean.
            clear_cached_instance();
            Err(MermaidError::InternalError)
        }
    }
}

/// Renders `src` into a [`Scene`] (and optional updated [`SteadyMemory`] when `growing` is true)
/// by invoking `mermaid.wasm`. Returns `Err(MermaidError::ModuleUnavailable)` while the module is
/// lazily fetching/compiling or unavailable.
pub(crate) fn render_scene(
    src: &str,
    style: &DiagramStyle,
    hover: Option<(Hover, Color)>,
    growing: bool,
    prev_steady: Option<&SteadyMemory>,
) -> Result<(Result<Scene, MermaidError>, Option<SteadyMemory>), MermaidError> {
    if src.len() > MAX_SRC_BYTES {
        return Ok((Err(MermaidError::InternalError), None));
    }
    let mut style_bytes = Vec::with_capacity(256);
    encode_style_request(style, hover, prev_steady, &mut style_bytes)
        .map_err(|_| MermaidError::InternalError)?;
    let flags = if growing { FLAG_GROWING } else { 0 };
    let _font_guard = FontGuard(ACTIVE_FONT.replace(Some(style.font)));
    let raw = with_instance(|inst| {
        let src_buf = GuestBuf::alloc_and_write(inst, src.as_bytes())?;
        let style_buf = GuestBuf::alloc_and_write(inst, &style_bytes)?;
        let out_len = to_u32(call5(
            &inst.render_scene,
            src_buf.ptr,
            src_buf.len,
            style_buf.ptr,
            style_buf.len,
            flags,
        )?)?;
        if out_len == 0 || out_len as usize > MAX_WIRE_BYTES {
            return Err(());
        }
        let ptr = to_u32(call0(&inst.out_ptr)?)?;
        read_guest_bytes(&inst.memory, ptr, out_len)
    })?;
    let resp = decode_scene_result(&raw, style.font).map_err(|_| MermaidError::InternalError)?;
    Ok((resp.result, resp.steady))
}

/// Renders `src` directly to a self-contained static SVG document via `mermaid.wasm`.
pub(crate) fn render_svg(
    src: &str,
    style: &DiagramStyle,
    framed: bool,
) -> Result<String, MermaidError> {
    if src.len() > MAX_SRC_BYTES {
        return Err(MermaidError::InternalError);
    }
    let mut style_bytes = Vec::with_capacity(256);
    encode_style_request(style, None, None, &mut style_bytes)
        .map_err(|_| MermaidError::InternalError)?;
    let flags = if framed { FLAG_SVG_FRAMED } else { 0 };
    let _font_guard = FontGuard(ACTIVE_FONT.replace(Some(style.font)));
    let raw = with_instance(|inst| {
        let src_buf = GuestBuf::alloc_and_write(inst, src.as_bytes())?;
        let style_buf = GuestBuf::alloc_and_write(inst, &style_bytes)?;
        let out_len = to_u32(call5(
            &inst.render_svg,
            src_buf.ptr,
            src_buf.len,
            style_buf.ptr,
            style_buf.len,
            flags,
        )?)?;
        if out_len == 0 || out_len as usize > MAX_WIRE_BYTES {
            return Err(());
        }
        let ptr = to_u32(call0(&inst.out_ptr)?)?;
        read_guest_bytes(&inst.memory, ptr, out_len)
    })?;
    decode_svg_result(&raw).map_err(|_| MermaidError::InternalError)?
}

/// Returns whether `src` parses as a supported diagram under `max_items` via `mermaid.wasm`.
/// While `mermaid.wasm` is not yet ready, kicks off lazy loading (for recognized headers) and
/// returns `false` so callers such as `Markdown::find` treat fallback code blocks accurately.
pub(crate) fn is_supported(src: &str, max_items: usize) -> bool {
    if src.len() > MAX_SRC_BYTES {
        return false;
    }
    let max_items = u32::try_from(max_items).unwrap_or(u32::MAX);
    with_instance(|inst| {
        let src_buf = GuestBuf::alloc_and_write(inst, src.as_bytes())?;
        let ok = to_u32(call3(
            &inst.is_supported,
            src_buf.ptr,
            src_buf.len,
            max_items,
        )?)?;
        Ok(ok != 0)
    })
    .unwrap_or(false)
}
