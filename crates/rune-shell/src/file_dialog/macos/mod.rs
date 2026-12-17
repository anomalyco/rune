//! Native macOS `NSOpenPanel` and `NSSavePanel` support.
//!
//! All macOS Open, Folder, and Save dialogs present AppKit's `NSOpenPanel` / `NSSavePanel`
//! directly (as window-attached sheets when a parent `NSWindow` is provided, or standalone via
//! `beginWithCompletionHandler:` with `parent: None` for floating overlays and unparented calls):
//! - Open dialogs honor [`FileDialogOptions::allow_directories`] (`canChooseFiles = YES` and
//!   `canChooseDirectories = YES` simultaneously), multi-selection, extension filters, custom
//!   labels, and checkbox accessory views.
//! - Save dialogs configure a format `NSPopUpButton` accessory view when extension/wildcard
//!   filters are supplied so users can switch output formats live and Rune returns the chosen
//!   zero-based filter index.
//!
//! Pure configuration and response-mapping helpers live outside `#[cfg(target_os = "macos")]` so
//! unit tests compile and run on every platform.

use std::path::PathBuf;

use super::filter::extension_only_filter;
use super::choice::usable_checkboxes;
use super::{
    DialogAnswer, DialogOutcome, FileDialogCheckbox, FileDialogChoice, FileDialogKind,
    FileDialogOptions,
};

#[cfg(all(feature = "native-file-dialog", target_os = "macos"))]
#[allow(unsafe_code)]
#[doc(hidden)] pub mod live;

#[cfg(all(feature = "native-file-dialog", target_os = "macos"))]
#[doc(hidden)] pub use live::{
    show, show_choice, show_files, show_folders, show_outcome, show_save, show_standalone_outcome,
};


/// Default label shown beside the macOS `NSSavePanel` format pop-up menu when
/// [`FileDialogOptions::filter_label`] is `None` or blank.
#[doc(hidden)] pub const DEFAULT_SAVE_FILTER_LABEL: &str = "Format:";

/// Returns `Some(s)` when `opt` is non-blank and free of interior NUL characters.
#[doc(hidden)] pub fn non_blank_label(opt: Option<&str>) -> Option<&str> {
    opt.filter(|s| !s.trim().is_empty() && !s.contains('\0'))
}


/// Pure AppKit `NSOpenPanel` configuration derived from [`FileDialogKind`], multiplicity, and
/// [`FileDialogOptions`].
#[derive(Clone, Debug, PartialEq, Eq)]
#[doc(hidden)] pub struct OpenPanelConfig {
    #[doc(hidden)] pub can_choose_files: bool,
    #[doc(hidden)] pub can_choose_directories: bool,
    #[doc(hidden)] pub can_create_directories: bool,
    #[doc(hidden)] pub allows_multiple_selection: bool,
    #[doc(hidden)] pub title: Option<String>,
    #[doc(hidden)] pub directory: Option<PathBuf>,
    #[doc(hidden)] pub file_name: Option<String>,
    #[doc(hidden)] pub prompt: Option<String>,
    #[doc(hidden)] pub message: Option<String>,
    #[doc(hidden)] pub allowed_file_types: Option<Vec<String>>,
    #[doc(hidden)] pub checkboxes: Vec<FileDialogCheckbox>,
}

impl OpenPanelConfig {
    #[doc(hidden)] pub fn from_options(
        kind: FileDialogKind,
        multiple: bool,
        options: &FileDialogOptions,
    ) -> Self {
        Self {
            can_choose_files: kind == FileDialogKind::Open,
            can_choose_directories: kind == FileDialogKind::Folder
                || (kind == FileDialogKind::Open && options.allow_directories),
            can_create_directories: kind == FileDialogKind::Folder,
            allows_multiple_selection: multiple && matches!(kind, FileDialogKind::Open | FileDialogKind::Folder),
            title: (!options.title.is_empty()).then(|| options.title.clone()),
            directory: options.directory.as_ref().filter(|p| !p.as_os_str().is_empty()).cloned(),
            file_name: if kind == FileDialogKind::Open {
                options.file_name.as_ref().filter(|s| !s.is_empty()).cloned()
            } else {
                None
            },
            prompt: non_blank_label(options.confirm_label.as_deref()).map(ToOwned::to_owned),
            message: non_blank_label(options.message.as_deref()).map(ToOwned::to_owned),
            allowed_file_types: collect_allowed_file_types(kind, &options.filters),
            checkboxes: usable_checkboxes(&options.checkboxes).into_iter().cloned().collect(),
        }
    }
}

