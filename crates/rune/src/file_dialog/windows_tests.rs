use super::*;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::task::Wake;
use rune_win32::Win32::UI::Shell::{FOS_FILEMUSTEXIST, FOS_NOCHANGEDIR, FOS_OVERWRITEPROMPT, FOS_PATHMUSTEXIST};

#[test]
fn dialog_options_default_omits_dont_add_to_recent_and_preserves_base_flags() {
    let base = FOS_PATHMUSTEXIST | FOS_FILEMUSTEXIST | FOS_NOCHANGEDIR;
    let options = FileDialogOptions::default();
    let flags = dialog_options(base, FileDialogKind::Open, false, &options);
    assert_eq!(flags & FOS_FORCEFILESYSTEM, FOS_FORCEFILESYSTEM);
    assert_eq!(flags & FOS_PATHMUSTEXIST, FOS_PATHMUSTEXIST);
    assert_eq!(flags & FOS_FILEMUSTEXIST, FOS_FILEMUSTEXIST);
    assert_eq!(flags & FOS_NOCHANGEDIR, FOS_NOCHANGEDIR);
    assert_eq!(flags & FOS_DONTADDTORECENT, 0);
    assert_eq!(flags & FOS_ALLOWMULTISELECT, 0);
    assert_eq!(flags & FOS_PICKFOLDERS, 0);
}

#[test]
fn dialog_options_opt_out_sets_fos_dont_add_to_recent_for_every_kind() {
    let options = FileDialogOptions::default().add_to_recent(false);
    for (kind, multiple) in [
        (FileDialogKind::Open, false),
        (FileDialogKind::Open, true),
        (FileDialogKind::Save, false),
        (FileDialogKind::Folder, false),
        (FileDialogKind::Folder, true),
    ] {
        let flags = dialog_options(FOS_OVERWRITEPROMPT, kind, multiple, &options);
        assert_eq!(
            flags & FOS_DONTADDTORECENT,
            FOS_DONTADDTORECENT,
            "expected FOS_DONTADDTORECENT for {kind:?} (multiple={multiple})"
        );
    }

    // Opting back in clears FOS_DONTADDTORECENT even if present in base.
    let cleared = dialog_options(
        FOS_DONTADDTORECENT | FOS_PATHMUSTEXIST,
        FileDialogKind::Open,
        false,
        &FileDialogOptions::default().add_to_recent(true),
    );
    assert_eq!(cleared & FOS_DONTADDTORECENT, 0);
    assert_eq!(cleared & FOS_PATHMUSTEXIST, FOS_PATHMUSTEXIST);
}

#[test]
fn dialog_options_sets_multiselect_and_pickfolders_only_when_applicable() {
    let opts = FileDialogOptions::default();

    let open_many = dialog_options(0, FileDialogKind::Open, true, &opts);
    assert_eq!(open_many & FOS_ALLOWMULTISELECT, FOS_ALLOWMULTISELECT);
    assert_eq!(open_many & FOS_PICKFOLDERS, 0);

    let folder_single = dialog_options(0, FileDialogKind::Folder, false, &opts);
    assert_eq!(folder_single & FOS_PICKFOLDERS, FOS_PICKFOLDERS);
    assert_eq!(folder_single & FOS_ALLOWMULTISELECT, 0);

    let folder_many = dialog_options(0, FileDialogKind::Folder, true, &opts);
    assert_eq!(folder_many & FOS_PICKFOLDERS, FOS_PICKFOLDERS);
    assert_eq!(folder_many & FOS_ALLOWMULTISELECT, FOS_ALLOWMULTISELECT);

    let save = dialog_options(FOS_OVERWRITEPROMPT, FileDialogKind::Save, true, &opts);
    assert_eq!(save & FOS_OVERWRITEPROMPT, FOS_OVERWRITEPROMPT);
    assert_eq!(save & FOS_ALLOWMULTISELECT, 0);
    assert_eq!(save & FOS_PICKFOLDERS, 0);

    // allow_directories is a no-op on Windows (FOS_PICKFOLDERS is folder-only).
    let allow_dirs = FileDialogOptions::default().allow_directories(true);
    let open_single = dialog_options(0, FileDialogKind::Open, false, &allow_dirs);
    assert_eq!(open_single & FOS_PICKFOLDERS, 0);
    let open_multi = dialog_options(0, FileDialogKind::Open, true, &allow_dirs);
    assert_eq!(open_multi & FOS_ALLOWMULTISELECT, FOS_ALLOWMULTISELECT);
    assert_eq!(open_multi & FOS_PICKFOLDERS, 0);
}

