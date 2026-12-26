use super::{
    MessageButton, MessageButtonRole, MessageDialog, MessageKind, MessageResult, combined_body,
    linux, macos, windows,
};

#[test]
fn builder_defaults_and_constructors() {
    let info = MessageDialog::new("Update ready");
    assert_eq!(info.message_kind(), MessageKind::Info);
    assert_eq!(info.title_text(), "");
    assert_eq!(info.message_text(), "Update ready");
    assert_eq!(info.detail_text(), None);
    assert!(info.button_list().is_empty());

    let effective = info.effective_buttons();
    assert_eq!(effective, vec![MessageButton::default_action("OK")]);
    assert_eq!(info.default_button_index(), Some(0));
    assert_eq!(info.cancel_button_index(), None);

    let warn = MessageDialog::warning("Unsaved work")
        .title("Quit")
        .detail("Pending jobs will stop.");
    assert_eq!(warn.message_kind(), MessageKind::Warning);
    assert_eq!(warn.title_text(), "Quit");
    assert_eq!(warn.detail_text(), Some("Pending jobs will stop."));

    let err = MessageDialog::error("Cannot open database").detail("");
    assert_eq!(err.message_kind(), MessageKind::Error);
    assert_eq!(err.detail_text(), None);
}

#[test]
fn button_roles_and_index_resolution() {
    let dialog = MessageDialog::warning("Install update?")
        .ok_cancel("Install and restart", "Later");
    assert_eq!(dialog.button_list().len(), 2);
    assert_eq!(dialog.button_list()[0].role(), MessageButtonRole::Default);
    assert_eq!(dialog.button_list()[1].role(), MessageButtonRole::Cancel);
    assert_eq!(dialog.default_button_index(), Some(0));
    assert_eq!(dialog.cancel_button_index(), Some(1));

    // Destructive + Cancel avoids making the destructive button the default Enter action unless
    // explicitly marked Default.
    let destructive = MessageDialog::warning("Delete workspace?")
        .button(MessageButton::destructive("Delete"))
        .button(MessageButton::cancel("Cancel"));
    assert_eq!(destructive.default_button_index(), Some(1));
    assert_eq!(destructive.cancel_button_index(), Some(1));

    // Explicit Default wins even if it appears after Cancel or Normal buttons.
    let explicit = MessageDialog::info("Save changes?")
        .buttons([
            MessageButton::cancel("Cancel"),
            MessageButton::new("Don't Save"),
            MessageButton::default_action("Save"),
        ]);
    assert_eq!(explicit.default_button_index(), Some(2));
    assert_eq!(explicit.cancel_button_index(), Some(0));

    // String conversions produce Normal buttons.
    let from_strings = MessageDialog::info("Pick").buttons(["Alpha", "Beta"]);
    assert_eq!(from_strings.button_list()[0], MessageButton::new("Alpha"));
    assert_eq!(from_strings.button_list()[1], MessageButton::new("Beta"));
    assert_eq!(from_strings.default_button_index(), Some(0));
    assert_eq!(from_strings.cancel_button_index(), None);
}

#[test]
fn message_result_helpers() {
    assert_eq!(MessageResult::Clicked(2).clicked(), Some(2));
    assert!(MessageResult::Clicked(2).is_supported());
    assert!(!MessageResult::Clicked(2).is_dismissed());

    assert_eq!(MessageResult::Dismissed.clicked(), None);
    assert!(MessageResult::Dismissed.is_supported());
    assert!(MessageResult::Dismissed.is_dismissed());

    assert_eq!(MessageResult::Unsupported.clicked(), None);
    assert!(!MessageResult::Unsupported.is_supported());
    assert!(!MessageResult::Unsupported.is_dismissed());
}

#[test]
fn headless_and_test_mode_never_block_or_show_ui() {
    assert!(!MessageDialog::is_supported());
    let dialog = MessageDialog::error("Fatal startup failure")
        .title("Startup Error")
        .detail("Missing configuration.")
        .ok_cancel("Retry", "Quit");
    assert_eq!(dialog.try_show(), MessageResult::Unsupported);
    assert_eq!(dialog.show(), None);
}

