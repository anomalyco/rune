//! Inject native dialogs in the shell, scripted responses in headless fixtures.
//! Native futures use AppKit `NSOpenPanel` / `NSSavePanel` on macOS, Win32 `IFileDialog` on Windows,
//! and the XDG desktop portal's FileChooser over `rune-dbus` on Linux.
//!
//! A handler can also ask with [`Tx::open_file`], [`Tx::open_files`], [`Tx::save_file`],
//! [`Tx::open_folder`] or [`Tx::open_folders`]: the window shows the dialog once the handler's frame is done, and the
//! answer runs the callback as an action on a later frame. Headless runs keep the dialog open in
//! `--tree` (`fileDialog`) until a script's `{"type": "file-dialog", "path": …}`,
//! `{"type": "file-dialog", "paths": […]}` or `{"type": "file-dialog-cancel"}` answers it.
use std::cell::RefCell;
use std::collections::VecDeque;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::{Arc, Mutex};

use crate::Tx;

mod choice;
#[cfg(not(target_arch = "wasm32"))]
pub(crate) mod filter;
mod handle;
#[cfg(test)]
mod handle_tests;
mod photos;
#[cfg(test)]
mod photos_tests;
#[cfg(any(target_os = "android", target_os = "ios", all(test, not(target_arch = "wasm32"))))]
pub(crate) use handle::read_file_range;
pub(crate) use choice::{DialogAnswer, DialogOutcome, default_checked_ids, normalize_checked_ids};
pub use choice::{
    FileDialogCheckbox, FileDialogChoice, FileDialogChoiceResult, FileDialogFilesResult,
    FileDialogRequest, FileDialogResult, FileHandleResult, FileHandlesResult, SaveFileChoice,
    SaveFileDialogResult,
};
pub use handle::{FileHandle, FileHandleProvider};
pub use photos::{PhotoFilter, PhotoPickerError, PhotoPickerOptions, PhotoPickerResult, PhotoRepresentation};
#[cfg(target_arch = "wasm32")]
pub(crate) fn claim_web_picked_file(id: u32) -> bool {
    handle::register_web_ops();
    handle::js::claim_picked_file(id)
}

#[cfg(all(feature = "native-file-dialog", target_os = "linux"))]
mod portal;
#[cfg(all(not(target_arch = "wasm32"), any(all(feature = "native-file-dialog", target_os = "linux"), all(feature = "desktop-shell", test))))]
mod portal_format;
#[cfg(all(feature = "native-file-dialog", target_os = "linux"))]
pub(crate) use presenter::{window_focus, window_hidden};
#[cfg(all(feature = "native-file-dialog", target_os = "linux"))]
use portal::{
    show as native, show_choice as native_choice, show_files as native_files,
    show_folders as native_folders, show_outcome as portal_show_outcome, show_save as native_save,
    show_standalone_outcome as portal_show_standalone_outcome,
};

#[cfg(all(not(target_arch = "wasm32"), any(all(feature = "native-file-dialog", target_os = "macos"), all(feature = "desktop-shell", test))))]
mod macos;
#[cfg(all(feature = "native-file-dialog", target_os = "macos"))]
use macos::{
    show as native, show_choice as native_choice, show_files as native_files,
    show_folders as native_folders, show_outcome as macos_show_outcome, show_save as native_save,
    show_standalone_outcome as macos_show_standalone_outcome,
};

#[cfg(any(all(feature = "native-file-dialog", target_os = "windows"), all(feature = "desktop-shell", test, target_os = "windows")))]
mod windows;
#[cfg(all(feature = "native-file-dialog", target_os = "windows"))]
use windows::{
    show as native, show_choice as native_choice, show_files as native_files,
    show_folders as native_folders, show_outcome as windows_show_outcome, show_save as native_save,
};

