#![cfg_attr(target_os = "macos", allow(unsafe_code))]

use std::{
    path::PathBuf,
    sync::{Arc, Mutex},
};

use super::super::{TrayEvent, TrayIcon, TraySpec};
use super::{
    dispatch_file_drop, drag_operation_for_mask, filter_local_file_urls, parse_local_file_url,
};

#[test]
fn tray_spec_accept_file_drops_defaults_false_and_toggles() {
    let icon = TrayIcon::rgba(16, 16, vec![255; 16 * 16 * 4]);
    let spec = TraySpec::new("dev.rune.drop", "Drop", icon);
    assert!(!spec.accept_file_drops);
    let enabled = spec.accept_file_drops(true);
    assert!(enabled.accept_file_drops);
    let disabled = enabled.accept_file_drops(false);
    assert!(!disabled.accept_file_drops);
}

#[test]
fn tray_event_files_dropped_is_clone_eq_and_distinct() {
    let dropped = TrayEvent::FilesDropped(vec![PathBuf::from("/tmp/a.txt")]);
    assert_eq!(dropped.clone(), TrayEvent::FilesDropped(vec![PathBuf::from("/tmp/a.txt")]));
    assert_ne!(dropped, TrayEvent::FilesDropped(vec![PathBuf::from("/tmp/b.txt")]));
    assert_ne!(dropped, TrayEvent::Activate { token: None });
    assert_ne!(dropped, TrayEvent::MenuOpened);
    assert_ne!(dropped, TrayEvent::Menu("open".into()));
    assert_ne!(dropped, TrayEvent::HostChanged(true));
    assert!(format!("{dropped:?}").contains("FilesDropped"));
}

#[test]
fn parse_local_file_url_accepts_valid_local_paths() {
    assert_eq!(
        parse_local_file_url("file:///tmp/report.pdf"),
        Some(PathBuf::from("/tmp/report.pdf"))
    );
    assert_eq!(
        parse_local_file_url("file://localhost/tmp/notes.txt"),
        Some(PathBuf::from("/tmp/notes.txt"))
    );
    assert_eq!(
        parse_local_file_url("FILE://LOCALHOST/Users/alice/My%20Doc.md"),
        Some(PathBuf::from("/Users/alice/My Doc.md"))
    );
    assert_eq!(
        parse_local_file_url("file:///Users/alice/caf%C3%A9.txt"),
        Some(PathBuf::from("/Users/alice/café.txt"))
    );
    assert_eq!(
        parse_local_file_url("file:///Users/alice/Projects/"),
        Some(PathBuf::from("/Users/alice/Projects"))
    );
    assert_eq!(parse_local_file_url("file:///"), Some(PathBuf::from("/")));
    assert_eq!(
        parse_local_file_url("file:///tmp/file%3Fname%231.txt"),
        Some(PathBuf::from("/tmp/file?name#1.txt"))
    );
    assert_eq!(
        parse_local_file_url("file:///tmp/file.txt?ignored=1#frag"),
        Some(PathBuf::from("/tmp/file.txt"))
    );
}

#[test]
fn parse_local_file_url_rejects_remote_empty_malformed_and_non_file_urls() {
    let rejected = [
        "",
        "   ",
        "/tmp/plain-path.txt",
        "relative/path.txt",
        "http://example.com/a.txt",
        "https://example.com/a.txt",
        "http://localhost/a.txt",
        "https://localhost/a.txt",
        "ftp://example.com/a.txt",
        "smb://files.local/share/a.txt",
        "data:text/plain,hello",
        "javascript:alert(1)",
        "file://",
        "file://localhost",
        "file:/tmp/missing-authority.txt",
        "file://evil.example.com/share/a.txt",
        "file://127.0.0.1/tmp/a.txt",
        "file://user@localhost/tmp/a.txt",
        "file://localhost:8080/tmp/a.txt",
        "file:///tmp/bad%2.txt",
        "file:///tmp/bad%ZZ.txt",
        "file:///tmp/nul%00.txt",
        "file:///tmp/bad%FF.txt",
        "file:///tmp/raw\0nul.txt",
        "file:///tmp/line\nbreak.txt",
        "file:///tmp/cr\r.txt",
        "file:///.file/id=6571367.1234567",
    ];
    for candidate in rejected {
        assert_eq!(parse_local_file_url(candidate), None, "must reject {candidate:?}");
    }
}

