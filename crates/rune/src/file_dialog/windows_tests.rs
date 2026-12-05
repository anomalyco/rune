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

    let folder = dialog_options(FILEOPENDIALOGOPTIONS(0), FileDialogKind::Folder, true, &opts);
    assert_eq!(folder & FOS_PICKFOLDERS, FOS_PICKFOLDERS);
    assert_eq!(folder & FOS_ALLOWMULTISELECT, FILEOPENDIALOGOPTIONS(0));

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
fn dialog_future_wakes_and_delivers_outcome() {
    struct FlagWaker(AtomicBool);
    impl Wake for FlagWaker {
        fn wake(self: Arc<Self>) { self.0.store(true, Ordering::SeqCst); }
    }

    let slot = Arc::new(Mutex::new(Slot { result: None, waker: None }));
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
