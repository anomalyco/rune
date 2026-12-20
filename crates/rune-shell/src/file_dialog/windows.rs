//! Native Windows file dialogs via the Shell Common Item Dialog COM APIs
//! (`IFileOpenDialog` and `IFileSaveDialog`).
//!
//! Each dialog runs on its own STA thread so the winit event loop never blocks while the modal
//! dialog is up. Using `IFileDialog` directly lets Rune map `FileDialogOptions::add_to_recent`
//! to `FOS_DONTADDTORECENT`, `confirm_label` to `SetOkButtonLabel`, and `name_field_label` to
//! `SetFileNameLabel`.

#![allow(unsafe_code)]

use std::cell::{Cell, RefCell};
#[cfg(feature = "native-file-dialog")]
use std::ffi::c_void;
use std::fmt::Write as _;
use std::future::Future;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::{Arc, Mutex, Weak};
use std::task::{Context, Poll, Waker};
use std::time::Duration;

use std::ptr;

use rune_core::com::{ComPtr, HResult, co_create};
use rune_core::text::encode_wide_nul;
use rune_win32::Win32::Foundation::{ERROR_CANCELLED, HWND, LPARAM, LRESULT, WPARAM};
use rune_win32::Win32::System::Com::CLSCTX_INPROC_SERVER;
use rune_win32::Win32::UI::Shell::Common::COMDLG_FILTERSPEC;
use rune_win32::Win32::UI::Shell::{
    FILEOPENDIALOGOPTIONS, FOS_ALLOWMULTISELECT, FOS_DONTADDTORECENT, FOS_FORCEFILESYSTEM,
    FOS_PICKFOLDERS, SIGDN_FILESYSPATH,
};
use rune_win32::Win32::UI::WindowsAndMessaging::{
    CallNextHookEx, EnumThreadWindows, HCBT_ACTIVATE, HHOOK, IsWindowVisible, PostMessageW,
    SetWindowsHookExW, UnhookWindowsHookEx, WH_CBT, WM_CLOSE,
};
use rune_win32::core::BOOL;

use crate::platform::win32::win_com::shell::{
    CLSID_FILE_OPEN_DIALOG, CLSID_FILE_SAVE_DIALOG, IFileDialog, IFileDialogCustomize,
    IFileOpenDialog, IFileSaveDialog, IShellItem, IShellItemArray, create_shell_item_from_path,
};
use crate::platform::win32::win_com::{CoTaskMemWide, ComGuard, take_out_ptr};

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
#[cfg(any(test, feature = "test-hooks"))]
#[allow(unused_imports)] use super::SaveFileChoice;


/// Computes the `FILEOPENDIALOGOPTIONS` mask for `kind`, `multiple`, and `options` on top of the
/// dialog's default `base` flags returned by `IFileDialog::GetOptions`.
#[doc(hidden)] pub fn dialog_options(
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
#[doc(hidden)] pub fn format_filters_indexed(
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
#[cfg(any(test, feature = "test-hooks"))]
#[doc(hidden)] pub fn format_filters(options: &FileDialogOptions) -> Vec<(String, String)> {
    format_filters_indexed(options)
        .into_iter()
        .map(|(_, label, spec)| (label, spec))
        .collect()
}

/// Maps a 1-based Win32 `IFileDialog::GetFileTypeIndex` value back to the zero-based index in
/// [`FileDialogOptions::filters`], returning `None` for `0` (unset) or out-of-range values.
#[doc(hidden)] pub fn resolve_filter_index(com_index: u32, original_indices: &[usize]) -> Option<usize> {
    let zero_based = usize::try_from(com_index.checked_sub(1)?).ok()?;
    original_indices.get(zero_based).copied()
}

/// Returns the first concrete (non-wildcard, non-MIME) extension from `options.filters` for
/// `IFileDialog::SetDefaultExtension` on Save dialogs.
#[doc(hidden)] pub fn default_save_extension(options: &FileDialogOptions) -> Option<String> {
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
#[doc(hidden)] pub fn format_directory(path: &Path) -> Option<String> {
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
#[doc(hidden)] pub fn encode_wide_label(label: Option<&str>) -> Option<Vec<u16>> {
    let text = label.filter(|s| !s.trim().is_empty() && !s.contains('\0'))?;
    Some(rune_core::text::encode_wide_nul(text))
}

