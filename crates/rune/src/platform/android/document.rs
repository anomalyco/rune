//! Android Storage Access Framework (`content://`) document bridge over JNI.
//!
//! [`Document`] implements [`FileHandleProvider`] by calling `RuneView.openDocument(uri, mode)`
//! (`ContentResolver.openFileDescriptor(uri, mode)`), duplicating its POSIX file descriptor into
//! a [`ScopedDocumentFile`] with `FD_CLOEXEC`, and keeping the `ParcelFileDescriptor` alive until
//! after the `std::fs::File` drops so `ParcelFileDescriptor.close()` notifies the provider (for
//! example MediaStore size rescanning and cloud uploads) only after all bytes are written and the
//! duplicated descriptor is closed.

#![allow(unsafe_code)]

use std::io::{self, Read, Write};
use std::num::NonZeroUsize;
use std::ptr;
use std::sync::{Arc, Mutex};

use rune_core::android_ffi::{
    JNI_FALSE, JNI_TRUE, JNIEnv, jlong, jlongArray, jmethodID, jobject, jobjectArray, jsize,
    jstring, jvalue,
};

use crate::file_dialog::{FileHandleProvider, PhotoFilter};

use super::bridge::{
    self, LocalRef, from_jstring, jni_clear_exception, jni_guard, to_jstring_ref,
};
use super::document_file::ScopedDocumentFile;
use super::host::{self, ViewBridge};
use super::picker::{
    PickAction, PickAnswer, PickProviderSpec, PickRequest, PickedDocument, photo_filter_code,
    photo_selection_limit_code,
};

/// Upper bound on picked documents decoded from a single `nativeFilePickResult` call.
const MAX_PICKED_DOCUMENTS: usize = 4_096;

/// Owns a JNI global reference to a live `android.os.ParcelFileDescriptor` and calls
/// `ParcelFileDescriptor.close()` on drop, after the paired `std::fs::File` has closed its
/// duplicated POSIX descriptor.
struct ParcelFileDescriptorGuard {
    obj: jobject,
    close: jmethodID,
}

// SAFETY: `obj` is a process-wide JNI global ref and `close` is its `jmethodID`, both valid
// across threads when accessed through a thread-attached `JNIEnv*`; exclusive ownership moves
// with the guard and is released once on drop.
unsafe impl Send for ParcelFileDescriptorGuard {}

impl Drop for ParcelFileDescriptorGuard {
    fn drop(&mut self) {
        if self.obj.is_null() {
            return;
        }
        let obj = self.obj;
        let close = self.close;
        self.obj = ptr::null_mut();
        bridge::with_jni_env(|env| {
            // SAFETY: `env` is attached on this thread; `obj` is a live global ref to
            // `ParcelFileDescriptor` and `close` is its `close()V` method.
            unsafe {
                close_pfd_quietly(env, obj, close);
                bridge::jni_delete_global_ref(env, obj);
            }
        });
    }
}

unsafe fn close_pfd_quietly(env: *mut JNIEnv, pfd: jobject, close: jmethodID) {
    if !pfd.is_null() && !close.is_null() {
        // SAFETY: `env` is attached; `pfd` is a live `ParcelFileDescriptor` ref and `close` is `()V`.
        unsafe { bridge::call_void_0(env, pfd, close) };
    }
}

type AndroidDocumentFile = ScopedDocumentFile<ParcelFileDescriptorGuard>;

/// [`FileHandleProvider`] backed by an Android `content://` document URI.
pub(super) struct Document {
    bridge: Arc<Mutex<Option<ViewBridge>>>,
    uri: String,
    read_only: bool,
    mime: Option<String>,
    size: Option<u64>,
}

impl Document {
    pub(super) fn from_spec(
        bridge: Arc<Mutex<Option<ViewBridge>>>,
        spec: PickProviderSpec,
    ) -> Self {
        Self { bridge, uri: spec.uri, read_only: spec.read_only, mime: spec.mime, size: spec.size }
    }

    pub(super) fn read_only(
        bridge: Arc<Mutex<Option<ViewBridge>>>,
        uri: String,
        mime: Option<String>,
        size: Option<u64>,
    ) -> Self {
        Self { bridge, uri, read_only: true, mime, size }
    }

    fn open_file(&self, mode: &str) -> io::Result<AndroidDocumentFile> {
        bridge::with_jni_env(|env| self.open_file_with_env(env, mode)).ok_or_else(|| {
            io::Error::new(io::ErrorKind::NotConnected, "Android JVM is not initialized")
        })?
    }

    fn open_file_with_env(&self, env: *mut JNIEnv, mode: &str) -> io::Result<AndroidDocumentFile> {
        // Acquire a local reference under the mutex and drop the lock before running ContentResolver IPC.
        let (local_view, open_document) = {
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
            (local, view.open_document)
        };

        // SAFETY: `env` is attached, `local_view` is a live `RuneView`, and `open_document`
        // is `RuneView.openDocument(String, String) -> ParcelFileDescriptor`.
        unsafe { self.open_pfd_with_env(env, local_view.obj(), open_document, mode) }
    }

