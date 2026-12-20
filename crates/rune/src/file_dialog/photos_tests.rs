#[cfg(not(target_arch = "wasm32"))]
use std::io::Read;
use std::num::NonZeroUsize;
use std::path::{Path, PathBuf};

use crate::file_dialog::{
    DialogAnswer, FileDialogError, FileDialogKind, FileDialogOptions, FileHandle, PhotoFilter,
    PhotoPickerError, PhotoPickerOptions, PhotoPickerResult, PhotoRepresentation,
};
use crate::{Cx, El, Env, Runtime, Tx, el};

#[derive(Default)]
struct PhotoState {
    results: Vec<PhotoPickerResult>,
    file_errors: Vec<String>,
}

fn empty_view(_: &PhotoState, _: &mut Cx<PhotoState>) -> El {
    el().size(80.0, 20.0)
}

fn new_rt() -> Runtime<PhotoState> {
    let mut rt = Runtime::new(PhotoState::default(), empty_view, (200.0, 100.0), Env::new(true, 1.0));
    rt.frame(0.0);
    rt
}

#[test]
fn photo_picker_options_defaults_builders_and_error_display() {
    let def = PhotoPickerOptions::default();
    assert_eq!(def, PhotoPickerOptions::new());
    assert_eq!(def.filter, PhotoFilter::Images);
    assert_eq!(def.selection_limit, Some(NonZeroUsize::MIN));
    assert_eq!(def.representation, PhotoRepresentation::Compatible);
    assert!(!def.is_multiple());

    let three = PhotoPickerOptions::new()
        .filter(PhotoFilter::Videos)
        .selection_limit(NonZeroUsize::new(3))
        .representation(PhotoRepresentation::Current);
    assert_eq!(three.filter, PhotoFilter::Videos);
    assert_eq!(three.selection_limit.map(NonZeroUsize::get), Some(3));
    assert_eq!(three.representation, PhotoRepresentation::Current);
    assert!(three.is_multiple());

    let unlimited = PhotoPickerOptions::new()
        .filter(PhotoFilter::ImagesAndVideos)
        .unlimited();
    assert_eq!(unlimited.selection_limit, None);
    assert!(unlimited.is_multiple());

    assert_eq!(
        PhotoPickerError::Unsupported.to_string(),
        "photo library picker is not supported on this platform"
    );
    assert_eq!(
        PhotoPickerError::Failed("disk full".into()).to_string(),
        "disk full"
    );
    assert_ne!(
        PhotoPickerError::Unsupported,
        PhotoPickerError::Failed("unsupported".into())
    );

    // FileDialogKind remains strictly untouched (Open, Save, Folder).
    let kinds = [FileDialogKind::Open, FileDialogKind::Save, FileDialogKind::Folder];
    assert_eq!(kinds.len(), 3);
}

#[test]
fn size_of_el_and_tx_invariants() {
    assert_eq!(std::mem::size_of::<El>(), 160);
    assert!(
        std::mem::size_of::<Tx>() <= 400,
        "Tx grew past 400 bytes: {}",
        std::mem::size_of::<Tx>()
    );
}

