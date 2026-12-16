//! WinRT `combase.dll` activation and `HSTRING` / `HStringRef` helpers.

#![allow(unsafe_code)]

pub use super::server::{TypedEventHandlerCom, TypedEventHandlerVtbl};

use super::{ComInterface, ComPtr, ComResult, Guid, HResult, IInspectable, IUnknown};
use core::ffi::c_void;
use core::fmt;
use core::marker::PhantomData;
use core::mem::transmute;
use core::ptr;
use core::slice;
use std::sync::OnceLock;
use windows_sys::Win32::System::LibraryLoader::{
    GetProcAddress, LOAD_LIBRARY_SEARCH_SYSTEM32, LoadLibraryExW,
};

/// Single-threaded apartment flag for [`ro_initialize`].
pub const RO_INIT_SINGLETHREADED: i32 = 0;
/// Multi-threaded apartment flag for [`ro_initialize`].
pub const RO_INIT_MULTITHREADED: i32 = 1;

type FnRoInit = unsafe extern "system" fn(i32) -> HResult;
type FnRoUninit = unsafe extern "system" fn();
type FnRoActivate = unsafe extern "system" fn(*mut c_void, *mut *mut c_void) -> HResult;
type FnRoFactory = unsafe extern "system" fn(*mut c_void, *const Guid, *mut *mut c_void) -> HResult;
type FnWinCreateStr = unsafe extern "system" fn(*const u16, u32, *mut *mut c_void) -> HResult;
type FnWinCreateStrRef =
    unsafe extern "system" fn(*const u16, u32, *mut HStringHeader, *mut *mut c_void) -> HResult;
type FnWinDeleteStr = unsafe extern "system" fn(*mut c_void) -> HResult;
type FnWinGetStrBuf = unsafe extern "system" fn(*mut c_void, *mut u32) -> *const u16;

struct CombaseFns {
    ro_initialize: FnRoInit,
    ro_uninitialize: FnRoUninit,
    ro_activate_instance: FnRoActivate,
    ro_get_activation_factory: FnRoFactory,
    windows_create_string: FnWinCreateStr,
    windows_create_string_reference: FnWinCreateStrRef,
    windows_delete_string: FnWinDeleteStr,
    windows_get_string_raw_buffer: FnWinGetStrBuf,
}

fn combase() -> ComResult<&'static CombaseFns> {
    static FNS: OnceLock<Option<CombaseFns>> = OnceLock::new();
    FNS.get_or_init(|| {
        const DLL: &[u16] = &[
            b'c' as u16, b'o' as u16, b'm' as u16, b'b' as u16, b'a' as u16, b's' as u16,
            b'e' as u16, b'.' as u16, b'd' as u16, b'l' as u16, b'l' as u16, 0,
        ];
        // SAFETY: `DLL` is a NUL-terminated UTF-16 system DLL name loaded from System32.
        let module =
            unsafe { LoadLibraryExW(DLL.as_ptr(), ptr::null_mut(), LOAD_LIBRARY_SEARCH_SYSTEM32) };
        if module.is_null() {
            return None;
        }
        // SAFETY: Every symbol name matches an exact `combase.dll` WinRT export signature.
        unsafe {
            let p = |name: &[u8]| GetProcAddress(module, name.as_ptr());
            Some(CombaseFns {
                ro_initialize: transmute::<unsafe extern "system" fn() -> isize, FnRoInit>(
                    p(b"RoInitialize\0")?,
                ),
                ro_uninitialize: transmute::<unsafe extern "system" fn() -> isize, FnRoUninit>(
                    p(b"RoUninitialize\0")?,
                ),
                ro_activate_instance: transmute::<
                    unsafe extern "system" fn() -> isize,
                    FnRoActivate,
                >(p(b"RoActivateInstance\0")?),
                ro_get_activation_factory: transmute::<
                    unsafe extern "system" fn() -> isize,
                    FnRoFactory,
                >(p(b"RoGetActivationFactory\0")?),
                windows_create_string: transmute::<
                    unsafe extern "system" fn() -> isize,
                    FnWinCreateStr,
                >(p(b"WindowsCreateString\0")?),
                windows_create_string_reference: transmute::<
                    unsafe extern "system" fn() -> isize,
                    FnWinCreateStrRef,
                >(p(b"WindowsCreateStringReference\0")?),
                windows_delete_string: transmute::<
                    unsafe extern "system" fn() -> isize,
                    FnWinDeleteStr,
                >(p(b"WindowsDeleteString\0")?),
                windows_get_string_raw_buffer: transmute::<
                    unsafe extern "system" fn() -> isize,
                    FnWinGetStrBuf,
                >(p(b"WindowsGetStringRawBuffer\0")?),
            })
        }
    })
    .as_ref()
    .ok_or(HResult::E_NOTIMPL)
}

