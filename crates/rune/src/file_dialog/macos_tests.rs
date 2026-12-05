use std::path::PathBuf;

use super::{
    OpenPanelConfig, collect_allowed_file_types, outcome_from_response, uses_native_open_panel,
};
use crate::file_dialog::{FileDialogKind, FileDialogOptions};

#[test]
fn uses_native_open_panel_only_for_open_with_allow_directories() {
    let default_opts = FileDialogOptions::default();
    let allow_dirs = FileDialogOptions::default().allow_directories(true);

    assert!(!uses_native_open_panel(FileDialogKind::Open, &default_opts));
    assert!(uses_native_open_panel(FileDialogKind::Open, &allow_dirs));
    assert!(!uses_native_open_panel(FileDialogKind::Save, &allow_dirs));
    assert!(!uses_native_open_panel(FileDialogKind::Folder, &allow_dirs));
}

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

    let folder_only = OpenPanelConfig::from_options(FileDialogKind::Folder, true, &mixed);
    assert!(!folder_only.can_choose_files);
    assert!(folder_only.can_choose_directories);
    assert!(!folder_only.allows_multiple_selection);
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

#[cfg(all(feature = "native-file-dialog", target_os = "macos"))]
mod appkit {
    use std::path::PathBuf;

    use objc2::MainThreadMarker;
    use objc2_app_kit::{NSApplication, NSOpenPanel};

    use super::super::OpenPanelConfig;
    use super::super::live::configure_panel;
    use crate::file_dialog::{FileDialogKind, FileDialogOptions};

    crate::testing::register_main_thread_tests!(
        ns_open_panel_sets_can_choose_files_and_directories => ns_open_panel_sets_can_choose_files_and_directories_on_main,
    );

    #[test]
    fn ns_open_panel_sets_can_choose_files_and_directories() {
        crate::testing::on_main();
    }

    fn ns_open_panel_sets_can_choose_files_and_directories_on_main(mtm: MainThreadMarker) {
        let _app = NSApplication::sharedApplication(mtm);

        let multi_opts = FileDialogOptions {
            title: "Attach".into(),
            directory: Some(PathBuf::from("/")),
            ..Default::default()
        }
        .allow_directories(true)
        .filter("Media", &["image/*", ".png", "*.md"]);
        let multi_cfg = OpenPanelConfig::from_options(FileDialogKind::Open, true, &multi_opts);

        let panel = NSOpenPanel::openPanel(mtm);
        configure_panel(&panel, &multi_cfg);

        assert!(panel.canChooseFiles());
        assert!(panel.canChooseDirectories());
        assert!(panel.allowsMultipleSelection());
        assert_eq!(panel.title().to_string(), "Attach");
        assert_eq!(
            panel
                .directoryURL()
                .and_then(|u| u.path())
                .map(|p| p.to_string()),
            Some("/".to_owned())
        );
        #[allow(deprecated)]
        let types: Vec<String> = panel
            .allowedFileTypes()
            .map(|arr| arr.iter().map(|s| s.to_string()).collect())
            .unwrap_or_default();
        assert_eq!(types, vec!["png".to_owned(), "md".to_owned()]);

        let single_opts = FileDialogOptions::default().allow_directories(true);
        let single_cfg = OpenPanelConfig::from_options(FileDialogKind::Open, false, &single_opts);
        let single_panel = NSOpenPanel::openPanel(mtm);
        configure_panel(&single_panel, &single_cfg);

        assert!(single_panel.canChooseFiles());
        assert!(single_panel.canChooseDirectories());
        assert!(!single_panel.allowsMultipleSelection());
    }
}