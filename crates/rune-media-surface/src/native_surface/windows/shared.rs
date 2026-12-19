//! Public `SharedTexture` handle for Windows D3D11/D3D12 shared textures (named or unnamed NT
//! handles, single-plane `BGRA8`/`RGBA16F` or biplanar `NV12`/`P010`, optional array slice,
//! color metadata, HDR peak luminance, acquire/release fences, and one-shot `on_release`).

#![allow(unsafe_code)]

use super::format;
use crate::native_surface::{ColorInfo, Format, ProducerFence, fence, hdr, release};
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use std::sync::{Arc, Mutex};

/// Backing kernel handle identity for a [`SharedTexture`].
#[derive(Clone)]
pub(super) enum SharedSource {
    /// Named D3D11/D3D12 shared resource (`OpenSharedHandleByName`).
    Named(String),
    /// Owned unnamed NT shared handle (`OpenSharedHandle`), closed automatically on drop.
    NtHandle(Arc<OwnedHandle>),
}

/// A frame in a D3D11/D3D12 shared texture (`BGRA8`, `RGBA16F`, `NV12`, or `P010`, single slice or
/// an indexed slice of a texture array), complete before it is pushed unless an acquire fence is
/// attached.
///
/// Build one from:
/// - a named shared texture: [`Self::named`] (defaults to `BGRA8` and `ColorInfo::default()`),
/// - an unnamed NT `OwnedHandle`: [`Self::from_nt_handle`],
/// - a shared `ID3D11Texture2D` (`D3D11_RESOURCE_MISC_SHARED_NTHANDLE`):
///   [`Self::from_d3d11_texture`],
/// - a shared `ID3D12Resource` (`D3D12_HEAP_FLAG_SHARED`): [`Self::from_d3d12_resource`], or
/// - a non-shared D3D11 decoder texture array via [`super::D3d11FrameBridge`].
#[derive(Clone)]
pub struct SharedTexture {
    source: SharedSource,
    size: [u32; 2],
    format: Format,
    array_slice: u32,
    color: ColorInfo,
    hdr_peak_nits: Option<f32>,
    acquire: Option<fence::WinFence>,
    release: Option<(String, u64)>,
    on_release: Option<Arc<Mutex<Option<Arc<release::ReleaseGuard>>>>>,
    slot_lease: Option<Arc<Mutex<Option<Arc<()>>>>>,
}

impl std::fmt::Debug for SharedTexture {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let mut s = f.debug_struct("SharedTexture");
        match &self.source {
            SharedSource::Named(name) => {
                s.field("name", name);
            }
            SharedSource::NtHandle(_) => {
                s.field("handle", &"OwnedHandle(..)");
            }
        }
        s.field("size", &self.size)
            .field("format", &self.format)
            .field("array_slice", &self.array_slice)
            .field("color", &self.color)
            .field("hdr_peak_nits", &self.hdr_peak_nits)
            .field("acquire", &self.acquire)
            .field("release", &self.release)
            .field("has_on_release", &self.has_release())
            .finish()
    }
}

impl SharedTexture {
    /// The texture shared under `name`, `width` × `height` pixels (defaults to [`Format::Bgra`]
    /// and [`ColorInfo::default()`]; chain [`Self::with_format`], [`Self::with_color`],
    /// [`Self::with_hdr_peak_nits`], and [`Self::array_slice`] for NV12/P010 or HDR decoder
    /// frames).
    ///
    /// ```
    /// use rune_media_surface::native_surface::windows::SharedTexture;
    /// let frame = SharedTexture::named("my-app-frame-0", 1280, 720).release_fence("my-app-read", 42);
    /// # drop(frame);
    /// // surface.push_shared(frame, 42)?;
    /// ```
    pub fn named(name: impl Into<String>, width: u32, height: u32) -> Self {
        Self {
            source: SharedSource::Named(name.into()),
            size: [width, height],
            format: Format::Bgra,
            array_slice: 0,
            color: ColorInfo::default(),
            hdr_peak_nits: None,
            acquire: None,
            release: None,
            on_release: None,
            slot_lease: None,
        }
    }

