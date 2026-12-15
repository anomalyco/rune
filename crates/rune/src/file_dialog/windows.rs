//! Native Windows file dialogs via the Shell Common Item Dialog COM APIs
//! (`IFileOpenDialog` and `IFileSaveDialog`).
//!
//! Each dialog runs on its own STA thread so the winit event loop never blocks while the modal
//! dialog is up. Using `IFileDialog` directly lets Rune map `FileDialogOptions::add_to_recent`
//! to `FOS_DONTADDTORECENT`, `confirm_label` to `SetOkButtonLabel`, and `name_field_label` to
//! `SetFileNameLabel`.

#![allow(unsafe_code)]

use std::cell::Cell;
use std::ffi::{OsString, c_void};
use std::fmt::Write as _;
use std::future::Future;
use std::os::windows::ffi::OsStringExt;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::{Arc, Mutex};
use std::task::{Context, Poll, Waker};
use std::time::Duration;

use windows::Win32::Foundation::{ERROR_CANCELLED, HWND, LPARAM, WPARAM};
use windows::Win32::System::Com::{
    CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED, COINIT_DISABLE_OLE1DDE, CoCreateInstance,
    CoInitializeEx, CoTaskMemFree, CoUninitialize,
};
use windows::Win32::UI::Shell::Common::COMDLG_FILTERSPEC;
use windows::Win32::UI::Shell::{
    FILEOPENDIALOGOPTIONS, FOS_ALLOWMULTISELECT, FOS_DONTADDTORECENT, FOS_FORCEFILESYSTEM,
    FOS_PICKFOLDERS, FileOpenDialog, FileSaveDialog, IFileDialog, IFileDialogCustomize,
    IFileOpenDialog, IFileSaveDialog, IShellItem, SHCreateItemFromParsingName, SIGDN_FILESYSPATH,
};
use windows::Win32::UI::WindowsAndMessaging::{
    EnumThreadWindows, IsWindowVisible, PostMessageW, WM_CLOSE,
};
use windows::core::{BOOL, HSTRING, Interface, PCWSTR, PWSTR};

use super::filter::{FilterPattern, parse_filter_pattern};
use super::choice::usable_checkboxes;
use super::{
    DialogAnswer, DialogOutcome, FileDialogChoice, FileDialogError, FileDialogKind,
    FileDialogOptions,
};
#[cfg(feature = "native-file-dialog")]
use super::{
    FileDialogChoiceResult, FileDialogFilesResult, FileDialogResult, SaveFileDialogResult,
    default_checked_ids,
};
#[cfg(test)]
use super::SaveFileChoice;

#[cfg(test)]
#[path = "windows_tests.rs"]
mod tests;

/// Computes the `FILEOPENDIALOGOPTIONS` mask for `kind`, `multiple`, and `options` on top of the
/// dialog's default `base` flags returned by `IFileDialog::GetOptions`.
pub(super) fn dialog_options(
    base: FILEOPENDIALOGOPTIONS,
    kind: FileDialogKind,
    multiple: bool,
    options: &FileDialogOptions,
) -> FILEOPENDIALOGOPTIONS {
    let mut flags = base | FOS_FORCEFILESYSTEM;
    if kind == FileDialogKind::Folder {
        flags |= FOS_PICKFOLDERS;
    }
    if matches!(kind, FileDialogKind::Open | FileDialogKind::Folder) && multiple {
        flags |= FOS_ALLOWMULTISELECT;
    }
    if options.add_to_recent {
        flags &= !FOS_DONTADDTORECENT;
    } else {
        flags |= FOS_DONTADDTORECENT;
    }
    flags
}