#[test]
fn combined_body_formats_message_and_detail() {
    assert_eq!(combined_body("Heading", Some("Detail")), "Heading\n\nDetail");
    assert_eq!(combined_body("Heading", None), "Heading");
    assert_eq!(combined_body("Heading", Some("")), "Heading");
    assert_eq!(combined_body("", Some("Only detail")), "Only detail");
    assert_eq!(combined_body("", None), "");
}

#[test]
fn macos_alert_style_texts_and_button_index_mapping() {
    assert_eq!(macos::alert_style_raw(MessageKind::Info), macos::NS_ALERT_STYLE_INFORMATIONAL);
    assert_eq!(macos::alert_style_raw(MessageKind::Warning), macos::NS_ALERT_STYLE_WARNING);
    assert_eq!(macos::alert_style_raw(MessageKind::Error), macos::NS_ALERT_STYLE_CRITICAL);

    assert_eq!(
        macos::map_modal_response(macos::NS_ALERT_FIRST_BUTTON_RETURN, 3),
        MessageResult::Clicked(0)
    );
    assert_eq!(
        macos::map_modal_response(macos::NS_ALERT_FIRST_BUTTON_RETURN + 1, 3),
        MessageResult::Clicked(1)
    );
    assert_eq!(
        macos::map_modal_response(macos::NS_ALERT_FIRST_BUTTON_RETURN + 2, 3),
        MessageResult::Clicked(2)
    );
    assert_eq!(
        macos::map_modal_response(macos::NS_ALERT_FIRST_BUTTON_RETURN + 3, 3),
        MessageResult::Dismissed
    );
    assert_eq!(macos::map_modal_response(-1000, 3), MessageResult::Dismissed);

    let with_message = MessageDialog::info("Primary").title("Window Title").detail("More info");
    assert_eq!(macos::resolve_texts(&with_message), ("Primary".into(), "More info".into()));

    let title_only = MessageDialog::info("").title("Fallback Title");
    assert_eq!(macos::resolve_texts(&title_only), ("Fallback Title".into(), String::new()));

    // Button 0 cleared when another button is default; Escape bound to cancel.
    assert_eq!(macos::button_key_equivalent(0, Some(2), Some(1)), Some(""));
    assert_eq!(macos::button_key_equivalent(1, Some(2), Some(1)), Some("\u{1b}"));
    assert_eq!(macos::button_key_equivalent(2, Some(2), Some(1)), Some("\r"));
}

#[test]
fn windows_task_dialog_plan_and_button_mapping() {
    let dialog = MessageDialog::warning("Quit with active uploads?")
        .title("Confirm Quit")
        .detail("2 uploads are still running.")
        .button(MessageButton::destructive("Quit Anyway"))
        .button(MessageButton::cancel("Stay"));

    let plan = windows::TaskDialogPlan::from_dialog(&dialog);
    assert_eq!(plan.window_title.as_deref(), Some("Confirm Quit"));
    assert_eq!(plan.main_instruction.as_deref(), Some("Quit with active uploads?"));
    assert_eq!(plan.content.as_deref(), Some("2 uploads are still running."));
    assert_eq!(plan.kind, MessageKind::Warning);
    assert_eq!(
        plan.buttons,
        vec![
            (windows::BUTTON_ID_BASE, "Quit Anyway".into()),
            (windows::BUTTON_ID_BASE + 1, "Stay".into()),
        ]
    );
    assert_eq!(plan.default_button_id, windows::BUTTON_ID_BASE + 1);
    assert!(plan.allow_cancellation);
    assert_eq!(plan.cancel_idx, Some(1));

    assert_eq!(
        windows::map_task_dialog_button(windows::BUTTON_ID_BASE, 2, Some(1)),
        MessageResult::Clicked(0)
    );
    assert_eq!(
        windows::map_task_dialog_button(windows::BUTTON_ID_BASE + 1, 2, Some(1)),
        MessageResult::Clicked(1)
    );
    // Escape / window close maps to the Cancel button when present, else Dismissed.
    assert_eq!(
        windows::map_task_dialog_button(windows::WIN32_IDCANCEL, 2, Some(1)),
        MessageResult::Clicked(1)
    );
    assert_eq!(
        windows::map_task_dialog_button(windows::WIN32_IDCANCEL, 2, None),
        MessageResult::Dismissed
    );
    assert_eq!(
        windows::map_task_dialog_button(windows::BUTTON_ID_BASE + 5, 2, None),
        MessageResult::Dismissed
    );
    assert!(!windows::allow_cancellation(2, None));
    assert!(windows::allow_cancellation(1, None));

    // Wide encoding strips interior NULs and appends NUL terminator.
    let wide = windows::encode_wide("A\0B");
    assert_eq!(wide, vec![b'A' as u16, b'B' as u16, 0]);
}

