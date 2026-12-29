//! Validated same-device D3D12 decoded-frame handoff (`D3d12Frame`) for external zero-copy video
//! decoders (such as FFmpeg D3D12VA or custom D3D12 decoders) rendering onto Rune's presenting
//! `ID3D12Device` without `D3D12_HEAP_FLAG_SHARED`, NT handles, D3D11On12, or GPU copies.

#![allow(unsafe_code)]

use super::{
    D3d12SampleSync, DecodedPlanes, acquire, format, presenting_device,
};
use crate::frame::CropRect;
use crate::native_surface::{
    ColorInfo, Format, NativeSurface, Orient, hdr, release, validate_orient,
};
use core::ffi::c_void;
use rune_gpu::win_com::{
    D3D12_RESOURCE_DIMENSION_TEXTURE2D, DxWrapper, ID3D12CommandQueue, ID3D12Device, ID3D12Fence,
    ID3D12Resource,
};
use std::sync::{Arc, Mutex};

/// One completed (or fence-gated) biplanar `NV12` or `P010` frame in a non-shared or shared
/// `ID3D12Resource` allocated directly on Rune's presenting [`ID3D12Device`].
///
/// Unlike [`super::SharedTexture::from_d3d12_resource`], `D3d12Frame` does **not** require
/// `D3D12_HEAP_FLAG_SHARED` or export an NT handle, supports a clean-aperture [`CropRect`] for
/// padded decoder surfaces (for example `1920x1088` coded for `1920x1080` display), and accepts a
/// same-device non-shared [`ID3D12Fence`] + value. Rune samples the luma and chroma planes directly
/// in place on its D3D12 queue with no CPU or GPU copy.
///
/// # Producer contract
///
/// - **Device & TDR recovery:** Obtain Rune's device from [`super::presenting_device`] (or
///   [`super::wait_presenting_device`]) and record [`super::device_generation`]. When the
///   generation advances (or construction/push fails with a device mismatch after device removal),
///   recreate the external decoder and its resource pool on the new device.
/// - **Resource state:** Rune binds both planes as shader resources without emitting an explicit
///   transition barrier. When the ready fence signals (or before pushing if no fence is attached),
///   `resource` must be in `D3D12_RESOURCE_STATE_COMMON` (so D3D12 implicitly promotes it for
///   read-only sampling and decays it back to `COMMON` after execution) or already in
///   `D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE | D3D12_RESOURCE_STATE_PIXEL_SHADER_RESOURCE`.
/// - **Synchronization & lifetime:** GPU writes to `resource` must finish before pushing unless a
///   same-device fence is attached via [`Self::with_ready_fence`] (or
///   [`Self::with_raw_ready_fence`]). Do **not** overwrite or recycle `resource` until
///   [`Self::on_release`] fires. Because Rune samples the frame in place, it stays retained while
///   displayed or cached for repaint and is released only after it is retired (replaced, cleared,
///   or dropped) and every GPU submission sampling it has completed; keep at least 3+ surfaces in
///   the decoder pool (plus any decoder reference frames).
/// - **10-bit `P010`:** Requires `rune_gpu::Features::TEXTURE_FORMAT_16BIT_NORM` on Rune's device;
///   otherwise import reports an error via [`NativeSurface::last_error`].
pub struct D3d12Frame {
    // Field drop order matters: release COM references to `resource` and `ready` strictly before
    // firing `on_release` when an unpushed or rejected frame is dropped.
    resource: ID3D12Resource,
    ready: Option<(ID3D12Fence, u64)>,
    device: usize,
    size: [u32; 2],
    format: Format,
    crop: Option<CropRect>,
    color: ColorInfo,
    hdr_peak_nits: Option<f32>,
    on_release: Option<Arc<release::ReleaseGuard>>,
}

impl std::fmt::Debug for D3d12Frame {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("D3d12Frame")
            .field("size", &self.size)
            .field("format", &self.format)
            .field("crop", &self.crop)
            .field("color", &self.color)
            .field("hdr_peak_nits", &self.hdr_peak_nits)
            .field("ready_fence_value", &self.ready.as_ref().map(|(_, v)| *v))
            .field("has_on_release", &self.on_release.is_some())
            .finish()
    }
}