/// Formats `options.filters` into `(original_index, label, spec)` tuples suitable for
/// `COMDLG_FILTERSPEC`, preserving each emitted filter's zero-based index into
/// `options.filters`. Empty extension lists and MIME-only patterns (such as `"image/*"`) are
/// skipped so Win32 never receives bogus `*.image/*` globs; bare extensions become `*.ext`;
/// wildcard entries become `*.*`; empty labels fall back to the formatted spec.
pub(super) fn format_filters_indexed(
    options: &FileDialogOptions,
) -> Vec<(usize, String, String)> {
    options
        .filters
        .iter()
        .enumerate()
        .filter_map(|(original_index, (name, extensions))| {
            let mut spec = String::new();
            for ext in extensions {
                match parse_filter_pattern(ext) {
                    Some(FilterPattern::Wildcard) => {
                        if !spec.is_empty() {
                            spec.push(';');
                        }
                        spec.push_str("*.*");
                    }
                    Some(FilterPattern::Extension(e)) => {
                        if !spec.is_empty() {
                            spec.push(';');
                        }
                        write!(spec, "*.{e}").ok();
                    }
                    Some(FilterPattern::Mime(_)) | None => {}
                }
            }
            if spec.is_empty() {
                return None;
            }
            let label = if name.is_empty() || name.contains('\0') {
                spec.clone()
            } else {
                name.clone()
            };
            Some((original_index, label, spec))
        })
        .collect()
}

/// Formats `options.filters` into `(label, spec)` pairs suitable for `COMDLG_FILTERSPEC`.
#[cfg(test)]
pub(super) fn format_filters(options: &FileDialogOptions) -> Vec<(String, String)> {
    format_filters_indexed(options)
        .into_iter()
        .map(|(_, label, spec)| (label, spec))
        .collect()
}

/// Maps a 1-based Win32 `IFileDialog::GetFileTypeIndex` value back to the zero-based index in
/// [`FileDialogOptions::filters`], returning `None` for `0` (unset) or out-of-range values.
pub(super) fn resolve_filter_index(com_index: u32, original_indices: &[usize]) -> Option<usize> {
    let zero_based = usize::try_from(com_index.checked_sub(1)?).ok()?;
    original_indices.get(zero_based).copied()
}

/// Returns the first concrete (non-wildcard, non-MIME) extension from `options.filters` for
/// `IFileDialog::SetDefaultExtension` on Save dialogs.
pub(super) fn default_save_extension(options: &FileDialogOptions) -> Option<String> {
    options
        .filters
        .iter()
        .flat_map(|(_, extensions)| extensions.iter())
        .find_map(|ext| match parse_filter_pattern(ext) {
            Some(FilterPattern::Extension(e))
                if !e.contains('*') && !e.contains('?') && !e.contains('\\') =>
            {
                Some(e)
            }
            _ => None,
        })
}

/// Normalizes a starting directory path for `SHCreateItemFromParsingName`, which requires
/// backslashes rather than forward slashes on Windows.
pub(super) fn format_directory(path: &Path) -> Option<String> {
    let raw = path.to_str()?;
    if raw.is_empty() || raw.contains('\0') {
        return None;
    }
    Some(raw.replace('/', "\\"))
}

/// Encodes an optional dialog label as a NUL-terminated UTF-16 buffer for Win32
/// `IFileDialog::SetOkButtonLabel` and `IFileDialog::SetFileNameLabel`. Returns `None` when
/// unset, empty/whitespace-only, or containing an interior NUL so Windows keeps its localized
/// default label.
pub(super) fn encode_wide_label(label: Option<&str>) -> Option<Vec<u16>> {
    let text = label.filter(|s| !s.trim().is_empty() && !s.contains('\0'))?;
    let mut wide: Vec<u16> = text.encode_utf16().collect();
    wide.push(0);
    Some(wide)
}

/// First Win32 `IFileDialogCustomize` control ID allocated for [`FileDialogOptions::checkboxes`].
const CHECKBOX_CONTROL_BASE: u32 = 1000;

/// Formats usable [`FileDialogOptions::checkboxes`] into `(control_id, id, wide_label, checked)`
/// tuples for `IFileDialogCustomize::AddCheckButton`.
pub(super) fn format_checkboxes(
    options: &FileDialogOptions,
) -> Vec<(u32, String, Vec<u16>, bool)> {
    usable_checkboxes(&options.checkboxes)
        .into_iter()
        .enumerate()
        .filter_map(|(idx, cb)| {
            let control_id = CHECKBOX_CONTROL_BASE.checked_add(u32::try_from(idx).ok()?)?;
            let wide_label = encode_wide_label(Some(cb.label.as_str()))?;
            Some((control_id, cb.id.clone(), wide_label, cb.checked))
        })
        .collect()
}

