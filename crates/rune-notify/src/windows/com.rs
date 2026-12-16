//! COM servers (`IClassFactory`, `INotificationActivationCallback`, agile `TypedEventHandler`),
//! free-threaded marshaler aggregation, and shared POD/string helpers for Windows notifications.

#![allow(non_snake_case)]

use core::ffi::c_void;
use core::mem::{offset_of, size_of};
use core::ptr;
use core::sync::atomic::{AtomicPtr, AtomicU32, Ordering};
use std::sync::Mutex;
use std::sync::mpsc::Sender;

use rune_core::com::winrt::TypedEventHandlerVtbl;
use rune_core::com::{
    ComInterface, ComPtr, ComResult, ComServer, Guid, HResult, IUnknown, IUnknownVtbl,
    base_from_slot, ffi_guard, iunknown_vtbl_for_slot,
};
use windows_sys::Win32::System::Com::CoCreateFreeThreadedMarshaler;
use windows_sys::core::{BOOL, PCWSTR};

use crate::Click;

/// `IAgileObject` marker IID signaling STA/MTA free-threaded agility.
const IID_IAGILE_OBJECT: Guid = Guid::from_u128(0x94ea2b94_e9cc_49e0_c0ff_ee64ca8f5b90);
/// `IMarshal` IID delegated to the lazily aggregated free-threaded marshaler.
const IID_IMARSHAL: Guid = Guid::from_u128(0x00000003_0000_0000_c000_000000000046);
/// Parameterized `TypedEventHandler<ToastNotification, IInspectable>` IID (UUIDv5).
pub(super) const IID_TYPED_EVENT_HANDLER_TOAST_INSPECTABLE: Guid =
    Guid::from_u128(0xab54de2d_97d9_5528_b6ad_105afe156530);

/// `Windows.UI.Notifications.NotificationSetting` values.
#[repr(transparent)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct NotificationSetting(pub(crate) i32);

impl NotificationSetting {
    pub(crate) const ENABLED: Self = Self(0);
    pub(crate) const DISABLED_FOR_APPLICATION: Self = Self(1);
    pub(crate) const DISABLED_FOR_USER: Self = Self(2);
    pub(crate) const DISABLED_BY_GROUP_POLICY: Self = Self(3);
    pub(crate) const DISABLED_BY_MANIFEST: Self = Self(4);
}

/// `Windows.Foundation.DateTime` (100-ns intervals since 1601-01-01 UTC).
#[repr(C)]
#[derive(Clone, Copy, Default)]
pub(super) struct DateTime {
    pub(super) universal_time: i64,
}

/// `NOTIFICATION_USER_INPUT_DATA` (`notificationactivationcallback.h`).
#[repr(C)]
pub(super) struct NotificationUserInputData {
    pub(super) key: PCWSTR,
    pub(super) value: PCWSTR,
}

pub(super) type ActivateFn =
    fn(&Mutex<Option<Sender<Click>>>, PCWSTR, *const NotificationUserInputData, u32);

// ── Agile FTM aggregation helpers ─────────────────────────────────────────────────────────────────

/// # Safety
/// `Self` must satisfy [`ComServer`], be safe to invoke concurrently across apartments, and store
/// its lazily aggregated FTM inner `IUnknown` in `ftm_slot()` (initialized null, freed in `Drop`).
unsafe trait AgileComServer: ComServer {
    fn ftm_slot(&self) -> &AtomicPtr<c_void>;
}

fn drop_ftm(ftm: &mut AtomicPtr<c_void>, refs: &AtomicU32) {
    let raw = *ftm.get_mut();
    if !raw.is_null() {
        *ftm.get_mut() = ptr::null_mut();
        // Stabilize `refs` above 1 so a re-entrant AddRef/Release from the FTM cannot double-free.
        refs.store(1 << 30, Ordering::Relaxed);
        // SAFETY: `raw` is the owned non-delegating `IUnknown` returned by `CoCreateFreeThreadedMarshaler`.
        unsafe {
            let unk = &*(*raw.cast::<*const IUnknownVtbl>());
            (unk.Release)(raw);
        }
    }
}

