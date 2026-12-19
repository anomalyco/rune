//! Zero-device DXGI adapter enumeration (`Dx12Instance`, `Dx12Adapter`) and concrete
//! zero-vtable `Dx12Device` entry points.

#![allow(unsafe_code)]

mod loader;

pub use loader::{CommandSignatures, D3d12Lib, DeviceKey, supports_d3d12_placed_suballocation};

use std::ptr;
use std::sync::atomic::AtomicBool;
use std::sync::{Arc, OnceLock};

use rune_win32::Win32::Foundation::{HWND, LUID};

use crate::win_com::d3d12::*;
use crate::win_com::dxgi::*;
use crate::win_com::{
    D3D_FEATURE_LEVEL_11_0, D3D_FEATURE_LEVEL_11_1, D3D_FEATURE_LEVEL_12_0, D3D_FEATURE_LEVEL_12_1,
    DxWrapper,
};

pub(crate) use loader::{Dx12Counters, Dx12Live};
use loader::{decode_adapter_name, query_allow_tearing, query_driver_version};
use crate::error_hub::{DeviceLostCallback, ErrorHub, ErrorScopeGuard, UncapturedErrorHandler};
use crate::dx12::command::{Dx12CommandEncoder, Dx12QuerySet};
use crate::dx12::descriptor_heap::{DescriptorHeapStats, DescriptorHeaps, device_limits};
use crate::dx12::pipeline::{
    Dx12BindGroup, Dx12BindGroupDescriptor, Dx12BindGroupLayout, Dx12ComputePipeline,
    Dx12ComputePipelineDescriptor, Dx12PipelineCache, Dx12PipelineLayout,
    Dx12PipelineLayoutDescriptor, Dx12RenderPipeline, Dx12RenderPipelineDescriptor,
    PipelineCacheIdentity,
};
use crate::dx12::shader::{Dx12ShaderModule, ShaderError};
use crate::dx12::swapchain::Dx12Surface;
use crate::dx12::sync::{Dx12Queue, Dx12SyncState};
use crate::dx12::upload::{
    Dx12Buffer, Dx12MemoryAllocator, Dx12Sampler, Dx12Texture, MemoryStats, UploadRing,
    UploadRingStats,
};
use crate::dx12::{Dx12Error, set_debug_name};
use crate::types;

/// Top-level direct DX12 instance owning the DXGI factory and System32 DLL handles.
#[derive(Clone)]
pub struct Dx12Instance {
    pub(crate) lib: Arc<D3d12Lib>,
    pub(crate) factory: IDXGIFactory4,
    pub(crate) allow_tearing: bool,
    pub(crate) waitable_mode: types::Dx12UseFrameLatencyWaitableObject,
}

impl Dx12Instance {
    /// Creates a DX12 instance using System32 `d3d12.dll` and `dxgi.dll` (zero compiler DLLs)
    /// with the default `Wait` frame-latency waitable-object policy.
    pub fn new(flags: types::InstanceFlags) -> Result<Self, Dx12Error> {
        Self::new_inner(flags, types::Dx12UseFrameLatencyWaitableObject::Wait)
    }

    /// Creates a DX12 instance honoring `options` (applying environment overrides to instance
    /// flags and the frame-latency waitable-object policy).
    pub fn new_with_options(
        flags: types::InstanceFlags,
        options: &types::Dx12BackendOptions,
    ) -> Result<Self, Dx12Error> {
        let flags = flags.with_env();
        let waitable_mode = options.latency_waitable_object.clone().with_env();
        Self::new_inner(flags, waitable_mode)
    }

    fn new_inner(
        flags: types::InstanceFlags,
        waitable_mode: types::Dx12UseFrameLatencyWaitableObject,
    ) -> Result<Self, Dx12Error> {
        let lib = D3d12Lib::load()?;
        let validation = flags.intersects(
            types::InstanceFlags::VALIDATION | types::InstanceFlags::GPU_BASED_VALIDATION,
        );
        if validation {
            lib.enable_debug_layer();
        }
        let factory = lib.create_factory4(validation)?;
        let allow_tearing = query_allow_tearing(&factory);
        Ok(Self {
            lib,
            factory,
            allow_tearing,
            waitable_mode,
        })
    }