#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
mod presenter;
#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
pub(crate) use presenter::{Presenter, register_file_dialog};
#[cfg(all(test, not(any(target_arch = "wasm32", target_os = "ios", target_os = "android"))))]
pub(crate) use presenter::file_dialog_hook_registered;
#[cfg(any(target_arch = "wasm32", target_os = "ios", target_os = "android"))]
#[inline]
pub(crate) fn register_file_dialog() {}
mod tx;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FileDialogOptions {
    pub title: String,
    pub directory: Option<PathBuf>,
    pub file_name: Option<String>,
    pub filters: Vec<(String, Vec<String>)>,
    /// Whether the OS may record chosen files in Recent files / Quick Access.
    ///
    /// Defaults to `true`. Setting this to `false` (or calling
    /// [`FileDialogOptions::add_to_recent`]) sets `FOS_DONTADDTORECENT` on Windows. It is a
    /// no-op on macOS and on Linux's XDG desktop portal, which do not expose a per-dialog
    /// opt-out.
    pub add_to_recent: bool,
    /// Whether an Open dialog also lets the user select directories alongside files in one dialog.
    ///
    /// Defaults to `false`. When `true` on Open dialogs ([`Tx::open_file`], [`Tx::open_files`],
    /// [`Tx::pick_file`], [`Tx::pick_files`], and the matching [`FileDialogs`] methods), macOS sets
    /// both `canChooseFiles = YES` and `canChooseDirectories = YES` on `NSOpenPanel`. It is a
    /// no-op on Windows, Linux (XDG desktop portal), iOS, Android, and web, whose native pickers
    /// do not support mixed file-and-folder selection in a single dialog, and on Save / Folder
    /// dialogs.
    pub allow_directories: bool,
    /// Optional label displayed beside the format pop-up menu in macOS `NSSavePanel` dialogs when
    /// one or more extension filters are configured (defaults to `"Format:"` when `None` or
    /// empty). Ignored on Windows, Linux (XDG desktop portal), iOS, Android, and web, whose
    /// native pickers supply their own label.
    pub filter_label: Option<String>,
    /// Optional label for the dialog's primary confirm button (for example `"Open"`, `"Save"`,
    /// `"Export"`, or `"Choose"`). When `None`, empty, or whitespace-only, the OS keeps its
    /// localized default button text.
    ///
    /// Honored on macOS (`NSSavePanel::setPrompt:` on Open, Save, and Folder dialogs), Windows
    /// (`IFileDialog::SetOkButtonLabel` on Open, Save, and Folder dialogs), and Linux's XDG
    /// desktop portal (`accept_label` on `OpenFile` and `SaveFile`). Ignored on iOS, Android,
    /// and web.
    ///
    /// Native dialogs still render OS-owned chrome without a cross-platform setter (such as the
    /// Cancel button, sidebar locations, and file-list column headers) in the OS language.
    pub confirm_label: Option<String>,
    /// Optional label displayed beside the file-name input field (for example `"Save As:"` or
    /// `"File name:"`). When `None`, empty, or whitespace-only, the OS keeps its localized
    /// default label.
    ///
    /// Honored on macOS Save dialogs (`NSSavePanel::setNameFieldLabel:`; ignored on Open and
    /// Folder dialogs, where AppKit does not display a name field) and Windows
    /// (`IFileDialog::SetFileNameLabel`). Ignored on Linux (XDG desktop portal), iOS, Android,
    /// and web.
    pub name_field_label: Option<String>,
    /// Optional message line shown inside macOS `NSSavePanel` / `NSOpenPanel` dialogs
    /// (`setMessage:`). When `None`, empty, or whitespace-only, no message line is set. Ignored
    /// on Windows, Linux (XDG desktop portal), iOS, Android, and web, whose native pickers do not
    /// expose a separate message slot.
    pub message: Option<String>,
    /// Optional checkboxes displayed inside the native file dialog whose final checked states are
    /// returned in [`FileDialogChoice::checked`] (via [`Tx::show_file_dialog`] or
    /// [`FileDialogs::show`]).
    pub checkboxes: Vec<FileDialogCheckbox>,
}
impl Default for FileDialogOptions {
    fn default() -> Self {
        register_file_dialog();
        Self {
            title: String::new(),
            directory: None,
            file_name: None,
            filters: Vec::new(),
            add_to_recent: true,
            allow_directories: false,
            filter_label: None,
            confirm_label: None,
            name_field_label: None,
            message: None,
            checkboxes: Vec::new(),
        }
    }
}
impl FileDialogOptions {
    /// Creates default dialog options with an empty title, no filters, `add_to_recent` enabled,
    /// and `allow_directories` disabled.
    pub fn new() -> Self { Self::default() }
    /// Appends a file-type filter named `name`. Entries may be file extensions (`"png"`, `".png"`,
    /// `"*.png"`) or MIME patterns (`"image/*"`, `"image/png"`, `"application/pdf"`). Web, Android,
    /// and Linux's XDG desktop portal forward MIME patterns natively; extension-only native
    /// pickers (Windows, macOS) apply the filter's extensions and ignore MIME-only entries.
    pub fn filter(mut self, name: impl Into<String>, extensions: &[&str]) -> Self {
        self.filters.push((name.into(), extensions.iter().map(|s| (*s).into()).collect())); self
    }
    /// Controls whether chosen files may be added to the OS Recent files / Quick Access list.
    ///
    /// Defaults to `true`. Honored on Windows (`FOS_DONTADDTORECENT` when `false`); a no-op
    /// on macOS and Linux (XDG desktop portal).
    pub fn add_to_recent(mut self, add: bool) -> Self {
        self.add_to_recent = add;
        self
    }
    /// Controls whether an Open dialog also allows choosing directories alongside files in one
    /// dialog.
    ///
    /// Defaults to `false`. Honored on macOS (`NSOpenPanel` sets both `canChooseFiles = YES`
    /// and `canChooseDirectories = YES` on Open dialogs); a no-op on Windows, Linux (XDG desktop
    /// portal), iOS, Android, and web, where native pickers separate file and folder selection
    /// (use [`Tx::open_folder`] or [`Tx::open_folders`] for folder-only dialogs), and on Save / Folder dialogs.
    pub fn allow_directories(mut self, allow: bool) -> Self {
        self.allow_directories = allow;
        self
    }
    /// Sets the label displayed beside the format pop-up menu in macOS Save dialogs (defaults to
    /// `"Format:"` when unset or empty). Ignored on platforms whose native Save picker provides
    /// its own format label.
    pub fn filter_label(mut self, label: impl Into<String>) -> Self {
        self.filter_label = Some(label.into());
        self
    }
    /// Sets the label for the dialog's primary confirm button (for example `"Export"` or
    /// `"Choose"`). When unset, empty, or whitespace-only, the OS keeps its localized default.
    ///
    /// Honored on macOS (`NSSavePanel::setPrompt:`), Windows (`IFileDialog::SetOkButtonLabel`),
    /// and Linux's XDG desktop portal (`accept_label`). Ignored on iOS, Android, and web.
    /// OS-owned chrome without a platform setter (such as the Cancel button and sidebar locations)
    /// remains in the OS language.
    pub fn confirm_label(mut self, label: impl Into<String>) -> Self {
        self.confirm_label = Some(label.into());
        self
    }
    /// Sets the label displayed beside the file-name input field (for example `"Export as:"`).
    /// When unset, empty, or whitespace-only, the OS keeps its localized default.
    ///
    /// Honored on macOS Save dialogs (`NSSavePanel::setNameFieldLabel:`) and Windows
    /// (`IFileDialog::SetFileNameLabel`). Ignored on macOS Open / Folder dialogs and on Linux
    /// (XDG desktop portal), iOS, Android, and web.
    pub fn name_field_label(mut self, label: impl Into<String>) -> Self {
        self.name_field_label = Some(label.into());
        self
    }
    /// Sets an optional message line shown inside macOS file dialogs (`NSSavePanel::setMessage:`).
    /// When unset, empty, or whitespace-only, no message is set. Ignored on Windows, Linux
    /// (XDG desktop portal), iOS, Android, and web.
    pub fn message(mut self, message: impl Into<String>) -> Self {
        self.message = Some(message.into());
        self
    }
    /// Appends an optional checkbox shown inside Open, Folder, or Save dialogs whose checked
    /// state is returned in [`FileDialogChoice::checked`]. Repeatable for multiple checkboxes.
    pub fn checkbox(mut self, id: impl Into<String>, label: impl Into<String>, checked: bool) -> Self {
        self.checkboxes.push(FileDialogCheckbox { id: id.into(), label: label.into(), checked });
        self
    }
}

