//! Apple-only integration tests covering `rune-objc` runtime lookup, message
//! dispatch, RAII ownership, autorelease pools, custom class registration,
//! CoreFoundation wrappers, `NSString` bridging, and Clang blocks.

#![cfg(all(target_vendor = "apple", not(target_family = "wasm")))]
#![allow(unsafe_code)]

use std::ffi::{CStr, c_void};
use std::mem::{self, size_of};
use std::panic::{self, AssertUnwindSafe};
use std::ptr;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicUsize, Ordering};

use rune_objc::cf::{
    CF_RUN_LOOP_RUN_FINISHED, CF_RUN_LOOP_RUN_HANDLED_SOURCE, CF_RUN_LOOP_RUN_STOPPED,
    CF_RUN_LOOP_RUN_TIMED_OUT, CFAllocator, CFStringGetTypeID,
};
use rune_objc::runtime::{
    class_getName, objc_getProtocol, object_getClass, object_getInstanceVariable,
};
use rune_objc::{
    AnyObject, BOOL, CFArray, CFBoolean, CFData, CFDictionary, CFNumber, CFRunLoop, CFString,
    CGFloat, CfRef, Class, ClassBuilder, ConcreteBlock, Id, Imp, NO, NSPoint, NSRange, NSRect,
    NSSize, NSString, NSUInteger, Protocol, RcBlock, RefType, Retained, Sel, YES, autoreleasepool,
    class, from_objc_bool, ivar_offset, ivar_ptr_mut, lookup_class, msg_send, msg_send_super,
    objc_bool, register_once, sel,
};

#[test]
fn class_and_selector_lookup() {
    let cls1 = class!(NSObject);
    let cls2 = class!(NSObject);
    assert!(ptr::eq(cls1, cls2));

    // SAFETY: `cls1` is the registered `NSObject` class returned by `objc_getClass`.
    let name = unsafe { CStr::from_ptr(class_getName(cls1)) };
    assert_eq!(name, c"NSObject");
    assert!(lookup_class(c"RuneObjcNonExistentClass_9F3A").is_none());

    let s_alloc_1 = sel!(alloc);
    let s_alloc_2 = sel!(alloc);
    let s_init = sel!(init);
    let s_multi = sel!(initWithBytes:length:encoding:);
    assert_eq!(s_alloc_1, s_alloc_2);
    assert_ne!(s_alloc_1, s_init);
    assert_eq!(s_alloc_1.name(), c"alloc");
    assert_eq!(s_init.name(), c"init");
    assert_eq!(s_multi.name(), c"initWithBytes:length:encoding:");

    // ABI layout sanity checks.
    assert_eq!(size_of::<BOOL>(), 1);
    assert!(from_objc_bool(YES));
    assert!(!from_objc_bool(NO));
    assert_eq!(objc_bool(true), YES);
    assert_eq!(objc_bool(false), NO);
    assert_eq!(size_of::<Option<Retained<AnyObject>>>(), size_of::<Id>());
    assert_eq!(size_of::<Option<Sel>>(), size_of::<*const c_void>());
    assert_eq!(
        size_of::<Option<CfRef<CFString>>>(),
        size_of::<*const CFString>()
    );
    assert_eq!(size_of::<NSRect>(), 4 * size_of::<CGFloat>());
    assert_eq!(size_of::<NSRange>(), 2 * size_of::<NSUInteger>());

    fn assert_ref_type<T: RefType>() {}
    assert_ref_type::<AnyObject>();
    assert_ref_type::<Class>();
    assert_ref_type::<Protocol>();
    assert_ref_type::<CFAllocator>();
    assert_ref_type::<rune_objc::CFType>();
    assert_ref_type::<CFString>();
    assert_ref_type::<CFArray>();
    assert_ref_type::<CFDictionary>();
    assert_ref_type::<CFNumber>();
    assert_ref_type::<CFData>();
    assert_ref_type::<CFBoolean>();
    assert_ref_type::<CFRunLoop>();

    // Erased `c_void` handles remain usable without implementing `Deref`.
    // SAFETY: Passing null returns `None`.
    assert!(unsafe { Retained::<c_void>::from_retained(ptr::null_mut()) }.is_none());
    // SAFETY: Passing null returns `None`.
    assert!(unsafe { CfRef::<c_void>::from_create_rule(ptr::null()) }.is_none());
}

