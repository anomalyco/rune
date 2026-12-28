//! Browser `sessionStorage` + `window.__runeDevSave` / `pagehide` bridge for `App::dev_state`
//! in `wasm32` dev builds.

use std::{cell::{Cell, RefCell}, rc::{Rc, Weak}};
use rune_window::platform::web::WindowExtWebSys;
use wasm_bindgen::{JsCast, JsValue, closure::Closure, prelude::wasm_bindgen};

#[wasm_bindgen(module = "/src/platform/web/dev_state.js")]
extern "C" {
    #[wasm_bindgen(js_name = devStatePathname)]
    fn dev_state_pathname() -> String;
    #[wasm_bindgen(js_name = takeDevState)]
    fn take_dev_state(key: &str) -> Option<String>;
    #[wasm_bindgen(js_name = writeDevState)]
    fn write_dev_state(key: &str, value: &str) -> bool;
    #[wasm_bindgen(js_name = clearDevState)]
    fn clear_dev_state(key: &str);
    #[wasm_bindgen(js_name = installDevStateSave)]
    fn install_dev_state_save(callback: &js_sys::Function) -> js_sys::Function;
    #[wasm_bindgen(js_name = installDevTeardown)]
    fn install_dev_teardown(request_exit: &js_sys::Function) -> js_sys::Function;
    #[wasm_bindgen(js_name = installDevRebuild)]
    fn install_dev_rebuild(request_rebuild: &js_sys::Function) -> js_sys::Function;
    #[wasm_bindgen(js_name = stashDevGpu)]
    fn stash_dev_gpu(
        adapter: &JsValue,
        device: &JsValue,
        canvas: Option<&web_sys::HtmlCanvasElement>,
        format_override: Option<&str>,
        allow_copy_usage: bool,
    ) -> bool;
    #[wasm_bindgen(js_name = takeDevGpu)]
    fn take_dev_gpu() -> JsValue;
}

/// App-scoped `sessionStorage` key for this web page, app title, and optional canvas id.
pub(super) fn storage_key(title: &str, canvas_id: Option<&str>) -> String {
    let pathname = dev_state_pathname();
    crate::app::dev_state::storage_key(title, canvas_id, &pathname)
}

/// Reads and clears any stored dev-state snapshot for `key`, rejecting oversized or malformed data.
pub(super) fn take_stored(key: &str) -> Option<Vec<u8>> {
    let raw = take_dev_state(key)?;
    crate::app::dev_state::decode_payload(&raw)
}

/// Encodes and writes `bytes` to `sessionStorage` under `key`, or clears any stale entry when
/// `bytes` exceeds the size cap.
fn store_bytes(key: &str, bytes: &[u8]) {
    match crate::app::dev_state::encode_payload(bytes) {
        Some(encoded) => {
            let _ = write_dev_state(key, &encoded);
        }
        None => clear_dev_state(key),
    }
}

/// Unregisters the `window.__runeDevSave` and `pagehide` save callback when `Running` drops.
pub(super) struct Guard {
    dispose: js_sys::Function,
    _panic_cleanup: super::panic_hook::CleanupGuard,
    _closure: Closure<dyn Fn()>,
}

impl Drop for Guard {
    fn drop(&mut self) {
        self.dispose.call0(&JsValue::UNDEFINED).ok();
    }
}

/// Installs the reload save hook for a running web app with `App::dev_state` configured.
pub(super) fn install(key: String, running: Weak<RefCell<Option<super::Running>>>) -> Guard {
    let closure = Closure::<dyn Fn()>::new(move || {
        if super::panic_hook::is_panicked() { return; }
        let Some(cell) = running.upgrade() else { return };
        let _web_turn = rune_window::platform::web::enter_web_external_turn();
        let Ok(mut guard) = cell.try_borrow_mut() else { return };
        let Some(r) = guard.as_mut() else { return };
        let _island = r.panic_target.enter();
        if let Some(bytes) = r.app.save_dev_state() {
            store_bytes(&key, &bytes);
        }
    });
    let dispose = install_dev_state_save(closure.as_ref().unchecked_ref());
    let cleanup_dispose = dispose.clone();
    let _panic_cleanup = super::panic_hook::register_cleanup(move || {
        cleanup_dispose.call0(&JsValue::UNDEFINED).ok();
    });
    Guard { dispose, _panic_cleanup, _closure: closure }
}

