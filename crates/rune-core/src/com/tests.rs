#![allow(unsafe_code)]

use super::ole::{
    IDataObject, IDataObjectVtbl, IEnumFORMATETC, IEnumFORMATETCVtbl, ISequentialStream,
    ISequentialStreamVtbl, IStream, IStreamVtbl,
};
use super::types::{BStr, PropVariant, SafeArray, Variant};
use super::winrt::{
    HString, HStringRef, RO_INIT_MULTITHREADED, RoGuard, TypedEventHandlerCom,
    TypedEventHandlerVtbl, hstring_as_wide, ro_initialize, with_hstring_ref,
};
use super::{
    ComInterface, ComPtr, ComServer, FreeThreaded, Guid, HResult, IInspectable, IUnknown,
    IUnknownVtbl, base_from_slot, ffi_guard, ffi_guard_or, iunknown_vtbl_for_slot,
};
use core::ffi::c_void;
use core::mem::{align_of, offset_of, size_of};
use core::ptr;
use core::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::Arc;
use rune_win32::Win32::System::Com::CoTaskMemAlloc;
use rune_win32::Win32::System::Com::StructuredStorage::{CABSTR, PROPVARIANT};
use rune_win32::Win32::System::Variant::{
    VT_ARRAY, VT_BOOL, VT_BSTR, VT_BYREF, VT_CLSID, VT_EMPTY, VT_I4, VT_I8, VT_LPWSTR, VT_R8,
    VT_UNKNOWN, VT_VECTOR,
};
use rune_win32::core::BSTR;

#[test]
fn guid_layout_and_conversion() {
    assert_eq!(size_of::<Guid>(), size_of::<rune_win32::core::GUID>());
    assert_eq!(align_of::<Guid>(), align_of::<rune_win32::core::GUID>());

    let g1 = Guid::from_u128(0x0000010e_0000_0000_c000_000000000046);
    let g2 = Guid::from_values(0x0000010e, 0x0000, 0x0000, [0xc0, 0, 0, 0, 0, 0, 0, 0x46]);
    assert_eq!(g1, g2);
    assert_eq!(g1.to_u128(), 0x0000010e_0000_0000_c000_000000000046);
    assert_eq!(Guid::from_sys(g1.to_sys()), g1);
    assert_eq!(g1.to_string(), "{0000010e-0000-0000-c000-000000000046}");
    assert_eq!(IDataObject::IID, g1);
}

#[test]
fn hresult_helpers_and_from_win32() {
    assert!(HResult::S_OK.is_ok());
    assert!(!HResult::S_OK.is_err());
    assert!(HResult::S_FALSE.is_ok());
    assert_eq!(HResult::S_OK.ok(), Ok(()));
    assert_eq!(HResult::S_OK.ok_or(42), Ok(42));

    assert!(HResult::E_FAIL.is_err());
    assert!(!HResult::E_FAIL.is_ok());
    assert_eq!(HResult::E_FAIL.ok(), Err(HResult::E_FAIL));
    assert_eq!(HResult::E_FAIL.ok_or(42), Err(HResult::E_FAIL));

    assert_eq!(HResult::from_win32(0), HResult::S_OK);
    assert_eq!(HResult::from_win32(2).code(), 0x8007_0002_u32 as i32);
    assert_eq!(HResult::from_win32(5), HResult::E_ACCESSDENIED);
}

#[repr(C)]
#[allow(non_snake_case)]
struct IFooVtbl {
    base: IUnknownVtbl,
    GetTag: unsafe extern "system" fn(this: *mut c_void, out: *mut u32) -> HResult,
}

struct IFoo;

// SAFETY: `IFooVtbl` embeds `IUnknownVtbl` at offset 0.
unsafe impl ComInterface for IFoo {
    type Vtbl = IFooVtbl;
    const IID: Guid = Guid::from_u128(0x11111111_2222_3333_4444_555555555555);
}

#[repr(C)]
#[allow(non_snake_case)]
struct IBarVtbl {
    base: IUnknownVtbl,
    AddDelta: unsafe extern "system" fn(this: *mut c_void, delta: u32, out: *mut u32) -> HResult,
}

struct IBar;

