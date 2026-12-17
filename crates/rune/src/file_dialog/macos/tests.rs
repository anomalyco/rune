use std::path::PathBuf;

use super::{
    DEFAULT_SAVE_FILTER_LABEL, OpenPanelConfig, SaveFilterEntry, SavePanelConfig,
    collect_allowed_file_types, format_save_filters, outcome_from_response,
    save_outcome_from_response,
};
use crate::file_dialog::{FileDialogKind, FileDialogOptions, SaveFileChoice};

#[test]
fn open_panel_config_sets_both_files_and_directories_when_allowed() {
    let mixed = FileDialogOptions::default().allow_directories(true);

    let single = OpenPanelConfig::from_options(FileDialogKind::Open, false, &mixed);
    assert!(single.can_choose_files);
    assert!(single.can_choose_directories);
    assert!(!single.allows_multiple_selection);

    let multi = OpenPanelConfig::from_options(FileDialogKind::Open, true, &mixed);
    assert!(multi.can_choose_files);
    assert!(multi.can_choose_directories);
    assert!(multi.allows_multiple_selection);

    let files_only = OpenPanelConfig::from_options(
        FileDialogKind::Open,
        true,
        &FileDialogOptions::default(),
    );
    assert!(files_only.can_choose_files);
    assert!(!files_only.can_choose_directories);
    assert!(files_only.allows_multiple_selection);

    let folder_single = OpenPanelConfig::from_options(FileDialogKind::Folder, false, &mixed);
    assert!(!folder_single.can_choose_files);
    assert!(folder_single.can_choose_directories);
    assert!(folder_single.can_create_directories);
    assert!(!folder_single.allows_multiple_selection);

    let folder_multi = OpenPanelConfig::from_options(FileDialogKind::Folder, true, &mixed);
    assert!(!folder_multi.can_choose_files);
    assert!(folder_multi.can_choose_directories);
    assert!(folder_multi.can_create_directories);
    assert!(folder_multi.allows_multiple_selection);
}

#[test]
fn open_panel_config_maps_title_directory_and_filters() {
    let options = FileDialogOptions {
        title: "Attach".into(),
        directory: Some(PathBuf::from("/work/docs")),
        ..Default::default()
    }
    .allow_directories(true)
    .filter("Images", &["image/*", ".png", "*.jpg", "png"])
    .filter("Notes", &["md"]);

    let cfg = OpenPanelConfig::from_options(FileDialogKind::Open, true, &options);
    assert_eq!(cfg.title.as_deref(), Some("Attach"));
    assert_eq!(cfg.directory, Some(PathBuf::from("/work/docs")));
    assert_eq!(
        cfg.allowed_file_types,
        Some(vec!["png".to_owned(), "jpg".to_owned(), "md".to_owned()])
    );

    let empty = FileDialogOptions {
        title: String::new(),
        directory: Some(PathBuf::new()),
        ..Default::default()
    }
    .allow_directories(true);
    let empty_cfg = OpenPanelConfig::from_options(FileDialogKind::Open, false, &empty);
    assert_eq!(empty_cfg.title, None);
    assert_eq!(empty_cfg.directory, None);
    assert_eq!(empty_cfg.allowed_file_types, None);
}

#[test]
fn collect_allowed_file_types_ignores_mime_only_and_clears_on_wildcard() {
    let mime_only = FileDialogOptions::new().filter("Images", &["image/*"]);
    assert_eq!(
        collect_allowed_file_types(FileDialogKind::Open, &mime_only.filters),
        None
    );

    let with_wildcard = FileDialogOptions::new()
        .filter("CSV", &["csv"])
        .filter("All", &["*"]);
    assert_eq!(
        collect_allowed_file_types(FileDialogKind::Open, &with_wildcard.filters),
        None
    );

    let with_mime_wildcard = FileDialogOptions::new()
        .filter("CSV", &["csv"])
        .filter("Any", &["*/*"]);
    assert_eq!(
        collect_allowed_file_types(FileDialogKind::Open, &with_mime_wildcard.filters),
        None
    );

    let folder = FileDialogOptions::new().filter("CSV", &["csv"]);
    assert_eq!(
        collect_allowed_file_types(FileDialogKind::Folder, &folder.filters),
        None
    );
}

