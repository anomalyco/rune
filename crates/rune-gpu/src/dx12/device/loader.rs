//! System32-only `d3d12.dll`/`dxgi.dll` loader, `DeviceKey`, legacy Intel UMA suballocation
//! policy, lazy `CommandSignatures`, and device error scopes.

#![allow(unsafe_code)]

use std::ffi::c_void;
use std::num::NonZeroU64;
use std::ptr;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};

use windows::Win32::Foundation::{FALSE, HMODULE};
use windows::Win32::Graphics::Direct3D::{D3D_FEATURE_LEVEL, ID3DBlob};
use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::*;
use windows::Win32::System::LibraryLoader::GetProcAddress;
use windows::core::{BOOL, GUID, HRESULT, Interface, PCSTR};

use crate::d3d11_interop::load_system_dll;
use crate::dx12::Dx12Error;
use crate::types;

/// Monotonic process-wide identifier for a concrete [`Dx12Device`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct DeviceKey(pub NonZeroU64);

impl DeviceKey {
    pub(super) fn next() -> Self {
        static NEXT_KEY: AtomicU64 = AtomicU64::new(1);
        let id = NEXT_KEY.fetch_add(1, Ordering::Relaxed);
        Self(NonZeroU64::new(id).unwrap_or(NonZeroU64::MIN))
    }
}

type D3D12CreateDeviceFn = unsafe extern "system" fn(
    p_adapter: *mut c_void,
    minimum_feature_level: D3D_FEATURE_LEVEL,
    riid: *const GUID,
    pp_device: *mut *mut c_void,
) -> HRESULT;

type D3D12SerializeRootSignatureFn = unsafe extern "system" fn(
    p_root_signature: *const D3D12_ROOT_SIGNATURE_DESC,
    version: D3D_ROOT_SIGNATURE_VERSION,
    pp_blob: *mut *mut c_void,
    pp_error_blob: *mut *mut c_void,
) -> HRESULT;

type D3D12GetDebugInterfaceFn =
    unsafe extern "system" fn(riid: *const GUID, ppv_debug: *mut *mut c_void) -> HRESULT;

type CreateDXGIFactory2Fn = unsafe extern "system" fn(
    flags: u32,
    riid: *const GUID,
    pp_factory: *mut *mut c_void,
) -> HRESULT;

/// Dynamically loaded System32-only `d3d12.dll` + `dxgi.dll` entry points.
/// Zero shader compiler DLL (`d3dcompiler_47.dll` / `dxcompiler.dll`) or `dcomp.dll` is loaded.
pub struct D3d12Lib {
    d3d12_mod: HMODULE,
    create_device_fn: D3D12CreateDeviceFn,
    serialize_root_sig_fn: D3D12SerializeRootSignatureFn,
    create_factory2_fn: CreateDXGIFactory2Fn,
}

// SAFETY: `HMODULE` and resolved function pointers are immutable process-lifetime handles.
unsafe impl Send for D3d12Lib {}
// SAFETY: `HMODULE` and resolved function pointers are immutable process-lifetime handles.
unsafe impl Sync for D3d12Lib {}

impl D3d12Lib {
    pub fn load() -> Result<Arc<Self>, Dx12Error> {
        static LIB: OnceLock<Result<Arc<D3d12Lib>, &'static str>> = OnceLock::new();
        LIB.get_or_init(|| {
            let d3d12_mod = load_system_dll("d3d12.dll").ok_or("d3d12.dll missing in System32")?;
            let dxgi_mod = load_system_dll("dxgi.dll").ok_or("dxgi.dll missing in System32")?;
            // SAFETY: System32 DLLs remain loaded for process lifetime; symbol names are NUL-terminated.
            unsafe {
                let c_dev = GetProcAddress(d3d12_mod, PCSTR(c"D3D12CreateDevice".as_ptr().cast()))
                    .ok_or("D3D12CreateDevice export missing")?;
                let s_rs = GetProcAddress(
                    d3d12_mod,
                    PCSTR(c"D3D12SerializeRootSignature".as_ptr().cast()),
                )
                .ok_or("D3D12SerializeRootSignature export missing")?;
                let c_fac = GetProcAddress(dxgi_mod, PCSTR(c"CreateDXGIFactory2".as_ptr().cast()))
                    .ok_or("CreateDXGIFactory2 export missing")?;
                Ok(Arc::new(Self {
                    d3d12_mod,
                    create_device_fn: std::mem::transmute_copy(&c_dev),
                    serialize_root_sig_fn: std::mem::transmute_copy(&s_rs),
                    create_factory2_fn: std::mem::transmute_copy(&c_fac),
                }))
            }
        })
        .clone()
        .map_err(Dx12Error::MissingLibrary)
    }