// SAFETY: `IBarVtbl` embeds `IUnknownVtbl` at offset 0.
unsafe impl ComInterface for IBar {
    type Vtbl = IBarVtbl;
    const IID: Guid = Guid::from_u128(0x66666666_7777_8888_9999_aaaaaaaaaaaa);
}

#[repr(C)]
struct DualServer {
    vtbl_foo: *const IFooVtbl,
    vtbl_bar: *const IBarVtbl,
    refs: AtomicU32,
    tag: u32,
    dropped: Arc<AtomicBool>,
}

const _: () = assert!(offset_of!(DualServer, vtbl_bar) == size_of::<usize>());

// SAFETY: `DualServer` is `#[repr(C)]` with slot-0 `IFooVtbl` and slot-1 `IBarVtbl`, heap-boxed
// with refcount 1.
unsafe impl ComServer for DualServer {
    fn ref_count(&self) -> &AtomicU32 {
        &self.refs
    }

    unsafe fn query_interface(this: *mut Self, iid: &Guid) -> Option<*mut c_void> {
        if *iid == IFoo::IID {
            Some(this.cast::<c_void>())
        } else if *iid == IBar::IID {
            // SAFETY: `vtbl_bar` is field 1 at offset `size_of::<usize>()` inside `this`.
            Some(unsafe { (&raw mut (*this).vtbl_bar).cast::<c_void>() })
        } else {
            None
        }
    }
}

impl Drop for DualServer {
    fn drop(&mut self) {
        self.dropped.store(true, Ordering::SeqCst);
    }
}

impl DualServer {
    const FOO_VTBL: IFooVtbl = IFooVtbl {
        base: iunknown_vtbl_for_slot::<Self, 0>(),
        GetTag: Self::get_tag,
    };

    const BAR_VTBL: IBarVtbl = IBarVtbl {
        base: iunknown_vtbl_for_slot::<Self, 1>(),
        AddDelta: Self::add_delta,
    };

    unsafe extern "system" fn get_tag(this: *mut c_void, out: *mut u32) -> HResult {
        ffi_guard(|| {
            // SAFETY: `this` is slot 0 of a live `DualServer`; `out` is caller's output pointer.
            let base = unsafe { &*base_from_slot::<Self, 0>(this) };
            // SAFETY: `out` is a valid non-null pointer in this test.
            unsafe { *out = base.tag };
            Ok(())
        })
    }

    unsafe extern "system" fn add_delta(this: *mut c_void, delta: u32, out: *mut u32) -> HResult {
        ffi_guard(|| {
            // SAFETY: `this` is slot 1 of a live `DualServer`; `out` is caller's output pointer.
            let base = unsafe { &*base_from_slot::<Self, 1>(this) };
            // SAFETY: `out` is a valid non-null pointer in this test.
            unsafe { *out = base.tag + delta };
            Ok(())
        })
    }

    fn create(tag: u32, dropped: Arc<AtomicBool>) -> ComPtr<IFoo> {
        let raw = Box::into_raw(Box::new(Self {
            vtbl_foo: &Self::FOO_VTBL,
            vtbl_bar: &Self::BAR_VTBL,
            refs: AtomicU32::new(1),
            tag,
            dropped,
        }))
        .cast::<c_void>();
        // SAFETY: `raw` is a newly boxed `DualServer` with slot-0 `IFooVtbl` and refcount 1.
        unsafe { ComPtr::from_raw(raw).unwrap() }
    }
}