#[test]
fn windows_message_box_fallback_mapping() {
    let one = MessageDialog::error("Crash").title("App");
    let p1 = windows::MessageBoxPlan::from_dialog(&one);
    assert_eq!(p1.flags, windows::MB_OK | windows::MB_ICONERROR | windows::MB_DEFBUTTON1);
    assert_eq!(p1.map_response(windows::WIN32_IDOK), MessageResult::Clicked(0));
    assert_eq!(p1.map_response(windows::WIN32_IDCANCEL), MessageResult::Dismissed);

    let two_cancel = MessageDialog::warning("Restart?").ok_cancel("Restart", "Later");
    let p2 = windows::MessageBoxPlan::from_dialog(&two_cancel);
    assert_eq!(
        p2.flags,
        windows::MB_OKCANCEL | windows::MB_ICONWARNING | windows::MB_DEFBUTTON1
    );
    assert_eq!(p2.map_response(windows::WIN32_IDOK), MessageResult::Clicked(0));
    assert_eq!(p2.map_response(windows::WIN32_IDCANCEL), MessageResult::Clicked(1));

    let two_yes_no = MessageDialog::info("Continue?").buttons(["Yes", "No"]);
    let p_yn = windows::MessageBoxPlan::from_dialog(&two_yes_no);
    assert_eq!(p_yn.flags, windows::MB_YESNO | windows::MB_ICONINFORMATION | windows::MB_DEFBUTTON1);
    assert_eq!(p_yn.map_response(windows::WIN32_IDYES), MessageResult::Clicked(0));
    assert_eq!(p_yn.map_response(windows::WIN32_IDNO), MessageResult::Clicked(1));

    let three = MessageDialog::warning("Save document?")
        .button(MessageButton::default_action("Save"))
        .button(MessageButton::new("Discard"))
        .button(MessageButton::cancel("Cancel"));
    let p3 = windows::MessageBoxPlan::from_dialog(&three);
    assert_eq!(
        p3.flags,
        windows::MB_YESNOCANCEL | windows::MB_ICONWARNING | windows::MB_DEFBUTTON1
    );
    assert_eq!(p3.map_response(windows::WIN32_IDYES), MessageResult::Clicked(0));
    assert_eq!(p3.map_response(windows::WIN32_IDNO), MessageResult::Clicked(1));
    assert_eq!(p3.map_response(windows::WIN32_IDCANCEL), MessageResult::Clicked(2));
}