/// One selectable format entry in the macOS `NSSavePanel` accessory pop-up menu.
#[derive(Clone, Debug, PartialEq, Eq)]
#[doc(hidden)] pub struct SaveFilterEntry {
    /// Original zero-based index in [`FileDialogOptions::filters`].
    #[doc(hidden)] pub original_index: usize,
    /// Display title added to the `NSPopUpButton` menu.
    #[doc(hidden)] pub label: String,
    /// Deduplicated extensions passed to `NSSavePanel::setAllowedFileTypes`, or `None` when the
    /// filter accepts any file extension (`*`).
    #[doc(hidden)] pub allowed_file_types: Option<Vec<String>>,
}

/// Pure AppKit `NSSavePanel` configuration derived from [`FileDialogOptions`].
#[derive(Clone, Debug, PartialEq, Eq)]
#[doc(hidden)] pub struct SavePanelConfig {
    #[doc(hidden)] pub title: Option<String>,
    #[doc(hidden)] pub directory: Option<PathBuf>,
    #[doc(hidden)] pub file_name: Option<String>,
    #[doc(hidden)] pub prompt: Option<String>,
    #[doc(hidden)] pub name_field_label: Option<String>,
    #[doc(hidden)] pub message: Option<String>,
    #[doc(hidden)] pub filter_label: String,
    #[doc(hidden)] pub filters: Vec<SaveFilterEntry>,
    #[doc(hidden)] pub checkboxes: Vec<FileDialogCheckbox>,
}

impl SavePanelConfig {
    #[doc(hidden)] pub fn from_options(options: &FileDialogOptions) -> Self {
        Self {
            title: (!options.title.is_empty()).then(|| options.title.clone()),
            directory: options.directory.as_ref().filter(|p| !p.as_os_str().is_empty()).cloned(),
            file_name: options.file_name.as_ref().filter(|s| !s.is_empty()).cloned(),
            prompt: non_blank_label(options.confirm_label.as_deref()).map(ToOwned::to_owned),
            name_field_label: non_blank_label(options.name_field_label.as_deref())
                .map(ToOwned::to_owned),
            message: non_blank_label(options.message.as_deref()).map(ToOwned::to_owned),
            filter_label: non_blank_label(options.filter_label.as_deref())
                .unwrap_or(DEFAULT_SAVE_FILTER_LABEL)
                .to_owned(),
            filters: format_save_filters(&options.filters),
            checkboxes: usable_checkboxes(&options.checkboxes).into_iter().cloned().collect(),
        }
    }
}

/// Converts [`FileDialogOptions::filters`] into selectable [`SaveFilterEntry`] items for macOS
/// `NSSavePanel`, skipping empty and MIME-only filters while preserving original zero-based
/// indices into `filters`.
#[doc(hidden)] pub fn format_save_filters(filters: &[(String, Vec<String>)]) -> Vec<SaveFilterEntry> {
    filters
        .iter()
        .enumerate()
        .filter_map(|(original_index, (name, extensions))| {
            let parsed = extension_only_filter(extensions);
            if parsed.is_empty() {
                return None;
            }
            let mut has_wildcard = false;
            let mut deduped = Vec::new();
            let mut fallback_labels = Vec::new();
            for ext in parsed {
                if ext == "*" {
                    has_wildcard = true;
                    if name.is_empty() && !fallback_labels.iter().any(|l| l == "*") {
                        fallback_labels.push("*".to_owned());
                    }
                    continue;
                }
                if !deduped.contains(&ext) {
                    if name.is_empty() {
                        fallback_labels.push(format!("*.{ext}"));
                    }
                    deduped.push(ext);
                }
            }
            let label = if name.is_empty() {
                fallback_labels.join(", ")
            } else {
                name.clone()
            };
            let allowed_file_types = (!has_wildcard).then_some(deduped);
            Some(SaveFilterEntry {
                original_index,
                label,
                allowed_file_types,
            })
        })
        .collect()
}

/// Flattens `options.filters` into deduplicated file extensions for `NSOpenPanel`, returning
/// `None` (unrestricted) for folder dialogs, empty/MIME-only filter lists, or when any filter
/// contains a wildcard (`*`).
#[doc(hidden)] pub fn collect_allowed_file_types(
    kind: FileDialogKind,
    filters: &[(String, Vec<String>)],
) -> Option<Vec<String>> {
    if kind != FileDialogKind::Open {
        return None;
    }
    let mut out = Vec::new();
    for (_, extensions) in filters {
        for ext in extension_only_filter(extensions) {
            if ext == "*" {
                return None;
            }
            if !out.contains(&ext) {
                out.push(ext);
            }
        }
    }
    (!out.is_empty()).then_some(out)
}

