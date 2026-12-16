//! Structured file dialog requests, checkbox definitions, and choice outcomes for
//! [`Tx::show_file_dialog`](crate::Tx::show_file_dialog) and
//! [`FileDialogs::show`](crate::FileDialogs::show).

use std::path::PathBuf;

use super::{FileDialogError, FileDialogKind, FileDialogOptions};

/// An optional checkbox displayed inside a native file dialog (Open, Folder, or Save) whose final
/// checked state is returned in [`FileDialogChoice::checked`].
///
/// Honored natively on macOS (`NSButton` checkboxes in `NSOpenPanel` / `NSSavePanel`'s
/// `accessoryView`), Windows (`IFileDialogCustomize::AddCheckButton` / `GetCheckButtonState`),
/// and Linux's XDG desktop portal (`choices` boolean tuples on `OpenFile` / `SaveFile`).
/// Path-based dialogs ([`Tx::show_file_dialog`](crate::Tx::show_file_dialog),
/// [`FileDialogs::show`](crate::FileDialogs::show)) return `Err(`[`FileDialogError`]`)` on
/// platforms without local filesystem path pickers (web and Android, matching
/// [`Tx::open_file`](crate::Tx::open_file) / [`Tx::save_file`](crate::Tx::save_file), and
/// standalone [`FileDialogs::show`](crate::FileDialogs::show) outside desktop OSes); platforms
/// whose path picker has no checkbox UI (such as iOS or an XDG portal omitting `choices` in its
/// reply) report each checkbox's initial `checked` default.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FileDialogCheckbox {
    /// Stable caller-chosen identifier returned in [`FileDialogChoice::checked`] when checked.
    pub id: String,
    /// Visible checkbox label displayed in the native file dialog.
    pub label: String,
    /// Initial checked state when the dialog opens (and fallback value on platforms without
    /// native dialog checkboxes).
    pub checked: bool,
}

/// A file dialog request combining [`FileDialogKind`], single vs. multi-selection, and
/// [`FileDialogOptions`] for [`Tx::show_file_dialog`](crate::Tx::show_file_dialog) and
/// [`FileDialogs::show`](crate::FileDialogs::show).
#[non_exhaustive]
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FileDialogRequest {
    pub kind: FileDialogKind,
    pub multiple: bool,
    pub options: FileDialogOptions,
}

impl FileDialogRequest {
    /// Creates a single-file Open dialog request.
    pub fn open(options: FileDialogOptions) -> Self {
        Self { kind: FileDialogKind::Open, multiple: false, options }
    }

    /// Creates a multi-file Open dialog request.
    pub fn open_files(options: FileDialogOptions) -> Self {
        Self { kind: FileDialogKind::Open, multiple: true, options }
    }

    /// Creates a single-folder dialog request.
    pub fn open_folder(options: FileDialogOptions) -> Self {
        Self { kind: FileDialogKind::Folder, multiple: false, options }
    }

    /// Creates a multi-folder dialog request.
    pub fn open_folders(options: FileDialogOptions) -> Self {
        Self { kind: FileDialogKind::Folder, multiple: true, options }
    }

    /// Creates a Save dialog request.
    pub fn save(options: FileDialogOptions) -> Self {
        Self { kind: FileDialogKind::Save, multiple: false, options }
    }

    /// Enables or disables multi-selection on Open and Folder dialog requests.
    pub fn multiple(mut self, multiple: bool) -> Self {
        self.multiple = multiple;
        self
    }

    /// Appends a checkbox to this request's [`FileDialogOptions::checkboxes`].
    pub fn checkbox(
        mut self,
        id: impl Into<String>,
        label: impl Into<String>,
        checked: bool,
    ) -> Self {
        self.options = self.options.checkbox(id, label, checked);
        self
    }
}