#[test]
fn outcome_from_response_maps_ok_cancel_single_and_multi() {
    let file = PathBuf::from("/work/report.pdf");
    let folder = PathBuf::from("/work/slides");

    assert_eq!(
        outcome_from_response(false, false, vec![file.clone()])
            .unwrap()
            .into_single(),
        None
    );
    assert_eq!(
        outcome_from_response(false, true, vec![file.clone(), folder.clone()])
            .unwrap()
            .into_many(),
        None
    );
    assert_eq!(
        outcome_from_response(true, false, vec![folder.clone()])
            .unwrap()
            .into_single(),
        Some(folder.clone())
    );
    assert_eq!(
        outcome_from_response(true, false, vec![])
            .unwrap()
            .into_single(),
        None
    );
    assert_eq!(
        outcome_from_response(true, true, vec![file.clone(), folder.clone()])
            .unwrap()
            .into_many(),
        Some(vec![file, folder])
    );
}

#[test]
fn save_panel_config_formats_filters_skips_mime_only_and_defaults_label() {
    let options = FileDialogOptions {
        title: "Save As".into(),
        directory: Some(PathBuf::from("/work/exports")),
        file_name: Some("plan".into()),
        ..Default::default()
    }
    .filter("Empty", &[])
    .filter("HRT", &["hrt", ".hrt"])
    .filter("MIME only", &["image/png"])
    .filter("", &["ncz", "*.dxf", "ncz"])
    .filter("All Files", &["*"])
    .filter("", &["*/*"]);

    let cfg = SavePanelConfig::from_options(&options);
    assert_eq!(cfg.title.as_deref(), Some("Save As"));
    assert_eq!(cfg.directory, Some(PathBuf::from("/work/exports")));
    assert_eq!(cfg.file_name.as_deref(), Some("plan"));
    assert_eq!(cfg.filter_label, DEFAULT_SAVE_FILTER_LABEL);
    assert_eq!(
        cfg.filters,
        vec![
            SaveFilterEntry {
                original_index: 1,
                label: "HRT".to_owned(),
                allowed_file_types: Some(vec!["hrt".to_owned()]),
            },
            SaveFilterEntry {
                original_index: 3,
                label: "*.ncz, *.dxf".to_owned(),
                allowed_file_types: Some(vec!["ncz".to_owned(), "dxf".to_owned()]),
            },
            SaveFilterEntry {
                original_index: 4,
                label: "All Files".to_owned(),
                allowed_file_types: None,
            },
            SaveFilterEntry {
                original_index: 5,
                label: "*".to_owned(),
                allowed_file_types: None,
            },
        ]
    );

    let custom_label = options.clone().filter_label("Output format:");
    assert_eq!(
        SavePanelConfig::from_options(&custom_label).filter_label,
        "Output format:"
    );
    let blank_label = options.filter_label("   ");
    assert_eq!(
        SavePanelConfig::from_options(&blank_label).filter_label,
        DEFAULT_SAVE_FILTER_LABEL
    );
}

#[test]
fn custom_labels_and_message_map_to_native_panels_and_ignore_blank_or_nul() {
    for ignored in ["", "   \t\n", "bad\0label"] {
        let opts = FileDialogOptions::new()
            .confirm_label(ignored)
            .name_field_label(ignored)
            .message(ignored);

        let open_cfg = OpenPanelConfig::from_options(FileDialogKind::Open, false, &opts);
        assert_eq!(open_cfg.prompt, None);
        assert_eq!(open_cfg.message, None);
        assert!(!open_cfg.can_create_directories);

        let save_cfg = SavePanelConfig::from_options(&opts);
        assert_eq!(save_cfg.prompt, None);
        assert_eq!(save_cfg.name_field_label, None);
        assert_eq!(save_cfg.message, None);
    }

    let full = FileDialogOptions::new()
        .confirm_label("Export")
        .name_field_label("Filename:")
        .message("Choose destination");
    let folder_cfg = OpenPanelConfig::from_options(FileDialogKind::Folder, false, &full);
    assert!(!folder_cfg.can_choose_files);
    assert!(folder_cfg.can_choose_directories);
    assert!(folder_cfg.can_create_directories);
    assert_eq!(folder_cfg.prompt.as_deref(), Some("Export"));
    assert_eq!(folder_cfg.message.as_deref(), Some("Choose destination"));

    let save_cfg = SavePanelConfig::from_options(&full);
    assert_eq!(save_cfg.prompt.as_deref(), Some("Export"));
    assert_eq!(save_cfg.name_field_label.as_deref(), Some("Filename:"));
    assert_eq!(save_cfg.message.as_deref(), Some("Choose destination"));
    assert!(save_cfg.filters.is_empty());
}