#[cfg(target_os = "windows")]
#[test]
#[allow(unsafe_code)]
fn windows_task_dialog_config_struct_construction() {
    use std::ptr::null_mut;
    use rune_win32::Win32::UI::Controls::{
        TASKDIALOGCONFIG, TD_ERROR_ICON, TDF_ALLOW_DIALOG_CANCELLATION,
    };

    let dialog = MessageDialog::error("Startup failed")
        .title("Rune")
        .detail("Could not create graphics device.")
        .button(MessageButton::default_action("Retry"))
        .button(MessageButton::cancel("Exit"));

    let prepared = windows::native::PreparedTaskDialog::from_dialog(&dialog);
    prepared.with_config(null_mut(), |cfg| {
        // Copy packed fields by value before asserting.
        let cb_size = cfg.cbSize;
        let dw_flags = cfg.dwFlags;
        let c_buttons = cfg.cButtons;
        let default_btn = cfg.nDefaultButton;
        let p_buttons = cfg.pButtons;
        let title_ptr = cfg.pszWindowTitle;
        let instr_ptr = cfg.pszMainInstruction;
        let content_ptr = cfg.pszContent;
        // SAFETY: `Anonymous1` was initialized with `pszMainIcon`.
        let icon_ptr = unsafe { cfg.Anonymous1.pszMainIcon };

        assert_eq!(cb_size as usize, std::mem::size_of::<TASKDIALOGCONFIG>());
        assert_eq!(dw_flags & TDF_ALLOW_DIALOG_CANCELLATION, TDF_ALLOW_DIALOG_CANCELLATION);
        assert_eq!(c_buttons, 2);
        assert_eq!(default_btn, windows::BUTTON_ID_BASE);
        assert_eq!(icon_ptr, TD_ERROR_ICON);
        assert!(!title_ptr.is_null());
        assert!(!instr_ptr.is_null());
        assert!(!content_ptr.is_null());
        assert!(!p_buttons.is_null());

        // SAFETY: `p_buttons` points to `c_buttons` valid `TASKDIALOG_BUTTON` entries and
        // each `pszButtonText` is NUL-terminated UTF-16 owned by `prepared`.
        unsafe {
            let btns = std::slice::from_raw_parts(p_buttons, c_buttons as usize);
            let id0 = btns[0].nButtonID;
            let id1 = btns[1].nButtonID;
            assert_eq!(id0, windows::BUTTON_ID_BASE);
            assert_eq!(id1, windows::BUTTON_ID_BASE + 1);
            assert_eq!(read_wide(btns[0].pszButtonText), "Retry");
            assert_eq!(read_wide(btns[1].pszButtonText), "Exit");
            assert_eq!(read_wide(title_ptr), "Rune");
            assert_eq!(read_wide(instr_ptr), "Startup failed");
            assert_eq!(read_wide(content_ptr), "Could not create graphics device.");
        }
    });
}

#[cfg(target_os = "windows")]
#[allow(unsafe_code)]
unsafe fn read_wide(ptr: *const u16) -> String {
    let mut len = 0;
    // SAFETY: caller passes a valid NUL-terminated UTF-16 pointer.
    unsafe {
        while *ptr.add(len) != 0 {
            len += 1;
        }
        String::from_utf16_lossy(std::slice::from_raw_parts(ptr, len))
    }
}