static RETAIN_PROBE_DROPS: AtomicUsize = AtomicUsize::new(0);
static RETAIN_PROBE_CLS: OnceLock<&'static Class> = OnceLock::new();

unsafe extern "C-unwind" fn retain_probe_dealloc(this: *mut AnyObject, _cmd: Sel) {
    RETAIN_PROBE_DROPS.fetch_add(1, Ordering::SeqCst);
    // SAFETY: `this` is a live instance of `RuneObjcRetainProbe` subclassing `NSObject`.
    unsafe {
        let (): () = msg_send_super![this, class!(NSObject), dealloc];
    }
}

fn retain_probe_class() -> &'static Class {
    register_once(
        &RETAIN_PROBE_CLS,
        class!(NSObject),
        c"RuneObjcRetainProbe",
        |builder| {
            // SAFETY: `retain_probe_dealloc` matches `void (*)(id, SEL)`.
            let imp = unsafe {
                mem::transmute::<unsafe extern "C-unwind" fn(*mut AnyObject, Sel), Imp>(
                    retain_probe_dealloc,
                )
            };
            // SAFETY: Method signature `v@:` matches `dealloc`.
            assert!(unsafe { builder.add_method(sel!(dealloc), imp, c"v@:") });
        },
    )
}

fn alloc_init(cls: &'static Class) -> Retained<AnyObject> {
    // SAFETY: `cls` is a valid subclass of `NSObject` responding to `+alloc`/`-init`.
    let raw: Id = unsafe {
        let allocated: Id = msg_send![cls, alloc];
        msg_send![allocated, init]
    };
    // SAFETY: `alloc`/`init` returns an owned `+1` instance.
    unsafe { Retained::from_retained(raw) }.expect("alloc/init returned nil")
}

#[test]
fn retained_and_autoreleasepool_lifecycle() {
    // Null checks.
    // SAFETY: Passing null returns `None`.
    assert!(unsafe { Retained::<AnyObject>::from_retained(ptr::null_mut()) }.is_none());
    // SAFETY: Passing null returns `None`.
    assert!(unsafe { Retained::<AnyObject>::retain_raw(ptr::null_mut()) }.is_none());

    // Plain NSObject retain/release round-trip.
    let ns_obj = alloc_init(class!(NSObject));
    let ns_clone = ns_obj.clone();
    assert_eq!(ns_obj.as_ptr(), ns_clone.as_ptr());
    let raw = ns_clone.into_raw();
    // SAFETY: `raw` is a valid live `NSObject` pointer.
    let re_retained = unsafe { Retained::retain_raw(raw) }.expect("retain_raw returned None");
    // SAFETY: Reclaims the `+1` count leaked by `into_raw`.
    let reclaimed = unsafe { Retained::from_retained(raw) }.expect("from_retained returned None");
    drop(re_retained);
    drop(reclaimed);
    drop(ns_obj);

    // Deterministic drop tracking via custom dealloc probe.
    let cls = retain_probe_class();
    let before = RETAIN_PROBE_DROPS.load(Ordering::SeqCst);
    let obj = alloc_init(cls);
    let cloned = obj.clone();
    drop(obj);
    assert_eq!(RETAIN_PROBE_DROPS.load(Ordering::SeqCst), before);
    drop(cloned);
    assert_eq!(RETAIN_PROBE_DROPS.load(Ordering::SeqCst), before + 1);

    // Autorelease pool drains on normal return.
    let before_pool = RETAIN_PROBE_DROPS.load(Ordering::SeqCst);
    let result = autoreleasepool(|| {
        let temp = alloc_init(cls);
        assert!(!temp.autorelease().is_null());
        123_i32
    });
    assert_eq!(result, 123);
    assert_eq!(RETAIN_PROBE_DROPS.load(Ordering::SeqCst), before_pool + 1);

    // Autorelease pool drains on unwind.
    let before_unwind = RETAIN_PROBE_DROPS.load(Ordering::SeqCst);
    let caught = panic::catch_unwind(AssertUnwindSafe(|| {
        autoreleasepool(|| {
            let temp = alloc_init(cls);
            assert!(!temp.autorelease().is_null());
            panic!("unwind inside autoreleasepool");
        });
    }));
    assert!(caught.is_err());
    assert_eq!(RETAIN_PROBE_DROPS.load(Ordering::SeqCst), before_unwind + 1);
}