#[test]
fn open_panel_config_preserves_file_name_with_confirm_label_and_message() {
    let opts = FileDialogOptions {
        title: "Open Draft".into(),
        directory: Some(PathBuf::from("/work/notes")),
        file_name: Some("draft.md".into()),
        ..Default::default()
    }
    .confirm_label("Choose")
    .message("Pick a draft file to open.");

    let single = OpenPanelConfig::from_options(FileDialogKind::Open, false, &opts);
    assert_eq!(single.title.as_deref(), Some("Open Draft"));
    assert_eq!(single.directory, Some(PathBuf::from("/work/notes")));
    assert_eq!(single.file_name.as_deref(), Some("draft.md"));
    assert_eq!(single.prompt.as_deref(), Some("Choose"));
    assert_eq!(single.message.as_deref(), Some("Pick a draft file to open."));
    assert!(single.can_choose_files);
    assert!(!single.can_choose_directories);
    assert!(!single.allows_multiple_selection);

    let multi = OpenPanelConfig::from_options(FileDialogKind::Open, true, &opts);
    assert_eq!(multi.file_name.as_deref(), Some("draft.md"));
    assert_eq!(multi.prompt.as_deref(), Some("Choose"));
    assert_eq!(multi.message.as_deref(), Some("Pick a draft file to open."));
    assert!(multi.allows_multiple_selection);

    let empty_name = FileDialogOptions {
        file_name: Some(String::new()),
        ..opts.clone()
    };
    let empty_cfg = OpenPanelConfig::from_options(FileDialogKind::Open, false, &empty_name);
    assert_eq!(empty_cfg.file_name, None);

    let folder = OpenPanelConfig::from_options(FileDialogKind::Folder, false, &opts);
    assert_eq!(folder.file_name, None);
    assert_eq!(folder.prompt.as_deref(), Some("Choose"));
    assert_eq!(folder.message.as_deref(), Some("Pick a draft file to open."));
}

#[test]
fn save_outcome_from_response_maps_selected_index_cancel_and_oob() {
    let options = FileDialogOptions::new()
        .filter("MIME only", &["image/*"])
        .filter("HRT", &["hrt"])
        .filter("Empty", &[])
        .filter("DXF", &["dxf"]);
    let filters = format_save_filters(&options.filters);
    let path = PathBuf::from("/work/plan");

    assert_eq!(
        save_outcome_from_response(false, Some(path.clone()), 0, &filters)
            .unwrap()
            .into_save_choice(),
        None
    );
    assert_eq!(
        save_outcome_from_response(true, None, 0, &filters)
            .unwrap()
            .into_save_choice(),
        None
    );
    assert_eq!(
        save_outcome_from_response(true, Some(path.clone()), 0, &filters)
            .unwrap()
            .into_save_choice(),
        Some(SaveFileChoice { path: path.clone(), filter_index: Some(1) })
    );
    assert_eq!(
        save_outcome_from_response(true, Some(path.clone()), 1, &filters)
            .unwrap()
            .into_save_choice(),
        Some(SaveFileChoice { path: path.clone(), filter_index: Some(3) })
    );
    assert_eq!(
        save_outcome_from_response(true, Some(path.clone()), -1, &filters)
            .unwrap()
            .into_save_choice(),
        Some(SaveFileChoice { path: path.clone(), filter_index: None })
    );
    assert_eq!(
        save_outcome_from_response(true, Some(path.clone()), 2, &filters)
            .unwrap()
            .into_save_choice(),
        Some(SaveFileChoice { path, filter_index: None })
    );
}

#[cfg(all(feature = "native-file-dialog", target_os = "macos"))]
#[allow(unsafe_code)]
mod appkit {
    use std::path::PathBuf;

    use rune_objc::app_kit::{
        NSApplication, NSControlStateValueOn, NSOpenPanel, NSPopUpButton, NSSavePanel,
    };
    use rune_objc::foundation::{NSArray, NSURL};
    use rune_objc::{
        AnyObject, BOOL, NSInteger, NSString, Retained, from_objc_bool, msg_send, objc_bool,
    };

    use super::super::live::{active_panel_count_for_test, configure_panel, configure_save_panel, drop_cancels_registered_panel_for_test};
    use super::super::{OpenPanelConfig, SavePanelConfig, save_outcome_from_response};
    use crate::file_dialog::{FileDialogKind, FileDialogOptions, SaveFileChoice};

    macro_rules! get_bool {
        ($obj:expr, $sel:ident) => {{
            // SAFETY: `$obj` is a live AppKit panel on the main thread and `$sel` returns `BOOL`.
            let ok: BOOL = unsafe { msg_send![$obj.as_objc_ptr(), $sel] };
            from_objc_bool(ok)
        }};
    }

    macro_rules! get_str {
        ($obj:expr, $sel:ident) => {{
            // SAFETY: `$obj` is a live AppKit object on the main thread and `$sel` returns `NSString *`.
            unsafe {
                let raw: *const AnyObject = msg_send![$obj.as_objc_ptr(), $sel];
                NSString::retain_ptr(raw).map(|s| s.to_string_utf8()).unwrap_or_default()
            }
        }};
    }

