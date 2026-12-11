use super::*;
use rune::{Env, Runtime};

#[test]
fn notes_view_renders_themed_icon_or_not_found_fallback_cleanly() {
    let mut state = Notes {
        selected: 0,
        focused: true,
        represented_attached: true,
        edited: [false; NOTES.len()],
        prompt: UnsavedPrompt::None,
        cache: None,
        icons: Vec::new(),
    };
    state.load_icons(Arc::new(|| {}), true);
    assert_eq!(state.icons.len(), NOTES.len());
    for icon in &state.icons {
        assert!(icon.is_ready());
        assert!(icon.size().is_some() || icon.is_not_found());
    }
    let mut rt = Runtime::new(state, notes_view, (560.0, 340.0), Env { system_dark: true, scale: 2.0 });
    rt.frame(0.0);
    assert!(rt.find("note-0").is_some());
    assert!(rt.find("note-3").is_some());
    assert!(rt.find("toggle-edited").is_some());
    assert!(rt.find("toggle-file").is_some());
}

#[test]
fn notes_document_controls_toggle_edited_and_represented_file() {
    let state = Notes {
        selected: 0,
        focused: true,
        represented_attached: true,
        edited: [false; NOTES.len()],
        prompt: UnsavedPrompt::None,
        cache: None,
        icons: Vec::new(),
    };
    let mut rt = Runtime::new(state, notes_view, (560.0, 340.0), Env { system_dark: true, scale: 2.0 });
    rt.frame(0.0);
    assert!(!rt.state.edited[0]);
    assert!(rt.state.represented_attached);

    let (x, y) = rt.find("toggle-edited").unwrap();
    rt.pointer_down(x, y);
    rt.pointer_up(x, y);
    rt.frame(0.1);
    assert!(rt.state.edited[0]);

    let (fx, fy) = rt.find("toggle-file").unwrap();
    rt.pointer_down(fx, fy);
    rt.pointer_up(fx, fy);
    rt.frame(0.2);
    assert!(!rt.state.represented_attached);
}

#[test]
fn notes_close_request_defers_when_edited_and_dialog_cancels_or_closes() {
    let state = Notes {
        selected: 0,
        focused: true,
        represented_attached: true,
        edited: [false; NOTES.len()],
        prompt: UnsavedPrompt::None,
        cache: None,
        icons: Vec::new(),
    };
    let mut rt = Runtime::new(state, notes_view, (560.0, 340.0), Env { system_dark: true, scale: 2.0 });
    rt.frame(0.0);

    // Clean notes allow immediate close without opening the confirmation dialog.
    let mut decision = CloseResponse::Defer;
    rt.update(|s, tx| decision = notes_close_request(s, tx));
    assert_eq!(decision, CloseResponse::Close);
    assert_eq!(rt.state.prompt, UnsavedPrompt::None);

    // Mark a note edited, then trigger close request -> defers and displays modal dialog.
    rt.update(|s, tx| {
        s.edited[0] = true;
        tx.set_document_edited(true);
        decision = notes_close_request(s, tx);
    });
    assert_eq!(decision, CloseResponse::Defer);
    assert_eq!(rt.state.prompt, UnsavedPrompt::Close);
    rt.frame(0.1);
    assert!(rt.find("close-confirm-dialog").is_some());

    // Accessibility tree exposes the dialog and its action buttons.
    let tree = rt.accessibility_tree();
    assert!(tree.nodes.iter().any(|(_, n)| n.role() == rune::accesskit::Role::Dialog && n.label() == Some("Unsaved changes")));
    for expected in ["Cancel", "Discard & Close", "Save & Close"] {
        assert!(
            tree.nodes.iter().any(|(_, n)| n.role() == rune::accesskit::Role::Button && n.label() == Some(expected)),
            "missing dialog button {expected}",
        );
    }

    // Cancel dismisses the dialog and keeps the window open without requesting close.
    let (cx, cy) = rt.find("close-cancel").unwrap();
    rt.pointer_down(cx, cy);
    rt.pointer_up(cx, cy);
    rt.frame(0.2);
    assert_eq!(rt.state.prompt, UnsavedPrompt::None);
    assert!(rt.find("close-confirm-dialog").is_none());
    assert_eq!(rt.shell_request, None);

    // Trigger again and confirm Save & Close -> clears unsaved state and requests programmatic close.
    rt.update(|s, tx| decision = notes_close_request(s, tx));
    assert_eq!(decision, CloseResponse::Defer);
    rt.frame(0.3);
    let (sx, sy) = rt.find("close-save").unwrap();
    rt.pointer_down(sx, sy);
    rt.pointer_up(sx, sy);
    rt.frame(0.4);
    assert_eq!(rt.state.prompt, UnsavedPrompt::None);
    assert!(!rt.state.has_unsaved());
    assert_eq!(rt.shell_request, Some(rune::Shell::Close));
}

#[test]
fn notes_quit_request_defers_when_edited_and_dialog_cancels_or_quits() {
    let state = Notes {
        selected: 0,
        focused: true,
        represented_attached: true,
        edited: [false; NOTES.len()],
        prompt: UnsavedPrompt::None,
        cache: None,
        icons: Vec::new(),
    };
    let mut rt = Runtime::new(state, notes_view, (560.0, 340.0), Env { system_dark: true, scale: 2.0 });
    rt.frame(0.0);

    let mut decision = QuitResponse::Defer;
    rt.update(|s, tx| decision = notes_quit_request(s, tx));
    assert_eq!(decision, QuitResponse::Quit);
    assert_eq!(rt.state.prompt, UnsavedPrompt::None);

    rt.update(|s, tx| {
        s.edited[0] = true;
        tx.set_document_edited(true);
        decision = notes_quit_request(s, tx);
    });
    assert_eq!(decision, QuitResponse::Defer);
    assert_eq!(rt.state.prompt, UnsavedPrompt::Quit);
    rt.frame(0.1);
    assert!(rt.find("close-confirm-dialog").is_some());

    let tree = rt.accessibility_tree();
    assert!(tree.nodes.iter().any(|(_, n)| n.role() == rune::accesskit::Role::Dialog && n.label() == Some("Unsaved changes")));
    for expected in ["Cancel", "Discard & Quit", "Save & Quit"] {
        assert!(
            tree.nodes.iter().any(|(_, n)| n.role() == rune::accesskit::Role::Button && n.label() == Some(expected)),
            "missing dialog button {expected}",
        );
    }

    let (cx, cy) = rt.find("close-cancel").unwrap();
    rt.pointer_down(cx, cy);
    rt.pointer_up(cx, cy);
    rt.frame(0.2);
    assert_eq!(rt.state.prompt, UnsavedPrompt::None);
    assert_eq!(rt.shell_request, None);

    rt.update(|s, tx| decision = notes_quit_request(s, tx));
    assert_eq!(decision, QuitResponse::Defer);
    rt.frame(0.3);
    let (sx, sy) = rt.find("close-save").unwrap();
    rt.pointer_down(sx, sy);
    rt.pointer_up(sx, sy);
    rt.frame(0.4);
    assert_eq!(rt.state.prompt, UnsavedPrompt::None);
    assert!(!rt.state.has_unsaved());
    assert_eq!(rt.shell_request, Some(rune::Shell::Quit));
}
