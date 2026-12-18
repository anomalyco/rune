//! First-party Windows DirectX COM vtables and `#[repr(C)]` ABI types (`DXGI`, `D3D12`,
//! `D3D11`, `DirectComposition`) built directly over `rune_core::com` and `rune-win32`.
//!
//! Shared across `rune-gpu`, `rune-media`, `rune`, and examples so DirectX interop pays zero
//! `windows` / `windows-core` / `syn` compile cost while locking every vtable slot and
//! MSVC x64 ABI quirk (hidden UDT out-pointers and reversed C++ overloads) at compile time.

#![allow(
    unsafe_code,
    non_snake_case,
    non_camel_case_types,
    clippy::missing_safety_doc,
    clippy::too_many_arguments,
    clippy::undocumented_unsafe_blocks,
    clippy::upper_case_acronyms
)]

use core::ffi::c_void;
use core::mem::{offset_of, size_of};
use core::ptr;
use std::sync::OnceLock;

use crate::system_dll;

use rune_win32::Win32::Foundation::{FreeLibrary, HMODULE};
use rune_win32::Win32::System::LibraryLoader::{LOAD_LIBRARY_SEARCH_SYSTEM32, LoadLibraryExW};

pub use rune_core::com::{
    ComInterface, ComPtr, ComResult, FreeThreaded, Guid, HResult, IUnknown, IUnknownVtbl,
};

/// Transparent COM interface wrapper with zero-overhead raw-pointer interop and `QueryInterface`.
///
/// # Safety
/// Implementors must be `#[repr(transparent)]` over `ComPtr<Self>`.
pub unsafe trait DxWrapper: ComInterface + Sized {
    fn from_com(ptr: ComPtr<Self>) -> Self;
    fn as_com(&self) -> &ComPtr<Self>;
    fn into_com(self) -> ComPtr<Self>;

    #[inline]
    fn as_raw(&self) -> *mut c_void {
        self.as_com().as_raw()
    }

    #[inline]
    fn into_raw(self) -> *mut c_void {
        self.into_com().into_raw()
    }

    /// # Safety
    /// `raw` must be a non-null, owned COM interface pointer matching `Self::Vtbl`.
    #[inline]
    unsafe fn from_raw(raw: *mut c_void) -> Self {
        // SAFETY: Caller guarantees non-null owned COM pointer matching `Self::Vtbl`.
        Self::from_com(unsafe { ComPtr::from_raw(raw).expect("non-null COM interface pointer") })
    }

    /// # Safety
    /// If non-null, `raw` must be an owned COM interface pointer matching `Self::Vtbl`.
    #[inline]
    unsafe fn from_raw_opt(raw: *mut c_void) -> Option<Self> {
        // SAFETY: Caller guarantees `raw` is either null or a valid owned COM pointer.
        unsafe { ComPtr::from_raw(raw) }.map(Self::from_com)
    }

    /// Borrows a raw non-owning COM pointer slot without calling `AddRef` or `Release`.
    ///
    /// # Safety
    /// If `*raw` is non-null, it must remain a valid `Self` interface pointer for the borrow.
    #[inline]
    unsafe fn from_raw_borrowed(raw: &*mut c_void) -> Option<&Self> {
        if raw.is_null() {
            None
        } else {
            // SAFETY: `Self` is `#[repr(transparent)]` over `ComPtr<Self>` over `NonNull`.
            Some(unsafe { &*(raw as *const *mut c_void).cast::<Self>() })
        }
    }

    #[inline]
    fn cast<J: DxWrapper>(&self) -> ComResult<J> {
        self.as_com().query_interface::<J>().map(J::from_com)
    }
}

/// Owning COM pointer wrapper that marks an exclusively owned or externally serialized interface
/// `Send` while intentionally remaining `!Sync`.
///
/// # Safety
/// Callers constructing `SendCom<I>` must ensure the underlying COM interface permits moving and
/// dropping across threads under exclusive ownership or external serialization (for example,
/// `ID3D12CommandAllocator` / `ID3D12GraphicsCommandList` per the D3D12 threading model, or an
/// `ID3D11DeviceContext*` guarded by a `Mutex`), and is never accessed concurrently from multiple
/// threads through aliased pointers.
#[repr(transparent)]
#[derive(Debug)]
pub struct SendCom<I: ComInterface>(ComPtr<I>);