/// Outcome chosen by the user in a file dialog opened via
/// [`Tx::show_file_dialog`](crate::Tx::show_file_dialog) or
/// [`FileDialogs::show`](crate::FileDialogs::show): chosen path(s), optional Save filter index,
/// and checked checkbox identifiers.
#[non_exhaustive]
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FileDialogChoice {
    /// Chosen path(s): one entry for single-file, single-folder, or Save dialogs; one or more for
    /// multi-selection dialogs.
    pub paths: Vec<PathBuf>,
    /// Zero-based index into [`FileDialogOptions::filters`] selected by the user in a Save
    /// dialog, or `None` for non-Save dialogs, dialogs without filters, or when unavailable.
    pub filter_index: Option<usize>,
    /// Identifiers of [`FileDialogOptions::checkboxes`] that were checked when the user confirmed
    /// the dialog.
    pub checked: Vec<String>,
}

impl FileDialogChoice {
    /// Creates a [`FileDialogChoice`] with the given `paths`, optional Save `filter_index`, and
    /// `checked` checkbox identifiers.
    pub fn new(
        paths: Vec<PathBuf>,
        filter_index: Option<usize>,
        checked: Vec<String>,
    ) -> Self {
        Self { paths, filter_index, checked }
    }

    /// Returns `true` if the checkbox with identifier `id` was checked when the user confirmed
    /// the dialog.
    pub fn is_checked(&self, id: &str) -> bool {
        self.checked.iter().any(|checked_id| checked_id == id)
    }
}

/// What a [`Tx::show_file_dialog`](crate::Tx::show_file_dialog) or
/// [`FileDialogs::show`](crate::FileDialogs::show) call delivers: the chosen
/// [`FileDialogChoice`], `Ok(None)` when the user cancels, or why no dialog could show.
pub type FileDialogChoiceResult = Result<Option<FileDialogChoice>, FileDialogError>;

/// Returns deduplicated checkboxes with non-blank, NUL-free `id` and `label` in declaration order.
#[doc(hidden)] pub fn usable_checkboxes(checkboxes: &[FileDialogCheckbox]) -> Vec<&FileDialogCheckbox> {
    let mut out: Vec<&FileDialogCheckbox> = Vec::with_capacity(checkboxes.len());
    for cb in checkboxes {
        if cb.id.trim().is_empty()
            || cb.id.contains('\0')
            || cb.label.trim().is_empty()
            || cb.label.contains('\0')
        {
            continue;
        }
        if out.iter().any(|existing| existing.id == cb.id) {
            continue;
        }
        out.push(cb);
    }
    out
}

/// Returns the IDs of usable checkboxes whose initial `checked` default is `true`, in declaration
/// order.
#[doc(hidden)] pub fn default_checked_ids(checkboxes: &[FileDialogCheckbox]) -> Vec<String> {
    usable_checkboxes(checkboxes)
        .into_iter()
        .filter(|cb| cb.checked)
        .map(|cb| cb.id.clone())
        .collect()
}

/// Normalizes a reported list of checked IDs against declared `checkboxes`, keeping only known,
/// usable IDs deduplicated in declaration order.
#[doc(hidden)] pub fn normalize_checked_ids(
    checkboxes: &[FileDialogCheckbox],
    checked: &[String],
) -> Vec<String> {
    usable_checkboxes(checkboxes)
        .into_iter()
        .filter(|cb| checked.iter().any(|id| id == &cb.id))
        .map(|cb| cb.id.clone())
        .collect()
}

/// What a [`Tx::open_file`](crate::Tx::open_file), [`Tx::save_file`](crate::Tx::save_file) or
/// [`Tx::open_folder`](crate::Tx::open_folder) callback gets: the chosen path, `Ok(None)` when
/// the user cancels, or why no dialog could show.
pub type FileDialogResult = Result<Option<PathBuf>, FileDialogError>;

