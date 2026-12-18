#![allow(unsafe_code)]

use std::ffi::c_void;
use std::os::windows::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicI32, AtomicU32, Ordering};
use std::sync::{Arc, OnceLock, mpsc};

use rune_core::com::{
    ComInterface, ComPtr, ComServer, Guid, HResult, base_from_slot, co_create,
    iunknown_vtbl_for_slot,
};
use rune_win32::Win32::System::Com::CLSCTX_INPROC_SERVER;
use rune_win32::core::{BOOL, PCWSTR};

use crate::platform::win32::win_com::ComGuard;
use crate::platform::win32::win_com::shell::{
    CLSID_FILE_OPERATION, IFileOperation, IFileOperationProgressSink,
    IFileOperationProgressSinkVtbl, create_shell_item_from_path,
};

use super::super::{resolve_path, windows_shell_wide_from_units};
use super::{TrashError, TrashReply, run_batch};

const FOF_SILENT: u32 = 0x0004;
const FOF_NOCONFIRMATION: u32 = 0x0010;
const FOF_ALLOWUNDO: u32 = 0x0040;
const FOF_NOCONFIRMMKDIR: u32 = 0x0200;
const FOF_NOERRORUI: u32 = 0x0400;
const FOF_NO_UI: u32 = FOF_SILENT | FOF_NOCONFIRMATION | FOF_NOERRORUI | FOF_NOCONFIRMMKDIR;
const FOFX_RECYCLEONDELETE: u32 = 0x0008_0000;
const FOFX_EARLYFAILURE: u32 = 0x0010_0000;
const FOFX_ADDUNDORECORD: u32 = 0x2000_0000;

/// Operation flags passed to `IFileOperation::SetOperationFlags` when trashing a path.
#[doc(hidden)]
pub const WINDOWS_TRASH_FLAGS: u32 =
    FOF_NO_UI | FOF_ALLOWUNDO | FOFX_RECYCLEONDELETE | FOFX_ADDUNDORECORD | FOFX_EARLYFAILURE;

const TSF_DELETE_RECYCLE_IF_POSSIBLE: u32 = 0x0080;
const COPYENGINE_E_RECYCLE_FORCE_NUKE: i32 = 0x8027_0036_u32 as i32;

enum JobReply {
    Async(TrashReply),
    Sync(mpsc::SyncSender<Result<(), TrashError>>),
}

impl JobReply {
    fn send(self, result: Result<(), TrashError>) {
        match self {
            Self::Async(reply) => reply.send(result),
            Self::Sync(tx) => {
                tx.send(result).ok();
            }
        }
    }
}

fn worker() -> Result<&'static mpsc::Sender<(Vec<PathBuf>, JobReply)>, TrashError> {
    static WORKER: OnceLock<Result<mpsc::Sender<(Vec<PathBuf>, JobReply)>, String>> =
        OnceLock::new();
    WORKER
        .get_or_init(|| {
            let (tx, rx) = mpsc::channel::<(Vec<PathBuf>, JobReply)>();
            std::thread::Builder::new()
                .name("rune-trash".into())
                .spawn(move || {
                    let com = ComGuard::enter_sta();
                    let com_err = com
                        .as_ref()
                        .err()
                        .map(|e| format!("COM STA initialization failed: {e}"));
                    while let Ok((paths, reply)) = rx.recv() {
                        let outcome = match &com_err {
                            Some(msg) => Err(TrashError::Failed(msg.clone())),
                            None => run_batch(paths, trash_one),
                        };
                        reply.send(outcome);
                    }
                    drop(com);
                })
                .map_err(|e| e.to_string())?;
            Ok(tx)
        })
        .as_ref()
        .map_err(|e| TrashError::Failed(e.clone()))
}

pub(crate) fn dispatch_native(paths: Vec<PathBuf>, reply: TrashReply) -> Result<(), TrashError> {
    let tx = match worker() {
        Ok(tx) => tx,
        Err(err) => {
            reply.disarm();
            return Err(err);
        }
    };
    if let Err(err) = tx.send((paths, JobReply::Async(reply))) {
        if let JobReply::Async(reply) = err.0.1 {
            reply.disarm();
        }
        return Err(TrashError::Failed("trash worker stopped".into()));
    }
    Ok(())
}