/// Which dialog: Open picks an existing file, Save names a file to write, Folder picks an
/// existing folder (its options' filters and file name don't apply).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FileDialogKind { Open, Save, Folder }

#[cfg(any(feature = "json", target_arch = "wasm32", test))]
#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
impl FileDialogKind {
    fn name(self) -> &'static str { match self { Self::Open => "open", Self::Save => "save", Self::Folder => "folder" } }
}

/// Expected request and its response. `None` is cancellation, not a missing fixture.
#[derive(Clone, Debug)]
pub struct ScriptedFileDialog {
    pub kind: FileDialogKind,
    pub path: Option<PathBuf>,
}

#[derive(Clone)]
struct ScriptedEntry {
    kind: FileDialogKind,
    multiple: bool,
    paths: Option<Vec<PathBuf>>,
    handles: Option<Vec<FileHandle>>,
    filter_index: Option<usize>,
    checked: Option<Vec<String>>,
}

#[derive(Clone)]
pub struct FileDialogs(Backend);
#[derive(Clone)]
enum Backend {
    #[cfg(feature = "native-file-dialog")]
    Native,
    Scripted(Arc<Mutex<VecDeque<ScriptedEntry>>>),
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FileDialogError(pub String);
impl std::fmt::Display for FileDialogError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result { f.write_str(&self.0) }
}
impl std::error::Error for FileDialogError {}

