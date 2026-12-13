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

#[test]
fn async_save_preserves_newer_edits_and_cancels_quit() {
    let dir = std::env::temp_dir().join(format!(
        "rune-electron-port-race-test-{}",
        std::process::id()
    ));
    std::fs::remove_dir_all(&dir).ok();
    std::fs::create_dir_all(&dir).unwrap();
    let doc_path = dir.join("race.md");

    let mut ws = Workspace::with_drafts_dir(
        std::sync::Arc::new(std::sync::Mutex::new(rune::prefs::Prefs::memory())),
        None,
        None,
        dir.join("drafts"),
    );
    ws.docs[0].path = Some(doc_path.clone());
    ws.docs[0].body.replace_text("Revision 1 text".to_owned());
    ws.docs[0].dirty = true;
    ws.docs[0].revision = 1;

    let mut rt = Runtime::new(ws, view, (760.0, 500.0), Env::new(true, 1.0));
    rt.frame(0.0);

    // Snapshot write job at revision 1 as if spawned onto a background thread.
    let jobs = rt.state.dirty_write_jobs(&[0]);
    let op_id = rt
        .state
        .begin_pending_save(crate::persistence::SaveIntent::Quit, &jobs);
    let saved = crate::persistence::persist_doc_writes(&rt.state.save_gate, jobs);

    // User types newer edits while the background save is in flight.
    rt.update(|s: &mut Workspace, tx: &mut Tx| {
        s.docs[0]
            .body
            .replace_text("Revision 2 newer edit".to_owned());
        s.mark_current_edited(WindowSlot::Main, tx);
    });
    assert_eq!(rt.state.docs[0].revision, 2);
    assert!(rt.state.docs[0].dirty);

    // Background save for revision 1 completes: must NOT clear dirty or quit!
    let mut proceeded = true;
    rt.update(|s: &mut Workspace, tx: &mut Tx| {
        proceeded = s.apply_save_completion(op_id, crate::persistence::SaveIntent::Quit, saved, tx);
    });
    assert!(!proceeded, "stale revision save must not proceed to quit");
    assert!(rt.state.docs[0].dirty, "newer edit must remain dirty");
    assert!(rt.state.status.contains("Newer edits arrived"));

    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn untitled_draft_persists_and_reloads_on_restart() {
    let dir = std::env::temp_dir().join(format!(
        "rune-electron-port-draft-reload-{}",
        std::process::id()
    ));
    std::fs::remove_dir_all(&dir).ok();
    let drafts = dir.join("drafts");

    let ws = Workspace::with_drafts_dir(
        std::sync::Arc::new(std::sync::Mutex::new(rune::prefs::Prefs::memory())),
        None,
        None,
        drafts.clone(),
    );
    let mut rt = Runtime::new(ws, view, (760.0, 500.0), Env::new(true, 1.0));
    rt.frame(0.0);

    // Create a new untitled draft, edit it, and save via Save & Quit.
    rt.update(|s: &mut Workspace, tx: &mut Tx| {
        s.new_doc(WindowSlot::Main, tx);
        s.active_doc_mut(WindowSlot::Main)
            .body
            .replace_text("Durable untitled draft body".to_owned());
        s.mark_current_edited(WindowSlot::Main, tx);
        s.save_all_and_quit(tx);
    });
    assert_eq!(rt.state.unsaved_count(), 0);

    // Simulate app relaunch pointing at the same persistent drafts directory.
    let reloaded = Workspace::with_drafts_dir(
        std::sync::Arc::new(std::sync::Mutex::new(rune::prefs::Prefs::memory())),
        None,
        None,
        drafts,
    );
    let draft = reloaded
        .docs
        .iter()
        .find(|d| d.id == "draft-4")
        .expect("saved untitled draft must reload on startup");
    assert_eq!(draft.body.text, "Durable untitled draft body");
    assert!(!draft.dirty);
    assert!(draft.path.as_ref().is_some_and(|p| p.is_file()));

    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn failed_install_answer_surfaces_error_and_allows_retry() {
    let mut rt = Runtime::new(
        Workspace::default_for_scene(),
        view,
        (760.0, 500.0),
        Env::new(true, 1.0),
    );
    rt.state.updater.set_scene_awaiting_quit();
    rt.frame(0.0);

    let mut surfaced = None;
    rt.update(|s: &mut Workspace, tx: &mut Tx| {
        surfaced = s.updater.handle_install_answer(
            Err("staged update artifact SHA-256 verification failed".to_owned()),
            tx,
        );
        if let Some(ref msg) = surfaced {
            s.status = msg.clone();
        }
    });
    rt.frame(0.1);
    assert!(
        surfaced
            .as_deref()
            .is_some_and(|m| m.contains("SHA-256 verification failed"))
    );
    assert!(
        matches!(
            rt.state.updater.state,
            crate::update_demo::UpdateDemoState::Error(_)
        ),
        "failed install must move updater into Error state"
    );
    assert!(
        rt.find("btn-update-check").is_some(),
        "Error banner must expose Retry Check button for fresh retry"
    );
}

#[test]
fn older_save_revision_never_overwrites_newer_disk_commit() {
    let dir = std::env::temp_dir().join(format!(
        "rune-electron-port-stale-disk-{}",
        std::process::id()
    ));
    std::fs::remove_dir_all(&dir).ok();
    std::fs::create_dir_all(&dir).unwrap();
    let doc_path = dir.join("ordered.md");

    let ws = Workspace::with_drafts_dir(
        std::sync::Arc::new(std::sync::Mutex::new(rune::prefs::Prefs::memory())),
        None,
        None,
        dir.join("drafts"),
    );
    let rev1 = crate::persistence::DocWriteJob {
        instance_id: ws.docs[0].instance_id,
        submit_seq: ws.save_gate.next_seq(),
        title: "Migration checklist".to_owned(),
        revision: 1,
        path: doc_path.clone(),
        contents: "Stale revision 1 bytes".to_owned(),
        create_parent: false,
        explicit_path: Some(doc_path.clone()),
    };
    let rev2 = crate::persistence::DocWriteJob {
        submit_seq: ws.save_gate.next_seq(),
        revision: 2,
        contents: "Newer revision 2 bytes".to_owned(),
        ..rev1.clone()
    };

    // Newer revision 2 commits to disk first; late-arriving revision 1 must be skipped cleanly.
    let saved2 = crate::persistence::persist_doc_writes(&ws.save_gate, vec![rev2]).unwrap();
    assert_eq!(saved2.len(), 1);
    let saved1 = crate::persistence::persist_doc_writes(&ws.save_gate, vec![rev1]).unwrap();
    assert!(saved1.is_empty(), "stale revision must not overwrite disk");
    assert_eq!(
        std::fs::read_to_string(&doc_path).unwrap(),
        "Newer revision 2 bytes"
    );

    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn unique_doc_ids_across_relaunch_and_duplicate_basenames() {
    let dir = std::env::temp_dir().join(format!(
        "rune-electron-port-unique-ids-{}",
        std::process::id()
    ));
    std::fs::remove_dir_all(&dir).ok();
    let drafts = dir.join("drafts");
    std::fs::create_dir_all(&drafts).unwrap();
    std::fs::write(drafts.join("draft-1.md"), "Restored draft 1").unwrap();
    std::fs::write(drafts.join("doc-7.md"), "Restored doc 7").unwrap();

    let ws = Workspace::with_drafts_dir(
        std::sync::Arc::new(std::sync::Mutex::new(rune::prefs::Prefs::memory())),
        None,
        None,
        drafts.clone(),
    );
    assert!(
        ws.next_doc_num > 7,
        "next_doc_num must advance past loaded draft-1/doc-7"
    );

    let mut rt = Runtime::new(ws, view, (760.0, 500.0), Env::new(true, 1.0));
    rt.frame(0.0);

    // Creating and saving a new untitled draft must allocate a distinct ID & file path.
    rt.update(|s: &mut Workspace, tx: &mut Tx| {
        s.new_doc(WindowSlot::Main, tx);
        s.active_doc_mut(WindowSlot::Main)
            .body
            .replace_text("Fresh untitled draft".to_owned());
        s.mark_current_edited(WindowSlot::Main, tx);
        s.save_all_and_quit(tx);
    });
    let new_doc = rt.state.active_doc(WindowSlot::Main);
    assert_ne!(new_doc.id, "draft-1");
    assert_ne!(new_doc.id, "doc-7");
    assert_eq!(
        std::fs::read_to_string(drafts.join("draft-1.md")).unwrap(),
        "Restored draft 1"
    );
    assert_eq!(
        std::fs::read_to_string(drafts.join("doc-7.md")).unwrap(),
        "Restored doc 7"
    );
    assert_eq!(
        std::fs::read_to_string(new_doc.path.as_ref().unwrap()).unwrap(),
        "Fresh untitled draft"
    );

    // Opening two files with identical basenames must produce two strictly distinct doc.ids.
    let dir_a = dir.join("a");
    let dir_b = dir.join("b");
    std::fs::create_dir_all(&dir_a).unwrap();
    std::fs::create_dir_all(&dir_b).unwrap();
    let file_a = dir_a.join("notes.md");
    let file_b = dir_b.join("notes.md");
    std::fs::write(&file_a, "from a").unwrap();
    std::fs::write(&file_b, "from b").unwrap();

    rt.update(|s: &mut Workspace, tx: &mut Tx| {
        s.open_from_paths(WindowSlot::Main, vec![file_a.clone(), file_b.clone()], tx);
    });
    let len = rt.state.docs.len();
    let id_a = &rt.state.docs[len - 2].id;
    let id_b = &rt.state.docs[len - 1].id;
    assert_ne!(
        id_a, id_b,
        "duplicate basenames must receive unique doc IDs"
    );

    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn delete_and_reopen_same_basename_commits_fresh_revision() {
    let dir = std::env::temp_dir().join(format!(
        "rune-electron-port-reopen-id-{}",
        std::process::id()
    ));
    std::fs::remove_dir_all(&dir).ok();
    std::fs::create_dir_all(&dir).unwrap();
    let file_path = dir.join("notes.md");
    std::fs::write(&file_path, "initial").unwrap();

    let ws = Workspace::with_drafts_dir(
        std::sync::Arc::new(std::sync::Mutex::new(rune::prefs::Prefs::memory())),
        None,
        None,
        dir.join("drafts"),
    );
    let mut rt = Runtime::new(ws, view, (760.0, 500.0), Env::new(true, 1.0));
    rt.frame(0.0);

    // Open notes.md, edit to rev 5, save, then delete from workspace.
    rt.update(|s: &mut Workspace, tx: &mut Tx| {
        s.open_from_paths(WindowSlot::Main, vec![file_path.clone()], tx);
        let idx = s.active_index(WindowSlot::Main);
        s.docs[idx].body.replace_text("rev 5 content".to_owned());
        s.docs[idx].dirty = true;
        s.docs[idx].revision = 5;
        assert!(s.save_active(WindowSlot::Main, tx));
        s.delete_doc(idx, WindowSlot::Main, tx);
    });
    assert_eq!(
        std::fs::read_to_string(&file_path).unwrap(),
        "rev 5 content"
    );

    // Reopen the same basename: gets a fresh monotonic instance_id so rev 1 commits cleanly.
    rt.update(|s: &mut Workspace, tx: &mut Tx| {
        s.open_from_paths(WindowSlot::Main, vec![file_path.clone()], tx);
        let idx = s.active_index(WindowSlot::Main);
        s.docs[idx]
            .body
            .replace_text("fresh rev 1 content".to_owned());
        s.docs[idx].dirty = true;
        s.docs[idx].revision = 1;
        assert!(s.save_active(WindowSlot::Main, tx));
    });
    assert_eq!(
        std::fs::read_to_string(&file_path).unwrap(),
        "fresh rev 1 content"
    );

    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn concurrent_first_saves_of_untitled_doc_reuse_single_draft_file() {
    let dir = std::env::temp_dir().join(format!(
        "rune-electron-port-single-draft-{}",
        std::process::id()
    ));
    std::fs::remove_dir_all(&dir).ok();
    let drafts = dir.join("drafts");

    let ws = Workspace::with_drafts_dir(
        std::sync::Arc::new(std::sync::Mutex::new(rune::prefs::Prefs::memory())),
        None,
        None,
        drafts.clone(),
    );
    let first = crate::persistence::DocWriteJob {
        instance_id: 99,
        submit_seq: ws.save_gate.next_seq(),
        title: "Draft 99".to_owned(),
        revision: 1,
        path: drafts.join("draft-99.md"),
        contents: "First draft snapshot".to_owned(),
        create_parent: true,
        explicit_path: None,
    };
    let second = crate::persistence::DocWriteJob {
        submit_seq: ws.save_gate.next_seq(),
        revision: 2,
        contents: "Second draft snapshot".to_owned(),
        ..first.clone()
    };

    let s1 = crate::persistence::persist_doc_writes(&ws.save_gate, vec![first]).unwrap();
    let s2 = crate::persistence::persist_doc_writes(&ws.save_gate, vec![second]).unwrap();
    assert_eq!(s1.len(), 1);
    assert_eq!(s2.len(), 1);
    assert_eq!(
        s1[0].path, s2[0].path,
        "both saves must reuse one draft file"
    );
    assert_eq!(
        std::fs::read_to_string(&s2[0].path).unwrap(),
        "Second draft snapshot"
    );
    let md_count = std::fs::read_dir(&drafts)
        .unwrap()
        .filter_map(Result::ok)
        .filter(|e| e.path().extension().and_then(|x| x.to_str()) == Some("md"))
        .count();
    assert_eq!(md_count, 1, "must not create duplicate draft files");

    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn deleted_doc_stale_save_never_overwrites_reopened_file() {
    let dir = std::env::temp_dir().join(format!(
        "rune-electron-port-deleted-stale-{}",
        std::process::id()
    ));
    std::fs::remove_dir_all(&dir).ok();
    std::fs::create_dir_all(&dir).unwrap();
    let file_path = dir.join("shared.md");
    std::fs::write(&file_path, "initial").unwrap();

    let ws = Workspace::with_drafts_dir(
        std::sync::Arc::new(std::sync::Mutex::new(rune::prefs::Prefs::memory())),
        None,
        None,
        dir.join("drafts"),
    );
    let mut rt = Runtime::new(ws, view, (760.0, 500.0), Env::new(true, 1.0));
    rt.frame(0.0);

    // Open shared.md as doc A, snapshot an in-flight save job, then delete doc A before it runs.
    let mut doc_a_jobs = Vec::new();
    rt.update(|s: &mut Workspace, tx: &mut Tx| {
        s.open_from_paths(WindowSlot::Main, vec![file_path.clone()], tx);
        let idx = s.active_index(WindowSlot::Main);
        s.docs[idx]
            .body
            .replace_text("stale doc A bytes".to_owned());
        s.docs[idx].dirty = true;
        s.docs[idx].revision = 3;
        doc_a_jobs = s.dirty_write_jobs(&[idx]);
        s.delete_doc(idx, WindowSlot::Main, tx);
    });
    assert_eq!(doc_a_jobs.len(), 1);

    // Reopen the same path as doc B and commit doc B's save to disk.
    rt.update(|s: &mut Workspace, tx: &mut Tx| {
        s.open_from_paths(WindowSlot::Main, vec![file_path.clone()], tx);
        let idx = s.active_index(WindowSlot::Main);
        s.docs[idx]
            .body
            .replace_text("fresh doc B bytes".to_owned());
        s.docs[idx].dirty = true;
        s.docs[idx].revision = 1;
        assert!(s.save_active(WindowSlot::Main, tx));
    });
    assert_eq!(
        std::fs::read_to_string(&file_path).unwrap(),
        "fresh doc B bytes"
    );

    // Late-arriving queued save from deleted doc A must be skipped without touching disk.
    let stale_res =
        crate::persistence::persist_doc_writes(&rt.state.save_gate, doc_a_jobs).unwrap();
    assert!(
        stale_res.is_empty(),
        "deleted doc's stale save must be skipped"
    );
    assert_eq!(
        std::fs::read_to_string(&file_path).unwrap(),
        "fresh doc B bytes"
    );

    // Even for two live instances targeting the same path, an older submit_seq cannot overwrite
    // a newer submit_seq commit at that path.
    let old_seq = rt.state.save_gate.next_seq();
    let new_seq = rt.state.save_gate.next_seq();
    let newer_job = crate::persistence::DocWriteJob {
        instance_id: 201,
        submit_seq: new_seq,
        title: "Doc 201".to_owned(),
        revision: 1,
        path: file_path.clone(),
        contents: "newer submit_seq bytes".to_owned(),
        create_parent: false,
        explicit_path: Some(file_path.clone()),
    };
    let older_job = crate::persistence::DocWriteJob {
        instance_id: 200,
        submit_seq: old_seq,
        title: "Doc 200".to_owned(),
        revision: 1,
        path: file_path.clone(),
        contents: "older submit_seq bytes".to_owned(),
        create_parent: false,
        explicit_path: Some(file_path.clone()),
    };
    assert_eq!(
        crate::persistence::persist_doc_writes(&rt.state.save_gate, vec![newer_job])
            .unwrap()
            .len(),
        1
    );
    assert!(
        crate::persistence::persist_doc_writes(&rt.state.save_gate, vec![older_job])
            .unwrap()
            .is_empty()
    );
    assert_eq!(
        std::fs::read_to_string(&file_path).unwrap(),
        "newer submit_seq bytes"
    );

    std::fs::remove_dir_all(&dir).ok();
}
