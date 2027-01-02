//! Synchronous early-call split-chunk load records (`window.__runeSplitSyncLoads`).

/// Record of a split chunk fetched or instantiated synchronously by an early call (`loadSync`).
///
/// Exposed on browser `wasm32-unknown-unknown` builds via [`super::sync_loads`] (backed by
/// `window.__runeSplitSyncLoads()` in `scripts/web-chunk-loader.mjs`).
#[derive(Clone, Debug, PartialEq)]
#[non_exhaustive]
pub struct SyncLoad {
    /// Logical chunk name (for example `cold-0` or `shared`).
    pub chunk: Box<str>,
    /// Raw `.wasm` bytes fetched synchronously (`0` when already pre-compiled).
    pub bytes: u64,
    /// Synchronous fetch duration in milliseconds.
    pub fetch_ms: f64,
    /// Synchronous `WebAssembly.Module` compile duration in milliseconds.
    pub compile_ms: f64,
    /// `Table(0)` slot whose placeholder stub triggered the load, when triggered by a stub.
    pub slot: Option<u32>,
    /// Triggering function name from the chunk's `name` section or the loader's slot map, when available.
    pub function: Option<Box<str>>,
}

#[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
pub(super) fn read_js_sync_loads() -> Vec<SyncLoad> {
    use wasm_bindgen::{JsCast, JsValue};

    let Some(window) = web_sys::window() else {
        return Vec::new();
    };
    let Ok(prop) = js_sys::Reflect::get(&window, &JsValue::from_str("__runeSplitSyncLoads")) else {
        return Vec::new();
    };
    let Ok(func) = prop.dyn_into::<js_sys::Function>() else {
        return Vec::new();
    };
    let Ok(ret) = func.call0(&window) else {
        return Vec::new();
    };
    if !js_sys::Array::is_array(&ret) {
        return Vec::new();
    }
    let arr = js_sys::Array::from(&ret);
    let len = arr.length();
    let mut out = Vec::with_capacity(len as usize);
    for idx in 0..len {
        let item = arr.get(idx);
        if !item.is_object() {
            continue;
        }
        let Some(chunk) = read_opt_str(&item, "chunk").filter(|s| !s.is_empty()) else {
            continue;
        };
        let bytes = read_nonneg_f64(&item, "bytes")
            .map_or(0, |v| v.min(u64::MAX as f64) as u64);
        let fetch_ms = read_nonneg_f64(&item, "fetchMs").unwrap_or(0.0);
        let compile_ms = read_nonneg_f64(&item, "compileMs").unwrap_or(0.0);
        let slot = read_nonneg_f64(&item, "slot")
            .filter(|&v| v <= f64::from(u32::MAX) && v.fract() == 0.0)
            .map(|v| v as u32);
        let function = read_opt_str(&item, "function")
            .filter(|s| !s.is_empty())
            .map(String::into_boxed_str);
        out.push(SyncLoad {
            chunk: chunk.into_boxed_str(),
            bytes,
            fetch_ms,
            compile_ms,
            slot,
            function,
        });
    }
    out
}

#[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
fn read_opt_str(obj: &wasm_bindgen::JsValue, key: &str) -> Option<String> {
    js_sys::Reflect::get(obj, &wasm_bindgen::JsValue::from_str(key))
        .ok()
        .and_then(|v| v.as_string())
}

#[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
fn read_nonneg_f64(obj: &wasm_bindgen::JsValue, key: &str) -> Option<f64> {
    let v = js_sys::Reflect::get(obj, &wasm_bindgen::JsValue::from_str(key))
        .ok()
        .and_then(|v| v.as_f64())?;
    (v.is_finite() && v >= 0.0).then_some(v)
}
