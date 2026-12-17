#![allow(unsafe_code)]

use super::*;
use std::ffi::c_void;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

#[link(name = "CoreFoundation", kind = "framework")]
unsafe extern "C" {
    static kCFRunLoopDefaultMode: *const c_void;
    fn CFRunLoopRunInMode(mode: *const c_void, seconds: f64, return_after_source_handled: u8) -> i32;
}

static DEALLOC_COUNT: AtomicUsize = AtomicUsize::new(0);
static DEALLOC_ON_MAIN: AtomicBool = AtomicBool::new(false);

fn make_dealloc_probe() -> Retained<AnyObject> {
    static CLASS: std::sync::OnceLock<&'static Class> = std::sync::OnceLock::new();
    let cls = register_once(&CLASS, class!(NSObject), c"RuneDropDeallocProbe", |builder| {
        unsafe extern "C-unwind" fn dealloc(this: *mut AnyObject, _cmd: Sel) {
            DEALLOC_ON_MAIN.store(NSThread::is_main_thread(), Ordering::SeqCst);
            DEALLOC_COUNT.fetch_add(1, Ordering::SeqCst);
            // SAFETY: `[super dealloc]` forwards to `NSObject`'s `-dealloc` at the end of teardown.
            unsafe {
                let _: () = msg_send_super![this, class!(NSObject), dealloc];
            }
        }
        // SAFETY: `dealloc` matches `-(void)dealloc` (`v@:`).
        let imp: Imp = unsafe {
            std::mem::transmute::<unsafe extern "C-unwind" fn(*mut AnyObject, Sel), Imp>(dealloc)
        };
        // SAFETY: `-dealloc` has signature `v@:` on `NSObject`.
        unsafe {
            builder.add_method(sel!(dealloc), imp, c"v@:");
        }
    });
    // SAFETY: `+[RuneDropDeallocProbe new]` returns a fresh +1 retained `NSObject` subclass.
    let raw: *mut AnyObject = unsafe { msg_send![cls, new] };
    // SAFETY: `raw` is `+1` retained per the `new` method family.
    unsafe { Retained::from_retained(raw) }.expect("RuneDropDeallocProbe +new returned null")
}

#[test]
fn expected_promise_files_prefers_file_names_over_multi_uti_file_types() {
    assert_eq!(expected_promise_files(1, 3), 1, "one file advertised under three UTIs expects one callback");
    assert_eq!(expected_promise_files(3, 1), 3, "legacy multi-file single-UTI promise expects three callbacks");
    assert_eq!(expected_promise_files(0, 2), 2, "empty fileNames falls back to fileTypes count");
    assert_eq!(expected_promise_files(0, 0), 1, "empty fileNames and fileTypes still expects at least one");
}

#[test]
fn promise_reader_block_contains_panics_across_objc_block_abi() {
    let pending = Arc::new(Mutex::new(PendingDrop::new(1, Vec::new())));
    let keep = Arc::new(Mutex::new(None));
    let reader = make_promise_reader(0xdead, 1, (0.0, 0.0), pending.clone(), keep, |_, _| panic!("reader panic"));
    reader.call((std::ptr::null_mut(), std::ptr::null_mut()));
    assert_eq!(pending.lock().unwrap().finished, 0);
}

#[test]
fn receivers_dropped_off_main_deallocate_on_main_thread() {
    crate::testing::on_main();
}

fn receivers_dropped_off_main_deallocate_on_main_thread_on_main(
    _mtm: crate::testing::MainThreadMarker,
) {
    DEALLOC_COUNT.store(0, Ordering::SeqCst);
    DEALLOC_ON_MAIN.store(false, Ordering::SeqCst);

    let receivers = Receivers { _held: vec![make_dealloc_probe()] };
    std::thread::spawn(move || {
        assert!(!NSThread::is_main_thread());
        drop(receivers);
    })
    .join()
    .expect("worker thread");

    assert_eq!(
        DEALLOC_COUNT.load(Ordering::SeqCst),
        0,
        "Receivers dropped on a worker thread must not deallocate AppKit objects there",
    );

    for _ in 0..50 {
        if DEALLOC_COUNT.load(Ordering::SeqCst) >= 1 { break; }
        // SAFETY: called on the real main thread to drain `_dispatch_main_q`.
        unsafe { CFRunLoopRunInMode(kCFRunLoopDefaultMode, 0.01, 1); }
    }
    assert_eq!(DEALLOC_COUNT.load(Ordering::SeqCst), 1);
    assert!(DEALLOC_ON_MAIN.load(Ordering::SeqCst), "probe must deallocate on the main thread");
}

crate::testing::register_main_thread_tests! {
    receivers_dropped_off_main_deallocate_on_main_thread => receivers_dropped_off_main_deallocate_on_main_thread_on_main,
}
