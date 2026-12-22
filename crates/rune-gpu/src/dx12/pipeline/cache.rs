//! Corruption-safe `ID3D12PipelineLibrary` wrapper, versioned blob envelope, and canonical PSO
//! cache-key hashing for the direct DX12 backend.
//!
//! # On-disk envelope (`RUNEDXC1`)
//!
//! Serialized `ID3D12PipelineLibrary` payloads are wrapped in a fixed 136-byte little-endian
//! header so stale blobs from another GPU, driver update, architecture, or format version—and any
//! truncated or corrupted bytes—are rejected *before* calling
//! `ID3D12Device1::CreatePipelineLibrary`:
//!
//! - `[0..8]`     ASCII magic `b"RUNEDXC1"`
//! - `[8..12]`    `u32` format version (`1`)
//! - `[12..16]`   `u32` PCI `vendor_id`
//! - `[16..20]`   `u32` PCI `device_id`
//! - `[20..24]`   `u32` PCI `sub_sys_id`
//! - `[24..28]`   `u32` PCI `revision`
//! - `[28..32]`   `u32` pointer width in bytes (`size_of::<usize>()`)
//! - `[32..64]`   32-byte BLAKE3 hash of the UMD driver version string
//! - `[64..96]`   32-byte BLAKE3 hash of the DXGI adapter description string
//! - `[96..104]`  `u64` raw `ID3D12PipelineLibrary` payload byte length (`1..=MAX_PIPELINE_CACHE_BYTES`)
//! - `[104..136]` 32-byte BLAKE3 checksum of the raw payload
//! - `[136..]`    raw `ID3D12PipelineLibrary::Serialize` bytes
//!
//! # Why `adapter_desc` instead of `AdapterLuid`
//!
//! Windows regenerates `DXGI_ADAPTER_DESC1::AdapterLuid` on every reboot and driver restart, which
//! would invalidate a persisted disk cache on every boot. Keying on `(vendor_id, device_id,
//! sub_sys_id, revision, ptr_width, driver_version_hash, adapter_desc_hash)` stays stable across
//! reboots while still rejecting GPU swaps, board/stepping changes, and driver updates (and D3D12
//! also validates its own internal driver/adapter metadata inside `CreatePipelineLibrary`).
//!
//! # Blob lifetime
//!
//! `ID3D12Device1::CreatePipelineLibrary` does not copy `pLibraryBlob`; the input memory must stay
//! valid and unmodified until the library's final COM reference is released. Each loaded payload is
//! copied into an immutable, 16-byte-aligned [`AlignedBlob`] wrapped in `Arc` and attached directly
//! to the `ID3D12PipelineLibrary` via `ID3D12Object::SetPrivateDataInterface` (Microsoft's
//! recommended ownership pattern), so the buffer outlives any internal driver `AddRef` as well as
//! [`Dx12PipelineCache`] itself.

#![allow(unsafe_code)]

use std::ffi::{CStr, c_void};
use std::fmt;
use std::mem::size_of;
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, LazyLock, Mutex, Weak};

use rune_core::com::{ComServer, iunknown_vtbl_for_slot};

use crate::dx12::{is_dxgi_device_lost_hresult, set_debug_name};
use crate::types;
use crate::win_com::d3d12::{
    D3D12_COMPUTE_PIPELINE_STATE_DESC, D3D12_DEPTH_STENCILOP_DESC,
    D3D12_GRAPHICS_PIPELINE_STATE_DESC, D3D12_INPUT_ELEMENT_DESC, ID3D12Device, ID3D12Device1,
    ID3D12Object, ID3D12PipelineLibrary, ID3D12PipelineState,
};
use crate::win_com::dxgi::DXGI_ERROR_UNSUPPORTED;
use crate::win_com::{ComPtr, DxWrapper, Guid, HResult, IUnknown, IUnknownVtbl};

/// Versioned envelope magic (`Rune DX12 Pipeline Cache v1`).
pub const DX12_PIPELINE_CACHE_MAGIC: [u8; 8] = *b"RUNEDXC1";

/// Current `rune-gpu` DX12 pipeline cache envelope format version.
pub const DX12_PIPELINE_CACHE_FORMAT_VERSION: u32 = 1;

/// Fixed envelope header size in bytes (136 bytes).
pub const DX12_PIPELINE_CACHE_HEADER_LEN: usize = 8 + (4 * 6) + 32 + 32 + 8 + 32;

/// Hard upper bound on a single serialized `ID3D12PipelineLibrary` payload (64 MiB).
///
/// Direct callers can serialize up to 64 MiB; `rune-render-core`'s `vulkan_cache` enforces a
/// tighter 16 MiB on-disk cap (`MAX_CACHE_BYTES`) and removes stale files above that limit.
pub const MAX_PIPELINE_CACHE_BYTES: usize = 64 * 1024 * 1024;