impl FileDialogs {
    /// Native dialogs are opt-in at the app's capability boundary. Headless apps inject
    /// `scripted` instead, so tests never depend on filesystem UI or a display server.
    /// Poll asynchronously: blocking the window's main thread (for example with
    /// `pollster::block_on`) deadlocks Cocoa's dialog presentation. On Linux, `open`,
    /// `open_files` and `save` return an error when the desktop has no XDG portal FileChooser.
    #[cfg(feature = "native-file-dialog")]
    pub fn native() -> Self {
        register_file_dialog();
        Self(Backend::Native)
    }
    pub fn scripted(responses: impl IntoIterator<Item = ScriptedFileDialog>) -> Self {
        register_file_dialog();
        let entries = responses.into_iter().map(|r| ScriptedEntry {
            kind: r.kind, multiple: false, paths: r.path.map(|p| vec![p]), handles: None, filter_index: None, checked: None,
        }).collect();
        Self(Backend::Scripted(Arc::new(Mutex::new(entries))))
    }
    /// Headless fixture for handle-based dialogs ([`FileDialogs::pick_file`],
    /// [`FileDialogs::pick_files`], [`FileDialogs::pick_save_file`]). Each entry carries the
    /// expected dialog kind, whether it expects multi-select, and the handles to return (or
    /// `None` for cancellation).
    pub fn scripted_handles(responses: impl IntoIterator<Item = (FileDialogKind, bool, Option<Vec<FileHandle>>)>) -> Self {
        register_file_dialog();
        let entries = responses.into_iter().map(|(kind, multiple, handles)| ScriptedEntry {
            kind, multiple, paths: None, handles, filter_index: None, checked: None,
        }).collect();
        Self(Backend::Scripted(Arc::new(Mutex::new(entries))))
    }
    /// Headless fixture for [`FileDialogs::open_files`]: each entry is a list of chosen paths, or
    /// `None` for cancellation.
    ///
    /// ```
    /// # use std::path::PathBuf;
    /// # use rune::{FileDialogOptions, FileDialogs};
    /// let dialogs = FileDialogs::scripted_files([
    ///     Some(vec![PathBuf::from("/fixture/a.csv"), PathBuf::from("/fixture/b.csv")]),
    ///     None,
    /// ]);
    /// # let _ = (dialogs, FileDialogOptions::default());
    /// ```
    pub fn scripted_files(responses: impl IntoIterator<Item = Option<Vec<PathBuf>>>) -> Self {
        let entries = responses.into_iter().map(|paths| ScriptedEntry {
            kind: FileDialogKind::Open, multiple: true, paths, handles: None, filter_index: None, checked: None,
        }).collect();
        Self(Backend::Scripted(Arc::new(Mutex::new(entries))))
    }
    /// Headless fixture for [`FileDialogs::open_folders`]: each entry is a list of chosen folder
    /// paths, or `None` for cancellation.
    ///
    /// ```
    /// # use std::path::PathBuf;
    /// # use rune::{FileDialogOptions, FileDialogs};
    /// let dialogs = FileDialogs::scripted_folders([
    ///     Some(vec![PathBuf::from("/fixture/a"), PathBuf::from("/fixture/b")]),
    ///     None,
    /// ]);
    /// # let _ = (dialogs, FileDialogOptions::default());
    /// ```
    pub fn scripted_folders(responses: impl IntoIterator<Item = Option<Vec<PathBuf>>>) -> Self {
        let entries = responses.into_iter().map(|paths| ScriptedEntry {
            kind: FileDialogKind::Folder, multiple: true, paths, handles: None, filter_index: None, checked: None,
        }).collect();
        Self(Backend::Scripted(Arc::new(Mutex::new(entries))))
    }
    /// Headless fixture for [`FileDialogs::save_with_filter`]: each entry is a chosen
    /// [`SaveFileChoice`] (path plus optional zero-based index into
    /// [`FileDialogOptions::filters`]), or `None` for cancellation. Out-of-range filter indices
    /// are normalized to `None` when delivered by [`FileDialogs::save_with_filter`].
    pub fn scripted_saves(responses: impl IntoIterator<Item = Option<SaveFileChoice>>) -> Self {
        let entries = responses.into_iter().map(|choice| {
            let (paths, filter_index) = match choice {
                Some(c) => (Some(vec![c.path]), c.filter_index),
                None => (None, None),
            };
            ScriptedEntry {
                kind: FileDialogKind::Save, multiple: false, paths, handles: None, filter_index, checked: None,
            }
        }).collect();
        Self(Backend::Scripted(Arc::new(Mutex::new(entries))))
    }
    /// Headless fixture for [`FileDialogs::show`]: each entry carries the expected kind,
    /// multi-select flag, and chosen [`FileDialogChoice`] (or `None` for cancellation).
    pub fn scripted_choices(responses: impl IntoIterator<Item = (FileDialogKind, bool, Option<FileDialogChoice>)>) -> Self {
        register_file_dialog();
        let entries = responses.into_iter().map(|(kind, multiple, choice)| {
            let (paths, filter_index, checked) = match choice {
                Some(c) => (Some(c.paths), c.filter_index, Some(c.checked)),
                None => (None, None, None),
            };
            ScriptedEntry { kind, multiple: multiple && kind != FileDialogKind::Save, paths, handles: None, filter_index, checked }
        }).collect();
        Self(Backend::Scripted(Arc::new(Mutex::new(entries))))
    }
    /// Show a file dialog configured by [`FileDialogRequest`], returning chosen path(s), optional
    /// Save filter index, and checked checkbox IDs via [`FileDialogChoice`], `Ok(None)` when
    /// cancelled, or `Err(`[`FileDialogError`]`)` when unsupported or unavailable.
    ///
    /// Native desktop backends (macOS, Windows, Linux XDG desktop portal) display
    /// [`FileDialogOptions::checkboxes`] natively (falling back to initial defaults if a portal
    /// omits `choices` in its reply). Platforms without standalone native local-path pickers
    /// (web, Android, iOS) return `Err(`[`FileDialogError`]`)`, matching [`FileDialogs::open`]
    /// and [`FileDialogs::save`].
    pub async fn show(&self, request: FileDialogRequest) -> FileDialogChoiceResult {
        let multiple = request.multiple && request.kind != FileDialogKind::Save;
        match &self.0 {
            Backend::Scripted(responses) => {
                let mut responses = crate::sync::lock_unpoisoned(responses);
                let response = responses.front().ok_or_else(|| FileDialogError("file dialog fixture exhausted".into()))?;
                if response.multiple != multiple || response.kind != request.kind {
                    return Err(FileDialogError(format!(
                        "expected {}{:?} dialog, received {}{:?}",
                        if response.multiple { "multi-file " } else { "" }, response.kind,
                        if multiple { "multi-file " } else { "" }, request.kind,
                    )));
                }
                let entry = responses.pop_front().unwrap();
                let filter_index = (request.kind == FileDialogKind::Save)
                    .then(|| entry.filter_index.filter(|&i| i < request.options.filters.len()))
                    .flatten();
                let checked = match entry.checked {
                    Some(ids) => normalize_checked_ids(&request.options.checkboxes, &ids),
                    None => default_checked_ids(&request.options.checkboxes),
                };
                Ok(entry.paths.and_then(|mut paths| {
                    if !multiple {
                        if paths.is_empty() { return None; }
                        paths.truncate(1);
                    }
                    Some(FileDialogChoice { paths, filter_index, checked })
                }))
            }
            #[cfg(feature = "native-file-dialog")]
            Backend::Native => native_choice(request.kind, multiple, request.options).await,
        }
    }
    pub async fn open(&self, options: FileDialogOptions) -> FileDialogResult {
        self.show_single(FileDialogKind::Open, options).await
    }
    /// Show an Open dialog that lets the user pick multiple files at once. Returns `Ok(None)`
    /// when cancelled.
    ///
    /// ```no_run
    /// # use std::path::PathBuf;
    /// # use rune::{FileDialogError, FileDialogOptions, FileDialogs};
    /// # fn import(_: PathBuf) {}
    /// # async fn example(dialogs: FileDialogs) -> Result<(), FileDialogError> {
    /// let options = FileDialogOptions { title: "Import".into(), ..Default::default() }.filter("CSV", &["csv"]);
    /// if let Some(paths) = dialogs.open_files(options).await? {
    ///     for path in paths { import(path); }
    /// }
    /// # Ok(())
    /// # }
    /// ```
    pub async fn open_files(&self, options: FileDialogOptions) -> FileDialogFilesResult {
        match &self.0 {
            Backend::Scripted(responses) => {
                let mut responses = crate::sync::lock_unpoisoned(responses);
                let response = responses.front().ok_or_else(|| FileDialogError("file dialog fixture exhausted".into()))?;
                if response.kind != FileDialogKind::Open || !response.multiple {
                    return Err(FileDialogError(format!("expected {:?} dialog, received multi-file Open", response.kind)));
                }
                let _ = options;
                Ok(responses.pop_front().unwrap().paths)
            }
            #[cfg(feature = "native-file-dialog")]
            Backend::Native => native_files(options).await,
        }
    }
    pub async fn save(&self, options: FileDialogOptions) -> FileDialogResult {
        self.show_single(FileDialogKind::Save, options).await
    }
    /// Show a Save dialog that also reports the zero-based index of the filter chosen from
    /// [`FileDialogOptions::filters`]. Returns `Ok(None)` when cancelled.
    pub async fn save_with_filter(&self, options: FileDialogOptions) -> SaveFileDialogResult {
        match &self.0 {
            Backend::Scripted(responses) => {
                let mut responses = crate::sync::lock_unpoisoned(responses);
                let response = responses.front().ok_or_else(|| FileDialogError("file dialog fixture exhausted".into()))?;
                if response.multiple {
                    return Err(FileDialogError(format!("expected multi-file {:?} dialog, received Save", response.kind)));
                }
                if response.kind != FileDialogKind::Save {
                    return Err(FileDialogError(format!("expected {:?} dialog, received Save", response.kind)));
                }
                let entry = responses.pop_front().unwrap();
                let filter_count = options.filters.len();
                let filter_index = entry.filter_index.filter(|&i| i < filter_count);
                Ok(entry.paths.and_then(|v| {
                    v.into_iter().next().map(|path| SaveFileChoice { path, filter_index })
                }))
            }
            #[cfg(feature = "native-file-dialog")]
            Backend::Native => native_save(options).await,
        }
    }
    pub async fn open_folder(&self, options: FileDialogOptions) -> FileDialogResult {
        self.show_single(FileDialogKind::Folder, options).await
    }
    /// Show a Folder dialog that lets the user pick multiple folders at once. Returns `Ok(None)`
    /// when cancelled.
    ///
    /// ```no_run
    /// # use std::path::PathBuf;
    /// # use rune::{FileDialogError, FileDialogOptions, FileDialogs};
    /// # fn add_workspace(_: PathBuf) {}
    /// # async fn example(dialogs: FileDialogs) -> Result<(), FileDialogError> {
    /// let options = FileDialogOptions { title: "Add Folders".into(), ..Default::default() };
    /// if let Some(paths) = dialogs.open_folders(options).await? {
    ///     for path in paths { add_workspace(path); }
    /// }
    /// # Ok(())
    /// # }
    /// ```
    pub async fn open_folders(&self, options: FileDialogOptions) -> FileDialogFilesResult {
        match &self.0 {
            Backend::Scripted(responses) => {
                let mut responses = crate::sync::lock_unpoisoned(responses);
                let response = responses.front().ok_or_else(|| FileDialogError("file dialog fixture exhausted".into()))?;
                if response.kind != FileDialogKind::Folder || !response.multiple {
                    return Err(FileDialogError(format!("expected {:?} dialog, received multi-folder Folder", response.kind)));
                }
                let _ = options;
                Ok(responses.pop_front().unwrap().paths)
            }
            #[cfg(feature = "native-file-dialog")]
            Backend::Native => native_folders(options).await,
        }
    }
    /// Show an Open dialog that returns a platform-neutral [`FileHandle`], or `Ok(None)` when
    /// cancelled.
    pub async fn pick_file(&self, options: FileDialogOptions) -> FileHandleResult {
        self.show_handles(FileDialogKind::Open, false, options)
            .await
            .map(|list| list.and_then(|v| v.into_iter().next()))
    }
    /// Show a multi-select Open dialog that returns platform-neutral [`FileHandle`]s, or
    /// `Ok(None)` when cancelled.
    pub async fn pick_files(&self, options: FileDialogOptions) -> FileHandlesResult {
        self.show_handles(FileDialogKind::Open, true, options).await
    }
    /// Show a Save dialog that returns a writable [`FileHandle`], or `Ok(None)` when cancelled.
    pub async fn pick_save_file(&self, options: FileDialogOptions) -> FileHandleResult {
        self.show_handles(FileDialogKind::Save, false, options)
            .await
            .map(|list| list.and_then(|v| v.into_iter().next()))
    }
    async fn show_handles(&self, kind: FileDialogKind, multiple: bool, options: FileDialogOptions) -> FileHandlesResult {
        match &self.0 {
            Backend::Scripted(responses) => {
                let mut responses = crate::sync::lock_unpoisoned(responses);
                let response = responses.front().ok_or_else(|| FileDialogError("file dialog fixture exhausted".into()))?;
                if response.multiple != multiple || response.kind != kind {
                    return Err(FileDialogError(format!(
                        "expected {}{:?} dialog, received {}{kind:?}",
                        if response.multiple { "multi-file " } else { "" },
                        response.kind,
                        if multiple { "multi-file " } else { "" },
                    )));
                }
                let _ = options;
                let entry = responses.pop_front().unwrap();
                if let Some(handles) = entry.handles {
                    Ok(Some(handles))
                } else {
                    Ok(entry.paths.map(|list| list.into_iter().map(FileHandle::from_path).collect()))
                }
            }
            #[cfg(feature = "native-file-dialog")]
            Backend::Native => {
                if multiple && kind == FileDialogKind::Open {
                    native_files(options).await.map(|o| o.map(|v| v.into_iter().map(FileHandle::from_path).collect()))
                } else {
                    native(kind, options).await.map(|o| o.map(|p| vec![FileHandle::from_path(p)]))
                }
            }
        }
    }
    async fn show_single(&self, kind: FileDialogKind, options: FileDialogOptions) -> FileDialogResult {
        match &self.0 {
            Backend::Scripted(responses) => {
                let mut responses = crate::sync::lock_unpoisoned(responses);
                let response = responses.front().ok_or_else(|| FileDialogError("file dialog fixture exhausted".into()))?;
                if response.multiple {
                    return Err(FileDialogError(format!("expected multi-file {:?} dialog, received {kind:?}", response.kind)));
                }
                if response.kind != kind {
                    return Err(FileDialogError(format!("expected {:?} dialog, received {kind:?}", response.kind)));
                }
                let _ = options;
                Ok(responses.pop_front().unwrap().paths.and_then(|v| v.into_iter().next()))
            }
            #[cfg(feature = "native-file-dialog")]
            Backend::Native => native(kind, options).await,
        }
    }
}