    pub fn supports_allow_tearing(&self) -> bool {
        self.allow_tearing
    }

    pub fn raw_factory(&self) -> &IDXGIFactory4 {
        &self.factory
    }

    /// Returns whether this DXGI factory is still current (no display/adapter topology change).
    pub fn is_current(&self) -> bool {
        // SAFETY: `IsCurrent` is a read-only query on a live `IDXGIFactory4`.
        unsafe { self.factory.IsCurrent() }
    }

    /// Zero-device DXGI adapter enumeration: reads ONLY `IDXGIAdapter1::GetDesc1()` without ever
    /// calling `D3D12CreateDevice` (never wakes sleeping dGPUs or initializes WARP).
    pub fn enumerate_adapters(&self) -> Vec<Dx12Adapter> {
        let mut out = Vec::new();
        for i in 0.. {
            // SAFETY: `self.factory` is a live `IDXGIFactory4`; out-of-range returns `DXGI_ERROR_NOT_FOUND`.
            let Ok(raw) = (unsafe { self.factory.EnumAdapters1(i) }) else {
                break;
            };
            // SAFETY: `raw` is a live `IDXGIAdapter1`.
            let Ok(desc) = (unsafe { raw.GetDesc1() }) else {
                continue;
            };
            out.push(self.wrap_adapter(raw, desc));
        }
        out
    }

    /// Selects a single adapter matching `options` using zero-device DXGI enumeration.
    pub fn request_adapter(
        &self,
        options: &types::RequestAdapterOptions<&Dx12Surface>,
    ) -> Result<Dx12Adapter, Dx12Error> {
        if options.force_fallback_adapter {
            return self.request_warp_adapter();
        }
        if let Ok(factory6) = self.factory.cast::<IDXGIFactory6>() {
            let pref = match options.power_preference {
                types::PowerPreference::HighPerformance => DXGI_GPU_PREFERENCE_HIGH_PERFORMANCE,
                types::PowerPreference::LowPower => DXGI_GPU_PREFERENCE_MINIMUM_POWER,
                types::PowerPreference::None => DXGI_GPU_PREFERENCE_UNSPECIFIED,
            };
            for i in 0.. {
                // SAFETY: `factory6` is a live `IDXGIFactory6`; out-of-range terminates the loop.
                let Ok(raw) = (unsafe { factory6.EnumAdapterByGpuPreference::<IDXGIAdapter1>(i, pref) })
                else {
                    break;
                };
                // SAFETY: `raw` is a live `IDXGIAdapter1`.
                let Ok(desc) = (unsafe { raw.GetDesc1() }) else {
                    continue;
                };
                let is_sw = (desc.Flags & DXGI_ADAPTER_FLAG_SOFTWARE.0 as u32) != 0
                    || (desc.VendorId == 0x1414 && desc.DeviceId == 0x008C);
                if !is_sw {
                    return Ok(self.wrap_adapter(raw, desc));
                }
            }
        }
        let all = self.enumerate_adapters();
        if let Some(hw) = all.iter().find(|a| !a.is_software) {
            return Ok(hw.clone());
        }
        all.into_iter()
            .next()
            .ok_or(Dx12Error::MissingLibrary("no DXGI adapter available"))
    }

    /// Directly selects Microsoft's WARP software rasterizer via `EnumWarpAdapter` without
    /// touching or waking any hardware adapter.
    pub fn request_warp_adapter(&self) -> Result<Dx12Adapter, Dx12Error> {
        // SAFETY: `EnumWarpAdapter` returns the system WARP `IDXGIAdapter1` without waking dGPUs.
        let raw: IDXGIAdapter1 = unsafe { self.factory.EnumWarpAdapter() }
            .map_err(|e| Dx12Error::from_win("EnumWarpAdapter", &e))?;
        // SAFETY: `raw` is a live `IDXGIAdapter1`.
        let desc = unsafe { raw.GetDesc1() }.map_err(|e| Dx12Error::from_win("GetDesc1(WARP)", &e))?;
        Ok(self.wrap_adapter(raw, desc))
    }

