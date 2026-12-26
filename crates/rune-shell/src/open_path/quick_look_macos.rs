//! macOS Quick Look file preview backed by `QLPreviewPanel`.
//!
//! `QuickLookUI.framework` is loaded lazily via `dlopen` on first preview so apps that never call
//! `quick_look_path` pay zero framework-load cost at launch and require no extra linker flags.
//! Filesystem resolution and `metadata` run on the shared `rune-open-path` worker thread; all
//! AppKit and `QLPreviewPanel` calls run on `NSOperationQueue.mainQueue`.

#![allow(unsafe_code)]

use std::cell::{Cell, RefCell};
use std::ffi::{CStr, c_void};
use std::mem;
use std::path::PathBuf;
use std::ptr;
use std::sync::OnceLock;

use rune_objc::app_kit::NSApplication;
use rune_objc::foundation::{NSOperationQueue, NSThread, NSURL};
use rune_objc::runtime::{class_addMethod, class_getName, objc_getProtocol, object_getClass};
use rune_objc::{
    AnyObject, BOOL, Class, Imp, NSInteger, RcBlock, Retained, Sel, autoreleasepool, class,
    from_objc_bool, lookup_class, msg_send, objc_bool, register_once, sel,
};

#[link(name = "objc", kind = "dylib")]
unsafe extern "C" {
    fn class_getInstanceMethod(class: *const Class, selector: Sel) -> *const c_void;
}

use super::macos::build_macos_file_url;
use super::{
    OpenPathError, QuickLookAcquire, QuickLookPostAcquire, quick_look_acquire,
    quick_look_post_acquire, resolve_path,
};

const QUICK_LOOK_UI_PATHS: [&CStr; 2] = [
    c"/System/Library/Frameworks/QuickLookUI.framework/QuickLookUI",
    c"/System/Library/Frameworks/Quartz.framework/Frameworks/QuickLookUI.framework/QuickLookUI",
];

#[cfg(target_arch = "aarch64")]
const ENC_BOOL_OBJ: &CStr = c"B@:@";
#[cfg(not(target_arch = "aarch64"))]
const ENC_BOOL_OBJ: &CStr = c"c@:@";

const OWNED_RESPONDER_CLASSES: [&CStr; 2] = [c"RuneApplicationDelegate", c"RuneWindow"];

thread_local! {
    static CURRENT_URL: RefCell<Option<Retained<NSURL>>> = const { RefCell::new(None) };
    static DATA_SOURCE: RefCell<Option<Retained<AnyObject>>> = const { RefCell::new(None) };
    static INSTALLED_CLASSES: RefCell<Vec<*const Class>> = const { RefCell::new(Vec::new()) };
    static CONTROLLED_PANEL: Cell<*mut AnyObject> = const { Cell::new(ptr::null_mut()) };
}

fn load_panel_class() -> Option<&'static Class> {
    static PANEL_CLS: OnceLock<Option<&'static Class>> = OnceLock::new();
    *PANEL_CLS.get_or_init(|| {
        if let Some(cls) = lookup_class(c"QLPreviewPanel") {
            return Some(cls);
        }
        for path in QUICK_LOOK_UI_PATHS {
            // SAFETY: Loading Apple's system QuickLookUI framework once for the process. The
            // handle is intentionally never `dlclose`d because Objective-C classes stay registered
            // for the process lifetime.
            let handle = unsafe { libc::dlopen(path.as_ptr(), libc::RTLD_LAZY | libc::RTLD_LOCAL) };
            if !handle.is_null()
                && let Some(cls) = lookup_class(c"QLPreviewPanel")
            {
                return Some(cls);
            }
        }
        None
    })
}

unsafe extern "C-unwind" fn imp_number_of_items(
    _this: *mut AnyObject,
    _cmd: Sel,
    _panel: *mut AnyObject,
) -> NSInteger {
    if !NSThread::is_main_thread() {
        return 0;
    }
    std::panic::catch_unwind(|| {
        if CURRENT_URL.with(|slot| slot.borrow().is_some()) {
            1
        } else {
            0
        }
    })
    .unwrap_or(0)
}

