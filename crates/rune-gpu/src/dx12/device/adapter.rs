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

pub(crate) type PrecreatedDevice = (ID3D12Device, D3D12_FEATURE_DATA_D3D12_OPTIONS, Option<bool>);

/// Dedicated-VRAM threshold above which zero-device DXGI enumeration heuristically classifies a
/// hardware adapter as discrete until `D3D12_FEATURE_ARCHITECTURE::UMA` is queried on a live
/// `ID3D12Device`.
pub(super) const DISCRETE_VRAM_HEURISTIC_BYTES: usize = 512 * 1024 * 1024;

/// Classifies a DX12 adapter's [`types::DeviceType`] from its software flag, dedicated VRAM size,
/// and optional authoritative `D3D12_FEATURE_ARCHITECTURE::UMA` query result.
///
/// Software adapters (WARP) always stay [`types::DeviceType::Cpu`] even though WARP reports
/// `UMA = 1`. Hardware adapters prefer `uma` when known, falling back to the `> 512 MiB`
/// dedicated-VRAM heuristic for zero-device enumeration or failed feature queries.
#[inline]
#[must_use]
pub(super) const fn classify_dx12_device_type(
    is_software: bool,
    dedicated_video_memory: usize,
    uma: Option<bool>,
) -> types::DeviceType {
    if is_software {
        types::DeviceType::Cpu
    } else if let Some(is_uma) = uma {
        if is_uma {
            types::DeviceType::IntegratedGpu
        } else {
            types::DeviceType::DiscreteGpu
        }
    } else if dedicated_video_memory > DISCRETE_VRAM_HEURISTIC_BYTES {
        types::DeviceType::DiscreteGpu
    } else {
        types::DeviceType::IntegratedGpu
    }
}

/// Latches an authoritative `D3D12_FEATURE_ARCHITECTURE::UMA` classification into `resolved`
/// (shared across clones of a [`Dx12Adapter`]).
///
/// Ignores software adapters (preserving [`types::DeviceType::Cpu`] for WARP) and `None` (failed
/// feature queries never overwrite heuristic or previously resolved adapter metadata).
#[inline]
pub(super) fn record_resolved_uma(
    base: &types::AdapterInfo,
    resolved: &OnceLock<types::AdapterInfo>,
    is_software: bool,
    dedicated_video_memory: usize,
    uma: Option<bool>,
) {
    if is_software {
        return;
    }
    let Some(is_uma) = uma else {
        return;
    };
    let _ = resolved.get_or_init(|| {
        let mut info = base.clone();
        info.device_type = classify_dx12_device_type(false, dedicated_video_memory, Some(is_uma));
        info
    });
}

/// Queries `D3D12_FEATURE_ARCHITECTURE::UMA` on a live `ID3D12Device`.
///
/// Returns `Some(true)` on unified-memory architectures (integrated GPUs, APUs, WARP),
/// `Some(false)` on discrete GPUs, or `None` when the driver rejects `CheckFeatureSupport`.
fn query_device_uma(device: &ID3D12Device) -> Option<bool> {
    let mut arch = D3D12_FEATURE_DATA_ARCHITECTURE::default();
    // SAFETY: `arch` matches `D3D12_FEATURE_ARCHITECTURE` in type and size.
    unsafe {
        device.CheckFeatureSupport(
            D3D12_FEATURE_ARCHITECTURE,
            ptr::from_mut(&mut arch).cast(),
            size_of_val(&arch) as u32,
        )
    }
    .is_ok()
    .then_some(arch.UMA != 0)
}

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

/// Baseline features guaranteed by every DX12 adapter Rune accepts (`D3D_FEATURE_LEVEL_11_0`+).
///
/// Direct3D feature level 11_0 mandates all six 16-bit normalized formats (`R16`/`RG16`/`RGBA16`
/// `UNORM` and `SNORM`), so `TEXTURE_FORMAT_16BIT_NORM` is advertised without creating an
/// `ID3D12Device` (preserving zero-device [`Dx12Instance::enumerate_adapters`]).
const BASE_DX12_FEATURES: types::Features = types::Features::DUAL_SOURCE_BLENDING
    .union(types::Features::TEXTURE_FORMAT_16BIT_NORM)
    .union(types::Features::TEXTURE_COMPRESSION_BC)
    .union(types::Features::TIMESTAMP_QUERY)
    .union(types::Features::TIMESTAMP_QUERY_INSIDE_ENCODERS)
    .union(types::Features::IMMEDIATES);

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