    unsafe fn open_pfd_with_env(
        &self,
        env: *mut JNIEnv,
        view: jobject,
        open_document: jmethodID,
        mode: &str,
    ) -> io::Result<AndroidDocumentFile> {
        // SAFETY: `env` is attached and every local ref this call makes is owned by a guard.
        unsafe {
            let Some(uri_jstr) = to_jstring_ref(env, &self.uri) else {
                return Err(io::Error::other("failed to allocate JNI string for document URI"));
            };
            let Some(mode_jstr) = to_jstring_ref(env, mode) else {
                return Err(io::Error::other("failed to allocate JNI string for open mode"));
            };
            let Some(call_obj) = (**env).CallObjectMethodA else {
                return Err(io::Error::other("JNI CallObjectMethodA unavailable"));
            };
            let args = [jvalue { l: uri_jstr.obj() }, jvalue { l: mode_jstr.obj() }];
            let pfd = LocalRef::adopt(env, call_obj(env, view, open_document, args.as_ptr()));
            if let Some((kind, msg)) = take_jni_exception(env) {
                return Err(io::Error::new(kind, msg));
            }
            if pfd.obj().is_null() {
                return Err(io::Error::other(format!(
                    "Android ContentResolver returned null descriptor for {} ({mode})",
                    self.uri
                )));
            }

            let Some(get_class) = (**env).GetObjectClass else {
                return Err(io::Error::other("JNI GetObjectClass unavailable"));
            };
            let cls = LocalRef::adopt(env, get_class(env, pfd.obj()));
            if jni_clear_exception(env) || cls.obj().is_null() {
                return Err(io::Error::other("failed to inspect ParcelFileDescriptor class"));
            }
            let get_fd = bridge::method_id(env, cls.obj(), c"getFd", c"()I");
            let close = bridge::method_id(env, cls.obj(), c"close", c"()V");
            if get_fd.is_null() || close.is_null() {
                close_pfd_quietly(env, pfd.obj(), close);
                return Err(io::Error::other(
                    "ParcelFileDescriptor getFd/close JNI methods unavailable",
                ));
            }

            let Some(call_int) = (**env).CallIntMethodA else {
                close_pfd_quietly(env, pfd.obj(), close);
                return Err(io::Error::other("JNI CallIntMethodA unavailable"));
            };
            let raw_fd = call_int(env, pfd.obj(), get_fd, ptr::null());
            if let Some((kind, msg)) = take_jni_exception(env) {
                close_pfd_quietly(env, pfd.obj(), close);
                return Err(io::Error::new(kind, msg));
            }
            if raw_fd < 0 {
                close_pfd_quietly(env, pfd.obj(), close);
                return Err(io::Error::other(format!(
                    "Android ParcelFileDescriptor returned invalid fd for {} ({mode})",
                    self.uri
                )));
            }

            let res = ScopedDocumentFile::from_borrowed_fd(raw_fd, || {
                let Some(new_global) = (**env).NewGlobalRef else {
                    return Err(io::Error::other("JNI NewGlobalRef unavailable"));
                };
                let global = new_global(env, pfd.obj());
                if jni_clear_exception(env) || global.is_null() {
                    return Err(io::Error::other(
                        "failed to retain JNI global ref for ParcelFileDescriptor",
                    ));
                }
                Ok(ParcelFileDescriptorGuard { obj: global, close })
            });
            if res.is_err() {
                close_pfd_quietly(env, pfd.obj(), close);
            }
            res
        }
    }
}

impl FileHandleProvider for Document {
    fn reader(&self) -> io::Result<Box<dyn Read + Send>> {
        Ok(Box::new(self.open_file("r")?))
    }

    fn read_range(&self, offset: u64, len: usize) -> io::Result<Vec<u8>> {
        let mut file = self.open_file("r")?;
        crate::file_dialog::read_file_range(file.file_mut(), offset, len)
    }