unsafe fn query_ftm(
    outer: *mut c_void,
    slot: &AtomicPtr<c_void>,
    riid: *const Guid,
    ppv: *mut *mut c_void,
) -> HResult {
    let mut ftm = slot.load(Ordering::Acquire);
    if ftm.is_null() {
        let mut created = ptr::null_mut();
        // SAFETY: `outer` is the live canonical slot-0 controlling `IUnknown`.
        let hr = HResult(unsafe { CoCreateFreeThreadedMarshaler(outer, &mut created) });
        if hr.is_err() {
            return hr;
        }
        if created.is_null() {
            return HResult::E_OUTOFMEMORY;
        }
        match slot.compare_exchange(ptr::null_mut(), created, Ordering::AcqRel, Ordering::Acquire) {
            Ok(_) => ftm = created,
            Err(existing) => {
                // SAFETY: `created` lost the initialization race and is uniquely owned here.
                unsafe {
                    let unk = &*(*created.cast::<*const IUnknownVtbl>());
                    (unk.Release)(created);
                }
                ftm = existing;
            }
        }
    }
    // SAFETY: `ftm` is the cached non-delegating FTM `IUnknown`; its QI delegates `AddRef` to `outer` once.
    unsafe {
        let unk = &*(*ftm.cast::<*const IUnknownVtbl>());
        (unk.QueryInterface)(ftm, riid, ppv)
    }
}

const fn agile_iunknown_vtbl<T: AgileComServer>() -> IUnknownVtbl {
    let base_vtbl = iunknown_vtbl_for_slot::<T, 0>();
    unsafe extern "system" fn qi<T: AgileComServer>(
        this: *mut c_void,
        riid: *const Guid,
        ppv: *mut *mut c_void,
    ) -> HResult {
        if ppv.is_null() {
            return HResult::E_POINTER;
        }
        // SAFETY: `riid` is checked non-null before reading.
        if !this.is_null() && !riid.is_null() && unsafe { *riid } == IID_IMARSHAL {
            // SAFETY: `ppv` was checked non-null at entry; COM requires zeroing before delegation.
            unsafe { ppv.write(ptr::null_mut()) };
            return ffi_guard(|| {
                // SAFETY: `this` is a non-null slot-0 pointer inside a live `T`.
                let base = unsafe { base_from_slot::<T, 0>(this) };
                // SAFETY: `base` stays alive for the duration of this `QueryInterface` call.
                let slot = unsafe { (*base).ftm_slot() };
                // SAFETY: `base` is canonical slot 0; `riid` and `ppv` are non-null.
                unsafe { query_ftm(base.cast(), slot, riid, ppv) }.ok()
            });
        }
        // SAFETY: Delegates `IUnknown`, `IAgileObject`, server IIDs, and null checks.
        unsafe { (iunknown_vtbl_for_slot::<T, 0>().QueryInterface)(this, riid, ppv) }
    }
    IUnknownVtbl { QueryInterface: qi::<T>, ..base_vtbl }
}

/// Agile WinRT `TypedEventHandler` delegate supporting both `IAgileObject` and lazy FTM `IMarshal`.
#[repr(C)]
pub(super) struct AgileTypedEventHandler<F> {
    vtbl: *const TypedEventHandlerVtbl,
    refs: AtomicU32,
    ftm: AtomicPtr<c_void>,
    handler_iid: Guid,
    f: F,
}

impl<F> Drop for AgileTypedEventHandler<F> {
    fn drop(&mut self) {
        drop_ftm(&mut self.ftm, &self.refs);
    }
}

// SAFETY: `#[repr(C)]` with single vtable pointer at slot 0, allocated via `Box::into_raw`.
unsafe impl<F: Fn(*mut c_void, *mut c_void) -> ComResult<()> + Send + Sync + 'static> ComServer
    for AgileTypedEventHandler<F>
{
    fn ref_count(&self) -> &AtomicU32 {
        &self.refs
    }
    unsafe fn query_interface(this: *mut Self, iid: &Guid) -> Option<*mut c_void> {
        // SAFETY: `this` is a live `AgileTypedEventHandler<F>`.
        let handler_iid = unsafe { (*this).handler_iid };
        (*iid == handler_iid || *iid == IID_IAGILE_OBJECT).then(|| this.cast())
    }
}

