//! Browser `wasm32-unknown-unknown` host coordinating lazy `mermaid.wasm` loading, the off-thread
//! `RW01` Blob Web Worker (`bridge.rs`), and automatic main-thread fallback (both zero-import
//! guest fallback when CSP blocks `Worker`/`Blob` and legacy `env.measure_*` fallback for older
//! `mermaid.wasm` builds).

use std::cell::RefCell;
use std::rc::Rc;
use std::sync::Arc;

use js_sys::{Function, Object, Reflect, WebAssembly};
use rune::Color;
use wasm_bindgen::closure::Closure;
use wasm_bindgen::{JsCast, JsValue};

use crate::DiagramStyle;
use crate::FenceId;
use crate::bridge::{self, PendingJob};
use crate::canvas::Scene;
use crate::canvas::model::{Hover, sanitize_font};
use crate::error::MermaidError;
use crate::fetch::{CompiledModule, fetch_and_compile};
use crate::measure::{
    FontGuard, base_font_fingerprint, host_measure_lines, host_measure_text,
    measure_queries_on_main_thread, read_guest_bytes, write_guest_bytes,
};
use crate::steady_mem::SteadyMemory;
use crate::web_state::{
    JobKey, MAX_MEASURE_ROUNDS, MAX_OUTPUT_BYTES, ModuleAbi, ModuleEffect, ModuleEvent,
    ModuleMachine, bump_module_generation, bump_ready_generation,
};
use crate::wire::worker::{
    FenceKey, SuppliedMeasure, WorkerReply, WorkerRequest, decode_worker_reply,
    encode_worker_request,
};
use crate::wire::{
    FLAG_GROWING, FLAG_RESET_FENCE_SLOT, FLAG_SVG_FRAMED, FLAG_USE_FENCE_SLOT, MAX_SRC_BYTES,
    MAX_WIRE_BYTES, decode_scene_result, decode_svg_result, encode_style_request,
};

#[derive(Default)]
struct LoaderState {
    machine: ModuleMachine<CompiledModule>,
    waker: Option<Arc<dyn Fn() + Send + Sync + 'static>>,
}

struct LegacyInstance {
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

struct ZeroImportInstance {
    memory: WebAssembly::Memory,
    alloc: Function,
    dealloc: Function,
    out_ptr: Function,
    handle_request: Function,
    is_supported: Function,
}

enum JsInstance {
    Legacy(LegacyInstance),
    ZeroImport(ZeroImportInstance),
}

impl JsInstance {
    fn memory(&self) -> &WebAssembly::Memory {
        match self {
            Self::Legacy(i) => &i.memory,
            Self::ZeroImport(i) => &i.memory,
        }
    }

    fn alloc(&self) -> &Function {
        match self {
            Self::Legacy(i) => &i.alloc,
            Self::ZeroImport(i) => &i.alloc,
        }
    }

    fn dealloc(&self) -> &Function {
        match self {
            Self::Legacy(i) => &i.dealloc,
            Self::ZeroImport(i) => &i.dealloc,
        }
    }

    fn is_supported_fn(&self) -> &Function {
        match self {
            Self::Legacy(i) => &i.is_supported,
            Self::ZeroImport(i) => &i.is_supported,
        }
    }
}

pub(crate) enum SceneDispatch {
    Pending,
    Settled(Result<Scene, MermaidError>, Option<SteadyMemory>),
}

thread_local! {
    static LOADER: RefCell<LoaderState> = RefCell::new(LoaderState::default());
    static INSTANCE: RefCell<Option<JsInstance>> = const { RefCell::new(None) };
}

struct GuestBuf<'a> {
    memory: &'a WebAssembly::Memory,
    dealloc: &'a Function,
    ptr: u32,
    len: u32,
}

impl<'a> GuestBuf<'a> {
    fn alloc_and_write(inst: &'a JsInstance, bytes: &[u8]) -> Result<Self, ()> {
        if bytes.is_empty() {
            return Ok(Self {
                memory: inst.memory(),
                dealloc: inst.dealloc(),
                ptr: 0,
                len: 0,
            });
        }
        let len = u32::try_from(bytes.len()).map_err(|_| ())?;
        let ptr = to_u32(call1(inst.alloc(), len)?)?;
        if ptr == 0 {
            return Err(());
        }
        let guard = Self {
            memory: inst.memory(),
            dealloc: inst.dealloc(),
            ptr,
            len,
        };
        write_guest_bytes(guard.memory, ptr, bytes)?;
        Ok(guard)
    }
}

