//! Shared Win32 OLE COM vtables (`IDataObject`, `IEnumFORMATETC`, `ISequentialStream`, `IStream`, `IStorage`).
//!
//! Reused across `rune-transfer` (drag-out) and `rune` (drop-target / clipboard streams).

#![allow(unsafe_code)]

use super::{ComInterface, Guid, HResult, IUnknownVtbl};
use core::ffi::c_void;
use core::mem::{offset_of, size_of};
use rune_win32::Win32::Foundation::FILETIME;
use rune_win32::Win32::System::Com::{FORMATETC, STATSTG, STGM, STGMEDIUM, STREAM_SEEK};
use rune_win32::core::{BOOL, PCWSTR};

/// 12-slot `IDataObject` vtable (`IUnknown` + 9 OLE data-transfer methods).
#[repr(C)]
#[allow(non_snake_case)]
pub struct IDataObjectVtbl {
    pub base: IUnknownVtbl,
    pub GetData: unsafe extern "system" fn(
        this: *mut c_void,
        pformatetcin: *const FORMATETC,
        pmedium: *mut STGMEDIUM,
    ) -> HResult,
    pub GetDataHere: unsafe extern "system" fn(
        this: *mut c_void,
        pformatetcin: *const FORMATETC,
        pmedium: *mut STGMEDIUM,
    ) -> HResult,
    pub QueryGetData:
        unsafe extern "system" fn(this: *mut c_void, pformatetc: *const FORMATETC) -> HResult,
    pub GetCanonicalFormatEtc: unsafe extern "system" fn(
        this: *mut c_void,
        pformatectin: *const FORMATETC,
        pformatetcout: *mut FORMATETC,
    ) -> HResult,
    pub SetData: unsafe extern "system" fn(
        this: *mut c_void,
        pformatetc: *const FORMATETC,
        pmedium: *const STGMEDIUM,
        frelease: BOOL,
    ) -> HResult,
    pub EnumFormatEtc: unsafe extern "system" fn(
        this: *mut c_void,
        dwdirection: u32,
        ppenumformatetc: *mut *mut c_void,
    ) -> HResult,
    pub DAdvise: unsafe extern "system" fn(
        this: *mut c_void,
        pformatetc: *const FORMATETC,
        advf: u32,
        padvsink: *mut c_void,
        pdwconnection: *mut u32,
    ) -> HResult,
    pub DUnadvise: unsafe extern "system" fn(this: *mut c_void, dwconnection: u32) -> HResult,
    pub EnumDAdvise: unsafe extern "system" fn(
        this: *mut c_void,
        ppenumadvise: *mut *mut c_void,
    ) -> HResult,
}

/// Marker type for `IDataObject`.
pub struct IDataObject;

// SAFETY: `IDataObjectVtbl` embeds `IUnknownVtbl` at offset 0 and matches `IID_IDataObject`.
unsafe impl ComInterface for IDataObject {
    type Vtbl = IDataObjectVtbl;
    const IID: Guid = Guid::from_u128(0x0000010e_0000_0000_c000_000000000046);
}

/// 7-slot `IEnumFORMATETC` vtable (`IUnknown` + 4 enumerator methods).
#[repr(C)]
#[allow(non_snake_case)]
pub struct IEnumFORMATETCVtbl {
    pub base: IUnknownVtbl,
    pub Next: unsafe extern "system" fn(
        this: *mut c_void,
        celt: u32,
        rgelt: *mut FORMATETC,
        pceltfetched: *mut u32,
    ) -> HResult,
    pub Skip: unsafe extern "system" fn(this: *mut c_void, celt: u32) -> HResult,
    pub Reset: unsafe extern "system" fn(this: *mut c_void) -> HResult,
    pub Clone:
        unsafe extern "system" fn(this: *mut c_void, ppenum: *mut *mut c_void) -> HResult,
}

/// Marker type for `IEnumFORMATETC`.
pub struct IEnumFORMATETC;

// SAFETY: `IEnumFORMATETCVtbl` embeds `IUnknownVtbl` at offset 0 and matches `IID_IEnumFORMATETC`.
unsafe impl ComInterface for IEnumFORMATETC {
    type Vtbl = IEnumFORMATETCVtbl;
    const IID: Guid = Guid::from_u128(0x00000103_0000_0000_c000_000000000046);
}

