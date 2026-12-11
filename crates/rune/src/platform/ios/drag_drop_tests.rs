use std::io::Cursor;
use std::path::PathBuf;

use rune_transfer::drag_out::{
    DragImage, DragItem, DragOperation, DragOperations, DragOutcome, PromisedFile,
};

use crate::{Cx, DropFeedback, El, Env, FileHandle, Runtime, col, el};

use super::drag_drop::*;

#[test]
fn el_and_node_sizes_remain_untouched_on_64bit() {
    #[cfg(target_pointer_width = "64")]
    {
        assert_eq!(std::mem::size_of::<El>(), 160, "El must remain 160 bytes");
        assert_eq!(
            std::mem::size_of::<crate::runtime::Node>(),
            144,
            "Node must remain 144 bytes"
        );
    }
}

#[test]
fn uti_classification_maps_files_images_urls_and_text_with_priority() {
    // 1. File URL with concrete image subtype prefers concrete extension.
    let plan = classify_provider_utis(&[UTI_FILE_URL, UTI_JPEG, UTI_UTF8_PLAIN_TEXT], Some("IMG_01"))
        .expect("file-url + jpeg must classify");
    assert_eq!(
        plan.kind,
        DropItemKind::File {
            type_id: UTI_JPEG.to_owned(),
            ext: Some("jpg"),
        }
    );
    assert_eq!(plan.hover_path(), Some(PathBuf::from("IMG_01.jpg")));

    // 2. Pure image item (Photos / Safari drag).
    let plan = classify_provider_utis(&[UTI_IMAGE, UTI_HEIC], None).expect("heic must classify");
    assert_eq!(
        plan.kind,
        DropItemKind::Image {
            type_id: UTI_HEIC.to_owned(),
            ext: "heic",
        }
    );
    assert_eq!(plan.hover_path(), Some(PathBuf::from("Image.heic")));

    // 3. Generic public.image falls back to png.
    let plan = classify_provider_utis(&[UTI_IMAGE], Some("clip")).expect("generic image");
    assert_eq!(
        plan.kind,
        DropItemKind::Image {
            type_id: UTI_IMAGE.to_owned(),
            ext: "png",
        }
    );
    assert_eq!(plan.hover_path(), Some(PathBuf::from("clip.png")));

    // 4. Document UTI without file-url (iPadOS Files PDF).
    let plan = classify_provider_utis(&["com.adobe.pdf"], Some("invoice")).expect("pdf");
    assert_eq!(
        plan.kind,
        DropItemKind::File {
            type_id: "com.adobe.pdf".to_owned(),
            ext: Some("pdf"),
        }
    );
    assert_eq!(plan.hover_path(), Some(PathBuf::from("invoice.pdf")));

    // 5. URL takes precedence over plain text fallback on Safari links.
    let plan = classify_provider_utis(&[UTI_URL, UTI_UTF8_PLAIN_TEXT], None).expect("url");
    assert_eq!(plan.kind, DropItemKind::Url);
    assert_eq!(plan.hover_path(), None);

    // 6. Plain text.
    let plan = classify_provider_utis(&[UTI_UTF8_PLAIN_TEXT], None).expect("utf8 text");
    assert_eq!(
        plan.kind,
        DropItemKind::Text {
            type_id: UTI_UTF8_PLAIN_TEXT.to_owned(),
        }
    );
    assert_eq!(plan.hover_path(), None);

    // 7. Unknown private UTI only -> unsupported.
    assert_eq!(
        classify_provider_utis(&["com.example.private-opaque-blob"], None),
        None
    );
}

#[test]
fn can_handle_session_checks_targets_local_within_app_and_utis() {
    assert!(can_handle_session_utis(&[UTI_UTF8_PLAIN_TEXT], true, false, false));
    assert!(can_handle_session_utis(&[UTI_URL], true, false, false));
    assert!(can_handle_session_utis(&[UTI_FILE_URL], true, false, false));
    assert!(can_handle_session_utis(&[UTI_IMAGE], true, false, false));

    // No drop targets mounted -> refuse.
    assert!(!can_handle_session_utis(&[UTI_IMAGE], false, false, false));
    // Local drag without within_app() -> refuse; with within_app() -> accept.
    assert!(!can_handle_session_utis(&[UTI_IMAGE], true, true, false));
    assert!(can_handle_session_utis(&[UTI_IMAGE], true, true, true));
    // Unsupported private UTI -> refuse.
    assert!(!can_handle_session_utis(&["com.example.private"], true, false, false));
}