#[test]
fn com_ptr_refcount_qi_and_multi_vtable_identity() {
    let dropped = Arc::new(AtomicBool::new(false));
    let foo = DualServer::create(100, Arc::clone(&dropped));

    // Read base refcount via slot 0.
    // SAFETY: `foo.as_raw()` is slot 0 of a live `DualServer`.
    let refs = || unsafe { (*base_from_slot::<DualServer, 0>(foo.as_raw())).refs.load(Ordering::SeqCst) };
    assert_eq!(refs(), 1);

    let foo2 = foo.clone();
    assert_eq!(refs(), 2);
    drop(foo2);
    assert_eq!(refs(), 1);

    // Call slot-0 method.
    let mut tag = 0u32;
    // SAFETY: `foo` is a valid `IFoo` pointer and `tag` is writable.
    let hr = unsafe { (foo.vtbl().GetTag)(foo.as_raw(), &mut tag) };
    assert_eq!(hr, HResult::S_OK);
    assert_eq!(tag, 100);

    // QueryInterface to secondary slot 1 (`IBar`) and invoke method via `base_from_slot::<_, 1>`.
    let bar = foo.query_interface::<IBar>().expect("QI IBar");
    assert_eq!(refs(), 2);
    assert_ne!(bar.as_raw(), foo.as_raw());

    let mut sum = 0u32;
    // SAFETY: `bar` is a valid `IBar` pointer and `sum` is writable.
    let hr = unsafe { (bar.vtbl().AddDelta)(bar.as_raw(), 23, &mut sum) };
    assert_eq!(hr, HResult::S_OK);
    assert_eq!(sum, 123);

    // COM Identity Law: QI(IUnknown) from both slot 0 and slot 1 returns the exact same slot-0 pointer.
    let unk_from_foo = foo.query_interface::<IUnknown>().expect("QI IUnknown from slot 0");
    let unk_from_bar = bar.query_interface::<IUnknown>().expect("QI IUnknown from slot 1");
    assert!(unk_from_foo.ptr_eq(&unk_from_bar));
    assert_eq!(unk_from_foo.as_raw(), foo.as_raw());
    assert_eq!(refs(), 4);

    // Unsupported interface returns E_NOINTERFACE without changing refcount.
    assert_eq!(bar.query_interface::<IInspectable>().unwrap_err(), HResult::E_NOINTERFACE);
    assert_eq!(refs(), 4);

    drop(unk_from_foo);
    drop(unk_from_bar);
    drop(bar);
    assert_eq!(refs(), 1);
    assert!(!dropped.load(Ordering::SeqCst));

    drop(foo);
    assert!(dropped.load(Ordering::SeqCst));
}

#[test]
fn ffi_guard_converts_panic_to_e_unexpected() {
    assert_eq!(ffi_guard(|| Ok(())), HResult::S_OK);
    assert_eq!(
        ffi_guard(|| Err(HResult::E_INVALIDARG)),
        HResult::E_INVALIDARG
    );
    assert_eq!(
        ffi_guard(|| panic!("simulated panic across COM boundary")),
        HResult::E_UNEXPECTED
    );
    assert_eq!(
        ffi_guard_or(HResult::E_FAIL, || panic!("custom panic hr")),
        HResult::E_FAIL
    );
}

#[test]
fn bstr_round_trip() {
    let empty = BStr::new("").expect("empty bstr");
    assert!(empty.is_empty());
    assert_eq!(empty.len(), 0);
    assert_eq!(empty.to_string_lossy(), "");

    let sample = "Hello Rune — 日本語 🚀";
    let b = BStr::new(sample).expect("allocate bstr");
    assert!(!b.is_empty());
    assert_eq!(b.len(), sample.encode_utf16().count());
    assert_eq!(b.to_string_lossy(), sample);

    let try_cloned = b.try_clone().expect("try_clone");
    assert_eq!(try_cloned, b);
    assert_ne!(try_cloned.as_raw(), b.as_raw());
    assert!(BStr::default().try_clone().expect("empty try_clone").is_empty());

    let cloned = b.clone();
    assert_eq!(cloned, b);
    assert_ne!(cloned.as_raw(), b.as_raw());

    let raw = cloned.into_raw();
    // SAFETY: `raw` was produced by `BStr::into_raw` and is not aliased.
    let adopted = unsafe { BStr::from_raw(raw) };
    assert_eq!(adopted.to_string_lossy(), sample);
}