    pub fn enable_debug_layer(&self) {
        // SAFETY: optional debug interface queried strictly when validation is requested.
        unsafe {
            if let Some(sym) =
                GetProcAddress(self.d3d12_mod, PCSTR(c"D3D12GetDebugInterface".as_ptr().cast()))
            {
                let func: D3D12GetDebugInterfaceFn = std::mem::transmute_copy(&sym);
                let mut raw: *mut c_void = ptr::null_mut();
                if func(&ID3D12Debug::IID, &mut raw).is_ok() && !raw.is_null() {
                    let debug = ID3D12Debug::from_raw(raw);
                    debug.EnableDebugLayer();
                }
            }
        }
    }

    pub fn create_factory4(&self, debug: bool) -> Result<IDXGIFactory4, Dx12Error> {
        let flags = if debug { DXGI_CREATE_FACTORY_DEBUG.0 } else { 0 };
        let mut raw: *mut c_void = ptr::null_mut();
        // SAFETY: System32 `CreateDXGIFactory2` writing owned `IDXGIFactory4` COM pointer.
        unsafe { (self.create_factory2_fn)(flags, &IDXGIFactory4::IID, &mut raw) }
            .ok()
            .map_err(|e| Dx12Error::from_win("CreateDXGIFactory2", &e))?;
        if raw.is_null() {
            return Err(Dx12Error::MissingLibrary("CreateDXGIFactory2 returned null"));
        }
        // SAFETY: non-null owned COM reference returned by `CreateDXGIFactory2`.
        Ok(unsafe { IDXGIFactory4::from_raw(raw) })
    }

    pub fn create_device(
        &self,
        adapter: &IDXGIAdapter1,
        level: D3D_FEATURE_LEVEL,
    ) -> Result<ID3D12Device, Dx12Error> {
        let mut raw: *mut c_void = ptr::null_mut();
        // SAFETY: `adapter` is a live `IDXGIAdapter1`; `D3D12CreateDevice` writes an owned `ID3D12Device`.
        unsafe { (self.create_device_fn)(adapter.as_raw(), level, &ID3D12Device::IID, &mut raw) }
            .ok()
            .map_err(|e| Dx12Error::from_win("D3D12CreateDevice", &e))?;
        if raw.is_null() {
            return Err(Dx12Error::OutOfMemory("D3D12CreateDevice returned null".into()));
        }
        // SAFETY: non-null owned `ID3D12Device` returned by `D3D12CreateDevice`.
        Ok(unsafe { ID3D12Device::from_raw(raw) })
    }

