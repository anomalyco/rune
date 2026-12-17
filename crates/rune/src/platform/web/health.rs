//! The page's watch on its GPU device (health.js and WebGL2 `wgpu-core` / DOM context events):
//! uncaptured errors logged as `gpu::health::ErrorLog` says, with the adapter they happened on,
//! and the device's or WebGL2 context's loss and restore. The error scopes the renderer checks
//! its lazily built pipelines in (`render::breaker`) are the JS device's on WebGPU (avoiding
//! wgpu's panic on a `GPUInternalError`) and `wgpu-core`'s synchronous scopes on WebGL2.

use std::{cell::RefCell, sync::{Arc, Mutex, atomic::{AtomicBool, AtomicU64, Ordering}}};
use wasm_bindgen::{JsCast, prelude::*};
use crate::gpu::health::{ErrorLog, Note};

#[wasm_bindgen(module = "/src/platform/web/health.js")]
extern "C" {
    #[wasm_bindgen(js_name = hasNavigatorGpu)]
    fn has_navigator_gpu_js() -> bool;
    #[wasm_bindgen(js_name = isChromiumBrowser)]
    fn is_chromium_browser_js(nav: &JsValue) -> bool;
    #[wasm_bindgen(js_name = gpuSummary)]
    fn gpu_summary(device: &JsValue) -> String;
    #[wasm_bindgen(js_name = isSoftwareDevice)]
    fn is_software_device_js(device: &JsValue) -> bool;
    #[wasm_bindgen(js_name = dispatchGpuFallback)]
    fn dispatch_gpu_fallback_js(canvas: &web_sys::HtmlCanvasElement, stage: &str, reason: &str) -> bool;
    #[wasm_bindgen(js_name = dispatchPanic)]
    fn dispatch_panic_js(
        canvas: &JsValue,
        message: &str,
        location: &JsValue,
        phase: &str,
        island: &JsValue,
        mark_document: bool,
    ) -> bool;
    #[wasm_bindgen(js_name = disposeAllGpuWatches)]
    pub(super) fn dispose_all_gpu_watches();
    #[wasm_bindgen(js_name = canvasHiddenOrDetached)]
    fn canvas_hidden_or_detached_js(canvas: &web_sys::HtmlCanvasElement) -> bool;
    #[wasm_bindgen(js_name = unconfigureWebGpuCanvas)]
    fn unconfigure_webgpu_canvas_js(canvas: &web_sys::HtmlCanvasElement) -> bool;
    #[wasm_bindgen(js_name = watchGpu)]
    fn watch_gpu(
        device: &JsValue,
        on_error: &js_sys::Function,
        on_lost: &js_sys::Function,
        terminal: bool,
    ) -> js_sys::Function;
    #[wasm_bindgen(js_name = restoreGpu)]
    fn restore_gpu(device: &JsValue);
    #[wasm_bindgen(js_name = pushScopes)]
    fn push_scopes(device: &JsValue);
    /// Resolves to the first error the scopes caught, as `kind: message`, or null.
    #[wasm_bindgen(js_name = popScopes)]
    fn pop_scopes(device: &JsValue) -> js_sys::Promise;
    #[wasm_bindgen(js_name = probeWebGpuCanvas)]
    fn probe_webgpu_canvas_js(
        device: &JsValue,
        source_canvas: &web_sys::HtmlCanvasElement,
        probe_width: u32,
        probe_height: u32,
        srgb_blend: bool,
        transparent: bool,
    ) -> js_sys::Promise;
    #[wasm_bindgen(js_name = watchWebglContext)]
    fn watch_webgl_context(canvas: &web_sys::HtmlCanvasElement, prevent_default: bool, on_lost: &js_sys::Function, on_restored: &js_sys::Function) -> JsValue;
    #[wasm_bindgen(js_name = webglWatchLost)]
    fn webgl_watch_lost(handle: &JsValue) -> bool;
    #[wasm_bindgen(js_name = disposeWebglWatch)]
    fn dispose_webgl_watch(handle: &JsValue);
}

/// Whether `navigator.gpu` is exposed on this page.
pub(super) fn has_navigator_gpu() -> bool {
    has_navigator_gpu_js()
}

/// Whether the current browser runs Blink/Chromium (and therefore uses Chromium's multi-buffer
/// `WebGPUSwapBufferProvider` pool).
pub(super) fn is_chromium_browser() -> bool {
    is_chromium_browser_js(&JsValue::UNDEFINED)
}