/// UTF-16 length of a deterministic pipeline name: `"rune_"` (5) + 32 hex chars + NUL (1).
pub(crate) const PSO_NAME_LEN: usize = 5 + 32 + 1;

/// Private-data GUID tying a [`BlobOwner`] to its `ID3D12PipelineLibrary`.
const BLOB_OWNER_GUID: Guid = Guid::from_u128(0x9b4f_7c21_6e03_4a8d_92c5_1f84_3d7a_e612);

/// Zero-COM-call probe returning the monotonic `stored_count` of a tracked DX12 cache:
/// `[EPOCH_PROBE_MAGIC | cache_id(8 LE)]`.
const EPOCH_PROBE_MAGIC: &[u8; 8] = b"RUNEDXE1";

/// Label suffix carrying a caller-assigned `cache_id` so `RUNEDXE1` probes attach without copying
/// multi-megabyte `RUNEDXC1` initial-data buffers.
const EPOCH_LABEL_TAG: &str = "#rune-epoch=";

static CACHE_EPOCHS: LazyLock<Mutex<Vec<((types::DeviceKey, u64), Weak<AtomicU64>)>>> =
    LazyLock::new(|| Mutex::new(Vec::new()));

fn parse_epoch_probe(data: &[u8]) -> Option<u64> {
    let bytes: [u8; 8] = data.strip_prefix(EPOCH_PROBE_MAGIC.as_slice())?.try_into().ok()?;
    Some(u64::from_le_bytes(bytes))
}

fn parse_epoch_label(label: types::Label<'_>) -> (types::Label<'_>, u64) {
    let Some(raw) = label else { return (None, 0) };
    let Some((clean, id_str)) = raw.rsplit_once(EPOCH_LABEL_TAG) else { return (Some(raw), 0) };
    match id_str.parse::<u64>() {
        Ok(id) if id != 0 => (Some(clean).filter(|s| !s.is_empty()), id),
        _ => (Some(raw), 0),
    }
}

fn register_epoch(device_key: types::DeviceKey, cache_id: u64, counter: Weak<AtomicU64>) {
    if cache_id == 0 { return; }
    let key = (device_key, cache_id);
    let mut table = CACHE_EPOCHS.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(slot) = table.iter_mut().find(|(k, _)| *k == key) {
        slot.1 = counter;
    } else {
        table.push((key, counter));
    }
}

fn lookup_epoch_counter(device_key: types::DeviceKey, cache_id: u64) -> Option<Weak<AtomicU64>> {
    if cache_id == 0 { return None; }
    let key = (device_key, cache_id);
    let table = CACHE_EPOCHS.lock().unwrap_or_else(|e| e.into_inner());
    table
        .iter()
        .find(|(k, _)| *k == key)
        .filter(|(_, counter)| counter.strong_count() > 0)
        .map(|(_, counter)| Weak::clone(counter))
}

fn unregister_epoch(device_key: types::DeviceKey, cache_id: u64, owner: &Weak<AtomicU64>) {
    if cache_id == 0 { return; }
    let key = (device_key, cache_id);
    CACHE_EPOCHS.lock().unwrap_or_else(|e| e.into_inner()).retain(|(k, c)| *k != key || !Weak::ptr_eq(c, owner));
}

/// Stable adapter and driver identity encoded inside the `RUNEDXC1` cache header.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PipelineCacheIdentity {
    pub vendor_id: u32,
    pub device_id: u32,
    pub sub_sys_id: u32,
    pub revision: u32,
    pub ptr_width: u32,
    pub driver_version_hash: [u8; 32],
    pub adapter_desc_hash: [u8; 32],
}

impl PipelineCacheIdentity {
    /// Builds a cache identity from DXGI adapter fields and UMD driver version string.
    #[must_use]
    pub fn new(
        vendor_id: u32,
        device_id: u32,
        sub_sys_id: u32,
        revision: u32,
        driver_version: &str,
        adapter_desc: &str,
    ) -> Self {
        Self {
            vendor_id,
            device_id,
            sub_sys_id,
            revision,
            ptr_width: size_of::<usize>() as u32,
            driver_version_hash: *rune_core::blake3::hash(driver_version.as_bytes()).as_bytes(),
            adapter_desc_hash: *rune_core::blake3::hash(adapter_desc.as_bytes()).as_bytes(),
        }
    }
}

/// Reason a `RUNEDXC1` blob was rejected before invoking `CreatePipelineLibrary`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CacheHeaderError {
    TooShort,
    BadMagic,
    FormatVersionMismatch,
    VendorMismatch,
    DeviceMismatch,
    SubSysMismatch,
    RevisionMismatch,
    PtrWidthMismatch,
    DriverVersionMismatch,
    AdapterDescMismatch,
    EmptyPayload,
    PayloadTooLarge,
    LengthMismatch,
    ChecksumMismatch,
}

