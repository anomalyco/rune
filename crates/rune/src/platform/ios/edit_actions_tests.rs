use super::edit_actions::{
    EditAction, from_selector_name, is_pure_cmd_v, perform_responder_paste_on,
};
use super::keys::{
    RawUiKey, UI_KEY_MODIFIER_ALPHA_SHIFT, UI_KEY_MODIFIER_ALTERNATE, UI_KEY_MODIFIER_COMMAND,
    UI_KEY_MODIFIER_CONTROL, UI_KEY_MODIFIER_SHIFT,
};
use crate::clipboard::{Client as ClipboardClient, ClipboardContent, ClipboardImage, Forms, memory};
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

#[test]
fn responder_paste_routes_with_and_without_open_text_popup_menu() {
    #[derive(Default)]
    struct S {
        note: TextEdit,
        readonly: TextEdit,
    }

    fn view(s: &S, _cx: &mut Cx<S>) -> El {
        col()
            .size(390.0, 220.0)
            .child(
                text_input(&s.note, style())
                    .key("note")
                    .label("Note")
                    .w(300.0)
                    .h(44.0)
                    .on_edit(|s: &mut S| &mut s.note),
            )
            .child(
                text_input(&s.readonly, style())
                    .key("readonly")
                    .label("Read Only")
                    .w(300.0)
                    .h(44.0)
                    .read_only(true)
                    .on_edit(|s: &mut S| &mut s.readonly),
            )
    }

    let mem = memory();
    mem.set_text("From Clipboard");
    let mut client = ClipboardClient::default();
    client.use_memory(&mem);

    let mut rt = Runtime::new(
        S {
            note: TextEdit::new("Hello "),
            readonly: TextEdit::new("Locked"),
        },
        view,
        (390.0, 220.0),
        Env::new(true, 3.0),
    );
    rt.set_touch_controls(true);
    rt.core_mut().host.text_menus = true;
    rt.frame(0.0);

    // Focus editable field with caret at end and open its native text popup menu.
    rt.update(|_, tx| tx.focus("note", false));
    rt.frame(0.0);
    {
        let (core, mut app) = rt.split_mut();
        assert!(core.open_selection_text_menu(&mut app));
    }
    assert!(rt.core_mut().take_text_menu().is_some());
    assert!(rt.core().front_is_text_menu(), "text menu popup is open before responder paste");

    // 1. Responder paste triggered from the open PopupMenu resolves "paste" cleanly so no stale
    //    popup lingers and inserts clipboard text into the focused field.
    assert!(perform_responder_paste_on(&mut rt, true));
    assert!(!rt.core().front_is_text_menu(), "open text popup must be resolved cleanly");
    client.flush_core(rt.core_mut());
    let _ = client.receive_core(rt.core_mut());
    rt.frame(0.0);
    assert_eq!(rt.state.note.text, "Hello From Clipboard");

    // 2. Responder paste from Cmd+V (from_open_popup = false) while a text popup is open dismisses
    //    the stale popup cleanly and still performs EditAction::Paste.
    mem.set_text("!");
    {
        let (core, mut app) = rt.split_mut();
        assert!(core.open_selection_text_menu(&mut app));
    }
    assert!(rt.core_mut().take_text_menu().is_some());
    assert!(rt.core().front_is_text_menu());
    assert!(perform_responder_paste_on(&mut rt, false));
    assert!(!rt.core().front_is_text_menu(), "stale text popup must be dismissed");
    client.flush_core(rt.core_mut());
    let _ = client.receive_core(rt.core_mut());
    rt.frame(0.0);
    assert_eq!(rt.state.note.text, "Hello From Clipboard!");

    // 3. Responder paste without an open popup routes directly through EditAction::Paste.
    mem.set_text("?");
    assert!(!rt.core().front_is_text_menu());
    assert!(perform_responder_paste_on(&mut rt, false));
    client.flush_core(rt.core_mut());
    let _ = client.receive_core(rt.core_mut());
    rt.frame(0.0);
    assert_eq!(rt.state.note.text, "Hello From Clipboard!?");

    // 4. Read-only field without a root on_paste refuses responder paste.
    rt.update(|_, tx| tx.focus("readonly", false));
    rt.frame(0.0);
    assert!(!perform_responder_paste_on(&mut rt, false));
    assert_eq!(rt.state.readonly.text, "Locked");

    // 5. Unfocused view without a root on_paste also refuses responder paste.
    rt.update(|_, tx| tx.blur());
    rt.frame(0.0);
    assert!(!perform_responder_paste_on(&mut rt, false));
}