    /// Creates a DX12 presentation surface targeting a Win32 `HWND`.
    ///
    /// # Safety
    /// `hwnd` must be a valid Win32 window handle that outlives the returned [`Dx12Surface`].
    pub unsafe fn create_surface_for_hwnd(
        &self,
        hwnd: HWND,
    ) -> Dx12Surface {
        Dx12Surface::for_hwnd(self.factory.clone(), self.allow_tearing, hwnd)
            .with_waitable_mode(self.waitable_mode.clone())
    }

    /// Wraps a live `IDXGIAdapter1` enumerated from this instance's DXGI factory without creating
    /// a D3D12 device.
    pub fn wrap_dxgi_adapter(&self, raw: IDXGIAdapter1) -> Option<Dx12Adapter> {
        // SAFETY: `raw` is a live `IDXGIAdapter1`.
        let desc = unsafe { raw.GetDesc1() }.ok()?;
        Some(self.wrap_adapter(raw, desc))
    }

    fn wrap_adapter(&self, raw: IDXGIAdapter1, desc: DXGI_ADAPTER_DESC1) -> Dx12Adapter {
        let name = decode_adapter_name(&desc);
        let is_software = (desc.Flags & DXGI_ADAPTER_FLAG_SOFTWARE.0 as u32) != 0
            || (desc.VendorId == 0x1414 && desc.DeviceId == 0x008C);
        let device_type = if is_software {
            types::DeviceType::Cpu
        } else if desc.DedicatedVideoMemory > 512 * 1024 * 1024 {
            types::DeviceType::DiscreteGpu
        } else {
            types::DeviceType::IntegratedGpu
        };
        let mut info = types::AdapterInfo::new(device_type, types::Backend::Dx12);
        info.name = name;
        info.vendor = desc.VendorId;
        info.device = desc.DeviceId;
        if let Some([a, b, c, d]) = query_driver_version(&raw) {
            info.driver_info = format!("{a}.{b}.{c}.{d}");
        }
        Dx12Adapter {
            raw,
            desc,
            info,
            is_software,
            lib: Arc::clone(&self.lib),
        }
    }
}

/// Concrete DXGI adapter selected via zero-device enumeration.
#[derive(Clone)]
pub struct Dx12Adapter {
    pub(crate) raw: IDXGIAdapter1,
    pub(crate) desc: DXGI_ADAPTER_DESC1,
    pub(crate) info: types::AdapterInfo,
    pub(crate) is_software: bool,
    pub(crate) lib: Arc<D3d12Lib>,
}

impl Dx12Adapter {
    pub fn info(&self) -> &types::AdapterInfo {
        &self.info
    }

    pub fn is_software(&self) -> bool {
        self.is_software
    }

    pub fn luid(&self) -> LUID {
        self.desc.AdapterLuid
    }

    pub fn raw_dxgi_adapter(&self) -> &IDXGIAdapter1 {
        &self.raw
    }

    #[must_use]
    pub fn get_info(&self) -> types::AdapterInfo {
        self.info.clone()
    }

    #[must_use]
    pub fn features(&self) -> types::Features {
        let mut features = types::Features::DUAL_SOURCE_BLENDING
            | types::Features::TEXTURE_COMPRESSION_BC
            | types::Features::TIMESTAMP_QUERY
            | types::Features::IMMEDIATES;
        if !self.is_software {
            features |= types::Features::PIPELINE_CACHE;
        }
        features
    }

    #[must_use]
    pub fn limits(&self) -> types::Limits {
        device_limits(u32::MAX)
    }

    #[must_use]
    pub fn is_surface_supported(&self, _surface: &Dx12Surface) -> bool {
        true
    }

    #[must_use]
    pub fn get_texture_format_features(&self, format: types::TextureFormat) -> types::TextureFormatFeatures {
        format.guaranteed_format_features(self.features())
    }

    #[must_use]
    pub fn get_presentation_timestamp(&self) -> types::PresentationTimestamp {
        types::PresentationTimestamp::INVALID_TIMESTAMP
    }