#[cfg(all(feature = "native-file-dialog", not(any(target_os = "linux", target_os = "macos", target_os = "windows"))))]
async fn native(_: FileDialogKind, _: FileDialogOptions) -> FileDialogResult {
    Err(FileDialogError("native file dialogs aren't supported on this platform".into()))
}
#[cfg(all(feature = "native-file-dialog", not(any(target_os = "linux", target_os = "macos", target_os = "windows"))))]
async fn native_files(_: FileDialogOptions) -> FileDialogFilesResult {
    Err(FileDialogError("native file dialogs aren't supported on this platform".into()))
}
#[cfg(all(feature = "native-file-dialog", not(any(target_os = "linux", target_os = "macos", target_os = "windows"))))]
async fn native_folders(_: FileDialogOptions) -> FileDialogFilesResult {
    Err(FileDialogError("native file dialogs aren't supported on this platform".into()))
}
#[cfg(all(feature = "native-file-dialog", not(any(target_os = "linux", target_os = "macos", target_os = "windows"))))]
async fn native_save(_: FileDialogOptions) -> SaveFileDialogResult {
    Err(FileDialogError("native file dialogs aren't supported on this platform".into()))
}
#[cfg(all(feature = "native-file-dialog", not(any(target_os = "linux", target_os = "macos", target_os = "windows"))))]
async fn native_choice(_: FileDialogKind, _: bool, _: FileDialogOptions) -> FileDialogChoiceResult {
    Err(FileDialogError("native file dialogs aren't supported on this platform".into()))
}