#[test]
fn filter_local_file_urls_deduplicates_and_preserves_order() {
    let urls = [
        "https://example.com/ignore.txt",
        "file:///tmp/first.txt",
        "",
        "file://localhost/tmp/first.txt",
        "file:///tmp/folder/",
        "file://evil.example.com/secret.txt",
        "file:///tmp/folder",
        "http://localhost/nope",
        "file:///tmp/second%20file.txt",
        "file:///tmp/first.txt",
    ];
    assert_eq!(
        filter_local_file_urls(urls),
        vec![
            PathBuf::from("/tmp/first.txt"),
            PathBuf::from("/tmp/folder"),
            PathBuf::from("/tmp/second file.txt"),
        ]
    );
}

#[test]
fn drag_operation_prefers_copy_then_generic_and_rejects_move_only() {
    assert_eq!(drag_operation_for_mask(0), 0);
    assert_eq!(drag_operation_for_mask(2), 0);
    assert_eq!(drag_operation_for_mask(16), 0);
    assert_eq!(drag_operation_for_mask(1 | 2 | 4 | 16), 1);
    assert_eq!(drag_operation_for_mask(4 | 16), 4);
}

#[test]
fn dispatch_file_drop_emits_once_skips_empty_and_catches_panics() {
    let events: Arc<Mutex<Vec<TrayEvent>>> = Arc::new(Mutex::new(Vec::new()));
    let cb_events = events.clone();
    let handler = move |ev: TrayEvent| cb_events.lock().unwrap().push(ev);

    dispatch_file_drop(&handler, Vec::new());
    assert!(events.lock().unwrap().is_empty());

    let paths = vec![PathBuf::from("/tmp/a.txt"), PathBuf::from("/tmp/b.txt")];
    dispatch_file_drop(&handler, paths.clone());
    assert_eq!(*events.lock().unwrap(), vec![TrayEvent::FilesDropped(paths)]);

    let panicking = |_: TrayEvent| panic!("tray drop test panic");
    dispatch_file_drop(&panicking, vec![PathBuf::from("/tmp/c.txt")]);
}

#[cfg(target_os = "macos")]
mod macos_tests {
    use std::{
        cell::{RefCell, UnsafeCell},
        ffi::{CStr, c_void},
        marker::{PhantomData, PhantomPinned},
        mem,
        path::PathBuf,
        ptr,
        rc::Rc,
        sync::{
            Arc, Mutex, OnceLock,
            atomic::{AtomicBool, Ordering},
        },
    };

    use rune_objc::app_kit::{
        NSImage, NSMenu, NSPasteboard, NSPasteboardItem, NSPasteboardTypeFileURL, NSView,
    };
    use rune_objc::foundation::{NSArray, NSKeyValueObservingOptions, NSObject, NSURL};
    use rune_objc::runtime::{class_getName, object_getClass};
    use rune_objc::{
        AnyObject, BOOL, CGPoint, CGRect, CGSize, Class, Imp, NSString, ObjcObject, RefType,
        Retained, Sel, class, from_objc_bool, ivar_ptr_mut, msg_send, msg_send_super,
        register_once, sel,
    };

    use super::super::super::{
        Handler, MacClickAction, TrayEvent, TrayIcon, TrayItem, TraySpec,
        native::{StatusItemHost, install_with_host_for_test},
    };
    use super::super::macos::{
        TrayDropRegistration, extract_local_file_paths, registered_target_count,
    };
    use crate::platform::macos::{
        has_subclass,
        test_pasteboard::{self, Board},
    };

    // TODO(rune-objc): remove bridge once platform::macos migrates
    fn as_pasteboard(board: &Board) -> &NSPasteboard {
        // SAFETY: `board` owns a live `NSPasteboard` for its borrow (`+0`).
        unsafe { &*ptr::from_ref(&**board).cast::<NSPasteboard>() }
    }

