//! Metal external textures (`wgpu::ExternalTexture`, `texture_external`): wraps 1–3 validated 2D
//! plane texture views together with an immutable 208-byte `NagaExternalTextureParams` shared
//! uniform buffer matching `wgpu` 30.0.1's MSL lowering.

#![forbid(unsafe_code)]

use std::sync::Arc;

use objc2::rc::Retained;
use objc2_metal::{MTLResource, MTLTexture};
use rune_core::sync::Mutex;
use wgpu::custom::ExternalTextureInterface;

use crate::external_texture::{
    ExternalTextureParams, PARAMS_BYTES, PlaneInfo, expand_plane_indices, require_feature,
    validate_create_external_texture, validate_texture_view_binding,
};
use super::resource::{BufferRaw, MetalView, ViewRaw};
use super::store::Store;
use super::{Obj, Shared};

/// Live plane views and uniform parameter buffer backing a valid `MetalExternalTexture`.
#[derive(Debug)]
struct ExternalTextureLive {
    /// 1..=3 distinct plane views in descriptor order.
    planes: Vec<Arc<ViewRaw>>,
    /// Immutable 208-byte `NagaExternalTextureParams` buffer.
    params: Arc<Store>,
}

#[derive(Debug)]
enum ExternalTextureState {
    Live(ExternalTextureLive),
    /// Creation failed (validation or OOM already reported to the device error scope).
    Invalid,
    /// Explicitly destroyed via `wgpu::ExternalTexture::destroy`.
    Destroyed,
}

/// Resolved Metal bindings for a single `BindingType::ExternalTexture` bind group entry.
pub(super) struct BoundExternalTexture {
    /// Distinct source plane views to track for shared-texture in-flight use, lazy clears, and
    /// foreign `Owner` retention.
    pub(super) views: Vec<Arc<ViewRaw>>,
    /// Three `MTLTexture` bindings in Naga's `[plane0, plane1, plane2]` order (unused planes
    /// alias `plane0`).
    pub(super) planes: [Obj<dyn MTLTexture>; 3],
    /// Constant buffer holding `NagaExternalTextureParams`.
    pub(super) params: Arc<Store>,
}

/// Native Metal backing type for `wgpu::ExternalTexture`.
pub(crate) struct MetalExternalTexture {
    device_id: usize,
    state: Mutex<ExternalTextureState>,
}
super::shader::debug_stub!(MetalExternalTexture);

/// Extracts pure validation metadata from a native Metal texture view.
fn view_plane_info(view: &ViewRaw) -> PlaneInfo {
    PlaneInfo {
        format: view.format,
        aspect: view.aspect,
        dimension: view.dimension,
        sample_count: view.sample_count,
        mip_level_count: view.range.mips,
        usage: view.usage,
    }
}

/// Returns `true` when `view` belongs to `shared`'s logical device (or for `texture_from_raw` /
/// drawable views without a `MetalDevice` tag, wraps a texture on the same `MTLDevice`).
fn view_matches_device(shared: &Shared, view: &ViewRaw) -> bool {
    if let Some(id) = view.device_id {
        return id == shared.device_id();
    }
    match &view.raw {
        Some(mtl) => Retained::as_ptr(&mtl.device()) == Retained::as_ptr(&shared.device),
        None => true,
    }
}

impl MetalExternalTexture {
    fn invalid(device_id: usize) -> Self {
        Self {
            device_id,
            state: Mutex::new(ExternalTextureState::Invalid),
        }
    }

    /// Validates `desc` and `planes`, allocates the immutable `NagaExternalTextureParams` buffer,
    /// and returns a `MetalExternalTexture` (reporting errors to `shared` instead of panicking).
    pub(crate) fn new(
        shared: &Shared,
        device_features: wgpu::Features,
        desc: &wgpu::ExternalTextureDescriptor<'_>,
        planes: &[&wgpu::TextureView],
    ) -> Self {
        let device_id = shared.device_id();
        let label = desc.label.unwrap_or("external texture");
        if let Err(msg) = require_feature(device_features, label) {
            shared.report(wgpu::ErrorFilter::Validation, msg);
            return Self::invalid(device_id);
        }

        let mut views = Vec::with_capacity(planes.len());
        let mut infos = Vec::with_capacity(planes.len());
        let mut has_invalid_view = false;
        for (i, plane) in planes.iter().enumerate() {
            let Some(mv) = plane.as_custom::<MetalView>() else {
                shared.report(
                    wgpu::ErrorFilter::Validation,
                    format!("{label}: external texture plane {i} does not belong to Rune's Metal backend"),
                );
                return Self::invalid(device_id);
            };
            if !view_matches_device(shared, &mv.raw) {
                shared.report(
                    wgpu::ErrorFilter::Validation,
                    format!("{label}: external texture plane {i} belongs to a different device"),
                );
                return Self::invalid(device_id);
            }
            if mv.raw.raw.is_none() {
                has_invalid_view = true;
            }
            infos.push(view_plane_info(&mv.raw));
            views.push(mv.raw.clone());
        }

        if let Err(msg) = validate_create_external_texture(device_features, desc, &infos, label) {
            shared.report(wgpu::ErrorFilter::Validation, msg);
            return Self::invalid(device_id);
        }
        if has_invalid_view {
            // The underlying texture/view already reported its error when it failed to create.
            return Self::invalid(device_id);
        }

        let bytes = ExternalTextureParams::from_desc(desc).to_bytes();
        let params_label = desc.label.map(|l| format!("{l} params"));
        let Some(buf) = BufferRaw::with_bytes(shared, &bytes, params_label.as_deref()) else {
            shared.report(
                wgpu::ErrorFilter::OutOfMemory,
                format!(
                    "{label}: Metal could not allocate {PARAMS_BYTES}-byte external texture params buffer"
                ),
            );
            return Self::invalid(device_id);
        };

        Self {
            device_id,
            state: Mutex::new(ExternalTextureState::Live(ExternalTextureLive {
                planes: views,
                params: Arc::new(Store::new(buf)),
            })),
        }
    }

