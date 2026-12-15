//! Process-wide startup opt-in for wgpu experimental device features.
//!
//! By default (`wgpu::ExperimentalFeatures::disabled()`), bits in
//! [`wgpu::Features::all_experimental_mask()`] (such as `EXPERIMENTAL_RAY_QUERY` and
//! `EXPERIMENTAL_MESH_SHADER`) are stripped from `required_features` before calling
//! `wgpu::Adapter::request_device`, so a compositor that asks for experimental features still
//! gets a working device (without those features) on every backend instead of failing device
//! creation with `ExperimentalFeaturesNotEnabled`.
//!
//! Storing the caller-supplied [`wgpu::ExperimentalFeatures`] token directly preserves wgpu's
//! `unsafe` soundness gate with zero `unsafe` code here: the only way to construct an enabled
//! token is `unsafe { wgpu::ExperimentalFeatures::enabled() }`.

use std::sync::Mutex;

static EXPERIMENTAL: Mutex<crate::ExperimentalFeatures> =
    Mutex::new(crate::ExperimentalFeatures::disabled());

/// Sets the process-wide startup [`wgpu::ExperimentalFeatures`] token for devices created from
/// now on.
///
/// Returns `true` when `features.is_enabled()` changed, so callers can restart or discard any
/// prewarmed or parked GPU built under the previous setting. Passing
/// [`wgpu::ExperimentalFeatures::disabled()`] restores the default safe behavior.
pub fn choose(features: crate::ExperimentalFeatures) -> bool {
    let mut slot = EXPERIMENTAL.lock().unwrap_or_else(|e| e.into_inner());
    let changed = slot.is_enabled() != features.is_enabled();
    *slot = features;
    changed
}

/// Returns the currently configured process-wide [`wgpu::ExperimentalFeatures`] token
/// (`wgpu::ExperimentalFeatures::disabled()` by default).
pub fn current() -> crate::ExperimentalFeatures {
    *EXPERIMENTAL.lock().unwrap_or_else(|e| e.into_inner())
}

/// Returns whether wgpu experimental features are currently opted in process-wide.
pub fn is_enabled() -> bool {
    current().is_enabled()
}

/// Strips [`wgpu::Features::all_experimental_mask()`] from `features` when `experimental` is
/// disabled; returns `features` unchanged when `experimental` is enabled.
pub fn filter_with(
    features: crate::Features,
    experimental: crate::ExperimentalFeatures,
) -> crate::Features {
    if experimental.is_enabled() {
        features
    } else {
        features - crate::Features::all_experimental_mask()
    }
}

/// Strips [`wgpu::Features::all_experimental_mask()`] from `features` unless experimental
/// features are currently opted in process-wide.
pub fn filter(features: crate::Features) -> crate::Features {
    filter_with(features, current())
}

/// Computes `(required_features, experimental_features)` for `wgpu::DeviceDescriptor` from an
/// adapter's advertised features, Rune + compositor `optional_features`, and a single
/// `experimental` token snapshot.
///
/// - When `experimental` is disabled, every bit in [`wgpu::Features::all_experimental_mask()`] is
///   dropped so `request_device` never fails with `ExperimentalFeaturesNotEnabled`.
/// - When `experimental` is enabled, requested experimental bits supported by the adapter stay in
///   `required_features`, and `experimental` is forwarded only if at least one experimental bit is
///   actually requested (least privilege).
pub fn resolve_with(
    adapter_features: crate::Features,
    optional_features: crate::Features,
    experimental: crate::ExperimentalFeatures,
) -> (crate::Features, crate::ExperimentalFeatures) {
    let required = adapter_features & filter_with(optional_features, experimental);
    let token = if required.intersects(crate::Features::all_experimental_mask()) {
        experimental
    } else {
        crate::ExperimentalFeatures::disabled()
    };
    (required, token)
}

/// Snapshot-consistent wrapper over [`resolve_with`] using the active process-wide setting.
///
/// Reads the token once so `required_features` and `experimental_features` can never disagree
/// under concurrent [`choose`] calls.
pub fn resolve(
    adapter_features: crate::Features,
    optional_features: crate::Features,
) -> (crate::Features, crate::ExperimentalFeatures) {
    resolve_with(adapter_features, optional_features, current())
}

/// Resets the process-wide experimental features token back to disabled.
#[doc(hidden)]
pub fn clear() {
    *EXPERIMENTAL.lock().unwrap_or_else(|e| e.into_inner()) =
        crate::ExperimentalFeatures::disabled();
}

#[cfg(test)]
#[path = "experimental_tests.rs"]
mod tests;
