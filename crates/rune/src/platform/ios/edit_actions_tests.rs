use super::edit_actions::{EditAction, from_selector_name};
use crate::clipboard::{Client as ClipboardClient, memory};
use crate::{Cx, El, Env, Runtime, TextEdit, TextStyle, col, text, text_input};

fn style() -> TextStyle {
    TextStyle::new(14.0, 400.0).lh(20.0)
}

#[test]
fn selector_names_map_standard_clipboard_select_all_and_undo_redo_actions() {
    assert_eq!(from_selector_name("copy:"), Some(EditAction::Copy));
    assert_eq!(from_selector_name("cut:"), Some(EditAction::Cut));
    assert_eq!(from_selector_name("paste:"), Some(EditAction::Paste));
    assert_eq!(from_selector_name("selectAll:"), Some(EditAction::SelectAll));
    assert_eq!(from_selector_name("undo:"), Some(EditAction::Undo));
    assert_eq!(from_selector_name("redo:"), Some(EditAction::Redo));
    assert_eq!(from_selector_name("delete:"), None);
    assert_eq!(from_selector_name(""), None);
}

#[test]
fn edit_actions_copy_cut_paste_select_all_round_trip_through_clipboard_client() {
    #[derive(Default)]
    struct S {
        note: TextEdit,
        pasted: Vec<String>,
    }

    fn view(s: &S, _cx: &mut Cx<S>) -> El {
        col()
            .size(390.0, 200.0)
            .on_paste(|s: &mut S, text: &str, _| s.pasted.push(text.to_owned()))
            .child(
                text_input(&s.note, style())
                    .key("note")
                    .label("Note")
                    .w(300.0)
                    .h(44.0)
                    .on_edit(|s: &mut S| &mut s.note),
            )
    }

    let mem = memory();
    let mut client = ClipboardClient::default();
    client.use_memory(&mem);

    let mut rt = Runtime::new(
        S { note: TextEdit::new("Hello iOS"), pasted: Vec::new() },
        view,
        (390.0, 200.0),
        Env::new(true, 3.0),
    );
    rt.frame(0.0);

    // Unfocused: only root on_paste can run.
    assert!(!rt.can_perform_edit_action(EditAction::Copy));
    assert!(!rt.can_perform_edit_action(EditAction::Cut));
    assert!(rt.can_perform_edit_action(EditAction::Paste));
    assert!(!rt.can_perform_edit_action(EditAction::SelectAll));

    // Focus the note field with collapsed caret: Paste & SelectAll allowed; Copy/Cut disabled.
    rt.update(|_, tx| tx.focus("note", false));
    rt.frame(0.0);
    assert!(!rt.can_perform_edit_action(EditAction::Copy));
    assert!(!rt.can_perform_edit_action(EditAction::Cut));
    assert!(rt.can_perform_edit_action(EditAction::Paste));
    assert!(rt.can_perform_edit_action(EditAction::SelectAll));

    // SelectAll selects the full note text and immediately updates can_perform even before next frame.
    assert!(rt.perform_edit_action(EditAction::SelectAll));
    assert_eq!(rt.state.note.selected(), "Hello iOS");
    assert!(rt.can_perform_edit_action(EditAction::Copy));
    assert!(rt.can_perform_edit_action(EditAction::Cut));
    rt.frame(0.0);
    assert!(rt.can_perform_edit_action(EditAction::Copy));
    assert!(rt.can_perform_edit_action(EditAction::Cut));

    // Copy immediately populates copy_request and flushes to clipboard client.
    assert!(rt.perform_edit_action(EditAction::Copy));
    assert!(rt.copy_request.is_some());
    client.flush_core(rt.core_mut());
    assert_eq!(mem.text().as_deref().map(String::as_str), Some("Hello iOS"));
    assert_eq!(rt.state.note.text, "Hello iOS");

    // Cut copies and removes selected text immediately.
    assert!(rt.perform_edit_action(EditAction::Cut));
    client.flush_core(rt.core_mut());
    rt.frame(0.0);
    assert_eq!(rt.state.note.text, "");
    assert_eq!(mem.text().as_deref().map(String::as_str), Some("Hello iOS"));

    // Paste requests clipboard read -> client flushes & receives -> inserts pasted text.
    assert!(rt.perform_edit_action(EditAction::Paste));
    client.flush_core(rt.core_mut());
    let _ = client.receive_core(rt.core_mut());
    rt.frame(0.0);
    assert_eq!(rt.state.note.text, "Hello iOS");
    assert!(rt.state.pasted.is_empty(), "focused field received the paste");
}

