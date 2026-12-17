//! Inject native dialogs in the shell, scripted responses in headless fixtures.
//! Native futures use AppKit `NSOpenPanel` / `NSSavePanel` on macOS, Win32 `IFileDialog` on Windows,
//! and the XDG desktop portal's FileChooser over `rune-dbus` on Linux.
//!
//! A handler can also ask with [`Tx::open_file`](crate::Tx::open_file), [`Tx::open_files`](crate::Tx::open_files), [`Tx::save_file`](crate::Tx::save_file),
//! [`Tx::open_folder`](crate::Tx::open_folder) or [`Tx::open_folders`](crate::Tx::open_folders): the window shows the dialog once the handler's frame is done, and the
//! answer runs the callback as an action on a later frame. Headless runs keep the dialog open in
//! `--tree` (`fileDialog`) until a script's `{"type": "file-dialog", "path": …}`,
//! `{"type": "file-dialog", "paths": […]}` or `{"type": "file-dialog-cancel"}` answers it.
use std::collections::VecDeque;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

#[cfg(any(test, feature = "test-hooks"))]
#[allow(unused_imports)] use crate::Tx;

#[doc(hidden)] pub use rune_el::file_dialog::choice;
#[cfg(all(
    not(target_arch = "wasm32"),
    any(
        all(feature = "native-file-dialog", any(target_os = "linux", target_os = "macos", target_os = "windows")),
        target_os = "android",
        target_os = "ios",
        test, feature = "test-hooks",
    ),
))]
#[doc(hidden)] pub use rune_el::file_dialog::filter;
#[doc(hidden)] pub mod handle;
#[doc(hidden)] pub use rune_el::file_dialog::photos;
#[cfg(any(target_os = "android", target_os = "ios", all(any(test, feature = "test-hooks"), not(target_arch = "wasm32"))))]
#[doc(hidden)] pub use handle::read_file_range;
#[doc(hidden)] pub use choice::{DialogAnswer, DialogOutcome, default_checked_ids, normalize_checked_ids};
pub use choice::{
    FileDialogCheckbox, FileDialogChoice, FileDialogChoiceResult, FileDialogFilesResult,
    FileDialogRequest, FileDialogResult, FileHandleResult, FileHandlesResult, SaveFileChoice,
    SaveFileDialogResult,
};
pub use handle::{FileHandle, FileHandleProvider};
pub use photos::{PhotoFilter, PhotoPickerError, PhotoPickerOptions, PhotoPickerResult, PhotoRepresentation};
#[cfg(target_arch = "wasm32")]
#[doc(hidden)] pub fn claim_web_picked_file(id: u32) -> bool {
    handle::register_web_ops();
    handle::js::claim_picked_file(id)
}

#[cfg(all(feature = "native-file-dialog", target_os = "linux"))]
#[doc(hidden)] pub mod portal;
#[cfg(all(not(target_arch = "wasm32"), any(all(feature = "native-file-dialog", target_os = "linux"), all(feature = "desktop-shell", any(test, feature = "test-hooks")))))]
#[doc(hidden)] pub mod portal_format;
#[cfg(all(feature = "native-file-dialog", target_os = "linux"))]
#[doc(hidden)] pub use presenter::{window_focus, window_hidden};
#[cfg(all(feature = "native-file-dialog", target_os = "linux"))]
use portal::{
    show as native, show_choice as native_choice, show_files as native_files,
    show_folders as native_folders, show_outcome as portal_show_outcome, show_save as native_save,
    show_standalone_outcome as portal_show_standalone_outcome,
};

#[cfg(all(not(target_arch = "wasm32"), any(all(feature = "native-file-dialog", target_os = "macos"), all(feature = "desktop-shell", any(test, feature = "test-hooks")))))]
#[doc(hidden)] pub mod macos;
#[cfg(all(feature = "native-file-dialog", target_os = "macos"))]
use macos::{
    show as native, show_choice as native_choice, show_files as native_files,
    show_folders as native_folders, show_outcome as macos_show_outcome, show_save as native_save,
    show_standalone_outcome as macos_show_standalone_outcome,
};

#[cfg(any(all(feature = "native-file-dialog", target_os = "windows"), all(feature = "desktop-shell", any(test, feature = "test-hooks"), target_os = "windows")))]
#[doc(hidden)] pub mod windows;
#[cfg(all(feature = "native-file-dialog", target_os = "windows"))]
use windows::{
    show as native, show_choice as native_choice, show_files as native_files,
    show_folders as native_folders, show_outcome as windows_show_outcome, show_save as native_save,
};