/// The JS `GPUDevice` under `device`; none on WebGL2.
fn js_device(device: &rune_gpu::Device) -> Option<&JsValue> {
    device.as_webgpu().map(|d| d.as_ref())
}

/// The adapter under `device`, as the browser describes it.
pub(crate) fn summary(device: &rune_gpu::Device) -> String {
    js_device(device).map_or_else(|| "WebGL2".into(), gpu_summary)
}

/// Whether `device`'s WebGPU `GPUDevice.adapterInfo` identifies a software/fallback adapter.
pub(super) fn is_software_device(device: &rune_gpu::Device) -> bool {
    js_device(device).is_some_and(is_software_device_js)
}

/// Dispatches a bubbling, cancelable `runegpufallback` DOM `CustomEvent` on `canvas`.
/// Returns `true` when a listener called `event.preventDefault()`.
pub(super) fn dispatch_gpu_fallback(canvas: &web_sys::HtmlCanvasElement, stage: &str, reason: &str) -> bool {
    dispatch_gpu_fallback_js(canvas, stage, reason)
}

/// Marks `canvas` (or `document.documentElement` when `mark_document` is true and no canvas
/// exists) with `data-rune-panicked="true"` and dispatches a bubbling, cancelable `runepanic` DOM
/// `CustomEvent` with `detail: { message, location, phase, island }` on `canvas` (or `window`
/// when `canvas` is `None`). Returns `true` when a listener called `event.preventDefault()`.
pub(super) fn dispatch_panic(
    canvas: Option<&web_sys::HtmlCanvasElement>,
    message: &str,
    location: Option<&str>,
    phase: &str,
    island: Option<&str>,
    mark_document: bool,
) -> bool {
    let null = JsValue::NULL;
    let canvas_js: &JsValue = canvas.map_or(&null, AsRef::as_ref);
    let location_js = location.map_or(JsValue::NULL, JsValue::from_str);
    let island_js = island.map_or(JsValue::NULL, JsValue::from_str);
    dispatch_panic_js(canvas_js, message, &location_js, phase, &island_js, mark_document)
}

/// Whether `canvas` is detached from the document or has no CSS layout box (`display: none` / `hidden`).
pub(super) fn canvas_hidden_or_detached(canvas: &web_sys::HtmlCanvasElement) -> bool {
    canvas_hidden_or_detached_js(canvas)
}

/// Calls `GPUCanvasContext.unconfigure()` on a WebGPU canvas so Chromium releases its swap-buffer
/// pool. Must only be called when the canvas's active backend is `wgpu::Backend::BrowserWebGpu`.
pub(super) fn unconfigure_webgpu_canvas(canvas: &web_sys::HtmlCanvasElement) {
    let _ = unconfigure_webgpu_canvas_js(canvas);
}

/// Probes WebGPU swapchain presentation on fresh detached canvases sized to `probe_size` before
/// locking `source_canvas` to `"webgpu"`, returning the first passing
/// [`super::web_math::WebGpuCanvasProfile`].
pub(super) async fn probe_webgpu_canvas(
    device: &rune_gpu::Device,
    source_canvas: &web_sys::HtmlCanvasElement,
    probe_size: (u32, u32),
    srgb_blend: bool,
    transparent: bool,
) -> Result<super::web_math::WebGpuCanvasProfile, String> {
    let Some(js) = js_device(device) else {
        return Err("WebGPU device handle unavailable for swapchain probe".into());
    };
    let res = rune_core::web_promise::JsFuture::from(probe_webgpu_canvas_js(
        js,
        source_canvas,
        probe_size.0,
        probe_size.1,
        srgb_blend,
        transparent,
    ))
    .await
    .map_err(|e| format!("{e:?}"))?;
    let ok = js_sys::Reflect::get(&res, &JsValue::from_str("ok"))
        .ok()
        .and_then(|v| v.as_bool())
        .unwrap_or(false);
    if !ok {
        let err = js_sys::Reflect::get(&res, &JsValue::from_str("error"))
            .ok()
            .and_then(|v| v.as_string())
            .unwrap_or_else(|| "swapchain probe failed".into());
        return Err(err);
    }
    let format_override = js_sys::Reflect::get(&res, &JsValue::from_str("formatOverride"))
        .ok()
        .and_then(|v| v.as_string())
        .and_then(|name| match name.as_str() {
            "bgra8unorm" => Some(rune_gpu::TextureFormat::Bgra8Unorm),
            "rgba8unorm" => Some(rune_gpu::TextureFormat::Rgba8Unorm),
            _ => None,
        });
    let allow_copy_usage = js_sys::Reflect::get(&res, &JsValue::from_str("allowCopyUsage"))
        .ok()
        .and_then(|v| v.as_bool())
        .unwrap_or(true);
    Ok(super::web_math::WebGpuCanvasProfile { format_override, allow_copy_usage })
}