    /// Serializes a D3D12 v1.0 root signature descriptor.
    ///
    /// # Safety
    /// `desc.pParameters` and every nested `pDescriptorRanges` pointer must be valid for their
    /// declared lengths.
    pub(crate) unsafe fn serialize_root_signature(
        &self,
        desc: &D3D12_ROOT_SIGNATURE_DESC,
    ) -> Result<Vec<u8>, Dx12Error> {
        let mut blob_raw: *mut c_void = ptr::null_mut();
        let mut err_raw: *mut c_void = ptr::null_mut();
        // SAFETY: `desc` and out pointers are valid for synchronous `D3D12SerializeRootSignature`.
        let hr = unsafe {
            (self.serialize_root_sig_fn)(
                desc,
                D3D_ROOT_SIGNATURE_VERSION_1_0,
                &mut blob_raw,
                &mut err_raw,
            )
        };
        let err_blob = if err_raw.is_null() {
            None
        } else {
            // SAFETY: owned `ID3DBlob` returned by `D3D12SerializeRootSignature`.
            Some(unsafe { ID3DBlob::from_raw(err_raw) })
        };
        if hr.is_err() || blob_raw.is_null() {
            if !blob_raw.is_null() {
                // SAFETY: release partial blob on failure.
                drop(unsafe { ID3DBlob::from_raw(blob_raw) });
            }
            let msg = err_blob
                .as_ref()
                .map(|b| {
                    // SAFETY: contiguous byte slice inside `ID3DBlob`.
                    let s = unsafe {
                        std::slice::from_raw_parts(b.GetBufferPointer().cast::<u8>(), b.GetBufferSize())
                    };
                    String::from_utf8_lossy(s).trim().to_owned()
                })
                .unwrap_or_else(|| format!("HRESULT {:#010x}", hr.0 as u32));
            return Err(Dx12Error::HResult {
                context: "D3D12SerializeRootSignature",
                message: msg,
            });
        }
        // SAFETY: owned `ID3DBlob` returned by `D3D12SerializeRootSignature`.
        let blob = unsafe { ID3DBlob::from_raw(blob_raw) };
        // SAFETY: contiguous byte slice inside `ID3DBlob`.
        let bytes = unsafe {
            std::slice::from_raw_parts(blob.GetBufferPointer().cast::<u8>(), blob.GetBufferSize())
        }
        .to_vec();
        Ok(bytes)
    }
}

/// Whether D3D12 placed-resource suballocation is safe on this adapter.
///
/// Intel Gen7–Gen12 integrated GPUs, Resource Heap Tier 1 UMA adapters, and pre-31.0 Intel UMA
/// drivers have known residency/aliasing bugs with placed allocations; those use committed
/// `DEFAULT` resources while non-Intel, discrete Intel Arc, and Xe2/Xe3 Tier-2 31.x+ UMA use
/// 4 MiB TLSF placed heaps.
pub fn supports_d3d12_placed_suballocation(
    vendor_id: u32,
    device_id: u32,
    is_uma: bool,
    heap_tier: D3D12_RESOURCE_HEAP_TIER,
    driver_version: Option<[u16; 4]>,
    name: &str,
) -> bool {
    if vendor_id != 0x8086 || !is_uma {
        return true;
    }
    if heap_tier == D3D12_RESOURCE_HEAP_TIER_1 {
        return false;
    }
    if matches!(driver_version, Some([major, ..]) if major < 31) {
        return false;
    }
    let legacy_intel_igpu = matches!(
        device_id,
        0x0150..=0x016F
            | 0x0400..=0x043F
            | 0x0A00..=0x0A3F
            | 0x0C00..=0x0C3F
            | 0x0D00..=0x0D3F
            | 0x1600..=0x16FF
            | 0x22B0..=0x22B3
            | 0x1900..=0x19FF
            | 0x5A84..=0x5A85
            | 0x5900..=0x59FF
            | 0x3E90..=0x3EFF
            | 0x9B00..=0x9BFF
            | 0x3184..=0x3185
            | 0x87C0
            | 0x87CA
            | 0x8A50..=0x8A7F
            | 0x4540..=0x457F
            | 0x4600..=0x46FF
            | 0x4C80..=0x4C9A
            | 0x4E50..=0x4E7F
            | 0x9A00..=0x9AFF
            | 0xA700..=0xA7FF
    ) || name.contains("Iris(R) Xe")
        || name.contains("HD Graphics")
        || name.contains("UHD Graphics")
        || name.contains("Iris(R) Plus")
        || name.contains("Iris(R) Pro");
    !legacy_intel_igpu
}