impl Drop for GuestBuf<'_> {
    fn drop(&mut self) {
        if self.ptr != 0 && self.len != 0 {
            drop(call2(self.dealloc, self.ptr, self.len));
        }
    }
}

fn clear_cached_instance() {
    INSTANCE.with(|cell| {
        if let Ok(mut slot) = cell.try_borrow_mut()
            && let Some(JsInstance::Legacy(inst)) = slot.take()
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

pub(crate) fn drain_worker_inbox() {
    bridge::drain_inbox();
}

pub(crate) fn is_worker_mode() -> bool {
    LOADER.with(|cell| {
        cell.borrow()
            .machine
            .ready_module()
            .is_some_and(|c| c.abi == ModuleAbi::ZeroImportWorker)
    }) && bridge::can_use_worker()
}

pub(crate) fn wake_for_result() {
    bump_ready_generation();
    let waker = LOADER.with(|cell| cell.borrow().waker.clone());
    if let Some(wake) = waker {
        wake();
    }
}

fn run_effect(effect: Option<ModuleEffect>) {
    match effect {
        None => {}
        Some(ModuleEffect::StartFetch { attempt, url }) => {
            js_sys::futures::spawn_local(async move {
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
            let compiled = LOADER.with(|cell| cell.borrow().machine.ready_module().cloned());
            match compiled {
                Some(c) => bridge::configure_module(c.module, c.abi == ModuleAbi::ZeroImportWorker),
                None => bridge::reset(),
            }
            bump_module_generation();
            let waker = LOADER.with(|cell| cell.borrow().waker.clone());
            if let Some(wake) = waker {
                wake();
            }
        }
    }
}

fn get_export_fn(exports: &Object, name: &str) -> Option<Function> {
    Reflect::get(exports, &JsValue::from_str(name))
        .ok()?
        .dyn_into()
        .ok()
}

fn instantiate_legacy(module: &WebAssembly::Module) -> Option<JsInstance> {
    let mem_slot: Rc<RefCell<Option<WebAssembly::Memory>>> = Rc::new(RefCell::new(None));
    let mt_mem = Rc::clone(&mem_slot);
    let measure_text = Closure::<dyn Fn(u32, u32, u32, u32, u32) -> u64>::new(
        move |text_ptr, text_len, spans_ptr, spans_count, style_ptr| {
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
        move |text_ptr, text_len, style_ptr, out_ptr, out_cap| {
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
    Some(JsInstance::Legacy(LegacyInstance {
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
    }))
}

fn instantiate_zero_import(module: &WebAssembly::Module) -> Option<JsInstance> {
    let imports = Object::new();
    let instance = WebAssembly::Instance::new(module, &imports).ok()?;
    let exports = instance.exports();
    let memory: WebAssembly::Memory = Reflect::get(&exports, &JsValue::from_str("memory"))
        .ok()?
        .dyn_into()
        .ok()?;
    Some(JsInstance::ZeroImport(ZeroImportInstance {
        memory,
        alloc: get_export_fn(&exports, "alloc")?,
        dealloc: get_export_fn(&exports, "dealloc")?,
        out_ptr: get_export_fn(&exports, "out_ptr")?,
        handle_request: get_export_fn(&exports, "handle_request")?,
        is_supported: get_export_fn(&exports, "is_supported")?,
    }))
}

fn read_stamped_mermaid_url() -> Option<String> {
    let window = web_sys::window()?;
    let map = Reflect::get(&window, &JsValue::from_str("__runeAssetUrls")).ok()?;
    if !map.is_object() {
        return None;
    }
    Reflect::get(&map, &JsValue::from_str("mermaid.wasm"))
        .ok()
        .and_then(|v| v.as_string())
}

fn apply_stamped_if_needed() {
    if LOADER.with(|cell| cell.borrow().machine.can_apply_stamped_url())
        && let Some(url) = read_stamped_mermaid_url()
    {
        LOADER.with(|cell| {
            cell.borrow_mut().machine.apply_stamped_url(Some(&url));
        });
    }
}

fn ensure_instance() -> Result<(), MermaidError> {
    if INSTANCE.with(|cell| cell.borrow().is_some()) {
        return Ok(());
    }
    apply_stamped_if_needed();
    let (compiled, effect) = LOADER.with(|cell| {
        let mut loader = cell.borrow_mut();
        if let Some(c) = loader.machine.ready_module() {
            return (Some(c.clone()), None);
        }
        (None, loader.machine.step(ModuleEvent::Request))
    });
    if let Some(compiled) = compiled {
        let inst = match compiled.abi {
            ModuleAbi::ZeroImportWorker => instantiate_zero_import(&compiled.module),
            ModuleAbi::LegacyImports => instantiate_legacy(&compiled.module),
        }
        .ok_or(MermaidError::InternalError)?;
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
            clear_cached_instance();
            Err(MermaidError::InternalError)
        }
    }
}

fn run_zero_import_request(inst: &JsInstance, req: &WorkerRequest) -> Result<WorkerReply, ()> {
    let JsInstance::ZeroImport(zi) = inst else {
        return Err(());
    };
    let mut payload = Vec::with_capacity(512);
    encode_worker_request(req, &mut payload).map_err(|_| ())?;
    let in_buf = GuestBuf::alloc_and_write(inst, &payload)?;
    let out_len = to_u32(call2(&zi.handle_request, in_buf.ptr, in_buf.len)?)?;
    if out_len == 0 || out_len as usize > MAX_OUTPUT_BYTES {
        return Err(());
    }
    let ptr = to_u32(call0(&zi.out_ptr)?)?;
    let raw = read_guest_bytes(&zi.memory, ptr, out_len)?;
    decode_worker_reply(&raw).map_err(|_| ())
}

fn supply_measures_sync(
    inst: &JsInstance,
    font_epoch: u64,
    supplied: &[SuppliedMeasure],
) -> Result<(), ()> {
    let mut start = 0usize;
    while start < supplied.len() {
        let mut end = supplied.len();
        let mut encoded = Vec::new();
        loop {
            let req = WorkerRequest::SupplyMeasures {
                font_epoch,
                supplied: supplied[start..end].to_vec(),
            };
            if encode_worker_request(&req, &mut encoded).is_ok() {
                break;
            }
            if end - start <= 1 {
                return Err(());
            }
            end = start + (end - start) / 2;
        }
        let reply = run_zero_import_request(
            inst,
            &WorkerRequest::SupplyMeasures {
                font_epoch,
                supplied: supplied[start..end].to_vec(),
            },
        )?;
        if !matches!(reply, WorkerReply::Ack) {
            return Err(());
        }
        start = end;
    }
    Ok(())
}

/// Renders `src` via the off-thread `RW01` Web Worker when available, or synchronously on the
/// main-thread fallback (CSP-blocked Worker or legacy `env.measure_*` `mermaid.wasm`).
pub(crate) fn render_scene_or_enqueue(
    job_key: JobKey,
    content_hash: u64,
    src: &str,
    style: &DiagramStyle,
    hover: Option<(Hover, Color)>,
    growing: bool,
    fence: Option<FenceId>,
    reset_slot: bool,
    prev_steady: Option<&SteadyMemory>,
    font_epoch: u64,
    module_gen: u64,
    diagram_hint: &str,
) -> SceneDispatch {
    if src.len() > MAX_SRC_BYTES {
        return SceneDispatch::Settled(Err(MermaidError::InternalError), None);
    }

    apply_stamped_if_needed();
    let (compiled, effect) = LOADER.with(|cell| {
        let mut loader = cell.borrow_mut();
        if let Some(c) = loader.machine.ready_module() {
            return (Some(c.clone()), None);
        }
        (None, loader.machine.step(ModuleEvent::Request))
    });
    let Some(compiled) = compiled else {
        run_effect(effect);
        return SceneDispatch::Pending;
    };

    let style = sanitize_wire_style(style);
    if compiled.abi == ModuleAbi::ZeroImportWorker && bridge::can_use_worker() {
        let fence_key = fence.map(|f| FenceKey {
            document: f.document,
            index: f.index as u64,
            offset: f.offset as u64,
        });
        let job = PendingJob {
            src: src.to_owned(),
            style,
            hover,
            growing,
            fence: fence_key,
            reset_slot,
            font_epoch,
            module_gen,
            rounds: 0,
            deadline_ms: None,
            last_missing_sig: None,
            diagram_hint: diagram_hint.to_owned(),
        };
        if bridge::submit_job(job_key, content_hash, job) {
            return SceneDispatch::Pending;
        }
    }

    match render_scene_sync(
        src,
        &style,
        hover,
        growing,
        fence,
        reset_slot,
        prev_steady,
        font_epoch,
    ) {
        Ok((res, steady)) => SceneDispatch::Settled(res, steady),
        Err(MermaidError::ModuleUnavailable) => SceneDispatch::Pending,
        Err(err) => SceneDispatch::Settled(Err(err), None),
    }
}

fn render_scene_sync(
    src: &str,
    style: &DiagramStyle,
    hover: Option<(Hover, Color)>,
    growing: bool,
    fence: Option<FenceId>,
    reset_slot: bool,
    prev_steady: Option<&SteadyMemory>,
    font_epoch: u64,
) -> Result<(Result<Scene, MermaidError>, Option<SteadyMemory>), MermaidError> {
    let mut style_bytes = Vec::with_capacity(256);
    let _font_guard = FontGuard::enter(style.font);
    let raw = with_instance(|inst| match inst {
        JsInstance::Legacy(leg) => {
            encode_style_request(style, hover, prev_steady, &mut style_bytes).map_err(|_| ())?;
            let flags = if growing { FLAG_GROWING } else { 0 };
            let src_buf = GuestBuf::alloc_and_write(inst, src.as_bytes())?;
            let style_buf = GuestBuf::alloc_and_write(inst, &style_bytes)?;
            let out_len = to_u32(call5(
                &leg.render_scene,
                src_buf.ptr,
                src_buf.len,
                style_buf.ptr,
                style_buf.len,
                flags,
            )?)?;
            if out_len == 0 || out_len as usize > MAX_WIRE_BYTES {
                return Err(());
            }
            let ptr = to_u32(call0(&leg.out_ptr)?)?;
            read_guest_bytes(&leg.memory, ptr, out_len)
        }
        JsInstance::ZeroImport(_) => {
            let fence_key = fence.map(|f| FenceKey {
                document: f.document,
                index: f.index as u64,
                offset: f.offset as u64,
            });
            let use_slot = growing && fence_key.is_some();
            encode_style_request(
                style,
                hover,
                if use_slot { None } else { prev_steady },
                &mut style_bytes,
            )
            .map_err(|_| ())?;
            let mut flags = if growing { FLAG_GROWING } else { 0 };
            if use_slot {
                flags |= FLAG_USE_FENCE_SLOT;
                if reset_slot {
                    flags |= FLAG_RESET_FENCE_SLOT;
                }
            }
            let base_font_fp = base_font_fingerprint(style.font);
            let mut supplied = Vec::new();
            for _ in 0..=MAX_MEASURE_ROUNDS {
                let req = WorkerRequest::RenderScene {
                    flags,
                    font_epoch,
                    base_font_fp,
                    fence: fence_key,
                    src: src.to_owned(),
                    style_bytes: style_bytes.clone(),
                    supplied: supplied.clone(),
                };
                let reply = match run_zero_import_request(inst, &req) {
                    Ok(r) => r,
                    Err(()) if !supplied.is_empty() => {
                        supply_measures_sync(inst, font_epoch, &supplied)?;
                        run_zero_import_request(
                            inst,
                            &WorkerRequest::RenderScene {
                                flags,
                                font_epoch,
                                base_font_fp,
                                fence: fence_key,
                                src: src.to_owned(),
                                style_bytes: style_bytes.clone(),
                                supplied: Vec::new(),
                            },
                        )?
                    }
                    Err(()) => return Err(()),
                };
                match reply {
                    WorkerReply::Scene(md01) => return Ok(md01),
                    WorkerReply::NeedMeasures(queries) => {
                        supplied = measure_queries_on_main_thread(style.font, &queries);
                    }
                    _ => return Err(()),
                }
            }
            Err(())
        }
    })?;
    let resp = decode_scene_result(&raw, style.font).map_err(|_| MermaidError::InternalError)?;
    Ok((resp.result, resp.steady))
}

pub(crate) fn forget_fence(id: FenceId) {
    bridge::forget_fence(id);
    INSTANCE.with(|cell| {
        if let Ok(guard) = cell.try_borrow()
            && let Some(inst @ JsInstance::ZeroImport(_)) = guard.as_ref()
        {
            let fk = FenceKey {
                document: id.document,
                index: id.index as u64,
                offset: id.offset as u64,
            };
            drop(run_zero_import_request(
                inst,
                &WorkerRequest::ForgetFence(fk),
            ));
        }
    });
}

/// Sanitizes style fields before wire encoding so degenerate caller fonts or widths match native
/// layout fallbacks instead of failing strict `encode_style_request` validation.
fn sanitize_wire_style(style: &DiagramStyle) -> DiagramStyle {
    let max_width = if style.max_width.is_finite() {
        style.max_width.max(0.0)
    } else if style.max_width == f32::INFINITY {
        f32::INFINITY
    } else {
        680.0
    };
    let min_scale = if style.min_scale.is_finite() {
        style.min_scale.clamp(0.0, 1.0)
    } else {
        0.75
    };
    DiagramStyle { font: sanitize_font(style.font), max_width, min_scale, ..*style }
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
    let style = sanitize_wire_style(style);
    let mut style_bytes = Vec::with_capacity(256);
    encode_style_request(&style, None, None, &mut style_bytes)
        .map_err(|_| MermaidError::InternalError)?;
    let flags = if framed { FLAG_SVG_FRAMED } else { 0 };
    let font_epoch = rune::text::font_epoch();
    let _font_guard = FontGuard::enter(style.font);
    let raw = with_instance(|inst| match inst {
        JsInstance::Legacy(leg) => {
            let src_buf = GuestBuf::alloc_and_write(inst, src.as_bytes())?;
            let style_buf = GuestBuf::alloc_and_write(inst, &style_bytes)?;
            let out_len = to_u32(call5(
                &leg.render_svg,
                src_buf.ptr,
                src_buf.len,
                style_buf.ptr,
                style_buf.len,
                flags,
            )?)?;
            if out_len == 0 || out_len as usize > MAX_WIRE_BYTES {
                return Err(());
            }
            let ptr = to_u32(call0(&leg.out_ptr)?)?;
            read_guest_bytes(&leg.memory, ptr, out_len)
        }
        JsInstance::ZeroImport(_) => {
            let base_font_fp = base_font_fingerprint(style.font);
            let mut supplied = Vec::new();
            for _ in 0..=MAX_MEASURE_ROUNDS {
                let req = WorkerRequest::RenderSvg {
                    flags,
                    font_epoch,
                    base_font_fp,
                    src: src.to_owned(),
                    style_bytes: style_bytes.clone(),
                    supplied: supplied.clone(),
                };
                let reply = match run_zero_import_request(inst, &req) {
                    Ok(r) => r,
                    Err(()) if !supplied.is_empty() => {
                        supply_measures_sync(inst, font_epoch, &supplied)?;
                        run_zero_import_request(
                            inst,
                            &WorkerRequest::RenderSvg {
                                flags,
                                font_epoch,
                                base_font_fp,
                                src: src.to_owned(),
                                style_bytes: style_bytes.clone(),
                                supplied: Vec::new(),
                            },
                        )?
                    }
                    Err(()) => return Err(()),
                };
                match reply {
                    WorkerReply::Svg(md01) => return Ok(md01),
                    WorkerReply::NeedMeasures(queries) => {
                        supplied = measure_queries_on_main_thread(style.font, &queries);
                    }
                    _ => return Err(()),
                }
            }
            Err(())
        }
    })?;
    decode_svg_result(&raw).map_err(|_| MermaidError::InternalError)?
}

/// Returns whether `src` parses as a supported diagram under `max_items` via `mermaid.wasm`.
pub(crate) fn is_supported(src: &str, max_items: usize) -> bool {
    if src.len() > MAX_SRC_BYTES {
        return false;
    }
    let max_items = u32::try_from(max_items).unwrap_or(u32::MAX);
    with_instance(|inst| {
        let src_buf = GuestBuf::alloc_and_write(inst, src.as_bytes())?;
        let ok = to_u32(call3(
            inst.is_supported_fn(),
            src_buf.ptr,
            src_buf.len,
            max_items,
        )?)?;
        Ok(ok != 0)
    })
    .unwrap_or(false)
}