#[test]
fn linux_display_zenity_and_kdialog_plans() {
    assert!(!linux::has_display_env(None, None));
    assert!(!linux::has_display_env(Some(""), Some("")));
    assert!(linux::has_display_env(Some(":0"), None));
    assert!(linux::has_display_env(None, Some("wayland-0")));

    // Single-button zenity error uses --error and --no-markup.
    let single = MessageDialog::error("Fatal <error> & abort").title("Error");
    let z1 = linux::build_zenity_plan(&single);
    assert!(z1.args.iter().any(|a| a == "--error"));
    assert!(z1.args.iter().any(|a| a == "--no-markup"));
    assert!(z1.args.iter().any(|a| a == "--ok-label=OK"));
    assert_eq!(linux::parse_zenity_output(Some(0), "", &z1), MessageResult::Clicked(0));
    assert_eq!(linux::parse_zenity_output(Some(1), "", &z1), MessageResult::Dismissed);

    // Three-button zenity maps ok, cancel, and extra-button stdout.
    let three = MessageDialog::warning("Save changes?")
        .title("Quit")
        .detail("Unsaved edits will be lost.")
        .button(MessageButton::default_action("Save"))
        .button(MessageButton::destructive("Discard"))
        .button(MessageButton::cancel("Cancel"));
    let z3 = linux::build_zenity_plan(&three);
    assert!(z3.args.iter().any(|a| a == "--question"));
    assert!(z3.args.iter().any(|a| a == "--ok-label=Save"));
    assert!(z3.args.iter().any(|a| a == "--cancel-label=Cancel"));
    assert!(z3.args.iter().any(|a| a == "--extra-button=Discard"));
    assert_eq!(linux::parse_zenity_output(Some(0), "", &z3), MessageResult::Clicked(0));
    assert_eq!(linux::parse_zenity_output(Some(1), "Discard\n", &z3), MessageResult::Clicked(1));
    assert_eq!(linux::parse_zenity_output(Some(1), "", &z3), MessageResult::Clicked(2));

    // kdialog fallback for 1, 2, and 3 buttons.
    let k1 = linux::build_kdialog_plan(&single);
    assert!(k1.args.iter().any(|a| a == "--error"));
    assert!(
        k1.args
            .iter()
            .any(|a| a == "<qt><div style=\"white-space:pre-wrap\">Fatal &lt;error&gt; &amp; abort</div></qt>")
    );
    assert!(!k1.args.iter().any(|a| a.contains("<error>")));
    assert_eq!(linux::parse_kdialog_output(Some(0), &k1), MessageResult::Clicked(0));
    assert_eq!(linux::parse_kdialog_output(Some(1), &k1), MessageResult::Dismissed);

    let k3 = linux::build_kdialog_plan(&three);
    assert!(k3.args.iter().any(|a| a == "--warningyesnocancel"));
    assert!(
        k3.args
            .iter()
            .any(|a| a == "<qt><div style=\"white-space:pre-wrap\">Save changes?<br><br>Unsaved edits will be lost.</div></qt>")
    );
    assert_eq!(linux::parse_kdialog_output(Some(0), &k3), MessageResult::Clicked(0));
    assert_eq!(linux::parse_kdialog_output(Some(1), &k3), MessageResult::Clicked(1));
    assert_eq!(linux::parse_kdialog_output(Some(2), &k3), MessageResult::Clicked(2));
    assert_eq!(linux::parse_kdialog_output(Some(255), &k3), MessageResult::Dismissed);
}

#[test]
fn linux_kdialog_escapes_qt_html_markup_and_line_breaks() {
    // Plain ASCII without markup or newlines stays unwrapped.
    assert_eq!(linux::escape_qt_html("Ready"), "Ready");
    assert_eq!(linux::escape_qt_html("Null\0stripped"), "Nullstripped");
    assert_eq!(
        linux::escape_qt_html("a\r\nb\rc\nd"),
        "<qt><div style=\"white-space:pre-wrap\">a<br>b<br>c<br>d</div></qt>"
    );
    // Indented / aligned detail text keeps runs of spaces and tabs via white-space:pre-wrap.
    assert_eq!(
        linux::escape_qt_html("  at foo.rs:42\n\tvalue   = 1 < 2"),
        "<qt><div style=\"white-space:pre-wrap\">  at foo.rs:42<br>\tvalue   = 1 &lt; 2</div></qt>"
    );

    let injected = MessageDialog::new("Confirm")
        .message("Open <a href='https://evil.example'><b>invoice</b></a>?")
        .detail("<img src=\"http://attacker.invalid/pixel\"> & more");

    // 1-button (--msgbox)
    let p1 = linux::build_kdialog_plan(&injected);
    let expected = "<qt><div style=\"white-space:pre-wrap\">Open &lt;a href=&#39;https://evil.example&#39;&gt;&lt;b&gt;invoice&lt;/b&gt;&lt;/a&gt;?<br><br>&lt;img src=&quot;http://attacker.invalid/pixel&quot;&gt; &amp; more</div></qt>";
    assert_eq!(p1.args[0], "--msgbox");
    assert_eq!(p1.args[1], expected);

    // 2-button (--yesno)
    let two = injected.clone().ok_cancel("Open", "Cancel");
    let p2 = linux::build_kdialog_plan(&two);
    assert_eq!(p2.args[0], "--yesno");
    assert_eq!(p2.args[1], expected);

    // 3-button (--warningyesnocancel)
    let three = injected
        .kind(MessageKind::Warning)
        .button("Open")
        .button("Inspect")
        .button(MessageButton::cancel("Cancel"));
    let p3 = linux::build_kdialog_plan(&three);
    assert_eq!(p3.args[0], "--warningyesnocancel");
    assert_eq!(p3.args[1], expected);
}