struct Slot {
    result: Option<DialogOutcome>,
    waker: Option<Waker>,
    cancelled: bool,
    worker_alive: bool,
    /// Win32 thread ID of the STA worker currently running `IFileDialog::Show`, or `0` when idle.
    thread_id: u32,
}

impl Slot {
    fn new() -> Self {
        Self {
            result: None,
            waker: None,
            cancelled: false,
            worker_alive: false,
            thread_id: 0,
        }
    }
}

thread_local! {
    /// Set by `close_thread_window_proc` during a synchronous `EnumThreadWindows` walk so we can
    /// detect whether a visible dialog window received `WM_CLOSE` without any `lParam` pointer cast.
    static POSTED_CLOSE: Cell<bool> = const { Cell::new(false) };
}

unsafe extern "system" fn close_thread_window_proc(hwnd: HWND, _lparam: LPARAM) -> BOOL {
    // SAFETY: `hwnd` is a top-level window enumerated on the dedicated STA dialog worker thread.
    // Filtering with `IsWindowVisible` skips COM's hidden `OleMainThreadWndClass` message window
    // and targets only the visible `IFileDialog` window(s).
    if unsafe { IsWindowVisible(hwnd) }.as_bool() {
        let _ = unsafe { PostMessageW(Some(hwnd), WM_CLOSE, WPARAM(0), LPARAM(0)) };
        POSTED_CLOSE.with(|posted| posted.set(true));
    }
    BOOL(1)
}

/// Posts `WM_CLOSE` to every visible top-level window on Win32 thread `tid`. Returns `true` when
/// at least one visible dialog window was posted to.
fn close_visible_thread_dialogs(tid: u32) -> bool {
    if tid == 0 {
        return false;
    }
    POSTED_CLOSE.with(|posted| posted.set(false));
    // SAFETY: `close_thread_window_proc` does not dereference `lparam` and returns `BOOL(1)` to
    // visit all top-level windows on thread `tid`.
    let _ = unsafe { EnumThreadWindows(tid, Some(close_thread_window_proc), LPARAM(0)) };
    POSTED_CLOSE.with(Cell::get)
}

/// Closes any open `IFileDialog` belonging to `slot`. Attempts synchronously first; if the STA
/// worker is still inside `IFileDialog::Show` window creation (no visible HWND yet), retries
/// briefly off the UI thread until the dialog closes or completes.
fn cancel_dialog_slot(slot: &Arc<Mutex<Slot>>) {
    let (still_pending, worker_alive, tid) = {
        let mut guard = crate::sync::lock_unpoisoned(slot);
        guard.cancelled = true;
        (guard.result.is_none(), guard.worker_alive, guard.thread_id)
    };
    if !still_pending {
        return;
    }
    if tid != 0 && close_visible_thread_dialogs(tid) {
        return;
    }
    if !worker_alive {
        return;
    }
    // Worker is either still starting up or creating the COM dialog window; retry off the UI
    // thread without blocking the event loop.
    let slot = Arc::clone(slot);
    let _ = std::thread::Builder::new()
        .name("rune-file-dialog-cancel".into())
        .spawn(move || {
            for _ in 0..200 {
                let (pending, alive, tid) = {
                    let guard = crate::sync::lock_unpoisoned(&slot);
                    (guard.result.is_none(), guard.worker_alive, guard.thread_id)
                };
                if !pending || !alive {
                    return;
                }
                if tid != 0 && close_visible_thread_dialogs(tid) {
                    return;
                }
                std::thread::sleep(Duration::from_millis(10));
            }
        });
}

/// Future resolved when the background STA dialog thread completes. Dropping the future while
/// pending marks the slot cancelled and posts `WM_CLOSE` to the dialog's visible top-level window
/// on its dedicated STA worker thread so an explicit overlay/window hide never leaves an orphaned
/// picker on screen.
pub(super) struct DialogFuture {
    slot: Arc<Mutex<Slot>>,
    done: bool,
}

