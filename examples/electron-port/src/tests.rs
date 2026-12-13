use rune::{CloseResponse, Env, QuitResponse, Runtime, Tx, WindowPlacement};

use crate::desktop::{on_close_request, on_quit_request};
use crate::state::{
    UnsavedPrompt, WindowSlot, Workspace, decode_placement, encode_placement, parse_deep_link,
};
use crate::view::view;

#[test]
fn deep_link_parser_extracts_document_id_and_rejects_other_schemes() {
    assert_eq!(
        parse_deep_link("electronport://open/architecture"),
        Some("architecture".into())
    );
    assert_eq!(
        parse_deep_link("ELECTRONPORT://open/ipc-notes/?ref=tray#top"),
        Some("ipc-notes".into())
    );
    assert_eq!(parse_deep_link("https://example.com/open/doc"), None);
    assert_eq!(parse_deep_link("electronport://open/"), None);
    assert_eq!(parse_deep_link("electronport://open/a/b"), None);
}

#[test]
fn placement_round_trip_preserves_geometry_and_flags() {
    let original = WindowPlacement {
        position: (120, 80),
        content_size: (900, 620),
        scale: 2.0,
        maximized: true,
        full_screen: false,
        restore: Some(((100, 60), (760, 500))),
        ..WindowPlacement::default()
    };
    let decoded = decode_placement(encode_placement(original));
    assert_eq!(decoded.position, original.position);
    assert_eq!(decoded.content_size, original.content_size);
    assert_eq!(decoded.scale, original.scale);
    assert_eq!(decoded.maximized, original.maximized);
    assert_eq!(decoded.full_screen, original.full_screen);
    assert_eq!(decoded.restore, original.restore);
}