/// Unregisters `window.__runeDevTeardown` and `window.__runeDevRebuild` when `Browser` exits or
/// panics, resolving any in-flight in-page dev-swap teardown promise once `Browser::exiting`
/// finishes releasing (or handing off) DOM and GPU state.
pub(super) struct TeardownGuard {
    finish: js_sys::Function,
    dispose_rebuild: js_sys::Function,
    requested: Rc<Cell<bool>>,
    done: bool,
    _panic_cleanup: super::panic_hook::CleanupGuard,
    _closure: Closure<dyn Fn() -> bool>,
    _rebuild_closure: Closure<dyn Fn(Option<String>) -> bool>,
}

impl TeardownGuard {
    /// Whether the current exit was requested by `window.__runeDevTeardown` for an in-page swap.
    pub(super) fn is_requested(&self) -> bool {
        self.requested.get()
    }

    /// Signals that `Browser::exiting` completed cleanly so `reload.js` can start the new module.
    pub(super) fn complete(mut self) {
        self.done = true;
        self.dispose_rebuild.call0(&JsValue::UNDEFINED).ok();
        self.finish.call1(&JsValue::UNDEFINED, &JsValue::TRUE).ok();
    }
}

impl Drop for TeardownGuard {
    fn drop(&mut self) {
        self.dispose_rebuild.call0(&JsValue::UNDEFINED).ok();
        if !self.done {
            self.finish.call1(&JsValue::UNDEFINED, &JsValue::FALSE).ok();
        }
    }
}

/// Installs `window.__runeDevTeardown` and `window.__runeDevRebuild` for a primary web app so
/// `--dev --watch` can either swap a single cold split chunk in place or cleanly exit and swap the
/// full Wasm module while handing off the live WebGPU adapter, device, and owned canvas.
pub(super) fn install_teardown(proxy: rune_window::event_loop::EventLoopProxy<super::Wake>) -> TeardownGuard {
    let requested = Rc::new(Cell::new(false));
    let requested_flag = Rc::clone(&requested);
    let teardown_proxy = proxy.clone();
    let closure = Closure::<dyn Fn() -> bool>::new(move || {
        if super::panic_hook::is_panicked() {
            return false;
        }
        requested_flag.set(true);
        let ok = teardown_proxy.send_event(super::Wake::DevTeardown).is_ok();
        if !ok {
            requested_flag.set(false);
        }
        ok
    });
    let rebuild_closure = Closure::<dyn Fn(Option<String>) -> bool>::new(move |build_id: Option<String>| {
        if super::panic_hook::is_panicked() {
            return false;
        }
        #[cfg(target_os = "unknown")]
        if let Some(id) = build_id.as_deref() {
            crate::split::web::accept_dev_build_id(id);
        }
        #[cfg(not(target_os = "unknown"))]
        let _ = build_id;
        proxy.send_event(super::Wake::DevRebuild).is_ok()
    });
    let finish = install_dev_teardown(closure.as_ref().unchecked_ref());
    let dispose_rebuild = install_dev_rebuild(rebuild_closure.as_ref().unchecked_ref());
    let cleanup_finish = finish.clone();
    let cleanup_rebuild = dispose_rebuild.clone();
    let _panic_cleanup = super::panic_hook::register_cleanup(move || {
        cleanup_rebuild.call0(&JsValue::UNDEFINED).ok();
        cleanup_finish.call1(&JsValue::UNDEFINED, &JsValue::FALSE).ok();
    });
    TeardownGuard {
        finish,
        dispose_rebuild,
        requested,
        done: false,
        _panic_cleanup,
        _closure: closure,
        _rebuild_closure: rebuild_closure,
    }
}