    // TODO(rune-objc): remove bridge once platform::macos migrates
    fn view_has_subclass(view: &NSView, prefix: &[u8]) -> bool {
        // SAFETY: `view` is a live `NSView` borrowed for this call (`+0`).
        let objc_view =
            unsafe { &*ptr::from_ref(view.as_any_object()).cast::<objc2::runtime::AnyObject>() };
        has_subclass(objc_view, prefix)
    }

    struct FakeDragInfoIvars {
        pasteboard: Retained<NSPasteboard>,
        source_mask: usize,
    }

    #[repr(C)]
    struct FakeDraggingInfo {
        _priv: [u8; 0],
        _opaque: UnsafeCell<PhantomData<(*const UnsafeCell<()>, PhantomPinned)>>,
    }

    // SAFETY: `FakeDraggingInfo` is a `#[repr(C)]` align-1 zero-sized opaque ObjC wrapper.
    unsafe impl RefType for FakeDraggingInfo {}
    // SAFETY: `FakeDraggingInfo` represents a live `RuneTrayTestDraggingInfo` instance.
    unsafe impl ObjcObject for FakeDraggingInfo {}

    impl FakeDraggingInfo {
        fn class() -> &'static Class {
            static CLS: OnceLock<&'static Class> = OnceLock::new();
            register_once(&CLS, class!(NSObject), c"RuneTrayTestDraggingInfo", |b| {
                // SAFETY: `_state` holds a `Box<FakeDragInfoIvars>` pointer reclaimed in `dealloc`.
                assert!(unsafe { b.add_ivar::<*mut c_void>(c"_state", c"^v") });
                // SAFETY: signatures match `NSDraggingInfo` and `dealloc` selector encodings.
                unsafe {
                    let pb = mem::transmute::<
                        unsafe extern "C-unwind" fn(*mut AnyObject, Sel) -> *mut AnyObject,
                        Imp,
                    >(fake_drag_pasteboard);
                    let mask = mem::transmute::<
                        unsafe extern "C-unwind" fn(*mut AnyObject, Sel) -> usize,
                        Imp,
                    >(fake_drag_mask);
                    let dealloc = mem::transmute::<
                        unsafe extern "C-unwind" fn(*mut AnyObject, Sel),
                        Imp,
                    >(fake_drag_dealloc);
                    assert!(b.add_method(sel!(draggingPasteboard), pb, c"@@:"));
                    assert!(b.add_method(sel!(draggingSourceOperationMask), mask, c"Q@:"));
                    assert!(b.add_method(sel!(dealloc), dealloc, c"v@:"));
                }
            })
        }