#[test]
fn variant_and_safe_array_refcounting() {
    assert_eq!(Variant::empty().vt(), VT_EMPTY);
    assert_eq!(Variant::from_i32(-7).vt(), VT_I4);
    assert_eq!(Variant::from_f64(3.25).vt(), VT_R8);
    assert_eq!(Variant::from_bool(true).vt(), VT_BOOL);
    assert_eq!(Variant::from_utf8("variant").unwrap().vt(), VT_BSTR);

    // SafeArray POD slices + SafeArrayGetVartype mismatch / VT_BYREF rejection.
    let ints = SafeArray::from_i32_slice(&[10, 20, 30]).expect("i32 safearray");
    assert_eq!(ints.len_1d().unwrap(), 3);
    assert_eq!(ints.vartype().unwrap(), VT_I4);
    let var_arr = Variant::from_safe_array(ints, VT_I4).expect("matching VT_I4");
    assert_eq!(var_arr.vt(), VT_ARRAY | VT_I4);
    drop(var_arr);

    let mismatch = SafeArray::from_i32_slice(&[1, 2]).expect("i32 safearray");
    assert_eq!(
        Variant::from_safe_array(mismatch, VT_R8).err(),
        Some(HResult::E_INVALIDARG)
    );
    let byref = SafeArray::from_i32_slice(&[1, 2]).expect("i32 safearray");
    assert_eq!(
        Variant::from_safe_array(byref, VT_I4 | VT_BYREF).err(),
        Some(HResult::E_INVALIDARG)
    );

    // Safe out_ptr clears active variant before returning raw pointer.
    let mut reusable = Variant::from_utf8("cleared-on-out").unwrap();
    let ptr = reusable.out_ptr();
    assert!(!ptr.is_null());
    assert_eq!(reusable.vt(), VT_EMPTY);

    let floats = SafeArray::from_f64_slice(&[1.5, 2.5]).expect("f64 safearray");
    assert_eq!(floats.len_1d().unwrap(), 2);

    // Variant::from_unknown and SafeArray::from_unknown_slice manage COM refcounts cleanly.
    let dropped = Arc::new(AtomicBool::new(false));
    let foo = DualServer::create(7, Arc::clone(&dropped));
    let unk = foo.query_interface::<IUnknown>().unwrap();
    drop(foo);

    let sa = SafeArray::from_unknown_slice(core::slice::from_ref(&unk)).expect("unknown safearray");
    assert_eq!(sa.len_1d().unwrap(), 1);
    let v_unk = Variant::from_unknown(unk);
    assert_eq!(v_unk.vt(), VT_UNKNOWN);
    assert!(!dropped.load(Ordering::SeqCst));

    drop(v_unk);
    assert!(!dropped.load(Ordering::SeqCst), "SafeArray still holds a ref");
    drop(sa);
    assert!(dropped.load(Ordering::SeqCst), "SafeArrayDestroy must release element");
}

#[test]
fn prop_variant_round_trip() {
    assert_eq!(PropVariant::empty().vt(), VT_EMPTY);

    let pv_str = PropVariant::from_wide("AppUserModelID.Rune").expect("VT_LPWSTR");
    assert_eq!(pv_str.vt(), VT_LPWSTR);
    assert_eq!(pv_str.as_wide_string().as_deref(), Some("AppUserModelID.Rune"));

    let pv_i64 = PropVariant::from_i64(-999_999_999_999);
    assert_eq!(pv_i64.vt(), VT_I8);
    assert_eq!(pv_i64.as_i64(), Some(-999_999_999_999));

    let pv_clsid = PropVariant::from_clsid(&IStream::IID).expect("VT_CLSID");
    assert_eq!(pv_clsid.vt(), VT_CLSID);
}