/// First Win32 `IFileDialogCustomize` control ID allocated for [`FileDialogOptions::checkboxes`].
#[doc(hidden)] pub const CHECKBOX_CONTROL_BASE: u32 = 1000;

/// Formats usable [`FileDialogOptions::checkboxes`] into `(control_id, id, wide_label, checked)`
/// tuples for `IFileDialogCustomize::AddCheckButton`.
#[doc(hidden)] pub fn format_checkboxes(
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

#[doc(hidden)] pub struct Slot {
    #[doc(hidden)] pub result: Option<DialogOutcome>,
    #[doc(hidden)] pub waker: Option<Waker>,
    #[doc(hidden)] pub cancelled: bool,
    #[doc(hidden)] pub worker_alive: bool,
    /// Win32 thread ID of the STA worker currently running `IFileDialog::Show`, or `0` when idle.
    #[doc(hidden)] pub thread_id: u32,
    /// Address of the active top-level dialog `HWND` recorded by `WH_CBT`, or `0` when none.
    #[doc(hidden)] pub dialog_hwnd: usize,
    /// Set only if `SetWindowsHookExW(WH_CBT)` returned null so cancel falls back to polling.
    #[doc(hidden)] pub hook_failed: bool,
}

impl Slot {
    #[doc(hidden)] pub fn new() -> Self {
        Self { result: None, waker: None, cancelled: false, worker_alive: false, thread_id: 0, dialog_hwnd: 0, hook_failed: false }
    }
}

thread_local! {
    /// Set by `close_thread_window_proc` during a synchronous `EnumThreadWindows` walk so we can
    /// detect whether a visible dialog window received `WM_CLOSE` without any `lParam` pointer cast.
    #[doc(hidden)] pub static POSTED_CLOSE: Cell<bool> = const { Cell::new(false) };
    /// Weak handle to the active dialog slot for the current STA worker's `WH_CBT` hook.
    #[cfg_attr(not(feature = "native-file-dialog"), allow(dead_code))]
    static ACTIVE_DIALOG_SLOT: RefCell<Option<Weak<Mutex<Slot>>>> = const { RefCell::new(None) };
}

#[doc(hidden)] pub unsafe extern "system" fn close_thread_window_proc(hwnd: HWND, _lparam: LPARAM) -> BOOL {
    // SAFETY: `hwnd` is a top-level window enumerated on the dedicated STA dialog worker thread.
    // Filtering with `IsWindowVisible` skips COM's hidden `OleMainThreadWndClass` message window
    // and targets only the visible `IFileDialog` window(s).
    if unsafe { IsWindowVisible(hwnd) } != 0 {
        // SAFETY: `hwnd` is a live visible dialog window owned by this worker thread.
        let _ = unsafe { PostMessageW(hwnd, WM_CLOSE, 0, 0) };
        POSTED_CLOSE.with(|posted| posted.set(true));
    }
    1
}

/// Posts `WM_CLOSE` to every visible top-level window on Win32 thread `tid`. Returns `true` when
/// at least one visible dialog window was posted to.
#[doc(hidden)] pub fn close_visible_thread_dialogs(tid: u32) -> bool {
    if tid == 0 {
        return false;
    }
    POSTED_CLOSE.with(|posted| posted.set(false));
    // SAFETY: `close_thread_window_proc` does not dereference `lparam` and returns `1` to
    // visit all top-level windows on thread `tid`.
    let _ = unsafe { EnumThreadWindows(tid, Some(close_thread_window_proc), 0) };
    POSTED_CLOSE.with(Cell::get)
}

/// Win32 `WinUser.h` `HCBT_DESTROYWND` hook code (omitted from `rune-win32`).
#[cfg_attr(not(feature = "native-file-dialog"), allow(dead_code))]
const HCBT_DESTROYWND: i32 = 4;