#[test]
fn session_planning_handles_files_text_mixed_and_item_cap() {
    assert_eq!(
        plan_drop_session(&[(&[UTI_PNG], Some("photo"))]),
        DropSessionKind::Files(vec![PathBuf::from("photo.png")])
    );
    assert_eq!(
        plan_drop_session(&[(&[UTI_UTF8_PLAIN_TEXT], None)]),
        DropSessionKind::Text
    );
    assert_eq!(
        plan_drop_session(&[(&[UTI_URL], None)]),
        DropSessionKind::Text
    );
    assert_eq!(
        plan_drop_session(&[(&[UTI_JPEG], Some("a")), (&[UTI_UTF8_PLAIN_TEXT], None)]),
        DropSessionKind::FilesAndText(vec![PathBuf::from("a.jpg")])
    );
    assert_eq!(
        plan_drop_session(&[(&["com.example.unknown"], None)]),
        DropSessionKind::Unsupported
    );

    // Enforces MAX_DROP_ITEMS cap against oversized drop sessions.
    let many: Vec<(&[&str], Option<&str>)> = vec![(&[UTI_PNG], Some("x")); MAX_DROP_ITEMS + 20];
    match plan_drop_session(&many) {
        DropSessionKind::Files(paths) => assert_eq!(paths.len(), MAX_DROP_ITEMS),
        other => panic!("expected capped Files, got {other:?}"),
    }
}

#[test]
fn uti_extension_and_mime_round_trips() {
    assert_eq!(extension_for_uti(UTI_PNG), Some("png"));
    assert_eq!(extension_for_uti(UTI_JPEG), Some("jpg"));
    assert_eq!(extension_for_uti(UTI_HEIC), Some("heic"));
    assert_eq!(extension_for_uti(UTI_IMAGE), Some("png"));
    assert_eq!(extension_for_uti("com.adobe.pdf"), Some("pdf"));
    assert_eq!(extension_for_uti(UTI_UTF8_PLAIN_TEXT), Some("txt"));
    assert_eq!(extension_for_uti("com.example.unknown"), None);

    assert_eq!(uti_for_extension("PNG"), Some(UTI_PNG));
    assert_eq!(uti_for_extension("jpeg"), Some(UTI_JPEG));
    assert_eq!(uti_for_extension("pdf"), Some("com.adobe.pdf"));
    assert_eq!(uti_for_extension("superlongext"), None);

    assert_eq!(uti_for_mime("image/png"), Some(UTI_PNG));
    assert_eq!(uti_for_mime("text/plain; charset=utf-8"), Some(UTI_UTF8_PLAIN_TEXT));
    assert_eq!(uti_for_mime("application/pdf"), Some("com.adobe.pdf"));
    assert_eq!(uti_for_mime("application/x-custom"), None);
}

#[test]
fn dropped_url_sanitization_rejects_unsafe_schemes_and_oversized_payloads() {
    assert_eq!(
        sanitize_dropped_url("https://example.com/path?q=1#top").as_deref(),
        Some("https://example.com/path?q=1#top")
    );
    assert_eq!(
        sanitize_dropped_url("  mailto:team@example.com  ").as_deref(),
        Some("mailto:team@example.com")
    );
    assert_eq!(sanitize_dropped_url("javascript:alert(1)"), None);
    assert_eq!(sanitize_dropped_url("JAVASCRIPT:void(0)"), None);
    assert_eq!(sanitize_dropped_url("vbscript:msgbox(1)"), None);
    assert_eq!(sanitize_dropped_url("file:///etc/passwd"), None);
    assert_eq!(sanitize_dropped_url("//evil.example/a"), None);
    assert_eq!(sanitize_dropped_url("https://example.com/a\nb"), None);
    assert_eq!(sanitize_dropped_url("https://example.com/a b"), None);
    assert_eq!(sanitize_dropped_url("https://"), None);

    // Byte decoding strips trailing NULs and rejects oversized URLs.
    let mut budget = MAX_DROP_TOTAL_BYTES;
    assert_eq!(
        decode_dropped_url_bytes_capped(b"https://rune.dev/docs\0\0", &mut budget).as_deref(),
        Some("https://rune.dev/docs")
    );
    assert_eq!(budget, MAX_DROP_TOTAL_BYTES - 21);
    assert_eq!(
        decode_dropped_url_bytes_capped(b"javascript:alert(1)", &mut budget),
        None
    );
    assert_eq!(budget, MAX_DROP_TOTAL_BYTES - 21);
    let huge_url = format!("https://example.com/{}", "a".repeat(20_000));
    assert_eq!(
        decode_dropped_url_bytes_capped(huge_url.as_bytes(), &mut budget),
        None
    );
    assert_eq!(budget, MAX_DROP_TOTAL_BYTES - 21);
}