impl D3d12Frame {
    /// Wraps a single-slice 2D `NV12` or `P010` [`ID3D12Resource`] on Rune's D3D12 device for
    /// direct in-place sampling.
    ///
    /// Validates the resource descriptor immediately (2D texture, `DXGI_FORMAT_NV12` or
    /// `DXGI_FORMAT_P010`, even dimensions in `1..=16384`, `DepthOrArraySize == 1`,
    /// `MipLevels == 1`, `SampleDesc.Count == 1`, `D3D12_TEXTURE_LAYOUT_UNKNOWN`, and none of
    /// `DENY_SHADER_RESOURCE`, `ALLOW_DEPTH_STENCIL`, or `ALLOW_CROSS_ADAPTER`). When a presenting
    /// device is currently registered ([`super::presenting_device`]), also verifies that `resource`
    /// was created on that exact `ID3D12Device`; headless renderers validate device identity on
    /// import.
    ///
    /// Defaults to limited/video-range quantization (`Nv12Video` / `P010Video`) and BT.709
    /// transfer; override with [`Self::with_full_range`], [`Self::with_color`], and
    /// [`Self::with_hdr_peak_nits`].
    pub fn new(resource: ID3D12Resource) -> Result<Self, String> {
        // SAFETY: plain descriptor query on a live `ID3D12Resource` COM object.
        let desc = unsafe { resource.GetDesc() };
        let (size, fmt) = format::validate_d3d12_frame_desc(
            desc.Dimension == D3D12_RESOURCE_DIMENSION_TEXTURE2D,
            desc.Width,
            desc.Height,
            u32::from(desc.DepthOrArraySize),
            u32::from(desc.MipLevels),
            desc.SampleDesc.Count,
            desc.Format.0,
            desc.Flags.0,
            desc.Layout.0,
        )?;
        let mut dev: Option<ID3D12Device> = None;
        // SAFETY: `resource` is a live `ID3D12Resource` and `dev` is a valid out-pointer.
        unsafe { resource.GetDevice(&mut dev) }
            .map_err(|e| format!("query ID3D12Device from D3D12 frame resource: {e}"))?;
        let dev = dev.ok_or_else(|| {
            "query ID3D12Device from D3D12 frame resource: null device".to_string()
        })?;
        let device = dev.as_raw() as usize;
        check_presenting_device(device)?;
        Ok(Self {
            resource,
            ready: None,
            device,
            size,
            format: fmt,
            crop: None,
            color: format::default_color(fmt),
            hdr_peak_nits: None,
            on_release: None,
        })
    }

    /// Retains (`AddRef`) a borrowed raw `ID3D12Resource*` (for example from C/FFI such as FFmpeg's
    /// `AVD3D12VAFrame.texture` or another Rust COM binding crate) and wraps it via [`Self::new`].
    ///
    /// Returns `Err` if `raw` is null or fails [`Self::new`]'s validation. The caller retains
    /// ownership of its own COM reference.
    ///
    /// # Safety
    /// When non-null, `raw` must point to a live `ID3D12Resource` COM interface valid for `AddRef`,
    /// `GetDesc`, and `GetDevice` for the duration of this call, and the caller must uphold
    /// [`D3d12Frame`]'s resource-state and immutability contract until [`Self::on_release`] fires.
    pub unsafe fn from_raw_resource(raw: *mut c_void) -> Result<Self, String> {
        // SAFETY: caller guarantees `raw` is either null or a live `ID3D12Resource*` for the
        // duration of this call; cloning calls `AddRef` so the caller keeps its own reference.
        let borrowed = unsafe { ID3D12Resource::from_raw_borrowed(&raw) }
            .ok_or_else(|| "D3D12 frame resource pointer is null".to_string())?;
        Self::new(borrowed.clone())
    }

    /// Attaches a same-device [`ID3D12Fence`] and target `value` that Rune's D3D12 command queue
    /// waits on (`ID3D12CommandQueue::Wait`) before sampling this frame.
    ///
    /// Replaces any previously attached ready fence. Fails if `value == u64::MAX` (reserved by
    /// D3D12 for device removal) or if `fence` was created on a different `ID3D12Device` than the
    /// frame's resource. If `fence` has already reached `value` at import time, Rune skips the
    /// queue wait.
    pub fn with_ready_fence(mut self, fence: ID3D12Fence, value: u64) -> Result<Self, String> {
        if value == u64::MAX {
            return Err("D3D12 ready fence value must be less than u64::MAX".into());
        }
        let mut dev: Option<ID3D12Device> = None;
        // SAFETY: `fence` is a live `ID3D12Fence` and `dev` is a valid out-pointer.
        unsafe { fence.GetDevice(&mut dev) }
            .map_err(|e| format!("query ID3D12Device from D3D12 ready fence: {e}"))?;
        let dev = dev.ok_or_else(|| {
            "query ID3D12Device from D3D12 ready fence: null device".to_string()
        })?;
        if dev.as_raw() as usize != self.device {
            return Err(
                "D3D12 ready fence belongs to a different ID3D12Device than the frame resource"
                    .into(),
            );
        }
        self.ready = Some((fence, value));
        Ok(self)
    }