/// Extracts the captured error string from a settled `popScopes()` promise, suppressing
/// `OperationError` / `AbortError` rejections raised when the `GPUDevice` is lost or destroyed
/// so `device.lost` recovery runs instead of misfiring `Loss::SwapchainError`.
fn pop_scope_outcome(outcome: Result<JsValue, JsValue>) -> Option<String> {
    match outcome {
        Ok(value) => value.as_string(),
        Err(err) => {
            let name = err
                .is_object()
                .then(|| js_sys::Reflect::get(&err, &JsValue::from_str("name")).ok())
                .flatten()
                .and_then(|v| v.as_string());
            if matches!(name.as_deref(), Some("OperationError" | "AbortError")) {
                None
            } else {
                Some(format!("{err:?}"))
            }
        }
    }
}

/// Validation, out-of-memory and internal error scopes on the JS device.
pub(crate) struct Scopes<'d>(&'d JsValue);

impl<'d> Scopes<'d> {
    /// None on WebGL2, which uses `wgpu-core` scopes instead of a JS `GPUDevice`.
    pub(crate) fn push(device: &'d rune_gpu::Device) -> Option<Self> {
        let js = js_device(device)?;
        push_scopes(js);
        Some(Self(js))
    }

    /// Pops the scopes now, and calls `answer` with what they caught when the browser says.
    pub(crate) fn pop(self, answer: impl FnOnce(Option<String>) + 'static) {
        let caught = rune_core::web_promise::JsFuture::from(pop_scopes(self.0));
        rune_core::web_promise::spawn_local(async move {
            answer(pop_scope_outcome(caught.await));
        });
    }
}

/// Registers browser WebGPU JS error scopes and device-summary callbacks into `rune_render`'s
/// `OnceLock` host-service table. Safe to call repeatedly; the first registration wins.
pub(super) fn ensure_web_host_services() {
    rune_render::register_web_host_services(rune_render::WebHostServices {
        push_scopes: push_owned_scopes,
        device_summary: summary,
    });
}

pub(crate) fn push_owned_scopes(device: &rune_gpu::Device) -> Option<rune_render::WebScopes> {
    let js = js_device(device)?.clone();
    push_scopes(&js);
    Some(rune_render::WebScopes::new(move |answer| {
        let caught = rune_core::web_promise::JsFuture::from(pop_scopes(&js));
        rune_core::web_promise::spawn_local(async move {
            answer(pop_scope_outcome(caught.await));
        });
    }))
}

fn log_error_line(log: &mut ErrorLog, adapter: &str, kind: &str, message: &str) -> Option<String> {
    match log.note(message) {
        Note::First => Some(format!("rune: GPU error on {adapter}: {kind}: {message}")),
        Note::New => Some(format!("rune: GPU error: {kind}: {message}")),
        Note::Mute => Some(format!("rune: GPU error: {kind}: {message}\n(further GPU errors on this device aren't logged)")),
        Note::Quiet => None,
    }
}

fn emit_uncaptured_error(adapter: &str, kind: &str, message: &str) {
    rune_core::diagnostic::emit(
        rune_core::diagnostic::DiagnosticSubsystem::Gpu,
        rune_core::diagnostic::DiagnosticSeverity::Error,
        rune_core::diagnostic::DiagnosticCode::GpuUncapturedError,
        None,
        format!("GPU error on {adapter}: {kind}: {message}"),
    );
}

pub(super) fn emit_device_lost(is_webgl: bool, why: &str, window_key: Option<&str>) {
    let kind = if is_webgl { "WebGL2 context" } else { "WebGPU device" };
    rune_core::diagnostic::emit(
        rune_core::diagnostic::DiagnosticSubsystem::Gpu,
        rune_core::diagnostic::DiagnosticSeverity::Error,
        rune_core::diagnostic::DiagnosticCode::GpuDeviceLost,
        window_key,
        format!("the {kind} was lost ({why})"),
    );
}

type WebGlLostSlot = Arc<PageOnly<RefCell<Option<Box<dyn FnOnce(String, bool)>>>>>;