/// Thread-bound `!Send` / `!Sync` RAII guard returned by [`ro_initialize`].
///
/// Calls `RoUninitialize` strictly on `Drop` on the exact thread that initialized WinRT.
pub struct RoGuard {
    _not_send_sync: PhantomData<*mut ()>,
}

impl Drop for RoGuard {
    #[inline]
    fn drop(&mut self) {
        if let Ok(fns) = combase() {
            // SAFETY: `RoGuard` is `!Send` and `!Sync`, guaranteeing `RoUninitialize` runs on the
            // exact thread whose `RoInitialize` call succeeded.
            unsafe { (fns.ro_uninitialize)() };
        }
    }
}

/// Initializes the Windows Runtime on the current thread (`RO_INIT_SINGLETHREADED` /
/// `RO_INIT_MULTITHREADED`) and returns a `!Send` [`RoGuard`] that calls `RoUninitialize` on drop.
pub fn ro_initialize(init_type: i32) -> ComResult<RoGuard> {
    let fns = combase()?;
    // SAFETY: `RoInitialize` is a standard `combase.dll` entry point.
    unsafe { (fns.ro_initialize)(init_type) }.ok()?;
    Ok(RoGuard { _not_send_sync: PhantomData })
}

/// Opaque ABI-matching `HSTRING_HEADER` storage (24 bytes on 64-bit, 20 bytes on 32-bit).
#[repr(C)]
pub struct HStringHeader {
    #[cfg(target_pointer_width = "64")]
    _reserved: [*mut c_void; 3],
    #[cfg(not(target_pointer_width = "64"))]
    _reserved: [*mut c_void; 5],
}

impl Default for HStringHeader {
    #[inline]
    fn default() -> Self {
        Self {
            #[cfg(target_pointer_width = "64")]
            _reserved: [ptr::null_mut(); 3],
            #[cfg(not(target_pointer_width = "64"))]
            _reserved: [ptr::null_mut(); 5],
        }
    }
}

/// Stack-allocated zero-copy WinRT fast-pass `HSTRING` backed by a NUL-terminated UTF-16 slice.
pub struct HStringRef<'a> {
    wide_nul: &'a [u16],
    header: HStringHeader,
}

impl<'a> HStringRef<'a> {
    /// Validates a NUL-terminated UTF-16 slice for use as a fast-pass `HSTRING`.
    pub fn from_wide_nul(wide_nul: &'a [u16]) -> ComResult<Self> {
        if wide_nul.last().copied() != Some(0) {
            return Err(HResult::E_INVALIDARG);
        }
        u32::try_from(wide_nul.len() - 1).map_err(|_| HResult::E_INVALIDARG)?;
        Ok(Self {
            wide_nul,
            header: HStringHeader::default(),
        })
    }