#[test]
fn pick_photos_tree_json_and_handle_resolution() {
    let mut rt = new_rt();

    // Default single-image pick reports kind "photos", selectionLimit 1, no "multiple".
    rt.update(|_, tx| {
        tx.pick_photos(PhotoPickerOptions::default(), |s: &mut PhotoState, res, _| {
            s.results.push(res);
        });
    });
    assert!(rt.file_dialog().is_some());
    assert!(rt.file_dialog_handles());
    assert!(!rt.file_dialog_multiple());
    assert_eq!(
        rt.file_dialog_json().unwrap(),
        rune_json::json!({
            "kind": "photos",
            "filter": "images",
            "representation": "compatible",
            "handles": true,
            "selectionLimit": 1,
        })
    );
    // Regular take_file_dialog never steals a photo picker request.
    assert!(rt.take_file_dialog().is_none());

    // Resolve with a pathless FileHandle via resolve_file_dialog_handles.
    let img = FileHandle::from_bytes("IMG_0001.jpeg", b"jpeg-bytes".to_vec()).with_mime("image/jpeg");
    rt.resolve_file_dialog_handles(Some(vec![img])).unwrap();
    assert!(rt.file_dialog().is_none());
    rt.frame(1.0 / 60.0);
    let picked = rt.state.results[0].as_ref().unwrap().as_ref().unwrap();
    assert_eq!(picked.len(), 1);
    assert_eq!(picked[0].name(), "IMG_0001.jpeg");
    assert_eq!(picked[0].mime(), Some("image/jpeg"));
    assert_eq!(picked[0].path(), None);
    assert_eq!(picked[0].read_bytes().unwrap(), b"jpeg-bytes");

    // Multi-pick (limit 3) and unlimited JSON shapes + empty/cancel answers.
    rt.update(|_, tx| {
        let opts = PhotoPickerOptions::new()
            .filter(PhotoFilter::ImagesAndVideos)
            .selection_limit(NonZeroUsize::new(3))
            .representation(PhotoRepresentation::Current);
        tx.pick_photos(opts, |s: &mut PhotoState, res, _| s.results.push(res));
    });
    assert!(rt.file_dialog_multiple());
    assert_eq!(
        rt.file_dialog_json().unwrap(),
        rune_json::json!({
            "kind": "photos",
            "filter": "images-and-videos",
            "representation": "current",
            "handles": true,
            "selectionLimit": 3,
            "multiple": true,
        })
    );
    // Empty handles list normalizes to Ok(None).
    rt.resolve_file_dialog_handles(Some(Vec::new())).unwrap();
    rt.frame(2.0 / 60.0);
    assert!(rt.state.results[1].as_ref().unwrap().is_none());

    // Unlimited omits selectionLimit.
    rt.update(|_, tx| {
        let opts = PhotoPickerOptions::new().filter(PhotoFilter::Videos).unlimited();
        tx.pick_photos(opts, |s: &mut PhotoState, res, _| s.results.push(res));
    });
    assert_eq!(
        rt.file_dialog_json().unwrap(),
        rune_json::json!({
            "kind": "photos",
            "filter": "videos",
            "representation": "compatible",
            "handles": true,
            "multiple": true,
        })
    );
    rt.resolve_file_dialog_handles(None).unwrap();
    rt.frame(3.0 / 60.0);
    assert!(rt.state.results[2].as_ref().unwrap().is_none());
}

#[test]
fn pick_photos_headless_script_file_dialog_paths_and_cancel() {
    let mut rt = new_rt();

    // Parse real JSON script events (`file-dialog` with `paths`, empty `paths`, and cancel).
    let parsed = crate::tooling::try_parse_script(rune_json::json!([
        { "t": 0.1, "type": "file-dialog", "paths": ["/photos/a.jpg", "/photos/b.png", "/photos/c.jpg"] },
        { "t": 0.2, "type": "file-dialog", "paths": [] },
        { "t": 0.3, "type": "file-dialog-cancel" },
    ]))
    .expect("script should parse");
    assert_eq!(parsed.len(), 3);

    rt.update(|_, tx| {
        let opts = PhotoPickerOptions::new().selection_limit(NonZeroUsize::new(3));
        tx.pick_photos(opts, |s: &mut PhotoState, res, _| s.results.push(res));
    });
    assert_eq!(rt.file_dialog_json().unwrap()["kind"], rune_json::json!("photos"));
    if let crate::tooling::Kind::FileDialogFiles(paths) = &parsed[0].kind {
        rt.resolve_file_dialog_files(Some(paths.clone())).unwrap();
    } else {
        panic!("expected FileDialogFiles");
    }
    rt.frame(1.0 / 60.0);
    let handles = rt.state.results[0].as_ref().unwrap().as_ref().unwrap();
    let names: Vec<_> = handles.iter().map(FileHandle::name).collect();
    assert_eq!(names, ["a.jpg", "b.png", "c.jpg"]);
    assert_eq!(handles[0].path(), Some(Path::new("/photos/a.jpg")));

    // Empty `paths: []` resolves as Ok(None).
    rt.update(|_, tx| {
        tx.pick_photos(PhotoPickerOptions::default(), |s: &mut PhotoState, res, _| {
            s.results.push(res);
        });
    });
    if let crate::tooling::Kind::FileDialogFiles(paths) = &parsed[1].kind {
        rt.resolve_file_dialog_files(Some(paths.clone())).unwrap();
    } else {
        panic!("expected FileDialogFiles");
    }
    rt.frame(2.0 / 60.0);
    assert!(rt.state.results[1].as_ref().unwrap().is_none());

    // `file-dialog-cancel` resolves as Ok(None).
    rt.update(|_, tx| {
        tx.pick_photos(PhotoPickerOptions::default(), |s: &mut PhotoState, res, _| {
            s.results.push(res);
        });
    });
    if let crate::tooling::Kind::FileDialog(path) = &parsed[2].kind {
        rt.resolve_file_dialog(path.clone()).unwrap();
    } else {
        panic!("expected FileDialog(None)");
    }
    rt.frame(3.0 / 60.0);
    assert!(rt.state.results[2].as_ref().unwrap().is_none());

    // Single `path` script answer delivers a 1-element Vec<FileHandle>.
    rt.update(|_, tx| {
        tx.pick_photos(PhotoPickerOptions::default(), |s: &mut PhotoState, res, _| {
            s.results.push(res);
        });
    });
    rt.resolve_file_dialog(Some(PathBuf::from("/photos/solo.png"))).unwrap();
    rt.frame(4.0 / 60.0);
    let solo = rt.state.results[3].as_ref().unwrap().as_ref().unwrap();
    assert_eq!(solo.len(), 1);
    assert_eq!(solo[0].name(), "solo.png");
}

