//! Reusable COM server helpers: multi-vtable slot recovery, FFI unwind guards, atomic
//! `IUnknown` vtable thunks, and generic WinRT `TypedEventHandlerCom<F>`.

#![allow(unsafe_code)]

use super::{ComInterface, ComPtr, ComResult, Guid, HResult, IUnknown, IUnknownVtbl};
use core::any::Any;
use core::ffi::c_void;
use core::ptr;
use core::sync::atomic::{AtomicU32, Ordering, fence};

const IID_IAGILE_OBJECT: Guid = Guid::from_u128(0x94ea2b94_e9cc_49e0_c0ff_ee64ca8f5b90);

/// Recovers the base `#[repr(C)]` COM server struct `T` from sub-vtable pointer `SLOT`
/// (`SLOT * size_of::<usize>()` bytes from offset 0).
///
/// # Safety
/// `this` must point to field `SLOT` of a live `#[repr(C)]` `T` whose first `SLOT + 1` fields are
/// pointer-sized vtable pointers.
#[inline]
pub unsafe fn base_from_slot<T, const SLOT: usize>(this: *mut c_void) -> *mut T {
    // SAFETY: Caller guarantees `this` points to the `SLOT`-th vtable pointer inside a live `T`.
    unsafe { this.cast::<*const c_void>().sub(SLOT).cast::<T>() }
}

/// Drops a caught panic payload without allowing a secondary panic in its `Drop` impl to escape
/// across an `extern "system"` FFI boundary.
#[cold]
fn drop_panic_payload(payload: Box<dyn Any + Send>) {
    if let Err(double_panic) =
        std::panic::catch_unwind(std::panic::AssertUnwindSafe(move || drop(payload)))
    {
        // A panic payload whose `Drop` panicked cannot be dropped safely; leak it instead of
        // unwinding across FFI.
        core::mem::forget(double_panic);
    }
}

#[inline]
fn catch_no_unwind<R>(on_panic: R, f: impl FnOnce() -> R) -> R {
    match std::panic::catch_unwind(std::panic::AssertUnwindSafe(f)) {
        Ok(val) => val,
        Err(payload) => {
            drop_panic_payload(payload);
            on_panic
        }
    }
}

#[inline]
fn checked_add_ref(refs: &AtomicU32) -> u32 {
    let mut cur = refs.load(Ordering::Relaxed);
    loop {
        let Some(next) = cur.checked_add(1) else {
            std::process::abort();
        };
        match refs.compare_exchange_weak(cur, next, Ordering::Relaxed, Ordering::Relaxed) {
            Ok(_) => return next,
            Err(observed) => cur = observed,
        }
    }
}

/// Runs a COM callback across an `extern "system"` boundary, converting panics to `E_UNEXPECTED`.
#[inline]
pub fn ffi_guard(f: impl FnOnce() -> ComResult<()>) -> HResult {
    ffi_guard_or(HResult::E_UNEXPECTED, f)
}

/// Runs a COM callback across an `extern "system"` boundary, converting panics to `on_panic`.
#[inline]
pub fn ffi_guard_or(on_panic: HResult, f: impl FnOnce() -> ComResult<()>) -> HResult {
    catch_no_unwind(on_panic, || match f() {
        Ok(()) => HResult::S_OK,
        Err(e) => e,
    })
}

/// Implemented by `#[repr(C)]` Rust COM server objects whose leading fields are vtable pointers.
///
/// # Safety
/// - `Self` must be `#[repr(C)]` with contiguous vtable pointer fields starting at byte offset 0.
/// - Live instances must be allocated via `Box::into_raw(Box::new(...))` with initial refcount `1`.
/// - `query_interface` must return a valid interface pointer inside `this` (without incrementing
///   the reference count); `IUnknown::IID` is answered with the canonical slot-0 pointer
///   automatically by [`iunknown_vtbl_for_slot`].
pub unsafe trait ComServer: Sized {
    fn ref_count(&self) -> &AtomicU32;

    /// Maps `iid` to a sub-vtable pointer within `this` (without calling `AddRef`).
    ///
    /// # Safety
    /// `this` is a valid non-null pointer to a live `Self`.
    unsafe fn query_interface(this: *mut Self, iid: &Guid) -> Option<*mut c_void>;
}