// SAFETY: Construction requires the caller to uphold exclusive ownership or external serialization;
// `SendCom<I>` is intentionally NOT `Sync`.
unsafe impl<I: ComInterface> Send for SendCom<I> {}

impl<I: ComInterface> SendCom<I> {
    /// Wraps a `ComPtr<I>` as `Send` (not `Sync`).
    ///
    /// # Safety
    /// Caller must uphold the exclusive-ownership / external-serialization contract of `SendCom`.
    #[inline]
    pub unsafe fn new(ptr: ComPtr<I>) -> Self {
        Self(ptr)
    }

    #[inline]
    pub fn into_inner(self) -> ComPtr<I> {
        self.0
    }

    #[inline]
    pub fn as_com(&self) -> &ComPtr<I> {
        &self.0
    }
}

impl<I: DxWrapper> SendCom<I> {
    /// Wraps a transparent `DxWrapper` interface as `Send` (not `Sync`).
    ///
    /// # Safety
    /// Caller must uphold the exclusive-ownership / external-serialization contract of `SendCom`.
    #[inline]
    pub unsafe fn from_wrapper(wrapper: I) -> Self {
        Self(wrapper.into_com())
    }

    #[inline]
    pub fn as_wrapper(&self) -> &I {
        // SAFETY: Both `SendCom<I>` and `I` are `#[repr(transparent)]` over `ComPtr<I>`.
        unsafe { &*(&raw const self.0).cast::<I>() }
    }

    #[inline]
    pub fn into_wrapper(self) -> I {
        I::from_com(self.0)
    }

    /// Reinterprets a slice of `Option<SendCom<I>>` as `Option<I>` without cloning or adding refs.
    #[inline]
    pub fn as_option_slice(slice: &[Option<Self>]) -> &[Option<I>] {
        const {
            assert!(size_of::<Option<Self>>() == size_of::<Option<I>>());
            assert!(core::mem::align_of::<Option<Self>>() == core::mem::align_of::<Option<I>>());
        }
        // SAFETY: Both `SendCom<I>` and `I` are `#[repr(transparent)]` over `ComPtr<I>` (`NonNull`).
        unsafe { core::slice::from_raw_parts(slice.as_ptr().cast::<Option<I>>(), slice.len()) }
    }
}

impl<I: DxWrapper> core::ops::Deref for SendCom<I> {
    type Target = I;

    #[inline]
    fn deref(&self) -> &I {
        self.as_wrapper()
    }
}

/// Converts a COM interface reference or `Option<&T>` into a nullable raw `*mut c_void` argument.
pub trait ComArg {
    fn as_com_ptr(&self) -> *mut c_void;
}

impl<T: DxWrapper> ComArg for &T {
    #[inline]
    fn as_com_ptr(&self) -> *mut c_void {
        (*self).as_raw()
    }
}

impl<T: DxWrapper> ComArg for Option<&T> {
    #[inline]
    fn as_com_ptr(&self) -> *mut c_void {
        self.map_or(ptr::null_mut(), DxWrapper::as_raw)
    }
}

impl ComArg for *mut c_void {
    #[inline]
    fn as_com_ptr(&self) -> *mut c_void {
        *self
    }
}

/// Formats an `HResult` as a human-readable Win32 error message (falling back to hex code).
#[cold]
#[inline(never)]
pub fn hr_message(hr: HResult) -> String {
    hr.message().unwrap_or_else(|| format!("0x{:08X}", hr.0 as u32))
}

/// Encodes a Rust `&str` as a NUL-terminated UTF-16 buffer for Win32 `PCWSTR` parameters.
pub fn wide_nul(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(core::iter::once(0)).collect()
}

/// Returns `true` if a Win32 `HANDLE` is null or `INVALID_HANDLE_VALUE`.
#[inline]
pub fn is_invalid_handle(handle: rune_win32::Win32::Foundation::HANDLE) -> bool {
    handle.is_null() || handle == rune_win32::Win32::Foundation::INVALID_HANDLE_VALUE
}

static SYSTEM_DLLS: OnceLock<system_dll::SystemDllCache> = OnceLock::new();