// SAFETY: `F: Send + Sync + 'static` and `ftm` is initialized to null and released in `Drop`.
unsafe impl<F: Fn(*mut c_void, *mut c_void) -> ComResult<()> + Send + Sync + 'static> AgileComServer
    for AgileTypedEventHandler<F>
{
    fn ftm_slot(&self) -> &AtomicPtr<c_void> {
        &self.ftm
    }
}

impl<F: Fn(*mut c_void, *mut c_void) -> ComResult<()> + Send + Sync + 'static>
    AgileTypedEventHandler<F>
{
    const VTBL: TypedEventHandlerVtbl =
        TypedEventHandlerVtbl { base: agile_iunknown_vtbl::<Self>(), Invoke: Self::invoke };

    unsafe extern "system" fn invoke(
        this: *mut c_void,
        sender: *mut c_void,
        args: *mut c_void,
    ) -> HResult {
        if this.is_null() {
            return HResult::E_POINTER;
        }
        ffi_guard(|| {
            // SAFETY: `this` is slot 0 of a live `AgileTypedEventHandler<F>`.
            let base = unsafe { &*base_from_slot::<Self, 0>(this) };
            (base.f)(sender, args)
        })
    }

    /// # Safety
    /// `handler_iid` must be the exact IID of a 4-slot WinRT `TypedEventHandler` delegate.
    pub(super) unsafe fn create(handler_iid: Guid, f: F) -> ComPtr<IUnknown> {
        let raw = Box::into_raw(Box::new(Self {
            vtbl: &Self::VTBL,
            refs: AtomicU32::new(1),
            ftm: AtomicPtr::new(ptr::null_mut()),
            handler_iid,
            f,
        }))
        .cast::<c_void>();
        // SAFETY: Non-null `Box::into_raw` starting with `IUnknownVtbl` and refcount 1.
        unsafe { ComPtr::from_raw(raw).unwrap_unchecked() }
    }
}

// ── Win32 COM: IClassFactory & INotificationActivationCallback ────────────────────────────────────

#[repr(C)]
pub(super) struct IClassFactoryVtbl {
    pub base: IUnknownVtbl,
    pub CreateInstance: unsafe extern "system" fn(
        *mut c_void,
        *mut c_void,
        *const Guid,
        *mut *mut c_void,
    ) -> HResult,
    pub LockServer: unsafe extern "system" fn(*mut c_void, BOOL) -> HResult,
}

pub(super) struct IClassFactory;
// SAFETY: Matches `IClassFactory` (5 slots) in `unknwn.h`.
unsafe impl ComInterface for IClassFactory {
    type Vtbl = IClassFactoryVtbl;
    const IID: Guid = Guid::from_u128(0x00000001_0000_0000_c000_000000000046);
}

#[repr(C)]
pub(super) struct INotificationActivationCallbackVtbl {
    pub base: IUnknownVtbl,
    pub Activate: unsafe extern "system" fn(
        *mut c_void,
        PCWSTR,
        PCWSTR,
        *const NotificationUserInputData,
        u32,
    ) -> HResult,
}

pub(super) struct INotificationActivationCallback;
// SAFETY: Matches `INotificationActivationCallback` (4 slots) in `notificationactivationcallback.h`.
unsafe impl ComInterface for INotificationActivationCallback {
    type Vtbl = INotificationActivationCallbackVtbl;
    const IID: Guid = Guid::from_u128(0x53e31837_6600_4a81_9395_75cffe746f94);
}

#[repr(C)]
pub(super) struct ActivatorFactory {
    vtbl: *const IClassFactoryVtbl,
    refs: AtomicU32,
    ftm: AtomicPtr<c_void>,
    once: Mutex<Option<Sender<Click>>>,
    on_activate: ActivateFn,
}

impl Drop for ActivatorFactory {
    fn drop(&mut self) {
        drop_ftm(&mut self.ftm, &self.refs);
    }
}

// SAFETY: `#[repr(C)]` with slot-0 vtable pointer, heap-allocated with refcount 1.
unsafe impl ComServer for ActivatorFactory {
    fn ref_count(&self) -> &AtomicU32 {
        &self.refs
    }
    unsafe fn query_interface(this: *mut Self, iid: &Guid) -> Option<*mut c_void> {
        (*iid == IClassFactory::IID || *iid == IID_IAGILE_OBJECT).then(|| this.cast())
    }
}