fn encode_header(
    identity: &PipelineCacheIdentity,
    payload: &[u8],
) -> Option<[u8; DX12_PIPELINE_CACHE_HEADER_LEN]> {
    if payload.is_empty() || payload.len() > MAX_PIPELINE_CACHE_BYTES {
        return None;
    }
    let checksum = rune_core::blake3::hash(payload);
    let mut hdr = [0u8; DX12_PIPELINE_CACHE_HEADER_LEN];
    hdr[0..8].copy_from_slice(&DX12_PIPELINE_CACHE_MAGIC);
    hdr[8..12].copy_from_slice(&DX12_PIPELINE_CACHE_FORMAT_VERSION.to_le_bytes());
    hdr[12..16].copy_from_slice(&identity.vendor_id.to_le_bytes());
    hdr[16..20].copy_from_slice(&identity.device_id.to_le_bytes());
    hdr[20..24].copy_from_slice(&identity.sub_sys_id.to_le_bytes());
    hdr[24..28].copy_from_slice(&identity.revision.to_le_bytes());
    hdr[28..32].copy_from_slice(&identity.ptr_width.to_le_bytes());
    hdr[32..64].copy_from_slice(&identity.driver_version_hash);
    hdr[64..96].copy_from_slice(&identity.adapter_desc_hash);
    hdr[96..104].copy_from_slice(&(payload.len() as u64).to_le_bytes());
    hdr[104..136].copy_from_slice(checksum.as_bytes());
    Some(hdr)
}

/// Wraps a raw `ID3D12PipelineLibrary` payload in a validated `RUNEDXC1` envelope.
///
/// Returns `None` if `payload` is empty or exceeds [`MAX_PIPELINE_CACHE_BYTES`].
#[must_use]
pub fn encode_cache_blob(identity: &PipelineCacheIdentity, payload: &[u8]) -> Option<Vec<u8>> {
    let hdr = encode_header(identity, payload)?;
    let total = DX12_PIPELINE_CACHE_HEADER_LEN.checked_add(payload.len())?;
    let mut out = Vec::with_capacity(total);
    out.extend_from_slice(&hdr);
    out.extend_from_slice(payload);
    Some(out)
}

#[inline]
fn read_u32_le(slice: &[u8]) -> u32 {
    let mut buf = [0u8; 4];
    buf.copy_from_slice(slice);
    u32::from_le_bytes(buf)
}

#[inline]
fn read_u64_le(slice: &[u8]) -> u64 {
    let mut buf = [0u8; 8];
    buf.copy_from_slice(slice);
    u64::from_le_bytes(buf)
}

/// Validates a `RUNEDXC1` envelope against `expected` and returns the raw payload slice.
pub fn decode_cache_blob<'a>(
    bytes: &'a [u8],
    expected: &PipelineCacheIdentity,
) -> Result<&'a [u8], CacheHeaderError> {
    if bytes.len() < DX12_PIPELINE_CACHE_HEADER_LEN {
        return Err(CacheHeaderError::TooShort);
    }
    if bytes[0..8] != DX12_PIPELINE_CACHE_MAGIC {
        return Err(CacheHeaderError::BadMagic);
    }
    if read_u32_le(&bytes[8..12]) != DX12_PIPELINE_CACHE_FORMAT_VERSION {
        return Err(CacheHeaderError::FormatVersionMismatch);
    }
    if read_u32_le(&bytes[12..16]) != expected.vendor_id {
        return Err(CacheHeaderError::VendorMismatch);
    }
    if read_u32_le(&bytes[16..20]) != expected.device_id {
        return Err(CacheHeaderError::DeviceMismatch);
    }
    if read_u32_le(&bytes[20..24]) != expected.sub_sys_id {
        return Err(CacheHeaderError::SubSysMismatch);
    }
    if read_u32_le(&bytes[24..28]) != expected.revision {
        return Err(CacheHeaderError::RevisionMismatch);
    }
    if read_u32_le(&bytes[28..32]) != expected.ptr_width {
        return Err(CacheHeaderError::PtrWidthMismatch);
    }
    if bytes[32..64] != expected.driver_version_hash[..] {
        return Err(CacheHeaderError::DriverVersionMismatch);
    }
    if bytes[64..96] != expected.adapter_desc_hash[..] {
        return Err(CacheHeaderError::AdapterDescMismatch);
    }
    let declared_len = read_u64_le(&bytes[96..104]);
    if declared_len == 0 {
        return Err(CacheHeaderError::EmptyPayload);
    }
    if declared_len > MAX_PIPELINE_CACHE_BYTES as u64 {
        return Err(CacheHeaderError::PayloadTooLarge);
    }
    let payload = &bytes[DX12_PIPELINE_CACHE_HEADER_LEN..];
    if payload.len() as u64 != declared_len {
        return Err(CacheHeaderError::LengthMismatch);
    }
    let actual_checksum = rune_core::blake3::hash(payload);
    if bytes[104..136] != actual_checksum.as_bytes()[..] {
        return Err(CacheHeaderError::ChecksumMismatch);
    }
    Ok(payload)
}