#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
#[doc(hidden)] pub mod presenter;
#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
#[doc(hidden)] pub use presenter::Presenter;
#[cfg(all(any(test, feature = "test-hooks"), not(any(target_arch = "wasm32", target_os = "ios", target_os = "android"))))]
#[doc(hidden)] pub use presenter::file_dialog_hook_registered;

/// Expected request and its response. `None` is cancellation, not a missing fixture.
#[derive(Clone, Debug)]
pub struct ScriptedFileDialog {
    pub kind: FileDialogKind,
    pub path: Option<PathBuf>,
}

#[derive(Clone)]
#[doc(hidden)] pub struct ScriptedEntry {
    #[doc(hidden)] pub kind: FileDialogKind,
    #[doc(hidden)] pub multiple: bool,
    #[doc(hidden)] pub paths: Option<Vec<PathBuf>>,
    #[doc(hidden)] pub handles: Option<Vec<FileHandle>>,
    #[doc(hidden)] pub filter_index: Option<usize>,
    #[doc(hidden)] pub checked: Option<Vec<String>>,
}

#[derive(Clone)]
pub struct FileDialogs(#[doc(hidden)] pub Backend);
#[derive(Clone)]
#[doc(hidden)] pub enum Backend {
    #[cfg(feature = "native-file-dialog")]
    Native,
    Scripted(Arc<Mutex<VecDeque<ScriptedEntry>>>),
}
impl FileDialogs {
    /// Native dialogs are opt-in at the app's capability boundary. Headless apps inject
    /// `scripted` instead, so tests never depend on filesystem UI or a display server.
    /// Poll asynchronously: blocking the window's main thread (for example with
    /// `pollster::block_on`) deadlocks Cocoa's dialog presentation. On Linux, `open`,
    /// `open_files` and `save` return an error when the desktop has no XDG portal FileChooser.
    #[cfg(feature = "native-file-dialog")]
    pub fn native() -> Self {
        crate::el::used::mark_file_dialog();
        Self(Backend::Native)
    }
    pub fn scripted(responses: impl IntoIterator<Item = ScriptedFileDialog>) -> Self {
        crate::el::used::mark_file_dialog();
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
        crate::el::used::mark_file_dialog();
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
        crate::el::used::mark_file_dialog();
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
                    Some(FileDialogChoice::from_parts(paths, filter_index, checked))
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
    #[doc(hidden)] pub async fn show_handles(&self, kind: FileDialogKind, multiple: bool, options: FileDialogOptions) -> FileHandlesResult {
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
    #[doc(hidden)] pub async fn show_single(&self, kind: FileDialogKind, options: FileDialogOptions) -> FileDialogResult {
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
#[doc(hidden)] pub async fn native(_: FileDialogKind, _: FileDialogOptions) -> FileDialogResult {
    Err(FileDialogError("native file dialogs aren't supported on this platform".into()))
}
#[cfg(all(feature = "native-file-dialog", not(any(target_os = "linux", target_os = "macos", target_os = "windows"))))]
#[doc(hidden)] pub async fn native_files(_: FileDialogOptions) -> FileDialogFilesResult {
    Err(FileDialogError("native file dialogs aren't supported on this platform".into()))
}
#[cfg(all(feature = "native-file-dialog", not(any(target_os = "linux", target_os = "macos", target_os = "windows"))))]
#[doc(hidden)] pub async fn native_folders(_: FileDialogOptions) -> FileDialogFilesResult {
    Err(FileDialogError("native file dialogs aren't supported on this platform".into()))
}
#[cfg(all(feature = "native-file-dialog", not(any(target_os = "linux", target_os = "macos", target_os = "windows"))))]
#[doc(hidden)] pub async fn native_save(_: FileDialogOptions) -> SaveFileDialogResult {
    Err(FileDialogError("native file dialogs aren't supported on this platform".into()))
}
#[cfg(all(feature = "native-file-dialog", not(any(target_os = "linux", target_os = "macos", target_os = "windows"))))]
#[doc(hidden)] pub async fn native_choice(_: FileDialogKind, _: bool, _: FileDialogOptions) -> FileDialogChoiceResult {
    Err(FileDialogError("native file dialogs aren't supported on this platform".into()))
}


pub use rune_el::file_dialog::{FileDialogError, FileDialogKind, FileDialogOptions};
#[doc(hidden)] pub use rune_el::file_dialog::{AnswerFn, DialogState, Pending, Request};
