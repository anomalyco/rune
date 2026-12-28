//! DXGI adapter enumeration, lazy Resource Binding Tier 2+ selection (`Dx12Instance`,
//! `Dx12Adapter`), and precreated `ID3D12Device` handoff to avoid duplicate device creation.

#![allow(unsafe_code)]

use std::ptr;
use std::sync::atomic::AtomicBool;
use std::sync::{Arc, Mutex, OnceLock};

use rune_win32::Win32::Foundation::{HWND, LUID};

use crate::dx12::descriptor_heap::{DescriptorHeaps, device_limits};
use crate::dx12::pipeline::RootSignatureCache;
use crate::dx12::swapchain::Dx12Surface;
use crate::dx12::sync::{Dx12Queue, Dx12SyncState};
use crate::dx12::upload::{Dx12MemoryAllocator, UploadRing};
use crate::dx12::{Dx12Error, set_debug_name};
use crate::types;
use crate::win_com::d3d12::*;
use crate::win_com::dxgi::*;
use crate::win_com::{D3D_FEATURE_LEVEL_11_0, DxWrapper};

use super::Dx12Device;
use super::loader::{
    D3d12Lib, DeviceKey, Dx12Counters, decode_adapter_name, query_allow_tearing,
    query_driver_version, supports_d3d12_placed_suballocation,
};

pub(crate) type PrecreatedDevice = (ID3D12Device, D3D12_FEATURE_DATA_D3D12_OPTIONS);

/// Returns whether `tier` satisfies D3D12 Resource Binding Tier 2 or higher.
///
/// Rune's DX12 root signatures bind 2048-entry sampler descriptor tables, which exceed Tier 1's
/// 16-sampler-per-stage cap and fail `CreateRootSignature` with `E_INVALIDARG` (`0x80070057`).
#[inline]
#[must_use]
pub(crate) const fn supports_d3d12_resource_binding_tier(
    tier: D3D12_RESOURCE_BINDING_TIER,
) -> bool {
    tier.0 >= D3D12_RESOURCE_BINDING_TIER_2.0
}

/// Lowest Intel Windows DX12 driver major version allowed to use `ID3D12PipelineLibrary`.
const MIN_INTEL_DX12_PIPELINE_LIBRARY_MAJOR: u16 = 31;

/// Returns whether `ID3D12PipelineLibrary` is safe to enable for `vendor_id` and `driver_version`.
///
/// Pre-31 Intel DX12 user-mode drivers (`igd12umd64.dll`, such as WDDM 2.1/2.2 `21.x`/`22.x`) can
/// fault with an access violation when serializing or loading pipeline libraries. Treats `None` and
/// `0.0.0.0` (`major == 0`) as unknown so modern Intel adapters are not gated off.
#[inline]
#[must_use]
pub(super) fn supports_d3d12_pipeline_library_driver(
    vendor_id: u32,
    driver_version: Option<[u16; 4]>,
) -> bool {
    !(vendor_id == crate::present_policy::INTEL_VENDOR_ID
        && matches!(
            driver_version,
            Some([major, ..]) if (1..MIN_INTEL_DX12_PIPELINE_LIBRARY_MAJOR).contains(&major)
        ))
}

/// Returns whether verified DXIL-only `Create*PipelineState` calls may bypass `DX12_PSO_LOCK` on
/// this adapter.
///
/// Software rasterizers (WARP) and pre-31 Intel DX12 user-mode drivers stay serialized to match
/// the existing legacy-driver safety baseline.
#[inline]
#[must_use]
pub(super) fn supports_parallel_dxil_pso(
    is_software: bool,
    vendor_id: u32,
    driver_version: Option<[u16; 4]>,
) -> bool {
    !is_software && supports_d3d12_pipeline_library_driver(vendor_id, driver_version)
}

/// All six 16-bit normalized formats gated by [`types::Features::TEXTURE_FORMAT_16BIT_NORM`].
pub(super) const NORM16_FORMATS: [DXGI_FORMAT; 6] = [
    DXGI_FORMAT_R16_UNORM,
    DXGI_FORMAT_R16_SNORM,
    DXGI_FORMAT_R16G16_UNORM,
    DXGI_FORMAT_R16G16_SNORM,
    DXGI_FORMAT_R16G16B16A16_UNORM,
    DXGI_FORMAT_R16G16B16A16_SNORM,
];

