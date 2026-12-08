//! Inject native dialogs in the shell, scripted responses in headless fixtures.
//! Native futures use rfd and AppKit `NSOpenPanel` on macOS, Win32 `IFileDialog` on Windows,
//! and the XDG desktop portal's FileChooser over zbus on Linux.
//!
//! A handler can also ask with [`Tx::open_file`], [`Tx::open_files`], [`Tx::save_file`] or
//! [`Tx::open_folder`]: the window shows the dialog once the handler's frame is done, and the
//! answer runs the callback as an action on a later frame. Headless runs keep the dialog open in
//! `--tree` (`fileDialog`) until a script's `{"type": "file-dialog", "path": …}`,
//! `{"type": "file-dialog", "paths": […]}` or `{"type": "file-dialog-cancel"}` answers it.
use std::cell::RefCell;
use std::collections::VecDeque;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::{Arc, Mutex};

use crate::Tx;

#[cfg(not(target_arch = "wasm32"))]
pub(crate) mod filter;
mod handle;
#[cfg(test)]
mod handle_tests;
mod photos;
#[cfg(test)]
mod photos_tests;
pub use handle::{FileHandle, FileHandleProvider};
pub use photos::{PhotoFilter, PhotoPickerError, PhotoPickerOptions, PhotoPickerResult, PhotoRepresentation};
#[cfg(target_arch = "wasm32")]
pub(crate) fn claim_web_picked_file(id: u32) -> bool {
    handle::js::claim_picked_file(id)
}

#[cfg(all(feature = "native-file-dialog", target_os = "linux"))]
mod portal;
#[cfg(all(not(target_arch = "wasm32"), any(all(feature = "native-file-dialog", target_os = "linux"), test)))]
mod portal_format;
#[cfg(all(feature = "native-file-dialog", target_os = "linux"))]
pub(crate) use portal::{window_focus, window_hidden};
#[cfg(all(feature = "native-file-dialog", target_os = "linux"))]
use portal::{
    show as native, show_files as native_files, show_outcome as portal_show_outcome,
    show_save as native_save,
};

#[cfg(all(not(target_arch = "wasm32"), any(all(feature = "native-file-dialog", target_os = "macos"), test)))]
mod macos;
#[cfg(all(feature = "native-file-dialog", target_os = "macos"))]
use macos::{
    show as native, show_files as native_files, show_outcome as macos_show_outcome,
    show_save as native_save,
};

#[cfg(any(all(feature = "native-file-dialog", target_os = "windows"), all(test, target_os = "windows")))]
mod windows;
#[cfg(all(feature = "native-file-dialog", target_os = "windows"))]
use windows::{
    show as native, show_files as native_files, show_outcome as windows_show_outcome,
    show_save as native_save,
};