/// Takes a cached precreated value out of `slot` at most once (recovering from mutex poison).
#[inline]
pub(super) fn take_precreated<T>(slot: &Mutex<Option<T>>) -> Option<T> {
    slot.lock().unwrap_or_else(|e| e.into_inner()).take()
}

/// Returns whether `device` supports 2D texture creation, shader load, and shader sampling for
/// `format` (used to probe optional packed 4:4:4 YCbCr formats `AYUV` and `Y410`).
fn supports_d3d12_sampled_texture2d(device: &ID3D12Device, format: DXGI_FORMAT) -> bool {
    let mut data = D3D12_FEATURE_DATA_FORMAT_SUPPORT {
        Format: format,
        ..Default::default()
    };
    let required = D3D12_FORMAT_SUPPORT1_TEXTURE2D
        | D3D12_FORMAT_SUPPORT1_SHADER_LOAD
        | D3D12_FORMAT_SUPPORT1_SHADER_SAMPLE;
    // SAFETY: `data` matches `D3D12_FEATURE_FORMAT_SUPPORT` in type and size.
    unsafe {
        device.CheckFeatureSupport(
            D3D12_FEATURE_FORMAT_SUPPORT,
            ptr::from_mut(&mut data).cast(),
            size_of_val(&data) as u32,
        )
    }
    .is_ok()
        && data.Support1.contains(required)
}

fn is_software_desc(desc: &DXGI_ADAPTER_DESC1) -> bool {
    (desc.Flags & DXGI_ADAPTER_FLAG_SOFTWARE.0 as u32) != 0
        || (desc.VendorId == 0x1414 && desc.DeviceId == 0x008C)
}

/// Creates an `ID3D12Device` on `raw` with `D3D_FEATURE_LEVEL_11_0` as the minimum feature level
/// through [`D3d12Lib::create_device`] (D3D12 exposes the adapter's highest supported feature
/// level above the floor), verifies D3D12 Resource Binding Tier 2 or higher via
/// `D3D12_FEATURE_D3D12_OPTIONS`, and queries `D3D12_FEATURE_ARCHITECTURE::UMA`.
pub(crate) fn create_tier2_device(
    lib: &D3d12Lib,
    raw: &IDXGIAdapter1,
    name: &str,
) -> Result<PrecreatedDevice, Dx12Error> {
    let device = lib.create_device(raw, D3D_FEATURE_LEVEL_11_0)?;
    let opts = verify_tier2_device(&device, name)?;
    let uma = query_device_uma(&device);
    Ok((device, opts, uma))
}