#[test]
fn dropped_text_decoding_enforces_byte_cap() {
    let mut budget = MAX_DROP_TOTAL_BYTES;
    assert_eq!(
        decode_dropped_text_bytes_capped(b"hello world\0", &mut budget).as_deref(),
        Some("hello world")
    );
    assert_eq!(budget, MAX_DROP_TOTAL_BYTES - 11);
    assert_eq!(decode_dropped_text_bytes_capped(b"", &mut budget), None);
    assert_eq!(decode_dropped_text_bytes_capped(b"\0\0", &mut budget), None);
    let oversized = vec![b'x'; MAX_DROP_TEXT_BYTES + 1];
    assert_eq!(decode_dropped_text_bytes_capped(&oversized, &mut budget), None);
    assert_eq!(budget, MAX_DROP_TOTAL_BYTES - 11);
}

#[test]
fn subtype_uti_conformance_matches_across_can_handle_hover_and_drop() {
    // 1. Built-in subtype UTIs (text, image, url, media/archive) match consistently across
    //    canHandleSession, sessionDidUpdate (hover), and performDrop classification.
    assert!(can_handle_session_utis(&["public.utf16-plain-text"], true, false, false));
    assert_eq!(
        plan_drop_session(&[(&["public.utf16-plain-text"], None)]),
        DropSessionKind::Text
    );
    assert_eq!(
        classify_provider_utis(&["public.utf16-plain-text"], None),
        Some(DropItemPlan {
            kind: DropItemKind::Text {
                type_id: UTI_PLAIN_TEXT.to_owned(),
            },
            suggested_name: None,
        })
    );

    assert!(can_handle_session_utis(&["public.camera-raw-image"], true, false, false));
    assert_eq!(
        plan_drop_session(&[(&["public.camera-raw-image"], Some("shot.dng"))]),
        DropSessionKind::Files(vec![PathBuf::from("shot.dng")])
    );
    assert_eq!(
        classify_provider_utis(&["public.camera-raw-image"], Some("shot.dng")),
        Some(DropItemPlan {
            kind: DropItemKind::Image {
                type_id: UTI_IMAGE.to_owned(),
                ext: "png",
            },
            suggested_name: Some("shot.dng".to_owned()),
        })
    );

    assert!(can_handle_session_utis(
        &["com.apple.web-internet-location"],
        true,
        false,
        false
    ));
    assert_eq!(
        plan_drop_session(&[(&["com.apple.web-internet-location"], None)]),
        DropSessionKind::Text
    );
    assert_eq!(
        classify_provider_utis(&["com.apple.web-internet-location"], None),
        Some(DropItemPlan {
            kind: DropItemKind::Url,
            suggested_name: None,
        })
    );

    // 2. Dynamic / custom app-defined subtype UTIs resolved via NSItemProvider conformance.
    let custom_text = classify_provider_with_conformance(
        &["com.example.custom-note"],
        None,
        |uti| uti == UTI_PLAIN_TEXT || uti == UTI_TEXT,
    )
    .expect("custom plain-text subtype must classify");
    assert_eq!(
        custom_text.kind,
        DropItemKind::Text {
            type_id: UTI_PLAIN_TEXT.to_owned(),
        }
    );
    assert!(can_handle_session(true, true, false, false));
    assert_eq!(
        plan_drop_session_from_plans([custom_text]),
        DropSessionKind::Text
    );

    let custom_image = classify_provider_with_conformance(
        &["com.example.custom-raster"],
        Some("sketch"),
        |uti| uti == UTI_IMAGE,
    )
    .expect("custom image subtype must classify");
    assert_eq!(
        custom_image.kind,
        DropItemKind::Image {
            type_id: UTI_IMAGE.to_owned(),
            ext: "png",
        }
    );
    assert_eq!(
        plan_drop_session_from_plans([custom_image]),
        DropSessionKind::Files(vec![PathBuf::from("sketch.png")])
    );

    let custom_url = classify_provider_with_conformance(
        &["com.example.custom-link"],
        None,
        |uti| uti == UTI_URL,
    )
    .expect("custom URL subtype must classify");
    assert_eq!(custom_url.kind, DropItemKind::Url);
    assert_eq!(
        plan_drop_session_from_plans([custom_url]),
        DropSessionKind::Text
    );

    let unknown = classify_provider_with_conformance(
        &["com.example.opaque-blob"],
        None,
        |_| false,
    );
    assert_eq!(unknown, None);
    assert!(!can_handle_session(false, true, false, false));
    assert_eq!(
        plan_drop_session_from_plans(std::iter::empty()),
        DropSessionKind::Unsupported
    );
}