    /// Creates the `ID3D12Device` on THIS winning adapter only, initializes heaps, memory
    /// allocator, upload ring, and queue. Does NOT create indirect `CommandSignatures` eagerly.
    pub fn request_device(
        &self,
        desc: &types::DeviceDescriptor<types::Label<'_>>,
    ) -> Result<(Dx12Device, Dx12Queue), Dx12Error> {
        let levels = [
            D3D_FEATURE_LEVEL_12_1,
            D3D_FEATURE_LEVEL_12_0,
            D3D_FEATURE_LEVEL_11_1,
            D3D_FEATURE_LEVEL_11_0,
        ];
        let mut last_err = None;
        let mut raw_device = None;
        for level in levels {
            match self.lib.create_device(&self.raw, level) {
                Ok(dev) => {
                    raw_device = Some(dev);
                    break;
                }
                Err(e) => last_err = Some(e),
            }
        }
        let raw = raw_device
            .ok_or_else(|| last_err.unwrap_or(Dx12Error::MissingLibrary("D3D12CreateDevice failed")))?;
        set_debug_name(&raw, desc.label);

        let mut arch = D3D12_FEATURE_DATA_ARCHITECTURE::default();
        // SAFETY: `arch` matches `D3D12_FEATURE_ARCHITECTURE`.
        let is_uma = unsafe {
            raw.CheckFeatureSupport(
                D3D12_FEATURE_ARCHITECTURE,
                ptr::from_mut(&mut arch).cast(),
                size_of_val(&arch) as u32,
            )
        }
        .is_ok()
            && arch.UMA != 0;

        let mut opts = D3D12_FEATURE_DATA_D3D12_OPTIONS::default();
        // SAFETY: `opts` matches `D3D12_FEATURE_D3D12_OPTIONS`.
        unsafe {
            raw.CheckFeatureSupport(
                D3D12_FEATURE_D3D12_OPTIONS,
                ptr::from_mut(&mut opts).cast(),
                size_of_val(&opts) as u32,
            )
        }
        .ok();
        let driver_ver = query_driver_version(&self.raw);
        let placed_suballoc_safe = supports_d3d12_placed_suballocation(
            self.desc.VendorId,
            self.desc.DeviceId,
            is_uma,
            opts.ResourceHeapTier,
            driver_ver,
            &self.info.name,
        );

        let queue_desc = D3D12_COMMAND_QUEUE_DESC {
            Type: D3D12_COMMAND_LIST_TYPE_DIRECT,
            Priority: D3D12_COMMAND_QUEUE_PRIORITY_NORMAL.0,
            Flags: D3D12_COMMAND_QUEUE_FLAG_NONE,
            NodeMask: 0,
        };
        // SAFETY: creating the primary direct command queue on `raw`.
        let queue_raw: ID3D12CommandQueue = unsafe { raw.CreateCommandQueue(&queue_desc) }
            .map_err(|e| Dx12Error::from_win("CreateCommandQueue", &e))?;

        let removed = Arc::new(AtomicBool::new(false));
        let limits = device_limits(desc.required_limits.max_non_sampler_bindings);
        let heaps = Arc::new(DescriptorHeaps::new(&raw, limits.max_non_sampler_bindings)?);
        let allocator = Dx12MemoryAllocator::new(placed_suballoc_safe);
        let upload_ring = UploadRing::new();
        let sync = Arc::new(Dx12SyncState::new(
            raw.clone(),
            queue_raw,
            self.desc.VendorId,
            self.is_software,
            upload_ring,
            Arc::clone(&removed),
        )?);
        Dx12SyncState::register_trim_hooks(&sync);

        // SAFETY: `GetAdapterLuid` is a plain query on a live `ID3D12Device`.
        let adapter_luid = unsafe { raw.GetAdapterLuid() };
        let mut info = self.info.clone();
        if !self.is_software {
            info.device_type = if is_uma {
                types::DeviceType::IntegratedGpu
            } else {
                types::DeviceType::DiscreteGpu
            };
        }
        let mut shader_cache = D3D12_FEATURE_DATA_SHADER_CACHE::default();
        // SAFETY: `shader_cache` matches `D3D12_FEATURE_SHADER_CACHE`.
        let supports_pipeline_library = !self.is_software
            && unsafe {
                raw.CheckFeatureSupport(
                    D3D12_FEATURE_SHADER_CACHE,
                    ptr::from_mut(&mut shader_cache).cast(),
                    size_of_val(&shader_cache) as u32,
                )
            }
            .is_ok()
            && shader_cache.SupportFlags.contains(D3D12_SHADER_CACHE_SUPPORT_LIBRARY)
            && raw.cast::<ID3D12Device1>().is_ok();

        let mut features = types::Features::DUAL_SOURCE_BLENDING
            | types::Features::TEXTURE_COMPRESSION_BC
            | types::Features::TIMESTAMP_QUERY
            | types::Features::IMMEDIATES
            | desc.required_features;
        if supports_pipeline_library {
            features |= types::Features::PIPELINE_CACHE;
        } else {
            features -= types::Features::PIPELINE_CACHE;
        }

        let device = Dx12Device {
            key: DeviceKey::next(),
            raw,
            adapter_luid,
            vendor_id: self.desc.VendorId,
            sub_sys_id: self.desc.SubSysId,
            revision: self.desc.Revision,
            is_software: self.is_software,
            supports_pipeline_library,
            is_uma,
            info,
            features,
            limits,
            lib: Arc::clone(&self.lib),
            heaps,
            allocator,
            sync: Arc::clone(&sync),
            cmd_sigs: Arc::new(OnceLock::new()),
            error_hub: Arc::clone(&sync.error_hub),
            counters: Arc::new(Dx12Counters::default()),
        };
        let queue = Dx12Queue { sync };
        Ok((device, queue))
    }
}