fn destroy_js_device(device: &JsValue) {
    if !device.is_object() {
        return;
    }
    if let Ok(destroy) = js_sys::Reflect::get(device, &JsValue::from_str("destroy"))
        && let Ok(func) = destroy.dyn_into::<js_sys::Function>()
    {
        func.call0(device).ok();
    }
}

fn stash_handoff(gpu: &crate::render::Gpu, owned_canvas: Option<&web_sys::HtmlCanvasElement>) -> bool {
    if gpu.adapter.get_info().backend != rune_gpu::Backend::BrowserWebGpu || gpu.is_lost() {
        return false;
    }
    let profile = gpu.web_canvas_profile();
    let format_override = match profile.format_override {
        Some(rune_gpu::TextureFormat::Bgra8Unorm) => Some("bgra8unorm"),
        Some(rune_gpu::TextureFormat::Rgba8Unorm) => Some("rgba8unorm"),
        _ => None,
    };
    stash_dev_gpu(
        gpu.adapter.as_js_value(),
        gpu.device.as_js_value(),
        owned_canvas,
        format_override,
        profile.allow_copy_usage,
    )
}

/// Claims a parked WebGPU adapter/device and optional Rune-owned `<canvas>` left by the previous
/// `--dev --watch` module instance. Sets `app.gpu` when compatible and returns
/// `(reused_owned_canvas, adopted_from_handoff)`.
pub(super) fn take_handoff_for_app(
    app: &mut super::app::PendingApp,
    has_host_canvas: bool,
) -> (Option<web_sys::HtmlCanvasElement>, bool) {
    let entry = take_dev_gpu();
    if !entry.is_object() {
        return (None, false);
    }
    let get = |key: &str| js_sys::Reflect::get(&entry, &JsValue::from_str(key)).unwrap_or(JsValue::UNDEFINED);
    let adapter_val = get("adapter");
    let device_val = get("device");
    let parked_canvas = get("canvas").dyn_into::<web_sys::HtmlCanvasElement>().ok();
    let asked = super::cpu_first_asked();
    let cpu_only = cfg!(feature = "cpu-boot")
        && (app.cpu_first == crate::CpuFirst::Only
            || asked.as_deref().is_some_and(|s| s.trim().eq_ignore_ascii_case("only")));
    if app.gpu.is_some() || cpu_only {
        destroy_js_device(&device_val);
        if let Some(c) = parked_canvas { c.remove(); }
        return (None, false);
    }
    let Some(adapter) = rune_gpu::Adapter::from_js_value(adapter_val) else {
        destroy_js_device(&device_val);
        if let Some(c) = parked_canvas { c.remove(); }
        return (None, false);
    };
    let Some((device, queue)) = rune_gpu::Device::from_js_value(device_val.clone(), adapter.get_info()) else {
        destroy_js_device(&device_val);
        if let Some(c) = parked_canvas { c.remove(); }
        return (None, false);
    };
    let optional_features = app.compositor_features
        | rune_gpu::Features::DUAL_SOURCE_BLENDING
        | rune_gpu::Features::TEXTURE_COMPRESSION_BC
        | rune_gpu::Features::TEXTURE_COMPRESSION_ASTC;
    let (required_features, _) = crate::gpu::experimental::resolve(adapter.features(), optional_features);
    if !device.features().contains(required_features) {
        device.destroy();
        if let Some(c) = parked_canvas { c.remove(); }
        return (None, false);
    }
    let format_override = get("formatOverride").as_string().and_then(|name| match name.as_str() {
        "bgra8unorm" => Some(rune_gpu::TextureFormat::Bgra8Unorm),
        "rgba8unorm" => Some(rune_gpu::TextureFormat::Rgba8Unorm),
        _ => None,
    });
    let allow_copy_usage = get("allowCopyUsage").as_bool().unwrap_or(true);
    let mut descriptor = rune_gpu::InstanceDescriptor::new_without_display_handle();
    descriptor.backends = rune_gpu::Backends::BROWSER_WEBGPU;
    let instance = rune_gpu::Instance::new(descriptor);
    let gpu = crate::render::Gpu::from_device(instance, adapter, device, queue);
    gpu.set_web_canvas_profile(super::web_math::WebGpuCanvasProfile { format_override, allow_copy_usage });
    app.gpu = Some(gpu);
    let reused_canvas = match parked_canvas {
        Some(c) if !has_host_canvas && c.is_connected() => {
            c.style().remove_property("opacity").ok();
            Some(c)
        }
        Some(c) => {
            c.remove();
            None
        }
        None => None,
    };
    (reused_canvas, true)
}