/// Returns `true` when every 16-bit normalized format supports 2D texture creation, shader load,
/// and linear-filtered sampling (`D3D12_FORMAT_SUPPORT1_SHADER_SAMPLE`).
#[must_use]
pub(super) fn supports_16bit_norm_with(
    mut support1: impl FnMut(DXGI_FORMAT) -> D3D12_FORMAT_SUPPORT1,
) -> bool {
    let required = D3D12_FORMAT_SUPPORT1_TEXTURE2D
        | D3D12_FORMAT_SUPPORT1_SHADER_LOAD
        | D3D12_FORMAT_SUPPORT1_SHADER_SAMPLE;
    NORM16_FORMATS
        .iter()
        .all(|&format| support1(format).contains(required))
}

/// Queries `ID3D12Device::CheckFeatureSupport(D3D12_FEATURE_FORMAT_SUPPORT)` for all six 16-bit
/// normalized formats required by [`types::Features::TEXTURE_FORMAT_16BIT_NORM`].
fn query_supports_16bit_norm(device: &ID3D12Device) -> bool {
    supports_16bit_norm_with(|format| {
        let mut data = D3D12_FEATURE_DATA_FORMAT_SUPPORT {
            Format: format,
            ..Default::default()
        };
        // SAFETY: `data` matches `D3D12_FEATURE_FORMAT_SUPPORT` in type and size.
        let ok = unsafe {
            device.CheckFeatureSupport(
                D3D12_FEATURE_FORMAT_SUPPORT,
                ptr::from_mut(&mut data).cast(),
                size_of_val(&data) as u32,
            )
        }
        .is_ok();
        if ok {
            data.Support1
        } else {
            D3D12_FORMAT_SUPPORT1_NONE
        }
    })
}

/// Takes a cached precreated value out of `slot` at most once (recovering from mutex poison).
#[inline]
pub(super) fn take_precreated<T>(slot: &Mutex<Option<T>>) -> Option<T> {
    slot.lock().unwrap_or_else(|e| e.into_inner()).take()
}

fn is_software_desc(desc: &DXGI_ADAPTER_DESC1) -> bool {
    (desc.Flags & DXGI_ADAPTER_FLAG_SOFTWARE.0 as u32) != 0
        || (desc.VendorId == 0x1414 && desc.DeviceId == 0x008C)
}

/// Creates an `ID3D12Device` on `raw` with `D3D_FEATURE_LEVEL_11_0` as the minimum feature level
/// through [`D3d12Lib::create_device`] (D3D12 exposes the adapter's highest supported feature
/// level above the floor) and verifies D3D12 Resource Binding Tier 2 or higher via
/// `D3D12_FEATURE_D3D12_OPTIONS`.
pub(crate) fn create_tier2_device(
    lib: &D3d12Lib,
    raw: &IDXGIAdapter1,
    name: &str,
) -> Result<PrecreatedDevice, Dx12Error> {
    let device = lib.create_device(raw, D3D_FEATURE_LEVEL_11_0)?;

    let mut opts = D3D12_FEATURE_DATA_D3D12_OPTIONS::default();
    // SAFETY: `opts` matches `D3D12_FEATURE_D3D12_OPTIONS` in type and size.
    let queried = unsafe {
        device.CheckFeatureSupport(
            D3D12_FEATURE_D3D12_OPTIONS,
            ptr::from_mut(&mut opts).cast(),
            size_of_val(&opts) as u32,
        )
    }
    .is_ok();
    let tier = if queried {
        opts.ResourceBindingTier
    } else {
        D3D12_RESOURCE_BINDING_TIER(0)
    };
    if !supports_d3d12_resource_binding_tier(tier) {
        drop(device);
        return Err(Dx12Error::UnsupportedResourceBindingTier {
            adapter: name.to_owned(),
            tier: tier.0,
        });
    }
    Ok((device, opts))
}

/// Top-level direct DX12 instance owning the DXGI factory and System32 DLL handles.
#[derive(Clone)]
pub struct Dx12Instance {
    pub(crate) lib: Arc<D3d12Lib>,
    pub(crate) factory: IDXGIFactory4,
    pub(crate) allow_tearing: bool,
    pub(crate) waitable_mode: types::Dx12UseFrameLatencyWaitableObject,
    pub(crate) shader_compiler: types::Dx12Compiler,
}