/// Loads a Windows system DLL from System32 only, never from the application directory or CWD,
/// caching successful `HMODULE` handles process-wide by ASCII-lowercased filename.
///
/// Rejects empty names or names containing path separators, drive prefixes, or embedded NULs.
/// Returned handles stay loaded for the process's lifetime; callers must not call `FreeLibrary`
/// on them.
pub fn load_system_dll(name: &str) -> Option<HMODULE> {
    let cache = SYSTEM_DLLS.get_or_init(system_dll::SystemDllCache::new);
    let raw = cache.get_or_load(
        name,
        |dll| {
            let wide = wide_nul(dll);
            // SAFETY: `wide` is NUL-terminated and `LOAD_LIBRARY_SEARCH_SYSTEM32` restricts the
            // search path to System32.
            let h = unsafe {
                LoadLibraryExW(wide.as_ptr(), ptr::null_mut(), LOAD_LIBRARY_SEARCH_SYSTEM32)
            };
            (!h.is_null()).then(|| h.addr())
        },
        |dup| {
            // SAFETY: `dup` is a redundant `HMODULE` reference from a racing `LoadLibraryExW`
            // above; freeing it outside the cache mutex keeps one process-wide loader reference.
            // `HMODULE` is an opaque OS loader handle never dereferenced by Rust.
            unsafe {
                FreeLibrary(ptr::without_provenance_mut(dup));
            }
        },
    )?;
    Some(ptr::without_provenance_mut(raw))
}