unsafe extern "C-unwind" fn imp_preview_item_at_index(
    _this: *mut AnyObject,
    _cmd: Sel,
    _panel: *mut AnyObject,
    index: NSInteger,
) -> *mut AnyObject {
    if index != 0 || !NSThread::is_main_thread() {
        return ptr::null_mut();
    }
    std::panic::catch_unwind(|| {
        CURRENT_URL.with(|slot| {
            slot.borrow().as_ref().map_or(ptr::null_mut(), |url| {
                // `previewPanel:previewItemAtIndex:` returns a `+0` object under Cocoa ownership
                // rules; retain+autorelease keeps the URL alive even if a newer request swaps
                // `CURRENT_URL` before AppKit retains it.
                url.clone().autorelease().cast::<AnyObject>()
            })
        })
    })
    .unwrap_or(ptr::null_mut())
}

unsafe extern "C-unwind" fn imp_accepts_preview_panel_control(
    this: *mut AnyObject,
    _cmd: Sel,
    _panel: *mut AnyObject,
) -> BOOL {
    if this.is_null() || !NSThread::is_main_thread() {
        return objc_bool(false);
    }
    // SAFETY: `this` is the live Objective-C responder queried by AppKit on the main thread.
    let cls = unsafe { object_getClass(this.cast_const()) };
    let active = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        !cls.is_null()
            && INSTALLED_CLASSES.with(|list| list.borrow().contains(&cls))
            && CURRENT_URL.with(|slot| slot.borrow().is_some())
    }))
    .unwrap_or(false);
    objc_bool(active)
}

unsafe extern "C-unwind" fn imp_begin_preview_panel_control(
    _this: *mut AnyObject,
    _cmd: Sel,
    panel: *mut AnyObject,
) {
    if panel.is_null() || !NSThread::is_main_thread() {
        return;
    }
    drop(std::panic::catch_unwind(std::panic::AssertUnwindSafe(
        || {
            if let Some(ds_ptr) = data_source_ptr() {
                // SAFETY: `panel` is a live `QLPreviewPanel` passed by AppKit on the main thread, and
                // `ds_ptr` is the retained process-lifetime `RuneQuickLookDataSource` singleton.
                let (): () = unsafe { msg_send![panel, setDataSource: ds_ptr] };
                CONTROLLED_PANEL.with(|slot| slot.set(panel));
            }
        },
    )));
}

unsafe extern "C-unwind" fn imp_end_preview_panel_control(
    _this: *mut AnyObject,
    _cmd: Sel,
    panel: *mut AnyObject,
) {
    if !NSThread::is_main_thread() {
        return;
    }
    drop(std::panic::catch_unwind(std::panic::AssertUnwindSafe(
        || {
            if !panel.is_null() {
                let ds_ptr = DATA_SOURCE.with(|slot| {
                    slot.borrow()
                        .as_ref()
                        .map_or(ptr::null_mut(), Retained::as_ptr)
                });
                // SAFETY: `panel` is a live `QLPreviewPanel` passed by AppKit on the main thread.
                let cur: *mut AnyObject = unsafe { msg_send![panel, dataSource] };
                if !ds_ptr.is_null() && cur == ds_ptr {
                    // SAFETY: Detaching our data source before relinquishing preview panel control.
                    let (): () =
                        unsafe { msg_send![panel, setDataSource: ptr::null_mut::<AnyObject>()] };
                }
                CONTROLLED_PANEL.with(|slot| {
                    if slot.get() == panel {
                        slot.set(ptr::null_mut());
                    }
                });
            } else {
                CONTROLLED_PANEL.with(|slot| slot.set(ptr::null_mut()));
            }
            // Release the retained `NSURL` once the Quick Look panel closes or transfers control.
            CURRENT_URL.with(|slot| {
                *slot.borrow_mut() = None;
            });
        },
    )));
}