    /// Initializes the in-place `HSTRING_HEADER` and returns a raw `HSTRING` valid for the borrow.
    pub fn as_raw(&mut self) -> ComResult<*mut c_void> {
        let len = (self.wide_nul.len() - 1) as u32;
        if len == 0 {
            return Ok(ptr::null_mut());
        }
        let fns = combase()?;
        let mut raw = ptr::null_mut();
        // SAFETY: `wide_nul` is NUL-terminated with `len` preceding code units and `self.header`
        // stays pinned at this address for the `&mut self` borrow.
        let hr = unsafe {
            (fns.windows_create_string_reference)(
                self.wide_nul.as_ptr(),
                len,
                &mut self.header,
                &mut raw,
            )
        };
        hr.ok()?;
        Ok(raw)
    }
}

/// Runs `f` with a stack-allocated fast-pass `HSTRING` (zero heap allocation up to 128 UTF-16 units).
pub fn with_hstring_ref<R>(s: &str, f: impl FnOnce(*mut c_void) -> ComResult<R>) -> ComResult<R> {
    const STACK_CAP: usize = 128;
    let mut stack = [0u16; STACK_CAP + 1];
    let mut len = 0usize;
    let mut overflow = false;
    for unit in s.encode_utf16() {
        if len < STACK_CAP {
            stack[len] = unit;
            len += 1;
        } else {
            overflow = true;
            break;
        }
    }
    if !overflow {
        stack[len] = 0;
        let mut href = HStringRef::from_wide_nul(&stack[..=len])?;
        let raw = href.as_raw()?;
        return f(raw);
    }
    let mut heap: Vec<u16> = s.encode_utf16().collect();
    heap.push(0);
    let mut href = HStringRef::from_wide_nul(&heap)?;
    let raw = href.as_raw()?;
    f(raw)
}

/// Owning RAII wrapper around a WinRT `HSTRING` (`WindowsCreateString` / `WindowsDeleteString`).
#[repr(transparent)]
pub struct HString(*mut c_void);

/// Alias for [`HString`].
pub type WinRtHString = HString;

// SAFETY: WinRT `HSTRING` buffers are immutable and thread-safe to read or delete on any thread.
unsafe impl Send for HString {}
// SAFETY: Shared references only read the immutable `HSTRING` buffer.
unsafe impl Sync for HString {}

impl HString {
    /// Allocates a new owned WinRT `HSTRING` from a UTF-8 string slice.
    pub fn new(s: &str) -> ComResult<Self> {
        if s.is_empty() {
            return Ok(Self(ptr::null_mut()));
        }
        let wide: Vec<u16> = s.encode_utf16().collect();
        Self::from_wide(&wide)
    }

    /// Allocates a new owned WinRT `HSTRING` from a UTF-16 slice.
    pub fn from_wide(wide: &[u16]) -> ComResult<Self> {
        if wide.is_empty() {
            return Ok(Self(ptr::null_mut()));
        }
        let len = u32::try_from(wide.len()).map_err(|_| HResult::E_INVALIDARG)?;
        let fns = combase()?;
        let mut raw = ptr::null_mut();
        // SAFETY: `wide.as_ptr()` holds `len` readable UTF-16 code units.
        let hr = unsafe { (fns.windows_create_string)(wide.as_ptr(), len, &mut raw) };
        hr.ok()?;
        Ok(Self(raw))
    }

    /// Adopts an owned raw `HSTRING` handle (null represents an empty string).
    ///
    /// # Safety
    /// If non-null, `raw` must be an owned WinRT `HSTRING` eligible for `WindowsDeleteString`.
    #[inline]
    pub unsafe fn from_raw(raw: *mut c_void) -> Self {
        Self(raw)
    }

    #[inline]
    pub fn as_raw(&self) -> *mut c_void {
        self.0
    }

    #[inline]
    pub fn into_raw(self) -> *mut c_void {
        let raw = self.0;
        core::mem::forget(self);
        raw
    }

    /// Returns the string contents as a UTF-16 slice.
    pub fn as_wide(&self) -> &[u16] {
        // SAFETY: `self.0` is an owned valid `HSTRING` alive for `&self`.
        unsafe { hstring_as_wide(self.0) }
    }