static BOX_CLS: OnceLock<&'static Class> = OnceLock::new();
static BOX_CLS_DUP: OnceLock<&'static Class> = OnceLock::new();

unsafe extern "C-unwind" fn box_get_value(this: *mut AnyObject, _cmd: Sel) -> i64 {
    // SAFETY: `_value` is a declared `i64` ivar on `RuneObjcIvarBox`.
    unsafe {
        let slot = ivar_ptr_mut::<i64>(this, c"_value").expect("missing _value ivar");
        ptr::read(slot)
    }
}

unsafe extern "C-unwind" fn box_set_value(this: *mut AnyObject, _cmd: Sel, value: i64) {
    // SAFETY: `_value` is a declared `i64` ivar on `RuneObjcIvarBox`.
    unsafe {
        let slot = ivar_ptr_mut::<i64>(this, c"_value").expect("missing _value ivar");
        ptr::write(slot, value);
    }
}

unsafe extern "C-unwind" fn box_add_f64(_this: *mut AnyObject, _cmd: Sel, a: f64, b: f64) -> f64 {
    a + b
}

unsafe extern "C-unwind" fn box_rect(_this: *mut AnyObject, _cmd: Sel) -> NSRect {
    NSRect::new(NSPoint::new(1.5, 2.5), NSSize::new(100.0, 200.0))
}

#[test]
fn class_builder_ivar_and_abi_dispatch() {
    // Unregistered builder disposes cleanly on drop.
    {
        let scratch = ClassBuilder::new(class!(NSObject), c"RuneObjcDisposedScratch")
            .expect("allocate scratch class");
        drop(scratch);
    }
    assert!(lookup_class(c"RuneObjcDisposedScratch").is_none());

    let cls = register_once(&BOX_CLS, class!(NSObject), c"RuneObjcIvarBox", |b| {
        // SAFETY: `q` is the LP64 Objective-C encoding for signed 64-bit `i64`.
        assert!(unsafe { b.add_ivar::<i64>(c"_value", c"q") });

        // SAFETY: `box_get_value` matches `long long (*)(id, SEL)`.
        let get_imp = unsafe {
            mem::transmute::<unsafe extern "C-unwind" fn(*mut AnyObject, Sel) -> i64, Imp>(
                box_get_value,
            )
        };
        // SAFETY: `box_set_value` matches `void (*)(id, SEL, long long)`.
        let set_imp = unsafe {
            mem::transmute::<unsafe extern "C-unwind" fn(*mut AnyObject, Sel, i64), Imp>(
                box_set_value,
            )
        };
        // SAFETY: `box_add_f64` matches `double (*)(id, SEL, double, double)`.
        let add_imp = unsafe {
            mem::transmute::<
                unsafe extern "C-unwind" fn(*mut AnyObject, Sel, f64, f64) -> f64,
                Imp,
            >(box_add_f64)
        };
        // SAFETY: `box_rect` matches `NSRect (*)(id, SEL)`.
        let rect_imp = unsafe {
            mem::transmute::<unsafe extern "C-unwind" fn(*mut AnyObject, Sel) -> NSRect, Imp>(
                box_rect,
            )
        };

        // SAFETY: Type encodings match the registered function pointers.
        unsafe {
            assert!(b.add_method(sel!(value), get_imp, c"q@:"));
            assert!(b.add_method(sel!(setValue:), set_imp, c"v@:q"));
            assert!(b.add_method(sel!(addA:b:), add_imp, c"d@:dd"));
            assert!(b.add_method(sel!(sampleRect), rect_imp, c"{CGRect={CGPoint=dd}{CGSize=dd}}@:"));
        }

        // SAFETY: `objc_getProtocol` accepts a NUL-terminated ASCII name.
        let proto = unsafe { objc_getProtocol(c"NSObject".as_ptr()) };
        // SAFETY: Non-null protocol pointer is a valid global descriptor.
        if let Some(proto_ref) = unsafe { proto.as_ref() } {
            assert!(b.add_protocol(proto_ref));
        }
    });

    // Idempotent across both the same slot and a distinct slot.
    let same = register_once(&BOX_CLS, class!(NSObject), c"RuneObjcIvarBox", |_| {
        panic!("configure must not run twice");
    });
    let dup = register_once(&BOX_CLS_DUP, class!(NSObject), c"RuneObjcIvarBox", |_| {
        panic!("configure must not run for already-registered class");
    });
    assert!(ptr::eq(cls, same));
    assert!(ptr::eq(cls, dup));

    assert!(ivar_offset(cls, c"_value").is_some());
    assert!(ivar_offset(cls, c"_missing").is_none());

    let obj = alloc_init(cls);
    // SAFETY: `obj` is a valid instance of `RuneObjcIvarBox`.
    assert!(ptr::eq(unsafe { object_getClass(obj.as_ptr()) }, cls));

    // Default zero-initialized ivar, then mutate and read back.
    // SAFETY: `RuneObjcIvarBox` defines `value` -> `i64` and `setValue:` (`i64`).
    unsafe {
        let initial: i64 = msg_send![&obj, value];
        assert_eq!(initial, 0);
        let (): () = msg_send![&obj, setValue: 0x0123_4567_89AB_CDEF_i64];
        let updated: i64 = msg_send![&obj, value];
        assert_eq!(updated, 0x0123_4567_89AB_CDEF_i64);

        let mut raw_val: *const c_void = ptr::null();
        let ivar = object_getInstanceVariable(obj.as_ptr(), c"_value".as_ptr(), &raw mut raw_val);
        assert!(!ivar.is_null());
        assert_eq!(raw_val.addr(), 0x0123_4567_89AB_CDEF_usize);

        // Exercise `f64` return (xmm0 via `objc_msgSend`, not `_fpret`, on x86_64).
        let sum: f64 = msg_send![&obj, addA: 1.25_f64, b: 2.75_f64];
        assert_eq!(sum, 4.0);

        // Exercise `> 16`-byte struct return (`objc_msgSend_stret` on x86_64).
        let rect: NSRect = msg_send![&obj, sampleRect];
        assert_eq!(
            rect,
            NSRect::new(NSPoint::new(1.5, 2.5), NSSize::new(100.0, 200.0))
        );
    }
}