/// Validates `IFileOperation::GetAnyOperationsAborted`, returning an error on both a failed query
/// `HRESULT` and a confirmed abort.
#[doc(hidden)]
pub fn check_operations_aborted(aborted_hr: HResult, aborted: BOOL) -> Result<(), String> {
    aborted_hr
        .ok()
        .map_err(|e| format!("IFileOperation::GetAnyOperationsAborted failed: {e}"))?;
    if aborted != 0 {
        return Err("Recycle Bin operation was aborted".into());
    }
    Ok(())
}

pub(crate) fn trash_paths_sync(paths: Vec<PathBuf>) -> Result<(), TrashError> {
    let (tx, rx) = mpsc::sync_channel(1);
    worker()?
        .send((paths, JobReply::Sync(tx)))
        .map_err(|_| TrashError::Failed("trash worker stopped".into()))?;
    rx.recv()
        .unwrap_or_else(|_| Err(TrashError::Failed("trash worker stopped".into())))
}

#[repr(C)]
struct RecycleOnlySink {
    vtbl: *const IFileOperationProgressSinkVtbl,
    refs: AtomicU32,
    rejected_nuke: Arc<AtomicBool>,
    post_err: Arc<AtomicI32>,
}

// SAFETY: `#[repr(C)]` with slot-0 vtable pointer, heap-allocated via `Box::into_raw` with refcount 1.
unsafe impl ComServer for RecycleOnlySink {
    fn ref_count(&self) -> &AtomicU32 {
        &self.refs
    }

    unsafe fn query_interface(this: *mut Self, iid: &Guid) -> Option<*mut c_void> {
        (*iid == IFileOperationProgressSink::IID).then(|| this.cast())
    }
}

impl RecycleOnlySink {
    const VTBL: IFileOperationProgressSinkVtbl = IFileOperationProgressSinkVtbl {
        base: iunknown_vtbl_for_slot::<Self, 0>(),
        StartOperations: Self::ok_0,
        FinishOperations: Self::ok_hr,
        PreRenameItem: Self::ok_rename_or_new_pre,
        PostRenameItem: Self::ok_rename_post,
        PreMoveItem: Self::ok_move_or_copy_pre,
        PostMoveItem: Self::ok_move_or_copy_post,
        PreCopyItem: Self::ok_move_or_copy_pre,
        PostCopyItem: Self::ok_move_or_copy_post,
        PreDeleteItem: Self::pre_delete_item,
        PostDeleteItem: Self::post_delete_item,
        PreNewItem: Self::ok_rename_or_new_pre,
        PostNewItem: Self::ok_new_post,
        UpdateProgress: Self::ok_progress,
        ResetTimer: Self::ok_0,
        PauseTimer: Self::ok_0,
        ResumeTimer: Self::ok_0,
    };

    fn new(
        rejected_nuke: Arc<AtomicBool>,
        post_err: Arc<AtomicI32>,
    ) -> ComPtr<IFileOperationProgressSink> {
        let raw = Box::into_raw(Box::new(Self {
            vtbl: &Self::VTBL,
            refs: AtomicU32::new(1),
            rejected_nuke,
            post_err,
        }))
        .cast::<c_void>();
        // SAFETY: `raw` is a newly allocated non-null `RecycleOnlySink` with refcount 1.
        unsafe { ComPtr::from_raw(raw) }.expect("non-null RecycleOnlySink")
    }

    unsafe extern "system" fn ok_0(_: *mut c_void) -> HResult {
        HResult::S_OK
    }

    unsafe extern "system" fn ok_hr(_: *mut c_void, _: HResult) -> HResult {
        HResult::S_OK
    }

    unsafe extern "system" fn ok_rename_or_new_pre(
        _: *mut c_void,
        _: u32,
        _: *mut c_void,
        _: PCWSTR,
    ) -> HResult {
        HResult::S_OK
    }

    unsafe extern "system" fn ok_rename_post(
        _: *mut c_void,
        _: u32,
        _: *mut c_void,
        _: PCWSTR,
        _: HResult,
        _: *mut c_void,
    ) -> HResult {
        HResult::S_OK
    }

    unsafe extern "system" fn ok_move_or_copy_pre(
        _: *mut c_void,
        _: u32,
        _: *mut c_void,
        _: *mut c_void,
        _: PCWSTR,
    ) -> HResult {
        HResult::S_OK
    }

    unsafe extern "system" fn ok_move_or_copy_post(
        _: *mut c_void,
        _: u32,
        _: *mut c_void,
        _: *mut c_void,
        _: PCWSTR,
        _: HResult,
        _: *mut c_void,
    ) -> HResult {
        HResult::S_OK
    }