impl DialogFuture {
    fn from_slot(slot: Arc<Mutex<Slot>>) -> Self {
        Self { slot, done: false }
    }
}

impl Future for DialogFuture {
    type Output = DialogOutcome;

    fn poll(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Self::Output> {
        let this = self.get_mut();
        let mut guard = crate::sync::lock_unpoisoned(&this.slot);
        if let Some(result) = guard.result.take() {
            this.done = true;
            return Poll::Ready(result);
        }
        guard.waker = Some(cx.waker().clone());
        Poll::Pending
    }
}

impl Drop for DialogFuture {
    fn drop(&mut self) {
        if !self.done {
            cancel_dialog_slot(&self.slot);
        }
    }
}

fn complete_slot(slot: &Mutex<Slot>, outcome: DialogOutcome) {
    let waker = {
        let mut guard = crate::sync::lock_unpoisoned(slot);
        guard.worker_alive = false;
        guard.thread_id = 0;
        guard.result = Some(outcome);
        guard.waker.take()
    };
    if let Some(waker) = waker {
        waker.wake();
    }
}

#[cfg_attr(not(feature = "native-file-dialog"), allow(dead_code))]
fn cancelled_answer(kind: FileDialogKind, multiple: bool) -> DialogAnswer {
    match kind {
        FileDialogKind::Save => DialogAnswer::Saved(None),
        FileDialogKind::Open | FileDialogKind::Folder if multiple => DialogAnswer::Many(None),
        FileDialogKind::Open | FileDialogKind::Folder => DialogAnswer::Single(None),
    }
}

#[cfg(feature = "native-file-dialog")]
pub(super) async fn show(kind: FileDialogKind, options: FileDialogOptions) -> FileDialogResult {
    show_outcome(kind, false, options, None)
        .await
        .map(DialogAnswer::into_single)
}

#[cfg(feature = "native-file-dialog")]
pub(super) async fn show_files(options: FileDialogOptions) -> FileDialogFilesResult {
    show_outcome(FileDialogKind::Open, true, options, None)
        .await
        .map(DialogAnswer::into_many)
}

#[cfg(feature = "native-file-dialog")]
pub(super) async fn show_folders(options: FileDialogOptions) -> FileDialogFilesResult {
    show_outcome(FileDialogKind::Folder, true, options, None)
        .await
        .map(DialogAnswer::into_many)
}

#[cfg(feature = "native-file-dialog")]
pub(super) async fn show_save(options: FileDialogOptions) -> SaveFileDialogResult {
    show_outcome(FileDialogKind::Save, false, options, None)
        .await
        .map(DialogAnswer::into_save_choice)
}

#[cfg(feature = "native-file-dialog")]
pub(super) async fn show_choice(
    kind: FileDialogKind,
    multiple: bool,
    options: FileDialogOptions,
) -> FileDialogChoiceResult {
    let defaults = default_checked_ids(&options.checkboxes);
    let multiple = multiple && kind != FileDialogKind::Save;
    show_outcome(kind, multiple, options, None)
        .await
        .map(|ans| ans.into_choice(multiple, &defaults))
}

#[cfg(feature = "native-file-dialog")]
pub(super) fn show_outcome(
    kind: FileDialogKind,
    multiple: bool,
    options: FileDialogOptions,
    owner: Option<*mut c_void>,
) -> DialogFuture {
    let slot = Arc::new(Mutex::new(Slot::new()));
    crate::sync::lock_unpoisoned(&slot).worker_alive = true;
    let worker_slot = Arc::clone(&slot);
    let owner_addr = owner.map_or(0usize, |p| p as usize);
    let spawned = std::thread::Builder::new()
        .name("rune-file-dialog".into())
        .spawn(move || {
            let outcome = run_dialog(kind, multiple, &options, owner_addr, &worker_slot);
            complete_slot(&worker_slot, outcome);
        });
    if let Err(err) = spawned {
        complete_slot(
            &slot,
            Err(FileDialogError(format!("failed to start file dialog thread: {err}"))),
        );
    }
    DialogFuture::from_slot(slot)
}

/// Balances `CoInitializeEx` on the dialog's STA thread after all COM objects drop.
#[cfg_attr(not(feature = "native-file-dialog"), allow(dead_code))]
struct ComApartment(bool);

impl ComApartment {
    fn init() -> Result<Self, FileDialogError> {
        // SAFETY: initializes COM on this dedicated dialog worker thread.
        let hr = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE) };
        if hr.is_ok() {
            Ok(Self(true))
        } else {
            Err(FileDialogError(format!("COM initialization failed: {}", windows::core::Error::from(hr))))
        }
    }
}