    fn panel_directory_path(panel: &NSSavePanel) -> Option<String> {
        // SAFETY: `panel` is a live `NSSavePanel` on the main thread; `directoryURL` returns `+0` or nil.
        let url = unsafe {
            let raw: *mut NSURL = msg_send![panel.as_objc_ptr(), directoryURL];
            Retained::retain_raw(raw)
        }?;
        url.path().map(|p| p.to_string_utf8())
    }

    fn panel_allowed_file_types(panel: &NSSavePanel) -> Option<Vec<String>> {
        // SAFETY: `panel` is a live `NSSavePanel` on the main thread; `allowedFileTypes` returns `+0` or nil.
        let arr = unsafe {
            let raw: *mut NSArray = msg_send![panel.as_objc_ptr(), allowedFileTypes];
            Retained::retain_raw(raw)
        }?;
        let mut out = Vec::with_capacity(arr.count());
        for i in 0..arr.count() {
            if let Some(obj) = arr.object_at_index(i) {
                // SAFETY: `allowedFileTypes` contains `NSString` elements.
                out.push(unsafe { NSString::read_ptr(obj.as_ptr().cast_const()) });
            }
        }
        Some(out)
    }

    fn panel_has_accessory_view(panel: &NSSavePanel) -> bool {
        // SAFETY: `panel` is a live `NSSavePanel` on the main thread.
        let raw: *mut AnyObject = unsafe { msg_send![panel.as_objc_ptr(), accessoryView] };
        !raw.is_null()
    }

    fn popup_number_of_items(popup: &NSPopUpButton) -> NSInteger {
        // SAFETY: `popup` is a live `NSPopUpButton` on the main thread.
        unsafe { msg_send![popup.as_objc_ptr(), numberOfItems] }
    }

    crate::testing::register_main_thread_tests!(
        ns_open_panel_sets_can_choose_files_and_directories => ns_open_panel_sets_can_choose_files_and_directories_on_main,
        ns_save_panel_configures_format_menu_and_switches_allowed_types => ns_save_panel_configures_format_menu_and_switches_allowed_types_on_main,
        ns_save_panel_preserves_single_extension_when_extension_visible_and_without_filters => ns_save_panel_preserves_single_extension_when_extension_visible_and_without_filters_on_main,
        standalone_panel_future_drop_cancels_registered_panel => standalone_panel_future_drop_cancels_registered_panel_on_main,
    );

    #[test]
    fn ns_open_panel_sets_can_choose_files_and_directories() {
        crate::testing::on_main();
    }

    fn ns_open_panel_sets_can_choose_files_and_directories_on_main(_mtm: crate::testing::MainThreadMarker) {
        // SAFETY: `register_main_thread_tests!` invokes this body on the process's real main thread.
        let _app = unsafe { NSApplication::shared_application() };

        let multi_opts = FileDialogOptions {
            title: "Attach".into(),
            directory: Some(PathBuf::from("/")),
            file_name: Some("notes.md".into()),
            ..Default::default()
        }
        .allow_directories(true)
        .confirm_label("Select")
        .message("Choose files or folders to attach.")
        .filter("Media", &["image/*", ".png", "*.md"]);
        let multi_cfg = OpenPanelConfig::from_options(FileDialogKind::Open, true, &multi_opts);

        // SAFETY: running on the macOS main thread.
        let panel = unsafe { NSOpenPanel::open_panel() };
        let checkboxes = configure_panel(&panel, &multi_cfg);
        assert!(checkboxes.is_empty());

        assert!(get_bool!(panel, canChooseFiles));
        assert!(get_bool!(panel, canChooseDirectories));
        assert!(get_bool!(panel, allowsMultipleSelection));
        assert!(!get_bool!(panel, isAccessoryViewDisclosed));
        assert_eq!(get_str!(panel, title), "Attach");
        assert_eq!(get_str!(panel, nameFieldStringValue), "notes.md");
        assert_eq!(get_str!(panel, prompt), "Select");
        assert_eq!(get_str!(panel, message), "Choose files or folders to attach.");
        assert_eq!(panel_directory_path(&panel), Some("/".to_owned()));
        assert_eq!(
            panel_allowed_file_types(&panel).unwrap_or_default(),
            vec!["png".to_owned(), "md".to_owned()]
        );

        let single_opts = FileDialogOptions::default().allow_directories(true);
        let single_cfg = OpenPanelConfig::from_options(FileDialogKind::Open, false, &single_opts);
        // SAFETY: running on the macOS main thread.
        let single_panel = unsafe { NSOpenPanel::open_panel() };
        let _ = configure_panel(&single_panel, &single_cfg);

        assert!(get_bool!(single_panel, canChooseFiles));
        assert!(get_bool!(single_panel, canChooseDirectories));
        assert!(!get_bool!(single_panel, allowsMultipleSelection));

        let folder_opts = FileDialogOptions::new().confirm_label("Use Folder");
        let folder_cfg = OpenPanelConfig::from_options(FileDialogKind::Folder, false, &folder_opts);
        // SAFETY: running on the macOS main thread.
        let folder_panel = unsafe { NSOpenPanel::open_panel() };
        let _ = configure_panel(&folder_panel, &folder_cfg);
        assert!(!get_bool!(folder_panel, canChooseFiles));
        assert!(get_bool!(folder_panel, canChooseDirectories));
        assert!(get_bool!(folder_panel, canCreateDirectories));
        assert_eq!(get_str!(folder_panel, prompt), "Use Folder");
    }