#[test]
fn shared_drop_budget_counts_files_images_urls_and_text_together() {
    assert_eq!(MAX_DROP_TOTAL_BYTES, 256 * 1024 * 1024);

    let dir = create_drop_temp_dir().expect("create temp drop dir");
    let src_file = dir.join("source.bin");
    std::fs::write(&src_file, [0x42u8; 20]).expect("write source file");

    let mut budget = 64u64;

    // 1. Staged file consumes 20 bytes (44 left).
    let staged_file = stage_dropped_file_capped(&src_file, &dir, "doc.bin", 1024, &mut budget)
        .expect("stage file within shared budget");
    assert!(staged_file.exists());
    assert_eq!(budget, 44);

    // 2. Staged image consumes 10 bytes (34 left).
    let staged_img = stage_dropped_bytes_capped(&[1u8; 10], &dir, "pic.png", 1024, &mut budget)
        .expect("stage image within shared budget");
    assert!(staged_img.exists());
    assert_eq!(budget, 34);

    // 3. Dropped URL consumes 18 bytes (16 left).
    let url = decode_dropped_url_bytes_capped(b"https://rune.dev/a", &mut budget)
        .expect("decode URL within shared budget");
    assert_eq!(url, "https://rune.dev/a");
    assert_eq!(budget, 16);

    // 4. Invalid URL does not consume budget.
    assert_eq!(
        decode_dropped_url_bytes_capped(b"javascript:alert(1)", &mut budget),
        None
    );
    assert_eq!(budget, 16);

    // 5. Text exceeding remaining budget is rejected without consuming budget.
    assert_eq!(
        decode_dropped_text_bytes_capped(&[b't'; 17], &mut budget),
        None
    );
    assert_eq!(budget, 16);

    // 6. Text fitting remaining budget succeeds and exhausts budget to 0.
    let text = decode_dropped_text_bytes_capped(&[b't'; 16], &mut budget)
        .expect("decode text fitting remaining budget");
    assert_eq!(text.len(), 16);
    assert_eq!(budget, 0);

    // 7. Once exhausted by text/URL + files/images, all payload kinds are rejected.
    assert_eq!(
        decode_dropped_url_bytes_capped(b"https://a.co", &mut budget),
        None
    );
    assert_eq!(decode_dropped_text_bytes_capped(b"x", &mut budget), None);
    let img_err = stage_dropped_bytes_capped(&[9u8; 4], &dir, "over.png", 1024, &mut budget)
        .expect_err("image must fail when budget is exhausted");
    assert_eq!(img_err.kind(), std::io::ErrorKind::InvalidData);
    let file_err = stage_dropped_file_capped(&src_file, &dir, "over.bin", 1024, &mut budget)
        .expect_err("file must fail when budget is exhausted");
    assert_eq!(file_err.kind(), std::io::ErrorKind::InvalidData);

    // 8. Lossy UTF-8 expansion is charged against budget so decoded bytes cannot overrun cap.
    let mut small_budget = 4u64;
    assert_eq!(
        decode_dropped_text_bytes_capped(&[0xFF, 0xFF], &mut small_budget),
        None
    );
    assert_eq!(small_budget, 4);
    let mut exact_budget = 6u64;
    let decoded = decode_dropped_text_bytes_capped(&[0xFF, 0xFF], &mut exact_budget)
        .expect("lossy replacement chars fit in 6 bytes");
    assert_eq!(decoded.len(), 6);
    assert_eq!(exact_budget, 0);

    drop(std::fs::remove_dir_all(&dir));
}