    /// Snapshots `self` for binding into a `BindGroup` on `shared`. Returns `None` if `self` is
    /// invalid, destroyed, or belongs to a different device (reporting `Validation` for the latter
    /// two cases).
    pub(super) fn snapshot_for_bind(
        &self,
        shared: &Shared,
        binding: u32,
        label: &str,
    ) -> Option<BoundExternalTexture> {
        if self.device_id != shared.device_id() {
            shared.report(
                wgpu::ErrorFilter::Validation,
                format!("{label}: binding {binding} external texture belongs to a different device"),
            );
            return None;
        }
        let guard = self.state.lock();
        match &*guard {
            ExternalTextureState::Invalid => None,
            ExternalTextureState::Destroyed => {
                drop(guard);
                shared.report(
                    wgpu::ErrorFilter::Validation,
                    format!("{label}: binding {binding} external texture has been destroyed"),
                );
                None
            }
            ExternalTextureState::Live(live) => {
                let [i0, i1, i2] = expand_plane_indices(live.planes.len())?;
                let p0 = live.planes.get(i0)?.raw.as_ref()?.clone();
                let p1 = live.planes.get(i1)?.raw.as_ref()?.clone();
                let p2 = live.planes.get(i2)?.raw.as_ref()?.clone();
                Some(BoundExternalTexture {
                    views: live.planes.clone(),
                    planes: [p0, p1, p2],
                    params: live.params.clone(),
                })
            }
        }
    }
}

impl ExternalTextureInterface for MetalExternalTexture {
    fn destroy(&self) {
        let old = {
            let mut guard = self.state.lock();
            if matches!(*guard, ExternalTextureState::Live(_)) {
                Some(std::mem::replace(&mut *guard, ExternalTextureState::Destroyed))
            } else {
                None
            }
        };
        drop(old);
    }
}

/// Validates and expands a plain `wgpu::TextureView` bound directly to a
/// `wgpu::BindingType::ExternalTexture` layout entry, repeating the view across all 3 plane slots
/// and pairing it with `shared`'s lazy identity `NagaExternalTextureParams` buffer.
pub(super) fn bind_texture_view(
    shared: &Shared,
    view: &wgpu::TextureView,
    binding: u32,
    label: &str,
) -> Option<BoundExternalTexture> {
    let Some(mv) = view.as_custom::<MetalView>() else {
        shared.report(
            wgpu::ErrorFilter::Validation,
            format!("{label}: binding {binding} TextureView does not belong to Rune's Metal backend"),
        );
        return None;
    };
    if !view_matches_device(shared, &mv.raw) {
        shared.report(
            wgpu::ErrorFilter::Validation,
            format!("{label}: binding {binding} TextureView belongs to a different device"),
        );
        return None;
    }
    let Some(raw) = &mv.raw.raw else {
        return None;
    };
    if let Err(msg) = validate_texture_view_binding(binding, view_plane_info(&mv.raw), label) {
        shared.report(wgpu::ErrorFilter::Validation, msg);
        return None;
    }
    let params = shared.default_external_texture_params()?;
    Some(BoundExternalTexture {
        views: vec![mv.raw.clone()],
        planes: [raw.clone(), raw.clone(), raw.clone()],
        params,
    })
}

/// Allocates the identity `NagaExternalTextureParams` uniform buffer used for direct
/// `TextureView` bindings on `BindingType::ExternalTexture` entries.
pub(super) fn new_default_params_store(shared: &Shared) -> Option<Arc<Store>> {
    let bytes = ExternalTextureParams::default_for_texture_view().to_bytes();
    let buf = BufferRaw::with_bytes(
        shared,
        &bytes,
        Some("rune metal default external texture params"),
    )?;
    Some(Arc::new(Store::new(buf)))
}