    #[test]
    fn ns_save_panel_configures_format_menu_and_switches_allowed_types() {
        crate::testing::on_main();
    }

    fn ns_save_panel_configures_format_menu_and_switches_allowed_types_on_main(
        _mtm: crate::testing::MainThreadMarker,
    ) {
        // SAFETY: `register_main_thread_tests!` invokes this body on the process's real main thread.
        let _app = unsafe { NSApplication::shared_application() };

        let opts = FileDialogOptions {
            title: "Export Plan".into(),
            directory: Some(PathBuf::from("/")),
            file_name: Some("plan".into()),
            ..Default::default()
        }
        .filter("Empty", &[])
        .filter("Export", &["hrt"])
        .filter("Export", &["dxf"])
        .filter("All Files", &["*"])
        .filter_label("Export format:")
        .confirm_label("Export")
        .name_field_label("Save as:")
        .message("Choose an export file.");
        let cfg = SavePanelConfig::from_options(&opts);
        // SAFETY: running on the macOS main thread.
        let panel = unsafe { NSSavePanel::save_panel() };
        let accessory = configure_save_panel(&panel, &cfg).expect("accessory attached");
        let filter = accessory.filter.as_ref().expect("filter attached");

        assert!(panel_has_accessory_view(&panel));
        assert_eq!(get_str!(panel, title), "Export Plan");
        assert_eq!(get_str!(panel, nameFieldStringValue), "plan");
        assert_eq!(get_str!(panel, prompt), "Export");
        assert_eq!(get_str!(panel, nameFieldLabel), "Save as:");
        assert_eq!(get_str!(panel, message), "Choose an export file.");
        assert_eq!(get_str!(filter.label, stringValue), "Export format:");
        // Duplicate "Export" labels must not be collapsed by NSPopUpButton.
        assert_eq!(popup_number_of_items(&filter.popup), 3);
        assert_eq!(filter.popup.index_of_selected_item(), 0);

        assert_eq!(panel_allowed_file_types(&panel).unwrap_or_default(), vec!["hrt".to_owned()]);
        assert!(!get_bool!(panel, allowsOtherFileTypes));

        // Switching to the second duplicate-titled entry updates allowedFileTypes to dxf.
        // SAFETY: popup has 3 items (verified above).
        unsafe { filter.popup.select_item_at_index(1) };
        filter.target.invoke_filter_changed(&filter.popup);
        assert_eq!(panel_allowed_file_types(&panel).unwrap_or_default(), vec!["dxf".to_owned()]);
        assert!(!get_bool!(panel, allowsOtherFileTypes));
        assert_eq!(
            save_outcome_from_response(
                true,
                Some(PathBuf::from("/tmp/plan.dxf")),
                filter.popup.index_of_selected_item(),
                &cfg.filters,
            )
            .unwrap()
            .into_save_choice(),
            Some(SaveFileChoice {
                path: PathBuf::from("/tmp/plan.dxf"),
                filter_index: Some(2),
            })
        );

        // Switching to the wildcard entry clears allowedFileTypes and enables other types.
        // SAFETY: popup has 3 items (verified above).
        unsafe { filter.popup.select_item_at_index(2) };
        filter.target.invoke_filter_changed(&filter.popup);
        assert!(panel_allowed_file_types(&panel).is_none());
        assert!(get_bool!(panel, allowsOtherFileTypes));

        drop(accessory);

        // Save panel with custom labels and no filters skips the accessory view cleanly.
        let plain_opts = FileDialogOptions::new()
            .confirm_label("Guardar")
            .name_field_label("Guardar como:");
        let plain_cfg = SavePanelConfig::from_options(&plain_opts);
        // SAFETY: running on the macOS main thread.
        let plain_panel = unsafe { NSSavePanel::save_panel() };
        assert!(configure_save_panel(&plain_panel, &plain_cfg).is_none());
        assert!(!panel_has_accessory_view(&plain_panel));
        assert_eq!(get_str!(plain_panel, prompt), "Guardar");
        assert_eq!(get_str!(plain_panel, nameFieldLabel), "Guardar como:");
        // Save panel with both filters and checkboxes stacks the format row above checkboxes,
        // and checkboxes-only Save panels attach a checkbox accessory view.
        let stacked_opts = FileDialogOptions::new()
            .filter("CSV", &["csv"])
            .checkbox("headers", "Include headers", true)
            .checkbox("compress", "Compress output", false);
        let stacked_cfg = SavePanelConfig::from_options(&stacked_opts);
        // SAFETY: running on the macOS main thread.
        let stacked_panel = unsafe { NSSavePanel::save_panel() };
        let stacked_acc = configure_save_panel(&stacked_panel, &stacked_cfg).expect("stacked accessory");
        assert!(panel_has_accessory_view(&stacked_panel));
        assert!(stacked_acc.filter.is_some());
        assert_eq!(stacked_acc.checkboxes.len(), 2);
        assert_eq!(
            super::super::live::collect_checked_ids(&stacked_acc.checkboxes),
            vec!["headers".to_owned()]
        );
        stacked_acc.checkboxes[1].1.set_state(NSControlStateValueOn);
        assert_eq!(
            super::super::live::collect_checked_ids(&stacked_acc.checkboxes),
            vec!["headers".to_owned(), "compress".to_owned()]
        );
        drop(stacked_acc);

        let open_cb_opts = FileDialogOptions::new().checkbox("readonly", "Open read-only", true);
        let open_cb_cfg = OpenPanelConfig::from_options(FileDialogKind::Open, false, &open_cb_opts);
        // SAFETY: running on the macOS main thread.
        let open_cb_panel = unsafe { NSOpenPanel::open_panel() };
        let open_cbs = configure_panel(&open_cb_panel, &open_cb_cfg);
        assert!(panel_has_accessory_view(&open_cb_panel));
        assert!(get_bool!(open_cb_panel, isAccessoryViewDisclosed));
        assert_eq!(super::super::live::collect_checked_ids(&open_cbs), vec!["readonly".to_owned()]);

        let folder_cb_opts =
            FileDialogOptions::new().checkbox("subfolders", "Include subfolders", false);
        let folder_cb_cfg =
            OpenPanelConfig::from_options(FileDialogKind::Folder, false, &folder_cb_opts);
        // SAFETY: running on the macOS main thread.
        let folder_cb_panel = unsafe { NSOpenPanel::open_panel() };
        let folder_cbs = configure_panel(&folder_cb_panel, &folder_cb_cfg);
        assert!(panel_has_accessory_view(&folder_cb_panel));
        assert!(get_bool!(folder_cb_panel, isAccessoryViewDisclosed));
        assert!(super::super::live::collect_checked_ids(&folder_cbs).is_empty());
    }