pub(crate) type AnswerFn = Box<dyn FnOnce(crate::states::States<'_>, DialogOutcome, &mut Tx)>;

pub(crate) struct Request {
    pub kind: FileDialogKind,
    pub multiple: bool,
    pub handles: bool,
    pub options: FileDialogOptions,
    pub photos: Option<PhotoPickerOptions>,
    pub on_answer: AnswerFn,
}

/// A `Tx`'s dialog request. `Tx` is `Clone`; clones share the request and the runtime takes it once.
#[derive(Clone)]
pub(crate) struct Call(Rc<RefCell<Option<Request>>>);

impl Call {
    pub(crate) fn take(&self) -> Option<Request> { self.0.borrow_mut().take() }
}

impl std::fmt::Debug for Call {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let request = self.0.borrow();
        f.debug_tuple("FileDialogCall").field(&request.as_ref().map(|r| (r.kind, r.multiple, &r.options, &r.photos))).finish()
    }
}

/// The runtime's dialog, from the request until its answer is queued.
pub(crate) struct Pending {
    pub id: u64,
    pub kind: FileDialogKind,
    pub multiple: bool,
    pub handles: bool,
    pub options: FileDialogOptions,
    pub photos: Option<PhotoPickerOptions>,
}

/// The runtime's one file dialog. Its answer carries its `id`, so an answer to a dialog that
/// has since closed changes nothing (OpenCode Desktop's
/// `packages/desktop/src/main/files/attachment-picker-machine.ts` fences picks the same way).
#[derive(Default)]
pub(crate) enum DialogState {
    /// None asked for, or the last one's answer is queued.
    #[default]
    Closed,
    /// Asked for; a host shows it next.
    Requested(Pending),
    /// A host has it on screen.
    Showing(Pending),
}