#[test]

fn filters_and_default_save_extension_normalize_patterns() {
    let options = FileDialogOptions::default()
        .filter("Subtitles", &["srt", ".vtt", "*.ass"])
        .filter("Empty", &[])
        .filter("", &["wav", "flac"])
        .filter("All files", &["*"]);

    assert_eq!(
        format_filters(&options),
        vec![
            ("Subtitles".to_string(), "*.srt;*.vtt;*.ass".to_string()),
            ("*.wav;*.flac".to_string(), "*.wav;*.flac".to_string()),
            ("All files".to_string(), "*.*".to_string()),
        ]
    );
    assert_eq!(default_save_extension(&options).as_deref(), Some("srt"));

    let wildcard_only = FileDialogOptions::default().filter("All", &["*", ""]);
    assert_eq!(default_save_extension(&wildcard_only), None);
}

#[test]
fn filters_and_default_save_extension_skip_mime_patterns_cleanly() {
    let mime_only = FileDialogOptions::new()
        .filter("Images", &["image/*"])
        .filter("PNG", &["image/png"])
        .filter("Broken", &["image/", "/png", "a/b/c"]);
    assert!(format_filters(&mime_only).is_empty());
    assert_eq!(default_save_extension(&mime_only), None);

    let mixed = FileDialogOptions::new()
        .filter("Images", &["image/*", "png", ".jpg"])
        .filter("All MIME", &["*/*"]);
    assert_eq!(
        format_filters(&mixed),
        vec![
            ("Images".to_string(), "*.png;*.jpg".to_string()),
            ("All MIME".to_string(), "*.*".to_string()),
        ]
    );
    assert_eq!(default_save_extension(&mixed).as_deref(), Some("png"));
}

#[test]
fn format_directory_normalizes_slashes_and_rejects_empty_or_nul() {
    assert_eq!(
        format_directory(Path::new("Z:/work/project")).as_deref(),
        Some("Z:\\work\\project")
    );
    assert_eq!(format_directory(Path::new("")), None);
    assert_eq!(format_directory(Path::new("Z:/bad\0dir")), None);
}

#[test]
fn encode_wide_label_encodes_utf16_nul_terminated_and_rejects_blank_or_nul() {
    assert_eq!(encode_wide_label(None), None);
    assert_eq!(encode_wide_label(Some("")), None);
    assert_eq!(encode_wide_label(Some("   \t\n")), None);
    assert_eq!(encode_wide_label(Some("bad\0label")), None);

    let ascii = encode_wide_label(Some("Export")).expect("ASCII label");
    assert_eq!(ascii.last(), Some(&0));
    assert_eq!(String::from_utf16(&ascii[..ascii.len() - 1]).unwrap(), "Export");

    let localized = encode_wide_label(Some("保存する:")).expect("CJK label");
    assert_eq!(localized.last(), Some(&0));
    assert_eq!(String::from_utf16(&localized[..localized.len() - 1]).unwrap(), "保存する:");

    let surrogate = encode_wide_label(Some("Export 📁")).expect("surrogate-pair label");
    assert_eq!(surrogate.last(), Some(&0));
    assert_eq!(String::from_utf16(&surrogate[..surrogate.len() - 1]).unwrap(), "Export 📁");

    let opts = FileDialogOptions::new()
        .confirm_label("Öffnen")
        .name_field_label("Dateiname:");
    let ok = encode_wide_label(opts.confirm_label.as_deref()).unwrap();
    let field = encode_wide_label(opts.name_field_label.as_deref()).unwrap();
    assert_eq!(String::from_utf16(&ok[..ok.len() - 1]).unwrap(), "Öffnen");
    assert_eq!(String::from_utf16(&field[..field.len() - 1]).unwrap(), "Dateiname:");
}