#[cfg(not(target_arch = "wasm32"))]
mod presenter;
#[cfg(not(target_arch = "wasm32"))]
pub(crate) use presenter::Presenter;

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
}
impl Default for FileDialogOptions {
    fn default() -> Self {
        Self {
            title: String::new(),
            directory: None,
            file_name: None,
            filters: Vec::new(),
            add_to_recent: true,
            allow_directories: false,
            filter_label: None,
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
    /// (use [`Tx::open_folder`] for a folder-only dialog), and on Save / Folder dialogs.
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
}

/// Which dialog: Open picks an existing file, Save names a file to write, Folder picks an
/// existing folder (its options' filters and file name don't apply).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FileDialogKind { Open, Save, Folder }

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
    pub fn native() -> Self { Self(Backend::Native) }
    pub fn scripted(responses: impl IntoIterator<Item = ScriptedFileDialog>) -> Self {
        let entries = responses.into_iter().map(|r| ScriptedEntry {
            kind: r.kind,
            multiple: false,
            paths: r.path.map(|p| vec![p]),
            handles: None,
            filter_index: None,
        }).collect();
        Self(Backend::Scripted(Arc::new(Mutex::new(entries))))
    }
    /// Headless fixture for handle-based dialogs ([`FileDialogs::pick_file`],
    /// [`FileDialogs::pick_files`], [`FileDialogs::pick_save_file`]). Each entry carries the
    /// expected dialog kind, whether it expects multi-select, and the handles to return (or
    /// `None` for cancellation).
    pub fn scripted_handles(responses: impl IntoIterator<Item = (FileDialogKind, bool, Option<Vec<FileHandle>>)>) -> Self {
        let entries = responses.into_iter().map(|(kind, multiple, handles)| ScriptedEntry {
            kind,
            multiple,
            paths: None,
            handles,
            filter_index: None,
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
            kind: FileDialogKind::Open,
            multiple: true,
            paths,
            handles: None,
            filter_index: None,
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
                kind: FileDialogKind::Save,
                multiple: false,
                paths,
                handles: None,
                filter_index,
            }
        }).collect();
        Self(Backend::Scripted(Arc::new(Mutex::new(entries))))
    }
    pub async fn open(&self, options: FileDialogOptions) -> FileDialogResult {
        self.show(FileDialogKind::Open, options).await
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
        self.show(FileDialogKind::Save, options).await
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
                Ok(entry.paths.and_then(|mut v| {
                    if v.is_empty() {
                        None
                    } else {
                        Some(SaveFileChoice { path: v.remove(0), filter_index })
                    }
                }))
            }
            #[cfg(feature = "native-file-dialog")]
            Backend::Native => native_save(options).await,
        }
    }
    pub async fn open_folder(&self, options: FileDialogOptions) -> FileDialogResult {
        self.show(FileDialogKind::Folder, options).await
    }
    /// Show an Open dialog that returns a platform-neutral [`FileHandle`], or `Ok(None)` when
    /// cancelled.
    pub async fn pick_file(&self, options: FileDialogOptions) -> FileHandleResult {
        self.show_handles(FileDialogKind::Open, false, options)
            .await
            .map(|list| list.and_then(|mut v| if v.is_empty() { None } else { Some(v.remove(0)) }))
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
            .map(|list| list.and_then(|mut v| if v.is_empty() { None } else { Some(v.remove(0)) }))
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
    async fn show(&self, kind: FileDialogKind, options: FileDialogOptions) -> FileDialogResult {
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
                Ok(responses.pop_front().unwrap().paths.and_then(|mut v| if v.is_empty() { None } else { Some(v.remove(0)) }))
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
async fn native_save(_: FileDialogOptions) -> SaveFileDialogResult {
    Err(FileDialogError("native file dialogs aren't supported on this platform".into()))
}

/// What a [`Tx::open_file`], [`Tx::save_file`] or [`Tx::open_folder`] callback gets: the chosen path, `Ok(None)`
/// when the user cancels, or why no dialog could show.
pub type FileDialogResult = Result<Option<PathBuf>, FileDialogError>;

/// Outcome chosen by the user in a Save dialog ([`Tx::save_file_with_filter`] or
/// [`FileDialogs::save_with_filter`]): the destination path and the zero-based index into
/// [`FileDialogOptions::filters`] when reported by the platform or headless resolver.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SaveFileChoice {
    /// Destination path chosen in the Save dialog.
    pub path: PathBuf,
    /// Zero-based index into [`FileDialogOptions::filters`] selected by the user, or `None` when
    /// no filter was configured, the platform could not report a matching filter, or a headless
    /// fixture omitted it.
    pub filter_index: Option<usize>,
}

/// What a [`Tx::save_file_with_filter`] or [`FileDialogs::save_with_filter`] call delivers: the
/// chosen [`SaveFileChoice`], `Ok(None)` when the user cancels, or why no dialog could show.
pub type SaveFileDialogResult = Result<Option<SaveFileChoice>, FileDialogError>;

/// What a [`Tx::open_files`] or [`FileDialogs::open_files`] call returns: the chosen paths,
/// `Ok(None)` when the user cancels, or why no dialog could show.
///
/// ```
/// # use std::path::PathBuf;
/// # use rune::FileDialogFilesResult;
/// let picked: FileDialogFilesResult = Ok(Some(vec![PathBuf::from("a.csv"), PathBuf::from("b.csv")]));
/// assert_eq!(picked.unwrap().unwrap().len(), 2);
/// ```
pub type FileDialogFilesResult = Result<Option<Vec<PathBuf>>, FileDialogError>;

/// What a [`Tx::pick_file`], [`Tx::pick_save_file`], [`FileDialogs::pick_file`] or
/// [`FileDialogs::pick_save_file`] call delivers: the chosen handle, `Ok(None)` when the user
/// cancels, or why no dialog could show.
pub type FileHandleResult = Result<Option<FileHandle>, FileDialogError>;

/// What a [`Tx::pick_files`] or [`FileDialogs::pick_files`] call delivers: the chosen handles,
/// `Ok(None)` when the user cancels, or why no dialog could show.
pub type FileHandlesResult = Result<Option<Vec<FileHandle>>, FileDialogError>;

/// Internal dialog answer carried from a host or headless resolver to the pending callback.
#[derive(Clone, Debug)]
pub(crate) enum DialogAnswer {
    Single(Option<PathBuf>),
    Saved(Option<SaveFileChoice>),
    Many(Option<Vec<PathBuf>>),
    Handles(Option<Vec<FileHandle>>),
    Unsupported,
}

impl DialogAnswer {
    pub(crate) fn into_single(self) -> Option<PathBuf> {
        match self {
            Self::Single(path) => path,
            Self::Saved(choice) => choice.map(|c| c.path),
            Self::Many(paths) => paths.and_then(|mut list| if list.is_empty() { None } else { Some(list.remove(0)) }),
            Self::Handles(handles) => handles.and_then(|list| list.into_iter().find_map(|h| h.path().map(std::path::Path::to_path_buf))),
            Self::Unsupported => None,
        }
    }

    pub(crate) fn into_save_choice(self) -> Option<SaveFileChoice> {
        match self {
            Self::Saved(choice) => choice,
            other => other.into_single().map(|path| SaveFileChoice { path, filter_index: None }),
        }
    }

    pub(crate) fn into_many(self) -> Option<Vec<PathBuf>> {
        match self {
            Self::Single(path) => path.map(|p| vec![p]),
            Self::Saved(choice) => choice.map(|c| vec![c.path]),
            Self::Many(paths) => paths,
            Self::Handles(handles) => handles.map(|list| list.into_iter().filter_map(|h| h.path().map(std::path::Path::to_path_buf)).collect()),
            Self::Unsupported => None,
        }
    }

    pub(crate) fn into_handle(self) -> Option<FileHandle> {
        match self {
            Self::Single(path) => path.map(FileHandle::from_path),
            Self::Saved(choice) => choice.map(|c| FileHandle::from_path(c.path)),
            Self::Many(paths) => paths.and_then(|mut list| if list.is_empty() { None } else { Some(FileHandle::from_path(list.remove(0))) }),
            Self::Handles(handles) => handles.and_then(|mut list| if list.is_empty() { None } else { Some(list.remove(0)) }),
            Self::Unsupported => None,
        }
    }

    pub(crate) fn into_handles(self) -> Option<Vec<FileHandle>> {
        match self {
            Self::Single(path) => path.map(|p| vec![FileHandle::from_path(p)]),
            Self::Saved(choice) => choice.map(|c| vec![FileHandle::from_path(c.path)]),
            Self::Many(paths) => paths.map(|list| list.into_iter().map(FileHandle::from_path).collect()),
            Self::Handles(handles) => handles,
            Self::Unsupported => None,
        }
    }

    pub(crate) fn is_some(&self) -> bool {
        match self {
            Self::Single(path) => path.is_some(),
            Self::Saved(choice) => choice.is_some(),
            Self::Many(paths) => paths.is_some(),
            Self::Handles(handles) => handles.is_some(),
            Self::Unsupported => false,
        }
    }
}

pub(crate) type DialogOutcome = Result<DialogAnswer, FileDialogError>;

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
        v
    }
}