    unsafe extern "system" fn ok_new_post(
        _: *mut c_void,
        _: u32,
        _: *mut c_void,
        _: PCWSTR,
        _: PCWSTR,
        _: u32,
        _: HResult,
        _: *mut c_void,
    ) -> HResult {
        HResult::S_OK
    }

    unsafe extern "system" fn ok_progress(_: *mut c_void, _: u32, _: u32) -> HResult {
        HResult::S_OK
    }

    unsafe extern "system" fn pre_delete_item(
        this: *mut c_void,
        flags: u32,
        _item: *mut c_void,
    ) -> HResult {
        if this.is_null() {
            return HResult::E_ABORT;
        }
        if (flags & TSF_DELETE_RECYCLE_IF_POSSIBLE) == 0 {
            // SAFETY: `this` is slot 0 of a live `RecycleOnlySink`.
            unsafe {
                (*base_from_slot::<Self, 0>(this))
                    .rejected_nuke
                    .store(true, Ordering::Release)
            };
            return HResult(COPYENGINE_E_RECYCLE_FORCE_NUKE);
        }
        HResult::S_OK
    }

    unsafe extern "system" fn post_delete_item(
        this: *mut c_void,
        _flags: u32,
        _item: *mut c_void,
        hr_delete: HResult,
        _created: *mut c_void,
    ) -> HResult {
        if !this.is_null() && hr_delete.0 < 0 {
            // SAFETY: `this` is slot 0 of a live `RecycleOnlySink`.
            unsafe {
                let slot = &(*base_from_slot::<Self, 0>(this)).post_err;
                slot.compare_exchange(0, hr_delete.0, Ordering::Release, Ordering::Relaxed)
                    .ok();
            }
        }
        HResult::S_OK
    }
}

fn trash_one(path: &Path) -> Result<(), String> {
    let resolved = resolve_path(path);
    let units: Vec<u16> = resolved.as_os_str().encode_wide().collect();
    let wide = windows_shell_wide_from_units(&units);
    // SAFETY: `wide` is NUL-terminated UTF-16 and this STA thread initialized COM via `ComGuard`.
    let item = unsafe { create_shell_item_from_path(&wide) }
        .map_err(|e| format!("path could not be resolved by the shell: {e}"))?;
    // SAFETY: STA COM is initialized on this worker thread.
    let op: ComPtr<IFileOperation> =
        unsafe { co_create(&CLSID_FILE_OPERATION, CLSCTX_INPROC_SERVER) }
            .map_err(|e| format!("CoCreateInstance(FileOperation) failed: {e}"))?;
    let rejected = Arc::new(AtomicBool::new(false));
    let post_err = Arc::new(AtomicI32::new(0));
    let sink = RecycleOnlySink::new(Arc::clone(&rejected), Arc::clone(&post_err));
    // SAFETY: `op`, `item`, and `sink` are valid STA COM pointers on this thread.
    unsafe { (op.vtbl().SetOperationFlags)(op.as_raw(), WINDOWS_TRASH_FLAGS) }
        .ok()
        .map_err(|e| format!("IFileOperation::SetOperationFlags failed: {e}"))?;
    // SAFETY: `op`, `item`, and `sink` are valid STA COM pointers on this thread.
    unsafe { (op.vtbl().DeleteItem)(op.as_raw(), item.as_raw(), sink.as_raw()) }
        .ok()
        .map_err(|e| format!("IFileOperation::DeleteItem failed: {e}"))?;
    // SAFETY: `op` is a valid STA `IFileOperation`.
    let perform_hr = unsafe { (op.vtbl().PerformOperations)(op.as_raw()) };
    let mut aborted: BOOL = 0;
    // SAFETY: `op` is valid and `aborted` is writable.
    let aborted_hr = unsafe { (op.vtbl().GetAnyOperationsAborted)(op.as_raw(), &raw mut aborted) };
    drop(op);
    drop(sink);
    drop(item);
    if rejected.load(Ordering::Acquire) {
        return Err(
            "Recycle Bin is not available for this path; refused permanent deletion".into(),
        );
    }
    let item_hr = post_err.load(Ordering::Acquire);
    if item_hr < 0 {
        return Err(format!("IFileOperation failed: {}", HResult(item_hr)));
    }
    perform_hr
        .ok()
        .map_err(|e| format!("IFileOperation::PerformOperations failed: {e}"))?;
    check_operations_aborted(aborted_hr, aborted)
}