/// Concrete zero-vtable DX12 GPU device.
#[derive(Clone)]
pub struct Dx12Device {
    key: DeviceKey,
    pub(crate) raw: ID3D12Device,
    pub(crate) adapter_luid: LUID,
    pub(crate) vendor_id: u32,
    pub(crate) sub_sys_id: u32,
    pub(crate) revision: u32,
    pub(crate) is_software: bool,
    pub(crate) supports_pipeline_library: bool,
    pub(crate) is_uma: bool,
    pub(crate) info: types::AdapterInfo,
    pub(crate) features: types::Features,
    pub(crate) limits: types::Limits,
    pub(crate) lib: Arc<D3d12Lib>,
    pub(crate) heaps: Arc<DescriptorHeaps>,
    pub(crate) allocator: Arc<Dx12MemoryAllocator>,
    pub(crate) sync: Arc<Dx12SyncState>,
    pub(crate) cmd_sigs: Arc<OnceLock<CommandSignatures>>,
    pub(crate) error_hub: Arc<ErrorHub>,
    pub(crate) counters: Arc<Dx12Counters>,
}

impl Dx12Device {
    #[inline]
    pub fn key(&self) -> DeviceKey {
        self.key
    }

    /// Returns `true` once the D3D12 device has been lost/removed (`O(1)` via `RemovalFence`)
    /// or destroyed and polled.
    #[inline]
    pub fn is_lost(&self) -> bool {
        self.error_hub.is_lost() || self.sync.removal_fence.is_removed(&self.raw)
    }

    /// Monotonic counter incremented on every recorded device error.
    #[inline]
    pub fn error_gen(&self) -> u64 {
        self.error_hub.error_gen()
    }

    pub fn push_error_scope(&self, filter: types::ErrorFilter) {
        let _scope_id = self.error_hub.push_scope_raw(filter);
    }

    pub fn pop_error_scope(&self) -> Option<types::Error> {
        self.error_hub.pop_latest_for_current_thread()
    }

    #[must_use]
    pub fn push_error_scope_guard(&self, filter: types::ErrorFilter) -> ErrorScopeGuard {
        self.error_hub.push_error_scope(filter)
    }

    pub fn on_uncaptured_error(&self, cb: Arc<dyn UncapturedErrorHandler>) {
        self.error_hub.on_uncaptured_error(cb);
    }

    pub fn set_device_lost_callback(&self, cb: DeviceLostCallback) {
        self.error_hub.set_device_lost_callback(cb);
    }

    pub fn destroy(&self) {
        self.sync.trim_unused();
        self.error_hub.destroy();
    }