/// Returns `true` when `hr` indicates device loss or lack of pipeline-library support, so retrying
/// with an empty library cannot succeed.
#[inline]
pub(crate) const fn is_library_fatal_or_unsupported(hr: HResult) -> bool {
    let code = hr.0 as u32;
    is_dxgi_device_lost_hresult(code)
        || code == HResult::E_NOTIMPL.0 as u32
        || code == DXGI_ERROR_UNSUPPORTED.0 as u32
}

/// Immutable, `u128`-aligned (16-byte aligned on 64-bit Windows) heap buffer backing
/// `ID3D12Device1::CreatePipelineLibrary`.
pub(crate) struct AlignedBlob {
    words: Box<[u128]>,
    len: usize,
}

impl AlignedBlob {
    pub(crate) fn from_slice(src: &[u8]) -> Self {
        const WORD: usize = size_of::<u128>();
        let mut words = Vec::with_capacity(src.len().div_ceil(WORD));
        let chunks = src.chunks_exact(WORD);
        let rem = chunks.remainder();
        words.extend(chunks.map(|chunk| {
            let mut buf = [0u8; WORD];
            buf.copy_from_slice(chunk);
            u128::from_ne_bytes(buf)
        }));
        if !rem.is_empty() {
            let mut tail = [0u8; WORD];
            tail[..rem.len()].copy_from_slice(rem);
            words.push(u128::from_ne_bytes(tail));
        }
        Self { words: words.into_boxed_slice(), len: src.len() }
    }

    #[inline]
    pub(crate) fn as_slice(&self) -> &[u8] {
        &bytemuck::cast_slice::<u128, u8>(&self.words)[..self.len]
    }
}

#[repr(C)]
struct BlobOwner {
    vtable: *const IUnknownVtbl,
    refs: AtomicU32,
    _blob: Arc<AlignedBlob>,
}

// SAFETY: `BlobOwner` is `#[repr(C)]` with its single `IUnknownVtbl` at slot 0, heap-allocated via
// `Box::into_raw` with initial refcount 1, and only exposes `IUnknown::IID`.
unsafe impl ComServer for BlobOwner {
    fn ref_count(&self) -> &AtomicU32 {
        &self.refs
    }

    unsafe fn query_interface(_this: *mut Self, _iid: &Guid) -> Option<*mut c_void> {
        None
    }
}

static BLOB_OWNER_VTABLE: IUnknownVtbl = iunknown_vtbl_for_slot::<BlobOwner, 0>();

fn attach_blob_owner(library: &ID3D12PipelineLibrary, blob: Arc<AlignedBlob>) -> bool {
    let Ok(obj) = library.cast::<ID3D12Object>() else {
        return false;
    };
    let raw = Box::into_raw(Box::new(BlobOwner {
        vtable: &BLOB_OWNER_VTABLE,
        refs: AtomicU32::new(1),
        _blob: blob,
    }))
    .cast::<c_void>();
    // SAFETY: `raw` is a non-null `BlobOwner` with `IUnknownVtbl` at slot 0 and refcount 1.
    let Some(owner) = (unsafe { ComPtr::<IUnknown>::from_raw(raw) }) else {
        return false;
    };
    // SAFETY: `obj` is a live `ID3D12Object` and `owner` is an atomic ref-counted `IUnknown`.
    // D3D12 `AddRef`s `owner` and drops its reference only when `library` is finally destroyed.
    unsafe { obj.SetPrivateDataInterface(&BLOB_OWNER_GUID, Some(&owner)) }.is_ok()
}

struct LibraryState {
    /// Declared before `backing` so our COM `Release` always runs before dropping our `Arc`
    /// clone (and `BlobOwner` via `SetPrivateDataInterface` covers any internal driver `AddRef`).
    raw: ID3D12PipelineLibrary,
    /// Original immutable payload passed to `CreatePipelineLibrary`, retained so `get_data` can
    /// skip `ID3D12PipelineLibrary::Serialize` when no new pipelines have been stored.
    backing: Option<Arc<AlignedBlob>>,
    /// Monotonic count of pipelines stored via `StorePipeline`; shared with `RUNEDXE1` probes so
    /// callers skip dirtying and serializing on 100% cache hits.
    stored_count: Arc<AtomicU64>,
}