#[cfg_attr(not(feature = "native-file-dialog"), allow(dead_code))]
unsafe extern "system" fn cbt_dialog_proc(code: i32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    if code == HCBT_ACTIVATE as i32 || code == HCBT_DESTROYWND {
        let _ok = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let slot = ACTIVE_DIALOG_SLOT
                .try_with(|c| c.try_borrow().ok().and_then(|w| w.as_ref().and_then(Weak::upgrade)))
                .ok().flatten();
            let Some(slot) = slot else { return };
            let mut guard = crate::sync::lock_unpoisoned(&slot);
            if code == HCBT_DESTROYWND {
                if wparam != 0 && guard.dialog_hwnd == wparam { guard.dialog_hwnd = 0; }
                return;
            }
            if guard.dialog_hwnd == 0 && wparam != 0 { guard.dialog_hwnd = wparam; }
            if guard.cancelled && wparam != 0 {
                // SAFETY: `wparam` is the top-level `HWND` activating on this STA thread;
                // `PostMessageW` is asynchronous and never blocks or re-enters.
                let _ = unsafe { PostMessageW(ptr::without_provenance_mut(wparam), WM_CLOSE, 0, 0) };
            }
        })).is_ok();
    }
    // SAFETY: forward unconditionally per the Win32 `CBTProc` contract (`hhk` is ignored).
    unsafe { CallNextHookEx(ptr::null_mut(), code, wparam, lparam) }
}

/// Closes any open `IFileDialog` belonging to `slot`. Aborts before `Show` when not yet shown,
/// posts `WM_CLOSE` asynchronously via the recorded `WH_CBT` `HWND` (or visible thread windows),
/// and spawns a bounded retry thread only if `SetWindowsHookExW(WH_CBT)` failed.
#[doc(hidden)] pub fn cancel_dialog_slot(slot: &Arc<Mutex<Slot>>) {
    let (pending, alive, hook_failed, tid, posted) = {
        let mut guard = crate::sync::lock_unpoisoned(slot);
        guard.cancelled = true;
        let pending = guard.result.is_none();
        let posted = if pending && guard.dialog_hwnd != 0 {
            let hwnd: HWND = ptr::without_provenance_mut(guard.dialog_hwnd);
            // SAFETY: holding `guard` serializes against `HCBT_DESTROYWND` and
            // `ThreadIdGuard::drop`, preventing `HWND` recycling; `PostMessageW` is async.
            unsafe { PostMessageW(hwnd, WM_CLOSE, 0, 0) != 0 }
        } else { false };
        (pending, guard.worker_alive, guard.hook_failed, guard.thread_id, posted)
    };
    if !pending || posted || (tid != 0 && close_visible_thread_dialogs(tid)) || !alive || !hook_failed {
        return;
    }
    let slot = Arc::clone(slot);
    drop(std::thread::Builder::new().name("rune-file-dialog-cancel".into()).spawn(move || {
        for _ in 0..200 {
            let (p, a, t) = {
                let g = crate::sync::lock_unpoisoned(&slot);
                (g.result.is_none(), g.worker_alive, g.thread_id)
            };
            if !p || !a || (t != 0 && close_visible_thread_dialogs(t)) { return; }
            std::thread::sleep(Duration::from_millis(10));
        }
    }));
}

/// Future resolved when the background STA dialog thread completes. Dropping the future while
/// pending marks the slot cancelled and posts `WM_CLOSE` to the dialog's visible top-level window
/// on its dedicated STA worker thread so an explicit overlay/window hide never leaves an orphaned
/// picker on screen.
#[doc(hidden)] pub struct DialogFuture {
    #[doc(hidden)] pub slot: Arc<Mutex<Slot>>,
    #[doc(hidden)] pub done: bool,
}

impl DialogFuture {
    #[doc(hidden)] pub fn from_slot(slot: Arc<Mutex<Slot>>) -> Self {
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

#[doc(hidden)] pub fn complete_slot(slot: &Mutex<Slot>, outcome: DialogOutcome) {
    let waker = {
        let mut guard = crate::sync::lock_unpoisoned(slot);
        guard.worker_alive = false;
        guard.thread_id = 0;
        guard.dialog_hwnd = 0;
        guard.hook_failed = false;
        guard.result = Some(outcome);
        guard.waker.take()
    };
    if let Some(waker) = waker {
        waker.wake();
    }
}

#[cfg_attr(not(feature = "native-file-dialog"), allow(dead_code))]
#[doc(hidden)] pub fn cancelled_answer(kind: FileDialogKind, multiple: bool) -> DialogAnswer {
    match kind {
        FileDialogKind::Save => DialogAnswer::Saved(None),
        FileDialogKind::Open | FileDialogKind::Folder if multiple => DialogAnswer::Many(None),
        FileDialogKind::Open | FileDialogKind::Folder => DialogAnswer::Single(None),
    }
}

