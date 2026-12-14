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
        cell::RefCell,
        path::PathBuf,
        rc::Rc,
        sync::{
            Arc, Mutex,
            atomic::{AtomicBool, Ordering},
        },
    };

    use objc2::{
        DefinedClass, MainThreadMarker, MainThreadOnly, Message, define_class, msg_send,
        rc::Retained,
        runtime::{AnyObject, Bool, ProtocolObject},
    };
    use objc2_app_kit::{
        NSImage, NSMenu, NSPasteboard, NSPasteboardItem, NSPasteboardType,
        NSPasteboardTypeFileURL, NSPasteboardWriting, NSView,
    };
    use objc2_core_foundation::{CGPoint, CGRect, CGSize};
    use objc2_foundation::{NSArray, NSObject, NSString, NSURL};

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

    struct FakeDragInfoIvars {
        pasteboard: Retained<NSPasteboard>,
        source_mask: usize,
    }

    define_class!(
        #[unsafe(super(NSObject))]
        #[thread_kind = MainThreadOnly]
        #[name = "RuneTrayTestDraggingInfo"]
        #[ivars = FakeDragInfoIvars]
        struct FakeDraggingInfo;

        impl FakeDraggingInfo {
            #[unsafe(method(draggingPasteboard))]
            fn dragging_pasteboard(&self) -> *mut AnyObject {
                Retained::as_ptr(&self.ivars().pasteboard).cast::<AnyObject>().cast_mut()
            }

            #[unsafe(method(draggingSourceOperationMask))]
            fn dragging_source_operation_mask(&self) -> usize {
                self.ivars().source_mask
            }
        }
    );

    fn make_drag_info(
        mtm: MainThreadMarker,
        pb: &NSPasteboard,
        source_mask: usize,
    ) -> Retained<FakeDraggingInfo> {
        let ivars = FakeDragInfoIvars { pasteboard: pb.retain(), source_mask };
        // SAFETY: main-thread `NSObject` initialization immediately following `set_ivars`.
        unsafe { msg_send![super(mtm.alloc::<FakeDraggingInfo>().set_ivars(ivars)), init] }
    }

    fn board_with_items(items: &[(&str, &str)]) -> Option<Board> {
        let pb = test_pasteboard::unique()?;
        pb.clearContents();
        let objects: Vec<Retained<ProtocolObject<dyn NSPasteboardWriting>>> = items
            .iter()
            .map(|(ty, value)| {
                let item = NSPasteboardItem::new();
                assert!(item.setString_forType(&NSString::from_str(value), &NSString::from_str(ty)));
                ProtocolObject::from_retained(item)
            })
            .collect();
        assert!(pb.writeObjects(&NSArray::from_retained_slice(&objects)));
        Some(pb)
    }

    fn registered_types(view: &NSView) -> Vec<String> {
        // SAFETY: `-registeredDraggedTypes` returns an `NSArray<NSPasteboardType>` on main thread.
        let types: Retained<NSArray<NSPasteboardType>> =
            unsafe { msg_send![view, registeredDraggedTypes] };
        types.iter().map(|t| t.to_string()).collect()
    }

    #[test]
    fn macos_pasteboard_extracts_local_and_reference_file_urls_and_rejects_remote() {
        let Some(pb) = test_pasteboard::unique() else { return };
        let tmp = std::env::temp_dir()
            .join(format!("rune-tray-drop-ref-{}.txt", std::process::id()));
        std::fs::write(&tmp, b"untouched").expect("create temp drop file");
        let tmp_url = NSURL::fileURLWithPath(&NSString::from_str(&tmp.to_string_lossy()));
        let expected_tmp = std::fs::canonicalize(&tmp).expect("canonicalize temp drop file");
        // SAFETY: `-[NSURL fileReferenceURL]` returns an optional `NSURL` for a local file URL.
        let ref_url: Option<Retained<NSURL>> = unsafe { msg_send![&*tmp_url, fileReferenceURL] };
        let ref_str = ref_url
            .expect("fileReferenceURL for existing temp file")
            .absoluteString()
            .expect("absoluteString")
            .to_string();
        assert!(ref_str.contains("/.file/id="), "expected file reference URL, got {ref_str}");

        pb.clearContents();
        let file_url_type = "public.file-url";
        let raw_items = [
            (file_url_type, "https://example.com/nope.txt"),
            (file_url_type, ref_str.as_str()),
            (file_url_type, "file:///tmp/my%20file.txt"),
            (file_url_type, "file://localhost/tmp/my%20file.txt"),
            (file_url_type, "file://evil.example.com/share/nope.txt"),
            ("public.utf8-plain-text", "plain text"),
        ];
        let objects: Vec<Retained<ProtocolObject<dyn NSPasteboardWriting>>> = raw_items
            .iter()
            .map(|(ty, val)| {
                let item = NSPasteboardItem::new();
                assert!(item.setString_forType(&NSString::from_str(val), &NSString::from_str(ty)));
                ProtocolObject::from_retained(item)
            })
            .collect();
        assert!(pb.writeObjects(&NSArray::from_retained_slice(&objects)));

        let paths = extract_local_file_paths(&pb);
        std::fs::remove_file(&tmp).ok();
        assert_eq!(paths, vec![expected_tmp, PathBuf::from("/tmp/my file.txt")]);
    }

    #[test]
    fn macos_drop_registration_delivers_local_files_rejects_remote_and_unregisters_on_drop() {
        crate::testing::on_main();
    }

    fn macos_drop_registration_delivers_local_files_rejects_remote_and_unregisters_on_drop_on_main(
        mtm: MainThreadMarker,
    ) {
        let frame = CGRect {
            origin: CGPoint { x: 0.0, y: 0.0 },
            size: CGSize { width: 28.0, height: 22.0 },
        };
        let view = NSView::initWithFrame(mtm.alloc(), frame);
        let events: Arc<Mutex<Vec<TrayEvent>>> = Arc::new(Mutex::new(Vec::new()));
        let cb_events = events.clone();
        let reg = TrayDropRegistration::install(
            mtm,
            &view,
            Arc::new(move |ev| cb_events.lock().unwrap().push(ev)),
        );
        assert!(!reg.is_overlay_subview());
        assert!(has_subclass(&view, b"RuneTrayDrop_"));
        // SAFETY: `NSPasteboardTypeFileURL` is an immutable AppKit static constant.
        let file_url_name = unsafe { NSPasteboardTypeFileURL }.to_string();
        assert_eq!(registered_types(&view), vec![file_url_name.clone()]);
        assert!(registered_target_count() >= 1);

        if let Some(remote_pb) = board_with_items(&[
            ("public.file-url", "https://example.com/a.txt"),
            ("public.file-url", "file://evil.example.com/b.txt"),
            ("public.utf8-plain-text", "hello"),
        ]) {
            let info = make_drag_info(mtm, &remote_pb, 1 | 4 | 16);
            // SAFETY: invoking `NSDraggingDestination` selectors on subclassed `NSView` on main thread.
            unsafe {
                let entered: usize = msg_send![&*view, draggingEntered: &*info];
                let updated: usize = msg_send![&*view, draggingUpdated: &*info];
                let prepared: Bool = msg_send![&*view, prepareForDragOperation: &*info];
                let performed: Bool = msg_send![&*view, performDragOperation: &*info];
                assert_eq!(entered, 0);
                assert_eq!(updated, 0);
                assert!(!prepared.as_bool());
                assert!(!performed.as_bool());
            }
            assert!(events.lock().unwrap().is_empty());
        }

        if let Some(local_pb) = board_with_items(&[
            ("public.file-url", "file:///tmp/one.txt"),
            ("public.file-url", "file:///tmp/two%20files.txt"),
            ("public.file-url", "file://localhost/tmp/one.txt"),
            ("public.file-url", "https://evil.example/skip"),
        ]) {
            let move_only = make_drag_info(mtm, &local_pb, 16);
            // SAFETY: invoking `NSDraggingDestination` selectors on subclassed `NSView` on main thread.
            unsafe {
                let entered: usize = msg_send![&*view, draggingEntered: &*move_only];
                let performed: Bool = msg_send![&*view, performDragOperation: &*move_only];
                assert_eq!(entered, 0);
                assert!(!performed.as_bool());
            }
            assert!(events.lock().unwrap().is_empty());

            let copy_info = make_drag_info(mtm, &local_pb, 1 | 4 | 16);
            // SAFETY: invoking `NSDraggingDestination` selectors on subclassed `NSView` on main thread.
            unsafe {
                let entered: usize = msg_send![&*view, draggingEntered: &*copy_info];
                let updated: usize = msg_send![&*view, draggingUpdated: &*copy_info];
                let periodic: Bool = msg_send![&*view, wantsPeriodicDraggingUpdates];
                let prepared: Bool = msg_send![&*view, prepareForDragOperation: &*copy_info];
                let performed: Bool = msg_send![&*view, performDragOperation: &*copy_info];
                assert_eq!(entered, 1);
                assert_eq!(updated, 1);
                assert!(!periodic.as_bool());
                assert!(prepared.as_bool());
                assert!(performed.as_bool());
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
                let entered: usize = msg_send![&*view, draggingEntered: &*copy_info];
                let performed: Bool = msg_send![&*view, performDragOperation: &*copy_info];
                assert_eq!(entered, 0);
                assert!(!performed.as_bool());
            }
            assert_eq!(events.lock().unwrap().len(), 1);

            // Re-enabling after drop works and a panicking callback is caught across ObjC FFI.
            let panic_reg = TrayDropRegistration::install(
                mtm,
                &view,
                Arc::new(|_| panic!("tray drop FFI panic")),
            );
            assert_eq!(registered_types(&view), vec![file_url_name]);
            // SAFETY: invoking `-performDragOperation:` with a panicking Rust callback.
            let performed: Bool = unsafe { msg_send![&*view, performDragOperation: &*copy_info] };
            assert!(performed.as_bool());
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
                mtm,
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
            let performed: Bool = unsafe { msg_send![&*view, performDragOperation: &*copy_info] };
            assert!(performed.as_bool());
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
        mtm: MainThreadMarker,
    ) {
        let frame = CGRect {
            origin: CGPoint { x: 0.0, y: 0.0 },
            size: CGSize { width: 28.0, height: 22.0 },
        };
        let view = NSView::initWithFrame(mtm.alloc(), frame);
        let observer = NSObject::new();
        let key = NSString::from_str("alphaValue");
        // SAFETY: `view` and `observer` are live AppKit/Foundation objects on the main thread.
        unsafe {
            let _: () = msg_send![
                &*view,
                addObserver: &*observer,
                forKeyPath: &*key,
                options: 0usize,
                context: std::ptr::null_mut::<std::ffi::c_void>()
            ];
        }
        // Read the runtime `isa` via `AnyObject::class` (`object_getClass`) because Foundation
        // KVO overrides `-class` (`NSObjectProtocol::class`) to hide `NSKVONotifying_*`.
        let view_obj: &AnyObject = &view;
        let kvo_class = view_obj.class();
        assert!(kvo_class.name().to_bytes().starts_with(b"NSKVONotifying_"));

        let events: Arc<Mutex<Vec<TrayEvent>>> = Arc::new(Mutex::new(Vec::new()));
        let cb_events = events.clone();
        let reg = TrayDropRegistration::install(
            mtm,
            &view,
            Arc::new(move |ev| cb_events.lock().unwrap().push(ev)),
        );
        assert!(std::ptr::eq(view_obj.class(), kvo_class), "KVO class must stay on top");
        assert!(reg.is_overlay_subview());
        assert_eq!(view.subviews().count(), 1);
        let overlay = reg.target_view().retain();
        assert!(overlay.hitTest(CGPoint { x: 5.0, y: 5.0 }).is_none());
        // SAFETY: `-isAccessibilityElement` returns `bool` on `NSView`.
        let is_a11y: bool = unsafe { msg_send![&*overlay, isAccessibilityElement] };
        assert!(!is_a11y);

        if let Some(pb) = board_with_items(&[("public.file-url", "file:///tmp/kvo-drop.txt")]) {
            let info = make_drag_info(mtm, &pb, 1);
            // SAFETY: invoking `NSDraggingDestination` selectors on overlay subview on main thread.
            unsafe {
                let entered: usize = msg_send![&*overlay, draggingEntered: &*info];
                let performed: Bool = msg_send![&*overlay, performDragOperation: &*info];
                assert_eq!(entered, 1);
                assert!(performed.as_bool());
            }
            assert_eq!(
                *events.lock().unwrap(),
                vec![TrayEvent::FilesDropped(vec![PathBuf::from("/tmp/kvo-drop.txt")])]
            );
        }

        drop(reg);
        assert_eq!(view.subviews().count(), 0);
        assert!(registered_types(&overlay).is_empty());

        // SAFETY: balances `addObserver:forKeyPath:options:context:` above before dropping `view`.
        unsafe {
            let _: () = msg_send![&*view, removeObserver: &*observer, forKeyPath: &*key];
        }
    }

    #[test]
    fn macos_tray_spec_wires_file_drops_opt_in_and_preserves_click_and_menu() {
        crate::testing::on_main();
    }

    fn macos_tray_spec_wires_file_drops_opt_in_and_preserves_click_and_menu_on_main(
        mtm: MainThreadMarker,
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
            fn screen_rect(&self, _mtm: MainThreadMarker) -> Option<[i32; 4]> {
                None
            }
            fn set_menu(&self, _menu: Option<&NSMenu>) {}
            fn pop_up_menu(&self, menu: &NSMenu) {
                self.popped_menus.borrow_mut().push(Retained::from(menu));
            }
            fn set_accept_file_drops(&self, _mtm: MainThreadMarker, on_event: Option<Handler>) {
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
            install_with_host_for_test(mtm, off_spec, Arc::new(|_| {}), off_host).unwrap();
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
            mtm,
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