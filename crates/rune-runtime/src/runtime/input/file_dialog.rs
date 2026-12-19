use super::*;
use crate::file_dialog::{DialogAnswer, DialogOutcome, DialogState, FileDialogChoice, FileDialogError, FileDialogKind, FileDialogOptions, FileHandle, Pending, PhotoPickerOptions, Request, SaveFileChoice, normalize_checked_ids};

impl RuntimeCore {
    /// The file dialog showing, or about to show, from [`Tx::open_file`], [`Tx::open_files`],
    /// [`Tx::save_file`], [`Tx::open_folder`] or [`Tx::open_folders`].
    pub fn file_dialog(&self) -> Option<(FileDialogKind, &FileDialogOptions)> {
        self.host.file_dialog.pending().map(|d| (d.kind, &d.options))
    }

    /// True when the pending file dialog allows selecting multiple files or folders
    /// ([`Tx::open_files`], [`Tx::open_folders`]).
    ///
    /// ```no_run
    /// # fn check(rt: &rune::Runtime<()>) {
    /// assert!(rt.file_dialog_multiple());
    /// # }
    /// ```
    pub fn file_dialog_multiple(&self) -> bool {
        self.host.file_dialog.pending().is_some_and(|d| d.multiple)
    }

    /// True when the pending file dialog accepts platform-neutral [`FileHandle`]s
    /// ([`Tx::pick_file`], [`Tx::pick_files`], [`Tx::pick_save_file`]), so a host may answer
    /// it with documents that have no local filesystem path.
    pub fn file_dialog_handles(&self) -> bool {
        self.host.file_dialog.pending().is_some_and(|d| d.handles)
    }

    /// Answers the file dialog showing as if the user chose `path`, or cancelled with `None`.
    /// Its callback runs on the next frame. For tests and headless drivers; native dialogs
    /// answer themselves.
    pub fn resolve_file_dialog(&mut self, path: Option<std::path::PathBuf>) -> Result<(), FileDialogError> {
        let id = self.host.file_dialog.pending().ok_or_else(|| FileDialogError("no file dialog is open".into()))?.id;
        self.answer_file_dialog(id, Ok(DialogAnswer::Single(path)));
        Ok(())
    }

    /// Answers the pending file dialog as if the user accepted a Save dialog with `choice`
    /// (path plus optional zero-based index into [`FileDialogOptions::filters`]), or cancelled
    /// with `None`. Out-of-range filter indices are normalized to `None`. Its callback runs on
    /// the next frame.
    pub fn resolve_save_file_dialog(&mut self, choice: Option<SaveFileChoice>) -> Result<(), FileDialogError> {
        let pending = self.host.file_dialog.pending().ok_or_else(|| FileDialogError("no file dialog is open".into()))?;
        let filter_count = pending.options.filters.len();
        let id = pending.id;
        let normalized = choice.map(|mut c| {
            c.filter_index = c.filter_index.filter(|&i| i < filter_count);
            c
        });
        self.answer_file_dialog(id, Ok(DialogAnswer::Saved(normalized)));
        Ok(())
    }

    /// Answers the pending file dialog with a [`FileDialogChoice`] (chosen path(s), optional Save
    /// filter index, and checked checkbox IDs), or cancels with `None`. Single-selection requests
    /// (`!multiple` or Save) keep only the first path and treat an empty path list as `None`
    /// (cancelled); out-of-range filter indices (and filter indices on non-Save dialogs) normalize
    /// to `None`; `checked` normalizes to known IDs declared in [`FileDialogOptions::checkboxes`].
    /// Its callback runs on the next frame.
    pub fn resolve_file_dialog_choice(&mut self, choice: Option<FileDialogChoice>) -> Result<(), FileDialogError> {
        let pending = self.host.file_dialog.pending().ok_or_else(|| FileDialogError("no file dialog is open".into()))?;
        let filter_count = pending.options.filters.len();
        let is_save = pending.kind == FileDialogKind::Save;
        let single = !pending.multiple || is_save;
        let checkboxes = pending.options.checkboxes.clone();
        let id = pending.id;
        let normalized = choice.and_then(|mut c| {
            if single {
                if c.paths.is_empty() { return None; }
                c.paths.truncate(1);
            }
            c.filter_index = is_save.then(|| c.filter_index.filter(|&i| i < filter_count)).flatten();
            c.checked = normalize_checked_ids(&checkboxes, &c.checked);
            Some(c)
        });
        self.answer_file_dialog(id, Ok(DialogAnswer::Choice(normalized)));
        Ok(())
    }

