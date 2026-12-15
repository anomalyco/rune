//! Native macOS `NSOpenPanel` and `NSSavePanel` support.
//!
//! - When [`FileDialogOptions::allow_directories`] is enabled on an Open dialog, Rune configures
//!   AppKit's `NSOpenPanel` directly so `canChooseFiles` and `canChooseDirectories` are both `YES`
//!   simultaneously (which `rfd` does not expose).
//! - When a Save dialog supplies one or more extension/wildcard filters, Rune configures AppKit's
//!   `NSSavePanel` directly with a format `NSPopUpButton` accessory view so users can switch output
//!   formats live and Rune can return the chosen zero-based filter index.
//! - Standalone dialogs opened from floating desktop overlays always use AppKit's direct
//!   `NSOpenPanel` / `NSSavePanel` with `beginWithCompletionHandler:` (`parent: None`) so they
//!   never attach a sheet to or reveal the app's main window.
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
pub(super) mod live;

#[cfg(all(feature = "native-file-dialog", target_os = "macos"))]
pub(super) use live::{
    show, show_choice, show_files, show_folders, show_outcome, show_save, show_standalone_outcome,
};

#[cfg(test)]
mod tests;

/// Default label shown beside the macOS `NSSavePanel` format pop-up menu when
/// [`FileDialogOptions::filter_label`] is `None` or blank.
pub(super) const DEFAULT_SAVE_FILTER_LABEL: &str = "Format:";

/// Returns `Some(s)` when `opt` is non-blank and free of interior NUL characters.
pub(super) fn non_blank_label(opt: Option<&str>) -> Option<&str> {
    opt.filter(|s| !s.trim().is_empty() && !s.contains('\0'))
}

/// Clears options ignored by folder dialogs (`file_name` and `filters`) before constructing an
/// `rfd::AsyncFileDialog`, so `rfd`'s macOS backend never appends `file_name` onto
/// `starting_directory` during `pick_folder` / `pick_folders`.
pub(super) fn sanitize_rfd_options(
    kind: FileDialogKind,
    mut options: FileDialogOptions,
) -> FileDialogOptions {
    if kind == FileDialogKind::Folder {
        options.file_name = None;
        options.filters.clear();
    }
    options
}

/// Returns `true` when macOS should present Rune's direct `NSOpenPanel` rather than `rfd`.
pub(super) fn uses_native_open_panel(kind: FileDialogKind, options: &FileDialogOptions) -> bool {
    let custom_text = non_blank_label(options.confirm_label.as_deref()).is_some()
        || non_blank_label(options.message.as_deref()).is_some();
    let has_checkboxes = !usable_checkboxes(&options.checkboxes).is_empty();
    match kind {
        FileDialogKind::Open => options.allow_directories || custom_text || has_checkboxes,
        FileDialogKind::Folder => custom_text || has_checkboxes,
        FileDialogKind::Save => false,
    }
}

/// Returns `true` when macOS should present Rune's direct `NSSavePanel` rather than `rfd`.
pub(super) fn uses_native_save_panel(kind: FileDialogKind, options: &FileDialogOptions) -> bool {
    kind == FileDialogKind::Save
        && (!format_save_filters(&options.filters).is_empty()
            || !usable_checkboxes(&options.checkboxes).is_empty()
            || non_blank_label(options.confirm_label.as_deref()).is_some()
            || non_blank_label(options.name_field_label.as_deref()).is_some()
            || non_blank_label(options.message.as_deref()).is_some())
}

/// Pure AppKit `NSOpenPanel` configuration derived from [`FileDialogKind`], multiplicity, and
/// [`FileDialogOptions`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct OpenPanelConfig {
    pub(super) can_choose_files: bool,
    pub(super) can_choose_directories: bool,
    pub(super) can_create_directories: bool,
    pub(super) allows_multiple_selection: bool,
    pub(super) title: Option<String>,
    pub(super) directory: Option<PathBuf>,
    pub(super) file_name: Option<String>,
    pub(super) prompt: Option<String>,
    pub(super) message: Option<String>,
    pub(super) allowed_file_types: Option<Vec<String>>,
    pub(super) checkboxes: Vec<FileDialogCheckbox>,
}

impl OpenPanelConfig {
    pub(super) fn from_options(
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
pub(super) struct SaveFilterEntry {
    /// Original zero-based index in [`FileDialogOptions::filters`].
    pub(super) original_index: usize,
    /// Display title added to the `NSPopUpButton` menu.
    pub(super) label: String,
    /// Deduplicated extensions passed to `NSSavePanel::setAllowedFileTypes`, or `None` when the
    /// filter accepts any file extension (`*`).
    pub(super) allowed_file_types: Option<Vec<String>>,
}

/// Pure AppKit `NSSavePanel` configuration derived from [`FileDialogOptions`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct SavePanelConfig {
    pub(super) title: Option<String>,
    pub(super) directory: Option<PathBuf>,
    pub(super) file_name: Option<String>,
    pub(super) prompt: Option<String>,
    pub(super) name_field_label: Option<String>,
    pub(super) message: Option<String>,
    pub(super) filter_label: String,
    pub(super) filters: Vec<SaveFilterEntry>,
    pub(super) checkboxes: Vec<FileDialogCheckbox>,
}

impl SavePanelConfig {
    pub(super) fn from_options(options: &FileDialogOptions) -> Self {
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
pub(super) fn format_save_filters(filters: &[(String, Vec<String>)]) -> Vec<SaveFilterEntry> {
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
pub(super) fn collect_allowed_file_types(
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
pub(super) enum PanelResponse {
    Ok,
    Cancel,
    /// `NSModalResponseAbort` (or any non-OK, non-Cancel response): AppKit failed to display the
    /// panel.
    Aborted(isize),
}

impl PanelResponse {
    pub(super) const fn from_raw(raw: isize, ok: isize, cancel: isize) -> Self {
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
pub(super) fn outcome_from_panel_response(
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
            Ok(DialogAnswer::Choice(Some(FileDialogChoice {
                paths,
                filter_index: None,
                checked,
            })))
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
pub(super) fn save_outcome_from_panel_response(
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
            Ok(DialogAnswer::Choice(Some(FileDialogChoice {
                paths: vec![path],
                filter_index,
                checked,
            })))
        }
        PanelResponse::Cancel => Ok(DialogAnswer::Saved(None)),
        PanelResponse::Aborted(code) => Err(super::FileDialogError(format!(
            "macOS file dialog failed to display (modal response {code})"
        ))),
    }
}

/// Maps an `NSOpenPanel` completion outcome (`accepted == (response == NSModalResponseOK)`) and
/// its collected URLs into Rune's [`DialogOutcome`].
#[cfg(test)]
pub(super) fn outcome_from_response(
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
#[cfg(test)]
pub(super) fn save_outcome_from_response(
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