/// Corruption-safe DX12 pipeline library cache (`ID3D12PipelineLibrary`).
pub struct Dx12PipelineCache {
    device_key: types::DeviceKey,
    identity: PipelineCacheIdentity,
    /// Serializes `Load*Pipeline`, `StorePipeline`, `GetSerializedSize`, and `Serialize` because
    /// D3D12 requires caller synchronization when threads load the same PSO concurrently, and
    /// serializes `Serialize` against `StorePipeline`.
    ///
    /// Lock ordering: always acquired *after* `DX12_PSO_LOCK` when both are held; [`Self::get_data`]
    /// acquires only this mutex and never acquires `DX12_PSO_LOCK`.
    inner: Option<Mutex<LibraryState>>,
    /// Present while registered in `CACHE_EPOCHS` for `RUNEDXE1` miss tracking (`(cache_id, owner)`).
    registry: Option<(u64, Weak<AtomicU64>)>,
    /// Present only on lightweight `RUNEDXE1` epoch probe handles; holds no D3D12 resources.
    probe_epoch: Option<Weak<AtomicU64>>,
}

const _: () = {
    const fn assert_send_sync<T: Send + Sync>() {}
    assert_send_sync::<Dx12PipelineCache>();
};

impl fmt::Debug for Dx12PipelineCache {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Dx12PipelineCache")
            .field("valid", &self.is_valid())
            .finish()
    }
}

impl Drop for Dx12PipelineCache {
    fn drop(&mut self) {
        // Runs before `self.inner` drops; `unregister_epoch` releases `CACHE_EPOCHS` before any COM release.
        if let Some((cache_id, owner)) = self.registry.take() {
            unregister_epoch(self.device_key, cache_id, &owner);
        }
    }
}

impl Dx12PipelineCache {
    fn without_library(
        device_key: types::DeviceKey,
        identity: PipelineCacheIdentity,
        probe_epoch: Option<Weak<AtomicU64>>,
    ) -> Self {
        Self { device_key, identity, inner: None, registry: None, probe_epoch }
    }

    fn from_library(
        device_key: types::DeviceKey,
        identity: PipelineCacheIdentity,
        raw: ID3D12PipelineLibrary,
        backing: Option<Arc<AlignedBlob>>,
        label: types::Label<'_>,
        cache_id: u64,
    ) -> Self {
        set_debug_name(&raw, label);
        let stored_count = Arc::new(AtomicU64::new(0));
        let registry = if cache_id != 0 {
            let owner = Arc::downgrade(&stored_count);
            register_epoch(device_key, cache_id, Weak::clone(&owner));
            Some((cache_id, owner))
        } else {
            None
        };
        Self {
            device_key, identity, inner: Some(Mutex::new(LibraryState { raw, backing, stored_count })), registry, probe_epoch: None,
        }
    }

    /// Creates a pipeline library cache on `device`.
    ///
    /// Returns `(cache, rejected_initial_data)` where `rejected_initial_data` is `true` if
    /// `initial_data` was `Some` and could not be used (invalid header, adapter/driver mismatch,
    /// corrupted payload, or missing `ID3D12PipelineLibrary` support). On rejection the cache
    /// falls back cleanly to an empty library when supported, or to an inert cache otherwise.
    pub(crate) fn new(
        device: &ID3D12Device,
        device_key: types::DeviceKey,
        identity: PipelineCacheIdentity,
        supports_pipeline_library: bool,
        initial_data: Option<&[u8]>,
        label: types::Label<'_>,
    ) -> (Self, bool) {
        if let Some(cache_id) = initial_data.and_then(parse_epoch_probe) {
            return (
                Self::without_library(
                    device_key,
                    identity,
                    lookup_epoch_counter(device_key, cache_id),
                ),
                false,
            );
        }
        let (debug_label, cache_id) = parse_epoch_label(label);
        if !supports_pipeline_library {
            return (Self::without_library(device_key, identity, None), initial_data.is_some());
        }
        let Ok(dev1) = device.cast::<ID3D12Device1>() else {
            return (Self::without_library(device_key, identity, None), initial_data.is_some());
        };
        let mut rejected = false;
        if let Some(bytes) = initial_data {
            if let Ok(payload) = decode_cache_blob(bytes, &identity) {
                let backing = Arc::new(AlignedBlob::from_slice(payload));
                // SAFETY: `dev1` is a live `ID3D12Device1`, `backing` is immutable and 16-byte
                // aligned on 64-bit, and stays alive for the lifetime of the returned library via
                // `attach_blob_owner` (or is dropped strictly after `raw` on failure).
                match unsafe {
                    dev1.CreatePipelineLibrary::<ID3D12PipelineLibrary>(backing.as_slice())
                } {
                    Ok(raw) => {
                        if attach_blob_owner(&raw, Arc::clone(&backing)) {
                            return (
                                Self::from_library(
                                    device_key,
                                    identity,
                                    raw,
                                    Some(backing),
                                    debug_label,
                                    cache_id,
                                ),
                                false,
                            );
                        }
                        // `raw` drops before `backing` here; fall back to an empty library.
                        rejected = true;
                    }
                    Err(hr) => {
                        if is_library_fatal_or_unsupported(hr) {
                            return (Self::without_library(device_key, identity, None), true);
                        }
                        // `D3D12_ERROR_DRIVER_VERSION_MISMATCH`, `D3D12_ERROR_ADAPTER_NOT_FOUND`,
                        // `E_INVALIDARG`, or corrupt payload: fall back to an empty library below.
                        rejected = true;
                    }
                }
            } else {
                rejected = true;
            }
        }
        // SAFETY: passing `&[]` forwards `(NULL, 0)` to `CreatePipelineLibrary`, creating an empty
        // library with no borrowed blob pointer.
        let cache = match unsafe { dev1.CreatePipelineLibrary::<ID3D12PipelineLibrary>(&[]) } {
            Ok(raw) => Self::from_library(device_key, identity, raw, None, debug_label, cache_id),
            Err(_) => Self::without_library(device_key, identity, None),
        };
        (cache, rejected)
    }