/// Queries actual `DXGI_FEATURE_PRESENT_ALLOW_TEARING` support from `IDXGIFactory5`, reading
/// the returned `BOOL` rather than assuming `true`.
pub(crate) fn query_allow_tearing(factory: &IDXGIFactory4) -> bool {
    let Ok(factory5) = factory.cast::<IDXGIFactory5>() else {
        return false;
    };
    let mut allow_tearing: BOOL = FALSE;
    // SAFETY: `allow_tearing` matches `DXGI_FEATURE_PRESENT_ALLOW_TEARING`'s `BOOL` output.
    let res = unsafe {
        factory5.CheckFeatureSupport(
            DXGI_FEATURE_PRESENT_ALLOW_TEARING,
            ptr::from_mut(&mut allow_tearing).cast(),
            size_of::<BOOL>() as u32,
        )
    };
    res.is_ok() && allow_tearing.as_bool()
}

pub(crate) fn decode_adapter_name(desc: &DXGI_ADAPTER_DESC1) -> String {
    let len = desc
        .Description
        .iter()
        .position(|&c| c == 0)
        .unwrap_or(desc.Description.len());
    String::from_utf16_lossy(&desc.Description[..len])
}

pub(crate) fn query_driver_version(adapter: &IDXGIAdapter1) -> Option<[u16; 4]> {
    // SAFETY: `CheckInterfaceSupport` with `IDXGIDevice::IID` returns the 64-bit UMD version.
    let raw = unsafe { adapter.CheckInterfaceSupport(&IDXGIDevice::IID) }.ok()? as u64;
    Some([
        ((raw >> 48) & 0xFFFF) as u16,
        ((raw >> 32) & 0xFFFF) as u16,
        ((raw >> 16) & 0xFFFF) as u16,
        (raw & 0xFFFF) as u16,
    ])
}


/// Lazily constructed indirect command signatures (`OnceLock` saves ~56 ms at device creation).
pub struct CommandSignatures {
    pub draw: ID3D12CommandSignature,
    pub draw_indexed: ID3D12CommandSignature,
    pub dispatch: ID3D12CommandSignature,
}

impl CommandSignatures {
    pub(crate) fn create(device: &ID3D12Device) -> Result<Self, Dx12Error> {
        let make = |arg_ty: D3D12_INDIRECT_ARGUMENT_TYPE, stride: u32| -> Result<ID3D12CommandSignature, Dx12Error> {
            let arg = D3D12_INDIRECT_ARGUMENT_DESC {
                Type: arg_ty,
                ..Default::default()
            };
            let desc = D3D12_COMMAND_SIGNATURE_DESC {
                ByteStride: stride,
                NumArgumentDescs: 1,
                pArgumentDescs: &arg,
                NodeMask: 0,
            };
            let mut out: Option<ID3D12CommandSignature> = None;
            // SAFETY: valid indirect command signature descriptor without root signature.
            unsafe { device.CreateCommandSignature(&desc, None, &mut out) }
                .map_err(|e| Dx12Error::from_win("CreateCommandSignature", &e))?;
            out.ok_or_else(|| Dx12Error::OutOfMemory("CreateCommandSignature returned null".into()))
        };
        Ok(Self {
            draw: make(D3D12_INDIRECT_ARGUMENT_TYPE_DRAW, size_of::<types::DrawIndirectArgs>() as u32)?,
            draw_indexed: make(
                D3D12_INDIRECT_ARGUMENT_TYPE_DRAW_INDEXED,
                size_of::<types::DrawIndexedIndirectArgs>() as u32,
            )?,
            dispatch: make(
                D3D12_INDIRECT_ARGUMENT_TYPE_DISPATCH,
                size_of::<types::DispatchIndirectArgs>() as u32,
            )?,
        })
    }