/// Builds an [`IUnknownVtbl`] for vtable slot `SLOT` of a [`ComServer`] implementation.
///
/// Guarantees the COM Identity Law (`QueryInterface(IID_IUnknown)` from any slot returns the
/// canonical slot-0 pointer), checked atomic refcounting, Acquire/Release destruction, and full
/// unwind containment across `extern "system"` boundaries.
pub const fn iunknown_vtbl_for_slot<T: ComServer, const SLOT: usize>() -> IUnknownVtbl {
    unsafe extern "system" fn qi<T: ComServer, const SLOT: usize>(
        this: *mut c_void,
        riid: *const Guid,
        ppv: *mut *mut c_void,
    ) -> HResult {
        if ppv.is_null() {
            return HResult::E_POINTER;
        }
        // SAFETY: `ppv` was checked non-null; COM requires zeroing `*ppv` before returning error.
        unsafe { *ppv = ptr::null_mut() };
        if this.is_null() || riid.is_null() {
            return HResult::E_POINTER;
        }
        ffi_guard(|| {
            // SAFETY: `this` is slot `SLOT` of a live `T`; `riid` is a valid `Guid` pointer.
            let base = unsafe { base_from_slot::<T, SLOT>(this) };
            // SAFETY: `riid` was checked non-null and points to caller's `Guid`.
            let iid = unsafe { *riid };
            let iface = if iid == IUnknown::IID {
                Some(base.cast::<c_void>())
            } else {
                // SAFETY: `base` is a valid live pointer to `T`.
                unsafe { T::query_interface(base, &iid) }
            };
            let Some(ptr) = iface else {
                return Err(HResult::E_NOINTERFACE);
            };
            // SAFETY: `base` is valid and `ppv` was checked non-null.
            unsafe {
                let _ = checked_add_ref((*base).ref_count());
                *ppv = ptr;
            }
            Ok(())
        })
    }

    unsafe extern "system" fn add_ref<T: ComServer, const SLOT: usize>(this: *mut c_void) -> u32 {
        if this.is_null() {
            return 0;
        }
        catch_no_unwind(0, || {
            // SAFETY: `this` is slot `SLOT` of a live `T`.
            let base = unsafe { base_from_slot::<T, SLOT>(this) };
            // SAFETY: `base` is valid for the duration of the call.
            checked_add_ref(unsafe { (*base).ref_count() })
        })
    }

    unsafe extern "system" fn release<T: ComServer, const SLOT: usize>(this: *mut c_void) -> u32 {
        if this.is_null() {
            return 0;
        }
        catch_no_unwind(0, || {
            // SAFETY: `this` is slot `SLOT` of a live `T`.
            let base = unsafe { base_from_slot::<T, SLOT>(this) };
            // SAFETY: `base` is live until this thread observes `prev == 1` and drops it.
            let prev = unsafe { (*base).ref_count().fetch_sub(1, Ordering::Release) };
            if prev == 1 {
                fence(Ordering::Acquire);
                // SAFETY: `prev == 1` with Acquire fence guarantees exclusive ownership of the Box.
                drop(unsafe { Box::from_raw(base) });
            }
            prev.saturating_sub(1)
        })
    }

    IUnknownVtbl {
        QueryInterface: qi::<T, SLOT>,
        AddRef: add_ref::<T, SLOT>,
        Release: release::<T, SLOT>,
    }
}

/// 4-slot vtable for WinRT `TypedEventHandler<TSender, TArgs>` delegates (`IUnknown` + `Invoke`).
#[repr(C)]
#[allow(non_snake_case)]
pub struct TypedEventHandlerVtbl {
    pub base: IUnknownVtbl,
    pub Invoke: unsafe extern "system" fn(
        this: *mut c_void,
        sender: *mut c_void,
        args: *mut c_void,
    ) -> HResult,
}

/// Generic COM/WinRT server wrapping a Rust closure as any parameterized `TypedEventHandler` IID.
#[repr(C)]
pub struct TypedEventHandlerCom<F> {
    vtbl: *const TypedEventHandlerVtbl,
    refs: AtomicU32,
    handler_iid: Guid,
    f: F,
}

// SAFETY: `TypedEventHandlerCom<F>` is `#[repr(C)]` with its single vtable pointer at slot 0,
// heap-allocated via `Box::into_raw` with initial refcount 1.
unsafe impl<F: Fn(*mut c_void, *mut c_void) -> ComResult<()> + Send + Sync + 'static> ComServer
    for TypedEventHandlerCom<F>
{
    fn ref_count(&self) -> &AtomicU32 {
        &self.refs
    }

    unsafe fn query_interface(this: *mut Self, iid: &Guid) -> Option<*mut c_void> {
        // SAFETY: `this` is a live `TypedEventHandlerCom<F>`.
        let handler_iid = unsafe { (*this).handler_iid };
        if *iid == handler_iid || *iid == IID_IAGILE_OBJECT {
            Some(this.cast::<c_void>())
        } else {
            None
        }
    }
}

impl<F: Fn(*mut c_void, *mut c_void) -> ComResult<()> + Send + Sync + 'static>
    TypedEventHandlerCom<F>
{
    const VTBL: TypedEventHandlerVtbl = TypedEventHandlerVtbl {
        base: iunknown_vtbl_for_slot::<Self, 0>(),
        Invoke: Self::invoke,
    };

    unsafe extern "system" fn invoke(
        this: *mut c_void,
        sender: *mut c_void,
        args: *mut c_void,
    ) -> HResult {
        if this.is_null() {
            return HResult::E_POINTER;
        }
        ffi_guard(|| {
            // SAFETY: `this` is slot 0 of a live `TypedEventHandlerCom<F>`.
            let base = unsafe { &*base_from_slot::<Self, 0>(this) };
            (base.f)(sender, args)
        })
    }

    /// Allocates a new `TypedEventHandler` COM server answering `handler_iid`, `IUnknown`, and
    /// `IAgileObject`, returning an owned `ComPtr<IUnknown>`.
    ///
    /// # Safety
    /// `handler_iid` must be the exact parameterized IID of a 4-slot WinRT
    /// `TypedEventHandler<TSender, TArgs>` delegate whose slot 3 ABI is
    /// `unsafe extern "system" fn(*mut c_void, *mut c_void, *mut c_void) -> HResult`. Passing an
    /// arbitrary interface IID (such as `IStream::IID`) causes `QueryInterface` to hand out a
    /// mismatched vtable and triggers UB on method dispatch.
    pub unsafe fn create(handler_iid: Guid, f: F) -> ComPtr<IUnknown> {
        let raw = Box::into_raw(Box::new(Self {
            vtbl: &Self::VTBL,
            refs: AtomicU32::new(1),
            handler_iid,
            f,
        }))
        .cast::<c_void>();
        // SAFETY: `raw` is a non-null `TypedEventHandlerCom<F>` starting with `IUnknownVtbl` and refcount 1.
        unsafe { ComPtr::from_raw(raw).unwrap_unchecked() }
    }
}