fn data_source_class() -> &'static Class {
    static CLS: OnceLock<&'static Class> = OnceLock::new();
    register_once(
        &CLS,
        class!(NSObject),
        c"RuneQuickLookDataSource",
        |builder| {
            // SAFETY: `"QLPreviewPanelDataSource"` is a NUL-terminated C string; `objc_getProtocol`
            // returns null or a process-lifetime protocol descriptor.
            let proto = unsafe { objc_getProtocol(c"QLPreviewPanelDataSource".as_ptr()) };
            // SAFETY: Any non-null pointer from `objc_getProtocol` remains valid for `'static`.
            if let Some(proto) = unsafe { proto.as_ref() } {
                builder.add_protocol(proto);
            }
            // SAFETY: Both callbacks use `extern "C-unwind"` with signatures matching their 64-bit
            // Objective-C type encodings (`q@:@` and `@@:@q`).
            unsafe {
                let count = mem::transmute::<
                    unsafe extern "C-unwind" fn(*mut AnyObject, Sel, *mut AnyObject) -> NSInteger,
                    Imp,
                >(imp_number_of_items);
                let item = mem::transmute::<
                    unsafe extern "C-unwind" fn(
                        *mut AnyObject,
                        Sel,
                        *mut AnyObject,
                        NSInteger,
                    ) -> *mut AnyObject,
                    Imp,
                >(imp_preview_item_at_index);
                assert!(builder.add_method(
                    sel!(numberOfPreviewItemsInPreviewPanel:),
                    count,
                    c"q@:@",
                ));
                assert!(
                    builder.add_method(sel!(previewPanel:previewItemAtIndex:), item, c"@@:@q",)
                );
            }
        },
    )
}

fn data_source_ptr() -> Option<*mut AnyObject> {
    DATA_SOURCE.with(|slot| {
        let mut guard = slot.borrow_mut();
        if let Some(existing) = guard.as_ref() {
            return Some(existing.as_ptr());
        }
        let cls = data_source_class();
        // SAFETY: `cls` is a registered `NSObject` subclass; `alloc`/`init` returns `+1` or null.
        let raw: *mut AnyObject = unsafe {
            let alloc: *mut AnyObject = msg_send![cls, alloc];
            msg_send![alloc, init]
        };
        // SAFETY: `raw` transfers a `+1` retain count from the `init` method family.
        let retained = unsafe { Retained::from_retained(raw) }?;
        let ptr = retained.as_ptr();
        *guard = Some(retained);
        Some(ptr)
    })
}

/// Installs the three `QLPreviewPanelController` informal-protocol methods on a Rune-owned
/// Objective-C responder class (`RuneApplicationDelegate` or `RuneWindow`).
///
/// Refuses foreign host classes and any class whose own method list or superclass chain already
/// implements any of the three selectors (avoiding overriding inherited implementations or
/// partially installing methods). `begin` and `end` are added before `accepts`, and `cls` is
/// recorded in `INSTALLED_CLASSES` only after all three `class_addMethod` calls succeed; if any
/// call returns `NO`, `imp_accepts_preview_panel_control` stays inactive (returning `NO`) so no
/// rollback is required and AppKit never delegates control to a partial installation.
fn install_controller_methods(responder: *mut AnyObject) -> Result<(), &'static str> {
    if responder.is_null() {
        return Err("null responder");
    }
    // SAFETY: `responder` is a live Objective-C object on the main thread.
    let cls = unsafe { object_getClass(responder.cast_const()) };
    if cls.is_null() {
        return Err("responder class unavailable");
    }
    if INSTALLED_CLASSES.with(|list| list.borrow().contains(&cls)) {
        return Ok(());
    }
    // SAFETY: `cls` is a registered, non-null Objective-C class; `class_getName` returns a
    // NUL-terminated static C string owned by the Objective-C runtime (or null).
    let name_ptr = unsafe { class_getName(cls) };
    if name_ptr.is_null() {
        return Err("responder class name unavailable");
    }
    // SAFETY: `name_ptr` is non-null and NUL-terminated for the lifetime of the process.
    let name = unsafe { CStr::from_ptr(name_ptr) };
    if !OWNED_RESPONDER_CLASSES.contains(&name) {
        return Err("refusing to modify foreign Objective-C responder class");
    }
    let sel_accepts = sel!(acceptsPreviewPanelControl:);
    let sel_begin = sel!(beginPreviewPanelControl:);
    let sel_end = sel!(endPreviewPanelControl:);
    for selector in [sel_accepts, sel_begin, sel_end] {
        // SAFETY: `cls` is a valid registered Objective-C class and `selector` is registered via
        // `sel!`. `class_getInstanceMethod` walks `cls` and its superclass chain without
        // dispatching a message or mutating the class.
        let existing = unsafe { class_getInstanceMethod(cls, selector) };
        if !existing.is_null() {
            return Err(
                "responder class or superclass already implements QLPreviewPanelController",
            );
        }
    }
    // SAFETY: Each callback is `extern "C-unwind"` with ABI matching its Objective-C type encoding.
    // `cls` is a Rune-owned class whose entire hierarchy implements none of the three selectors.
    // Adding `begin` and `end` before `accepts` and checking every `BOOL` return guarantees AppKit
    // never activates a partially installed controller.
    let installed = unsafe {
        let begin = mem::transmute::<
            unsafe extern "C-unwind" fn(*mut AnyObject, Sel, *mut AnyObject),
            Imp,
        >(imp_begin_preview_panel_control);
        let end = mem::transmute::<
            unsafe extern "C-unwind" fn(*mut AnyObject, Sel, *mut AnyObject),
            Imp,
        >(imp_end_preview_panel_control);
        let accepts = mem::transmute::<
            unsafe extern "C-unwind" fn(*mut AnyObject, Sel, *mut AnyObject) -> BOOL,
            Imp,
        >(imp_accepts_preview_panel_control);
        from_objc_bool(class_addMethod(
            cls.cast_mut(),
            sel_begin,
            begin,
            c"v@:@".as_ptr(),
        )) && from_objc_bool(class_addMethod(
            cls.cast_mut(),
            sel_end,
            end,
            c"v@:@".as_ptr(),
        )) && from_objc_bool(class_addMethod(
            cls.cast_mut(),
            sel_accepts,
            accepts,
            ENC_BOOL_OBJ.as_ptr(),
        ))
    };
    if !installed {
        return Err("failed to install QLPreviewPanelController methods");
    }
    INSTALLED_CLASSES.with(|list| list.borrow_mut().push(cls));
    Ok(())
}