    /// Retains (`AddRef`) a borrowed raw `ID3D12Fence*` (for example from C/FFI such as FFmpeg's
    /// `AVD3D12VAFrame.sync_ctx.fence`) and attaches it via [`Self::with_ready_fence`].
    ///
    /// Returns `Err` if `raw` is null or fails [`Self::with_ready_fence`]'s validation. The caller
    /// retains ownership of its own COM reference.
    ///
    /// # Safety
    /// When non-null, `raw` must point to a live `ID3D12Fence` COM interface valid for `AddRef`
    /// and `GetDevice` for the duration of this call.
    pub unsafe fn with_raw_ready_fence(
        self,
        raw: *mut c_void,
        value: u64,
    ) -> Result<Self, String> {
        // SAFETY: caller guarantees `raw` is either null or a live `ID3D12Fence*` for the duration
        // of this call; cloning calls `AddRef` so the caller keeps its own reference.
        let borrowed = unsafe { ID3D12Fence::from_raw_borrowed(&raw) }
            .ok_or_else(|| "D3D12 ready fence pointer is null".to_string())?;
        self.with_ready_fence(borrowed.clone(), value)
    }

    /// Sets the clean-aperture crop rectangle in coded buffer pixels (before [`Orient`]) so
    /// alignment-padded decoder textures (such as `1920x1088` for `1080p`) render at their exact
    /// visible size without copying.
    ///
    /// Fails if `crop` is empty, overflows, or extends outside [`Self::size`]. A rectangle covering
    /// the entire coded surface clears any active crop.
    pub fn with_crop(mut self, crop: CropRect) -> Result<Self, String> {
        crop.validate_within(self.size).map_err(|e| e.to_string())?;
        self.crop = (!crop.is_full(self.size)).then_some(crop);
        Ok(self)
    }

    /// Selects full-range (`true`) vs limited/video-range (`false`, default) YCbCr quantization.
    #[must_use]
    pub fn with_full_range(mut self, full_range: bool) -> Self {
        self.format = format::with_full_range(self.format, full_range);
        self
    }

    /// Sets the frame's [`ColorInfo`] (matrix, transfer function, and color gamut).
    #[must_use]
    pub fn with_color(mut self, color: ColorInfo) -> Self {
        self.color = color;
        self
    }

    /// Attaches an explicit HDR content peak luminance in `cd/m²` (nits) for BT.2390 tone mapping
    /// when `color().transfer` is [`Transfer::Pq`](crate::native_surface::Transfer::Pq) or
    /// [`Transfer::Hlg`](crate::native_surface::Transfer::Hlg). Non-finite or non-positive values
    /// fall back to the default HDR peak, and out-of-range values are clamped.
    #[must_use]
    pub fn with_hdr_peak_nits(mut self, peak_nits: f32) -> Self {
        self.hdr_peak_nits = Some(hdr::sanitize_peak_nits(peak_nits));
        self
    }

    /// Runs `f` once after Rune is done reading this frame — after it is retired (replaced,
    /// cleared, or dropped) and every GPU submission sampling it has completed, or immediately if
    /// the `D3d12Frame` is dropped without being pushed or rejected by
    /// [`NativeSurface::push_d3d12_frame`] / [`NativeSurface::push_d3d12_frame_oriented`].
    ///
    /// If a pushed frame later fails during GPU import (for example after a concurrent device
    /// removal), `f` fires once that frame is replaced, cleared, or the surface is dropped.
    /// Chaining `.on_release(a).on_release(b)` disarms `a` without running it and installs `b`.
    /// Any panic inside `f` is caught so it cannot unwind across a GPU completion callback or
    /// destructor.
    #[must_use]
    pub fn on_release(mut self, f: impl FnOnce() + Send + 'static) -> Self {
        release::replace(&mut self.on_release, f);
        self
    }

    /// Coded resource dimensions `[width, height]` in pixels.
    #[must_use]
    pub const fn size(&self) -> [u32; 2] {
        self.size
    }

    /// Active visible dimensions `[width, height]` in pixels after [`Self::crop`] (before
    /// [`Orient`]).
    #[must_use]
    pub const fn display_size(&self) -> [u32; 2] {
        match self.crop {
            Some(crop) => crop.size(),
            None => self.size,
        }
    }