#[test]
fn pick_photos_unsupported_on_overlay_embedded_android_and_desktop_host() {
    // 1. Native overlay standalone presenter answers PhotoPickerError::Unsupported immediately.
    let mut overlay = new_rt();
    overlay.host.native_overlay = true;
    overlay.update(|_, tx| {
        tx.pick_photos(PhotoPickerOptions::default(), |s: &mut PhotoState, res, _| {
            s.results.push(res);
        });
    });
    #[cfg(not(target_arch = "wasm32"))]
    {
        let mut presenter = crate::file_dialog::Presenter::default();
        assert!(presenter.open_standalone_core(overlay.core_mut()));
    }
    #[cfg(target_arch = "wasm32")]
    overlay.core_mut().refuse_file_dialog_unsupported("cannot open a file dialog while the overlay is hidden");
    assert!(overlay.file_dialog().is_none());
    overlay.frame(1.0 / 60.0);
    assert_eq!(overlay.state.results[0].as_ref().err(), Some(&PhotoPickerError::Unsupported));

    // 2. Default embedded host (host.file_dialogs == false) answers Unsupported.
    let start = crate::time::now();
    let mut embedded = new_rt();
    let mut clock = crate::frame::clock::FrameClock::new(start);
    embedded.wall_start = Some(start);
    embedded.update(|_, tx| {
        tx.pick_photos(PhotoPickerOptions::default(), |s: &mut PhotoState, res, _| {
            s.results.push(res);
        });
    });
    {
        let (core, mut app) = embedded.split_mut();
        crate::platform::embed_frame::step_and_flush(&mut clock, core, &mut app, start, false);
    }
    assert!(embedded.file_dialog().is_none());
    embedded.frame(1.0 / 60.0);
    assert_eq!(embedded.state.results[0].as_ref().err(), Some(&PhotoPickerError::Unsupported));

    // 3. Android host picker bridge starts PickAction::Photos and resolves picked read-only handles.
    let mut android = new_rt();
    android.update(|_, tx| {
        tx.pick_photos(PhotoPickerOptions::default(), |s: &mut PhotoState, res, _| {
            s.results.push(res);
        });
    });
    let crate::platform::android::picker::PickStep::Start(req) =
        crate::platform::android::picker::take_pick(android.core_mut())
    else {
        panic!("expected PickStep::Start for Android photo picker");
    };
    assert_eq!(
        req.action,
        crate::platform::android::picker::PickAction::Photos {
            filter: PhotoFilter::Images,
            selection_limit: Some(NonZeroUsize::MIN),
            representation: PhotoRepresentation::Compatible,
        }
    );
    struct DummyPhoto(crate::platform::android::picker::PickProviderSpec);
    impl crate::file_dialog::FileHandleProvider for DummyPhoto {
        fn reader(&self) -> std::io::Result<Box<dyn std::io::Read + Send>> {
            Ok(Box::new(std::io::Cursor::new(b"img".to_vec())))
        }
        fn mime(&self) -> Option<&str> { self.0.mime.as_deref() }
        fn size(&self) -> Option<u64> { self.0.size }
    }
    crate::platform::android::picker::deliver_pick(
        android.core_mut(),
        req.id,
        crate::platform::android::picker::PickAnswer::Picked(vec![
            crate::platform::android::picker::PickedDocument {
                uri: "content://media/picker/0/1".into(),
                name: "shot.jpg".into(),
                mime: "image/jpeg".into(),
                size: Some(3),
            },
        ]),
        |spec| {
            assert!(spec.read_only, "Android photo picker handles must be read-only");
            DummyPhoto(spec)
        },
    );
    android.frame(1.0 / 60.0);
    let picked = android.state.results[0].as_ref().unwrap().as_ref().unwrap();
    assert_eq!(picked.len(), 1);
    assert_eq!(picked[0].name(), "shot.jpg");
    assert_eq!(picked[0].mime(), Some("image/jpeg"));
    assert_eq!(picked[0].size(), Some(3));
    assert_eq!(picked[0].read_bytes().unwrap(), b"img");
    assert_eq!(picked[0].write_bytes(b"x").unwrap_err().kind(), std::io::ErrorKind::Unsupported);

    // 4. Desktop presenter contract: take_photo_picker claims id once and answers Unsupported.
    let mut desktop = new_rt();
    desktop.update(|_, tx| {
        tx.pick_photos(PhotoPickerOptions::default(), |s: &mut PhotoState, res, _| {
            s.results.push(res);
        });
    });
    let (id, opts) = desktop.core_mut().take_photo_picker().expect("claimed photo picker");
    assert_eq!(opts, PhotoPickerOptions::default());
    assert!(desktop.core_mut().take_photo_picker().is_none(), "not claimed twice");
    desktop.answer_file_dialog(id, Ok(DialogAnswer::Unsupported));
    desktop.frame(1.0 / 60.0);
    assert_eq!(desktop.state.results[0].as_ref().err(), Some(&PhotoPickerError::Unsupported));
}