#[cfg(feature = "native-file-dialog")]
#[doc(hidden)] pub async fn show(kind: FileDialogKind, options: FileDialogOptions) -> FileDialogResult {
    show_outcome(kind, false, options, None)
        .await
        .map(DialogAnswer::into_single)
}

#[cfg(feature = "native-file-dialog")]
#[doc(hidden)] pub async fn show_files(options: FileDialogOptions) -> FileDialogFilesResult {
    show_outcome(FileDialogKind::Open, true, options, None)
        .await
        .map(DialogAnswer::into_many)
}

#[cfg(feature = "native-file-dialog")]
#[doc(hidden)] pub async fn show_folders(options: FileDialogOptions) -> FileDialogFilesResult {
    show_outcome(FileDialogKind::Folder, true, options, None)
        .await
        .map(DialogAnswer::into_many)
}

#[cfg(feature = "native-file-dialog")]
#[doc(hidden)] pub async fn show_save(options: FileDialogOptions) -> SaveFileDialogResult {
    show_outcome(FileDialogKind::Save, false, options, None)
        .await
        .map(DialogAnswer::into_save_choice)
}

#[cfg(feature = "native-file-dialog")]
#[doc(hidden)] pub async fn show_choice(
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
#[doc(hidden)] pub fn show_outcome(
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
#[doc(hidden)] pub struct ComApartment {
    #[doc(hidden)] pub _guard: ComGuard,
}

impl ComApartment {
    #[doc(hidden)] pub fn init() -> Result<Self, FileDialogError> {
        ComGuard::enter_sta_no_dde()
            .map(|_guard| Self { _guard })
            .map_err(|hr| FileDialogError(format!("COM initialization failed: {hr}")))
    }
}

#[cfg_attr(not(feature = "native-file-dialog"), allow(dead_code))]
#[cold]
#[inline(never)]
#[doc(hidden)] pub fn com_error(err: HResult) -> FileDialogError {
    FileDialogError(err.to_string())
}

#[cfg_attr(not(feature = "native-file-dialog"), allow(dead_code))]
fn restore_active_slot(prev: Option<Weak<Mutex<Slot>>>) {
    let _ok = ACTIVE_DIALOG_SLOT.try_with(|c| if let Ok(mut cur) = c.try_borrow_mut() { *cur = prev; }).is_ok();
}

/// Unhooks `WH_CBT`, restores TLS `Weak` slot, and clears `slot` thread/HWND tracking on drop.
#[cfg_attr(not(feature = "native-file-dialog"), allow(dead_code))]
struct ThreadIdGuard { slot: Arc<Mutex<Slot>>, hook: HHOOK, prev_slot: Option<Weak<Mutex<Slot>>> }

impl Drop for ThreadIdGuard {
    fn drop(&mut self) {
        if !self.hook.is_null() {
            // SAFETY: `self.hook` was returned by `SetWindowsHookExW` on this thread (`!Send`).
            let _ = unsafe { UnhookWindowsHookEx(self.hook) };
            restore_active_slot(self.prev_slot.take());
        }
        let mut guard = crate::sync::lock_unpoisoned(&self.slot);
        guard.thread_id = 0;
        guard.dialog_hwnd = 0;
        guard.hook_failed = false;
    }
}

#[cfg_attr(not(feature = "native-file-dialog"), allow(dead_code))]
fn register_dialog_thread(slot: &Arc<Mutex<Slot>>) -> Option<ThreadIdGuard> {
    if crate::sync::lock_unpoisoned(slot).cancelled { return None; }
    // SAFETY: `GetCurrentThreadId` has no preconditions.
    let tid = unsafe { rune_win32::Win32::System::Threading::GetCurrentThreadId() };
    let installed = ACTIVE_DIALOG_SLOT
        .try_with(|c| c.try_borrow_mut().ok().map(|mut cur| cur.replace(Arc::downgrade(slot))))
        .ok().flatten();
    let (hook, prev_slot) = match installed {
        Some(prev) => {
            // SAFETY: `tid` is this thread and `cbt_dialog_proc` is a valid hook proc in this
            // module; TLS holds only a `Weak<Mutex<Slot>>` (safe even if forgotten) and `Drop`
            // unhooks and restores `prev`.
            let h = unsafe { SetWindowsHookExW(WH_CBT, Some(cbt_dialog_proc), ptr::null_mut(), tid) };
            if h.is_null() { restore_active_slot(prev); (ptr::null_mut(), None) } else { (h, prev) }
        }
        None => (ptr::null_mut(), None),
    };
    let tid_guard = ThreadIdGuard { slot: Arc::clone(slot), hook, prev_slot };
    let cancelled = {
        let mut guard = crate::sync::lock_unpoisoned(slot);
        if !guard.cancelled { guard.thread_id = tid; guard.dialog_hwnd = 0; guard.hook_failed = hook.is_null(); }
        guard.cancelled
    };
    (!cancelled).then_some(tid_guard)
}

