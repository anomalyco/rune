//! The `Tx` file dialog requests: a handler asks, the window shows the dialog once the
//! handler's frame is done, and the answer runs the callback as an action on a later frame.

use crate::states::StateAccess;

use super::*;

impl Tx {
    /// Show an Open dialog once this handler's frame is done. `on_answer` runs, as an action on
    /// a later frame, with the chosen file, `Ok(None)` when the user cancels (or the window or
    /// overlay hides or closes), or an error when no dialog could show: a second dialog asked for
    /// while one is open, a window or overlay that stays hidden, or a build without the
    /// `native-file-dialog` feature. Asked for in the same turn that shows a hidden window or
    /// overlay, it shows with it. From a regular window it presents as a sheet on macOS, owned by
    /// the window on Windows, and parented to the focused window on Linux; from a desktop overlay
    /// it opens standalone without attaching to or revealing the main window.
    ///
    /// ```
    /// # use std::path::PathBuf;
    /// # use rune::{FileDialogOptions, Tx, el};
    /// # struct App { error: Option<String> }
    /// # impl App { fn import(&mut self, _: PathBuf) {} }
    /// # let _ = el()
    /// .on_press(|_: &mut App, tx: &mut Tx| {
    ///     let options = FileDialogOptions { title: "Import".into(), ..Default::default() }.filter("Export", &["json"]);
    ///     tx.open_file(options, |s: &mut App, result, _| match result {
    ///         Ok(Some(path)) => s.import(path),
    ///         Ok(None) => {}
    ///         Err(e) => s.error = Some(e.to_string()),
    ///     });
    /// })
    /// # ;
    /// ```
    #[inline] pub fn open_file<S: 'static>(&mut self, options: FileDialogOptions, on_answer: impl FnOnce(&mut S, FileDialogResult, &mut Tx) + 'static) {
        self.file_dialog(FileDialogKind::Open, options, on_answer);
    }

    /// [`Self::open_file`] delivering the active state via [`StateAccess`] so non-generic handlers
    /// can observe file dialog answers without naming `S`.
    ///
    /// Call [`StateAccess::cast`] inside `on_answer` to skip cleanly if a playground stage was
    /// dropped.
    #[inline] pub fn open_file_erased(&mut self, options: FileDialogOptions, on_answer: impl FnOnce(StateAccess<'_>, FileDialogResult, &mut Tx) + 'static) {
        self.file_dialog_erased(FileDialogKind::Open, options, on_answer);
    }

    /// Show a file dialog configured by [`FileDialogRequest`] (Open, Folder, or Save, single or
    /// multi-select, with optional checkboxes in [`FileDialogOptions::checkboxes`]). `on_answer`
    /// runs on a later frame with [`FileDialogChoice`] (chosen path(s), optional Save filter
    /// index, and checked checkbox IDs), `Ok(None)` when cancelled, or `Err(`[`FileDialogError`]`)`
    /// when no dialog could show.
    ///
    /// Native checkboxes are shown on macOS, Windows, and Linux (XDG desktop portal). Platforms
    /// without local filesystem path pickers (web and Android) refuse path-based dialogs with
    /// `Err(`[`FileDialogError`]`)`, matching [`Tx::open_file`] and [`Tx::save_file`]; hosts that
    /// present a path picker without custom checkbox UI (such as iOS or a portal omitting
    /// `choices`) report each checkbox's initial `checked` default.
    #[inline] pub fn show_file_dialog<S: 'static>(
        &mut self,
        request: FileDialogRequest,
        on_answer: impl FnOnce(&mut S, FileDialogChoiceResult, &mut Tx) + 'static,
    ) {
        let (kind, multiple, options, defaults) = prepare_choice_dialog(request);
        let answer: AnswerFn = Box::new(move |s, result, tx| {
            // None once the playground has dropped the stage that asked.
            if let Some(s) = s.cast::<S>() {
                on_answer(s, map_choice_outcome(result, multiple, &defaults), tx);
            }
        });
        self.push_file_dialog(kind, multiple, false, options, answer);
    }

    /// [`Self::show_file_dialog`] delivering the active state via [`StateAccess`] so non-generic
    /// handlers can observe file dialog choices without naming `S`.
    ///
    /// Call [`StateAccess::cast`] inside `on_answer` to skip cleanly if a playground stage was
    /// dropped.
    #[inline] pub fn show_file_dialog_erased(
        &mut self,
        request: FileDialogRequest,
        on_answer: impl FnOnce(StateAccess<'_>, FileDialogChoiceResult, &mut Tx) + 'static,
    ) {
        let (kind, multiple, options, defaults) = prepare_choice_dialog(request);
        let answer: AnswerFn = Box::new(move |s, result, tx| {
            on_answer(StateAccess::new(s), map_choice_outcome(result, multiple, &defaults), tx);
        });
        self.push_file_dialog(kind, multiple, false, options, answer);
    }

    #[inline(never)]
    fn push_file_dialog(
        &mut self,
        kind: FileDialogKind,
        multiple: bool,
        handles: bool,
        options: FileDialogOptions,
        on_answer: AnswerFn,
    ) {
        crate::el::used::mark_file_dialog();
        self.cold_mut().file_dialogs.push(Call(Rc::new(RefCell::new(Some(Request {
            kind,
            multiple,
            handles,
            options,
            photos: None,
            on_answer,
        })))));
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
    /// .on_press(|_: &mut App, tx: &mut Tx| {
    ///     let options = FileDialogOptions { title: "Import".into(), ..Default::default() }.filter("CSV", &["csv"]);
    ///     tx.open_files(options, |s: &mut App, result, _| match result {
    ///         Ok(Some(paths)) => s.import_all(paths),
    ///         Ok(None) => {}
    ///         Err(e) => s.error = Some(e.to_string()),
    ///     });
    /// })
    /// # ;
    /// ```
    #[inline] pub fn open_files<S: 'static>(
        &mut self, options: FileDialogOptions,
        on_answer: impl FnOnce(&mut S, FileDialogFilesResult, &mut Tx) + 'static,
    ) {
        self.file_files_dialog(FileDialogKind::Open, options, on_answer);
    }

    /// [`Self::open_files`] delivering the active state via [`StateAccess`] so non-generic
    /// handlers can observe file dialog answers without naming `S`.
    ///
    /// Call [`StateAccess::cast`] inside `on_answer` to skip cleanly if a playground stage was
    /// dropped.
    #[inline] pub fn open_files_erased(
        &mut self,
        options: FileDialogOptions,
        on_answer: impl FnOnce(StateAccess<'_>, FileDialogFilesResult, &mut Tx) + 'static,
    ) { self.file_files_dialog_erased(FileDialogKind::Open, options, on_answer); }

    /// [`Tx::open_file`] for a Save dialog: the path to write, which may not exist yet.
    #[inline] pub fn save_file<S: 'static>(&mut self, options: FileDialogOptions, on_answer: impl FnOnce(&mut S, FileDialogResult, &mut Tx) + 'static) {
        self.file_dialog(FileDialogKind::Save, options, on_answer);
    }

    /// [`Self::save_file`] delivering the active state via [`StateAccess`] so non-generic handlers
    /// can observe file dialog answers without naming `S`.
    ///
    /// Call [`StateAccess::cast`] inside `on_answer` to skip cleanly if a playground stage was
    /// dropped.
    #[inline] pub fn save_file_erased(&mut self, options: FileDialogOptions, on_answer: impl FnOnce(StateAccess<'_>, FileDialogResult, &mut Tx) + 'static) {
        self.file_dialog_erased(FileDialogKind::Save, options, on_answer);
    }

    /// [`Tx::save_file`] variant that also delivers the zero-based index of the filter the user
    /// selected from [`FileDialogOptions::filters`] via [`SaveFileChoice`], when reported by the
    /// platform or headless resolver ([`crate::Runtime::resolve_save_file_dialog`]).
    #[inline] pub fn save_file_with_filter<S: 'static>(&mut self, options: FileDialogOptions, on_answer: impl FnOnce(&mut S, SaveFileDialogResult, &mut Tx) + 'static) {
        self.push_file_dialog(FileDialogKind::Save, false, false, options, Box::new(move |s, result, tx| {
            // None once the playground has dropped the stage that asked.
            if let Some(s) = s.cast::<S>() { on_answer(s, result.map(DialogAnswer::into_save_choice), tx); }
        }));
    }

    /// [`Self::save_file_with_filter`] delivering the active state via [`StateAccess`] so
    /// non-generic handlers can observe Save dialog answers without naming `S`.
    ///
    /// Call [`StateAccess::cast`] inside `on_answer` to skip cleanly if a playground stage was
    /// dropped.
    #[inline] pub fn save_file_with_filter_erased(&mut self, options: FileDialogOptions, on_answer: impl FnOnce(StateAccess<'_>, SaveFileDialogResult, &mut Tx) + 'static) {
        self.push_file_dialog(FileDialogKind::Save, false, false, options, Box::new(move |s, result, tx| {
            on_answer(StateAccess::new(s), result.map(DialogAnswer::into_save_choice), tx);
        }));
    }

    /// State-independent Save dialog for Rune's built-in image context menu.
    #[cfg(not(target_arch = "wasm32"))]
    #[inline] #[doc(hidden)] pub fn save_file_any(&mut self, options: FileDialogOptions, on_answer: impl FnOnce(FileDialogResult, &mut Tx) + 'static) {
        self.push_file_dialog(FileDialogKind::Save, false, false, options, Box::new(move |_, result, tx| {
            on_answer(result.map(DialogAnswer::into_single), tx);
        }));
    }

    /// [`Tx::open_file`] for a folder: an Open dialog that picks an existing folder, as an app
    /// opening a project or choosing where exports go. `options`' title and directory apply;
    /// its filters and file name don't. A script answers it as it does a file dialog.
    #[inline] pub fn open_folder<S: 'static>(&mut self, options: FileDialogOptions, on_answer: impl FnOnce(&mut S, FileDialogResult, &mut Tx) + 'static) {
        self.file_dialog(FileDialogKind::Folder, options, on_answer);
    }

    /// [`Self::open_folder`] delivering the active state via [`StateAccess`] so non-generic
    /// handlers can observe folder dialog answers without naming `S`.
    ///
    /// Call [`StateAccess::cast`] inside `on_answer` to skip cleanly if a playground stage was
    /// dropped.
    #[inline] pub fn open_folder_erased(&mut self, options: FileDialogOptions, on_answer: impl FnOnce(StateAccess<'_>, FileDialogResult, &mut Tx) + 'static) {
        self.file_dialog_erased(FileDialogKind::Folder, options, on_answer);
    }

    /// [`Tx::open_folder`] with multiple selection enabled: the user can pick several existing
    /// folders in one dialog. `on_answer` receives `Ok(Some(paths))` with every chosen folder,
    /// `Ok(None)` on cancellation (or when the window or overlay hides or closes), or an error
    /// when no dialog could show. `options`' title and directory apply; its filters and file name
    /// don't. In headless `--tree` output `fileDialog` includes `"kind": "folder"` and
    /// `"multiple": true`, and scripts answer it with `{"type": "file-dialog", "paths": [...]}`
    /// or `{"type": "file-dialog-cancel"}`.
    ///
    /// ```
    /// # use std::path::PathBuf;
    /// # use rune::{FileDialogOptions, Tx, el};
    /// # struct App { error: Option<String> }
    /// # impl App { fn add_folders(&mut self, _: Vec<PathBuf>) {} }
    /// # let _ = el()
    /// .on_press(|_: &mut App, tx: &mut Tx| {
    ///     let options = FileDialogOptions { title: "Add Folders".into(), ..Default::default() };
    ///     tx.open_folders(options, |s: &mut App, result, _| match result {
    ///         Ok(Some(paths)) => s.add_folders(paths),
    ///         Ok(None) => {}
    ///         Err(e) => s.error = Some(e.to_string()),
    ///     });
    /// })
    /// # ;
    /// ```
    #[inline] pub fn open_folders<S: 'static>(
        &mut self, options: FileDialogOptions,
        on_answer: impl FnOnce(&mut S, FileDialogFilesResult, &mut Tx) + 'static,
    ) {
        self.file_files_dialog(FileDialogKind::Folder, options, on_answer);
    }

    /// [`Self::open_folders`] delivering the active state via [`StateAccess`] so non-generic
    /// handlers can observe folder dialog answers without naming `S`.
    ///
    /// Call [`StateAccess::cast`] inside `on_answer` to skip cleanly if a playground stage was
    /// dropped.
    #[inline] pub fn open_folders_erased(
        &mut self,
        options: FileDialogOptions,
        on_answer: impl FnOnce(StateAccess<'_>, FileDialogFilesResult, &mut Tx) + 'static,
    ) { self.file_files_dialog_erased(FileDialogKind::Folder, options, on_answer); }

    /// Show an Open dialog that delivers a platform-neutral [`FileHandle`] instead of a
    /// `PathBuf`, so the same code works on desktop hosts, web (`<input type="file">`), and
    /// document-provider platforms such as Android SAF without copying into app cache.
    #[inline] pub fn pick_file<S: 'static>(&mut self, options: FileDialogOptions, on_answer: impl FnOnce(&mut S, FileHandleResult, &mut Tx) + 'static) {
        self.file_handle_dialog(FileDialogKind::Open, options, on_answer);
    }

    /// [`Self::pick_file`] delivering the active state via [`StateAccess`] so non-generic handlers
    /// can observe picked file handles without naming `S`.
    ///
    /// Call [`StateAccess::cast`] inside `on_answer` to skip cleanly if a playground stage was
    /// dropped.
    #[inline] pub fn pick_file_erased(&mut self, options: FileDialogOptions, on_answer: impl FnOnce(StateAccess<'_>, FileHandleResult, &mut Tx) + 'static) {
        self.file_handle_dialog_erased(FileDialogKind::Open, options, on_answer);
    }

    /// [`Tx::pick_file`] with multiple selection enabled: `on_answer` receives
    /// `Ok(Some(handles))` with every chosen file, `Ok(None)` on cancellation, or an error.
    #[inline] pub fn pick_files<S: 'static>(&mut self, options: FileDialogOptions, on_answer: impl FnOnce(&mut S, FileHandlesResult, &mut Tx) + 'static) {
        self.push_file_dialog(FileDialogKind::Open, true, true, options, Box::new(move |s, result, tx| {
            if let Some(s) = s.cast::<S>() { on_answer(s, result.map(DialogAnswer::into_handles), tx); }
        }));
    }

    /// [`Self::pick_files`] delivering the active state via [`StateAccess`] so non-generic
    /// handlers can observe picked file handles without naming `S`.
    ///
    /// Call [`StateAccess::cast`] inside `on_answer` to skip cleanly if a playground stage was
    /// dropped.
    #[inline] pub fn pick_files_erased(&mut self, options: FileDialogOptions, on_answer: impl FnOnce(StateAccess<'_>, FileHandlesResult, &mut Tx) + 'static) {
        self.push_file_dialog(FileDialogKind::Open, true, true, options, Box::new(move |s, result, tx| {
            on_answer(StateAccess::new(s), result.map(DialogAnswer::into_handles), tx);
        }));
    }

    /// [`Tx::pick_file`] for a Save dialog: delivers a writable [`FileHandle`] whose writer
    /// replaces the file's contents.
    #[inline] pub fn pick_save_file<S: 'static>(&mut self, options: FileDialogOptions, on_answer: impl FnOnce(&mut S, FileHandleResult, &mut Tx) + 'static) {
        self.file_handle_dialog(FileDialogKind::Save, options, on_answer);
    }

    /// [`Self::pick_save_file`] delivering the active state via [`StateAccess`] so non-generic
    /// handlers can observe picked Save handles without naming `S`.
    ///
    /// Call [`StateAccess::cast`] inside `on_answer` to skip cleanly if a playground stage was
    /// dropped.
    #[inline] pub fn pick_save_file_erased(&mut self, options: FileDialogOptions, on_answer: impl FnOnce(StateAccess<'_>, FileHandleResult, &mut Tx) + 'static) {
        self.file_handle_dialog_erased(FileDialogKind::Save, options, on_answer);
    }

    #[inline] fn file_handle_dialog<S: 'static>(&mut self, kind: FileDialogKind, options: FileDialogOptions, on_answer: impl FnOnce(&mut S, FileHandleResult, &mut Tx) + 'static) {
        self.push_file_dialog(kind, false, true, options, Box::new(move |s, result, tx| {
            if let Some(s) = s.cast::<S>() { on_answer(s, result.map(DialogAnswer::into_handle), tx); }
        }));
    }

    #[inline] fn file_handle_dialog_erased(&mut self, kind: FileDialogKind, options: FileDialogOptions, on_answer: impl FnOnce(StateAccess<'_>, FileHandleResult, &mut Tx) + 'static) {
        self.push_file_dialog(kind, false, true, options, Box::new(move |s, result, tx| {
            on_answer(StateAccess::new(s), result.map(DialogAnswer::into_handle), tx);
        }));
    }

    #[inline] fn file_dialog<S: 'static>(&mut self, kind: FileDialogKind, options: FileDialogOptions, on_answer: impl FnOnce(&mut S, FileDialogResult, &mut Tx) + 'static) {
        self.push_file_dialog(kind, false, false, options, Box::new(move |s, result, tx| {
            // None once the playground has dropped the stage that asked.
            if let Some(s) = s.cast::<S>() { on_answer(s, result.map(DialogAnswer::into_single), tx); }
        }));
    }

    #[inline] fn file_dialog_erased(&mut self, kind: FileDialogKind, options: FileDialogOptions, on_answer: impl FnOnce(StateAccess<'_>, FileDialogResult, &mut Tx) + 'static) {
        self.push_file_dialog(kind, false, false, options, Box::new(move |s, result, tx| {
            on_answer(StateAccess::new(s), result.map(DialogAnswer::into_single), tx);
        }));
    }

    #[inline] fn file_files_dialog<S: 'static>(&mut self, kind: FileDialogKind, options: FileDialogOptions, on_answer: impl FnOnce(&mut S, FileDialogFilesResult, &mut Tx) + 'static) {
        self.push_file_dialog(kind, true, false, options, Box::new(move |s, result, tx| {
            // None once the playground has dropped the stage that asked.
            if let Some(s) = s.cast::<S>() { on_answer(s, result.map(DialogAnswer::into_many), tx); }
        }));
    }

    #[inline] fn file_files_dialog_erased(&mut self, kind: FileDialogKind, options: FileDialogOptions, on_answer: impl FnOnce(StateAccess<'_>, FileDialogFilesResult, &mut Tx) + 'static) {
        self.push_file_dialog(kind, true, false, options, Box::new(move |s, result, tx| {
            on_answer(StateAccess::new(s), result.map(DialogAnswer::into_many), tx);
        }));
    }
}

#[inline(never)]
fn prepare_choice_dialog(request: FileDialogRequest) -> (FileDialogKind, bool, FileDialogOptions, Vec<String>) {
    let multiple = request.multiple && request.kind != FileDialogKind::Save;
    let defaults = default_checked_ids(&request.options.checkboxes);
    (request.kind, multiple, request.options, defaults)
}

#[inline(never)]
fn map_choice_outcome(result: DialogOutcome, multiple: bool, defaults: &[String]) -> FileDialogChoiceResult {
    result.map(|ans| ans.into_choice(multiple, defaults))
}