/// 5-slot `ISequentialStream` vtable (`IUnknown` + `Read`, `Write`).
#[repr(C)]
#[allow(non_snake_case)]
pub struct ISequentialStreamVtbl {
    pub base: IUnknownVtbl,
    pub Read: unsafe extern "system" fn(
        this: *mut c_void,
        pv: *mut c_void,
        cb: u32,
        pcbread: *mut u32,
    ) -> HResult,
    pub Write: unsafe extern "system" fn(
        this: *mut c_void,
        pv: *const c_void,
        cb: u32,
        pcbwritten: *mut u32,
    ) -> HResult,
}

/// Marker type for `ISequentialStream`.
pub struct ISequentialStream;

// SAFETY: `ISequentialStreamVtbl` embeds `IUnknownVtbl` at offset 0 and matches `IID_ISequentialStream`.
unsafe impl ComInterface for ISequentialStream {
    type Vtbl = ISequentialStreamVtbl;
    const IID: Guid = Guid::from_u128(0x0c733a30_2a1c_11ce_ade5_00aa0044773d);
}

/// 14-slot `IStream` vtable (`ISequentialStream` + 9 stream methods).
#[repr(C)]
#[allow(non_snake_case)]
pub struct IStreamVtbl {
    pub base: ISequentialStreamVtbl,
    pub Seek: unsafe extern "system" fn(
        this: *mut c_void,
        dlibmove: i64,
        dworigin: STREAM_SEEK,
        plibnewposition: *mut u64,
    ) -> HResult,
    pub SetSize: unsafe extern "system" fn(this: *mut c_void, libnewsize: u64) -> HResult,
    pub CopyTo: unsafe extern "system" fn(
        this: *mut c_void,
        pstm: *mut c_void,
        cb: u64,
        pcbread: *mut u64,
        pcbwritten: *mut u64,
    ) -> HResult,
    pub Commit: unsafe extern "system" fn(this: *mut c_void, grfcommitflags: u32) -> HResult,
    pub Revert: unsafe extern "system" fn(this: *mut c_void) -> HResult,
    pub LockRegion: unsafe extern "system" fn(
        this: *mut c_void,
        liboffset: u64,
        cb: u64,
        dwlocktype: u32,
    ) -> HResult,
    pub UnlockRegion: unsafe extern "system" fn(
        this: *mut c_void,
        liboffset: u64,
        cb: u64,
        dwlocktype: u32,
    ) -> HResult,
    pub Stat: unsafe extern "system" fn(
        this: *mut c_void,
        pstatstg: *mut STATSTG,
        grfstatflag: u32,
    ) -> HResult,
    pub Clone: unsafe extern "system" fn(this: *mut c_void, ppstm: *mut *mut c_void) -> HResult,
}

/// Marker type for `IStream`.
pub struct IStream;

// SAFETY: `IStreamVtbl` embeds `ISequentialStreamVtbl` (starting with `IUnknownVtbl`) at offset 0.
unsafe impl ComInterface for IStream {
    type Vtbl = IStreamVtbl;
    const IID: Guid = Guid::from_u128(0x0000000c_0000_0000_c000_000000000046);
}