#[cfg_attr(not(feature = "native-file-dialog"), allow(dead_code))]
#[doc(hidden)] pub fn run_dialog(
    kind: FileDialogKind,
    multiple: bool,
    options: &FileDialogOptions,
    owner_addr: usize,
    slot: &Arc<Mutex<Slot>>,
) -> DialogOutcome {
    if crate::sync::lock_unpoisoned(slot).cancelled {
        return Ok(cancelled_answer(kind, multiple));
    }
    // Declare apartment guard first so it drops last (after all COM objects).
    let _com = ComApartment::init()?;
    let owner = owner_addr as HWND;
    let cancelled_hr = HResult::from_win32(ERROR_CANCELLED);

    match kind {
        FileDialogKind::Open | FileDialogKind::Folder => {
            // SAFETY: STA COM is initialized on this thread.
            let open_dialog: ComPtr<IFileOpenDialog> = unsafe {
                co_create(&CLSID_FILE_OPEN_DIALOG, CLSCTX_INPROC_SERVER).map_err(com_error)?
            };
            let dialog: ComPtr<IFileDialog> = open_dialog.cast().map_err(com_error)?;
            // SAFETY: `dialog` is a live COM object created on this STA thread.
            let (_, checkboxes) = unsafe { configure_dialog(&dialog, kind, multiple, options)? };
            let Some(tid_guard) = register_dialog_thread(slot) else {
                return Ok(cancelled_answer(kind, multiple));
            };
            // SAFETY: `owner` is either null or the parent window's HWND.
            let show_hr = unsafe { (dialog.vtbl().base.Show)(dialog.as_raw(), owner) };
            drop(tid_guard);
            if show_hr == cancelled_hr {
                return Ok(cancelled_answer(kind, multiple));
            }
            show_hr.ok().map_err(com_error)?;
            // SAFETY: `dialog` completed with `S_OK` on this STA thread.
            let checked = unsafe { read_checkbox_states(&dialog, &checkboxes) };
            let paths = if multiple {
                let mut items_raw = ptr::null_mut();
                // SAFETY: `open_dialog` completed with `S_OK`.
                let items: ComPtr<IShellItemArray> = unsafe {
                    take_out_ptr((open_dialog.vtbl().GetResults)(open_dialog.as_raw(), &mut items_raw), items_raw)
                        .map_err(com_error)?
                };
                let mut count = 0u32;
                // SAFETY: `items` is a live `IShellItemArray` on this STA thread.
                unsafe { (items.vtbl().GetCount)(items.as_raw(), &mut count) }.ok().map_err(com_error)?;
                let mut paths = Vec::with_capacity(count as usize);
                for index in 0..count {
                    let mut item_raw = ptr::null_mut();
                    // SAFETY: `index < count` on the live `IShellItemArray`.
                    let item: ComPtr<IShellItem> = unsafe {
                        take_out_ptr((items.vtbl().GetItemAt)(items.as_raw(), index, &mut item_raw), item_raw)
                            .map_err(com_error)?
                    };
                    // SAFETY: `item` is a live `IShellItem` on this STA thread.
                    paths.push(unsafe { shell_item_path(&item)? });
                }
                paths
            } else {
                let mut item_raw = ptr::null_mut();
                // SAFETY: `dialog` completed with `S_OK`.
                let item: ComPtr<IShellItem> = unsafe {
                    take_out_ptr((dialog.vtbl().GetResult)(dialog.as_raw(), &mut item_raw), item_raw)
                        .map_err(com_error)?
                };
                // SAFETY: `item` is a live `IShellItem` on this STA thread.
                vec![unsafe { shell_item_path(&item)? }]
            };
            Ok(DialogAnswer::Choice(Some(FileDialogChoice::from_parts(paths, None, checked))))
        }
        FileDialogKind::Save => {
            // SAFETY: STA COM is initialized on this thread.
            let save_dialog: ComPtr<IFileSaveDialog> = unsafe {
                co_create(&CLSID_FILE_SAVE_DIALOG, CLSCTX_INPROC_SERVER).map_err(com_error)?
            };
            let dialog: ComPtr<IFileDialog> = save_dialog.cast().map_err(com_error)?;
            // SAFETY: `dialog` is a live COM object created on this STA thread.
            let (original_indices, checkboxes) =
                unsafe { configure_dialog(&dialog, kind, false, options)? };
            let Some(tid_guard) = register_dialog_thread(slot) else {
                return Ok(cancelled_answer(kind, false));
            };
            // SAFETY: `owner` is either null or the parent window's HWND.
            let show_hr = unsafe { (dialog.vtbl().base.Show)(dialog.as_raw(), owner) };
            drop(tid_guard);
            if show_hr == cancelled_hr {
                return Ok(DialogAnswer::Saved(None));
            }
            show_hr.ok().map_err(com_error)?;
            let mut item_raw = ptr::null_mut();
            // SAFETY: `dialog` completed with `S_OK`.
            let item: ComPtr<IShellItem> = unsafe {
                take_out_ptr((dialog.vtbl().GetResult)(dialog.as_raw(), &mut item_raw), item_raw)
                    .map_err(com_error)?
            };
            // SAFETY: `item` is a live `IShellItem` on this STA thread.
            let path = unsafe { shell_item_path(&item)? };
            let filter_index = if original_indices.is_empty() {
                None
            } else {
                let mut idx = 0u32;
                // SAFETY: `dialog` completed with `S_OK` after `SetFileTypes` succeeded.
                unsafe { (dialog.vtbl().GetFileTypeIndex)(dialog.as_raw(), &mut idx) }
                    .ok()
                    .ok()
                    .and_then(|()| resolve_filter_index(idx, &original_indices))
            };
            // SAFETY: `dialog` completed with `S_OK` on this STA thread.
            let checked = unsafe { read_checkbox_states(&dialog, &checkboxes) };
            Ok(DialogAnswer::Choice(Some(FileDialogChoice::from_parts(vec![path], filter_index, checked))))
        }
    }
}

