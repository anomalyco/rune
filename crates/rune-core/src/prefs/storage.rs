//! Browser durable-storage helpers over `navigator.storage.persist()`,
//! `navigator.storage.persisted()`, and `navigator.storage.estimate()`.
//!
//! Feature-detected via `js_sys::Reflect` on browser `wasm32` targets so apps can request
//! persistent storage and inspect origin usage/quota bytes without custom JS glue. On native and
//! non-browser targets (or browsers without the Storage API), every helper resolves to `None`.

/// Approximate origin storage usage and quota reported by `navigator.storage.estimate()`, in bytes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct StorageEstimate {
    /// Bytes currently used by this origin, when reported by the browser.
    pub usage: Option<u64>,
    /// Total byte quota available to this origin, when reported by the browser.
    pub quota: Option<u64>,
}

impl StorageEstimate {
    /// Remaining bytes before the quota (`quota.saturating_sub(usage)`), when both are known.
    pub const fn remaining(&self) -> Option<u64> {
        match (self.usage, self.quota) {
            (Some(usage), Some(quota)) => Some(quota.saturating_sub(usage)),
            _ => None,
        }
    }
}

/// Parses the numeric `usage` and `quota` fields of a browser `StorageEstimate` dictionary.
/// Returns `None` when neither field contains a finite, non-negative number.
#[cfg_attr(
    not(any(test, all(target_arch = "wasm32", target_os = "unknown"))),
    allow(dead_code)
)]
pub(crate) fn parse_storage_estimate(
    usage: Option<f64>,
    quota: Option<f64>,
) -> Option<StorageEstimate> {
    let usage = parse_byte_count(usage);
    let quota = parse_byte_count(quota);
    if usage.is_none() && quota.is_none() {
        return None;
    }
    Some(StorageEstimate { usage, quota })
}

#[cfg_attr(
    not(any(test, all(target_arch = "wasm32", target_os = "unknown"))),
    allow(dead_code)
)]
fn parse_byte_count(value: Option<f64>) -> Option<u64> {
    let n = value?;
    if !n.is_finite() || n < 0.0 {
        return None;
    }
    Some(n.trunc() as u64)
}

/// Asks the browser to keep this origin's storage across eviction pressure via
/// `navigator.storage.persist()`.
///
/// Returns `Some(true)` if persistent storage was granted, `Some(false)` if denied, or `None` on
/// native targets and browsers that do not expose `navigator.storage.persist()`.
pub async fn storage_persist() -> Option<bool> {
    #[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
    {
        call_storage_promise("persist").await?.as_bool()
    }
    #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
    {
        None
    }
}

/// Queries whether this origin's storage is already marked persistent via
/// `navigator.storage.persisted()`.
///
/// Returns `Some(true)` / `Some(false)` on supported browsers, or `None` on native targets and
/// browsers without `navigator.storage.persisted()`.
pub async fn storage_persisted() -> Option<bool> {
    #[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
    {
        call_storage_promise("persisted").await?.as_bool()
    }
    #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
    {
        None
    }
}

/// Reads the browser's approximate origin storage usage and quota via
/// `navigator.storage.estimate()`.
///
/// Returns `None` on native targets, in browsers without `navigator.storage.estimate()`, or when
/// the promise rejects or returns no valid numeric fields.
pub async fn storage_estimate() -> Option<StorageEstimate> {
    #[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
    {
        use js_sys::Reflect;
        use wasm_bindgen::JsValue;

        let obj = call_storage_promise("estimate").await?;
        if obj.is_null() || obj.is_undefined() || !obj.is_object() {
            return None;
        }
        let usage = Reflect::get(&obj, &JsValue::from_str("usage"))
            .ok()
            .and_then(|v| v.as_f64());
        let quota = Reflect::get(&obj, &JsValue::from_str("quota"))
            .ok()
            .and_then(|v| v.as_f64());
        parse_storage_estimate(usage, quota)
    }
    #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
    {
        None
    }
}

#[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
fn navigator_storage() -> Option<wasm_bindgen::JsValue> {
    use js_sys::Reflect;
    use wasm_bindgen::JsValue;

    let navigator = Reflect::get(&js_sys::global(), &JsValue::from_str("navigator"))
        .ok()
        .filter(|v| !v.is_null() && !v.is_undefined() && v.is_object())?;
    Reflect::get(&navigator, &JsValue::from_str("storage"))
        .ok()
        .filter(|v| !v.is_null() && !v.is_undefined() && v.is_object())
}

#[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
async fn call_storage_promise(method: &str) -> Option<wasm_bindgen::JsValue> {
    use js_sys::{Function, Promise, Reflect};
    use wasm_bindgen::{JsCast, JsValue};
    use wasm_bindgen_futures::JsFuture;

    let storage = navigator_storage()?;
    let func = Reflect::get(&storage, &JsValue::from_str(method))
        .ok()?
        .dyn_into::<Function>()
        .ok()?;
    let promise = func
        .call0(&storage)
        .ok()?
        .dyn_into::<Promise>()
        .ok()?;
    JsFuture::from(promise).await.ok()
}