impl Drop for ComApartment {
    fn drop(&mut self) {
        if self.0 {
            // SAFETY: balances the matching successful `CoInitializeEx` on this thread after all
            // COM interface pointers created inside `run_dialog` have been dropped.
            unsafe { CoUninitialize() };
        }
    }
}

#[cfg_attr(not(feature = "native-file-dialog"), allow(dead_code))]
#[cold]
#[inline(never)]
fn com_error(err: windows::core::Error) -> FileDialogError {
    FileDialogError(err.to_string())
}

/// Clears `slot.thread_id` on scope exit so cancellation never targets a recycled Win32 thread ID.
#[cfg_attr(not(feature = "native-file-dialog"), allow(dead_code))]
struct ThreadIdGuard<'a>(&'a Mutex<Slot>);

impl Drop for ThreadIdGuard<'_> {
    fn drop(&mut self) {
        crate::sync::lock_unpoisoned(self.0).thread_id = 0;
    }
}

#[cfg_attr(not(feature = "native-file-dialog"), allow(dead_code))]
fn register_dialog_thread(slot: &Mutex<Slot>) -> Option<ThreadIdGuard<'_>> {
    // SAFETY: `GetCurrentThreadId` has no preconditions.
    let tid = unsafe { windows_sys::Win32::System::Threading::GetCurrentThreadId() };
    let mut guard = crate::sync::lock_unpoisoned(slot);
    if guard.cancelled {
        return None;
    }
    guard.thread_id = tid;
    drop(guard);
    Some(ThreadIdGuard(slot))
}