#[test]
fn responder_paste_delivers_image_content_from_edit_menu_and_root_paste_fallback() {
    #[derive(Default)]
    struct S {
        composer: TextEdit,
        pasted_images: Vec<Vec<u8>>,
        root_pasted: Vec<String>,
    }

    fn view(s: &S, _cx: &mut Cx<S>) -> El {
        col()
            .size(390.0, 220.0)
            .on_paste(|s: &mut S, text: &str, _| s.root_pasted.push(text.to_owned()))
            .child(
                text_input(&s.composer, style())
                    .key("composer")
                    .label("Composer")
                    .w(300.0)
                    .h(44.0)
                    .on_edit(|s: &mut S| &mut s.composer)
                    .on_input_paste(|s: &mut S, content, _| {
                        if let Some(img) = content.image() {
                            s.pasted_images.push(img.png().to_vec());
                            return true;
                        }
                        false
                    }),
            )
    }

    let png = ClipboardImage::from_rgba(2, 1, &[255, 0, 0, 255, 0, 255, 0, 255])
        .expect("valid sample PNG")
        .png()
        .to_vec();
    let img = ClipboardImage::from_png(png.clone()).unwrap();

    let mem = memory();
    mem.set_content(ClipboardContent::default().with_image(img));
    let mut client = ClipboardClient::default();
    client.use_memory(&mem);

    let mut rt = Runtime::new(S::default(), view, (390.0, 220.0), Env::new(true, 3.0));
    rt.set_touch_controls(true);
    rt.core_mut().host.text_menus = true;
    rt.frame(0.0);

    // Focused composer with on_input_paste requests Forms::All and receives PNG image from edit menu.
    rt.update(|_, tx| tx.focus("composer", false));
    rt.frame(0.0);
    assert_eq!(rt.core().paste_forms(rt.core().paste_target().as_deref()), Forms::All);
    {
        let (core, mut app) = rt.split_mut();
        assert!(core.open_selection_text_menu(&mut app));
    }
    assert!(rt.core_mut().take_text_menu().is_some());
    assert!(perform_responder_paste_on(&mut rt, true));
    assert!(!rt.core().front_is_text_menu());
    client.flush_core(rt.core_mut());
    let _ = client.receive_core(rt.core_mut());
    rt.frame(0.0);
    assert_eq!(rt.state.pasted_images, vec![png]);

    // Unfocused root on_paste still accepts responder paste.
    mem.set_text("root-clip");
    rt.update(|_, tx| tx.blur());
    rt.frame(0.0);
    assert!(perform_responder_paste_on(&mut rt, false));
    client.flush_core(rt.core_mut());
    let _ = client.receive_core(rt.core_mut());
    rt.frame(0.0);
    assert_eq!(rt.state.root_pasted, vec!["root-clip"]);
}

#[test]
fn pure_cmd_v_classifier_accepts_cmd_v_layouts_and_rejects_extra_modifiers_or_other_keys() {
    let key = |hid_usage: isize, modifier_flags: isize, chars: &str, unmod: &str| RawUiKey {
        hid_usage,
        modifier_flags,
        characters: chars.to_owned(),
        characters_ignoring_modifiers: unmod.to_owned(),
    };

    // Accepted: pure Cmd+V across QWERTY, Caps Lock, Dvorak, Cyrillic (HID 0x19), and HID-only.
    assert!(is_pure_cmd_v(&key(0x19, UI_KEY_MODIFIER_COMMAND, "v", "v")));
    assert!(is_pure_cmd_v(&key(
        0x19,
        UI_KEY_MODIFIER_COMMAND | UI_KEY_MODIFIER_ALPHA_SHIFT,
        "V",
        "V",
    )));
    assert!(is_pure_cmd_v(&key(0x37, UI_KEY_MODIFIER_COMMAND, "v", "v")));
    assert!(is_pure_cmd_v(&key(0x19, UI_KEY_MODIFIER_COMMAND, "м", "м")));
    assert!(is_pure_cmd_v(&key(0x19, UI_KEY_MODIFIER_COMMAND, "", "")));

    // Rejected: Dvorak physical 0x19 is '.', extra modifiers, missing Command, or other keys.
    assert!(!is_pure_cmd_v(&key(0x19, UI_KEY_MODIFIER_COMMAND, ".", ".")));
    assert!(!is_pure_cmd_v(&key(
        0x19,
        UI_KEY_MODIFIER_COMMAND | UI_KEY_MODIFIER_SHIFT,
        "V",
        "v",
    )));
    assert!(!is_pure_cmd_v(&key(
        0x19,
        UI_KEY_MODIFIER_COMMAND | UI_KEY_MODIFIER_ALTERNATE,
        "v",
        "v",
    )));
    assert!(!is_pure_cmd_v(&key(
        0x19,
        UI_KEY_MODIFIER_COMMAND | UI_KEY_MODIFIER_CONTROL,
        "v",
        "v",
    )));
    assert!(!is_pure_cmd_v(&key(0x19, 0, "v", "v")));
    assert!(!is_pure_cmd_v(&key(0x19, UI_KEY_MODIFIER_CONTROL, "v", "v")));
    assert!(!is_pure_cmd_v(&key(0x06, UI_KEY_MODIFIER_COMMAND, "c", "c")));
}