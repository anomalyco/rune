#![allow(unsafe_code)]

use std::path::{Path, PathBuf};
use std::sync::{OnceLock, mpsc};

use super::super::resolve_path;
use super::{TrashError, TrashReply, run_batch};

fn worker() -> Result<&'static mpsc::Sender<(Vec<PathBuf>, TrashReply)>, TrashError> {
    static WORKER: OnceLock<Result<mpsc::Sender<(Vec<PathBuf>, TrashReply)>, String>> =
        OnceLock::new();
    WORKER
        .get_or_init(|| {
            let (tx, rx) = mpsc::channel::<(Vec<PathBuf>, TrashReply)>();
            std::thread::Builder::new()
                .name("rune-trash".into())
                .spawn(move || {
                    while let Ok((paths, reply)) = rx.recv() {
                        reply.send(trash_paths_sync(paths));
                    }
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
    if let Err(err) = tx.send((paths, reply)) {
        err.0.1.disarm();
        return Err(TrashError::Failed("trash worker stopped".into()));
    }
    Ok(())
}

pub(crate) fn trash_paths_sync(paths: Vec<PathBuf>) -> Result<(), TrashError> {
    run_batch(paths, trash_one)
}

fn trash_one(path: &Path) -> Result<(), String> {
    use rune_objc::foundation::{NSError, NSURL};
    use rune_objc::{AnyObject, BOOL, NSString, autoreleasepool, class, from_objc_bool, msg_send};

    autoreleasepool(|| {
        let resolved = resolve_path(path);
        // `symlink_metadata` inspects symlinks without following them so trashing a link moves the
        // link itself (including dangling links) instead of its target.
        let meta = std::fs::symlink_metadata(&resolved).map_err(|e| e.to_string())?;
        let path_str = resolved
            .to_str()
            .ok_or_else(|| "path is not valid UTF-8".to_owned())?;
        let url = NSURL::file_url_with_path_is_directory(
            &NSString::from_str(path_str),
            meta.is_dir(),
        )
        .ok_or_else(|| "path is not a valid file URL".to_owned())?;
        let cls = class!(NSFileManager);
        // SAFETY: `defaultManager` is thread-safe when no delegate is attached.
        let fm: *mut AnyObject = unsafe { msg_send![cls, defaultManager] };
        if fm.is_null() {
            return Err("NSFileManager.defaultManager unavailable".to_owned());
        }
        let mut err: *mut NSError = std::ptr::null_mut();
        // SAFETY: `fm` and `url` are valid Objective-C objects; `resultingItemURL` accepts NULL;
        // `err` receives an autoreleased `NSError` on failure, read before exiting this pool.
        let ok: BOOL = unsafe {
            msg_send![
                fm,
                trashItemAtURL: url.as_objc_ptr(),
                resultingItemURL: std::ptr::null_mut::<*mut NSURL>(),
                error: &raw mut err
            ]
        };
        if from_objc_bool(ok) {
            Ok(())
        } else {
            // SAFETY: Foundation sets `err` to NULL or a live autoreleased `NSError` on `NO`.
            let msg = unsafe { err.as_ref() }
                .map(|e| e.localized_description().to_string_utf8())
                .unwrap_or_else(|| "NSFileManager.trashItemAtURL failed".to_owned());
            Err(msg)
        }
    })
}