    /// Takes ownership of an unnamed Windows NT shared texture handle (from
    /// `IDXGIResource1::CreateSharedHandle`, `ID3D12Device::CreateSharedHandle`, or
    /// `DuplicateHandle`), closed automatically on `Drop`.
    ///
    /// Validates the handle (rejecting null and `INVALID_HANDLE_VALUE`) and dimensions (`1..=16384`,
    /// even for `NV12`/`P010`). Defaults color metadata from `format` (`Transfer::Bt709` for
    /// `NV12`/`P010`, `Transfer::Linear` for `Rgba16Float`, `Transfer::Srgb` for `Bgra`); override
    /// with [`Self::with_color`] and [`Self::with_hdr_peak_nits`].
    pub fn from_nt_handle(
        handle: OwnedHandle,
        width: u32,
        height: u32,
        format: Format,
    ) -> Result<Self, String> {
        if !format::is_valid_win_handle_raw(handle.as_raw_handle()) {
            return Err("invalid D3D12 shared texture handle".into());
        }
        if matches!(format, Format::Rgbx | Format::Bgrx) {
            return Err(format!(
                "shared texture format {} is only supported for CPU ByteFrame uploads",
                format::dxgi_format_label(format)
            ));
        }
        format::validate_dimensions([width, height], format)?;
        Ok(Self::from_shared_nt_handle(Arc::new(handle), [width, height], format, 0, None))
    }

    /// Takes ownership of a raw Windows NT shared texture `HANDLE`, closed via `CloseHandle` on
    /// `Drop`.
    ///
    /// Returns `Err` when `handle` is null or `INVALID_HANDLE_VALUE`, or when dimensions fail
    /// validation for `format`.
    ///
    /// # Safety
    /// When non-null and not `INVALID_HANDLE_VALUE`, `handle` must be a uniquely owned live Win32
    /// kernel handle compatible with `CloseHandle` (such as from `CreateSharedHandle` or
    /// `DuplicateHandle`). The caller must not close `handle` after this call returns `Ok`.
    pub unsafe fn from_raw_nt_handle(
        handle: *mut std::ffi::c_void,
        width: u32,
        height: u32,
        format: Format,
    ) -> Result<Self, String> {
        if !format::is_valid_win_handle_raw(handle) {
            return Err("invalid D3D12 shared texture handle".into());
        }
        format::validate_dimensions([width, height], format)?;
        // SAFETY: caller transfers unique ownership of a valid non-null, non-invalid Win32 handle.
        let owned = unsafe { OwnedHandle::from_raw_handle(handle) };
        Self::from_nt_handle(owned, width, height, format)
    }

    pub(super) fn from_shared_nt_handle(
        handle: Arc<OwnedHandle>,
        size: [u32; 2],
        format: Format,
        array_slice: u32,
        slot_lease: Option<Arc<()>>,
    ) -> Self {
        Self {
            source: SharedSource::NtHandle(handle),
            size,
            format,
            array_slice,
            color: format::default_color(format),
            hdr_peak_nits: None,
            acquire: None,
            release: None,
            on_release: None,
            slot_lease: slot_lease.map(|l| Arc::new(Mutex::new(Some(l)))),
        }
    }

    /// Sets the texture's [`Format`] (`Bgra`, `Rgba16Float`, `Nv12Video`, `Nv12Full`, `P010Video`,
    /// or `P010Full`). Must match the resource's underlying `DXGI_FORMAT` when imported.
    pub fn with_format(mut self, format: Format) -> Self {
        self.format = format;
        self
    }

    /// Selects full-range (`true`) vs limited/video-range (`false`, default) quantization for
    /// biplanar YCbCr formats (`NV12`, `P010`). Ignored for RGB formats.
    pub fn with_full_range(mut self, full_range: bool) -> Self {
        self.format = format::with_full_range(self.format, full_range);
        self
    }

    /// Sets the frame's [`ColorInfo`] (matrix, transfer function, and color gamut).
    pub fn with_color(mut self, color: ColorInfo) -> Self {
        self.color = color;
        self
    }

    /// Attaches an explicit HDR content peak luminance in `cd/m²` (nits) for BT.2390 tone mapping
    /// when `color().transfer` is [`Transfer::Pq`](crate::native_surface::Transfer::Pq) or
    /// [`Transfer::Hlg`](crate::native_surface::Transfer::Hlg). Non-finite or non-positive values
    /// fall back to [`DEFAULT_HDR_PEAK_NITS`](crate::native_surface::DEFAULT_HDR_PEAK_NITS), and
    /// out-of-range values clamp to `[SDR_REFERENCE_WHITE_NITS, PQ_PEAK_NITS]`.
    pub fn with_hdr_peak_nits(mut self, peak_nits: f32) -> Self {
        self.hdr_peak_nits = Some(hdr::sanitize_peak_nits(peak_nits));
        self
    }