#[test]
fn pick_photos_busy_failed_and_window_cancel_semantics() {
    let mut rt = new_rt();

    // First photo picker stays open; concurrent pick_photos and pick_file both fail as busy.
    rt.update(|_, tx| {
        tx.pick_photos(PhotoPickerOptions::default(), |s: &mut PhotoState, res, _| {
            s.results.push(res);
        });
        tx.pick_photos(PhotoPickerOptions::default(), |s: &mut PhotoState, res, _| {
            s.results.push(res);
        });
        tx.pick_file(FileDialogOptions::default(), |s: &mut PhotoState, res, _| {
            if let Err(e) = res {
                s.file_errors.push(e.0);
            }
        });
    });
    rt.frame(1.0 / 60.0);
    assert_eq!(
        rt.state.results[0].as_ref().err(),
        Some(&PhotoPickerError::Failed("a file dialog is already open".into()))
    );
    assert_eq!(rt.state.file_errors, ["a file dialog is already open"]);

    // Explicit platform failure delivers PhotoPickerError::Failed(msg).
    let (id, _) = rt.core_mut().take_photo_picker().expect("original picker still open");
    rt.answer_file_dialog(id, Err(FileDialogError("failed to copy selected photo".into())));
    rt.frame(2.0 / 60.0);
    assert_eq!(
        rt.state.results[1].as_ref().err(),
        Some(&PhotoPickerError::Failed("failed to copy selected photo".into()))
    );

    // Window teardown cancels pending photo picker with Ok(None).
    rt.update(|_, tx| {
        tx.pick_photos(PhotoPickerOptions::default(), |s: &mut PhotoState, res, _| {
            s.results.push(res);
        });
    });
    rt.cancel_file_dialogs();
    assert!(rt.file_dialog().is_none());
    assert!(rt.state.results[2].as_ref().unwrap().is_none());

    // Hidden-window refusal answers Failed(why).
    rt.update(|_, tx| {
        tx.pick_photos(PhotoPickerOptions::default(), |s: &mut PhotoState, res, _| {
            s.results.push(res);
        });
    });
    rt.refuse_file_dialog("cannot open a file dialog while the window is hidden");
    rt.frame(3.0 / 60.0);
    assert_eq!(
        rt.state.results[3].as_ref().err(),
        Some(&PhotoPickerError::Failed(
            "cannot open a file dialog while the window is hidden".into()
        ))
    );
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn ios_photo_picker_planning_and_temp_file_cleanup() {
    use crate::platform::ios::picker::{
        IosModalPick, PHPICKER_REPRESENTATION_COMPATIBLE, PHPICKER_REPRESENTATION_CURRENT,
        copy_to_temp_photo_handle, enable_host_file_dialogs, photo_mime_for_extension,
        phpicker_representation_mode, phpicker_selection_limit, preferred_photo_type_identifier,
        resolve_photo_file_name, take_modal_pick,
    };

    assert_eq!(phpicker_representation_mode(PhotoRepresentation::Current), PHPICKER_REPRESENTATION_CURRENT);
    assert_eq!(phpicker_representation_mode(PhotoRepresentation::Compatible), PHPICKER_REPRESENTATION_COMPATIBLE);
    assert_eq!(PHPICKER_REPRESENTATION_CURRENT, 1);
    assert_eq!(PHPICKER_REPRESENTATION_COMPATIBLE, 2);

    assert_eq!(phpicker_selection_limit(None), 0);
    assert_eq!(phpicker_selection_limit(NonZeroUsize::new(1)), 1);
    assert_eq!(phpicker_selection_limit(NonZeroUsize::new(3)), 3);

    assert_eq!(preferred_photo_type_identifier(PhotoFilter::Images, true, false, None), "public.image");
    assert_eq!(preferred_photo_type_identifier(PhotoFilter::Videos, false, true, None), "public.movie");
    assert_eq!(
        preferred_photo_type_identifier(PhotoFilter::ImagesAndVideos, true, true, None),
        "public.movie"
    );
    assert_eq!(
        preferred_photo_type_identifier(PhotoFilter::ImagesAndVideos, true, false, None),
        "public.image"
    );
    assert_eq!(
        preferred_photo_type_identifier(PhotoFilter::Images, false, false, Some("public.heic")),
        "public.heic"
    );
    assert_eq!(
        preferred_photo_type_identifier(PhotoFilter::Images, false, false, None),
        "public.item"
    );

    // Transcoded URL extension wins over extensionless or outdated suggestedName.
    assert_eq!(
        resolve_photo_file_name(0, Some("IMG_0042"), Some("tmp123.jpeg")),
        "IMG_0042.jpeg"
    );
    assert_eq!(
        resolve_photo_file_name(0, Some("IMG_0042.HEIC"), Some("tmp123.jpeg")),
        "IMG_0042.jpeg"
    );
    assert_eq!(
        resolve_photo_file_name(0, Some("../secret/IMG_0042.png"), Some("raw.png")),
        "IMG_0042.png"
    );
    assert_eq!(resolve_photo_file_name(2, None, None), "photo-3");

    assert_eq!(photo_mime_for_extension("jpeg"), Some("image/jpeg"));
    assert_eq!(photo_mime_for_extension("HEIC"), Some("image/heic"));
    assert_eq!(photo_mime_for_extension("mov"), Some("video/quicktime"));
    assert_eq!(photo_mime_for_extension("mp4"), Some("video/mp4"));
    assert_eq!(photo_mime_for_extension("unknown"), None);

    // iOS host opt-in keeps photo picker pending for take_modal_pick.
    let mut rt = new_rt();
    enable_host_file_dialogs(rt.core_mut());
    rt.update(|_, tx| {
        let opts = PhotoPickerOptions::new()
            .filter(PhotoFilter::ImagesAndVideos)
            .unlimited()
            .representation(PhotoRepresentation::Current);
        tx.pick_photos(opts, |s: &mut PhotoState, res, _| s.results.push(res));
    });
    match take_modal_pick(rt.core_mut()) {
        Some(IosModalPick::Photos(req)) => {
            assert_eq!(req.filter, PhotoFilter::ImagesAndVideos);
            assert_eq!(req.selection_limit, 0);
            assert_eq!(req.representation, PhotoRepresentation::Current);
        }
        other => panic!("expected IosModalPick::Photos, got {other:?}"),
    }

    // Temp photo handle copies bytes, reports size/mime, rejects writes, and stays readable even
    // after the FileHandle itself is dropped while a reader is still open.
    let src_dir = std::env::temp_dir().join(format!("rune-photo-test-src-{}", std::process::id()));
    std::fs::create_dir_all(&src_dir).unwrap();
    let src_file = src_dir.join("sample.jpeg");
    std::fs::write(&src_file, b"fake-jpeg-payload").unwrap();

    let handle = copy_to_temp_photo_handle(&src_file, "IMG_0007.jpeg").unwrap();
    // Delete source immediately (simulating iOS deleting the provider file on handler return).
    drop(std::fs::remove_dir_all(&src_dir));

    assert_eq!(handle.name(), "IMG_0007.jpeg");
    assert_eq!(handle.mime(), Some("image/jpeg"));
    assert_eq!(handle.size(), Some(17));
    assert_eq!(handle.path(), None);
    assert_eq!(
        handle.writer().err().map(|e| e.kind()),
        Some(std::io::ErrorKind::Unsupported)
    );

    let mut reader = handle.reader().unwrap();
    drop(handle);
    let mut buf = Vec::new();
    reader.read_to_end(&mut buf).unwrap();
    assert_eq!(buf, b"fake-jpeg-payload");
    drop(reader);
}
