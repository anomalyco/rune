use super::*;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::task::Wake;
use windows::Win32::UI::Shell::{FOS_FILEMUSTEXIST, FOS_NOCHANGEDIR, FOS_OVERWRITEPROMPT, FOS_PATHMUSTEXIST};

#[test]
fn dialog_options_default_omits_dont_add_to_recent_and_preserves_base_flags() {
    let base = FOS_PATHMUSTEXIST | FOS_FILEMUSTEXIST | FOS_NOCHANGEDIR;
    let options = FileDialogOptions::default();
    let flags = dialog_options(base, FileDialogKind::Open, false, &options);
    assert_eq!(flags & FOS_FORCEFILESYSTEM, FOS_FORCEFILESYSTEM);
    assert_eq!(flags & FOS_PATHMUSTEXIST, FOS_PATHMUSTEXIST);
    assert_eq!(flags & FOS_FILEMUSTEXIST, FOS_FILEMUSTEXIST);
    assert_eq!(flags & FOS_NOCHANGEDIR, FOS_NOCHANGEDIR);
    assert_eq!(flags & FOS_DONTADDTORECENT, FILEOPENDIALOGOPTIONS(0));
    assert_eq!(flags & FOS_ALLOWMULTISELECT, FILEOPENDIALOGOPTIONS(0));
    assert_eq!(flags & FOS_PICKFOLDERS, FILEOPENDIALOGOPTIONS(0));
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
    assert_eq!(cleared & FOS_DONTADDTORECENT, FILEOPENDIALOGOPTIONS(0));
    assert_eq!(cleared & FOS_PATHMUSTEXIST, FOS_PATHMUSTEXIST);
}

#[test]
fn dialog_options_sets_multiselect_and_pickfolders_only_when_applicable() {
    let opts = FileDialogOptions::default();

    let open_many = dialog_options(FILEOPENDIALOGOPTIONS(0), FileDialogKind::Open, true, &opts);
    assert_eq!(open_many & FOS_ALLOWMULTISELECT, FOS_ALLOWMULTISELECT);
    assert_eq!(open_many & FOS_PICKFOLDERS, FILEOPENDIALOGOPTIONS(0));

    let folder_single = dialog_options(FILEOPENDIALOGOPTIONS(0), FileDialogKind::Folder, false, &opts);
    assert_eq!(folder_single & FOS_PICKFOLDERS, FOS_PICKFOLDERS);
    assert_eq!(folder_single & FOS_ALLOWMULTISELECT, FILEOPENDIALOGOPTIONS(0));

    let folder_many = dialog_options(FILEOPENDIALOGOPTIONS(0), FileDialogKind::Folder, true, &opts);
    assert_eq!(folder_many & FOS_PICKFOLDERS, FOS_PICKFOLDERS);
    assert_eq!(folder_many & FOS_ALLOWMULTISELECT, FOS_ALLOWMULTISELECT);

    let save = dialog_options(FOS_OVERWRITEPROMPT, FileDialogKind::Save, true, &opts);
    assert_eq!(save & FOS_OVERWRITEPROMPT, FOS_OVERWRITEPROMPT);
    assert_eq!(save & FOS_ALLOWMULTISELECT, FILEOPENDIALOGOPTIONS(0));
    assert_eq!(save & FOS_PICKFOLDERS, FILEOPENDIALOGOPTIONS(0));

    // allow_directories is a no-op on Windows (FOS_PICKFOLDERS is folder-only).
    let allow_dirs = FileDialogOptions::default().allow_directories(true);
    let open_single = dialog_options(FILEOPENDIALOGOPTIONS(0), FileDialogKind::Open, false, &allow_dirs);
    assert_eq!(open_single & FOS_PICKFOLDERS, FILEOPENDIALOGOPTIONS(0));
    let open_multi = dialog_options(FILEOPENDIALOGOPTIONS(0), FileDialogKind::Open, true, &allow_dirs);
    assert_eq!(open_multi & FOS_ALLOWMULTISELECT, FOS_ALLOWMULTISELECT);
    assert_eq!(open_multi & FOS_PICKFOLDERS, FILEOPENDIALOGOPTIONS(0));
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