#[cfg_attr(not(feature = "native-file-dialog"), allow(dead_code))]
#[doc(hidden)] pub unsafe fn read_checkbox_states(
    dialog: &ComPtr<IFileDialog>,
    checkboxes: &[(u32, String, bool)],
) -> Vec<String> {
    if checkboxes.is_empty() {
        return Vec::new();
    }
    let customize = dialog.cast::<IFileDialogCustomize>().ok();
    let mut checked = Vec::new();
    for (control_id, id, default_checked) in checkboxes {
        let is_on = customize
            .as_ref()
            .and_then(|c| {
                let mut state: BOOL = 0;
                // SAFETY: `c` is a live STA `IFileDialogCustomize` on which `control_id` was added.
                unsafe { (c.vtbl().GetCheckButtonState)(c.as_raw(), *control_id, &mut state) }
                    .ok()
                    .ok()
                    .map(|()| state != 0)
            })
            .unwrap_or(*default_checked);
        if is_on {
            checked.push(id.clone());
        }
    }
    checked
}

#[cfg_attr(not(feature = "native-file-dialog"), allow(dead_code))]
#[doc(hidden)] pub unsafe fn configure_dialog(
    dialog: &ComPtr<IFileDialog>,
    kind: FileDialogKind,
    multiple: bool,
    options: &FileDialogOptions,
) -> Result<(Vec<usize>, Vec<(u32, String, bool)>), FileDialogError> {
    let mut original_indices = Vec::new();
    let formatted_checkboxes = format_checkboxes(options);
    let mut configured_checkboxes = Vec::with_capacity(formatted_checkboxes.len());
    // SAFETY: caller guarantees STA COM and a live `IFileDialog`.
    unsafe {
        let mut base: FILEOPENDIALOGOPTIONS = 0;
        (dialog.vtbl().GetOptions)(dialog.as_raw(), &mut base).ok().map_err(com_error)?;
        let flags = dialog_options(base, kind, multiple, options);
        (dialog.vtbl().SetOptions)(dialog.as_raw(), flags).ok().map_err(com_error)?;

        if !options.title.is_empty() && !options.title.contains('\0') {
            let w = encode_wide_nul(&options.title);
            (dialog.vtbl().SetTitle)(dialog.as_raw(), w.as_ptr()).ok().map_err(com_error)?;
        }
        if let Some(ok_label) = encode_wide_label(options.confirm_label.as_deref()) {
            (dialog.vtbl().SetOkButtonLabel)(dialog.as_raw(), ok_label.as_ptr()).ok().map_err(com_error)?;
        }
        if let Some(name_label) = encode_wide_label(options.name_field_label.as_deref()) {
            (dialog.vtbl().SetFileNameLabel)(dialog.as_raw(), name_label.as_ptr()).ok().map_err(com_error)?;
        }

        if let Some(dir) = options.directory.as_deref().and_then(format_directory)
            && let Ok(folder) = create_shell_item_from_path(&encode_wide_nul(&dir))
        {
            // Match `create_shell_item_from_path` above: fall back to Windows's default folder if rejected.
            let _ = (dialog.vtbl().SetFolder)(dialog.as_raw(), folder.as_raw());
        }

        if kind != FileDialogKind::Folder {
            if let Some(name) = options
                .file_name
                .as_deref()
                .filter(|s| !s.is_empty() && !s.contains('\0'))
            {
                let w = encode_wide_nul(name);
                (dialog.vtbl().SetFileName)(dialog.as_raw(), w.as_ptr()).ok().map_err(com_error)?;
            }

            let formatted = format_filters_indexed(options);
            if !formatted.is_empty() {
                original_indices.reserve(formatted.len());
                let wide: Vec<(Vec<u16>, Vec<u16>)> = formatted
                    .iter()
                    .map(|(idx, label, spec)| {
                        original_indices.push(*idx);
                        (encode_wide_nul(label), encode_wide_nul(spec))
                    })
                    .collect();
                let specs: Vec<COMDLG_FILTERSPEC> = wide
                    .iter()
                    .map(|(label, spec)| COMDLG_FILTERSPEC {
                        pszName: label.as_ptr(),
                        pszSpec: spec.as_ptr(),
                    })
                    .collect();
                (dialog.vtbl().SetFileTypes)(dialog.as_raw(), specs.len() as u32, specs.as_ptr())
                    .ok()
                    .map_err(com_error)?;
                (dialog.vtbl().SetFileTypeIndex)(dialog.as_raw(), 1).ok().map_err(com_error)?;
            }

            if kind == FileDialogKind::Save
                && let Some(ext) = default_save_extension(options)
            {
                let w = encode_wide_nul(&ext);
                (dialog.vtbl().SetDefaultExtension)(dialog.as_raw(), w.as_ptr())
                    .ok()
                    .map_err(com_error)?;
            }
        }

        if !formatted_checkboxes.is_empty() {
            let customize = dialog.cast::<IFileDialogCustomize>().ok();
            for (control_id, id, wide_label, initial) in formatted_checkboxes {
                if let Some(ref c) = customize {
                    (c.vtbl().AddCheckButton)(
                        c.as_raw(),
                        control_id,
                        wide_label.as_ptr(),
                        BOOL::from(initial),
                    )
                    .ok()
                    .map_err(com_error)?;
                }
                configured_checkboxes.push((control_id, id, initial));
            }
        }
    }
    Ok((original_indices, configured_checkboxes))
}

#[cfg_attr(not(feature = "native-file-dialog"), allow(dead_code))]
#[doc(hidden)] pub unsafe fn shell_item_path(item: &ComPtr<IShellItem>) -> Result<PathBuf, FileDialogError> {
    let mut raw = ptr::null_mut();
    // SAFETY: caller guarantees STA COM and a live `IShellItem`.
    unsafe { (item.vtbl().GetDisplayName)(item.as_raw(), SIGDN_FILESYSPATH, &mut raw) }
        .ok()
        .map_err(com_error)?;
    if raw.is_null() {
        return Err(FileDialogError("shell item returned null display name".into()));
    }
    // SAFETY: `raw` is a non-null `CoTaskMemAlloc` UTF-16 string owned until `guard` drops.
    let guard = unsafe { CoTaskMemWide::from_raw(raw) };
    Ok(PathBuf::from(guard.to_os_string()))
}