/// Closes `running`, `pending`, `shared_webgpu`, and `window` during `Browser::exiting` when the
/// exit was triggered by `window.__runeDevTeardown`, parking a live WebGPU device/adapter and
/// Rune-owned `<canvas>` for the replacement module instead of destroying them. Returns `false`
/// when the caller should run normal teardown.
pub(super) fn stash_and_close(browser: &mut super::Browser) -> bool {
    if !browser.dev_teardown.as_ref().is_some_and(TeardownGuard::is_requested)
        || super::panic_hook::is_panicked()
        || browser.terminal.failed()
    {
        return false;
    }
    let mut owned_from_running = None;
    let mut running_lost = false;
    let running = browser.running.try_borrow_mut().ok().and_then(|mut r| r.take());
    if let Some(mut r) = running {
        running_lost = r.gpu_device_lost;
        if !running_lost
            && r.owns_gpu_device
            && browser.shared_webgpu.is_none()
            && let Some(side) = r.draw.gpu()
            && !side.gpu.is_lost()
            && let Some(cloned) = super::islands::clone_shared_webgpu(&side.gpu)
        {
            r.owns_gpu_device = false;
            owned_from_running = Some(cloned);
        }
        r.close(true);
    }
    let pending = browser.pending.borrow_mut().take();
    if let Some(Ok(ready)) = pending {
        drop(ready.renderer);
        ready.gpu.device.destroy();
    }
    let shared = browser.shared_webgpu.take().or(owned_from_running);
    let window = browser.window.take();
    let owned_canvas = browser.owns_canvas.then(|| window.as_ref().and_then(|w| w.html_canvas())).flatten();
    let mut stashed = false;
    if let Some(shared) = shared {
        if !running_lost
            && !shared.gpu.is_lost()
            && shared.gpu.adapter.get_info().backend == rune_gpu::Backend::BrowserWebGpu
        {
            shared.gpu.device.release_caches();
            stashed = stash_handoff(&shared.gpu, owned_canvas.as_ref());
        }
        if !stashed {
            shared.gpu.device.destroy();
        }
    }
    if !stashed && let Some(canvas) = owned_canvas {
        canvas.remove();
    }
    drop(window);
    true
}

/// Clears cached memos, invalidates the running view tree, and requests an urgent redraw after an
/// in-place cold split-chunk hot swap.
pub(super) fn rebuild_after_chunk_swap(browser: &mut super::Browser) {
    #[cfg(feature = "hot")]
    crate::runtime::hot::hub().patched();
    let needs_redraw = if let Ok(mut running) = browser.running.try_borrow_mut()
        && let Some(r) = &mut *running
    {
        let _island = r.panic_target.enter();
        r.app.rt_mut().invalidate_after_hot_swap();
        r.last_presented = None;
        r.frame_touch.mark_full();
        r.frame_cap.arm_urgent();
        let hidden = !browser.shared.is_visible();
        if super::web_math::raf_wake::web_canvas_wake_covered(r.raf_wake, hidden, r.suspended) {
            r.note_covered_dirty();
            false
        } else {
            true
        }
    } else {
        false
    };
    if needs_redraw {
        browser.request_primary_redraw();
    }
}
