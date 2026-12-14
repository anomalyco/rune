//! The `Tx` file dialog requests: a handler asks, the window shows the dialog once the
//! handler's frame is done, and the answer runs the callback as an action on a later frame.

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
    pub fn open_files<S: 'static>(&mut self, options: FileDialogOptions, on_answer: impl FnOnce(&mut S, FileDialogFilesResult, &mut Tx) + 'static) {
        let on_answer: AnswerFn = Box::new(move |s, result, tx| {
            // None once the playground has dropped the stage that asked.
            if let Some(s) = s.cast::<S>() { on_answer(s, result.map(DialogAnswer::into_many), tx); }
        });
        register_file_dialog();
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
        register_file_dialog();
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
        register_file_dialog();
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
    pub fn open_folders<S: 'static>(&mut self, options: FileDialogOptions, on_answer: impl FnOnce(&mut S, FileDialogFilesResult, &mut Tx) + 'static) {
        let on_answer: AnswerFn = Box::new(move |s, result, tx| {
            // None once the playground has dropped the stage that asked.
            if let Some(s) = s.cast::<S>() { on_answer(s, result.map(DialogAnswer::into_many), tx); }
        });
        register_file_dialog();
        self.cold_mut().file_dialogs.push(Call(Rc::new(RefCell::new(Some(Request {
            kind: FileDialogKind::Folder,
            multiple: true,
            handles: false,
            options,
            photos: None,
            on_answer,
        })))));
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
        register_file_dialog();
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
        register_file_dialog();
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
        register_file_dialog();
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