    /// Selects which texture-array slice (`0`-based) Rune reads from this shared resource.
    /// Defaults to `0`.
    pub fn array_slice(mut self, slice: u32) -> Self {
        self.array_slice = slice;
        self
    }

    /// Wait on the fence shared under `name` (`ID3D11Fence`/`ID3D12Fence`) reaching `value` before
    /// copying this texture on Rune's D3D12 queue (see [`ProducerFence`]).
    pub fn acquire_fence(mut self, name: impl Into<String>, value: u64) -> Self {
        self.acquire = Some(fence::WinFence::named(name.into(), value));
        self
    }

    /// Attaches a [`ProducerFence`] (named fence or owned NT handle), replacing any prior one.
    pub fn with_producer_fence(mut self, fence: ProducerFence) -> Self {
        self.acquire = Some(fence.into_win());
        self
    }

    /// Whether this handle carries a producer acquire fence.
    pub fn has_producer_fence(&self) -> bool {
        self.acquire.is_some()
    }

    /// Signal the fence shared under `name` (`ID3D11Fence` or `ID3D12Fence`, made with a shared
    /// flag and shared by name) to `value` once Rune has read the texture. Values must grow from
    /// frame to frame.
    pub fn release_fence(mut self, name: impl Into<String>, value: u64) -> Self {
        self.release = Some((name.into(), value));
        self
    }

    /// Runs `f` once after Rune's D3D12 copy of this shared texture has finished executing on the
    /// GPU — or immediately when the frame is dropped, fails validation, fails to import, is
    /// cleared, or is superseded before ever being drawn.
    ///
    /// Replaces any callback previously attached to this handle: when no other clone shares the
    /// prior callback, it is disarmed and dropped outside internal locks without running. Can be
    /// combined with [`release_fence`](Self::release_fence). Any panic inside `f` is caught so it
    /// cannot unwind across a GPU completion callback or destructor.
    pub fn on_release(mut self, f: impl FnOnce() + Send + 'static) -> Self {
        self.set_release_guard(Arc::new(release::ReleaseGuard::new(f)));
        self
    }

    pub(crate) fn set_release_guard(&mut self, guard: Arc<release::ReleaseGuard>) {
        let prev = self.on_release.replace(Arc::new(Mutex::new(Some(guard))));
        let disarmed = prev.and_then(|slot| match Arc::try_unwrap(slot) {
            Ok(mutex) => mutex.into_inner().unwrap_or_else(std::sync::PoisonError::into_inner),
            Err(shared) => {
                drop(shared);
                None
            }
        });
        if let Some(prev_guard) = disarmed {
            release::disarm_if_unique(prev_guard);
        }
    }

    fn has_release(&self) -> bool {
        self.on_release.as_ref().is_some_and(|slot| crate::native_surface::lock::lock(slot).is_some())
    }

    pub(super) fn take_release(&self) -> Option<Arc<release::ReleaseGuard>> {
        self.on_release.as_ref().and_then(|slot| crate::native_surface::lock::lock(slot).take())
    }

    pub(super) fn take_slot_lease(&self) -> Option<Arc<()>> {
        self.slot_lease.as_ref().and_then(|slot| crate::native_surface::lock::lock(slot).take())
    }

    pub(super) fn set_acquire(&mut self, fence: fence::WinFence) {
        self.acquire = Some(fence);
    }

    pub(super) fn source(&self) -> &SharedSource {
        &self.source
    }

    pub(super) fn acquire(&self) -> Option<&fence::WinFence> {
        self.acquire.as_ref()
    }

    pub(super) fn release_info(&self) -> Option<(&str, u64)> {
        self.release.as_ref().map(|(n, v)| (n.as_str(), *v))
    }

    /// Buffer dimensions `[width, height]` in pixels.
    pub fn size(&self) -> [u32; 2] {
        self.size
    }

    /// Configured pixel format and YCbCr quantization range.
    pub fn format(&self) -> Format {
        self.format
    }

    /// Configured color metadata (matrix, transfer, gamut).
    pub fn color(&self) -> ColorInfo {
        self.color
    }

    /// Configured sanitized HDR content peak luminance in `cd/m²` (nits), if set.
    pub fn hdr_peak_nits(&self) -> Option<f32> {
        self.hdr_peak_nits
    }

    /// Configured 0-based texture-array slice index.
    pub fn array_slice_index(&self) -> u32 {
        self.array_slice
    }
}