#[test]
fn unsaved_close_and_quit_defer_until_saved() {
    let mut rt = Runtime::new(
        Workspace::default_for_scene(),
        view,
        (760.0, 500.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    assert_eq!(rt.state.unsaved_count(), 0);

    // Mark active document dirty via the toolbar/editor toggle button.
    let (x, y) = rt.find("toggle-dirty").unwrap();
    rt.pointer_down(x, y);
    rt.pointer_up(x, y);
    rt.frame(0.1);
    assert_eq!(rt.state.unsaved_count(), 1);

    // Close and quit requests must defer and open the confirmation dialog.
    let mut close_resp = CloseResponse::Close;
    rt.update(|s: &mut Workspace, tx: &mut Tx| close_resp = on_close_request(s, tx));
    rt.frame(0.2);
    assert_eq!(close_resp, CloseResponse::Defer);
    assert_eq!(rt.state.prompt, UnsavedPrompt::Close(WindowSlot::Main));
    assert!(rt.find("unsaved-dialog").is_some());

    let mut quit_resp = QuitResponse::Quit;
    rt.update(|s: &mut Workspace, tx: &mut Tx| quit_resp = on_quit_request(s, tx));
    rt.frame(0.3);
    assert_eq!(quit_resp, QuitResponse::Defer);
    assert_eq!(rt.state.prompt, UnsavedPrompt::Quit);

    // Saving clears dirty state so close and quit proceed cleanly.
    rt.update(|s: &mut Workspace, tx: &mut Tx| s.save_all(tx).unwrap());
    rt.frame(0.4);
    assert_eq!(rt.state.unsaved_count(), 0);
    rt.update(|s: &mut Workspace, tx: &mut Tx| {
        close_resp = on_close_request(s, tx);
        quit_resp = on_quit_request(s, tx);
    });
    assert_eq!(close_resp, CloseResponse::Close);
    assert_eq!(quit_resp, QuitResponse::Quit);
}

#[test]
fn main_and_secondary_views_render_different_documents_from_shared_state() {
    let mut ws = Workspace::default_for_scene();
    ws.main_doc = 0;
    ws.secondary_doc = 2;

    let mut main_rt = Runtime::new(ws, view, (760.0, 500.0), Env::new(true, 1.0));
    main_rt.set_window_key(Some("main"));
    main_rt.frame(0.0);
    assert!(main_rt.find("doc-row-0").is_some());
    assert!(main_rt.find("doc-row-2").is_some());

    main_rt.set_window_key(Some("secondary"));
    main_rt.frame(0.1);
    assert!(main_rt.find("doc-editor").is_some());
    assert!(main_rt.find("taskbar-badge").is_some());
}

#[test]
fn loopback_update_check_and_restart_consent_roundtrip() {
    let mut rt = Runtime::new(
        Workspace::default_for_scene(),
        view,
        (760.0, 500.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    assert!(rt.find("update-bar").is_some());
    assert!(rt.find("btn-update-check").is_some());

    // Checking the loopback feed verifies the Ed25519-signed manifest and offers v0.2.0.
    rt.update(|s: &mut Workspace, _: &mut Tx| s.check_for_updates());
    rt.frame(0.1);
    assert!(rt.find("btn-update-download").is_some());

    // Staging moves to Ready and surfaces "Restart to Update".
    rt.update(|s: &mut Workspace, _: &mut Tx| s.download_update());
    rt.frame(0.2);
    assert!(rt.find("btn-update-restart").is_some());

    // With a dirty document, requesting update restart defers via on_quit_request.
    rt.state.docs[0].dirty = true;
    let mut quit_resp = QuitResponse::Quit;
    rt.update(|s: &mut Workspace, tx: &mut Tx| {
        s.request_update_restart(tx);
        quit_resp = crate::desktop::on_quit_request_with_reason(s, rune::QuitReason::Update, tx);
    });
    rt.frame(0.3);
    assert_eq!(quit_resp, QuitResponse::Defer);
    assert_eq!(rt.state.prompt, UnsavedPrompt::UpdateRestart);
    assert!(rt.find("unsaved-dialog").is_some());

    // Cancelling the prompt invokes tx.cancel_quit() and restores the Ready banner.
    rt.update(|s: &mut Workspace, tx: &mut Tx| s.cancel_prompt(tx));
    rt.frame(0.4);
    assert_eq!(rt.state.prompt, UnsavedPrompt::None);
    assert!(rt.find("btn-update-restart").is_some());
}

#[test]
fn save_all_persists_real_bytes_and_fails_closed_on_write_error() {
    let dir = std::env::temp_dir().join(format!(
        "rune-electron-port-save-test-{}",
        std::process::id()
    ));
    std::fs::remove_dir_all(&dir).ok();
    std::fs::create_dir_all(&dir).unwrap();
    let doc_path = dir.join("checklist.md");

    let mut ws = Workspace::default_for_scene();
    ws.drafts_dir = dir.join("drafts");
    ws.docs[0].path = Some(doc_path.clone());
    ws.docs[0]
        .body
        .replace_text("Saved payload bytes from Save & Quit".to_owned());
    ws.docs[0].dirty = true;

    let mut rt = Runtime::new(ws, view, (760.0, 500.0), Env::new(true, 1.0));
    rt.frame(0.0);
    assert_eq!(rt.state.unsaved_count(), 1);

    rt.update(|s: &mut Workspace, tx: &mut Tx| s.save_all_and_quit(tx));
    rt.frame(0.1);
    assert_eq!(rt.state.unsaved_count(), 0);
    assert_eq!(
        std::fs::read_to_string(&doc_path).unwrap(),
        "Saved payload bytes from Save & Quit"
    );

    // Point doc at a nonexistent parent directory (unwritable without mkdir) and verify fail-closed.
    rt.state.docs[0].path = Some(dir.join("missing-parent-dir").join("blocked.md"));
    rt.state.docs[0]
        .body
        .replace_text("Must not be silently lost".to_owned());
    rt.state.docs[0].dirty = true;
    rt.state.updater.set_scene_awaiting_quit();
    rt.state.prompt = UnsavedPrompt::UpdateRestart;

    rt.update(|s: &mut Workspace, tx: &mut Tx| s.save_all_and_quit(tx));
    rt.frame(0.2);
    assert_eq!(
        rt.state.unsaved_count(),
        1,
        "dirty edit must be preserved on write error"
    );
    assert!(rt.state.status.contains("Save failed"));
    assert!(
        rt.find("btn-update-restart").is_some(),
        "updater must return to Ready on save failure"
    );

    std::fs::remove_dir_all(&dir).ok();
}
