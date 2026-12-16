//! Android Storage Access Framework (`content://`) document bridge over JNI.
//!
//! [`Document`] implements [`FileHandleProvider`] by calling `RuneView.openDocumentFd(uri, mode)`
//! (which calls `ContentResolver.openFileDescriptor(uri, mode).detachFd()`) and wrapping the
//! detached POSIX file descriptor directly in `std::fs::File` with zero copies.

#![allow(unsafe_code)]

use std::io::{self, Read, Write};
use std::os::fd::FromRawFd;
use std::ptr;
use std::sync::{Arc, Mutex};

use rune_core::android_ffi::{JNI_FALSE, JNI_TRUE, JNIEnv, jlong, jobject, jobjectArray, jsize, jstring, jvalue};

use crate::file_dialog::FileHandleProvider;

use super::bridge::{
    self, LocalRef, from_jstring, jni_clear_exception, jni_guard, to_jstring_ref,
};
use super::host::{self, ViewBridge};
use super::picker::{PickAction, PickAnswer, PickRequest, PickedDocument};

/// [`FileHandleProvider`] backed by an Android `content://` document URI.
pub(super) struct Document {
    bridge: Arc<Mutex<Option<ViewBridge>>>,
    uri: String,
    read_only: bool,
    mime: Option<String>,
    size: Option<u64>,
}

impl Document {
    pub(super) fn new(bridge: Arc<Mutex<Option<ViewBridge>>>, uri: String) -> Self {
        Self { bridge, uri, read_only: false, mime: None, size: None }
    }

    pub(super) fn read_only(
        bridge: Arc<Mutex<Option<ViewBridge>>>,
        uri: String,
        mime: Option<String>,
        size: Option<u64>,
    ) -> Self {
        Self { bridge, uri, read_only: true, mime, size }
    }

    fn open_fd(&self, mode: &str) -> io::Result<std::fs::File> {
        bridge::with_jni_env(|env| self.open_fd_with_env(env, mode)).ok_or_else(|| {
            io::Error::new(io::ErrorKind::NotConnected, "Android JVM is not initialized")
        })?
    }

    fn open_fd_with_env(&self, env: *mut JNIEnv, mode: &str) -> io::Result<std::fs::File> {
        // Acquire a local reference under the mutex and drop the lock before running ContentResolver IPC.
        let (local_view, method) = {
            let guard = self.bridge.lock().unwrap_or_else(|e| e.into_inner());
            let Some(view) = guard.as_ref() else {
                return Err(io::Error::new(
                    io::ErrorKind::NotConnected,
                    "Android view is no longer active",
                ));
            };
            // SAFETY: `env` is attached and `view.obj` is a live global ref while `guard` is held.
            let local = unsafe { LocalRef::promote(env, view.obj) }.ok_or_else(|| {
                io::Error::other("failed to acquire JNI local ref for RuneView")
            })?;
            (local, view.open_document_fd)
        };

        // SAFETY: `env` is attached and every local ref this call makes is owned by a guard.
        unsafe {
            let Some(uri_jstr) = to_jstring_ref(env, &self.uri) else {
                return Err(io::Error::other("failed to allocate JNI string for document URI"));
            };
            let Some(mode_jstr) = to_jstring_ref(env, mode) else {
                return Err(io::Error::other("failed to allocate JNI string for open mode"));
            };
            let args = [jvalue { l: uri_jstr.obj() }, jvalue { l: mode_jstr.obj() }];
            let fd = if let Some(call) = (**env).CallIntMethodA {
                call(env, local_view.obj(), method, args.as_ptr())
            } else {
                -1
            };
            let exc = take_jni_exception(env);
            if let Some((kind, msg)) = exc {
                Err(io::Error::new(kind, msg))
            } else if fd < 0 {
                Err(io::Error::other(format!(
                    "Android ContentResolver returned invalid fd for {} ({mode})",
                    self.uri
                )))
            } else {
                // SAFETY: `ParcelFileDescriptor.detachFd()` transferred exclusive ownership of
                // this open file descriptor to Rust; `File` closes it on drop.
                Ok(std::fs::File::from_raw_fd(fd))
            }
        }
    }
}

impl FileHandleProvider for Document {
    fn reader(&self) -> io::Result<Box<dyn Read + Send>> {
        Ok(Box::new(self.open_fd("r")?))
    }

    fn read_range(&self, offset: u64, len: usize) -> io::Result<Vec<u8>> {
        let mut file = self.open_fd("r")?;
        crate::file_dialog::read_file_range(&mut file, offset, len)
    }