fn verify_tier2_device(
    device: &ID3D12Device,
    name: &str,
) -> Result<D3D12_FEATURE_DATA_D3D12_OPTIONS, Dx12Error> {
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
        return Err(Dx12Error::UnsupportedResourceBindingTier {
            adapter: name.to_owned(),
            tier: tier.0,
        });
    }
    Ok(opts)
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

    /// Wraps an externally created `IDXGIFactory4` without enabling the D3D12 debug layer.
    pub(crate) fn from_raw_factory(
        factory: IDXGIFactory4,
        options: &types::Dx12BackendOptions,
    ) -> Result<Self, Dx12Error> {
        let lib = D3d12Lib::load()?;
        let allow_tearing = query_allow_tearing(&factory);
        Ok(Self {
            lib,
            factory,
            allow_tearing,
            waitable_mode: options.latency_waitable_object.clone().with_env(),
            shader_compiler: options.shader_compiler.clone().with_env(),
        })
    }

    /// Adopts an externally owned `ID3D12Device` and direct `ID3D12CommandQueue`, verifying queue
    /// type, device ownership, adapter LUID resolution, and Resource Binding Tier 2+.
    pub(crate) fn adopt_device_and_queue(
        &self,
        raw_device: ID3D12Device,
        raw_queue: ID3D12CommandQueue,
        desc: &types::DeviceDescriptor<types::Label<'_>>,
    ) -> Result<(Dx12Adapter, Dx12Device, Dx12Queue), Dx12Error> {
        // SAFETY: `raw_queue` is a live `ID3D12CommandQueue`.
        let q_desc = unsafe { raw_queue.GetDesc() };
        if q_desc.Type != D3D12_COMMAND_LIST_TYPE_DIRECT {
            return Err(Dx12Error::InvalidArgument(format!(
                "adopted D3D12 command queue must be DIRECT (got type {})",
                q_desc.Type.0,
            )));
        }
        let mut q_owner: Option<ID3D12Device> = None;
        // SAFETY: `raw_queue` is a live `ID3D12CommandQueue`.
        unsafe { raw_queue.GetDevice(&mut q_owner) }
            .map_err(|e| Dx12Error::from_win("ID3D12CommandQueue::GetDevice", &e))?;
        let Some(q_owner) = q_owner else {
            return Err(Dx12Error::InvalidArgument(
                "ID3D12CommandQueue::GetDevice returned null".to_owned(),
            ));
        };
        if q_owner.as_raw() != raw_device.as_raw() {
            return Err(Dx12Error::InvalidArgument(
                "adopted D3D12 command queue belongs to a different ID3D12Device".to_owned(),
            ));
        }
        // SAFETY: `GetAdapterLuid` is a plain query on a live `ID3D12Device`.
        let luid = unsafe { raw_device.GetAdapterLuid() };
        // SAFETY: `self.factory` is a live `IDXGIFactory4`.
        let adapter_raw: IDXGIAdapter1 = unsafe { self.factory.EnumAdapterByLuid(luid) }
            .map_err(|e| Dx12Error::from_win("IDXGIFactory4::EnumAdapterByLuid", &e))?;
        // SAFETY: `adapter_raw` is a live `IDXGIAdapter1`.
        let adapter_desc = unsafe { adapter_raw.GetDesc1() }
            .map_err(|e| Dx12Error::from_win("IDXGIAdapter1::GetDesc1", &e))?;
        let adapter = self.wrap_adapter(adapter_raw, adapter_desc);
        let opts = verify_tier2_device(&raw_device, &adapter.info.name)?;
        let uma = query_device_uma(&raw_device);
        let (device, queue) = adapter.open_with_raw(raw_device, opts, uma, raw_queue, desc)?;
        Ok((adapter, device, queue))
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
        let precreated_uma = precreated.as_ref().and_then(|(_, _, uma)| *uma);
        let device_type =
            classify_dx12_device_type(is_software, desc.DedicatedVideoMemory, precreated_uma);
        let mut info = types::AdapterInfo::new(device_type, types::Backend::Dx12);
        info.name = name;
        info.vendor = desc.VendorId;
        info.device = desc.DeviceId;
        if let Some([a, b, c, d]) = query_driver_version(&raw) {
            info.driver_info = format!("{a}.{b}.{c}.{d}");
        }
        let resolved_info = Arc::new(OnceLock::new());
        record_resolved_uma(
            &info,
            &resolved_info,
            is_software,
            desc.DedicatedVideoMemory,
            precreated_uma,
        );
        Dx12Adapter {
            raw,
            desc,
            info,
            resolved_info,
            is_software,
            lib: Arc::clone(&self.lib),
            shader_compiler: self.shader_compiler.clone(),
            precreated: Arc::new(Mutex::new(precreated)),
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
    pub(crate) resolved_info: Arc<OnceLock<types::AdapterInfo>>,
    pub(crate) is_software: bool,
    pub(crate) lib: Arc<D3d12Lib>,
    pub(crate) shader_compiler: types::Dx12Compiler,
    pub(crate) precreated: Arc<Mutex<Option<PrecreatedDevice>>>,
}

impl Dx12Adapter {
    pub fn info(&self) -> &types::AdapterInfo {
        self.resolved_info.get().unwrap_or(&self.info)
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

    fn record_uma(&self, uma: Option<bool>) {
        record_resolved_uma(
            &self.info,
            &self.resolved_info,
            self.is_software,
            self.desc.DedicatedVideoMemory,
            uma,
        );
    }

    /// Verifies D3D12 Resource Binding Tier 2+ on a metadata-only adapter and stashes the created
    /// device for single-shot reuse by [`Self::request_device`] so no duplicate device is created.
    #[cfg_attr(feature = "test-gpu-noop", allow(dead_code))]
    pub(crate) fn qualify_tier2(&self) -> Result<(), Dx12Error> {
        let existing_uma = self
            .precreated
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .as_ref()
            .map(|(_, _, uma)| *uma);
        if let Some(uma) = existing_uma {
            self.record_uma(uma);
            return Ok(());
        }
        let dev = create_tier2_device(&self.lib, &self.raw, &self.info.name)?;
        self.record_uma(dev.2);
        let retired = {
            let mut slot = self.precreated.lock().unwrap_or_else(|e| e.into_inner());
            if slot.is_none() {
                *slot = Some(dev);
                None
            } else {
                Some(dev)
            }
        };
        drop(retired);
        Ok(())
    }

    #[must_use]
    pub fn get_info(&self) -> types::AdapterInfo {
        self.info().clone()
    }

    #[must_use]
    pub fn features(&self) -> types::Features {
        let mut features = BASE_DX12_FEATURES
            | types::Features::TEXTURE_BINDING_ARRAY
            | types::Features::SAMPLED_TEXTURE_AND_STORAGE_BUFFER_ARRAY_NON_UNIFORM_INDEXING
            | types::Features::MULTI_DRAW_INDIRECT_COUNT;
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
        let (raw, opts, uma) = match take_precreated(&self.precreated) {
            Some(precreated) => precreated,
            None => create_tier2_device(&self.lib, &self.raw, &self.info.name)?,
        };
        self.record_uma(uma);
        set_debug_name(&raw, desc.label);

        let queue_desc = D3D12_COMMAND_QUEUE_DESC {
            Type: D3D12_COMMAND_LIST_TYPE_DIRECT,
            Priority: D3D12_COMMAND_QUEUE_PRIORITY_NORMAL.0,
            Flags: D3D12_COMMAND_QUEUE_FLAG_NONE,
            NodeMask: 0,
        };
        // SAFETY: creating the primary direct command queue on `raw`.
        let queue_raw: ID3D12CommandQueue = unsafe { raw.CreateCommandQueue(&queue_desc) }
            .map_err(|e| Dx12Error::from_win("CreateCommandQueue", &e))?;
        self.open_with_raw(raw, opts, uma, queue_raw, desc)
    }

    fn open_with_raw(
        &self,
        raw: ID3D12Device,
        opts: D3D12_FEATURE_DATA_D3D12_OPTIONS,
        uma: Option<bool>,
        queue_raw: ID3D12CommandQueue,
        desc: &types::DeviceDescriptor<types::Label<'_>>,
    ) -> Result<(Dx12Device, Dx12Queue), Dx12Error> {
        self.record_uma(uma);
        let is_uma = uma.unwrap_or(false);
        let info = self.info().clone();

        let driver_ver = query_driver_version(&self.raw);
        let placed_suballoc_safe = supports_d3d12_placed_suballocation(
            self.desc.VendorId,
            self.desc.DeviceId,
            is_uma,
            opts.ResourceHeapTier,
            driver_ver,
            &info.name,
        );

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

        let mut features = BASE_DX12_FEATURES | desc.required_features;
        if supports_pipeline_library {
            features |= types::Features::PIPELINE_CACHE;
        } else {
            features -= types::Features::PIPELINE_CACHE;
        }
        for (dxgi_fmt, flag) in [
            (DXGI_FORMAT_AYUV, types::Features::TEXTURE_FORMAT_AYUV),
            (DXGI_FORMAT_Y410, types::Features::TEXTURE_FORMAT_Y410),
        ] {
            if supports_d3d12_sampled_texture2d(&raw, dxgi_fmt) {
                features |= flag;
            } else {
                features -= flag;
            }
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