    #[cfg(test)]
    pub(crate) fn inert(device_key: types::DeviceKey, identity: PipelineCacheIdentity) -> Self {
        Self::without_library(device_key, identity, None)
    }

    /// Returns the owning DX12 device's unique key for same-device validation.
    #[inline]
    #[must_use]
    pub const fn device_key(&self) -> types::DeviceKey {
        self.device_key
    }

    /// Returns `true` when this cache wraps a live `ID3D12PipelineLibrary` or `RUNEDXE1` probe.
    #[inline]
    #[must_use]
    pub fn is_valid(&self) -> bool {
        self.inner.is_some() || self.probe_epoch.as_ref().is_some_and(|w| w.strong_count() > 0)
    }

    /// Attempts to load a cached graphics PSO named `name` matching `desc`.
    ///
    /// # Safety
    /// `name` must be NUL-terminated and every pointer inside `desc` must remain valid for the
    /// duration of the synchronous `LoadGraphicsPipeline` call.
    pub(crate) unsafe fn load_graphics(
        &self,
        name: &[u16; PSO_NAME_LEN],
        desc: &D3D12_GRAPHICS_PIPELINE_STATE_DESC,
    ) -> Option<ID3D12PipelineState> {
        let inner = self.inner.as_ref()?;
        let state = inner.lock().unwrap_or_else(|e| e.into_inner());
        // SAFETY: caller upholds `name` NUL-termination and `desc` pointer lifetimes; `state`
        // serializes access to `state.raw`.
        unsafe { state.raw.LoadGraphicsPipeline(name.as_ptr(), desc) }.ok()
    }

    /// Attempts to load a cached compute PSO named `name` matching `desc`.
    ///
    /// # Safety
    /// `name` must be NUL-terminated and every pointer inside `desc` must remain valid for the
    /// duration of the synchronous `LoadComputePipeline` call.
    pub(crate) unsafe fn load_compute(
        &self,
        name: &[u16; PSO_NAME_LEN],
        desc: &D3D12_COMPUTE_PIPELINE_STATE_DESC,
    ) -> Option<ID3D12PipelineState> {
        let inner = self.inner.as_ref()?;
        let state = inner.lock().unwrap_or_else(|e| e.into_inner());
        // SAFETY: caller upholds `name` NUL-termination and `desc` pointer lifetimes; `state`
        // serializes access to `state.raw`.
        unsafe { state.raw.LoadComputePipeline(name.as_ptr(), desc) }.ok()
    }

    /// Stores a newly compiled PSO under `name` (best-effort; duplicate-name `E_INVALIDARG` and
    /// driver/OOM errors are ignored).
    pub(crate) fn store(&self, name: &[u16; PSO_NAME_LEN], pso: &ID3D12PipelineState) {
        let Some(inner) = self.inner.as_ref() else {
            return;
        };
        let state = inner.lock().unwrap_or_else(|e| e.into_inner());
        // SAFETY: `format_pso_name` guarantees a trailing NUL in `name`, `pso` is a live pipeline
        // created on the same device, and `state` serializes mutation against loads and `Serialize`.
        if let Ok(()) = unsafe { state.raw.StorePipeline(name.as_ptr(), pso) } {
            state.stored_count.fetch_add(1, Ordering::AcqRel);
        }
    }