    /// Drops idle pooled command allocators, closed command lists, and excess recycled upload slabs
    /// without touching in-flight GPU submissions.
    pub fn trim_unused(&self) {
        self.sync.trim_unused();
    }

    pub fn record_error(&self, err: types::Error) {
        self.error_hub.report(err);
    }

    #[must_use]
    pub fn get_internal_counters(&self) -> types::InternalCounters {
        self.counters.snapshot()
    }

    #[inline]
    pub fn raw_device(&self) -> &ID3D12Device {
        &self.raw
    }

    #[inline]
    pub fn raw_d3d12_device(&self) -> &ID3D12Device {
        &self.raw
    }

    #[inline]
    pub fn adapter_luid(&self) -> LUID {
        self.adapter_luid
    }

    #[inline]
    pub fn adapter_info(&self) -> &types::AdapterInfo {
        &self.info
    }

    #[inline]
    pub fn features(&self) -> types::Features {
        self.features
    }

    #[inline]
    pub fn limits(&self) -> &types::Limits {
        &self.limits
    }

    #[inline]
    pub fn is_software(&self) -> bool { self.is_software }

    #[inline]
    pub fn is_uma(&self) -> bool { self.is_uma }

    #[inline]
    pub fn has_drain_marker(&self) -> bool { self.sync.drain.has_marker() }

    #[inline]
    pub fn placed_suballocation_enabled(&self) -> bool {
        self.allocator.placed_suballoc_safe()
    }

    #[inline]
    pub fn command_signatures_initialized(&self) -> bool {
        self.cmd_sigs.get().is_some()
    }

    pub(crate) fn command_signatures(&self) -> Result<&CommandSignatures, Dx12Error> {
        if let Some(sigs) = self.cmd_sigs.get() {
            return Ok(sigs);
        }
        let built = CommandSignatures::create(&self.raw)?;
        drop(self.cmd_sigs.set(built));
        Ok(self.cmd_sigs.get().expect("initialized above"))
    }

    pub fn descriptor_heap_stats(&self) -> DescriptorHeapStats {
        self.heaps.stats()
    }

    pub fn memory_stats(&self) -> MemoryStats {
        self.allocator.stats()
    }

    pub fn upload_ring_stats(&self) -> UploadRingStats {
        self.sync.upload_ring.stats()
    }

    /// Wraps an externally created `ID3D12Resource` (such as a D3D11/MF shared texture or swapchain
    /// back buffer) as a typed [`Dx12Texture`].
    pub fn texture_from_raw(
        &self,
        resource: ID3D12Resource,
        desc: &types::TextureDescriptor<types::Label<'_>, &[types::TextureFormat]>,
        initial_state: D3D12_RESOURCE_STATES,
    ) -> Dx12Texture {
        self.texture_from_raw_plane(resource, desc, initial_state, 0)
    }

    pub fn texture_from_raw_plane(
        &self,
        resource: ID3D12Resource,
        desc: &types::TextureDescriptor<types::Label<'_>, &[types::TextureFormat]>,
        initial_state: D3D12_RESOURCE_STATES,
        plane_slice: u32,
    ) -> Dx12Texture {
        Dx12Texture::from_existing_plane(
            self.raw.clone(),
            Arc::clone(&self.heaps),
            resource,
            desc,
            initial_state,
            plane_slice,
        )
    }

    pub fn create_buffer(
        &self,
        desc: &types::BufferDescriptor<types::Label<'_>>,
    ) -> Result<Dx12Buffer, Dx12Error> {
        if desc.size > self.limits.max_buffer_size {
            return Err(Dx12Error::InvalidArgument(format!(
                "buffer size {} exceeds max_buffer_size ({})",
                desc.size, self.limits.max_buffer_size
            )));
        }
        Dx12Buffer::new(&self.raw, &self.allocator, &self.sync, desc)
    }

    pub fn create_texture(
        &self,
        desc: &types::TextureDescriptor<types::Label<'_>, &[types::TextureFormat]>,
    ) -> Result<Dx12Texture, Dx12Error> {
        Dx12Texture::new(&self.raw, &self.allocator, &self.heaps, desc)
    }