    fn writer(&self) -> io::Result<Box<dyn Write + Send>> {
        if self.read_only {
            return Err(io::Error::new(
                io::ErrorKind::Unsupported,
                "shared Android document handle is read-only",
            ));
        }
        Ok(Box::new(self.open_fd("wt")?))
    }

    fn mime(&self) -> Option<&str> {
        self.mime.as_deref()
    }

    fn size(&self) -> Option<u64> {
        self.size
    }
}

/// Launches a pending document pick on `dev.rune.RuneView` from the UI thread.
///
/// Must be called after releasing the thread-local `HOST` borrow so synchronous error callbacks
/// from `RuneView` (e.g. when no picker launcher is registered) can safely re-enter native code.
pub(super) fn start_pick(
    env: *mut JNIEnv,
    bridge: &Arc<Mutex<Option<ViewBridge>>>,
    req: &PickRequest,
) -> Result<(), String> {
    let (local_view, method) = {
        let guard = bridge.lock().unwrap_or_else(|e| e.into_inner());
        let Some(view) = guard.as_ref() else {
            return Err("Android view is no longer active".into());
        };
        // SAFETY: `env` is the UI thread's `JNIEnv*` and `view.obj` is alive under `guard`.
        let local = unsafe { LocalRef::promote(env, view.obj) }
            .ok_or_else(|| "failed to acquire JNI local ref for RuneView".to_owned())?;
        (local, view.start_document_pick)
    };

    let (is_save, multiple, file_name) = match &req.action {
        PickAction::Open { multiple } => (false, *multiple, ""),
        PickAction::Create { file_name } => (true, false, file_name.as_str()),
    };

    // SAFETY: `env` is valid and every local ref is owned by a guard.
    unsafe {
        let Some(name_jstr) = to_jstring_ref(env, file_name) else {
            return Err("failed to allocate JNI string for file name".into());
        };
        let Some(mime_jstr) = to_jstring_ref(env, &req.mime_type) else {
            return Err("failed to allocate JNI string for MIME type".into());
        };
        let Some(extra_arr) = new_jstring_array(env, &req.extra_mime_types) else {
            return Err("failed to allocate JNI array for extra MIME types".into());
        };
        let args = [
            jvalue { j: req.id as jlong },
            jvalue { z: if is_save { JNI_TRUE } else { JNI_FALSE } },
            jvalue { z: if multiple { JNI_TRUE } else { JNI_FALSE } },
            jvalue { l: name_jstr.obj() },
            jvalue { l: mime_jstr.obj() },
            jvalue { l: extra_arr.obj() },
        ];
        if let Some(call) = (**env).CallVoidMethodA {
            call(env, local_view.obj(), method, args.as_ptr());
        }
        match take_jni_exception(env) {
            Some((_, msg)) => Err(msg),
            None => Ok(()),
        }
    }
}

pub(super) unsafe extern "system" fn native_file_pick_result(
    env: *mut JNIEnv,
    _this: jobject,
    request_id: jlong,
    uris: jobjectArray,
    names: jobjectArray,
) {
    jni_guard((), || {
        let Ok(id) = u64::try_from(request_id) else {
            return;
        };
        if id == 0 {
            return;
        }
        // SAFETY: `env`, `uris`, and `names` are valid JNI handles passed from `RuneView`.
        let (uri_list, name_list) = unsafe {
            (read_jstring_array(env, uris), read_jstring_array(env, names))
        };
        let docs: Vec<PickedDocument> = uri_list
            .into_iter()
            .enumerate()
            .filter(|(_, uri)| !uri.is_empty())
            .map(|(i, uri)| PickedDocument {
                uri,
                name: name_list.get(i).cloned().unwrap_or_default(),
            })
            .collect();
        host::deliver_file_pick_from_jni(env, id, PickAnswer::Picked(docs));
    })
}

pub(super) unsafe extern "system" fn native_file_pick_cancelled(
    env: *mut JNIEnv,
    _this: jobject,
    request_id: jlong,
) {
    jni_guard((), || {
        let Ok(id) = u64::try_from(request_id) else {
            return;
        };
        if id == 0 {
            return;
        }
        host::deliver_file_pick_from_jni(env, id, PickAnswer::Cancelled);
    })
}