/// Outcome chosen by the user in a Save dialog
/// ([`Tx::save_file_with_filter`](crate::Tx::save_file_with_filter) or
/// [`FileDialogs::save_with_filter`](crate::FileDialogs::save_with_filter)): the destination path
/// and the zero-based index into [`FileDialogOptions::filters`] when reported by the platform or
/// headless resolver.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SaveFileChoice {
    /// Destination path chosen in the Save dialog.
    pub path: PathBuf,
    /// Zero-based index into [`FileDialogOptions::filters`] selected by the user, or `None` when
    /// no filter was configured, the platform could not report a matching filter, or a headless
    /// fixture omitted it.
    pub filter_index: Option<usize>,
}

/// What a [`Tx::save_file_with_filter`](crate::Tx::save_file_with_filter) or
/// [`FileDialogs::save_with_filter`](crate::FileDialogs::save_with_filter) call delivers: the
/// chosen [`SaveFileChoice`], `Ok(None)` when the user cancels, or why no dialog could show.
pub type SaveFileDialogResult = Result<Option<SaveFileChoice>, FileDialogError>;

/// What a [`Tx::open_files`](crate::Tx::open_files), [`Tx::open_folders`](crate::Tx::open_folders),
/// [`FileDialogs::open_files`](crate::FileDialogs::open_files) or
/// [`FileDialogs::open_folders`](crate::FileDialogs::open_folders) call returns: the chosen paths,
/// `Ok(None)` when the user cancels, or why no dialog could show.
///
/// ```
/// # use std::path::PathBuf;
/// # use rune::FileDialogFilesResult;
/// let picked: FileDialogFilesResult = Ok(Some(vec![PathBuf::from("a.csv"), PathBuf::from("b.csv")]));
/// assert_eq!(picked.unwrap().unwrap().len(), 2);
/// ```
pub type FileDialogFilesResult = Result<Option<Vec<PathBuf>>, FileDialogError>;

/// What a [`Tx::pick_file`](crate::Tx::pick_file), [`Tx::pick_save_file`](crate::Tx::pick_save_file),
/// [`FileDialogs::pick_file`](crate::FileDialogs::pick_file) or
/// [`FileDialogs::pick_save_file`](crate::FileDialogs::pick_save_file) call delivers: the chosen
/// handle, `Ok(None)` when the user cancels, or why no dialog could show.
pub type FileHandleResult = Result<Option<super::FileHandle>, FileDialogError>;

/// What a [`Tx::pick_files`](crate::Tx::pick_files) or
/// [`FileDialogs::pick_files`](crate::FileDialogs::pick_files) call delivers: the chosen handles,
/// `Ok(None)` when the user cancels, or why no dialog could show.
pub type FileHandlesResult = Result<Option<Vec<super::FileHandle>>, FileDialogError>;

/// Internal dialog answer carried from a host or headless resolver to the pending callback.
#[derive(Clone, Debug)]
#[doc(hidden)] pub enum DialogAnswer {
    Single(Option<PathBuf>),
    Saved(Option<SaveFileChoice>),
    Many(Option<Vec<PathBuf>>),
    Handles(Option<Vec<super::FileHandle>>),
    Choice(Option<FileDialogChoice>),
    Unsupported,
}