    /// Configured pixel format and YCbCr quantization range (`Nv12Video`, `Nv12Full`, `P010Video`,
    /// or `P010Full`).
    #[must_use]
    pub const fn format(&self) -> Format {
        self.format
    }

    /// Active clean-aperture crop rectangle, or `None` when the full coded surface is displayed.
    #[must_use]
    pub const fn crop(&self) -> Option<CropRect> {
        self.crop
    }

    /// Configured color metadata (matrix, transfer, gamut).
    #[must_use]
    pub const fn color(&self) -> ColorInfo {
        self.color
    }

    /// Configured sanitized HDR content peak luminance in `cd/m²` (nits), if set.
    #[must_use]
    pub const fn hdr_peak_nits(&self) -> Option<f32> {
        self.hdr_peak_nits
    }

    /// Whether a same-device ready fence is attached.
    #[must_use]
    pub const fn has_ready_fence(&self) -> bool {
        self.ready.is_some()
    }
}

fn check_presenting_device(device: usize) -> Result<(), String> {
    if let Some(current) = presenting_device()
        && current.as_raw() as usize != device
    {
        return Err(
            "D3D12 frame resource belongs to a different ID3D12Device than Rune's presenting device"
                .into(),
        );
    }
    Ok(())
}

/// Ready-fence wait and `on_release` lifetime guard stored inside `DecodedPlanes::d3d12_sync`.
///
/// Field drop order matters: `DecodedPlanes::resource` drops before `d3d12_sync`, and `ready`
/// drops before `_release`, so COM references owned by this frame are released before notifying
/// the producer.
struct D3d12FrameSync {
    ready: Option<(ID3D12Fence, u64)>,
    waited: Mutex<bool>,
    _release: Option<Arc<release::ReleaseGuard>>,
}

impl D3d12SampleSync for D3d12FrameSync {
    fn enqueue_ready_wait(&self, queue: &ID3D12CommandQueue) -> Result<(), String> {
        let Some((fence, value)) = &self.ready else {
            return Ok(());
        };
        let mut waited = crate::native_surface::lock::lock(&self.waited);
        if *waited {
            return Ok(());
        }
        if acquire::is_fence_completed(fence, *value)? {
            *waited = true;
            return Ok(());
        }
        // SAFETY: `queue` and `fence` are live COM objects on the same `ID3D12Device` (verified in
        // `D3d12Frame::with_ready_fence` and `Importer::import_decoded`), serialized by `waited`.
        unsafe { queue.Wait(fence, *value) }
            .map_err(|e| format!("wait for D3D12 frame ready fence: {e}"))?;
        *waited = true;
        Ok(())
    }

    fn note_submitted(&self, _queue: &ID3D12CommandQueue) {}
}

impl NativeSurface {
    /// Shows a same-device D3D12 decoded `NV12` or `P010` frame ([`D3d12Frame`]), sampled directly
    /// in place on Rune's D3D12 device without copying or exporting a shared NT handle.
    pub fn push_d3d12_frame(&self, frame: D3d12Frame, frame_id: u64) -> Result<(), String> {
        self.push_d3d12_frame_oriented(frame, frame_id, Orient::UP)
    }

    /// Like [`Self::push_d3d12_frame`], turning or flipping the frame with `orient` while sampling.
    /// Placement uses `orient.upright(frame.display_size())`; see [`Orient`].
    pub fn push_d3d12_frame_oriented(
        &self,
        frame: D3d12Frame,
        frame_id: u64,
        orient: Orient,
    ) -> Result<(), String> {
        validate_orient(orient)?;
        check_presenting_device(frame.device)?;
        let D3d12Frame {
            resource,
            ready,
            device,
            size,
            format,
            crop,
            color,
            hdr_peak_nits,
            on_release,
        } = frame;
        let d3d12_sync: Option<Arc<dyn D3d12SampleSync>> =
            (ready.is_some() || on_release.is_some()).then(|| {
                Arc::new(D3d12FrameSync {
                    ready,
                    waited: Mutex::new(false),
                    _release: on_release,
                }) as Arc<dyn D3d12SampleSync>
            });
        let planes = Arc::new(DecodedPlanes {
            resource,
            size,
            format,
            crop,
            fences: None,
            d3d12_sync,
            device,
        });
        self.push_decoded(planes, 0, frame_id, format, color, hdr_peak_nits, orient);
        Ok(())
    }
}