/// Restores Rune's web device-lost and uncaptured-error callbacks after an embedded renderer
/// overwrites single-slot handlers on the shared `wgpu::Device`.
#[derive(Clone)]
pub(crate) struct WebRestore(WebRestoreKind);

#[derive(Clone)]
enum WebRestoreKind {
    WebGpu,
    WebGl2 {
        log: Arc<Mutex<ErrorLog>>,
        gpu_lost: Arc<AtomicBool>,
        error_gen: Arc<AtomicU64>,
        on_lost: WebGlLostSlot,
        terminal: bool,
    },
}

impl WebRestore {
    pub(crate) fn restore(&self, device: &rune_gpu::Device) {
        match &self.0 {
            WebRestoreKind::WebGpu => restore_webgpu(device),
            WebRestoreKind::WebGl2 { log, gpu_lost, error_gen, on_lost, terminal } => {
                install_webgl2_callbacks(
                    device,
                    Arc::clone(log),
                    Arc::clone(gpu_lost),
                    Arc::clone(error_gen),
                    Arc::clone(on_lost),
                    *terminal,
                );
            }
        }
    }
}

/// Clears any foreign JS `device.onuncapturederror` handler on a WebGPU device without touching
/// Rune's `addEventListener('uncapturederror', ...)` or `device.lost.then(...)` watches.
pub(crate) fn restore_webgpu(device: &rune_gpu::Device) {
    if let Some(js) = js_device(device) {
        restore_gpu(js);
    }
}

fn install_webgl2_callbacks(
    device: &rune_gpu::Device,
    log: Arc<Mutex<ErrorLog>>,
    gpu_lost: Arc<AtomicBool>,
    error_gen: Arc<AtomicU64>,
    on_lost: WebGlLostSlot,
    terminal: bool,
) {
    let on_lost_err = Arc::clone(&on_lost);
    let gpu_lost_err = Arc::clone(&gpu_lost);
    device.on_uncaptured_error(Arc::new(move |error: rune_gpu::Error| {
        error_gen.fetch_add(1, Ordering::Release);
        let kind = match &error {
            rune_gpu::Error::Validation { .. } => "GPUValidationError",
            rune_gpu::Error::OutOfMemory { .. } => "GPUOutOfMemoryError",
            rune_gpu::Error::Internal { .. } => "GPUInternalError",
        };
        let message = error.to_string();
        let line = log_error_line(&mut log.lock().unwrap_or_else(|e| e.into_inner()), "WebGL2", kind, &message);
        if let Some(line) = line {
            web_sys::console::error_1(&line.into());
        }
        emit_uncaptured_error("WebGL2", kind, &message);
        if terminal {
            gpu_lost_err.store(true, Ordering::Release);
            let PageOnly(slot) = &*on_lost_err;
            let taken = slot.borrow_mut().take();
            if let Some(lost) = taken {
                lost(format!("uncaptured GPU error ({kind}): {message}, on WebGL2"), false);
            }
        }
    }));
    device.set_device_lost_callback(move |reason, message| {
        gpu_lost.store(true, Ordering::Release);
        if !terminal && reason == rune_gpu::DeviceLostReason::Destroyed { return; }
        let PageOnly(slot) = &*on_lost;
        let taken = slot.borrow_mut().take();
        if let Some(lost) = taken {
            lost(format!("{reason:?}: {message}, on WebGL2"), true);
        }
    });
}

struct WebGpuWatch {
    dispose: js_sys::Function,
    _on_error: Closure<dyn FnMut(String, String)>,
    _on_lost: Closure<dyn FnMut(String, String)>,
}

/// Active per-canvas/island WebGPU `uncapturederror` and `device.lost` watch; disposed on drop.
pub(super) struct GpuWatch(Option<WebGpuWatch>);

impl Drop for GpuWatch {
    fn drop(&mut self) {
        if let Some(watch) = &self.0 {
            let _ = watch.dispose.call0(&JsValue::NULL);
        }
    }
}