#[cfg_attr(not(feature = "native-file-dialog"), allow(dead_code))]
fn run_dialog(
    kind: FileDialogKind,
    multiple: bool,
    options: &FileDialogOptions,
    owner_addr: usize,
    slot: &Mutex<Slot>,
) -> DialogOutcome {
    if crate::sync::lock_unpoisoned(slot).cancelled {
        return Ok(cancelled_answer(kind, multiple));
    }
    // Declare apartment guard first so it drops last (after all COM objects).
    let _com = ComApartment::init()?;
    let owner = HWND(owner_addr as *mut c_void);

    match kind {
        FileDialogKind::Open | FileDialogKind::Folder => {
            // SAFETY: STA COM is initialized on this thread.
            let open_dialog: IFileOpenDialog = unsafe {
                CoCreateInstance(&FileOpenDialog, None, CLSCTX_INPROC_SERVER).map_err(com_error)?
            };
            let dialog: IFileDialog = open_dialog.cast().map_err(com_error)?;
            // SAFETY: `dialog` is a live COM object created on this STA thread.
            let (_, checkboxes) = unsafe { configure_dialog(&dialog, kind, multiple, options)? };
            let Some(_tid_guard) = register_dialog_thread(slot) else {
                return Ok(cancelled_answer(kind, multiple));
            };
            // SAFETY: `owner` is either null or the parent window's HWND.
            match unsafe { dialog.Show(Some(owner)) } {
                Ok(()) => {}
                Err(err) if err.code() == ERROR_CANCELLED.to_hresult() => {
                    return Ok(cancelled_answer(kind, multiple));
                }
                Err(err) => return Err(com_error(err)),
            }
            // SAFETY: `dialog` completed with `S_OK` on this STA thread.
            let checked = unsafe { read_checkbox_states(&dialog, &checkboxes) };
            let paths = if multiple {
                // SAFETY: `open_dialog` completed with `S_OK`.
                let items = unsafe { open_dialog.GetResults().map_err(com_error)? };
                // SAFETY: `items` is a live `IShellItemArray` on this STA thread.
                let count = unsafe { items.GetCount().map_err(com_error)? };
                let mut paths = Vec::with_capacity(count as usize);
                for index in 0..count {
                    // SAFETY: `index < count` on the live `IShellItemArray`.
                    let item = unsafe { items.GetItemAt(index).map_err(com_error)? };
                    // SAFETY: `item` is a live `IShellItem` on this STA thread.
                    paths.push(unsafe { shell_item_path(&item)? });
                }
                paths
            } else {
                // SAFETY: `dialog` completed with `S_OK`.
                let item = unsafe { dialog.GetResult().map_err(com_error)? };
                // SAFETY: `item` is a live `IShellItem` on this STA thread.
                vec![unsafe { shell_item_path(&item)? }]
            };
            Ok(DialogAnswer::Choice(Some(FileDialogChoice {
                paths,
                filter_index: None,
                checked,
            })))
        }
        FileDialogKind::Save => {
            // SAFETY: STA COM is initialized on this thread.
            let save_dialog: IFileSaveDialog = unsafe {
                CoCreateInstance(&FileSaveDialog, None, CLSCTX_INPROC_SERVER).map_err(com_error)?
            };
            let dialog: IFileDialog = save_dialog.cast().map_err(com_error)?;
            // SAFETY: `dialog` is a live COM object created on this STA thread.
            let (original_indices, checkboxes) =
                unsafe { configure_dialog(&dialog, kind, false, options)? };
            let Some(_tid_guard) = register_dialog_thread(slot) else {
                return Ok(cancelled_answer(kind, false));
            };
            // SAFETY: `owner` is either null or the parent window's HWND.
            match unsafe { dialog.Show(Some(owner)) } {
                Ok(()) => {}
                Err(err) if err.code() == ERROR_CANCELLED.to_hresult() => {
                    return Ok(DialogAnswer::Saved(None));
                }
                Err(err) => return Err(com_error(err)),
            }
            // SAFETY: `dialog` completed with `S_OK`.
            let item = unsafe { dialog.GetResult().map_err(com_error)? };
            // SAFETY: `item` is a live `IShellItem` on this STA thread.
            let path = unsafe { shell_item_path(&item)? };
            let filter_index = if original_indices.is_empty() {
                None
            } else {
                // SAFETY: `dialog` completed with `S_OK` after `SetFileTypes` succeeded.
                unsafe { dialog.GetFileTypeIndex().ok() }
                    .and_then(|idx| resolve_filter_index(idx, &original_indices))
            };
            // SAFETY: `dialog` completed with `S_OK` on this STA thread.
            let checked = unsafe { read_checkbox_states(&dialog, &checkboxes) };
            Ok(DialogAnswer::Choice(Some(FileDialogChoice {
                paths: vec![path],
                filter_index,
                checked,
            })))
        }
    }
}

#[cfg_attr(not(feature = "native-file-dialog"), allow(dead_code))]
unsafe fn read_checkbox_states(
    dialog: &IFileDialog,
    checkboxes: &[(u32, String, bool)],
) -> Vec<String> {
    if checkboxes.is_empty() {
        return Vec::new();
    }
    let customize = dialog.cast::<IFileDialogCustomize>().ok();
    let mut checked = Vec::new();
    for (control_id, id, default_checked) in checkboxes {
        // SAFETY: `dialog` is a live STA COM dialog on which `control_id` was added.
        let is_on = customize
            .as_ref()
            .and_then(|c| unsafe { c.GetCheckButtonState(*control_id).ok() })
            .map_or(*default_checked, BOOL::as_bool);
        if is_on {
            checked.push(id.clone());
        }
    }
    checked
}