#[test]
fn leaf_filename_sanitization_strips_traversal_and_control_chars() {
    assert_eq!(sanitize_leaf_name("../../etc/passwd"), "passwd");
    assert_eq!(sanitize_leaf_name("..\\..\\evil:name\x00.png"), "evilname.png");
    assert_eq!(sanitize_leaf_name("...hidden.jpg"), "hidden.jpg");
    assert_eq!(sanitize_leaf_name(".."), "");
    assert_eq!(
        sanitize_drop_file_name(0, Some("../photo"), Some("tmp.jpg"), Some("png")),
        "photo.jpg"
    );
    assert_eq!(
        sanitize_drop_file_name(2, None, None, Some("heic")),
        "drop-3.heic"
    );
}

#[test]
fn bounded_copy_and_stage_enforces_caps_and_cleans_up_on_overflow() {
    let dir = create_drop_temp_dir().expect("create temp drop dir");
    let dest_ok = dir.join("small.bin");
    let mut budget = 1024u64;
    let data = vec![0xABu8; 512];
    let mut cursor = Cursor::new(&data);
    let written = copy_reader_capped(&mut cursor, &dest_ok, 1024, &mut budget).expect("small copy");
    assert_eq!(written, 512);
    assert_eq!(budget, 512);
    assert_eq!(std::fs::read(&dest_ok).expect("read small"), data);

    // Per-file cap exceeded -> returns error and removes partial file.
    let dest_over = dir.join("too-big.bin");
    let big = vec![0xCDu8; 300];
    let mut big_cursor = Cursor::new(&big);
    let err = copy_reader_capped(&mut big_cursor, &dest_over, 200, &mut budget)
        .expect_err("must reject file over per-file cap");
    assert_eq!(err.kind(), std::io::ErrorKind::InvalidData);
    assert!(!dest_over.exists(), "overflowed file must be removed");
    assert_eq!(budget, 512, "failed copy must not consume budget");

    // Batch budget cap exceeded -> rejected before writing.
    let dest_budget = dir.join("over-budget.bin");
    let over_budget = vec![0xEEu8; 600];
    let err = write_bytes_capped(&over_budget, &dest_budget, 1024, &mut budget)
        .expect_err("must reject bytes over remaining batch budget");
    assert_eq!(err.kind(), std::io::ErrorKind::InvalidData);
    assert!(!dest_budget.exists());

    // Directory passed as file URL source -> rejected.
    let err = stage_dropped_file_capped(&dir, &dir, "dir.bin", 1024, &mut budget)
        .expect_err("directory must be rejected");
    assert_eq!(err.kind(), std::io::ErrorKind::InvalidInput);

    // Valid staged file + collision-free naming.
    let staged1 = stage_dropped_file_capped(&dest_ok, &dir, "small.bin", 1024, &mut budget)
        .expect("stage regular file");
    assert_ne!(staged1, dest_ok);
    assert!(staged1.exists());
    assert_eq!(budget, 0);

    // Valid staged bytes when budget restored.
    let mut img_budget = 1024u64;
    let staged_img =
        stage_dropped_bytes_capped(&[1, 2, 3, 4], &dir, "pic.png", 1024, &mut img_budget)
            .expect("stage image bytes");
    assert_eq!(std::fs::read(&staged_img).expect("read staged img"), [1, 2, 3, 4]);
    assert_eq!(img_budget, 1020);

    drop(std::fs::remove_dir_all(&dir));
}