#[test]
fn dialog_future_wakes_and_delivers_outcome() {
    struct FlagWaker(AtomicBool);
    impl Wake for FlagWaker {
        fn wake(self: Arc<Self>) { self.0.store(true, Ordering::SeqCst); }
    }

    let slot = Arc::new(Mutex::new(Slot::new()));
    let mut fut = DialogFuture::from_slot(Arc::clone(&slot));
    let flag = Arc::new(FlagWaker(AtomicBool::new(false)));
    let waker = Waker::from(Arc::clone(&flag));
    let mut cx = Context::from_waker(&waker);

    assert!(matches!(Pin::new(&mut fut).poll(&mut cx), Poll::Pending));
    assert!(!flag.0.load(Ordering::SeqCst));

    complete_slot(&slot, Ok(DialogAnswer::Single(Some(PathBuf::from("movie.srt")))));
    assert!(flag.0.load(Ordering::SeqCst));

    match Pin::new(&mut fut).poll(&mut cx) {
        Poll::Ready(Ok(DialogAnswer::Single(Some(path)))) => assert_eq!(path, PathBuf::from("movie.srt")),
        other => panic!("unexpected poll result: {other:?}"),
    }
}

#[test]
fn resolve_filter_index_maps_one_based_com_indices_and_rejects_invalid_values() {
    let contiguous = [0usize, 1, 2];
    assert_eq!(resolve_filter_index(0, &contiguous), None);
    assert_eq!(resolve_filter_index(1, &contiguous), Some(0));
    assert_eq!(resolve_filter_index(2, &contiguous), Some(1));
    assert_eq!(resolve_filter_index(3, &contiguous), Some(2));
    assert_eq!(resolve_filter_index(4, &contiguous), None);
    assert_eq!(resolve_filter_index(u32::MAX, &contiguous), None);
    assert_eq!(resolve_filter_index(1, &[]), None);
}

#[test]
fn format_filters_indexed_preserves_original_indices_across_skipped_entries() {
    let options = FileDialogOptions::new()
        .filter("Empty", &[])
        .filter("HRT", &["hrt"])
        .filter("MIME only", &["image/png", "image/*"])
        .filter("NCZ", &["ncz"])
        .filter("Broken MIME", &["image/"])
        .filter("DXF", &["dxf"]);

    let indexed = format_filters_indexed(&options);
    assert_eq!(
        indexed,
        vec![
            (1, "HRT".to_owned(), "*.hrt".to_owned()),
            (3, "NCZ".to_owned(), "*.ncz".to_owned()),
            (5, "DXF".to_owned(), "*.dxf".to_owned()),
        ]
    );
    let original_indices: Vec<usize> = indexed.iter().map(|(i, _, _)| *i).collect();
    assert_eq!(resolve_filter_index(0, &original_indices), None);
    assert_eq!(resolve_filter_index(1, &original_indices), Some(1));
    assert_eq!(resolve_filter_index(2, &original_indices), Some(3));
    assert_eq!(resolve_filter_index(3, &original_indices), Some(5));
    assert_eq!(resolve_filter_index(4, &original_indices), None);
}