    /// Answers the open file dialog as if the user chose `paths`, or cancelled with `None`.
    /// For a single-file dialog, the first path (if any) is delivered. Its callback runs on
    /// the next frame. For tests and headless drivers; native dialogs answer themselves.
    ///
    /// ```no_run
    /// # fn answer(rt: &mut rune::Runtime<()>) {
    /// rt.resolve_file_dialog_files(Some(vec!["/a.csv".into(), "/b.csv".into()])).unwrap();
    /// rt.frame(1.0 / 60.0);
    /// # }
    /// ```
    pub fn resolve_file_dialog_files(&mut self, paths: Option<Vec<std::path::PathBuf>>) -> Result<(), FileDialogError> {
        let id = self.host.file_dialog.pending().ok_or_else(|| FileDialogError("no file dialog is open".into()))?.id;
        self.answer_file_dialog(id, Ok(DialogAnswer::Many(paths)));
        Ok(())
    }

    /// Answers the pending file dialog with a single [`FileHandle`], or cancels with `None`.
    /// Returns an error if no dialog is open, or if the dialog requires local paths and the
    /// handle has `path().is_none()`.
    pub fn resolve_file_dialog_handle(&mut self, handle: Option<FileHandle>) -> Result<(), FileDialogError> {
        self.resolve_file_dialog_handles(handle.map(|h| vec![h]))
    }

    /// Answers the pending file dialog with one or more [`FileHandle`]s, or cancels with `None`.
    /// Returns an error if no dialog is open, or if the dialog requires local paths (`open_file`,
    /// `open_files`, `save_file`, `open_folder`, `open_folders`) and any supplied handle has `path().is_none()`.
    pub fn resolve_file_dialog_handles(&mut self, handles: Option<Vec<FileHandle>>) -> Result<(), FileDialogError> {
        let pending = self.host.file_dialog.pending().ok_or_else(|| FileDialogError("no file dialog is open".into()))?;
        if !pending.handles && let Some(list) = &handles && list.iter().any(|h| h.path().is_none()) {
            return Err(FileDialogError("this file dialog requires local filesystem paths".into()));
        }
        let id = pending.id;
        self.answer_file_dialog(id, Ok(DialogAnswer::Handles(handles)));
        Ok(())
    }