#[test]
fn prop_variant_wide_string_vectors_and_bstr() {
    assert_eq!(PropVariant::empty().as_wide_string(), None);
    assert_eq!(PropVariant::from_i64(42).as_wide_string(), None);
    assert_eq!(
        PropVariant::from_wide("").expect("empty VT_LPWSTR").as_wide_string().as_deref(),
        Some("")
    );

    // Velopack stores PKEY_AppUserModel_ID as a 1-element VT_VECTOR | VT_LPWSTR.
    let pv_vec_one =
        PropVariant::from_wide_vector(&["velopack.Example.App"]).expect("VT_VECTOR | VT_LPWSTR");
    assert_eq!(pv_vec_one.vt(), VT_VECTOR | VT_LPWSTR);
    assert_eq!(
        pv_vec_one.as_wide_string().as_deref(),
        Some("velopack.Example.App")
    );

    let pv_vec_many =
        PropVariant::from_wide_vector(&["first.App", "second.App"]).expect("multi string vector");
    assert_eq!(pv_vec_many.as_wide_string().as_deref(), Some("first.App"));

    let pv_vec_empty = PropVariant::from_wide_vector(&[]).expect("empty string vector");
    assert_eq!(pv_vec_empty.vt(), VT_VECTOR | VT_LPWSTR);
    assert_eq!(pv_vec_empty.as_wide_string(), None);

    // VT_BSTR and VT_VECTOR | VT_BSTR.
    let mut raw_bstr = PROPVARIANT::default();
    raw_bstr.Anonymous.Anonymous.vt = VT_BSTR;
    raw_bstr.Anonymous.Anonymous.Anonymous.bstrVal = BStr::new("bstr.Example.App").unwrap().into_raw();
    // SAFETY: `raw_bstr` is an owned `VT_BSTR` `PROPVARIANT` cleared on drop.
    let pv_bstr = unsafe { PropVariant::from_raw(raw_bstr) };
    assert_eq!(pv_bstr.as_wide_string().as_deref(), Some("bstr.Example.App"));

    // SAFETY: Allocates a 1-element `CABSTR` array via `CoTaskMemAlloc` freed by `PropVariantClear`.
    let bstr_elems = unsafe { CoTaskMemAlloc(size_of::<BSTR>()) }.cast::<BSTR>();
    assert!(!bstr_elems.is_null());
    // SAFETY: `bstr_elems` holds 1 `BSTR` slot.
    unsafe { bstr_elems.write(BStr::new("vec.bstr.Example.App").unwrap().into_raw()) };
    let mut raw_bstr_vec = PROPVARIANT::default();
    raw_bstr_vec.Anonymous.Anonymous.vt = VT_VECTOR | VT_BSTR;
    raw_bstr_vec.Anonymous.Anonymous.Anonymous.cabstr = CABSTR {
        cElems: 1,
        pElems: bstr_elems,
    };
    // SAFETY: `raw_bstr_vec` is an owned `VT_VECTOR | VT_BSTR` `PROPVARIANT` cleared on drop.
    let pv_bstr_vec = unsafe { PropVariant::from_raw(raw_bstr_vec) };
    assert_eq!(
        pv_bstr_vec.as_wide_string().as_deref(),
        Some("vec.bstr.Example.App")
    );

    let mut raw_bstr_vec_empty = PROPVARIANT::default();
    raw_bstr_vec_empty.Anonymous.Anonymous.vt = VT_VECTOR | VT_BSTR;
    raw_bstr_vec_empty.Anonymous.Anonymous.Anonymous.cabstr = CABSTR {
        cElems: 0,
        pElems: ptr::null_mut(),
    };
    // SAFETY: `raw_bstr_vec_empty` is a valid empty `VT_VECTOR | VT_BSTR` `PROPVARIANT`.
    let pv_bstr_vec_empty = unsafe { PropVariant::from_raw(raw_bstr_vec_empty) };
    assert_eq!(pv_bstr_vec_empty.as_wide_string(), None);
}