#[cfg_attr(not(feature = "native-file-dialog"), allow(dead_code))]
unsafe fn configure_dialog(
    dialog: &IFileDialog,
    kind: FileDialogKind,
    multiple: bool,
    options: &FileDialogOptions,
) -> Result<(Vec<usize>, Vec<(u32, String, bool)>), FileDialogError> {
    let mut original_indices = Vec::new();
    let formatted_checkboxes = format_checkboxes(options);
    let mut configured_checkboxes = Vec::with_capacity(formatted_checkboxes.len());
    // SAFETY: caller guarantees STA COM and a live `IFileDialog`.
    unsafe {
        let base = dialog.GetOptions().map_err(com_error)?;
        let flags = dialog_options(base, kind, multiple, options);
        dialog.SetOptions(flags).map_err(com_error)?;

        if !options.title.is_empty() && !options.title.contains('\0') {
            dialog.SetTitle(&HSTRING::from(&options.title)).map_err(com_error)?;
        }
        if let Some(ok_label) = encode_wide_label(options.confirm_label.as_deref()) {
            dialog.SetOkButtonLabel(PCWSTR(ok_label.as_ptr())).map_err(com_error)?;
        }
        if let Some(name_label) = encode_wide_label(options.name_field_label.as_deref()) {
            dialog.SetFileNameLabel(PCWSTR(name_label.as_ptr())).map_err(com_error)?;
        }

        if let Some(dir) = options.directory.as_deref().and_then(format_directory)
            && let Ok(folder) = SHCreateItemFromParsingName::<_, _, IShellItem>(&HSTRING::from(&dir), None)
        {
            dialog.SetFolder(&folder).map_err(com_error)?;
        }

        if kind != FileDialogKind::Folder {
            if let Some(name) = options
                .file_name
                .as_deref()
                .filter(|s| !s.is_empty() && !s.contains('\0'))
            {
                dialog.SetFileName(&HSTRING::from(name)).map_err(com_error)?;
            }

            let formatted = format_filters_indexed(options);
            if !formatted.is_empty() {
                original_indices.reserve(formatted.len());
                let wide: Vec<(HSTRING, HSTRING)> = formatted
                    .iter()
                    .map(|(idx, label, spec)| {
                        original_indices.push(*idx);
                        (HSTRING::from(label), HSTRING::from(spec))
                    })
                    .collect();
                let specs: Vec<COMDLG_FILTERSPEC> = wide
                    .iter()
                    .map(|(label, spec)| COMDLG_FILTERSPEC {
                        pszName: PCWSTR(label.as_ptr()),
                        pszSpec: PCWSTR(spec.as_ptr()),
                    })
                    .collect();
                dialog.SetFileTypes(&specs).map_err(com_error)?;
                dialog.SetFileTypeIndex(1).map_err(com_error)?;
            }

            if kind == FileDialogKind::Save
                && let Some(ext) = default_save_extension(options)
            {
                dialog.SetDefaultExtension(&HSTRING::from(&ext)).map_err(com_error)?;
            }
        }

        if !formatted_checkboxes.is_empty() {
            let customize = dialog.cast::<IFileDialogCustomize>().ok();
            for (control_id, id, wide_label, initial) in formatted_checkboxes {
                if let Some(ref c) = customize {
                    c.AddCheckButton(control_id, PCWSTR(wide_label.as_ptr()), initial)
                        .map_err(com_error)?;
                }
                configured_checkboxes.push((control_id, id, initial));
            }
        }
    }
    Ok((original_indices, configured_checkboxes))
}

#[cfg_attr(not(feature = "native-file-dialog"), allow(dead_code))]
unsafe fn shell_item_path(item: &IShellItem) -> Result<PathBuf, FileDialogError> {
    struct CoTaskMemGuard(PWSTR);
    impl Drop for CoTaskMemGuard {
        fn drop(&mut self) {
            // SAFETY: `self.0` was allocated by `IShellItem::GetDisplayName`.
            unsafe { CoTaskMemFree(Some(self.0.0.cast())) };
        }
    }
    // SAFETY: caller guarantees STA COM and a live `IShellItem`.
    let raw = unsafe { item.GetDisplayName(SIGDN_FILESYSPATH).map_err(com_error)? };
    let _guard = CoTaskMemGuard(raw);
    // SAFETY: `raw` is a NUL-terminated UTF-16 string valid until `_guard` drops.
    let wide = unsafe { raw.as_wide() };
    Ok(PathBuf::from(OsString::from_wide(wide)))
}