    /// Serializes the library wrapped in a `RUNEDXC1` envelope.
    ///
    /// - When loaded from disk with zero newly stored pipelines, returns the re-wrapped immutable
    ///   initial payload directly without calling `ID3D12PipelineLibrary::Serialize`.
    /// - When the library is live and empty (no initial payload and no stored pipelines, or
    ///   `GetSerializedSize() == 0`), returns `Some(Vec::new())` so callers such as `vulkan_cache`
    ///   record `SyncOutcome::Cleared` instead of retrying `SyncOutcome::Failed` on every flush.
    /// - Returns `None` when the cache is inert, exceeds [`MAX_PIPELINE_CACHE_BYTES`], or
    ///   serialization fails.
    #[must_use]
    pub fn get_data(&self) -> Option<Vec<u8>> {
        if let Some(counter) = &self.probe_epoch {
            return counter.upgrade().map(|c| c.load(Ordering::Acquire).to_le_bytes().to_vec());
        }
        let inner = self.inner.as_ref()?;
        let state = inner.lock().unwrap_or_else(|e| e.into_inner());
        if state.stored_count.load(Ordering::Acquire) == 0 {
            let Some(backing) = state.backing.as_ref() else {
                return Some(Vec::new());
            };
            return encode_cache_blob(&self.identity, backing.as_slice());
        }
        // SAFETY: `state.raw` is a live `ID3D12PipelineLibrary` serialized by `self.inner`.
        let size = unsafe { state.raw.GetSerializedSize() };
        if size == 0 {
            return Some(Vec::new());
        }
        if size > MAX_PIPELINE_CACHE_BYTES {
            return None;
        }
        let total = DX12_PIPELINE_CACHE_HEADER_LEN.checked_add(size)?;
        let mut out = Vec::<u8>::new();
        out.try_reserve_exact(total).ok()?;
        // SAFETY: `total` bytes are reserved (`size >= 1`), `state.raw` is locked by `self.inner`,
        // and `Serialize` writes `body[..size]` on success before hashing, copying `header`, and `set_len`.
        unsafe {
            let base = out.as_mut_ptr();
            let body = base.add(DX12_PIPELINE_CACHE_HEADER_LEN);
            if (state.raw.as_com().vtbl().Serialize)(state.raw.as_raw(), body.cast(), size).is_err() { return None; }
            let header = encode_header(&self.identity, std::slice::from_raw_parts(body.cast_const(), size))?;
            std::ptr::copy_nonoverlapping(header.as_ptr(), base, DX12_PIPELINE_CACHE_HEADER_LEN);
            out.set_len(total);
        }
        Some(out)
    }
}

/// Formats the first 128 bits of `digest` as a stack-allocated NUL-terminated UTF-16 name
/// (`"rune_<32-hex>"`).
#[must_use]
pub(crate) fn format_pso_name(digest: &[u8; 32]) -> [u16; PSO_NAME_LEN] {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = [0u16; PSO_NAME_LEN];
    out[0] = u16::from(b'r');
    out[1] = u16::from(b'u');
    out[2] = u16::from(b'n');
    out[3] = u16::from(b'e');
    out[4] = u16::from(b'_');
    for (i, &byte) in digest[..16].iter().enumerate() {
        out[5 + i * 2] = u16::from(HEX[(byte >> 4) as usize]);
        out[5 + i * 2 + 1] = u16::from(HEX[(byte & 0x0F) as usize]);
    }
    out[PSO_NAME_LEN - 1] = 0;
    out
}

#[inline]
fn hash_bytes(hasher: &mut rune_core::blake3::Hasher, bytes: &[u8]) {
    hasher.update(&(bytes.len() as u64).to_le_bytes());
    hasher.update(bytes);
}

#[inline]
fn hash_f32(hasher: &mut rune_core::blake3::Hasher, value: f32) {
    let bits = if value == 0.0 {
        0.0f32.to_bits()
    } else if value.is_nan() {
        f32::NAN.to_bits()
    } else {
        value.to_bits()
    };
    hasher.update(&bits.to_le_bytes());
}

#[inline]
fn hash_stencil_op(hasher: &mut rune_core::blake3::Hasher, face: &D3D12_DEPTH_STENCILOP_DESC) {
    hasher.update(&face.StencilFailOp.0.to_le_bytes());
    hasher.update(&face.StencilDepthFailOp.0.to_le_bytes());
    hasher.update(&face.StencilPassOp.0.to_le_bytes());
    hasher.update(&face.StencilFunc.0.to_le_bytes());
}