#[test]
fn cfstring_nsstring_and_core_foundation_round_trip() {
    let samples = ["", "hello", "héllo 🚀 世界", "embedded\0nul"];
    for &sample in &samples {
        let cf = CFString::from_str(sample);
        assert_eq!(cf.to_string(), sample);
        // SAFETY: `CFStringGetTypeID` is always safe to call.
        assert_eq!(cf.type_id(), unsafe { CFStringGetTypeID() });
        let cf2 = CFString::from_str(sample);
        assert_eq!(cf, cf2);
        assert_eq!(cf.cf_hash(), cf2.cf_hash());

        let ns = NSString::from_str(sample);
        assert_eq!(ns.to_string(), sample);
        // SAFETY: `ns.as_objc_ptr()` is a valid toll-free bridged `CFStringRef`.
        assert_eq!(unsafe { NSString::read_ptr(ns.as_objc_ptr()) }, sample);
        let ns_clone = ns.clone();
        assert_eq!(ns, ns_clone);
        let raw = ns_clone.into_raw();
        // SAFETY: `raw` is a `+1` retained `NSString *` from `into_raw`.
        let adopted = unsafe { NSString::from_retained_ptr(raw) }.expect("adopted NSString");
        assert_eq!(adopted.to_string(), sample);
    }

    let n32 = CFNumber::from_i32(-42);
    assert_eq!(n32.to_i32(), Some(-42));
    let n64 = CFNumber::from_i64(i64::MAX - 7);
    assert_eq!(n64.to_i64(), Some(i64::MAX - 7));
    let nf64 = CFNumber::from_f64(3.5);
    assert_eq!(nf64.to_f64(), Some(3.5));

    assert!(CFBoolean::from_bool(true).value());
    assert!(!CFBoolean::from_bool(false).value());

    let data = CFData::from_bytes(&[1, 2, 3, 4, 5]);
    assert_eq!(data.len(), 5);
    assert!(!data.is_empty());
    assert_eq!(data.to_vec(), vec![1, 2, 3, 4, 5]);
    // SAFETY: `data` is an immutable `CFData` created via `CFData::from_bytes`.
    assert_eq!(unsafe { data.as_bytes() }, &[1, 2, 3, 4, 5]);
    let empty = CFData::from_bytes(&[]);
    assert!(empty.is_empty());
    assert!(empty.to_vec().is_empty());
    // SAFETY: `empty` is an immutable `CFData` with zero bytes.
    assert!(unsafe { empty.as_bytes() }.is_empty());

    let k = CFString::from_str("key");
    let v = CFString::from_str("val");
    // SAFETY: `k` and `v` are valid `CFStringRef`s.
    let arr = unsafe { CFArray::from_ptrs(&[k.as_type_ref(), v.as_type_ref()]) };
    assert_eq!(arr.len(), 2);
    assert_eq!(arr.get_raw(0), Some(k.as_type_ref()));
    assert_eq!(arr.get_raw(2), None);

    // SAFETY: `k` and `v` are valid `CFStringRef`s.
    let dict = unsafe { CFDictionary::from_pairs(&[k.as_type_ref()], &[v.as_type_ref()]) };
    assert_eq!(dict.len(), 1);
    // SAFETY: `k` matches `kCFTypeDictionaryKeyCallBacks`.
    assert!(unsafe { dict.contains_key(k.as_type_ref()) });
    // SAFETY: `k` matches `kCFTypeDictionaryKeyCallBacks`.
    assert_eq!(unsafe { dict.get_raw(k.as_type_ref()) }, Some(v.as_type_ref()));

    let rl = CFRunLoop::current();
    rl.wake_up();
    let status = CFRunLoop::run_default_mode(0.0, true);
    assert!(matches!(
        status,
        CF_RUN_LOOP_RUN_FINISHED
            | CF_RUN_LOOP_RUN_STOPPED
            | CF_RUN_LOOP_RUN_TIMED_OUT
            | CF_RUN_LOOP_RUN_HANDLED_SOURCE
    ));
}

