//! Raw-pointer (`*mut c_void`) DX12 interop for adopting an externally owned `IDXGIFactory4`,
//! `ID3D12Device`, and direct `ID3D12CommandQueue`, borrowing raw COM pointers, and importing
//! external `ID3D12Resource` textures without coupling callers to Rune's internal COM wrappers.

#![allow(unsafe_code)]

use core::ffi::c_void;
use std::sync::Arc;

use crate::types::{
    Backends, DeviceDescriptor, DeviceKey, InstanceDescriptor, Label, RequestDeviceError,
};
use crate::win_com::d3d12::{
    D3D12_RESOURCE_STATES, ID3D12CommandQueue, ID3D12Device, ID3D12Resource,
};
use crate::win_com::{DxWrapper, IDXGIFactory4};

use super::super::command::validate::validate_resource_state;
use super::super::device::Dx12Instance;
use super::{Adapter, Device, Instance, Queue, Texture, TextureDescriptor};

/// Acquires an independent `+1` COM reference to interface `T` via `IUnknown::QueryInterface`.
///
/// # Safety
/// If non-null, `raw` must be a valid, live COM interface pointer implementing `T`.
unsafe fn query_com<T: DxWrapper>(raw: *mut c_void, label: &str) -> Result<T, String> {
    // SAFETY: caller guarantees `raw` is null or a live COM pointer implementing `T`.
    let borrowed = unsafe { T::from_raw_borrowed(&raw) }
        .ok_or_else(|| format!("raw {label} pointer is null"))?;
    borrowed
        .cast::<T>()
        .map_err(|err| format!("QueryInterface for {label} failed: {err}"))
}

impl Instance {
    /// Wraps an externally created `IDXGIFactory4` (or derived factory interface) by acquiring an
    /// independent COM reference via `QueryInterface`.
    ///
    /// Unlike [`Instance::new`], this never enables the D3D12 debug layer even if `desc.flags`
    /// requests validation, because enabling the debug layer after a device exists removes all live
    /// D3D12 devices in the process.
    ///
    /// Returns `Err` if `Backends::DX12` is disabled in `desc.backends`, `raw_factory` is null,
    /// `QueryInterface` for `IDXGIFactory4` fails, or `d3d12.dll` / `dxgi.dll` cannot be loaded.
    ///
    /// # Safety
    /// If non-null, `raw_factory` must be a valid, live COM pointer implementing `IDXGIFactory4`.
    pub unsafe fn from_raw_dxgi_factory(
        raw_factory: *mut c_void,
        desc: InstanceDescriptor,
    ) -> Result<Self, String> {
        if !desc.backends.contains(Backends::DX12) {
            return Err("InstanceDescriptor::backends does not include Backends::DX12".to_owned());
        }
        // SAFETY: caller guarantees `raw_factory` is null or a live `IDXGIFactory4`.
        let factory = unsafe { query_com::<IDXGIFactory4>(raw_factory, "IDXGIFactory4") }?;
        let raw = Dx12Instance::from_raw_factory(factory, &desc.backend_options.dx12)
            .map_err(|err| err.to_string())?;
        Ok(Self { id: DeviceKey::next(), raw: Some(raw) })
    }

    /// Adopts an externally owned `ID3D12Device` and direct `ID3D12CommandQueue` by acquiring
    /// independent COM references via `QueryInterface`.
    ///
    /// Rune creates its own descriptor heaps, allocator, upload ring, and completion fence, leaves
    /// the device's debug name untouched, and only releases its own COM references when dropped.
    /// Pass the returned handles with `self` to `Gpu::try_from_wgpu` and `App::with_gpu` /
    /// `WindowSpec::with_gpu`.
    ///
    /// Returns `Err` if this instance has no loaded DX12 backend, either pointer is null,
    /// `QueryInterface` fails, `raw_queue` is not a `D3D12_COMMAND_LIST_TYPE_DIRECT` queue
    /// belonging to `raw_device`, the adapter cannot be resolved by LUID on this instance's DXGI
    /// factory, or `raw_device` lacks D3D12 Resource Binding Tier 2.
    ///
    /// # Safety
    /// If non-null, `raw_device` and `raw_queue` must be valid, live COM pointers implementing
    /// `ID3D12Device` and `ID3D12CommandQueue` respectively. While sharing the queue, the caller
    /// must synchronize external GPU submissions and resource state transitions against Rune's
    /// submissions (for example, ordered submissions on the shared direct queue and transitioning
    /// shared textures to `TextureUses::RESOURCE` via `CommandEncoder::transition_resources` at
    /// handoff).
    pub unsafe fn adopt_raw_d3d12_device(
        &self,
        raw_device: *mut c_void,
        raw_queue: *mut c_void,
        desc: &DeviceDescriptor<Label<'_>>,
    ) -> Result<(Adapter, Device, Queue), RequestDeviceError> {
        let Some(inst) = &self.raw else {
            return Err(RequestDeviceError::from_message("DX12 instance unavailable"));
        };
        // SAFETY: caller guarantees `raw_device` is null or a live `ID3D12Device`.
        let device = unsafe { query_com::<ID3D12Device>(raw_device, "ID3D12Device") }
            .map_err(RequestDeviceError::from_message)?;
        // SAFETY: caller guarantees `raw_queue` is null or a live `ID3D12CommandQueue`.
        let queue = unsafe { query_com::<ID3D12CommandQueue>(raw_queue, "ID3D12CommandQueue") }
            .map_err(RequestDeviceError::from_message)?;
        let (adapter, dev, q) = inst
            .adopt_device_and_queue(device, queue, desc)
            .map_err(|err| RequestDeviceError::from_message(err.to_string()))?;
        Ok((Adapter(adapter), Device(dev, Arc::default()), Queue(q)))
    }
}