/// Logs `device`'s uncaptured errors, and calls `lost` with why and on what adapter if the
/// browser loses it. Handles both WebGPU (through `health.js`) and WebGL2 (through `wgpu-core`
/// callbacks logged to `console.error`), returning the state needed to restore them later and an
/// RAII [`GpuWatch`] that detaches this canvas's JS listeners on drop.
pub(super) fn watch(
    device: &rune_gpu::Device,
    gpu_lost: Arc<AtomicBool>,
    error_gen: Arc<AtomicU64>,
    terminal: bool,
    lost: impl FnOnce(String, bool) + 'static,
) -> (WebRestore, GpuWatch) {
    if let Some(js) = js_device(device) {
        let adapter = gpu_summary(js);
        let log = RefCell::new(ErrorLog::default());
        let lost_slot: std::rc::Rc<RefCell<Option<Box<dyn FnOnce(String, bool)>>>> = std::rc::Rc::new(RefCell::new(Some(Box::new(lost))));
        let on_error = {
            let adapter = adapter.clone();
            let lost_slot = std::rc::Rc::clone(&lost_slot);
            let gpu_lost = Arc::clone(&gpu_lost);
            Closure::<dyn FnMut(String, String)>::new(move |kind: String, message: String| {
                error_gen.fetch_add(1, Ordering::Release);
                let line = log_error_line(&mut log.borrow_mut(), &adapter, &kind, &message);
                if let Some(line) = line {
                    web_sys::console::error_1(&line.into());
                }
                emit_uncaptured_error(&adapter, &kind, &message);
                if terminal {
                    gpu_lost.store(true, Ordering::Release);
                    let taken = lost_slot.borrow_mut().take();
                    if let Some(lost) = taken {
                        lost(format!("uncaptured GPU error ({kind}): {message}, on {adapter}"), false);
                    }
                }
            })
        };
        let on_lost = Closure::<dyn FnMut(String, String)>::new(move |reason: String, message: String| {
            gpu_lost.store(true, Ordering::Release);
            let taken = lost_slot.borrow_mut().take();
            if let Some(lost) = taken {
                lost(format!("{reason}: {message}, on {adapter}"), true);
            }
        });
        let dispose = watch_gpu(
            js,
            on_error.as_ref().unchecked_ref(),
            on_lost.as_ref().unchecked_ref(),
            terminal,
        );
        let watch = GpuWatch(Some(WebGpuWatch {
            dispose,
            _on_error: on_error,
            _on_lost: on_lost,
        }));
        return (WebRestore(WebRestoreKind::WebGpu), watch);
    }
    let log = Arc::new(Mutex::new(ErrorLog::default()));
    let on_lost: WebGlLostSlot = Arc::new(PageOnly(RefCell::new(Some(Box::new(lost)))));
    install_webgl2_callbacks(device, Arc::clone(&log), Arc::clone(&gpu_lost), Arc::clone(&error_gen), Arc::clone(&on_lost), terminal);
    (WebRestore(WebRestoreKind::WebGl2 { log, gpu_lost, error_gen, on_lost, terminal }), GpuWatch(None))
}

/// Active `webglcontextlost` / `webglcontextrestored` DOM listeners on a canvas; removed on drop.
pub(super) struct WebglWatch {
    handle: JsValue,
    _panic_cleanup: super::panic_hook::CleanupGuard,
    _on_lost: Closure<dyn FnMut(String)>,
    _on_restored: Closure<dyn FnMut()>,
}

impl WebglWatch {
    pub(super) fn new(
        canvas: &web_sys::HtmlCanvasElement,
        prevent_default: bool,
        on_lost: impl FnMut(String) + 'static,
        on_restored: impl FnMut() + 'static,
    ) -> Self {
        let on_lost = Closure::<dyn FnMut(String)>::new(on_lost);
        let on_restored = Closure::<dyn FnMut()>::new(on_restored);
        let handle = watch_webgl_context(
            canvas,
            prevent_default,
            on_lost.as_ref().unchecked_ref(),
            on_restored.as_ref().unchecked_ref(),
        );
        let cleanup_handle = handle.clone();
        let _panic_cleanup = super::panic_hook::register_cleanup(move || {
            dispose_webgl_watch(&cleanup_handle);
        });
        Self { handle, _panic_cleanup, _on_lost: on_lost, _on_restored: on_restored }
    }

    pub(super) fn is_lost(&self) -> bool {
        webgl_watch_lost(&self.handle)
    }
}

impl Drop for WebglWatch {
    fn drop(&mut self) {
        dispose_webgl_watch(&self.handle);
    }
}

struct PageOnly<T>(T);
// SAFETY: wasm32 without threads: there is one thread, and every callback runs on it.
#[allow(unsafe_code)]
unsafe impl<T> Send for PageOnly<T> {}
// SAFETY: wasm32 without threads: there is one thread, and every callback runs on it.
#[allow(unsafe_code)]
unsafe impl<T> Sync for PageOnly<T> {}