#[test]
fn uikit_operation_and_outcome_mappings() {
    assert_eq!(allowed_operations(false), DragOperations::COPY);
    assert_eq!(
        allowed_operations(true),
        DragOperations::COPY | DragOperations::MOVE
    );
    assert_eq!(drop_operation_to_uikit(None), UI_DROP_OPERATION_CANCEL);
    assert_eq!(
        drop_operation_to_uikit(Some(DragOperation::Copy)),
        UI_DROP_OPERATION_COPY
    );
    assert_eq!(
        drop_operation_to_uikit(Some(DragOperation::Move)),
        UI_DROP_OPERATION_MOVE
    );
    assert_eq!(
        drop_operation_to_uikit(Some(DragOperation::Link)),
        UI_DROP_OPERATION_COPY
    );
    assert_eq!(
        uikit_operation_to_outcome(UI_DROP_OPERATION_COPY),
        DragOutcome::Copied
    );
    assert_eq!(
        uikit_operation_to_outcome(UI_DROP_OPERATION_MOVE),
        DragOutcome::Moved
    );
    assert_eq!(
        uikit_operation_to_outcome(UI_DROP_OPERATION_CANCEL),
        DragOutcome::Cancelled
    );
}

#[test]
fn assemble_loaded_drop_preserves_order_and_joins_text() {
    let assembled = assemble_loaded_drop(vec![
        Some(LoadedDropItem::File(PathBuf::from("/tmp/a.png"))),
        None,
        Some(LoadedDropItem::Text("line one".into())),
        Some(LoadedDropItem::File(PathBuf::from("/tmp/b.pdf"))),
        Some(LoadedDropItem::Text("line two".into())),
    ]);
    assert_eq!(
        assembled.paths,
        vec![PathBuf::from("/tmp/a.png"), PathBuf::from("/tmp/b.pdf")]
    );
    assert_eq!(assembled.text.as_deref(), Some("line one\nline two"));
}

#[test]
fn drag_out_plan_maps_text_url_png_files_promises_and_preview() {
    let png = vec![0x89, b'P', b'N', b'G'];
    let preview = DragImage::png(png.clone()).size(64.0, 48.0);
    let item = DragItem::new()
        .url_with_title("https://example.com/café", "Cafe Docs")
        .png(png.clone())
        .data("text/html", b"<b>hi</b>".as_slice())
        .promise_bytes("export.pdf", || Ok(b"%PDF-1.7".to_vec()))
        .image(preview)
        .allow_move()
        .within_app();

    let plan = plan_drag_out(&item);
    assert!(plan.has_items());
    assert!(plan.within_app);
    assert!(plan.allows_move);
    assert_eq!(
        plan.url,
        Some((
            "https://example.com/caf%C3%A9".to_owned(),
            Some("Cafe Docs".to_owned())
        ))
    );
    // Plain text falls back to sanitized URL when no explicit text or files are set.
    assert_eq!(plan.text.as_deref(), Some("https://example.com/caf%C3%A9"));
    assert_eq!(plan.png.as_deref(), Some(png.as_slice()));
    assert_eq!(
        plan.promises,
        vec![("export.pdf".to_owned(), "com.adobe.pdf".to_owned())]
    );
    assert_eq!(plan.custom.len(), 1);
    assert_eq!(plan.custom[0].0, "public.html");
    assert_eq!(plan.preview_png, Some((png, Some((64.0, 48.0)))));

    // Explicit PromisedFile MIME wins over filename extension.
    let mime_item = DragItem::new()
        .promised_file(PromisedFile::bytes("raw", || Ok(b"{}".to_vec())).mime("application/json"));
    let mime_plan = plan_drag_out(&mime_item);
    assert_eq!(
        mime_plan.promises,
        vec![("raw".to_owned(), "public.json".to_owned())]
    );

    // Empty DragItem produces no items.
    assert!(!plan_drag_out(&DragItem::new()).has_items());
}