#[test]
fn dialog_future_delivers_saved_choice_and_cancellation() {
    let slot = Arc::new(Mutex::new(Slot::new()));
    let mut fut = DialogFuture::from_slot(Arc::clone(&slot));
    let mut cx = Context::from_waker(std::task::Waker::noop());
    let expected = SaveFileChoice { path: PathBuf::from("drawing.dxf"), filter_index: Some(2) };
    complete_slot(&slot, Ok(DialogAnswer::Saved(Some(expected.clone()))));
    match Pin::new(&mut fut).poll(&mut cx) {
        Poll::Ready(Ok(answer)) => assert_eq!(answer.into_save_choice(), Some(expected)),
        other => panic!("unexpected poll result: {other:?}"),
    }

    let cancel_slot = Arc::new(Mutex::new(Slot::new()));
    let mut cancel_fut = DialogFuture::from_slot(Arc::clone(&cancel_slot));
    complete_slot(&cancel_slot, Ok(DialogAnswer::Saved(None)));
    match Pin::new(&mut cancel_fut).poll(&mut cx) {
        Poll::Ready(Ok(answer)) => {
            assert_eq!(answer.clone().into_save_choice(), None);
            assert_eq!(answer.into_single(), None);
        }
        other => panic!("unexpected poll result: {other:?}"),
    }
}

#[test]
fn dropping_dialog_future_marks_slot_cancelled_and_skips_completed_slots() {
    use std::future::Future;
    use std::pin::Pin;
    use std::sync::{Arc, Mutex};
    use std::task::{Context, Poll, Waker};

    let slot = Arc::new(Mutex::new(super::Slot::new()));
    let fut = super::DialogFuture::from_slot(Arc::clone(&slot));
    drop(fut);
    assert!(
        crate::sync::lock_unpoisoned(&slot).cancelled,
        "dropping a pending Windows DialogFuture must mark cancellation so the STA worker closes or skips Show"
    );
    // Once a slot already has a result, completing and dropping the future must not set cancelled.
    let done_slot = Arc::new(Mutex::new(super::Slot::new()));
    super::complete_slot(&done_slot, Ok(crate::file_dialog::DialogAnswer::Single(None)));
    let mut done_fut = super::DialogFuture::from_slot(Arc::clone(&done_slot));
    let waker = Waker::noop();
    let mut cx = Context::from_waker(waker);
    assert!(matches!(Pin::new(&mut done_fut).poll(&mut cx), Poll::Ready(Ok(_))));
    drop(done_fut);
    assert!(!crate::sync::lock_unpoisoned(&done_slot).cancelled);
}

#[test]
fn cancelled_answer_maps_single_multi_folder_and_save_variants() {
    assert!(matches!(cancelled_answer(FileDialogKind::Open, false), DialogAnswer::Single(None)));
    assert!(matches!(cancelled_answer(FileDialogKind::Open, true), DialogAnswer::Many(None)));
    assert!(matches!(cancelled_answer(FileDialogKind::Folder, false), DialogAnswer::Single(None)));
    assert!(matches!(cancelled_answer(FileDialogKind::Folder, true), DialogAnswer::Many(None)));
    assert!(matches!(cancelled_answer(FileDialogKind::Save, false), DialogAnswer::Saved(None)));
    assert!(matches!(cancelled_answer(FileDialogKind::Save, true), DialogAnswer::Saved(None)));
}

#[test]
fn format_checkboxes_assigns_unique_nonzero_ids_and_skips_invalid_entries() {
    let opts = FileDialogOptions::new()
        .checkbox("", "Missing id", true)
        .checkbox("blank", "   ", true)
        .checkbox("nul\0id", "Bad id", true)
        .checkbox("nul_label", "Bad\0label", true)
        .checkbox("readonly", "Open read-only", false)
        .checkbox("hidden", "Include hidden", true)
        .checkbox("readonly", "Duplicate", true);
    let formatted = format_checkboxes(&opts);
    assert_eq!(formatted.len(), 2);
    assert_eq!(formatted[0].0, 1000);
    assert_eq!(formatted[0].1, "readonly");
    assert_eq!(formatted[0].2, encode_wide_label(Some("Open read-only")).unwrap());
    assert!(!formatted[0].3);
    assert_eq!(formatted[1].0, 1001);
    assert_eq!(formatted[1].1, "hidden");
    assert_eq!(formatted[1].2, encode_wide_label(Some("Include hidden")).unwrap());
    assert!(formatted[1].3);
}