pub(super) unsafe extern "system" fn native_file_pick_error(
    env: *mut JNIEnv,
    _this: jobject,
    request_id: jlong,
    message: jstring,
) {
    jni_guard((), || {
        let Ok(id) = u64::try_from(request_id) else {
            return;
        };
        if id == 0 {
            return;
        }
        // SAFETY: `env` and `message` are valid JNI handles passed from `RuneView`.
        let msg = unsafe { from_jstring(env, message) }.unwrap_or_default();
        let msg = if msg.is_empty() {
            "Android document picker failed".to_owned()
        } else {
            msg
        };
        host::deliver_file_pick_from_jni(env, id, PickAnswer::Error(msg));
    })
}

/// A Java `String[]` holding `items`, or `None` when the VM can't make one. Every local reference
/// it creates is owned by a [`LocalRef`], so a failure part-way leaks nothing.
unsafe fn new_jstring_array(env: *mut JNIEnv, items: &[String]) -> Option<LocalRef> {
    // SAFETY: `env` is valid; every reference this makes is owned by a guard.
    unsafe {
        let find_class = (**env).FindClass?;
        let new_array = (**env).NewObjectArray?;
        let set_elem = (**env).SetObjectArrayElement?;
        let cls = LocalRef::adopt(env, find_class(env, c"java/lang/String".as_ptr()));
        if jni_clear_exception(env) || cls.obj().is_null() {
            return None;
        }
        let arr = LocalRef::adopt(env, new_array(env, items.len() as jsize, cls.obj(), ptr::null_mut()));
        if arr.obj().is_null() {
            jni_clear_exception(env);
            return None;
        }
        for (index, item) in items.iter().enumerate() {
            let Some(jstr) = to_jstring_ref(env, item) else {
                return None;
            };
            set_elem(env, arr.obj(), index as jsize, jstr.obj());
            if jni_clear_exception(env) {
                return None;
            }
        }
        Some(arr)
    }
}

/// Decodes a Java `String[]` into Rust strings; a null or unreadable slot reads as empty, and a
/// pending exception stops the walk so the next JNI call never runs with one outstanding.
pub(super) unsafe fn read_jstring_array(env: *mut JNIEnv, arr: jobjectArray) -> Vec<String> {
    if arr.is_null() {
        return Vec::new();
    }
    // SAFETY: `env` and `arr` are valid handles; each element is owned by a guard.
    unsafe {
        let (Some(get_len), Some(get_elem)) = ((**env).GetArrayLength, (**env).GetObjectArrayElement) else {
            return Vec::new();
        };
        let len = get_len(env, arr);
        let mut out = Vec::with_capacity(len.max(0) as usize);
        for index in 0..len {
            let elem = LocalRef::adopt(env, get_elem(env, arr, index));
            if jni_clear_exception(env) {
                break;
            }
            out.push(from_jstring(env, elem.obj()).unwrap_or_default());
        }
        out
    }
}

unsafe fn take_jni_exception(env: *mut JNIEnv) -> Option<(io::ErrorKind, String)> {
    // SAFETY: `env` is a valid JNIEnv*.
    unsafe {
        let exc = LocalRef::adopt(env, ((**env).ExceptionOccurred?)(env));
        if exc.obj().is_null() {
            return None;
        }
        if let Some(clear) = (**env).ExceptionClear {
            clear(env);
        }
        let mut msg = String::new();
        if let (Some(get_class), Some(get_method), Some(call_obj)) = (
            (**env).GetObjectClass,
            (**env).GetMethodID,
            (**env).CallObjectMethodA,
        ) {
            let cls = LocalRef::adopt(env, get_class(env, exc.obj()));
            if !cls.obj().is_null() {
                let to_string = get_method(
                    env,
                    cls.obj(),
                    c"toString".as_ptr(),
                    c"()Ljava/lang/String;".as_ptr(),
                );
                if !to_string.is_null() {
                    let jstr = LocalRef::adopt(env, call_obj(env, exc.obj(), to_string, ptr::null()));
                    jni_clear_exception(env);
                    if !jstr.obj().is_null() {
                        msg = from_jstring(env, jstr.obj()).unwrap_or_default();
                    }
                } else {
                    jni_clear_exception(env);
                }
            } else {
                jni_clear_exception(env);
            }
        }
        if msg.is_empty() {
            msg = "Android JNI exception".into();
        }
        let kind = if msg.contains("FileNotFoundException") {
            io::ErrorKind::NotFound
        } else if msg.contains("SecurityException") {
            io::ErrorKind::PermissionDenied
        } else if msg.contains("UnsupportedOperationException") {
            io::ErrorKind::Unsupported
        } else {
            io::ErrorKind::Other
        };
        Some((kind, msg))
    }
}