// SAFETY: All fields are synchronized (`Atomic*`, `Mutex`, `fn`); `ftm` is released in `Drop`.
unsafe impl AgileComServer for ActivatorFactory {
    fn ftm_slot(&self) -> &AtomicPtr<c_void> {
        &self.ftm
    }
}

impl ActivatorFactory {
    const VTBL: IClassFactoryVtbl = IClassFactoryVtbl {
        base: agile_iunknown_vtbl::<Self>(),
        CreateInstance: Self::create_instance,
        LockServer: Self::lock_server,
    };

    pub(super) fn create(once: Option<Sender<Click>>, on_activate: ActivateFn) -> ComPtr<IClassFactory> {
        let raw = Box::into_raw(Box::new(Self {
            vtbl: &Self::VTBL,
            refs: AtomicU32::new(1),
            ftm: AtomicPtr::new(ptr::null_mut()),
            once: Mutex::new(once),
            on_activate,
        }))
        .cast::<c_void>();
        // SAFETY: Non-null allocation starting with `IClassFactoryVtbl` and refcount 1.
        unsafe { ComPtr::from_raw(raw).unwrap_unchecked() }
    }

    unsafe extern "system" fn create_instance(
        this: *mut c_void,
        outer: *mut c_void,
        riid: *const Guid,
        out: *mut *mut c_void,
    ) -> HResult {
        if out.is_null() {
            return HResult::E_POINTER;
        }
        // SAFETY: `out` is non-null; COM requires zeroing `*out` before error return.
        unsafe { *out = ptr::null_mut() };
        if this.is_null() || riid.is_null() {
            return HResult::E_POINTER;
        }
        if !outer.is_null() {
            return HResult::CLASS_E_NOAGGREGATION;
        }
        ffi_guard(|| {
            // SAFETY: `this` is slot 0 of a live `ActivatorFactory`.
            let base = unsafe { &*base_from_slot::<Self, 0>(this) };
            let once = base.once.lock().unwrap_or_else(|e| e.into_inner()).clone();
            let cb = ActivatorCallback::create(once, base.on_activate);
            // SAFETY: `cb` is live and `riid`/`out` were checked non-null.
            unsafe { (cb.vtbl().base.QueryInterface)(cb.as_raw(), riid, out) }.ok()
        })
    }

    unsafe extern "system" fn lock_server(_this: *mut c_void, _lock: BOOL) -> HResult {
        HResult::S_OK
    }
}

#[repr(C)]
struct ActivatorCallback {
    vtbl: *const INotificationActivationCallbackVtbl,
    refs: AtomicU32,
    ftm: AtomicPtr<c_void>,
    once: Mutex<Option<Sender<Click>>>,
    on_activate: ActivateFn,
}

impl Drop for ActivatorCallback {
    fn drop(&mut self) {
        drop_ftm(&mut self.ftm, &self.refs);
    }
}

// SAFETY: `#[repr(C)]` with slot-0 vtable pointer, heap-allocated with refcount 1.
unsafe impl ComServer for ActivatorCallback {
    fn ref_count(&self) -> &AtomicU32 {
        &self.refs
    }
    unsafe fn query_interface(this: *mut Self, iid: &Guid) -> Option<*mut c_void> {
        (*iid == INotificationActivationCallback::IID || *iid == IID_IAGILE_OBJECT)
            .then(|| this.cast())
    }
}

// SAFETY: All fields are synchronized (`Atomic*`, `Mutex`, `fn`); `ftm` is released in `Drop`.
unsafe impl AgileComServer for ActivatorCallback {
    fn ftm_slot(&self) -> &AtomicPtr<c_void> {
        &self.ftm
    }
}

impl ActivatorCallback {
    const VTBL: INotificationActivationCallbackVtbl = INotificationActivationCallbackVtbl {
        base: agile_iunknown_vtbl::<Self>(),
        Activate: Self::activate,
    };