/// Normalized AppKit completion response for `NSOpenPanel` / `NSSavePanel`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)] pub enum PanelResponse {
    Ok,
    Cancel,
    /// `NSModalResponseAbort` (or any non-OK, non-Cancel response): AppKit failed to display the
    /// panel.
    Aborted(isize),
}

impl PanelResponse {
    #[doc(hidden)] pub const fn from_raw(raw: isize, ok: isize, cancel: isize) -> Self {
        if raw == ok {
            Self::Ok
        } else if raw == cancel {
            Self::Cancel
        } else {
            Self::Aborted(raw)
        }
    }
}

/// Maps an `NSOpenPanel` completion [`PanelResponse`] and its collected URLs into Rune's
/// [`DialogOutcome`], turning `NSModalResponseAbort` into a presentation error instead of silent
/// cancellation.
#[doc(hidden)] pub fn outcome_from_panel_response(
    response: PanelResponse,
    multiple: bool,
    paths: Vec<PathBuf>,
    checked: Vec<String>,
) -> DialogOutcome {
    match response {
        PanelResponse::Ok => {
            if !multiple && paths.is_empty() {
                return Ok(DialogAnswer::Single(None));
            }
            let paths = if multiple { paths } else { paths.into_iter().take(1).collect() };
            Ok(DialogAnswer::Choice(Some(FileDialogChoice::from_parts(paths, None, checked))))
        }
        PanelResponse::Cancel => Ok(if multiple {
            DialogAnswer::Many(None)
        } else {
            DialogAnswer::Single(None)
        }),
        PanelResponse::Aborted(code) => Err(super::FileDialogError(format!(
            "macOS file dialog failed to display (modal response {code})"
        ))),
    }
}

/// Maps an `NSSavePanel` completion [`PanelResponse`] and the pop-up button's
/// `indexOfSelectedItem` (`-1` when nothing is selected) back to the original zero-based filter
/// index in [`FileDialogOptions::filters`], turning `NSModalResponseAbort` into an error.
#[doc(hidden)] pub fn save_outcome_from_panel_response(
    response: PanelResponse,
    path: Option<PathBuf>,
    selected_popup_index: isize,
    filters: &[SaveFilterEntry],
    checked: Vec<String>,
) -> DialogOutcome {
    match response {
        PanelResponse::Ok => {
            let Some(path) = path else {
                return Ok(DialogAnswer::Saved(None));
            };
            let filter_index = usize::try_from(selected_popup_index)
                .ok()
                .and_then(|i| filters.get(i))
                .map(|entry| entry.original_index);
            Ok(DialogAnswer::Choice(Some(FileDialogChoice::from_parts(vec![path], filter_index, checked))))
        }
        PanelResponse::Cancel => Ok(DialogAnswer::Saved(None)),
        PanelResponse::Aborted(code) => Err(super::FileDialogError(format!(
            "macOS file dialog failed to display (modal response {code})"
        ))),
    }
}

/// Maps an `NSOpenPanel` completion outcome (`accepted == (response == NSModalResponseOK)`) and
/// its collected URLs into Rune's [`DialogOutcome`].
#[cfg(any(test, feature = "test-hooks"))]
#[doc(hidden)] pub fn outcome_from_response(
    accepted: bool,
    multiple: bool,
    paths: Vec<PathBuf>,
) -> DialogOutcome {
    outcome_from_panel_response(
        if accepted { PanelResponse::Ok } else { PanelResponse::Cancel },
        multiple,
        paths,
        Vec::new(),
    )
}

/// Maps an `NSSavePanel` completion outcome and the pop-up button's `indexOfSelectedItem` (`-1`
/// when nothing is selected) back to the original zero-based filter index in
/// [`FileDialogOptions::filters`].
#[cfg(any(test, feature = "test-hooks"))]
#[doc(hidden)] pub fn save_outcome_from_response(
    accepted: bool,
    path: Option<PathBuf>,
    selected_popup_index: isize,
    filters: &[SaveFilterEntry],
) -> DialogOutcome {
    save_outcome_from_panel_response(
        if accepted { PanelResponse::Ok } else { PanelResponse::Cancel },
        path,
        selected_popup_index,
        filters,
        Vec::new(),
    )
}