impl DialogAnswer {
    #[doc(hidden)] pub fn into_single(self) -> Option<PathBuf> {
        match self {
            Self::Single(path) => path,
            Self::Saved(choice) => choice.map(|c| c.path),
            Self::Many(paths) => paths.and_then(|list| list.into_iter().next()),
            Self::Handles(handles) => handles.and_then(|list| list.into_iter().find_map(|h| h.path().map(std::path::Path::to_path_buf))),
            Self::Choice(choice) => choice.and_then(|c| c.paths.into_iter().next()),
            Self::Unsupported => None,
        }
    }

    #[doc(hidden)] pub fn into_save_choice(self) -> Option<SaveFileChoice> {
        match self {
            Self::Saved(choice) => choice,
            Self::Choice(choice) => choice.and_then(|c| c.paths.into_iter().next().map(|path| SaveFileChoice { path, filter_index: c.filter_index })),
            other => other.into_single().map(|path| SaveFileChoice { path, filter_index: None }),
        }
    }

    #[doc(hidden)] pub fn into_many(self) -> Option<Vec<PathBuf>> {
        match self {
            Self::Single(path) => path.map(|p| vec![p]),
            Self::Saved(choice) => choice.map(|c| vec![c.path]),
            Self::Many(paths) => paths,
            Self::Handles(handles) => handles.map(|list| list.into_iter().filter_map(|h| h.path().map(std::path::Path::to_path_buf)).collect()),
            Self::Choice(choice) => choice.map(|c| c.paths),
            Self::Unsupported => None,
        }
    }

    #[doc(hidden)] pub fn into_choice(self, multiple: bool, defaults: &[String]) -> Option<FileDialogChoice> {
        let mut choice = match self {
            Self::Choice(choice) => choice?,
            Self::Single(path) => FileDialogChoice { paths: vec![path?], filter_index: None, checked: defaults.to_vec() },
            Self::Saved(choice) => {
                let c = choice?;
                FileDialogChoice { paths: vec![c.path], filter_index: c.filter_index, checked: defaults.to_vec() }
            }
            Self::Many(paths) => FileDialogChoice { paths: paths?, filter_index: None, checked: defaults.to_vec() },
            Self::Handles(handles) => FileDialogChoice {
                paths: handles?.into_iter().filter_map(|h| h.path().map(std::path::Path::to_path_buf)).collect(),
                filter_index: None,
                checked: defaults.to_vec(),
            },
            Self::Unsupported => return None,
        };
        if !multiple {
            if choice.paths.is_empty() {
                return None;
            }
            choice.paths.truncate(1);
        }
        Some(choice)
    }

    #[doc(hidden)] pub fn into_handle(self) -> Option<super::FileHandle> {
        match self {
            Self::Single(path) => path.map(super::FileHandle::from_path),
            Self::Saved(choice) => choice.map(|c| super::FileHandle::from_path(c.path)),
            Self::Many(paths) => paths.and_then(|list| list.into_iter().next().map(super::FileHandle::from_path)),
            Self::Handles(handles) => handles.and_then(|list| list.into_iter().next()),
            Self::Choice(choice) => choice.and_then(|c| c.paths.into_iter().next().map(super::FileHandle::from_path)),
            Self::Unsupported => None,
        }
    }

    #[doc(hidden)] pub fn into_handles(self) -> Option<Vec<super::FileHandle>> {
        match self {
            Self::Single(path) => path.map(|p| vec![super::FileHandle::from_path(p)]),
            Self::Saved(choice) => choice.map(|c| vec![super::FileHandle::from_path(c.path)]),
            Self::Many(paths) => paths.map(|list| list.into_iter().map(super::FileHandle::from_path).collect()),
            Self::Handles(handles) => handles,
            Self::Choice(choice) => choice.map(|c| c.paths.into_iter().map(super::FileHandle::from_path).collect()),
            Self::Unsupported => None,
        }
    }

    #[doc(hidden)] pub fn is_some(&self) -> bool {
        match self {
            Self::Single(path) => path.is_some(),
            Self::Saved(choice) => choice.is_some(),
            Self::Many(paths) => paths.is_some(),
            Self::Handles(handles) => handles.is_some(),
            Self::Choice(choice) => choice.is_some(),
            Self::Unsupported => false,
        }
    }
}

#[doc(hidden)] pub type DialogOutcome = Result<DialogAnswer, FileDialogError>;
impl FileDialogChoice {
    #[doc(hidden)]
    pub fn from_parts(paths: Vec<PathBuf>, filter_index: Option<usize>, checked: Vec<String>) -> Self {
        Self { paths, filter_index, checked }
    }
}