impl DialogState {
    pub(crate) fn pending(&self) -> Option<&Pending> {
        match self {
            DialogState::Closed => None,
            DialogState::Requested(p) | DialogState::Showing(p) => Some(p),
        }
    }

    pub(crate) fn is_open(&self) -> bool { !matches!(self, DialogState::Closed) }

    /// The host takes a requested dialog to show; nothing while one shows.
    pub(crate) fn show(&mut self) -> Option<&Pending> {
        let DialogState::Requested(_) = self else { return None };
        let DialogState::Requested(p) = std::mem::take(self) else { unreachable!() };
        *self = DialogState::Showing(p);
        self.pending()
    }

    /// Dialog `id` was answered: it closes, if it's the one open.
    pub(crate) fn answered(&mut self, id: u64) {
        if self.pending().is_some_and(|p| p.id == id) { *self = DialogState::Closed; }
    }

    /// Closes whatever is open, for its `None` answer.
    pub(crate) fn take(&mut self) -> Option<Pending> {
        match std::mem::take(self) {
            DialogState::Closed => None,
            DialogState::Requested(p) | DialogState::Showing(p) => Some(p),
        }
    }
}

impl Pending {
    #[cfg(any(feature = "json", target_arch = "wasm32", test))]
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    pub(crate) fn to_json(&self) -> serde_json::Value {
        if let Some(photos) = &self.photos { return photos.to_json(); }
        let o = &self.options;
        let filters: Vec<_> = o.filters.iter().map(|(name, ext)| serde_json::json!({ "name": name, "extensions": ext })).collect();
        let mut v = serde_json::json!({ "kind": self.kind.name(), "title": o.title, "filters": filters });
        if self.multiple { v["multiple"] = true.into(); }
        if self.handles { v["handles"] = true.into(); }
        if let Some(dir) = &o.directory { v["directory"] = dir.display().to_string().into(); }
        if let Some(name) = &o.file_name { v["fileName"] = name.clone().into(); }
        if !o.add_to_recent { v["addToRecent"] = false.into(); }
        if o.allow_directories { v["allowDirectories"] = true.into(); }
        if let Some(label) = &o.filter_label { v["filterLabel"] = label.clone().into(); }
        if let Some(label) = &o.confirm_label { v["confirmLabel"] = label.clone().into(); }
        if let Some(label) = &o.name_field_label { v["nameFieldLabel"] = label.clone().into(); }
        if let Some(msg) = &o.message { v["message"] = msg.clone().into(); }
        let usable = choice::usable_checkboxes(&o.checkboxes);
        if !usable.is_empty() {
            let cbs: Vec<_> = usable.into_iter().map(|cb| serde_json::json!({ "id": cb.id, "label": cb.label, "checked": cb.checked })).collect();
            v["checkboxes"] = cbs.into();
        }
        v
    }
}

#[cfg(test)]
mod tests;
#[cfg(test)]
mod scripted_tests;