    #[test]
    fn ns_save_panel_preserves_single_extension_when_extension_visible_and_without_filters() {
        crate::testing::on_main();
    }

    fn ns_save_panel_preserves_single_extension_when_extension_visible_and_without_filters_on_main(
        _mtm: crate::testing::MainThreadMarker,
    ) {
        // SAFETY: `register_main_thread_tests!` invokes this body on the process's real main thread.
        let _app = unsafe { NSApplication::shared_application() };

        let opts = FileDialogOptions {
            file_name: Some("plan.hrt".into()),
            ..Default::default()
        }
        .filter("Export", &["hrt"])
        .filter("DXF", &["dxf"]);
        let cfg = SavePanelConfig::from_options(&opts);
        // SAFETY: running on the macOS main thread.
        let panel = unsafe { NSSavePanel::save_panel() };
        // SAFETY: `panel` is a live `NSSavePanel` on the main thread.
        unsafe {
            let (): () = msg_send![panel.as_objc_ptr(), setExtensionHidden: objc_bool(false)];
        }
        let accessory = configure_save_panel(&panel, &cfg).expect("accessory attached");
        let filter = accessory.filter.as_ref().expect("filter attached");

        assert_eq!(get_str!(panel, nameFieldStringValue), "plan.hrt");

        // SAFETY: popup has 2 items (one per configured filter).
        unsafe { filter.popup.select_item_at_index(1) };
        filter.target.invoke_filter_changed(&filter.popup);
        assert_eq!(panel_allowed_file_types(&panel).unwrap_or_default(), vec!["dxf".to_owned()]);
        assert!(!get_bool!(panel, allowsOtherFileTypes));
        let switched_name = get_str!(panel, nameFieldStringValue);
        assert!(
            !switched_name.ends_with(".dxf.dxf") && !switched_name.ends_with(".hrt.hrt"),
            "switching save filter must not duplicate extension: {switched_name:?}"
        );

        drop(accessory);

        let plain_opts = FileDialogOptions {
            file_name: Some("Untitled.txt".into()),
            ..Default::default()
        };
        let plain_cfg = SavePanelConfig::from_options(&plain_opts);
        // SAFETY: running on the macOS main thread.
        let plain_panel = unsafe { NSSavePanel::save_panel() };
        // SAFETY: `plain_panel` is a live `NSSavePanel` on the main thread.
        unsafe {
            let (): () =
                msg_send![plain_panel.as_objc_ptr(), setExtensionHidden: objc_bool(false)];
        }
        assert!(configure_save_panel(&plain_panel, &plain_cfg).is_none());
        assert_eq!(get_str!(plain_panel, nameFieldStringValue), "Untitled.txt");
    }