#[test]
fn block_invoke_stack_and_heap() {
    let b0 = ConcreteBlock::new(|| 7_i32);
    assert_eq!(b0.call(()), 7);

    let local = 5_i32;
    let b1 = RcBlock::new(|x: i32| x + local);
    assert_eq!(b1.call((10,)), 15);
    let b3 = RcBlock::new(|a: i32, b: i32, c: i32| a * b + c);
    assert_eq!(b3.call((2, 6, 3)), 15);

    let offset = 10_i32;
    let b2 = ConcreteBlock::new(move |a: i32, b: i32| a + b + offset);
    assert_eq!(b2.call((3, 4)), 17);
    let copied = b2.copy();
    assert_eq!(copied.call((20, 5)), 35);

    // Non-Clone Drop capture verifies `RcBlock::new` moves once and disposes
    // once after all clones are dropped.
    struct DropCounter(&'static AtomicUsize);
    impl Drop for DropCounter {
        fn drop(&mut self) {
            self.0.fetch_add(1, Ordering::SeqCst);
        }
    }
    static BLOCK_DROPS: AtomicUsize = AtomicUsize::new(0);
    let before = BLOCK_DROPS.load(Ordering::SeqCst);

    let guard = DropCounter(&BLOCK_DROPS);
    let rc4 = RcBlock::new(move |a: i32, b: i32, c: i32, d: i32| {
        let _keep = &guard;
        a + b + c + d
    });
    assert_eq!(rc4.call((1, 2, 3, 4)), 10);
    let rc4_clone = rc4.clone();
    drop(rc4);
    assert_eq!(BLOCK_DROPS.load(Ordering::SeqCst), before);
    assert_eq!(rc4_clone.call((10, 20, 30, 40)), 100);
    drop(rc4_clone);
    assert_eq!(BLOCK_DROPS.load(Ordering::SeqCst), before + 1);
}