    fn create(
        once: Option<Sender<Click>>,
        on_activate: ActivateFn,
    ) -> ComPtr<INotificationActivationCallback> {
        let raw = Box::into_raw(Box::new(Self {
            vtbl: &Self::VTBL,
            refs: AtomicU32::new(1),
            ftm: AtomicPtr::new(ptr::null_mut()),
            once: Mutex::new(once),
            on_activate,
        }))
        .cast::<c_void>();
        // SAFETY: Non-null allocation starting with `INotificationActivationCallbackVtbl` and refcount 1.
        unsafe { ComPtr::from_raw(raw).unwrap_unchecked() }
    }

    unsafe extern "system" fn activate(
        this: *mut c_void,
        _app_user_model_id: PCWSTR,
        invoked_args: PCWSTR,
        data: *const NotificationUserInputData,
        count: u32,
    ) -> HResult {
        if this.is_null() {
            return HResult::E_POINTER;
        }
        ffi_guard(|| {
            // SAFETY: `this` is slot 0 of a live `ActivatorCallback`.
            let base = unsafe { &*base_from_slot::<Self, 0>(this) };
            (base.on_activate)(&base.once, invoked_args, data, count);
            Ok(())
        })
    }
}

pub(super) fn wide_nul(s: &str) -> Vec<u16> {
    s.encode_utf16().chain([0]).collect()
}

/// # Safety
/// If non-null, `ptr` must point to a NUL-terminated UTF-16 string readable for the call.
pub(super) unsafe fn pcwstr_to_string(ptr: PCWSTR) -> String {
    if ptr.is_null() {
        return String::new();
    }
    let mut len = 0usize;
    // SAFETY: Caller guarantees `ptr` is NUL-terminated UTF-16.
    unsafe {
        while *ptr.add(len) != 0 {
            len += 1;
        }
        String::from_utf16_lossy(core::slice::from_raw_parts(ptr, len))
    }
}

pub(super) fn parse_guid(s: &str) -> Option<Guid> {
    let s = s.trim_matches(|c| c == '{' || c == '}');
    let b = s.as_bytes();
    if !s.is_ascii()
        || b.len() != 36
        || !b.iter().enumerate().all(|(i, &c)| match i {
            8 | 13 | 18 | 23 => c == b'-',
            _ => c.is_ascii_hexdigit(),
        })
    {
        return None;
    }
    let d1 = u32::from_str_radix(&s[0..8], 16).ok()?;
    let d2 = u16::from_str_radix(&s[9..13], 16).ok()?;
    let d3 = u16::from_str_radix(&s[14..18], 16).ok()?;
    let mut d4 = [0u8; 8];
    d4[0] = u8::from_str_radix(&s[19..21], 16).ok()?;
    d4[1] = u8::from_str_radix(&s[21..23], 16).ok()?;
    for (i, slot) in d4[2..].iter_mut().enumerate() {
        let off = 24 + i * 2;
        *slot = u8::from_str_radix(&s[off..off + 2], 16).ok()?;
    }
    Some(Guid::from_values(d1, d2, d3, d4))
}

const _: () = {
    const P: usize = size_of::<usize>();
    assert!(size_of::<DateTime>() == 8);
    assert!(offset_of!(DateTime, universal_time) == 0);
    assert!(size_of::<NotificationUserInputData>() == 2 * P);
    assert!(offset_of!(NotificationUserInputData, key) == 0);
    assert!(offset_of!(NotificationUserInputData, value) == P);
    assert!(size_of::<IClassFactoryVtbl>() == 5 * P);
    assert!(offset_of!(IClassFactoryVtbl, CreateInstance) == 3 * P);
    assert!(size_of::<INotificationActivationCallbackVtbl>() == 4 * P);
    assert!(offset_of!(INotificationActivationCallbackVtbl, Activate) == 3 * P);
};

#[cfg(test)]
mod tests {
    use super::parse_guid;

    #[test]
    fn parse_guid_rejects_malformed_and_non_ascii_without_panicking() {
        assert!(parse_guid("{00000001-0000-0000-c000-000000000046}").is_some());
        assert!(parse_guid("00000001-0000-0000-C000-000000000046").is_some());
        assert_eq!(parse_guid("00000000-0000-0000-0é0-000000000000"), None);
        assert_eq!(parse_guid("+0000000-0000-0000-0000-000000000000"), None);
        assert_eq!(parse_guid("00000000_0000-0000-0000-000000000000"), None);
    }
}