#[test]
fn drop_hover_tracker_transitions_cleanly_through_enter_move_exit_drop_end() {
    let mut tracker = DropHoverTracker::default();
    assert!(!tracker.is_hovering());
    assert!(!tracker.exit());
    assert!(!tracker.end());

    // Unsupported session does not enter hover.
    assert_eq!(
        tracker.update(DropSessionKind::Unsupported, (10.0, 10.0), false),
        None
    );
    assert!(!tracker.is_hovering());

    // Enter -> Move -> Exit.
    assert_eq!(
        tracker.update(DropSessionKind::Text, (20.0, 30.0), false),
        Some(DropHoverStep::Enter {
            kind: DropSessionKind::Text,
            at: (20.0, 30.0),
            allowed: DragOperations::COPY,
        })
    );
    assert!(tracker.is_hovering());
    tracker.record_operation(Some(DragOperation::Copy));
    assert_eq!(
        tracker.update(DropSessionKind::Text, (40.0, 50.0), true),
        Some(DropHoverStep::Move {
            at: (40.0, 50.0),
            allowed: DragOperations::COPY | DragOperations::MOVE,
        })
    );
    assert!(tracker.exit());
    assert!(!tracker.is_hovering());
    assert!(!tracker.exit());

    // Re-enter -> Move -> PerformDrop -> End clears hover once.
    assert!(matches!(
        tracker.update(
            DropSessionKind::Files(vec![PathBuf::from("a.png")]),
            (15.0, 25.0),
            true,
        ),
        Some(DropHoverStep::Enter { .. })
    ));
    tracker.record_operation(Some(DragOperation::Move));
    let commit = tracker.begin_drop((16.0, 26.0), true);
    assert_eq!(
        commit,
        DropCommit {
            at: (16.0, 26.0),
            allowed: DragOperations::COPY | DragOperations::MOVE,
            operation: Some(DragOperation::Move),
        }
    );
    assert!(tracker.end());
    assert!(!tracker.is_hovering());
    assert!(!tracker.end());
}

#[test]
fn runtime_hit_tests_drag_out_source_and_leaves_non_draggable_areas_untouched() {
    #[derive(Default)]
    struct AppState {
        starts: usize,
        outcomes: Vec<DragOutcome>,
        button_presses: usize,
    }

    fn view(_: &AppState, _: &mut Cx<AppState>) -> El {
        col()
            .key("root")
            .size(300.0, 300.0)
            .child(
                el().key("card")
                    .size(120.0, 80.0)
                    .drag_out(|_: &AppState| {
                        Some(
                            DragItem::new()
                                .text("card-payload")
                                .url("https://example.com/card")
                                .allow_move(),
                        )
                    })
                    .on_drag_start(|s: &mut AppState, _| s.starts += 1)
                    .on_drag_end(|s: &mut AppState, outcome, _| s.outcomes.push(outcome))
                    .child(
                        el().key("inner-btn")
                            .size(40.0, 40.0)
                            .on_press(|s: &mut AppState| s.button_presses += 1),
                    ),
            )
            .child(el().key("plain").size(120.0, 80.0))
    }

    let mut rt = Runtime::new(AppState::default(), view, (300.0, 300.0), Env::new(true, 1.0));
    rt.frame(0.0);

    // Non-draggable area returns None so normal touch scrolling/gestures stay untouched.
    assert!(rt.begin_drag_out_at_window(20.0, 120.0).is_none());
    // Out-of-viewport point returns None.
    assert!(rt.begin_drag_out_at_window(400.0, 20.0).is_none());
    // Interactive child button inside draggable card does not get stolen by card's drag_out.
    assert!(rt.begin_drag_out_at_window(20.0, 20.0).is_none());

    // Draggable card region extracts DragOutStart and fires on_drag_start -> on_drag_end.
    let start = rt
        .begin_drag_out_at_window(80.0, 40.0)
        .expect("card drag source must match");
    assert_eq!(start.item.plain_text(), Some("card-payload"));
    assert_eq!(start.item.url_str(), Some("https://example.com/card"));
    assert!(start.item.allows_move());
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.starts, 1);

    rt.finish_drag_out(start.path, DragOutcome::Moved);
    rt.frame(2.0 / 60.0);
    assert_eq!(rt.state.outcomes, vec![DragOutcome::Moved]);
}