impl Tx {
    /// Show an Open dialog once this handler's frame is done. `on_answer` runs, as an action on
    /// a later frame, with the chosen file, `Ok(None)` when the user cancels (or the window
    /// hides or closes), or an error when no dialog could show: a second dialog asked for while
    /// one is open, a window that stays hidden, an overlay, the web, or a build without the
    /// `native-file-dialog` feature. Asked for in the same turn that shows a hidden window, it
    /// shows with the window. The window keeps drawing and handling events while the dialog is
    /// up: it's a sheet on macOS, owned by the window on Windows, and the desktop portal's
    /// chooser on Linux.
    ///
    /// ```
    /// # use std::path::PathBuf;
    /// # use rune::{FileDialogOptions, Tx, el};
    /// # struct App { error: Option<String> }
    /// # impl App { fn import(&mut self, _: PathBuf) {} }
    /// # let _ = el()
    /// .on_press_tx(|_: &mut App, tx: &mut Tx| {
    ///     let options = FileDialogOptions { title: "Import".into(), ..Default::default() }.filter("Export", &["json"]);
    ///     tx.open_file(options, |s: &mut App, result, _| match result {
    ///         Ok(Some(path)) => s.import(path),
    ///         Ok(None) => {}
    ///         Err(e) => s.error = Some(e.to_string()),
    ///     });
    /// })
    /// # ;
    /// ```
    pub fn open_file<S: 'static>(&mut self, options: FileDialogOptions, on_answer: impl FnOnce(&mut S, FileDialogResult, &mut Tx) + 'static) {
        self.file_dialog(FileDialogKind::Open, options, on_answer);
    }

    /// [`Tx::open_file`] with multiple selection enabled: the user can pick several files at
    /// once. `on_answer` receives `Ok(Some(paths))` with every chosen file, `Ok(None)` on
    /// cancellation (or when the window hides or closes), or an error when no dialog could show.
    /// In headless `--tree` output `fileDialog` includes `"multiple": true`, and scripts answer
    /// it with `{"type": "file-dialog", "paths": [...]}` or `{"type": "file-dialog-cancel"}`.
    ///
    /// ```
    /// # use std::path::PathBuf;
    /// # use rune::{FileDialogOptions, Tx, el};
    /// # struct App { error: Option<String> }
    /// # impl App { fn import_all(&mut self, _: Vec<PathBuf>) {} }
    /// # let _ = el()
    /// .on_press_tx(|_: &mut App, tx: &mut Tx| {
    ///     let options = FileDialogOptions { title: "Import".into(), ..Default::default() }.filter("CSV", &["csv"]);
    ///     tx.open_files(options, |s: &mut App, result, _| match result {
    ///         Ok(Some(paths)) => s.import_all(paths),
    ///         Ok(None) => {}
    ///         Err(e) => s.error = Some(e.to_string()),
    ///     });
    /// })
    /// # ;
    /// ```
    pub fn open_files<S: 'static>(&mut self, options: FileDialogOptions, on_answer: impl FnOnce(&mut S, FileDialogFilesResult, &mut Tx) + 'static) {
        let on_answer: AnswerFn = Box::new(move |s, result, tx| {
            // None once the playground has dropped the stage that asked.
            if let Some(s) = s.cast::<S>() { on_answer(s, result.map(DialogAnswer::into_many), tx); }
        });
        self.cold_mut().file_dialogs.push(Call(Rc::new(RefCell::new(Some(Request {
            kind: FileDialogKind::Open,
            multiple: true,
            handles: false,
            options,
            photos: None,
            on_answer,
        })))));
    }

    /// [`Tx::open_file`] for a Save dialog: the path to write, which may not exist yet.
    pub fn save_file<S: 'static>(&mut self, options: FileDialogOptions, on_answer: impl FnOnce(&mut S, FileDialogResult, &mut Tx) + 'static) {
        self.file_dialog(FileDialogKind::Save, options, on_answer);
    }

    /// [`Tx::save_file`] variant that also delivers the zero-based index of the filter the user
    /// selected from [`FileDialogOptions::filters`] via [`SaveFileChoice`], when reported by the
    /// platform or headless resolver ([`crate::Runtime::resolve_save_file_dialog`]).
    pub fn save_file_with_filter<S: 'static>(&mut self, options: FileDialogOptions, on_answer: impl FnOnce(&mut S, SaveFileDialogResult, &mut Tx) + 'static) {
        let on_answer: AnswerFn = Box::new(move |s, result, tx| {
            // None once the playground has dropped the stage that asked.
            if let Some(s) = s.cast::<S>() { on_answer(s, result.map(DialogAnswer::into_save_choice), tx); }
        });
        self.cold_mut().file_dialogs.push(Call(Rc::new(RefCell::new(Some(Request {
            kind: FileDialogKind::Save,
            multiple: false,
            handles: false,
            options,
            photos: None,
            on_answer,
        })))));
    }

    /// State-independent Save dialog for Rune's built-in image context menu.
    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) fn save_file_any(&mut self, options: FileDialogOptions, on_answer: impl FnOnce(FileDialogResult, &mut Tx) + 'static) {
        let on_answer: AnswerFn = Box::new(move |_, result, tx| on_answer(result.map(DialogAnswer::into_single), tx));
        self.cold_mut().file_dialogs.push(Call(Rc::new(RefCell::new(Some(Request {
            kind: FileDialogKind::Save,
            multiple: false,
            handles: false,
            options,
            photos: None,
            on_answer,
        })))));
    }

    /// [`Tx::open_file`] for a folder: an Open dialog that picks an existing folder, as an app
    /// opening a project or choosing where exports go. `options`' title and directory apply;
    /// its filters and file name don't. A script answers it as it does a file dialog.
    pub fn open_folder<S: 'static>(&mut self, options: FileDialogOptions, on_answer: impl FnOnce(&mut S, FileDialogResult, &mut Tx) + 'static) {
        self.file_dialog(FileDialogKind::Folder, options, on_answer);
    }

    /// Show an Open dialog that delivers a platform-neutral [`FileHandle`] instead of a
    /// `PathBuf`, so the same code works on desktop hosts, web (`<input type="file">`), and
    /// document-provider platforms such as Android SAF without copying into app cache.
    pub fn pick_file<S: 'static>(&mut self, options: FileDialogOptions, on_answer: impl FnOnce(&mut S, FileHandleResult, &mut Tx) + 'static) {
        self.file_handle_dialog(FileDialogKind::Open, options, on_answer);
    }

    /// [`Tx::pick_file`] with multiple selection enabled: `on_answer` receives
    /// `Ok(Some(handles))` with every chosen file, `Ok(None)` on cancellation, or an error.
    pub fn pick_files<S: 'static>(&mut self, options: FileDialogOptions, on_answer: impl FnOnce(&mut S, FileHandlesResult, &mut Tx) + 'static) {
        let on_answer: AnswerFn = Box::new(move |s, result, tx| {
            if let Some(s) = s.cast::<S>() { on_answer(s, result.map(DialogAnswer::into_handles), tx); }
        });
        self.cold_mut().file_dialogs.push(Call(Rc::new(RefCell::new(Some(Request {
            kind: FileDialogKind::Open,
            multiple: true,
            handles: true,
            options,
            photos: None,
            on_answer,
        })))));
    }

    /// [`Tx::pick_file`] for a Save dialog: delivers a writable [`FileHandle`] whose writer
    /// replaces the file's contents.
    pub fn pick_save_file<S: 'static>(&mut self, options: FileDialogOptions, on_answer: impl FnOnce(&mut S, FileHandleResult, &mut Tx) + 'static) {
        self.file_handle_dialog(FileDialogKind::Save, options, on_answer);
    }

    fn file_handle_dialog<S: 'static>(&mut self, kind: FileDialogKind, options: FileDialogOptions, on_answer: impl FnOnce(&mut S, FileHandleResult, &mut Tx) + 'static) {
        let on_answer: AnswerFn = Box::new(move |s, result, tx| {
            if let Some(s) = s.cast::<S>() { on_answer(s, result.map(DialogAnswer::into_handle), tx); }
        });
        self.cold_mut().file_dialogs.push(Call(Rc::new(RefCell::new(Some(Request {
            kind,
            multiple: false,
            handles: true,
            options,
            photos: None,
            on_answer,
        })))));
    }

    fn file_dialog<S: 'static>(&mut self, kind: FileDialogKind, options: FileDialogOptions, on_answer: impl FnOnce(&mut S, FileDialogResult, &mut Tx) + 'static) {
        let on_answer: AnswerFn = Box::new(move |s, result, tx| {
            // None once the playground has dropped the stage that asked.
            if let Some(s) = s.cast::<S>() { on_answer(s, result.map(DialogAnswer::into_single), tx); }
        });
        self.cold_mut().file_dialogs.push(Call(Rc::new(RefCell::new(Some(Request {
            kind,
            multiple: false,
            handles: false,
            options,
            photos: None,
            on_answer,
        })))));
    }
}