/// Computes a deterministic BLAKE3 digest over a canonical graphics PSO descriptor, serialized
/// root-signature hash, and resolved VS/PS bytecode.
///
/// # Safety
/// Every non-null `SemanticName` pointer inside `input_elements` must point to a valid
/// NUL-terminated C string.
pub(crate) unsafe fn hash_graphics_pso(
    root_signature_hash: &[u8; 32],
    vs_bytes: &[u8],
    fs_bytes: Option<&[u8]>,
    desc: &D3D12_GRAPHICS_PIPELINE_STATE_DESC,
    input_elements: &[D3D12_INPUT_ELEMENT_DESC],
) -> [u8; 32] {
    let mut h = rune_core::blake3::Hasher::new();
    h.update(b"dx12-gfx-pso-v1");
    h.update(root_signature_hash);
    hash_bytes(&mut h, vs_bytes);
    match fs_bytes {
        Some(ps) => {
            h.update(&[1]);
            hash_bytes(&mut h, ps);
        }
        None => {
            h.update(&[0]);
        }
    }
    h.update(&desc.BlendState.AlphaToCoverageEnable.to_le_bytes());
    h.update(&desc.BlendState.IndependentBlendEnable.to_le_bytes());
    for rt in &desc.BlendState.RenderTarget {
        h.update(&rt.BlendEnable.to_le_bytes());
        h.update(&rt.LogicOpEnable.to_le_bytes());
        h.update(&rt.SrcBlend.0.to_le_bytes());
        h.update(&rt.DestBlend.0.to_le_bytes());
        h.update(&rt.BlendOp.0.to_le_bytes());
        h.update(&rt.SrcBlendAlpha.0.to_le_bytes());
        h.update(&rt.DestBlendAlpha.0.to_le_bytes());
        h.update(&rt.BlendOpAlpha.0.to_le_bytes());
        h.update(&rt.LogicOp.0.to_le_bytes());
        h.update(&[rt.RenderTargetWriteMask]);
    }
    h.update(&desc.SampleMask.to_le_bytes());
    let rs = &desc.RasterizerState;
    h.update(&rs.FillMode.0.to_le_bytes());
    h.update(&rs.CullMode.0.to_le_bytes());
    h.update(&rs.FrontCounterClockwise.to_le_bytes());
    h.update(&rs.DepthBias.to_le_bytes());
    hash_f32(&mut h, rs.DepthBiasClamp);
    hash_f32(&mut h, rs.SlopeScaledDepthBias);
    h.update(&rs.DepthClipEnable.to_le_bytes());
    h.update(&rs.MultisampleEnable.to_le_bytes());
    h.update(&rs.AntialiasedLineEnable.to_le_bytes());
    h.update(&rs.ForcedSampleCount.to_le_bytes());
    h.update(&rs.ConservativeRaster.0.to_le_bytes());
    let ds = &desc.DepthStencilState;
    h.update(&ds.DepthEnable.to_le_bytes());
    h.update(&ds.DepthWriteMask.0.to_le_bytes());
    h.update(&ds.DepthFunc.0.to_le_bytes());
    h.update(&ds.StencilEnable.to_le_bytes());
    h.update(&[ds.StencilReadMask, ds.StencilWriteMask]);
    hash_stencil_op(&mut h, &ds.FrontFace);
    hash_stencil_op(&mut h, &ds.BackFace);
    h.update(&(input_elements.len() as u64).to_le_bytes());
    for elem in input_elements {
        let semantic = if elem.SemanticName.is_null() {
            &[][..]
        } else {
            // SAFETY: caller guarantees every non-null `SemanticName` is NUL-terminated.
            unsafe { CStr::from_ptr(elem.SemanticName.cast()) }.to_bytes()
        };
        hash_bytes(&mut h, semantic);
        h.update(&elem.SemanticIndex.to_le_bytes());
        h.update(&elem.Format.0.to_le_bytes());
        h.update(&elem.InputSlot.to_le_bytes());
        h.update(&elem.AlignedByteOffset.to_le_bytes());
        h.update(&elem.InputSlotClass.0.to_le_bytes());
        h.update(&elem.InstanceDataStepRate.to_le_bytes());
    }
    h.update(&desc.IBStripCutValue.0.to_le_bytes());
    h.update(&desc.PrimitiveTopologyType.0.to_le_bytes());
    h.update(&desc.NumRenderTargets.to_le_bytes());
    for fmt in &desc.RTVFormats {
        h.update(&fmt.0.to_le_bytes());
    }
    h.update(&desc.DSVFormat.0.to_le_bytes());
    h.update(&desc.SampleDesc.Count.to_le_bytes());
    h.update(&desc.SampleDesc.Quality.to_le_bytes());
    h.update(&desc.NodeMask.to_le_bytes());
    h.update(&desc.Flags.0.to_le_bytes());
    *h.finalize().as_bytes()
}

/// Computes a deterministic BLAKE3 digest over a canonical compute PSO descriptor, serialized
/// root-signature hash, and resolved CS bytecode.
#[must_use]
pub(crate) fn hash_compute_pso(
    root_signature_hash: &[u8; 32],
    cs_bytes: &[u8],
    desc: &D3D12_COMPUTE_PIPELINE_STATE_DESC,
) -> [u8; 32] {
    let mut h = rune_core::blake3::Hasher::new();
    h.update(b"dx12-cmp-pso-v1");
    h.update(root_signature_hash);
    hash_bytes(&mut h, cs_bytes);
    h.update(&desc.NodeMask.to_le_bytes());
    h.update(&desc.Flags.0.to_le_bytes());
    *h.finalize().as_bytes()
}

#[cfg(test)]
#[path = "cache_tests.rs"]
mod tests;