#[test]
fn runtime_drop_hover_feedback_and_delivery_transitions() {
    #[derive(Default)]
    struct DropApp {
        img_hover: Vec<bool>,
        text_hover: Vec<bool>,
        dropped_files: Vec<PathBuf>,
        dropped_handles: Vec<String>,
        dropped_texts: Vec<String>,
    }

    fn view(_: &DropApp, _: &mut Cx<DropApp>) -> El {
        col()
            .key("root")
            .size(300.0, 300.0)
            .child(
                el().key("images")
                    .size(200.0, 100.0)
                    .accepts_extensions(&["png", "jpg"])
                    .drop_feedback(|_: &DropApp, info| {
                        if info.allowed().contains(DragOperation::Move) {
                            DropFeedback::move_files()
                        } else {
                            DropFeedback::copy()
                        }
                    })
                    .on_drop_hover(|s: &mut DropApp, over, _| s.img_hover.push(over))
                    .on_drop_files(|s: &mut DropApp, files, _| {
                        s.dropped_files.extend_from_slice(files);
                    })
                    .on_drop_file_handles(|s: &mut DropApp, handles: &[FileHandle], _| {
                        s.dropped_handles
                            .extend(handles.iter().map(|h| h.name().to_owned()));
                    }),
            )
            .child(
                el().key("notes")
                    .size(200.0, 100.0)
                    .on_drop_hover(|s: &mut DropApp, over, _| s.text_hover.push(over))
                    .on_drop_text(|s: &mut DropApp, text, _| s.dropped_texts.push(text.to_owned())),
            )
    }

    let mut rt = Runtime::new(DropApp::default(), view, (300.0, 300.0), Env::new(true, 1.0));
    rt.frame(0.0);
    assert!(rt.has_drop_targets());

    // Hover PNG over images zone with Copy only -> UIDropOperationCopy.
    rt.drag_files_with(
        vec![PathBuf::from("Image.png")],
        Some((50.0, 50.0)),
        crate::Mods::default(),
        DragOperations::COPY,
    );
    assert_eq!(
        drop_operation_to_uikit(rt.evaluate_drop_operation()),
        UI_DROP_OPERATION_COPY
    );
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.img_hover, vec![true]);

    // Move with Move allowed -> UIDropOperationMove.
    rt.drag_files_to_with(
        Some((60.0, 50.0)),
        crate::Mods::default(),
        DragOperations::COPY | DragOperations::MOVE,
    );
    assert_eq!(
        drop_operation_to_uikit(rt.evaluate_drop_operation()),
        UI_DROP_OPERATION_MOVE
    );

    // Move off target onto empty space -> UIDropOperationCancel, hover clears.
    rt.drag_files_to_with(
        Some((250.0, 250.0)),
        crate::Mods::default(),
        DragOperations::COPY,
    );
    assert_eq!(
        drop_operation_to_uikit(rt.evaluate_drop_operation()),
        UI_DROP_OPERATION_CANCEL
    );
    rt.frame(2.0 / 60.0);
    assert_eq!(rt.state.img_hover, vec![true, false]);

    // Drop staged PNG file onto images zone -> both on_drop_files and on_drop_file_handles fire.
    rt.drop_files_with(
        vec![PathBuf::from("/tmp/photo.png")],
        Some((50.0, 50.0)),
        crate::Mods::default(),
        DragOperations::COPY,
        Some(DragOperation::Copy),
    );
    rt.frame(3.0 / 60.0);
    assert_eq!(rt.state.dropped_files, vec![PathBuf::from("/tmp/photo.png")]);
    assert_eq!(rt.state.dropped_handles, vec!["photo.png".to_owned()]);

    // Hover & drop sanitized URL / text onto notes zone, then leave cleanly.
    rt.drag_text_with(
        Some((50.0, 150.0)),
        crate::Mods::default(),
        DragOperations::COPY,
    );
    assert_eq!(
        drop_operation_to_uikit(rt.evaluate_drop_operation()),
        UI_DROP_OPERATION_COPY
    );
    rt.frame(4.0 / 60.0);
    assert_eq!(rt.state.text_hover, vec![true]);

    rt.drag_files_leave();
    rt.frame(5.0 / 60.0);
    assert_eq!(rt.state.text_hover, vec![true, false]);

    rt.drop_text_with(
        "https://example.com/shared",
        Some((50.0, 150.0)),
        crate::Mods::default(),
        DragOperations::COPY,
        Some(DragOperation::Copy),
    );
    rt.frame(6.0 / 60.0);
    assert_eq!(
        rt.state.dropped_texts,
        vec!["https://example.com/shared".to_owned()]
    );
}