    #[inline]
    pub fn is_empty(&self) -> bool {
        self.as_wide().is_empty()
    }

    /// Decodes the `HSTRING` into a UTF-8 `String`.
    pub fn to_string_lossy(&self) -> String {
        String::from_utf16_lossy(self.as_wide())
    }
}

impl Default for HString {
    #[inline]
    fn default() -> Self {
        Self(ptr::null_mut())
    }
}

impl Drop for HString {
    #[inline]
    fn drop(&mut self) {
        if !self.0.is_null()
            && let Ok(fns) = combase()
        {
            // SAFETY: `self.0` is an owned non-null `HSTRING`.
            let _ = unsafe { (fns.windows_delete_string)(self.0) };
        }
    }
}

impl PartialEq for HString {
    fn eq(&self, other: &Self) -> bool {
        self.as_wide() == other.as_wide()
    }
}
impl Eq for HString {}

impl fmt::Display for HString {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.to_string_lossy())
    }
}

impl fmt::Debug for HString {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Debug::fmt(&self.to_string_lossy(), f)
    }
}

/// Reads the UTF-16 slice backing a borrowed raw `HSTRING` handle.
///
/// # Safety
/// If non-null, `raw` must be a valid `HSTRING` for lifetime `'a`.
pub unsafe fn hstring_as_wide<'a>(raw: *mut c_void) -> &'a [u16] {
    if raw.is_null() {
        return &[];
    }
    let Ok(fns) = combase() else {
        return &[];
    };
    let mut len = 0u32;
    // SAFETY: Caller guarantees `raw` is a valid `HSTRING` for `'a`.
    let ptr = unsafe { (fns.windows_get_string_raw_buffer)(raw, &mut len) };
    if ptr.is_null() || len == 0 {
        &[]
    } else {
        // SAFETY: `ptr` points to `len` initialized UTF-16 code units valid for `'a`.
        unsafe { slice::from_raw_parts(ptr, len as usize) }
    }
}

/// Activates a WinRT runtime class via `RoActivateInstance` and queries for interface `I`.
pub fn ro_activate_instance<I: ComInterface>(class_id: &str) -> ComResult<ComPtr<I>> {
    let fns = combase()?;
    with_hstring_ref(class_id, |hstr| {
        let mut raw = ptr::null_mut();
        // SAFETY: `hstr` is a valid `HSTRING` for the call; `raw` receives `IInspectable*`.
        let hr = unsafe { (fns.ro_activate_instance)(hstr, &mut raw) };
        hr.ok()?;
        // SAFETY: `RoActivateInstance` succeeded and transferred one owned `IInspectable` ref.
        let insp = unsafe { ComPtr::<IInspectable>::from_raw(raw) }.ok_or(HResult::E_NOINTERFACE)?;
        if I::IID == IInspectable::IID || I::IID == IUnknown::IID {
            // SAFETY: `I::IID` is `IInspectable` or `IUnknown`, both prefix-compatible with `insp`.
            return Ok(unsafe { ComPtr::from_raw(insp.into_raw()).unwrap_unchecked() });
        }
        insp.query_interface::<I>()
    })
}

/// Obtains a WinRT activation factory via `RoGetActivationFactory` for interface `I`.
pub fn ro_get_activation_factory<I: ComInterface>(class_id: &str) -> ComResult<ComPtr<I>> {
    let fns = combase()?;
    with_hstring_ref(class_id, |hstr| {
        let mut raw = ptr::null_mut();
        // SAFETY: `hstr` is a valid `HSTRING`, `I::IID` is valid, and `raw` receives the factory.
        let hr = unsafe { (fns.ro_get_activation_factory)(hstr, &I::IID, &mut raw) };
        hr.ok()?;
        // SAFETY: `RoGetActivationFactory` succeeded and transferred one owned reference to `raw`.
        unsafe { ComPtr::from_raw(raw) }.ok_or(HResult::E_NOINTERFACE)
    })
}