/// 18-slot `IStorage` vtable (`IUnknown` + 15 structured-storage methods).
#[repr(C)]
#[allow(non_snake_case)]
pub struct IStorageVtbl {
    pub base: IUnknownVtbl,
    pub CreateStream: unsafe extern "system" fn(
        this: *mut c_void,
        pwcsname: PCWSTR,
        grfmode: STGM,
        reserved1: u32,
        reserved2: u32,
        ppstm: *mut *mut c_void,
    ) -> HResult,
    pub OpenStream: unsafe extern "system" fn(
        this: *mut c_void,
        pwcsname: PCWSTR,
        reserved1: *mut c_void,
        grfmode: STGM,
        reserved2: u32,
        ppstm: *mut *mut c_void,
    ) -> HResult,
    pub CreateStorage: unsafe extern "system" fn(
        this: *mut c_void,
        pwcsname: PCWSTR,
        grfmode: STGM,
        reserved1: u32,
        reserved2: u32,
        ppstg: *mut *mut c_void,
    ) -> HResult,
    pub OpenStorage: unsafe extern "system" fn(
        this: *mut c_void,
        pwcsname: PCWSTR,
        pstgpriority: *mut c_void,
        grfmode: STGM,
        snbexclude: *const *const u16,
        reserved: u32,
        ppstg: *mut *mut c_void,
    ) -> HResult,
    pub CopyTo: unsafe extern "system" fn(
        this: *mut c_void,
        ciidexclude: u32,
        rgiidexclude: *const Guid,
        snbexclude: *const *const u16,
        pstgdest: *mut c_void,
    ) -> HResult,
    pub MoveElementTo: unsafe extern "system" fn(
        this: *mut c_void,
        pwcsname: PCWSTR,
        pstgdest: *mut c_void,
        pwcsnewname: PCWSTR,
        grfflags: u32,
    ) -> HResult,
    pub Commit: unsafe extern "system" fn(this: *mut c_void, grfcommitflags: u32) -> HResult,
    pub Revert: unsafe extern "system" fn(this: *mut c_void) -> HResult,
    pub EnumElements: unsafe extern "system" fn(
        this: *mut c_void,
        reserved1: u32,
        reserved2: *mut c_void,
        reserved3: u32,
        ppenum: *mut *mut c_void,
    ) -> HResult,
    pub DestroyElement: unsafe extern "system" fn(this: *mut c_void, pwcsname: PCWSTR) -> HResult,
    pub RenameElement: unsafe extern "system" fn(
        this: *mut c_void,
        pwcsoldname: PCWSTR,
        pwcsnewname: PCWSTR,
    ) -> HResult,
    pub SetElementTimes: unsafe extern "system" fn(
        this: *mut c_void,
        pwcsname: PCWSTR,
        pctime: *const FILETIME,
        patime: *const FILETIME,
        pmtime: *const FILETIME,
    ) -> HResult,
    pub SetClass: unsafe extern "system" fn(this: *mut c_void, clsid: *const Guid) -> HResult,
    pub SetStateBits:
        unsafe extern "system" fn(this: *mut c_void, grfstatebits: u32, grfmask: u32) -> HResult,
    pub Stat: unsafe extern "system" fn(
        this: *mut c_void,
        pstatstg: *mut STATSTG,
        grfstatflag: u32,
    ) -> HResult,
}

/// Marker type for `IStorage`.
pub struct IStorage;

// SAFETY: `IStorageVtbl` embeds `IUnknownVtbl` at offset 0 and matches `IID_IStorage` (`objidl.h`).
unsafe impl ComInterface for IStorage {
    type Vtbl = IStorageVtbl;
    const IID: Guid = Guid::from_u128(0x0000000b_0000_0000_c000_000000000046);
}

const _: () = {
    assert!(size_of::<IDataObjectVtbl>() == 12 * size_of::<usize>());
    assert!(size_of::<IEnumFORMATETCVtbl>() == 7 * size_of::<usize>());
    assert!(size_of::<ISequentialStreamVtbl>() == 5 * size_of::<usize>());
    assert!(size_of::<IStreamVtbl>() == 14 * size_of::<usize>());
    assert!(size_of::<IStorageVtbl>() == 18 * size_of::<usize>());
    assert!(offset_of!(IStorageVtbl, CreateStream) == 3 * size_of::<usize>());
    assert!(offset_of!(IStorageVtbl, OpenStream) == 4 * size_of::<usize>());
    assert!(offset_of!(IStorageVtbl, CreateStorage) == 5 * size_of::<usize>());
    assert!(offset_of!(IStorageVtbl, OpenStorage) == 6 * size_of::<usize>());
    assert!(offset_of!(IStorageVtbl, CopyTo) == 7 * size_of::<usize>());
    assert!(offset_of!(IStorageVtbl, Commit) == 9 * size_of::<usize>());
    assert!(offset_of!(IStorageVtbl, Stat) == 17 * size_of::<usize>());
};