/// Defines a `#[repr(transparent)]` Win32 enum wrapper with `Default`, `Copy`, `Eq`, `Debug`.
macro_rules! dx_enum {
    ($(#[$meta:meta])* $vis:vis struct $name:ident(pub $ty:ty);) => {
        $(#[$meta])*
        #[repr(transparent)]
        #[derive(Clone, Copy, Default, Debug, PartialEq, Eq, Hash)]
        $vis struct $name(pub $ty);
    };
}

/// Defines a `#[repr(transparent)]` Win32 bitflags wrapper supporting `|`, `&`, `|=`, `&=`.
macro_rules! dx_flags {
    ($(#[$meta:meta])* $vis:vis struct $name:ident(pub $ty:ty);) => {
        $(#[$meta])*
        #[repr(transparent)]
        #[derive(Clone, Copy, Default, Debug, PartialEq, Eq, Hash)]
        $vis struct $name(pub $ty);

        impl core::ops::BitOr for $name {
            type Output = Self;
            #[inline]
            fn bitor(self, rhs: Self) -> Self { Self(self.0 | rhs.0) }
        }
        impl core::ops::BitOrAssign for $name {
            #[inline]
            fn bitor_assign(&mut self, rhs: Self) { self.0 |= rhs.0; }
        }
        impl core::ops::BitAnd for $name {
            type Output = Self;
            #[inline]
            fn bitand(self, rhs: Self) -> Self { Self(self.0 & rhs.0) }
        }
        impl core::ops::BitAndAssign for $name {
            #[inline]
            fn bitand_assign(&mut self, rhs: Self) { self.0 &= rhs.0; }
        }
        impl $name {
            #[inline]
            pub const fn contains(self, other: Self) -> bool { (self.0 & other.0) == other.0 }
        }
    };
}

/// Defines a `#[repr(transparent)]` COM interface wrapper over `ComPtr<Self>`.
macro_rules! dx_interface {
    ($vis:vis struct $name:ident : FreeThreaded, vtbl = $vtbl:ty, iid = $iid:expr) => {
        dx_interface!($vis struct $name, vtbl = $vtbl, iid = $iid);
        // SAFETY: Direct3D / DXGI interfaces are free-threaded per Windows documentation.
        unsafe impl $crate::win_com::FreeThreaded for $name {}
    };
    ($vis:vis struct $name:ident, vtbl = $vtbl:ty, iid = $iid:expr) => {
        #[repr(transparent)]
        #[derive(Clone, Debug)]
        $vis struct $name(pub $crate::win_com::ComPtr<Self>);

        // SAFETY: `$vtbl` is `#[repr(C)]` with `IUnknownVtbl` at offset 0 and matches `$iid`.
        unsafe impl $crate::win_com::ComInterface for $name {
            type Vtbl = $vtbl;
            const IID: $crate::win_com::Guid = $crate::win_com::Guid::from_u128($iid);
        }

        // SAFETY: `$name` is `#[repr(transparent)]` over `ComPtr<Self>`.
        unsafe impl $crate::win_com::DxWrapper for $name {
            #[inline] fn from_com(ptr: $crate::win_com::ComPtr<Self>) -> Self { Self(ptr) }
            #[inline] fn as_com(&self) -> &$crate::win_com::ComPtr<Self> { &self.0 }
            #[inline] fn into_com(self) -> $crate::win_com::ComPtr<Self> { self.0 }
        }

        impl PartialEq for $name {
            #[inline] fn eq(&self, other: &Self) -> bool { self.0.ptr_eq(&other.0) }
        }
        impl Eq for $name {}

        impl $name {
            #[inline]
            #[allow(dead_code)]
            pub(crate) fn vtbl(&self) -> &$vtbl { self.0.vtbl() }
        }
    };
}



// ── Common Direct3D enums & ID3DBlob ──────────────────────────────────────────────────────────

dx_enum!(pub struct D3D_DRIVER_TYPE(pub i32););
pub const D3D_DRIVER_TYPE_UNKNOWN: D3D_DRIVER_TYPE = D3D_DRIVER_TYPE(0);
pub const D3D_DRIVER_TYPE_HARDWARE: D3D_DRIVER_TYPE = D3D_DRIVER_TYPE(1);
pub const D3D_DRIVER_TYPE_WARP: D3D_DRIVER_TYPE = D3D_DRIVER_TYPE(5);

dx_enum!(pub struct D3D_FEATURE_LEVEL(pub i32););
pub const D3D_FEATURE_LEVEL_11_0: D3D_FEATURE_LEVEL = D3D_FEATURE_LEVEL(0xb000);
pub const D3D_FEATURE_LEVEL_11_1: D3D_FEATURE_LEVEL = D3D_FEATURE_LEVEL(0xb100);
pub const D3D_FEATURE_LEVEL_12_0: D3D_FEATURE_LEVEL = D3D_FEATURE_LEVEL(0xc000);
pub const D3D_FEATURE_LEVEL_12_1: D3D_FEATURE_LEVEL = D3D_FEATURE_LEVEL(0xc100);

dx_enum!(pub struct D3D_PRIMITIVE_TOPOLOGY(pub i32););
pub const D3D_PRIMITIVE_TOPOLOGY_POINTLIST: D3D_PRIMITIVE_TOPOLOGY = D3D_PRIMITIVE_TOPOLOGY(1);
pub const D3D_PRIMITIVE_TOPOLOGY_LINELIST: D3D_PRIMITIVE_TOPOLOGY = D3D_PRIMITIVE_TOPOLOGY(2);
pub const D3D_PRIMITIVE_TOPOLOGY_LINESTRIP: D3D_PRIMITIVE_TOPOLOGY = D3D_PRIMITIVE_TOPOLOGY(3);
pub const D3D_PRIMITIVE_TOPOLOGY_TRIANGLELIST: D3D_PRIMITIVE_TOPOLOGY = D3D_PRIMITIVE_TOPOLOGY(4);
pub const D3D_PRIMITIVE_TOPOLOGY_TRIANGLESTRIP: D3D_PRIMITIVE_TOPOLOGY = D3D_PRIMITIVE_TOPOLOGY(5);

#[repr(C)]
pub struct ID3DBlobVtbl {
    pub base: IUnknownVtbl,
    pub GetBufferPointer: unsafe extern "system" fn(this: *mut c_void) -> *mut c_void,
    pub GetBufferSize: unsafe extern "system" fn(this: *mut c_void) -> usize,
}

const _: () = {
    assert!(size_of::<ID3DBlobVtbl>() == 5 * size_of::<usize>());
    assert!(offset_of!(ID3DBlobVtbl, GetBufferPointer) == 3 * size_of::<usize>());
    assert!(offset_of!(ID3DBlobVtbl, GetBufferSize) == 4 * size_of::<usize>());
};

dx_interface!(pub struct ID3DBlob : FreeThreaded, vtbl = ID3DBlobVtbl, iid = 0x8ba5fb08_5195_40e2_ac58_0d989c3a0102);

impl ID3DBlob {
    #[inline]
    pub unsafe fn GetBufferPointer(&self) -> *mut c_void {
        unsafe { (self.vtbl().GetBufferPointer)(self.as_raw()) }
    }

    #[inline]
    pub unsafe fn GetBufferSize(&self) -> usize {
        unsafe { (self.vtbl().GetBufferSize)(self.as_raw()) }
    }
}

dx_interface!(pub struct ComUnknown, vtbl = IUnknownVtbl, iid = 0x00000000_0000_0000_c000_000000000046);

pub mod d3d11;
pub mod d3d12;
pub mod dcomp;
pub mod dxgi;

pub use d3d11::*;
pub use d3d12::*;
pub use dcomp::*;
pub use dxgi::*;