    #[test]
    fn standalone_panel_future_drop_cancels_registered_panel() {
        crate::testing::on_main();
    }

    fn standalone_panel_future_drop_cancels_registered_panel_on_main(_mtm: crate::testing::MainThreadMarker) {
        // SAFETY: `register_main_thread_tests!` invokes this body on the process's real main thread.
        let _app = unsafe { NSApplication::shared_application() };
        let before = active_panel_count_for_test();
        // SAFETY: running on the macOS main thread.
        let panel = unsafe { NSSavePanel::save_panel() };
        drop_cancels_registered_panel_for_test(panel);
        assert_eq!(active_panel_count_for_test(), before);
    }
}

#[test]
fn standalone_open_folder_and_save_configs_work_without_rfd_or_filters() {
    let plain_open = OpenPanelConfig::from_options(
        FileDialogKind::Open,
        false,
        &FileDialogOptions { title: "Quick Attach".into(), ..Default::default() },
    );
    assert!(plain_open.can_choose_files);
    assert!(!plain_open.can_choose_directories);
    assert!(!plain_open.allows_multiple_selection);
    assert_eq!(plain_open.title.as_deref(), Some("Quick Attach"));

    let multi_open = OpenPanelConfig::from_options(
        FileDialogKind::Open,
        true,
        &FileDialogOptions::default().filter("Images", &["png", "jpg"]),
    );
    assert!(multi_open.can_choose_files);
    assert!(multi_open.allows_multiple_selection);
    assert_eq!(
        multi_open.allowed_file_types,
        Some(vec!["png".to_owned(), "jpg".to_owned()])
    );

    let folder = OpenPanelConfig::from_options(
        FileDialogKind::Folder,
        false,
        &FileDialogOptions { title: "Pick Folder".into(), ..Default::default() },
    );
    assert!(!folder.can_choose_files);
    assert!(folder.can_choose_directories);
    assert!(folder.can_create_directories);
    assert!(!folder.allows_multiple_selection);

    let multi_folder = OpenPanelConfig::from_options(
        FileDialogKind::Folder,
        true,
        &FileDialogOptions {
            title: "Pick Folders".into(),
            file_name: Some("ignored.txt".into()),
            ..Default::default()
        }
        .filter("Ignored", &["rs"]),
    );
    assert!(!multi_folder.can_choose_files);
    assert!(multi_folder.can_choose_directories);
    assert!(multi_folder.can_create_directories);
    assert!(multi_folder.allows_multiple_selection);
    assert!(multi_folder.file_name.is_none());
    assert!(multi_folder.allowed_file_types.is_none());
    assert_eq!(
        outcome_from_response(
            true,
            true,
            vec![PathBuf::from("/tmp/dir-a"), PathBuf::from("/tmp/dir-b")],
        )
        .unwrap()
        .into_many(),
        Some(vec![PathBuf::from("/tmp/dir-a"), PathBuf::from("/tmp/dir-b")])
    );
    assert_eq!(outcome_from_response(false, true, vec![]).unwrap().into_many(), None);

    let plain_save = SavePanelConfig::from_options(&FileDialogOptions {
        title: "Save Note".into(),
        file_name: Some("scratch.md".into()),
        ..Default::default()
    });
    assert_eq!(plain_save.title.as_deref(), Some("Save Note"));
    assert_eq!(plain_save.file_name.as_deref(), Some("scratch.md"));
    assert!(plain_save.filters.is_empty());
    assert_eq!(
        save_outcome_from_response(true, Some(PathBuf::from("/tmp/scratch.md")), -1, &plain_save.filters)
            .unwrap()
            .into_single(),
        Some(PathBuf::from("/tmp/scratch.md"))
    );
}