        fn ivars(&self) -> &FakeDragInfoIvars {
            // SAFETY: `_state` is initialized once in `make_drag_info` and freed in `dealloc`.
            unsafe {
                let slot =
                    ivar_ptr_mut::<*mut c_void>(ptr::from_ref(self).cast_mut().cast(), c"_state")
                        .expect("missing _state ivar");
                &*ptr::read(slot).cast::<FakeDragInfoIvars>()
            }
        }
    }

    unsafe extern "C-unwind" fn fake_drag_pasteboard(
        this: *mut AnyObject,
        _cmd: Sel,
    ) -> *mut AnyObject {
        // SAFETY: `this` is a live `RuneTrayTestDraggingInfo`.
        let info = unsafe { &*this.cast::<FakeDraggingInfo>() };
        info.ivars().pasteboard.as_objc_ptr()
    }

    unsafe extern "C-unwind" fn fake_drag_mask(this: *mut AnyObject, _cmd: Sel) -> usize {
        // SAFETY: `this` is a live `RuneTrayTestDraggingInfo`.
        let info = unsafe { &*this.cast::<FakeDraggingInfo>() };
        info.ivars().source_mask
    }

    unsafe extern "C-unwind" fn fake_drag_dealloc(this: *mut AnyObject, _cmd: Sel) {
        // SAFETY: `dealloc` runs once on `RuneTrayTestDraggingInfo`; forward to `NSObject`.
        unsafe {
            if let Some(slot) = ivar_ptr_mut::<*mut c_void>(this, c"_state") {
                let raw = ptr::replace(slot, ptr::null_mut());
                if !raw.is_null() {
                    drop(Box::from_raw(raw.cast::<FakeDragInfoIvars>()));
                }
            }
            let (): () = msg_send_super![this, class!(NSObject), dealloc];
        }
    }

    fn make_drag_info(pb: &NSPasteboard, source_mask: usize) -> Retained<FakeDraggingInfo> {
        // SAFETY: `pb` is a live `NSPasteboard`.
        let pasteboard = unsafe { Retained::retain_raw(pb.as_ptr()) }.expect("retain NSPasteboard");
        let ivars = FakeDragInfoIvars { pasteboard, source_mask };
        let cls = FakeDraggingInfo::class();
        // SAFETY: `alloc`/`init` on `RuneTrayTestDraggingInfo` returns `+1` or null.
        let raw: *mut AnyObject = unsafe {
            let alloc: *mut AnyObject = msg_send![cls, alloc];
            msg_send![alloc, init]
        };
        // SAFETY: `raw` is `+1` retained.
        let info: Retained<FakeDraggingInfo> =
            unsafe { Retained::from_retained(raw.cast()) }.expect("FakeDraggingInfo alloc/init");
        let boxed = Box::into_raw(Box::new(ivars)).cast::<c_void>();
        // SAFETY: `_state` is a registered ivar; `dealloc` frees `boxed` once.
        unsafe {
            let slot = ivar_ptr_mut::<*mut c_void>(info.as_ptr().cast(), c"_state")
                .expect("missing _state ivar");
            ptr::write(slot, boxed);
        }
        info
    }

    fn write_items(pb: &NSPasteboard, items: &[(&str, &str)]) {
        pb.clear_contents();
        let retained: Vec<Retained<NSPasteboardItem>> = items
            .iter()
            .map(|(ty, value)| {
                let item = NSPasteboardItem::new();
                assert!(item.set_string_for_type(&NSString::from_str(value), &NSString::from_str(ty)));
                item
            })
            .collect();
        let ptrs: Vec<*const AnyObject> =
            retained.iter().map(|i| i.as_objc_ptr().cast_const()).collect();
        // SAFETY: every pointer is a live `NSPasteboardItem`.
        let array = unsafe { NSArray::from_ptrs(&ptrs) };
        // SAFETY: every element conforms to `NSPasteboardWriting`.
        assert!(unsafe { pb.write_objects(&array) });
    }

    fn board_with_items(items: &[(&str, &str)]) -> Option<Board> {
        let pb = test_pasteboard::unique()?;
        write_items(as_pasteboard(&pb), items);
        Some(pb)
    }

    fn registered_types(view: &NSView) -> Vec<String> {
        let types = view.registered_dragged_types();
        (0..types.count())
            .filter_map(|i| types.object_at_index(i))
            // SAFETY: `registeredDraggedTypes` contains `NSString` (`NSPasteboardType`) elements.
            .map(|obj| unsafe { NSString::read_ptr(obj.as_ptr().cast_const()) })
            .collect()
    }

    #[test]
    fn macos_pasteboard_extracts_local_and_reference_file_urls_and_rejects_remote() {
        let Some(pb) = test_pasteboard::unique() else { return };
        let pb_ref = as_pasteboard(&pb);
        let tmp =
            std::env::temp_dir().join(format!("rune-tray-drop-ref-{}.txt", std::process::id()));
        std::fs::write(&tmp, b"untouched").expect("create temp drop file");
        let tmp_url = NSURL::file_url_with_path(&NSString::from_str(&tmp.to_string_lossy()));
        let expected_tmp = std::fs::canonicalize(&tmp).expect("canonicalize temp drop file");
        let ref_str = tmp_url
            .file_reference_url()
            .expect("fileReferenceURL for existing temp file")
            .absolute_string()
            .expect("absoluteString")
            .to_string();
        assert!(ref_str.contains("/.file/id="), "expected file reference URL, got {ref_str}");

        let file_url_type = "public.file-url";
        write_items(
            pb_ref,
            &[
                (file_url_type, "https://example.com/nope.txt"),
                (file_url_type, ref_str.as_str()),
                (file_url_type, "file:///tmp/my%20file.txt"),
                (file_url_type, "file://localhost/tmp/my%20file.txt"),
                (file_url_type, "file://evil.example.com/share/nope.txt"),
                ("public.utf8-plain-text", "plain text"),
            ],
        );

        let paths = extract_local_file_paths(pb_ref);
        std::fs::remove_file(&tmp).ok();
        assert_eq!(paths, vec![expected_tmp, PathBuf::from("/tmp/my file.txt")]);
    }

    #[test]
    fn macos_drop_registration_delivers_local_files_rejects_remote_and_unregisters_on_drop() {
        crate::testing::on_main();
    }

    // TODO(rune-objc): remove MainThreadMarker parameter once testing::register_main_thread_tests migrates
    fn macos_drop_registration_delivers_local_files_rejects_remote_and_unregisters_on_drop_on_main(
        _mtm: objc2::MainThreadMarker,
    ) {
        let frame = CGRect {
            origin: CGPoint { x: 0.0, y: 0.0 },
            size: CGSize { width: 28.0, height: 22.0 },
        };
        // SAFETY: `on_main` runs this body on the macOS main thread.
        let view = unsafe { NSView::with_frame(frame) };
        let events: Arc<Mutex<Vec<TrayEvent>>> = Arc::new(Mutex::new(Vec::new()));
        let cb_events = events.clone();
        let reg = TrayDropRegistration::install(
            &view,
            Arc::new(move |ev| cb_events.lock().unwrap().push(ev)),
        );
        assert!(!reg.is_overlay_subview());
        assert!(view_has_subclass(&view, b"RuneTrayDrop_"));
        // SAFETY: `NSPasteboardTypeFileURL` is an immutable AppKit `NSString *` constant.
        let file_url_name = unsafe { NSString::read_ptr(NSPasteboardTypeFileURL) };
        assert_eq!(registered_types(&view), vec![file_url_name.clone()]);
        assert!(registered_target_count() >= 1);

        if let Some(remote_pb) = board_with_items(&[
            ("public.file-url", "https://example.com/a.txt"),
            ("public.file-url", "file://evil.example.com/b.txt"),
            ("public.utf8-plain-text", "hello"),
        ]) {
            let info = make_drag_info(as_pasteboard(&remote_pb), 1 | 4 | 16);
            // SAFETY: invoking `NSDraggingDestination` selectors on subclassed `NSView` on main thread.
            unsafe {
                let entered: usize = msg_send![&view, draggingEntered: info.as_ptr()];
                let updated: usize = msg_send![&view, draggingUpdated: info.as_ptr()];
                let prepared: BOOL = msg_send![&view, prepareForDragOperation: info.as_ptr()];
                let performed: BOOL = msg_send![&view, performDragOperation: info.as_ptr()];
                assert_eq!(entered, 0);
                assert_eq!(updated, 0);
                assert!(!from_objc_bool(prepared));
                assert!(!from_objc_bool(performed));
            }
            assert!(events.lock().unwrap().is_empty());
        }

        if let Some(local_pb) = board_with_items(&[
            ("public.file-url", "file:///tmp/one.txt"),
            ("public.file-url", "file:///tmp/two%20files.txt"),
            ("public.file-url", "file://localhost/tmp/one.txt"),
            ("public.file-url", "https://evil.example/skip"),
        ]) {
            let move_only = make_drag_info(as_pasteboard(&local_pb), 16);
            // SAFETY: invoking `NSDraggingDestination` selectors on subclassed `NSView` on main thread.
            unsafe {
                let entered: usize = msg_send![&view, draggingEntered: move_only.as_ptr()];
                let performed: BOOL = msg_send![&view, performDragOperation: move_only.as_ptr()];
                assert_eq!(entered, 0);
                assert!(!from_objc_bool(performed));
            }
            assert!(events.lock().unwrap().is_empty());

            let copy_info = make_drag_info(as_pasteboard(&local_pb), 1 | 4 | 16);
            // SAFETY: invoking `NSDraggingDestination` selectors on subclassed `NSView` on main thread.
            unsafe {
                let entered: usize = msg_send![&view, draggingEntered: copy_info.as_ptr()];
                let updated: usize = msg_send![&view, draggingUpdated: copy_info.as_ptr()];
                let periodic: BOOL = msg_send![&view, wantsPeriodicDraggingUpdates];
                let prepared: BOOL = msg_send![&view, prepareForDragOperation: copy_info.as_ptr()];
                let performed: BOOL = msg_send![&view, performDragOperation: copy_info.as_ptr()];
                assert_eq!(entered, 1);
                assert_eq!(updated, 1);
                assert!(!from_objc_bool(periodic));
                assert!(from_objc_bool(prepared));
                assert!(from_objc_bool(performed));
            }
            assert_eq!(
                *events.lock().unwrap(),
                vec![TrayEvent::FilesDropped(vec![
                    PathBuf::from("/tmp/one.txt"),
                    PathBuf::from("/tmp/two files.txt"),
                ])]
            );

            // Dropping the registration unregisters dragged types and stops future drops.
            drop(reg);
            assert!(registered_types(&view).is_empty());
            // SAFETY: invoking `NSDraggingDestination` selectors on unregistered view on main thread.
            unsafe {
                let entered: usize = msg_send![&view, draggingEntered: copy_info.as_ptr()];
                let performed: BOOL = msg_send![&view, performDragOperation: copy_info.as_ptr()];
                assert_eq!(entered, 0);
                assert!(!from_objc_bool(performed));
            }
            assert_eq!(events.lock().unwrap().len(), 1);

            // Re-enabling after drop works and a panicking callback is caught across ObjC FFI.
            let panic_reg =
                TrayDropRegistration::install(&view, Arc::new(|_| panic!("tray drop FFI panic")));
            assert_eq!(registered_types(&view), vec![file_url_name]);
            // SAFETY: invoking `-performDragOperation:` with a panicking Rust callback.
            let performed: BOOL =
                unsafe { msg_send![&view, performDragOperation: copy_info.as_ptr()] };
            assert!(from_objc_bool(performed));
            drop(panic_reg);
            assert!(registered_types(&view).is_empty());

            // Dropping registration synchronously inside the callback must not conflict with borrows.
            thread_local! {
                static REENTRANT_DROP_REG: RefCell<Option<TrayDropRegistration>> =
                    const { RefCell::new(None) };
            }
            struct ClearReentrantDropReg;
            impl Drop for ClearReentrantDropReg {
                fn drop(&mut self) {
                    let removed = REENTRANT_DROP_REG.with(|cell| cell.borrow_mut().take());
                    drop(removed);
                }
            }
            let reentrant_guard = ClearReentrantDropReg;
            let called = Arc::new(AtomicBool::new(false));
            let cb_called = called.clone();
            let reentrant_reg = TrayDropRegistration::install(
                &view,
                Arc::new(move |ev| {
                    assert!(matches!(ev, TrayEvent::FilesDropped(_)));
                    let removed = REENTRANT_DROP_REG.with(|cell| cell.borrow_mut().take());
                    drop(removed);
                    cb_called.store(true, Ordering::SeqCst);
                }),
            );
            REENTRANT_DROP_REG.with(|cell| {
                *cell.borrow_mut() = Some(reentrant_reg);
            });
            // SAFETY: invoking `-performDragOperation:` on main thread; callback drops registration.
            let performed: BOOL =
                unsafe { msg_send![&view, performDragOperation: copy_info.as_ptr()] };
            assert!(from_objc_bool(performed));
            assert!(called.load(Ordering::SeqCst));
            assert!(registered_types(&view).is_empty());
            drop(reentrant_guard);
        } else {
            drop(reg);
            assert!(registered_types(&view).is_empty());
        }
    }

    #[test]
    fn macos_kvo_observed_view_uses_transparent_overlay_subview_and_cleans_up() {
        crate::testing::on_main();
    }

    fn macos_kvo_observed_view_uses_transparent_overlay_subview_and_cleans_up_on_main(
        _mtm: objc2::MainThreadMarker,
    ) {
        let frame = CGRect {
            origin: CGPoint { x: 0.0, y: 0.0 },
            size: CGSize { width: 28.0, height: 22.0 },
        };
        // SAFETY: `on_main` runs this body on the macOS main thread.
        let view = unsafe { NSView::with_frame(frame) };
        let observer = NSObject::new();
        let key = NSString::from_str("alphaValue");
        // SAFETY: `view` and `observer` are live AppKit/Foundation objects; balanced before drop.
        unsafe {
            view.add_observer_for_key_path(
                observer.as_any_object(),
                &key,
                NSKeyValueObservingOptions::empty(),
                ptr::null_mut(),
            );
        }
        // Read the runtime `isa` via `object_getClass` because Foundation KVO overrides `-class`
        // to hide `NSKVONotifying_*`.
        // SAFETY: `view` is a live `NSView` instance.
        let kvo_class = unsafe { object_getClass(view.as_objc_ptr()) };
        assert!(!kvo_class.is_null());
        // SAFETY: `kvo_class` is a valid registered `Class`.
        let kvo_name = unsafe { CStr::from_ptr(class_getName(kvo_class)) }.to_bytes();
        assert!(kvo_name.starts_with(b"NSKVONotifying_"));

        let events: Arc<Mutex<Vec<TrayEvent>>> = Arc::new(Mutex::new(Vec::new()));
        let cb_events = events.clone();
        let reg = TrayDropRegistration::install(
            &view,
            Arc::new(move |ev| cb_events.lock().unwrap().push(ev)),
        );
        // SAFETY: `view` is a live `NSView` instance.
        let after_class = unsafe { object_getClass(view.as_objc_ptr()) };
        assert!(ptr::eq(after_class, kvo_class), "KVO class must stay on top");
        assert!(reg.is_overlay_subview());
        assert_eq!(view.subviews().count(), 1);
        // SAFETY: `reg.target_view()` is a live `NSView`.
        let overlay =
            unsafe { Retained::retain_raw(reg.target_view().as_ptr()) }.expect("retain overlay");
        // SAFETY: `-hitTest:` returns nullable `NSView *`.
        let hit: *mut NSView = unsafe { msg_send![&overlay, hitTest: CGPoint { x: 5.0, y: 5.0 }] };
        assert!(hit.is_null());
        // SAFETY: `-isAccessibilityElement` returns `BOOL` on `NSView`.
        let is_a11y: BOOL = unsafe { msg_send![&overlay, isAccessibilityElement] };
        assert!(!from_objc_bool(is_a11y));

        if let Some(pb) = board_with_items(&[("public.file-url", "file:///tmp/kvo-drop.txt")]) {
            let info = make_drag_info(as_pasteboard(&pb), 1);
            // SAFETY: invoking `NSDraggingDestination` selectors on overlay subview on main thread.
            unsafe {
                let entered: usize = msg_send![&overlay, draggingEntered: info.as_ptr()];
                let performed: BOOL = msg_send![&overlay, performDragOperation: info.as_ptr()];
                assert_eq!(entered, 1);
                assert!(from_objc_bool(performed));
            }
            assert_eq!(
                *events.lock().unwrap(),
                vec![TrayEvent::FilesDropped(vec![PathBuf::from("/tmp/kvo-drop.txt")])]
            );
        }

        drop(reg);
        assert_eq!(view.subviews().count(), 0);
        assert!(registered_types(&overlay).is_empty());

        // SAFETY: balances `add_observer_for_key_path` above before dropping `view`.
        unsafe { view.remove_observer_for_key_path(observer.as_any_object(), &key) };
    }

    #[test]
    fn macos_tray_spec_wires_file_drops_opt_in_and_preserves_click_and_menu() {
        crate::testing::on_main();
    }

    fn macos_tray_spec_wires_file_drops_opt_in_and_preserves_click_and_menu_on_main(
        _mtm: objc2::MainThreadMarker,
    ) {
        struct SpyHost {
            log: Rc<RefCell<Vec<bool>>>,
            drop_handler: RefCell<Option<Handler>>,
            popped_menus: Rc<RefCell<Vec<Retained<NSMenu>>>>,
        }
        impl StatusItemHost for SpyHost {
            fn set_image(&self, _image: &NSImage) {}
            fn set_title(&self, _title: &str) {}
            fn set_tooltip(&self, _tooltip: Option<&str>) {}
            fn set_accessibility(&self, _identifier: Option<&str>, _label: Option<&str>) {}
            fn set_highlighted(&self, _highlighted: bool) {}
            fn screen_rect(&self) -> Option<[i32; 4]> {
                None
            }
            fn set_menu(&self, _menu: Option<&NSMenu>) {}
            fn pop_up_menu(&self, menu: &NSMenu) {
                // SAFETY: `menu` is a live `NSMenu`.
                let retained = unsafe { Retained::retain_raw(menu.as_ptr()) }.expect("retain menu");
                self.popped_menus.borrow_mut().push(retained);
            }
            fn set_accept_file_drops(&self, on_event: Option<Handler>) {
                self.log.borrow_mut().push(on_event.is_some());
                *self.drop_handler.borrow_mut() = on_event;
            }
            fn remove(&self) {
                if self.drop_handler.borrow_mut().take().is_some() {
                    self.log.borrow_mut().push(false);
                }
            }
        }

        // Default (accept_file_drops = false): never registers drag destination.
        let off_log = Rc::new(RefCell::new(Vec::new()));
        let off_popped = Rc::new(RefCell::new(Vec::new()));
        let off_host: Rc<dyn StatusItemHost> = Rc::new(SpyHost {
            log: off_log.clone(),
            drop_handler: RefCell::new(None),
            popped_menus: off_popped.clone(),
        });
        let off_spec = TraySpec::new(
            "dev.rune.drop.off",
            "Drop Off",
            TrayIcon::rgba(16, 16, vec![255; 16 * 16 * 4]),
        );
        let (off_native, _) =
            install_with_host_for_test(off_spec, Arc::new(|_| {}), off_host).unwrap();
        assert!(off_log.borrow().is_empty());
        drop(off_native);
        assert!(off_log.borrow().is_empty());

        // Opt-in (accept_file_drops = true): enables drops, keeps click + menu working, cleans up on drop.
        let on_log = Rc::new(RefCell::new(Vec::new()));
        let on_popped = Rc::new(RefCell::new(Vec::new()));
        let on_host: Rc<dyn StatusItemHost> = Rc::new(SpyHost {
            log: on_log.clone(),
            drop_handler: RefCell::new(None),
            popped_menus: on_popped.clone(),
        });
        let events: Arc<Mutex<Vec<TrayEvent>>> = Arc::new(Mutex::new(Vec::new()));
        let cb_events = events.clone();
        let on_spec = TraySpec::new(
            "dev.rune.drop.on",
            "Drop On",
            TrayIcon::rgba(16, 16, vec![255; 16 * 16 * 4]),
        )
        .accept_file_drops(true)
        .menu(vec![TrayItem::action("open", "Open")]);
        let (on_native, click) = install_with_host_for_test(
            on_spec,
            Arc::new(move |ev| cb_events.lock().unwrap().push(ev)),
            on_host,
        )
        .unwrap();
        assert_eq!(*on_log.borrow(), vec![true]);

        click(MacClickAction::Activate);
        click(MacClickAction::ShowMenu);
        assert_eq!(on_popped.borrow().len(), 1);
        assert_eq!(
            *events.lock().unwrap(),
            vec![TrayEvent::Activate { token: None }, TrayEvent::MenuOpened]
        );

        drop(on_native);
        assert_eq!(*on_log.borrow(), vec![true, false]);
    }

    crate::testing::register_main_thread_tests! {
        macos_drop_registration_delivers_local_files_rejects_remote_and_unregisters_on_drop => macos_drop_registration_delivers_local_files_rejects_remote_and_unregisters_on_drop_on_main,
        macos_kvo_observed_view_uses_transparent_overlay_subview_and_cleans_up => macos_kvo_observed_view_uses_transparent_overlay_subview_and_cleans_up_on_main,
        macos_tray_spec_wires_file_drops_opt_in_and_preserves_click_and_menu => macos_tray_spec_wires_file_drops_opt_in_and_preserves_click_and_menu_on_main,
    }
}