    pub fn create_sampler(
        &self,
        desc: &types::SamplerDescriptor<types::Label<'_>>,
    ) -> Result<Dx12Sampler, Dx12Error> {
        Dx12Sampler::new(&self.raw, &self.heaps, desc)
    }

    pub fn create_shader_dxbc(
        &self,
        label: types::Label<'_>,
        bytecode: &[u8],
    ) -> Result<Dx12ShaderModule, ShaderError> {
        Dx12ShaderModule::from_dxbc(label, bytecode)
    }

    pub fn create_shader_dxil(
        &self,
        label: types::Label<'_>,
        bytecode: &[u8],
    ) -> Result<Dx12ShaderModule, ShaderError> {
        Dx12ShaderModule::from_dxil(label, bytecode)
    }

    pub fn create_shader_hlsl(
        &self,
        label: types::Label<'_>,
        hlsl: &str,
        entry_point: &str,
        target_profile: &str,
    ) -> Result<Dx12ShaderModule, ShaderError> {
        Dx12ShaderModule::from_hlsl(label, hlsl, entry_point, target_profile)
    }

    pub fn create_shader_wgsl(&self, label: types::Label<'_>, wgsl: &str) -> Dx12ShaderModule {
        Dx12ShaderModule::from_wgsl(label, wgsl)
    }

    pub fn create_bind_group_layout(
        &self,
        label: types::Label<'_>,
        entries: &[types::BindGroupLayoutEntry],
    ) -> Dx12BindGroupLayout {
        Dx12BindGroupLayout::new(label, entries)
    }

    pub fn create_bind_group(
        &self,
        desc: &Dx12BindGroupDescriptor<'_>,
    ) -> Result<Dx12BindGroup, Dx12Error> {
        Dx12BindGroup::new(&self.raw, &self.heaps, desc)
    }

    pub fn create_pipeline_layout(
        &self,
        desc: &Dx12PipelineLayoutDescriptor<'_>,
    ) -> Result<Dx12PipelineLayout, Dx12Error> {
        Dx12PipelineLayout::new(&self.raw, &self.lib, desc)
    }

    /// Stable adapter and driver identity encoded inside `RUNEDXC1` pipeline cache headers.
    #[must_use]
    pub fn pipeline_cache_identity(&self) -> PipelineCacheIdentity {
        PipelineCacheIdentity::new(
            self.vendor_id,
            self.info.device,
            self.sub_sys_id,
            self.revision,
            &self.info.driver_info,
            &self.info.name,
        )
    }

    /// Creates an `ID3D12PipelineLibrary`-backed cache, returning `(cache, rejected_initial_data)`.
    #[must_use]
    pub fn create_pipeline_cache(
        &self,
        label: types::Label<'_>,
        initial_data: Option<&[u8]>,
    ) -> (Dx12PipelineCache, bool) {
        Dx12PipelineCache::new(
            &self.raw,
            self.key,
            self.pipeline_cache_identity(),
            self.supports_pipeline_library,
            initial_data,
            label,
        )
    }

    fn check_pipeline_cache_device(&self, cache: Option<&Dx12PipelineCache>) -> Result<(), Dx12Error> {
        if let Some(cache) = cache
            && cache.device_key() != self.key
        {
            return Err(Dx12Error::InvalidArgument(
                "cross-device DX12 pipeline cache".into(),
            ));
        }
        Ok(())
    }

    pub fn create_render_pipeline(
        &self,
        desc: &Dx12RenderPipelineDescriptor<'_>,
    ) -> Result<Dx12RenderPipeline, Dx12Error> {
        self.create_render_pipeline_cached(desc, None)
    }

    pub fn create_render_pipeline_cached(
        &self,
        desc: &Dx12RenderPipelineDescriptor<'_>,
        cache: Option<&Dx12PipelineCache>,
    ) -> Result<Dx12RenderPipeline, Dx12Error> {
        self.check_pipeline_cache_device(cache)?;
        Dx12RenderPipeline::new_with_cache(&self.raw, desc, cache)
    }