#[test]
fn winrt_hstring_and_typed_event_handler() {
    let empty = HString::new("").expect("empty hstring");
    assert!(empty.is_empty());
    assert!(empty.as_raw().is_null());

    let owned = HString::new("Windows.UI.ViewManagement.UISettings").expect("owned hstring");
    assert_eq!(owned.to_string_lossy(), "Windows.UI.ViewManagement.UISettings");

    let wide_nul: Vec<u16> = "fast-pass\0".encode_utf16().collect();
    let mut href = HStringRef::from_wide_nul(&wide_nul).expect("hstring ref");
    let raw = href.as_raw().expect("create string ref");
    // SAFETY: `raw` points to `href`'s stack header, which is alive for this assertion.
    let read_back = String::from_utf16_lossy(unsafe { hstring_as_wide(raw) });
    assert_eq!(read_back, "fast-pass");

    let via_helper = with_hstring_ref("Windows.Data.Xml.Dom.XmlDocument", |h| {
        // SAFETY: `h` is valid for the closure duration.
        Ok(String::from_utf16_lossy(unsafe { hstring_as_wide(h) }))
    })
    .expect("with_hstring_ref");
    assert_eq!(via_helper, "Windows.Data.Xml.Dom.XmlDocument");

    // TypedEventHandlerCom invokes closure, catches panics, and answers its custom IID.
    let called = Arc::new(AtomicU32::new(0));
    let called_clone = Arc::clone(&called);
    let custom_iid = Guid::from_u128(0x22222222_3333_4444_5555_666666666666);
    // SAFETY: `custom_iid` is a test-only 4-slot `TypedEventHandlerVtbl` delegate IID.
    let handler = unsafe {
        TypedEventHandlerCom::create(custom_iid, move |_sender, _args| {
            called_clone.fetch_add(1, Ordering::SeqCst);
            Ok(())
        })
    };

    // SAFETY: `handler.as_raw()` is a `TypedEventHandlerCom` whose vtable is `TypedEventHandlerVtbl`.
    let vtbl = unsafe { &**(handler.as_raw().cast::<*const TypedEventHandlerVtbl>()) };
    // SAFETY: Invoking slot 3 with null sender/args as accepted by our test closure.
    let hr = unsafe { (vtbl.Invoke)(handler.as_raw(), ptr::null_mut(), ptr::null_mut()) };
    assert_eq!(hr, HResult::S_OK);
    assert_eq!(called.load(Ordering::SeqCst), 1);

    let mut queried = ptr::null_mut();
    // SAFETY: Calling `QueryInterface` for `custom_iid` on live `handler`.
    let hr = unsafe { (vtbl.base.QueryInterface)(handler.as_raw(), &custom_iid, &mut queried) };
    assert_eq!(hr, HResult::S_OK);
    assert_eq!(queried, handler.as_raw());
    // SAFETY: Release the extra ref returned by `QueryInterface`.
    unsafe { (vtbl.base.Release)(queried) };
}

#[test]
fn ole_vtable_slot_counts_and_iids() {
    assert_eq!(size_of::<IDataObjectVtbl>(), 12 * size_of::<usize>());
    assert_eq!(size_of::<IEnumFORMATETCVtbl>(), 7 * size_of::<usize>());
    assert_eq!(size_of::<ISequentialStreamVtbl>(), 5 * size_of::<usize>());
    assert_eq!(size_of::<IStreamVtbl>(), 14 * size_of::<usize>());
    assert_eq!(
        IEnumFORMATETC::IID,
        Guid::from_u128(0x00000103_0000_0000_c000_000000000046)
    );
    assert_eq!(
        ISequentialStream::IID,
        Guid::from_u128(0x0c733a30_2a1c_11ce_ade5_00aa0044773d)
    );
    assert_eq!(
        IStream::IID,
        Guid::from_u128(0x0000000c_0000_0000_c000_000000000046)
    );
}

#[test]
fn ro_guard_initializes_and_uninitializes_on_thread() {
    // Spawn a dedicated worker thread so apartment mode never collides with other tests.
    std::thread::spawn(|| {
        let guard: RoGuard = ro_initialize(RO_INIT_MULTITHREADED).expect("ro_initialize MTA");
        // Re-initializing in the same apartment succeeds (S_FALSE) and balances cleanly on drop.
        let guard2 = ro_initialize(RO_INIT_MULTITHREADED).expect("nested ro_initialize MTA");
        drop(guard2);
        drop(guard);
    })
    .join()
    .expect("ro_guard worker thread");
}

#[test]
fn free_threaded_opt_in_and_double_panic_containment() {
    struct IAgileTest;
    // SAFETY: Test marker interface using `IUnknownVtbl`.
    unsafe impl ComInterface for IAgileTest {
        type Vtbl = IUnknownVtbl;
        const IID: Guid = Guid::from_u128(0x33333333_4444_5555_6666_777777777777);
    }
    // SAFETY: Marker test interface has no apartment state.
    unsafe impl FreeThreaded for IAgileTest {}

    fn assert_send_sync<T: Send + Sync>() {}
    assert_send_sync::<ComPtr<IAgileTest>>();

    // Double-panic payload (whose Drop panics) is contained without aborting or unwinding.
    struct PanickingDrop;
    impl Drop for PanickingDrop {
        fn drop(&mut self) {
            panic!("panic inside panic payload drop");
        }
    }
    let hr = ffi_guard(|| std::panic::panic_any(PanickingDrop));
    assert_eq!(hr, HResult::E_UNEXPECTED);
}