fn ensure_controller_installed(app: &NSApplication) -> Result<(), &'static str> {
    let mut last_err = "no Rune-owned responder available for QLPreviewPanel control";
    if let Some(delegate) = app.delegate() {
        match install_controller_methods(delegate.as_ptr()) {
            Ok(()) => return Ok(()),
            Err(err) => last_err = err,
        }
    }
    if let Some(win) = app.key_window() {
        match install_controller_methods(win.as_ptr().cast::<AnyObject>()) {
            Ok(()) => return Ok(()),
            Err(err) => last_err = err,
        }
    }
    if let Some(win) = app.main_window() {
        match install_controller_methods(win.as_ptr().cast::<AnyObject>()) {
            Ok(()) => return Ok(()),
            Err(err) => last_err = err,
        }
    }
    Err(last_err)
}

fn show_on_main_thread(path_str: &str, is_dir: bool) -> Result<(), &'static str> {
    if !NSThread::is_main_thread() {
        return Err("not on the AppKit main thread");
    }
    let panel_cls = load_panel_class().ok_or("QuickLookUI.framework unavailable")?;
    let ds_ptr = data_source_ptr().ok_or("failed to allocate QLPreviewPanel data source")?;
    // SAFETY: Executing on the AppKit main thread (`NSThread::is_main_thread()` verified above).
    let app = unsafe { NSApplication::shared_application() };
    ensure_controller_installed(&app)?;
    // SAFETY: `panel_cls` is `QLPreviewPanel` and we are on the AppKit main thread.
    // `sharedPreviewPanel` returns a `+0` singleton (or nil); `Retained::retain_raw` balances its
    // lifetime for the remainder of this function.
    let panel = unsafe {
        let raw: *mut AnyObject = msg_send![panel_cls, sharedPreviewPanel];
        Retained::retain_raw(raw)
    }
    .ok_or("QLPreviewPanel.sharedPreviewPanel returned nil")?;
    let url = build_macos_file_url(path_str, is_dir).ok_or("path is not a valid file URL")?;
    // Stage the retained URL before negotiating control so `acceptsPreviewPanelControl:` returns
    // `YES` and any immediate item query during ordering sees the new URL.
    CURRENT_URL.with(|slot| {
        *slot.borrow_mut() = Some(url.clone());
    });
    let panel_ptr = panel.as_ptr();
    // SAFETY: `panel` is a retained `QLPreviewPanel` (`NSWindow` subclass) on the AppKit main
    // thread; `-isVisible` returns `BOOL`.
    let was_visible = from_objc_bool(unsafe {
        let visible: BOOL = msg_send![panel_ptr, isVisible];
        visible
    });
    // `QLPreviewPanel.updateController` is a no-op while hidden: order a hidden panel front first
    // so AppKit walks the responder chain (`acceptsPreviewPanelControl:` ->
    // `beginPreviewPanelControl:`). Keep `updateController` first when already visible.
    // SAFETY: `panel` is a retained `QLPreviewPanel` on the AppKit main thread; `updateController`,
    // `makeKeyAndOrderFront:`, `dataSource`, and `currentController` are standard `QLPreviewPanel`
    // / `NSWindow` selectors invoked with matching ABI.
    let (cur_ds, cur_controller): (*mut AnyObject, *mut AnyObject) = unsafe {
        match quick_look_acquire(was_visible) {
            QuickLookAcquire::UpdateController => {
                let (): () = msg_send![panel_ptr, updateController];
            }
            QuickLookAcquire::MakeKeyAndOrderFront => {
                let (): () =
                    msg_send![panel_ptr, makeKeyAndOrderFront: ptr::null_mut::<AnyObject>()];
            }
        }
        (msg_send![panel_ptr, dataSource], msg_send![panel_ptr, currentController])
    };
    let accepted = CONTROLLED_PANEL.with(|slot| slot.get()) == panel_ptr;
    let matches_data_source = cur_ds == ds_ptr;
    match quick_look_post_acquire(
        was_visible,
        accepted,
        matches_data_source,
        !cur_ds.is_null(),
        !cur_controller.is_null(),
    ) {
        QuickLookPostAcquire::Show { bring_to_front } => {
            // Restore the staged URL if a Rune-to-Rune controller transfer fired
            // `endPreviewPanelControl:` before `beginPreviewPanelControl:` during negotiation.
            CURRENT_URL.with(|slot| {
                let mut guard = slot.borrow_mut();
                if guard.is_none() {
                    *guard = Some(url);
                }
            });
            let zero: NSInteger = 0;
            // SAFETY: `panel` is a retained `QLPreviewPanel` on the AppKit main thread, accepted
            // via `beginPreviewPanelControl:`, and its `dataSource` was verified equal to `ds_ptr`.
            unsafe {
                let (): () = msg_send![panel_ptr, reloadData];
                let (): () = msg_send![panel_ptr, setCurrentPreviewItemIndex: zero];
                if bring_to_front {
                    let (): () =
                        msg_send![panel_ptr, makeKeyAndOrderFront: ptr::null_mut::<AnyObject>()];
                }
            }
            Ok(())
        }
        QuickLookPostAcquire::Reject { order_out, reason } => {
            CURRENT_URL.with(|slot| {
                *slot.borrow_mut() = None;
            });
            if !matches_data_source {
                CONTROLLED_PANEL.with(|slot| {
                    if slot.get() == panel_ptr {
                        slot.set(ptr::null_mut());
                    }
                });
            }
            if order_out {
                // SAFETY: `panel` is a retained `QLPreviewPanel` (`NSWindow` subclass) on the
                // AppKit main thread; it was hidden before this call and we just ordered it front.
                unsafe {
                    let (): () = msg_send![panel_ptr, orderOut: ptr::null_mut::<AnyObject>()];
                }
            }
            Err(reason)
        }
    }
}

pub(super) fn run_macos(path: PathBuf) -> Result<(), OpenPathError> {
    let resolved = resolve_path(&path);
    let meta = std::fs::metadata(&resolved).map_err(|e| OpenPathError::Failed(e.to_string()))?;
    let is_dir = meta.is_dir();
    let path_str = resolved
        .to_str()
        .ok_or_else(|| OpenPathError::Failed("path is not valid UTF-8".into()))?
        .to_owned();
    autoreleasepool(|| {
        let block = RcBlock::new(move || {
            drop(std::panic::catch_unwind(std::panic::AssertUnwindSafe(
                || {
                    autoreleasepool(|| {
                        if let Err(err) = show_on_main_thread(&path_str, is_dir) {
                            eprintln!("rune: quick_look_path({path_str}): {err}");
                        }
                    });
                },
            )));
        });
        let main = NSOperationQueue::main_queue();
        // SAFETY: `block` captures only `Send` values (`String`, `bool`) and dispatches
        // AppKit/`QLPreviewPanel` calls onto `NSOperationQueue.mainQueue`.
        unsafe { main.add_operation_with_block(&block) };
    });
    Ok(())
}