    pub fn create_compute_pipeline(
        &self,
        desc: &Dx12ComputePipelineDescriptor<'_>,
    ) -> Result<Dx12ComputePipeline, Dx12Error> {
        self.create_compute_pipeline_cached(desc, None)
    }

    pub fn create_compute_pipeline_cached(
        &self,
        desc: &Dx12ComputePipelineDescriptor<'_>,
        cache: Option<&Dx12PipelineCache>,
    ) -> Result<Dx12ComputePipeline, Dx12Error> {
        self.check_pipeline_cache_device(cache)?;
        Dx12ComputePipeline::new_with_cache(&self.raw, desc, cache)
    }

    pub fn create_command_encoder(
        &self,
        desc: &types::CommandEncoderDescriptor<types::Label<'_>>,
    ) -> Result<Dx12CommandEncoder, Dx12Error> {
        Dx12CommandEncoder::new(self, desc.label)
    }

    pub fn create_query_set(
        &self,
        desc: &types::QuerySetDescriptor<types::Label<'_>>,
    ) -> Result<Dx12QuerySet, Dx12Error> {
        Dx12QuerySet::new(&self.raw, desc)
    }

    /// Drives fence polling/waiting, reaps completed command buffers and upload slabs, and fires
    /// completed buffer-map and work-done callbacks strictly OUTSIDE all internal locks.
    pub fn poll(&self, poll_type: types::PollType) -> Result<types::PollStatus, types::PollError> {
        self.error_hub.fire_pending_destroy_on_poll();
        let published_before = self.sync.published_serial();
        let last_submitted = self.sync.fence.last_submitted();
        let wait_target = match &poll_type {
            types::PollType::Poll => None,
            types::PollType::Wait {
                submission_index,
                timeout,
            } => {
                let target = submission_index
                    .as_ref()
                    .map_or(published_before, |s| s.index);
                if target > last_submitted {
                    return Err(types::PollError::WrongSubmissionIndex(target, last_submitted));
                }
                Some((target, *timeout))
            }
        };

        let deadline = wait_target
            .and_then(|(_, timeout)| timeout.and_then(|d| rune_core::time::now().checked_add(d)));
        if let Some((target, timeout)) = wait_target {
            if target > 0 {
                match self.sync.fence.wait(&self.raw, target, timeout) {
                    Ok(true) => {}
                    Ok(false) => return Err(types::PollError::Timeout),
                    Err(e) if e.is_device_lost() => {
                        self.sync.fail_and_run_pending_maps_on_loss();
                        return Ok(types::PollStatus::Poll);
                    }
                    Err(_) => return Err(types::PollError::Timeout),
                }
            }
        }

        let Some(completed) = self.sync.fence.reached(&self.raw) else {
            // Device removed: fail pending map callbacks cleanly and NEVER fire work-done callbacks.
            self.sync.fail_and_run_pending_maps_on_loss();
            return Ok(types::PollStatus::Poll);
        };

        let Some((completed, published)) =
            self.sync.drain_for_poll(completed, wait_target.map(|(t, _)| t), deadline)?
        else {
            return Ok(types::PollStatus::Poll);
        };
        if completed >= last_submitted
            && published >= last_submitted
            && !self.sync.has_pending_or_active_callbacks_le(last_submitted)
        {
            Ok(types::PollStatus::QueueEmpty)
        } else if wait_target.is_some() {
            Ok(types::PollStatus::WaitSucceeded)
        } else {
            Ok(types::PollStatus::Poll)
        }
    }

    /// Fences the direct queue until all prior GPU work (including `Present1`) finishes, then
    /// polls to reap completed submissions and invoke ready callbacks strictly outside locks.
    pub(crate) fn wait_for_queue_idle(&self) -> Result<(), Dx12Error> {
        if let Err(err) = self.sync.wait_for_queue_idle() {
            if err.is_device_lost() {
                self.sync.fail_and_run_pending_maps_on_loss();
            } else {
                let done = self.sync.fence.reached(&self.raw).unwrap_or_else(|| self.sync.fence.completed());
                self.sync.reap_and_run_callbacks(done);
            }
            return Err(err);
        }
        self.poll(types::PollType::Poll).ok();
        Ok(())
    }
}

#[cfg(test)]
mod tests;
