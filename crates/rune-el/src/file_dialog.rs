use std::cell::RefCell;
use std::path::PathBuf;
use std::rc::Rc;
use crate::Tx;
pub mod choice;
#[doc(hidden)] pub mod filter;
pub mod photos;
mod tx;
pub use choice::{FileDialogCheckbox, FileDialogChoice, FileDialogChoiceResult, FileDialogFilesResult, FileDialogRequest, FileDialogResult, FileHandleResult, FileHandlesResult, SaveFileChoice, SaveFileDialogResult};
#[doc(hidden)] pub use choice::{DialogAnswer, DialogOutcome, default_checked_ids, normalize_checked_ids};
pub use rune_transfer::file_handle::{FileHandle, FileHandleProvider};
pub use photos::{PhotoFilter, PhotoPickerError, PhotoPickerOptions, PhotoPickerResult, PhotoRepresentation};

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
        crate::el::used::mark_file_dialog();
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

#[cfg(any(feature = "json", target_arch = "wasm32", any(test, feature = "test-helpers")))]
#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
impl FileDialogKind {
    fn name(self) -> &'static str { match self { Self::Open => "open", Self::Save => "save", Self::Folder => "folder" } }
}


#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FileDialogError(pub String);
impl std::fmt::Display for FileDialogError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result { f.write_str(&self.0) }
}
impl std::error::Error for FileDialogError {}


#[doc(hidden)] pub type AnswerFn = Box<dyn FnOnce(crate::states::States<'_>, DialogOutcome, &mut Tx)>;

#[doc(hidden)] pub struct Request {
    pub kind: FileDialogKind,
    pub multiple: bool,
    pub handles: bool,
    pub options: FileDialogOptions,
    pub photos: Option<PhotoPickerOptions>,
    pub on_answer: AnswerFn,
}

/// A `Tx`'s dialog request. `Tx` is `Clone`; clones share the request and the runtime takes it once.
#[derive(Clone)]
#[doc(hidden)] pub struct Call(Rc<RefCell<Option<Request>>>);

impl Call {
    #[doc(hidden)] pub fn take(&self) -> Option<Request> { self.0.borrow_mut().take() }
}

impl std::fmt::Debug for Call {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let request = self.0.borrow();
        f.debug_tuple("FileDialogCall").field(&request.as_ref().map(|r| (r.kind, r.multiple, &r.options, &r.photos))).finish()
    }
}

/// The runtime's dialog, from the request until its answer is queued.
#[doc(hidden)] pub struct Pending {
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
#[doc(hidden)] pub enum DialogState {
    /// None asked for, or the last one's answer is queued.
    #[default]
    Closed,
    /// Asked for; a host shows it next.
    Requested(Pending),
    /// A host has it on screen.
    Showing(Pending),
}

impl DialogState {
    #[doc(hidden)] pub fn pending(&self) -> Option<&Pending> {
        match self {
            DialogState::Closed => None,
            DialogState::Requested(p) | DialogState::Showing(p) => Some(p),
        }
    }

    #[doc(hidden)] pub fn is_open(&self) -> bool { !matches!(self, DialogState::Closed) }

    /// The host takes a requested dialog to show; nothing while one shows.
    #[doc(hidden)] pub fn show(&mut self) -> Option<&Pending> {
        let DialogState::Requested(_) = self else { return None };
        let DialogState::Requested(p) = std::mem::take(self) else { unreachable!() };
        *self = DialogState::Showing(p);
        self.pending()
    }

    /// Dialog `id` was answered: it closes, if it's the one open.
    #[doc(hidden)] pub fn answered(&mut self, id: u64) {
        if self.pending().is_some_and(|p| p.id == id) { *self = DialogState::Closed; }
    }

    /// Closes whatever is open, for its `None` answer.
    #[doc(hidden)] pub fn take(&mut self) -> Option<Pending> {
        match std::mem::take(self) {
            DialogState::Closed => None,
            DialogState::Requested(p) | DialogState::Showing(p) => Some(p),
        }
    }
}

impl Pending {
    #[cfg(any(feature = "json", target_arch = "wasm32", any(test, feature = "test-helpers")))]
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    #[doc(hidden)] pub fn to_json(&self) -> serde_json::Value {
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