impl Dx12Instance {
    /// Creates a DX12 instance using System32 `d3d12.dll` and `dxgi.dll` (zero compiler DLLs)
    /// with the default `Wait` frame-latency waitable-object policy.
    pub fn new(flags: types::InstanceFlags) -> Result<Self, Dx12Error> {
        Self::new_inner(
            flags,
            types::Dx12UseFrameLatencyWaitableObject::Wait,
            types::Dx12Compiler::Auto,
        )
    }

    /// Creates a DX12 instance honoring `options` (applying environment overrides to instance
    /// flags, shader compiler selection, and the frame-latency waitable-object policy).
    pub fn new_with_options(
        flags: types::InstanceFlags,
        options: &types::Dx12BackendOptions,
    ) -> Result<Self, Dx12Error> {
        let flags = flags.with_env();
        let waitable_mode = options.latency_waitable_object.clone().with_env();
        let shader_compiler = options.shader_compiler.clone().with_env();
        Self::new_inner(flags, waitable_mode, shader_compiler)
    }

    fn new_inner(
        flags: types::InstanceFlags,
        waitable_mode: types::Dx12UseFrameLatencyWaitableObject,
        shader_compiler: types::Dx12Compiler,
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
            shader_compiler,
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

    /// Selects the first adapter matching `options` that supports D3D12 Resource Binding Tier 2
    /// or higher, probing hardware candidates lazily so later (potentially sleeping) discrete GPUs
    /// stay untouched, and falling back to WARP when no hardware adapter qualifies.
    pub fn request_adapter(
        &self,
        options: &types::RequestAdapterOptions<&Dx12Surface>,
    ) -> Result<Dx12Adapter, Dx12Error> {
        if options.force_fallback_adapter {
            return self.request_warp_adapter();
        }
        let mut tried_luids: Vec<(u32, i32)> = Vec::new();
        let mut try_hardware = |raw: IDXGIAdapter1| -> Option<Dx12Adapter> {
            // SAFETY: `raw` is a live `IDXGIAdapter1`.
            let desc = unsafe { raw.GetDesc1() }.ok()?;
            if is_software_desc(&desc) {
                return None;
            }
            let key = (desc.AdapterLuid.LowPart, desc.AdapterLuid.HighPart);
            if tried_luids.contains(&key) {
                return None;
            }
            tried_luids.push(key);
            self.wrap_adapter_checked(raw, desc).ok()
        };
        if let Ok(factory6) = self.factory.cast::<IDXGIFactory6>() {
            let pref = match options.power_preference {
                types::PowerPreference::HighPerformance => DXGI_GPU_PREFERENCE_HIGH_PERFORMANCE,
                types::PowerPreference::LowPower => DXGI_GPU_PREFERENCE_MINIMUM_POWER,
                types::PowerPreference::None => DXGI_GPU_PREFERENCE_UNSPECIFIED,
            };
            for i in 0.. {
                // SAFETY: `factory6` is a live `IDXGIFactory6`; out-of-range terminates the loop.
                let Ok(raw) =
                    (unsafe { factory6.EnumAdapterByGpuPreference::<IDXGIAdapter1>(i, pref) })
                else {
                    break;
                };
                if let Some(adapter) = try_hardware(raw) {
                    return Ok(adapter);
                }
            }
        }
        for i in 0.. {
            // SAFETY: `self.factory` is a live `IDXGIFactory4`; out-of-range terminates the loop.
            let Ok(raw) = (unsafe { self.factory.EnumAdapters1(i) }) else {
                break;
            };
            if let Some(adapter) = try_hardware(raw) {
                return Ok(adapter);
            }
        }
        self.request_warp_adapter()
    }

    /// Directly selects Microsoft's WARP software rasterizer via `EnumWarpAdapter` without
    /// touching or waking any hardware adapter, verifying Tier 2+ once and stashing the created
    /// device for reuse by [`Dx12Adapter::request_device`].
    pub fn request_warp_adapter(&self) -> Result<Dx12Adapter, Dx12Error> {
        // SAFETY: `EnumWarpAdapter` returns the system WARP `IDXGIAdapter1` without waking dGPUs.
        let raw: IDXGIAdapter1 = unsafe { self.factory.EnumWarpAdapter() }
            .map_err(|e| Dx12Error::from_win("EnumWarpAdapter", &e))?;
        // SAFETY: `raw` is a live `IDXGIAdapter1`.
        let desc =
            unsafe { raw.GetDesc1() }.map_err(|e| Dx12Error::from_win("GetDesc1(WARP)", &e))?;
        let name = decode_adapter_name(&desc);
        let precreated = create_tier2_device(&self.lib, &raw, &name)?;
        Ok(self.wrap_adapter_inner(raw, desc, name, Some(precreated)))
    }

    /// Creates a DX12 presentation surface targeting a Win32 `HWND`.
    ///
    /// # Safety
    /// `hwnd` must be a valid Win32 window handle that outlives the returned [`Dx12Surface`].
    pub unsafe fn create_surface_for_hwnd(&self, hwnd: HWND) -> Dx12Surface {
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

    /// Probes a single `IDXGIAdapter1` via [`create_tier2_device`] and wraps it with the created
    /// device stashed for `O(1)` handoff on the first [`Dx12Adapter::request_device`] call,
    /// preserving the underlying [`Dx12Error`] so callers distinguish Tier 1 exclusion from real errors.
    #[cfg_attr(feature = "test-gpu-noop", allow(dead_code))]
    pub(crate) fn wrap_dxgi_adapter_checked(&self, raw: IDXGIAdapter1) -> Result<Dx12Adapter, Dx12Error> {
        // SAFETY: `raw` is a live `IDXGIAdapter1`.
        let desc = unsafe { raw.GetDesc1() }.map_err(|e| Dx12Error::from_win("GetDesc1", &e))?;
        self.wrap_adapter_checked(raw, desc)
    }

    fn wrap_adapter_checked(
        &self,
        raw: IDXGIAdapter1,
        desc: DXGI_ADAPTER_DESC1,
    ) -> Result<Dx12Adapter, Dx12Error> {
        let name = decode_adapter_name(&desc);
        let precreated = create_tier2_device(&self.lib, &raw, &name)?;
        Ok(self.wrap_adapter_inner(raw, desc, name, Some(precreated)))
    }

    fn wrap_adapter(&self, raw: IDXGIAdapter1, desc: DXGI_ADAPTER_DESC1) -> Dx12Adapter {
        let name = decode_adapter_name(&desc);
        self.wrap_adapter_inner(raw, desc, name, None)
    }

    fn wrap_adapter_inner(
        &self,
        raw: IDXGIAdapter1,
        desc: DXGI_ADAPTER_DESC1,
        name: String,
        precreated: Option<PrecreatedDevice>,
    ) -> Dx12Adapter {
        let is_software = is_software_desc(&desc);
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
        let supports_16bit_norm = Arc::new(precreated.as_ref().map_or_else(
            OnceLock::new,
            |(dev, _)| OnceLock::from(query_supports_16bit_norm(dev)),
        ));
        Dx12Adapter {
            raw,
            desc,
            info,
            is_software,
            lib: Arc::clone(&self.lib),
            shader_compiler: self.shader_compiler.clone(),
            precreated: Arc::new(Mutex::new(precreated)),
            supports_16bit_norm,
        }
    }
}

/// Concrete DXGI adapter (zero-device when returned by [`Dx12Instance::enumerate_adapters`], or
/// holding a verified Tier 2+ precreated device for single-shot handoff when selected lazily).
#[derive(Clone)]
pub struct Dx12Adapter {
    pub(crate) raw: IDXGIAdapter1,
    pub(crate) desc: DXGI_ADAPTER_DESC1,
    pub(crate) info: types::AdapterInfo,
    pub(crate) is_software: bool,
    pub(crate) lib: Arc<D3d12Lib>,
    pub(crate) shader_compiler: types::Dx12Compiler,
    pub(crate) precreated: Arc<Mutex<Option<PrecreatedDevice>>>,
    pub(crate) supports_16bit_norm: Arc<OnceLock<bool>>,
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

    /// Verifies D3D12 Resource Binding Tier 2+ on a metadata-only adapter and stashes the created
    /// device for single-shot reuse by [`Self::request_device`] so no duplicate device is created.
    #[cfg_attr(feature = "test-gpu-noop", allow(dead_code))]
    pub(crate) fn qualify_tier2(&self) -> Result<(), Dx12Error> {
        if self.precreated.lock().unwrap_or_else(|e| e.into_inner()).is_some() {
            return Ok(());
        }
        let dev = create_tier2_device(&self.lib, &self.raw, &self.info.name)?;
        self.supports_16bit_norm.set(query_supports_16bit_norm(&dev.0)).ok();
        let mut slot = self.precreated.lock().unwrap_or_else(|e| e.into_inner());
        if slot.is_none() {
            *slot = Some(dev);
        }
        Ok(())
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
            | types::Features::TIMESTAMP_QUERY_INSIDE_ENCODERS
            | types::Features::IMMEDIATES;
        // D3D12 Feature Level 11_0+ guarantees all six 16-bit normalized formats; zero-device
        // enumerated adapters assume support without waking sleeping dGPUs, while qualified
        // adapters reflect the cached `D3D12_FEATURE_FORMAT_SUPPORT` probe.
        if self.supports_16bit_norm.get().copied().unwrap_or(true) {
            features |= types::Features::TEXTURE_FORMAT_16BIT_NORM;
        }
        if !self.is_software
            && supports_d3d12_pipeline_library_driver(
                self.desc.VendorId,
                query_driver_version(&self.raw),
            )
        {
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
    pub fn get_texture_format_features(
        &self,
        format: types::TextureFormat,
    ) -> types::TextureFormatFeatures {
        format.guaranteed_format_features(self.features())
    }

    #[must_use]
    pub fn get_presentation_timestamp(&self) -> types::PresentationTimestamp {
        types::PresentationTimestamp::INVALID_TIMESTAMP
    }

    /// Consumes a precreated verified Tier 2+ `ID3D12Device` when available (or creates and
    /// verifies one on THIS adapter), then initializes heaps, memory allocator, upload ring, and
    /// queue. Does NOT create indirect `CommandSignatures` eagerly.
    pub fn request_device(
        &self,
        desc: &types::DeviceDescriptor<types::Label<'_>>,
    ) -> Result<(Dx12Device, Dx12Queue), Dx12Error> {
        let (raw, opts) = match take_precreated(&self.precreated) {
            Some(precreated) => precreated,
            None => create_tier2_device(&self.lib, &self.raw, &self.info.name)?,
        };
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
        Dx12SyncState::register_trim_hooks(&sync, &allocator);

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
        let allow_parallel_dxil_pso =
            supports_parallel_dxil_pso(self.is_software, self.desc.VendorId, driver_ver);
        // SAFETY: `shader_cache` matches `D3D12_FEATURE_SHADER_CACHE`.
        let supports_pipeline_library = allow_parallel_dxil_pso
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

        let supports_16bit_norm = *self
            .supports_16bit_norm
            .get_or_init(|| query_supports_16bit_norm(&raw));
        let mut features = types::Features::DUAL_SOURCE_BLENDING
            | types::Features::TEXTURE_COMPRESSION_BC
            | types::Features::TIMESTAMP_QUERY
            | types::Features::TIMESTAMP_QUERY_INSIDE_ENCODERS
            | types::Features::IMMEDIATES
            | desc.required_features;
        if supports_16bit_norm {
            features |= types::Features::TEXTURE_FORMAT_16BIT_NORM;
        } else {
            features -= types::Features::TEXTURE_FORMAT_16BIT_NORM;
        }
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
            allow_parallel_dxil_pso,
            supports_pipeline_library,
            is_uma,
            info,
            features,
            limits,
            lib: Arc::clone(&self.lib),
            shader_compiler: self.shader_compiler.clone(),
            heaps,
            allocator,
            sync: Arc::clone(&sync),
            cmd_sigs: Arc::new(OnceLock::new()),
            root_signatures: Arc::new(RootSignatureCache::default()),
            error_hub: Arc::clone(&sync.error_hub),
            counters: Arc::new(Dx12Counters::default()),
        };
        let queue = Dx12Queue { sync };
        Ok((device, queue))
    }
}