#[cfg(all(target_os = "windows", any(feature = "native-file-dialog", feature = "desktop-shell")))]
#[test]
fn configure_dialog_ignores_failing_set_folder_and_preserves_downstream_options() {
    use std::cell::RefCell;
    use std::ffi::c_void;
    use std::rc::Rc;
    use std::sync::atomic::{AtomicU32, AtomicU64};

    use rune_core::com::{ComInterface, ComServer, Guid, base_from_slot, iunknown_vtbl_for_slot};
    use rune_win32::core::PCWSTR;

    use crate::platform::win32::win_com::shell::{IFileDialogVtbl, IModalWindowVtbl};

    struct TempFileGuard(PathBuf);
    impl Drop for TempFileGuard {
        fn drop(&mut self) {
            std::fs::remove_file(&self.0).ok();
        }
    }

    #[repr(C)]
    struct MockFileDialogCom {
        _vtbl: *const IFileDialogVtbl,
        refs: AtomicU32,
        calls: Rc<RefCell<Vec<&'static str>>>,
    }

    // SAFETY: `MockFileDialogCom` is `#[repr(C)]` with `IFileDialogVtbl` at offset 0, allocated
    // via `Box::into_raw` with initial refcount `1`, and returns `this` only for `IFileDialog`.
    unsafe impl ComServer for MockFileDialogCom {
        fn ref_count(&self) -> &AtomicU32 { &self.refs }
        unsafe fn query_interface(this: *mut Self, iid: &Guid) -> Option<*mut c_void> {
            (*iid == IFileDialog::IID).then_some(this.cast())
        }
    }

    impl MockFileDialogCom {
        const VTBL: IFileDialogVtbl = IFileDialogVtbl {
            base: IModalWindowVtbl {
                base: iunknown_vtbl_for_slot::<Self, 0>(),
                Show: Self::show,
            },
            SetFileTypes: Self::set_file_types,
            SetFileTypeIndex: Self::set_file_type_index,
            GetFileTypeIndex: Self::get_file_type_index,
            _advise: ptr::null(),
            _unadvise: ptr::null(),
            SetOptions: Self::set_options,
            GetOptions: Self::get_options,
            _set_default_folder: ptr::null(),
            SetFolder: Self::set_folder,
            _get_folder: ptr::null(),
            _get_current_selection: ptr::null(),
            SetFileName: Self::set_file_name,
            _get_file_name: ptr::null(),
            SetTitle: Self::set_title,
            SetOkButtonLabel: Self::set_ok_button_label,
            SetFileNameLabel: Self::set_file_name_label,
            GetResult: Self::get_result,
            _add_place: ptr::null(),
            SetDefaultExtension: Self::set_default_extension,
            _tail: [ptr::null(); 4],
        };

        fn new(calls: Rc<RefCell<Vec<&'static str>>>) -> ComPtr<IFileDialog> {
            let raw = Box::into_raw(Box::new(Self {
                _vtbl: &Self::VTBL,
                refs: AtomicU32::new(1),
                calls,
            }))
            .cast::<c_void>();
            // SAFETY: `raw` is a non-null `Box::into_raw` COM object with `IFileDialogVtbl` at
            // offset 0 and an initial owned refcount of `1`.
            unsafe { ComPtr::from_raw(raw) }.expect("non-null mock IFileDialog")
        }

        unsafe fn record(this: *mut c_void, name: &'static str) {
            // SAFETY: `this` is slot 0 of a live `MockFileDialogCom` on this STA thread.
            let base = unsafe { &*base_from_slot::<Self, 0>(this) };
            base.calls.borrow_mut().push(name);
        }

        unsafe extern "system" fn show(_this: *mut c_void, _owner: HWND) -> HResult { HResult::E_NOTIMPL }
        unsafe extern "system" fn get_file_type_index(_this: *mut c_void, _out: *mut u32) -> HResult { HResult::E_NOTIMPL }
        unsafe extern "system" fn get_result(_this: *mut c_void, _out: *mut *mut c_void) -> HResult { HResult::E_NOTIMPL }

        unsafe extern "system" fn get_options(this: *mut c_void, out: *mut FILEOPENDIALOGOPTIONS) -> HResult {
            // SAFETY: `this` is slot 0 of a live `MockFileDialogCom`.
            unsafe { Self::record(this, "GetOptions") };
            if !out.is_null() {
                // SAFETY: caller passed a writable out-pointer.
                unsafe { *out = FOS_PATHMUSTEXIST };
            }
            HResult::S_OK
        }
        unsafe extern "system" fn set_options(this: *mut c_void, _flags: FILEOPENDIALOGOPTIONS) -> HResult {
            // SAFETY: `this` is slot 0 of a live `MockFileDialogCom`.
            unsafe { Self::record(this, "SetOptions") };
            HResult::S_OK
        }
        unsafe extern "system" fn set_title(this: *mut c_void, _title: PCWSTR) -> HResult {
            // SAFETY: `this` is slot 0 of a live `MockFileDialogCom`.
            unsafe { Self::record(this, "SetTitle") };
            HResult::S_OK
        }
        unsafe extern "system" fn set_ok_button_label(this: *mut c_void, _label: PCWSTR) -> HResult {
            // SAFETY: `this` is slot 0 of a live `MockFileDialogCom`.
            unsafe { Self::record(this, "SetOkButtonLabel") };
            HResult::S_OK
        }
        unsafe extern "system" fn set_file_name_label(this: *mut c_void, _label: PCWSTR) -> HResult {
            // SAFETY: `this` is slot 0 of a live `MockFileDialogCom`.
            unsafe { Self::record(this, "SetFileNameLabel") };
            HResult::S_OK
        }
        unsafe extern "system" fn set_folder(this: *mut c_void, psi: *mut c_void) -> HResult {
            let tag = if psi.is_null() { "SetFolderNull" } else { "SetFolder" };
            // SAFETY: `this` is slot 0 of a live `MockFileDialogCom`.
            unsafe { Self::record(this, tag) };
            HResult::E_INVALIDARG
        }
        unsafe extern "system" fn set_file_name(this: *mut c_void, _name: PCWSTR) -> HResult {
            // SAFETY: `this` is slot 0 of a live `MockFileDialogCom`.
            unsafe { Self::record(this, "SetFileName") };
            HResult::S_OK
        }
        unsafe extern "system" fn set_file_types(this: *mut c_void, _count: u32, _specs: *const COMDLG_FILTERSPEC) -> HResult {
            // SAFETY: `this` is slot 0 of a live `MockFileDialogCom`.
            unsafe { Self::record(this, "SetFileTypes") };
            HResult::S_OK
        }
        unsafe extern "system" fn set_file_type_index(this: *mut c_void, _index: u32) -> HResult {
            // SAFETY: `this` is slot 0 of a live `MockFileDialogCom`.
            unsafe { Self::record(this, "SetFileTypeIndex") };
            HResult::S_OK
        }
        unsafe extern "system" fn set_default_extension(this: *mut c_void, _ext: PCWSTR) -> HResult {
            // SAFETY: `this` is slot 0 of a live `MockFileDialogCom`.
            unsafe { Self::record(this, "SetDefaultExtension") };
            HResult::S_OK
        }
    }

    static NEXT_ID: AtomicU64 = AtomicU64::new(0);
    let seq = NEXT_ID.fetch_add(1, Ordering::Relaxed);
    let file_path = std::env::temp_dir().join(format!(
        "rune-file-dialog-set-folder-{}-{seq}.txt",
        std::process::id(),
    ));
    std::fs::write(&file_path, b"not a folder").expect("write temp file");
    let _tmp = TempFileGuard(file_path.clone());

    let handle = std::thread::spawn(move || {
        // Declare apartment guard first so it drops last (after all COM objects).
        let _com = ComApartment::init().expect("STA COM init");
        let mut options = FileDialogOptions::new()
            .filter("Text", &["txt"])
            .checkbox("sub", "Include", true);
        options.title = "Pick".into();
        options.directory = Some(file_path);
        options.file_name = Some("out.txt".into());

        // Deterministically exercise `SetFolder` returning `E_INVALIDARG` across all dialog kinds.
        for kind in [FileDialogKind::Save, FileDialogKind::Open, FileDialogKind::Folder] {
            let calls = Rc::new(RefCell::new(Vec::new()));
            let dialog = MockFileDialogCom::new(Rc::clone(&calls));
            // SAFETY: STA COM is initialized and `dialog` is a live `MockFileDialogCom`.
            let (indices, cbs) = unsafe { configure_dialog(&dialog, kind, false, &options) }
                .unwrap_or_else(|err| panic!("SetFolder failure aborted {kind:?} dialog: {err:?}"));
            let recorded = calls.borrow();
            assert!(recorded.contains(&"SetFolder"), "{kind:?} must invoke SetFolder: {recorded:?}");
            assert!(!recorded.contains(&"SetFolderNull"), "{kind:?} passed null folder item");
            assert_eq!(cbs.len(), 1);
            assert_eq!(cbs[0].1, "sub");
            assert!(cbs[0].2);
            if kind == FileDialogKind::Folder {
                assert!(indices.is_empty());
            } else {
                assert_eq!(indices, vec![0]);
                assert!(recorded.contains(&"SetFileName"), "{kind:?} skipped SetFileName");
                assert!(recorded.contains(&"SetFileTypes"), "{kind:?} skipped SetFileTypes");
                assert!(recorded.contains(&"SetFileTypeIndex"), "{kind:?} skipped SetFileTypeIndex");
                if kind == FileDialogKind::Save {
                    assert!(recorded.contains(&"SetDefaultExtension"), "Save skipped SetDefaultExtension");
                }
            }
        }

        // Also verify real Win32 Open and Save dialogs configure cleanly with a regular file path
        // (never calling `Show`). Note some Windows builds accept the item in `SetFolder` until
        // `Show`, so the mock above deterministically covers the failing-`HRESULT` branch.
        // SAFETY: STA COM is initialized; `Show` is never called.
        let open_raw: ComPtr<IFileOpenDialog> = unsafe {
            co_create(&CLSID_FILE_OPEN_DIALOG, CLSCTX_INPROC_SERVER).expect("co_create open dialog")
        };
        let open_dialog: ComPtr<IFileDialog> = open_raw.cast().expect("cast open to IFileDialog");
        // SAFETY: STA COM is initialized and `open_dialog` is live.
        let (_, open_cbs) = unsafe { configure_dialog(&open_dialog, FileDialogKind::Open, false, &options) }
            .expect("real Open dialog must configure cleanly");
        // SAFETY: `open_dialog` is live and `open_cbs` were configured above.
        assert_eq!(unsafe { read_checkbox_states(&open_dialog, &open_cbs) }, vec!["sub"]);

        // SAFETY: STA COM is initialized; `Show` is never called.
        let save_raw: ComPtr<IFileSaveDialog> = unsafe {
            co_create(&CLSID_FILE_SAVE_DIALOG, CLSCTX_INPROC_SERVER).expect("co_create save dialog")
        };
        let save_dialog: ComPtr<IFileDialog> = save_raw.cast().expect("cast save to IFileDialog");
        // SAFETY: STA COM is initialized and `save_dialog` is live.
        let (save_indices, save_cbs) = unsafe { configure_dialog(&save_dialog, FileDialogKind::Save, false, &options) }
            .expect("real Save dialog must configure cleanly");
        assert_eq!(save_indices, vec![0]);
        // SAFETY: `save_dialog` is live and `save_cbs` were configured above.
        assert_eq!(unsafe { read_checkbox_states(&save_dialog, &save_cbs) }, vec!["sub"]);
    });
    if let Err(payload) = handle.join() {
        std::panic::resume_unwind(payload);
    }
}