    /// Takes a handler's request. One dialog at a time: a request while one is open is
    /// answered with an error rather than queued, so a double click opens one dialog.
    #[doc(hidden)] pub fn request_file_dialog(&mut self, request: Request) {
        self.host.next_file_dialog += 1;
        let id = self.host.next_file_dialog;
        self.host.file_dialog_answers.push((id, request.on_answer));
        if crate::compose::offscreen_dialogs_suppressed() {
            self.trace_event("file-dialog:offscreen");
            self.host.push_offscreen_file_dialog_refusal(id);
            return;
        }
        if self.host.file_dialog.is_open() {
            self.trace_event("file-dialog:busy");
            self.frame.queue.push(Action::FileDialog(id, Err(FileDialogError("a file dialog is already open".into()))));
            return;
        }
        if request.photos.is_some() {
            self.trace_event("file-dialog:open:Photos");
        } else {
            self.trace_event(format_args!("file-dialog:open:{:?}", request.kind));
        }
        self.host.file_dialog = DialogState::Requested(Pending {
            id,
            kind: request.kind,
            multiple: request.multiple,
            handles: request.handles,
            options: request.options,
            photos: request.photos,
        });
    }

    /// The photo library picker for the host to show, marked shown. Nothing while one shows or
    /// when the pending dialog is a regular file dialog.
    #[doc(hidden)] pub fn take_photo_picker(&mut self) -> Option<(u64, PhotoPickerOptions)> {
        if !self.host.file_dialog.pending().is_some_and(|d| d.photos.is_some()) {
            return None;
        }
        let d = self.host.file_dialog.show()?;
        Some((d.id, d.photos.clone()?))
    }

    /// The dialog for the host to show, marked shown. Nothing while it shows or when the pending
    /// request is a photo library picker (claimed via [`Self::take_photo_picker`]).
    #[doc(hidden)] pub fn take_file_dialog(&mut self) -> Option<(u64, FileDialogKind, bool, FileDialogOptions)> {
        if self.host.file_dialog.pending().is_some_and(|d| d.photos.is_some()) {
            return None;
        }
        let d = self.host.file_dialog.show()?;
        Some((d.id, d.kind, d.multiple, d.options.clone()))
    }

    /// Queues dialog `id`'s answer for the next frame, closing it.
    #[doc(hidden)] pub fn answer_file_dialog(&mut self, id: u64, result: DialogOutcome) {
        self.host.file_dialog.answered(id);
        self.frame.queue.push(Action::FileDialog(id, result));
    }

    /// Runs an offscreen refusal callback with app panic recovery when enabled, committing its
    /// transaction only when it returns normally and blocking direct or nested `Tx::send_key`
    /// during request latching so synthetic keys cannot defer effects onto a later ordinary paint.
    #[doc(hidden)] pub fn run_offscreen_refusal_callback(
        &mut self,
        app: &mut dyn AppDriver,
        cb: impl FnOnce(&mut Self, &mut dyn AppDriver, &mut Tx),
    ) {
        #[cfg(not(target_arch = "wasm32"))]
        let _key_guard = crate::compose::suppress_offscreen_refusal_keys();
        let mut one = self.transaction(app);
        if self.panic_recovery_enabled() {
            let _loc = crate::runtime::panic_recovery::LocationScopeGuard::enter(self.panic_location_capture_enabled());
            match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                cb(self, app, &mut one);
                self.latch_requests(app, &mut one);
            })) {
                Ok(()) => {
                    merge(&mut self.frame.pending, one);
                    self.commit.dirty = true;
                    self.commit.note_state_mutated();
                }
                Err(payload) => {
                    drop(one);
                    self.handle_caught_panic(app, panic_recovery::PanicPhase::Handler, payload);
                }
            }
        } else {
            cb(self, app, &mut one);
            self.latch_requests(app, &mut one);
            merge(&mut self.frame.pending, one);
            self.commit.dirty = true;
            self.commit.note_state_mutated();
        }
    }

    /// Refuses offscreen popups, offscreen file dialogs (and optionally an untagged waiting file
    /// dialog for standalone `Runtime::refuse_offscreen_dialogs` callers), refused external links,
    /// and system window menus under one shared 64-callback budget, then drops any remaining
    /// offscreen requests if adversarial callbacks kept re-queuing past the bound.
    #[doc(hidden)] pub fn refuse_offscreen_requests(&mut self, app: &mut dyn AppDriver, include_waiting_file_dialog: bool) -> bool {
        let mut any = false;
        let mut remaining = 64usize;
        while remaining > 0 {
            let p = self.refuse_offscreen_popups(app, &mut remaining);
            let f = self.refuse_offscreen_file_dialogs(
                app,
                "offscreen input cannot open native file dialogs",
                include_waiting_file_dialog,
                &mut remaining,
            );
            let m = self.take_window_menu().is_some();
            let u = self.refuse_offscreen_open_urls(
                app,
                "offscreen input cannot open external links",
                &mut remaining,
            );
            if !(p || f || m || u) { return any; }
            any = true;
        }
        self.drop_remaining_offscreen_requests(include_waiting_file_dialog);
        any
    }

    fn drop_remaining_offscreen_requests(&mut self, include_waiting_file_dialog: bool) {
        self.host.popups.drop_remaining_offscreen();
        let _ = self.take_window_menu();
        let _ = self.host.take_offscreen_urls_refused();
        drop(self.host.take_offscreen_url_refusals());
        for id in self.host.take_offscreen_file_dialog_refusals() {
            self.host.file_dialog_answers.retain(|(d, _)| *d != id);
        }
        if include_waiting_file_dialog && let Some(id) = self.host.file_dialog.show().map(|d| d.id) {
            self.host.file_dialog.answered(id);
            self.host.file_dialog_answers.retain(|(d, _)| *d != id);
        }
    }

    fn refuse_offscreen_open_urls(&mut self, app: &mut dyn AppDriver, why: &str, remaining: &mut usize) -> bool {
        let mut refused = false;
        while *remaining > 0 {
            let noted = self.host.take_offscreen_urls_refused();
            let callbacks = self.host.take_offscreen_url_refusals();
            if !noted && callbacks.is_empty() { return refused; }
            refused = true;
            for f in callbacks {
                if *remaining == 0 { break; }
                *remaining -= 1;
                self.run_offscreen_refusal_callback(app, |_, app, one| {
                    f(app.states(), Err(crate::OpenUrlError::Failed(why.into())), one);
                });
            }
        }
        let leftover_flag = self.host.take_offscreen_urls_refused();
        let leftover_cbs = self.host.take_offscreen_url_refusals();
        if leftover_flag || !leftover_cbs.is_empty() {
            eprintln!("rune: offscreen open_url callbacks kept asking for links; dropping remaining");
        }
        refused
    }

    /// Answers a dialog this host can't show with `why`.
    #[doc(hidden)] pub fn refuse_file_dialog(&mut self, why: &str) {
        if let Some(id) = self.host.file_dialog.show().map(|d| d.id) {
            self.answer_file_dialog(id, Err(FileDialogError(why.into())));
        }
    }

    /// Answers a dialog this host doesn't support: photo library pickers receive
    /// [`DialogAnswer::Unsupported`] (mapping to `PhotoPickerError::Unsupported`), while regular
    /// file dialogs receive `FileDialogError(why)`.
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    #[doc(hidden)] pub fn refuse_file_dialog_unsupported(&mut self, why: &str) {
        if let Some(d) = self.host.file_dialog.show() {
            let id = d.id;
            let outcome = if d.photos.is_some() {
                Ok(DialogAnswer::Unsupported)
            } else {
                Err(FileDialogError(why.into()))
            };
            self.answer_file_dialog(id, outcome);
        }
    }

    /// Answers any offscreen-queued file dialog (and, when `include_waiting` is true, an untagged
    /// waiting dialog) with `why` and runs its callback now, so chained or concurrent requests are
    /// also refused during the same turn without disturbing a genuine user dialog waiting to show.
    #[doc(hidden)] pub fn refuse_offscreen_file_dialogs(
        &mut self,
        app: &mut dyn AppDriver,
        why: &str,
        include_waiting: bool,
        remaining: &mut usize,
    ) -> bool {
        let mut refused = false;
        while *remaining > 0 {
            let mut ids = self.host.take_offscreen_file_dialog_refusals();
            if include_waiting && let Some(id) = self.host.file_dialog.show().map(|d| d.id) {
                self.host.file_dialog.answered(id);
                ids.push(id);
            }
            if ids.is_empty() { return refused; }
            refused = true;
            for id in ids {
                if *remaining == 0 {
                    self.host.file_dialog_answers.retain(|(d, _)| *d != id);
                    continue;
                }
                *remaining -= 1;
                self.run_offscreen_refusal_callback(app, |rt, app, one| {
                    rt.run_file_dialog(app, id, Err(FileDialogError(why.into())), one);
                });
            }
        }
        let leftover = self.host.take_offscreen_file_dialog_refusals();
        let waiting = include_waiting.then(|| self.host.file_dialog.show().map(|d| d.id)).flatten();
        if !leftover.is_empty() || waiting.is_some() {
            eprintln!("rune: offscreen file dialog callbacks kept asking for dialogs; dropping pending");
            for id in leftover {
                self.host.file_dialog_answers.retain(|(d, _)| *d != id);
            }
            if let Some(id) = waiting {
                self.host.file_dialog.answered(id);
                self.host.file_dialog_answers.retain(|(d, _)| *d != id);
            }
        }
        refused
    }

    #[doc(hidden)] pub fn run_file_dialog(&mut self, app: &mut dyn AppDriver, id: u64, result: DialogOutcome, one: &mut Tx) -> bool {
        let Some(i) = self.host.file_dialog_answers.iter().position(|(dialog, _)| *dialog == id) else { return false };
        let (_, f) = self.host.file_dialog_answers.swap_remove(i);
        let tag = match &result {
            Ok(DialogAnswer::Unsupported) => "unsupported",
            Ok(ans) if ans.is_some() => "path",
            Ok(_) => "cancel",
            Err(_) => "error",
        };
        self.trace_event(format_args!("file-dialog:answer:{tag}"));
        f(app.states(), result, one);
        true
    }

    /// Answers the open or waiting dialog with `Ok(None)`, and runs any queued file dialog
    /// callbacks now while the window's state is still alive. A callback that asks for another
    /// dialog is answered too, up to a bound against one that always asks again.
    #[doc(hidden)] pub fn cancel_file_dialogs(&mut self, app: &mut dyn AppDriver) {
        for _ in 0..64 {
            if let Some(d) = self.host.file_dialog.take() {
                self.frame.queue.push(Action::FileDialog(d.id, Ok(DialogAnswer::Single(None))));
            }
            let Some(pos) = self.frame.queue.iter().position(|a| matches!(a, Action::FileDialog(..))) else { return };
            let Action::FileDialog(id, result) = self.frame.queue.remove(pos) else { unreachable!() };
            let mut one = self.transaction(app);
            self.run_file_dialog(app, id, result, &mut one);
            self.latch_requests(app, &mut one);
            merge(&mut self.frame.pending, one);
            self.commit.dirty = true;
            self.commit.note_state_mutated();
        }
        eprintln!(
            "rune: file dialog callbacks kept asking for dialogs while their window went away; dropping {}",
            self.host.file_dialog_answers.len()
        );
        self.host.file_dialog = DialogState::Closed;
        self.host.file_dialog_answers.clear();
        self.frame.queue.retain(|a| !matches!(a, Action::FileDialog(..)));
    }

    #[cfg(any(feature = "json", target_arch = "wasm32", any(test, feature = "test-helpers")))]
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    #[doc(hidden)] pub fn file_dialog_json(&self) -> Option<rune_json::Value> {
        self.host.file_dialog.pending().map(Pending::to_json)
    }
}