impl Device {
    /// Returns a borrowed `ID3D12Device*` pointer without calling `AddRef` (`None` only on the
    /// `noop` backend). Call `AddRef` / `QueryInterface` before storing it beyond `self`.
    #[inline]
    #[must_use]
    pub fn try_raw_d3d12_device_ptr(&self) -> Option<*mut c_void> {
        Some(self.0.raw_d3d12_device().as_raw())
    }

    /// Imports an externally created `ID3D12Resource` texture by acquiring an independent COM
    /// reference via `QueryInterface`.
    ///
    /// `initial_state` is a raw `D3D12_RESOURCE_STATES` bitmask (for example
    /// `D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE | D3D12_RESOURCE_STATE_PIXEL_SHADER_RESOURCE`,
    /// `0x40 | 0x80 = 0xC0`, matching `TextureUses::RESOURCE`).
    ///
    /// Returns `Err` if `raw_resource` is null, `QueryInterface` fails, `raw_resource` belongs to
    /// a different `ID3D12Device`, or `initial_state` is not a valid `D3D12_RESOURCE_STATES`
    /// combination.
    ///
    /// # Safety
    /// If non-null, `raw_resource` must be a valid, live COM pointer implementing
    /// `ID3D12Resource` whose format, dimensions, mip/layer counts, sample count, and flags are
    /// compatible with `desc`, and every subresource must be in `initial_state` when Rune first
    /// touches it (and restored to Rune's last tracked state before subsequent Rune submissions).
    pub unsafe fn texture_from_raw_d3d12(
        &self,
        raw_resource: *mut c_void,
        desc: &TextureDescriptor<'_>,
        initial_state: i32,
    ) -> Result<Texture, String> {
        let state = validate_resource_state(D3D12_RESOURCE_STATES(initial_state))
            .map_err(|err| err.to_string())?;
        // SAFETY: caller guarantees `raw_resource` is null or a live `ID3D12Resource`.
        let resource = unsafe { query_com::<ID3D12Resource>(raw_resource, "ID3D12Resource") }?;
        let mut owner: Option<ID3D12Device> = None;
        // SAFETY: `resource` is a live `ID3D12Resource`.
        unsafe { resource.GetDevice(&mut owner) }
            .map_err(|err| format!("ID3D12Resource::GetDevice failed: {err}"))?;
        let Some(owner) = owner else {
            return Err("ID3D12Resource::GetDevice returned null".to_owned());
        };
        if owner.as_raw() != self.0.raw_d3d12_device().as_raw() {
            return Err("raw D3D12 resource belongs to a different ID3D12Device".to_owned());
        }
        Ok(self.texture_from_d3d12(resource, desc, state))
    }
}

impl Queue {
    /// Returns a borrowed `ID3D12CommandQueue*` pointer without calling `AddRef` (`None` only on
    /// the `noop` backend). Call `AddRef` / `QueryInterface` before storing it beyond `self`.
    #[inline]
    #[must_use]
    pub fn try_raw_d3d12_queue_ptr(&self) -> Option<*mut c_void> {
        Some(self.0.raw_queue().as_raw())
    }
}

impl Texture {
    /// Returns a borrowed `ID3D12Resource*` pointer without calling `AddRef`, or `None` if this
    /// texture is invalid or backed by the `noop` backend. Call `AddRef` / `QueryInterface` before
    /// storing it beyond `self`.
    #[inline]
    #[must_use]
    pub fn try_raw_d3d12_resource_ptr(&self) -> Option<*mut c_void> {
        self.raw_dx12().map(|t| t.resource.as_raw())
    }
}