#[cfg(test)]
mod tests;

#[cfg(test)]
#[test]
fn scripted_file_dialogs_tolerate_poisoned_responses_mutex() {
    use std::pin::pin;
    use std::task::{Context, Poll};

    fn poll_ready<T>(fut: impl std::future::Future<Output = T>) -> T {
        let mut fut = pin!(fut);
        let mut cx = Context::from_waker(std::task::Waker::noop());
        match fut.as_mut().poll(&mut cx) {
            Poll::Ready(val) => val,
            Poll::Pending => panic!("scripted file dialog must resolve immediately"),
        }
    }

    fn scripted_mutex(dialogs: &FileDialogs) -> &Mutex<VecDeque<ScriptedEntry>> {
        match &dialogs.0 {
            Backend::Scripted(m) => m,
            #[cfg(feature = "native-file-dialog")]
            Backend::Native => unreachable!(),
        }
    }

    let open_one = FileDialogs::scripted([ScriptedFileDialog {
        kind: FileDialogKind::Open,
        path: Some(PathBuf::from("alpha.txt")),
    }]);
    let m1 = scripted_mutex(&open_one);
    assert!(std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let _g = m1.lock().unwrap();
        panic!("poison open");
    })).is_err());
    assert!(m1.is_poisoned());
    assert_eq!(
        poll_ready(open_one.open(FileDialogOptions::default())),
        Ok(Some(PathBuf::from("alpha.txt")))
    );

    let open_many = FileDialogs::scripted_files([Some(vec![
        PathBuf::from("one.csv"),
        PathBuf::from("two.csv"),
    ])]);
    let m2 = scripted_mutex(&open_many);
    assert!(std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let _g = m2.lock().unwrap();
        panic!("poison open_files");
    })).is_err());
    assert!(m2.is_poisoned());
    assert_eq!(
        poll_ready(open_many.open_files(FileDialogOptions::default())),
        Ok(Some(vec![PathBuf::from("one.csv"), PathBuf::from("two.csv")]))
    );

    let pick = FileDialogs::scripted([ScriptedFileDialog {
        kind: FileDialogKind::Open,
        path: Some(PathBuf::from("beta.txt")),
    }]);
    let m3 = scripted_mutex(&pick);
    assert!(std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let _g = m3.lock().unwrap();
        panic!("poison show_handles");
    })).is_err());
    assert!(m3.is_poisoned());
    assert!(poll_ready(pick.pick_file(FileDialogOptions::default())).unwrap().is_some());

    let save_choice = SaveFileChoice { path: PathBuf::from("export.dxf"), filter_index: Some(1) };
    let save_dlg = FileDialogs::scripted_saves([Some(save_choice.clone())]);
    let m4 = scripted_mutex(&save_dlg);
    assert!(std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let _g = m4.lock().unwrap();
        panic!("poison save_with_filter");
    })).is_err());
    assert!(m4.is_poisoned());
    let save_opts = FileDialogOptions::new().filter("HRT", &["hrt"]).filter("DXF", &["dxf"]);
    assert_eq!(poll_ready(save_dlg.save_with_filter(save_opts)), Ok(Some(save_choice)));
}