#[test]
fn edit_actions_respect_secure_and_read_only_fields_and_selectable_text() {
    #[derive(Default)]
    struct S {
        secret: TextEdit,
        readonly: TextEdit,
    }

    fn view(s: &S, _cx: &mut Cx<S>) -> El {
        col()
            .size(390.0, 240.0)
            .child(
                text_input(&s.secret, style())
                    .key("secret")
                    .label("Password")
                    .w(300.0)
                    .h(44.0)
                    .on_edit(|s: &mut S| &mut s.secret),
            )
            .child(
                text_input(&s.readonly, style())
                    .key("readonly")
                    .label("Read only")
                    .w(300.0)
                    .h(44.0)
                    .read_only(true)
                    .on_edit(|s: &mut S| &mut s.readonly),
            )
            .child(text("Selectable line").key("sel").selectable(true))
    }

    let mut secret = TextEdit::new("hunter2");
    secret.set_secure(true);
    secret.set_selection(0, 7);
    let mut readonly = TextEdit::new("Read Only");
    readonly.set_selection(0, 4);

    let mut rt = Runtime::new(
        S { secret, readonly },
        view,
        (390.0, 240.0),
        Env::new(true, 3.0),
    );
    rt.frame(0.0);

    // Secure password field: Copy and Cut MUST be refused even with a selection.
    rt.update(|_, tx| tx.focus("secret", false));
    rt.frame(0.0);
    assert!(!rt.can_perform_edit_action(EditAction::Copy));
    assert!(!rt.can_perform_edit_action(EditAction::Cut));
    assert!(rt.can_perform_edit_action(EditAction::Paste));
    assert!(!rt.perform_edit_action(EditAction::Copy));
    assert!(!rt.perform_edit_action(EditAction::Cut));
    assert!(rt.copy_request.is_none());

    // Read-only field: Copy and SelectAll allowed; Cut and Paste refused.
    rt.update(|_, tx| tx.focus("readonly", false));
    rt.frame(0.0);
    assert!(rt.can_perform_edit_action(EditAction::Copy));
    assert!(!rt.can_perform_edit_action(EditAction::Cut));
    assert!(!rt.can_perform_edit_action(EditAction::Paste));
    assert!(rt.can_perform_edit_action(EditAction::SelectAll));
    assert!(rt.perform_edit_action(EditAction::Copy));
    assert_eq!(rt.copy_request.take().as_deref(), Some("Read"));
    assert!(!rt.perform_edit_action(EditAction::Cut));
    assert_eq!(rt.state.readonly.text, "Read Only");

    // Unfocused with selectable text: SelectAll selects it, Copy copies it, Cut refused.
    rt.update(|_, tx| tx.blur());
    rt.frame(0.0);
    assert!(rt.can_perform_edit_action(EditAction::SelectAll));
    assert!(!rt.can_perform_edit_action(EditAction::Copy));
    assert!(rt.perform_edit_action(EditAction::SelectAll));
    rt.frame(0.0);
    assert!(rt.can_perform_edit_action(EditAction::Copy));
    assert!(!rt.can_perform_edit_action(EditAction::Cut));
    assert!(rt.perform_edit_action(EditAction::Copy));
    assert_eq!(rt.copy_request.take().as_deref(), Some("Selectable line"));
}