    /// Builds indirect command signatures that also write 3-dword `SpecialConstants` at
    /// `special_constants_root` before executing draw/dispatch.
    pub(crate) fn create_with_special_constants(
        device: &ID3D12Device,
        root_sig: &ID3D12RootSignature,
        special_constants_root: u32,
    ) -> Result<Self, Dx12Error> {
        let const_arg = D3D12_INDIRECT_ARGUMENT_DESC {
            Type: D3D12_INDIRECT_ARGUMENT_TYPE_CONSTANT,
            Anonymous: D3D12_INDIRECT_ARGUMENT_DESC_0 {
                Constant: D3D12_INDIRECT_ARGUMENT_DESC_0_1 {
                    RootParameterIndex: special_constants_root,
                    DestOffsetIn32BitValues: 0,
                    Num32BitValuesToSet: 3,
                },
            },
        };
        let make = |arg_ty: D3D12_INDIRECT_ARGUMENT_TYPE, args_size: usize| -> Result<ID3D12CommandSignature, Dx12Error> {
            let args = [
                const_arg,
                D3D12_INDIRECT_ARGUMENT_DESC { Type: arg_ty, ..Default::default() },
            ];
            let desc = D3D12_COMMAND_SIGNATURE_DESC {
                ByteStride: (12 + args_size) as u32,
                NumArgumentDescs: args.len() as u32,
                pArgumentDescs: args.as_ptr(),
                NodeMask: 0,
            };
            let mut out: Option<ID3D12CommandSignature> = None;
            // SAFETY: valid indirect command signature with root constants bound to `root_sig`.
            unsafe { device.CreateCommandSignature(&desc, root_sig, &mut out) }
                .map_err(|e| Dx12Error::from_win("CreateCommandSignature(special)", &e))?;
            out.ok_or_else(|| Dx12Error::OutOfMemory("CreateCommandSignature returned null".into()))
        };
        Ok(Self {
            draw: make(D3D12_INDIRECT_ARGUMENT_TYPE_DRAW, size_of::<types::DrawIndirectArgs>())?,
            draw_indexed: make(
                D3D12_INDIRECT_ARGUMENT_TYPE_DRAW_INDEXED,
                size_of::<types::DrawIndexedIndirectArgs>(),
            )?,
            dispatch: make(
                D3D12_INDIRECT_ARGUMENT_TYPE_DISPATCH,
                size_of::<types::DispatchIndirectArgs>(),
            )?,
        })
    }
}

pub(crate) struct ErrorScope {
    pub(crate) filter: types::ErrorFilter,
    pub(crate) error: Option<types::Error>,
}

type UncapturedCb = Arc<dyn Fn(types::Error) + Send + Sync>;

pub(crate) struct ErrorState {
    pub(crate) error_gen: AtomicU64,
    pub(crate) scopes: Mutex<Vec<ErrorScope>>,
    pub(crate) uncaptured: Mutex<Option<UncapturedCb>>,
}

impl ErrorState {
    pub(crate) fn new() -> Self {
        Self {
            error_gen: AtomicU64::new(0),
            scopes: Mutex::new(Vec::new()),
            uncaptured: Mutex::new(None),
        }
    }

    pub(crate) fn record(&self, err: types::Error) {
        self.error_gen.fetch_add(1, Ordering::AcqRel);
        let filter = match &err {
            types::Error::OutOfMemory { .. } => types::ErrorFilter::OutOfMemory,
            types::Error::Validation { .. } => types::ErrorFilter::Validation,
            types::Error::Internal { .. } => types::ErrorFilter::Internal,
        };
        {
            let mut scopes = self.scopes.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(scope) = scopes.iter_mut().rev().find(|s| s.filter == filter) {
                if scope.error.is_none() {
                    scope.error = Some(err);
                }
                return;
            }
        }
        let cb = self.uncaptured.lock().unwrap_or_else(|e| e.into_inner()).clone();
        if let Some(cb) = cb {
            cb(err);
        }
    }
}