    fn writer(&self) -> io::Result<Box<dyn Write + Send>> {
        if self.read_only {
            return Err(io::Error::new(
                io::ErrorKind::Unsupported,
                "Android document handle is read-only",
            ));
        }
        Ok(Box::new(self.open_file("wt")?))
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
    if let PickAction::Photos { filter, selection_limit, .. } = &req.action {
        return start_photo_pick(env, bridge, req.id, *filter, *selection_limit);
    }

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
        PickAction::Photos { .. } => unreachable!("handled above"),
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

fn start_photo_pick(
    env: *mut JNIEnv,
    bridge: &Arc<Mutex<Option<ViewBridge>>>,
    id: u64,
    filter: PhotoFilter,
    selection_limit: Option<NonZeroUsize>,
) -> Result<(), String> {
    let (local_view, method) = {
        let guard = bridge.lock().unwrap_or_else(|e| e.into_inner());
        let Some(view) = guard.as_ref() else {
            return Err("Android view is no longer active".into());
        };
        if view.start_photo_pick.is_null() {
            return Err("RuneView.startPhotoPick JNI method is unavailable".into());
        }
        // SAFETY: `env` is the UI thread's `JNIEnv*` and `view.obj` is alive under `guard`.
        let local = unsafe { LocalRef::promote(env, view.obj) }
            .ok_or_else(|| "failed to acquire JNI local ref for RuneView".to_owned())?;
        (local, view.start_photo_pick)
    };
    let args = [
        jvalue { j: id as jlong },
        jvalue { i: photo_filter_code(filter) },
        jvalue { i: photo_selection_limit_code(selection_limit) },
    ];
    // SAFETY: `env` is valid and `local_view` is an owned local ref for the target `RuneView`.
    unsafe {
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
    this: jobject,
    request_id: jlong,
    uris: jobjectArray,
    names: jobjectArray,
    mimes: jobjectArray,
    sizes: jlongArray,
) {
    jni_guard((), || {
        let Ok(id) = u64::try_from(request_id) else {
            return;
        };
        if id == 0 {
            return;
        }
        // SAFETY: `env` and each array handle are valid JNI refs passed from `RuneView`.
        let (uri_list, name_list, mime_list, size_list) = unsafe {
            (
                read_jstring_array_bounded(env, uris, MAX_PICKED_DOCUMENTS),
                read_jstring_array_bounded(env, names, MAX_PICKED_DOCUMENTS),
                read_jstring_array_bounded(env, mimes, MAX_PICKED_DOCUMENTS),
                read_jlong_array_bounded(env, sizes, MAX_PICKED_DOCUMENTS),
            )
        };
        let docs: Vec<PickedDocument> = uri_list
            .into_iter()
            .enumerate()
            .filter(|(_, uri)| !uri.is_empty())
            .map(|(i, uri)| PickedDocument {
                uri,
                name: name_list.get(i).cloned().unwrap_or_default(),
                mime: mime_list.get(i).cloned().unwrap_or_default(),
                size: size_list.get(i).copied().and_then(|n| u64::try_from(n).ok()),
            })
            .collect();
        host::deliver_file_pick_from_jni(env, this, id, PickAnswer::Picked(docs));
    })
}

pub(super) unsafe extern "system" fn native_file_pick_cancelled(
    env: *mut JNIEnv,
    this: jobject,
    request_id: jlong,
) {
    jni_guard((), || {
        let Ok(id) = u64::try_from(request_id) else {
            return;
        };
        if id == 0 {
            return;
        }
        host::deliver_file_pick_from_jni(env, this, id, PickAnswer::Cancelled);
    })
}

pub(super) unsafe extern "system" fn native_file_pick_error(
    env: *mut JNIEnv,
    this: jobject,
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
        host::deliver_file_pick_from_jni(env, this, id, PickAnswer::Error(msg));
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
    // SAFETY: forwarded from caller's valid `env` and `arr` handles.
    unsafe { read_jstring_array_bounded(env, arr, usize::MAX) }
}

unsafe fn read_jstring_array_bounded(
    env: *mut JNIEnv,
    arr: jobjectArray,
    max_len: usize,
) -> Vec<String> {
    if arr.is_null() {
        return Vec::new();
    }
    // SAFETY: `env` and `arr` are valid handles; each element is owned by a `LocalRef` guard
    // and released via `DeleteLocalRef` before the next iteration.
    unsafe {
        let (Some(get_len), Some(get_elem)) = ((**env).GetArrayLength, (**env).GetObjectArrayElement) else {
            return Vec::new();
        };
        let len = get_len(env, arr);
        if jni_clear_exception(env) || len <= 0 {
            return Vec::new();
        }
        let count = (len as usize).min(max_len);
        let mut out = Vec::with_capacity(count);
        for index in 0..count {
            let elem = LocalRef::adopt(env, get_elem(env, arr, index as jsize));
            if jni_clear_exception(env) {
                break;
            }
            out.push(from_jstring(env, elem.obj()).unwrap_or_default());
        }
        out
    }
}

unsafe fn read_jlong_array_bounded(
    env: *mut JNIEnv,
    arr: jlongArray,
    max_len: usize,
) -> Vec<i64> {
    if arr.is_null() {
        return Vec::new();
    }
    // SAFETY: `env` and `arr` are valid handles; `GetLongArrayRegion` writes `count` longs.
    unsafe {
        let (Some(get_len), Some(get_region)) =
            ((**env).GetArrayLength, (**env).GetLongArrayRegion)
        else {
            return Vec::new();
        };
        let len = get_len(env, arr);
        if jni_clear_exception(env) || len <= 0 {
            return Vec::new();
        }
        let count = (len as usize).min(max_len);
        let mut buf = vec![0i64; count];
        get_region(env, arr, 0, count as jsize, buf.as_mut_ptr());
        if jni_clear_exception(env) {
            return Vec::new();
        }
        buf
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