#[test]
fn panel_response_abort_maps_to_error_instead_of_silent_cancel() {
    use super::{PanelResponse, outcome_from_panel_response, save_outcome_from_panel_response};

    assert_eq!(PanelResponse::from_raw(1, 1, 0), PanelResponse::Ok);
    assert_eq!(PanelResponse::from_raw(0, 1, 0), PanelResponse::Cancel);
    assert_eq!(PanelResponse::from_raw(-1001, 1, 0), PanelResponse::Aborted(-1001));
    assert_eq!(PanelResponse::from_raw(-1000, 1, 0), PanelResponse::Aborted(-1000));

    let err_single = outcome_from_panel_response(PanelResponse::Aborted(-1001), false, vec![], vec![])
        .expect_err("NSModalResponseAbort must surface an error for single Open");
    assert!(err_single.0.contains("-1001"));

    let err_multi = outcome_from_panel_response(PanelResponse::Aborted(-1001), true, vec![], vec![])
        .expect_err("NSModalResponseAbort must surface an error for multi Open");
    assert!(err_multi.0.contains("-1001"));

    let err_save = save_outcome_from_panel_response(PanelResponse::Aborted(-1001), None, -1, &[], vec![])
        .expect_err("NSModalResponseAbort must surface an error for Save");
    assert!(err_save.0.contains("-1001"));
}

#[test]
fn folder_panel_config_ignores_file_name_and_filters_while_open_and_save_keep_them() {
    let opts = FileDialogOptions {
        title: "Add Folders".into(),
        directory: Some(PathBuf::from("/work")),
        file_name: Some("ignored.txt".into()),
        ..Default::default()
    }
    .filter("Rust", &["rs"]);

    let folder = OpenPanelConfig::from_options(FileDialogKind::Folder, false, &opts);
    assert_eq!(folder.title.as_deref(), Some("Add Folders"));
    assert_eq!(folder.directory, Some(PathBuf::from("/work")));
    assert_eq!(folder.file_name, None);
    assert_eq!(folder.allowed_file_types, None);

    let open = OpenPanelConfig::from_options(FileDialogKind::Open, false, &opts);
    assert_eq!(open.file_name.as_deref(), Some("ignored.txt"));
    assert_eq!(open.allowed_file_types, Some(vec!["rs".to_owned()]));

    let save = SavePanelConfig::from_options(&opts);
    assert_eq!(save.file_name.as_deref(), Some("ignored.txt"));
    assert_eq!(save.filters.len(), 1);
}

#[test]
fn checkboxes_map_through_open_folder_and_save_configs() {
    use super::{PanelResponse, outcome_from_panel_response, save_outcome_from_panel_response};

    let cb_opts = FileDialogOptions::new()
        .checkbox("", "Ignored", true)
        .checkbox("readonly", "Open read-only", false)
        .checkbox("hidden", "Include hidden", true)
        .checkbox("readonly", "Duplicate", true);

    let open_cfg = OpenPanelConfig::from_options(FileDialogKind::Open, false, &cb_opts);
    assert_eq!(open_cfg.checkboxes.len(), 2);
    assert_eq!(open_cfg.checkboxes[0].id, "readonly");
    assert!(!open_cfg.checkboxes[0].checked);
    assert_eq!(open_cfg.checkboxes[1].id, "hidden");
    assert!(open_cfg.checkboxes[1].checked);

    let save_cfg = SavePanelConfig::from_options(&cb_opts);
    assert_eq!(save_cfg.checkboxes, open_cfg.checkboxes);

    let open_choice = outcome_from_panel_response(
        PanelResponse::Ok,
        false,
        vec![PathBuf::from("/work/a.txt")],
        vec!["readonly".into()],
    )
    .unwrap()
    .into_choice(false, &[])
    .expect("open choice");
    assert_eq!(open_choice.paths, vec![PathBuf::from("/work/a.txt")]);
    assert!(open_choice.is_checked("readonly"));
    assert!(!open_choice.is_checked("hidden"));

    let save_choice = save_outcome_from_panel_response(
        PanelResponse::Ok,
        Some(PathBuf::from("/work/out.dxf")),
        0,
        &[SaveFilterEntry {
            original_index: 1,
            label: "DXF".into(),
            allowed_file_types: Some(vec!["dxf".into()]),
        }],
        vec!["hidden".into()],
    )
    .unwrap()
    .into_choice(false, &[])
    .expect("save choice");
    assert_eq!(save_choice.paths, vec![PathBuf::from("/work/out.dxf")]);
    assert_eq!(save_choice.filter_index, Some(1));
    assert!(save_choice.is_checked("hidden"));
}
