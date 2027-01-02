//! Process-wide JNI helpers and bridges for Android links (`RuneView.openUrl`) and clipboard
//! (`dev.rune.RuneClipboard`).
//!
//! Kept outside `host.rs`'s UI-thread `RefCell<Option<Host>>` so `open_url` invoked during
//! `LayerHost::frame` never re-borrows `HOST`, and so the background clipboard worker thread
//! can invoke `RuneClipboard` without locking the UI host.

#![allow(unsafe_code)]

use std::ffi::c_void;
use std::ptr;
use std::sync::atomic::{AtomicPtr, AtomicU64, Ordering};
use std::sync::{Mutex, OnceLock};

mod attach;
mod context;
mod settings;
pub use context::{application_context, java_vm};
pub(crate) use settings::open_app_settings;
pub(super) use context::capture_application_context;
#[cfg(test)]
pub(super) mod thread_name;

use rune_core::android_ffi::{
    JNI_FALSE, JNI_OK, JNI_TRUE, JNIEnv, JNINativeMethod, JavaVM, jbyte, jbyteArray, jclass, jint,
    jintArray, jlong, jmethodID, jobject, jsize, jstring, jvalue,
};

static JAVA_VM: AtomicPtr<JavaVM> = AtomicPtr::new(ptr::null_mut());
static LINK_VIEW: Mutex<Option<LinkTarget>> = Mutex::new(None);
static CLIPBOARD: OnceLock<ClipboardBridge> = OnceLock::new();
static CLIPBOARD_REVISION: AtomicU64 = AtomicU64::new(0);

struct LinkTarget {
    obj: jobject,
    open_url: jmethodID,
    open_in_app_browser: jmethodID,
    open_app_settings: jmethodID,
}

// SAFETY: JNI global references and `jmethodID`s are process-wide and safe to share across threads
// when accessed through a thread-attached `JNIEnv*`.
unsafe impl Send for LinkTarget {}
// SAFETY: access is synchronized by `LINK_VIEW`.
unsafe impl Sync for LinkTarget {}

struct ClipboardBridge {
    obj: jobject,
    read_text: jmethodID,
    read_content: jmethodID,
    write_text: jmethodID,
    write_html: jmethodID,
    write_image: jmethodID,
    clear: jmethodID,
}

// SAFETY: JNI global references and `jmethodID`s are process-wide for the ART process lifetime.
unsafe impl Send for ClipboardBridge {}
// SAFETY: `RuneClipboard` methods are thread-safe and accessed via a thread-attached `JNIEnv*`.
unsafe impl Sync for ClipboardBridge {}

/// Runs one JNI entry point's body, turning a panic into `fallback`.
///
/// A panic that unwinds out of an `extern "system"` frame reaches `panic_cannot_unwind` and
/// aborts the ART process, so every native method this bridge registers (the host's frame and
/// lifecycle handlers, document picks, clipboard revisions and text-selection handles) runs
/// inside this: the app, the runtime and its `RefCell`s are all code a panic can come from, and
/// catching it leaves the Android host alive to take the next frame instead of killing the app.
pub(super) fn jni_guard<R>(fallback: R, body: impl FnOnce() -> R) -> R {
    match std::panic::catch_unwind(std::panic::AssertUnwindSafe(body)) {
        Ok(value) => value,
        Err(payload) => {
            let message = payload
                .downcast_ref::<&str>()
                .map(|text| (*text).to_owned())
                .or_else(|| payload.downcast_ref::<String>().cloned())
                .unwrap_or_else(|| "non-string panic payload".to_owned());
            rune_core::eprintln_lossy!("rune: android JNI handler panicked: {message}");
            fallback
        }
    }
}

pub(super) fn set_java_vm(vm: *mut JavaVM) {
    JAVA_VM.store(vm, Ordering::Release);
    // SAFETY: `set_java_vm` is called strictly from `JNI_OnLoad` with the valid, process-live
    // `JavaVM*` supplied by ART, which stays live for the lifetime of the process.
    unsafe { rune_core::android_jni::set_notify_vm(vm.cast()) };
}

/// Runs `f` with a `JNIEnv*` attached to the current thread, caching daemon attachment per
/// thread with preserved OS thread names and detaching automatically on thread exit.
pub(super) fn with_jni_env<R>(f: impl FnOnce(*mut JNIEnv) -> R) -> Option<R> {
    attach::with_jni_env(JAVA_VM.load(Ordering::Acquire), f)
}

pub(super) unsafe fn jni_clear_exception(env: *mut JNIEnv) -> bool {
    // SAFETY: `env` is a valid `JNIEnv*`.
    unsafe {
        if let Some(check) = (**env).ExceptionCheck
            && check(env) != JNI_FALSE
        {
            if let Some(clear) = (**env).ExceptionClear {
                clear(env);
            }
            return true;
        }
        false
    }
}

pub(super) unsafe fn jni_delete_global_ref(env: *mut JNIEnv, obj: jobject) {
    if obj.is_null() || env.is_null() {
        return;
    }
    // SAFETY: `env` is a valid `JNIEnv*` and `obj` is a live global ref.
    unsafe {
        if let Some(del) = (**env).DeleteGlobalRef {
            del(env, obj);
        }
    }
}

/// Looks up `name` with signature `sig` on `cls`, or null when the class lacks it. Clears the
/// `NoSuchMethodError` a failed lookup leaves pending, so the next lookup in a chain never runs
/// with an exception pending (CheckJNI aborts the process on that).
pub(super) unsafe fn method_id(
    env: *mut JNIEnv,
    cls: jclass,
    name: &std::ffi::CStr,
    sig: &std::ffi::CStr,
) -> jmethodID {
    // SAFETY: `env` is a valid `JNIEnv*` and `cls` a live class reference.
    unsafe {
        let Some(get_method) = (**env).GetMethodID else {
            return ptr::null_mut();
        };
        let id = get_method(env, cls, name.as_ptr(), sig.as_ptr());
        if jni_clear_exception(env) {
            return ptr::null_mut();
        }
        id
    }
}

/// A JNI local reference, deleted when dropped.
///
/// Promote a cached global ref while holding the lock that owns it, then call into Java after
/// releasing the lock: a teardown that deletes the global ref meanwhile (a re-entrant
/// `nativeDestroy`, or `nativeInit` replacing the view) leaves this reference valid.
pub(super) struct LocalRef {
    env: *mut JNIEnv,
    obj: jobject,
}

impl LocalRef {
    /// Promotes `obj` (a live global or local ref) to a new local ref, or `None` when `obj` is
    /// null or the VM can't make one.
    pub(super) unsafe fn promote(env: *mut JNIEnv, obj: jobject) -> Option<Self> {
        if obj.is_null() || env.is_null() {
            return None;
        }
        // SAFETY: `env` is valid on this thread and `obj` is live per the caller.
        unsafe {
            let new_local = (**env).NewLocalRef?;
            let local = new_local(env, obj);
            if jni_clear_exception(env) || local.is_null() {
                jni_delete_local_ref(env, local);
                return None;
            }
            Some(Self { env, obj: local })
        }
    }

    /// Takes ownership of `obj`, a local ref this call just made, so every early return drops
    /// it with the guard; a null `obj` is a no-op when the guard drops.
    pub(super) unsafe fn adopt(env: *mut JNIEnv, obj: jobject) -> Self {
        Self { env, obj }
    }

    pub(super) fn obj(&self) -> jobject {
        self.obj
    }
}

impl Drop for LocalRef {
    fn drop(&mut self) {
        // SAFETY: `self.obj` is a local ref this guard owns, made on `self.env`'s thread (the
        // guard holds raw pointers, so it is neither `Send` nor `Sync`).
        unsafe { jni_delete_local_ref(self.env, self.obj) };
    }
}

pub(super) fn jni_method(
    name: &'static std::ffi::CStr,
    sig: &'static std::ffi::CStr,
    fn_ptr: *mut c_void,
) -> JNINativeMethod {
    JNINativeMethod {
        name: name.as_ptr().cast_mut(),
        signature: sig.as_ptr().cast_mut(),
        fnPtr: fn_ptr,
    }
}

pub(super) unsafe fn register_natives(
    env: *mut JNIEnv,
    class_name: &'static std::ffi::CStr,
    methods: &[JNINativeMethod],
) -> bool {
    // SAFETY: `env` is a valid JNIEnv*; caller guarantees descriptors match Java declarations.
    unsafe {
        let Some(find_class) = (**env).FindClass else { return false };
        let Some(register) = (**env).RegisterNatives else { return false };
        let cls = LocalRef::adopt(env, find_class(env, class_name.as_ptr()));
        if cls.obj().is_null() {
            jni_clear_exception(env);
            return false;
        }
        let ok = register(env, cls.obj(), methods.as_ptr(), methods.len() as jint) == JNI_OK;
        if !ok {
            jni_clear_exception(env);
        }
        ok
    }
}

fn jni_bool(value: bool) -> rune_core::android_ffi::jboolean {
    if value { JNI_TRUE } else { JNI_FALSE }
}

unsafe fn call_void_a(
    env: *mut JNIEnv,
    obj: jobject,
    method: jmethodID,
    args: *const jvalue,
) -> bool {
    if env.is_null() || obj.is_null() || method.is_null() {
        return false;
    }
    // SAFETY: caller guarantees `env`, `obj`, `method`, and `args` match the Java method signature.
    unsafe {
        let Some(call) = (**env).CallVoidMethodA else {
            return false;
        };
        call(env, obj, method, args);
        !jni_clear_exception(env)
    }
}

pub(super) unsafe fn call_void_0(env: *mut JNIEnv, obj: jobject, method: jmethodID) {
    // SAFETY: `env`, `obj`, and `method` are valid JNI handles for a `()V` method.
    unsafe {
        call_void_a(env, obj, method, ptr::null());
    }
}

pub(super) unsafe fn call_float_0(env: *mut JNIEnv, obj: jobject, method: jmethodID) -> Option<f32> {
    // SAFETY: `env`, `obj`, and `method` are valid JNI handles for a `()F` method.
    unsafe {
        let call = (**env).CallFloatMethodA?;
        let val = call(env, obj, method, ptr::null());
        if jni_clear_exception(env) { None } else { Some(val) }
    }
}

pub(super) unsafe fn call_void_long(env: *mut JNIEnv, obj: jobject, method: jmethodID, value: jlong) {
    let arg = jvalue { j: value };
    // SAFETY: `env`, `obj`, and `method` are valid JNI handles for a `(J)V` method.
    unsafe {
        call_void_a(env, obj, method, &arg);
    }
}

pub(super) unsafe fn call_void_int(env: *mut JNIEnv, obj: jobject, method: jmethodID, value: jint) {
    let arg = jvalue { i: value };
    // SAFETY: `env`, `obj`, and `method` are valid JNI handles for a `(I)V` method.
    unsafe { call_void_a(env, obj, method, &arg) };
}

pub(super) unsafe fn call_void_bool(env: *mut JNIEnv, obj: jobject, method: jmethodID, value: bool) {
    let arg = jvalue { z: jni_bool(value) };
    // SAFETY: `env`, `obj`, and `method` are valid JNI handles for a `(Z)V` method.
    unsafe {
        call_void_a(env, obj, method, &arg);
    }
}

pub(super) unsafe fn call_void_string(env: *mut JNIEnv, obj: jobject, method: jmethodID, value: &str) {
    // SAFETY: `env`, `obj`, and `method` are valid JNI handles for a `(Ljava/lang/String;)V` method.
    unsafe {
        let Some(jstr) = to_jstring_ref(env, value) else {
            return;
        };
        let arg = jvalue { l: jstr.obj() };
        call_void_a(env, obj, method, &arg);
    }
}

/// Invokes `RuneView.setExcludeFromCapture(boolean)` and returns `true` only when the JNI call
/// succeeded without a missing handle/method or a thrown Java exception (clearing any pending
/// exception before returning `false`).
pub(super) unsafe fn set_exclude_from_capture(
    env: *mut JNIEnv,
    obj: jobject,
    method: jmethodID,
    exclude: bool,
) -> bool {
    let arg = jvalue { z: jni_bool(exclude) };
    // SAFETY: `env`, `obj`, and `method` are valid JNI handles for `setExcludeFromCapture(Z)V`.
    unsafe { call_void_a(env, obj, method, &arg) }
}

pub(super) unsafe fn call_void_4_ints(env: *mut JNIEnv, obj: jobject, method: jmethodID, a: jint, b: jint, c: jint, d: jint) {
    let args = [jvalue { i: a }, jvalue { i: b }, jvalue { i: c }, jvalue { i: d }];
    // SAFETY: `env`, `obj`, and `method` are valid JNI handles for a `(IIII)V` method.
    unsafe {
        call_void_a(env, obj, method, args.as_ptr());
    }
}

unsafe fn jni_delete_local_ref(env: *mut JNIEnv, obj: jobject) {
    if obj.is_null() || env.is_null() {
        return;
    }
    // SAFETY: `env` is a valid `JNIEnv*` and `obj` is a live local ref.
    unsafe {
        if let Some(del) = (**env).DeleteLocalRef {
            del(env, obj);
        }
    }
}

/// Encodes a Rust UTF-8 string into a Java `String` via UTF-16 (`NewString`), avoiding
/// Modified UTF-8 aborts on supplementary-plane emoji and embedded NULs.
pub(super) unsafe fn to_jstring(env: *mut JNIEnv, s: &str) -> Option<jstring> {
    const STACK_CAP: usize = 256;
    let mut stack = [0u16; STACK_CAP];
    let heap: Vec<u16>;
    // Every UTF-8 byte produces at most 1 UTF-16 code unit, so `s.len() <= STACK_CAP` always fits.
    let utf16: &[u16] = if s.len() <= STACK_CAP {
        if s.is_ascii() {
            for (dst, &b) in stack[..s.len()].iter_mut().zip(s.as_bytes()) {
                *dst = u16::from(b);
            }
            &stack[..s.len()]
        } else {
            let mut n = 0usize;
            for (dst, unit) in stack.iter_mut().zip(s.encode_utf16()) {
                *dst = unit;
                n += 1;
            }
            &stack[..n]
        }
    } else {
        let mut v = Vec::with_capacity(s.len());
        if s.is_ascii() {
            v.extend(s.bytes().map(u16::from));
        } else {
            v.extend(s.encode_utf16());
        }
        heap = v;
        &heap
    };
    let len = jsize::try_from(utf16.len()).ok()?;
    // SAFETY: `env` is valid; `NewString` reads `len` UTF-16 code units without dereferencing when 0.
    unsafe {
        let new_str = (**env).NewString?;
        let jstr = new_str(env, utf16.as_ptr(), len);
        if jni_clear_exception(env) || jstr.is_null() {
            return None;
        }
        Some(jstr)
    }
}

/// Encodes `s` into a Java `String` owned by a [`LocalRef`], deleted when it drops.
pub(super) unsafe fn to_jstring_ref(env: *mut JNIEnv, s: &str) -> Option<LocalRef> {
    // SAFETY: `env` is valid on this thread; `to_jstring` returns a live local ref, which the
    // guard now owns.
    unsafe {
        let jstr = to_jstring(env, s)?;
        Some(LocalRef::adopt(env, jstr))
    }
}

/// Decodes a Java `String` into a Rust `String` via UTF-16 (`GetStringChars`).
pub(super) unsafe fn from_jstring(env: *mut JNIEnv, jstr: jstring) -> Option<String> {
    if jstr.is_null() {
        return None;
    }
    // SAFETY: `env` and `jstr` are valid JNI handles; `GetStringChars` is paired with `ReleaseStringChars`.
    unsafe {
        let len = (**env).GetStringLength?(env, jstr);
        if len <= 0 {
            return Some(String::new());
        }
        let chars = (**env).GetStringChars?(env, jstr, ptr::null_mut());
        if chars.is_null() {
            jni_clear_exception(env);
            return None;
        }
        let slice = std::slice::from_raw_parts(chars, len as usize);
        let out = String::from_utf16_lossy(slice);
        if let Some(release) = (**env).ReleaseStringChars {
            release(env, jstr, chars);
        }
        Some(out)
    }
}

pub(super) unsafe fn to_jint_array(env: *mut JNIEnv, values: &[jint]) -> Option<jintArray> {
    let len = jsize::try_from(values.len()).ok()?;
    // SAFETY: `env` is valid; `SetIntArrayRegion` copies `len` ints when non-empty.
    unsafe {
        let arr = (**env).NewIntArray?(env, len);
        if jni_clear_exception(env) || arr.is_null() {
            return None;
        }
        if !values.is_empty() {
            let Some(set_region) = (**env).SetIntArrayRegion else {
                jni_delete_local_ref(env, arr);
                return None;
            };
            set_region(env, arr, 0, len, values.as_ptr());
            if jni_clear_exception(env) {
                jni_delete_local_ref(env, arr);
                return None;
            }
        }
        Some(arr)
    }
}

pub(super) unsafe fn to_jbyte_array(env: *mut JNIEnv, bytes: &[u8]) -> Option<LocalRef> {
    let len = jsize::try_from(bytes.len()).ok()?;
    // SAFETY: `env` is valid; `SetByteArrayRegion` copies `len` bytes when non-empty.
    unsafe {
        let arr = LocalRef::adopt(env, (**env).NewByteArray?(env, len));
        if jni_clear_exception(env) || arr.obj().is_null() {
            return None;
        }
        if !bytes.is_empty() {
            let set_region = (**env).SetByteArrayRegion?;
            set_region(env, arr.obj(), 0, len, bytes.as_ptr().cast::<jbyte>());
            if jni_clear_exception(env) {
                return None;
            }
        }
        Some(arr)
    }
}

/// Decodes a Java `byte[]` into its bytes, returning `None` when the array is null, unreadable,
/// or larger than `max_bytes` (checked before allocation).
pub(super) unsafe fn from_jbyte_array_bounded(
    env: *mut JNIEnv,
    arr: jbyteArray,
    max_bytes: usize,
) -> Option<Vec<u8>> {
    if arr.is_null() {
        return None;
    }
    // SAFETY: `env` and `arr` are valid JNI handles; `GetByteArrayRegion` writes `len` bytes.
    unsafe {
        let len = (**env).GetArrayLength?(env, arr);
        if jni_clear_exception(env) {
            return None;
        }
        if len <= 0 {
            return Some(Vec::new());
        }
        let len_usize = usize::try_from(len).ok()?;
        if len_usize > max_bytes {
            return None;
        }
        let mut buf = vec![0u8; len_usize];
        let get_region = (**env).GetByteArrayRegion?;
        get_region(env, arr, 0, len, buf.as_mut_ptr().cast::<jbyte>());
        if jni_clear_exception(env) {
            return None;
        }
        Some(buf)
    }
}

/// Decodes a Java `byte[]` into its bytes, or `None` when the array is null or unreadable.
unsafe fn from_jbyte_array(env: *mut JNIEnv, arr: jbyteArray) -> Option<Vec<u8>> {
    // SAFETY: caller upholds `from_jbyte_array_bounded` invariants on `env` and `arr`.
    unsafe { from_jbyte_array_bounded(env, arr, usize::MAX) }
}

unsafe extern "system" fn native_on_revision_changed(
    _env: *mut JNIEnv,
    _this: jobject,
    revision: jlong,
) {
    jni_guard((), || {
        if revision > 0 {
            let rev = revision as u64;
            CLIPBOARD_REVISION.store(rev, Ordering::Release);
            crate::clipboard::watch::notify_external_revision(rev);
        }
    })
}

/// Registers `dev.rune.RuneClipboard.nativeOnRevisionChanged(J)V`. Missing class is non-fatal
/// so custom hosts that only embed `RuneView` still load cleanly.
pub(super) unsafe fn register_clipboard_natives(env: *mut JNIEnv) {
    let methods = [jni_method(c"nativeOnRevisionChanged", c"(J)V", native_on_revision_changed as *const () as *mut c_void)];
    // SAFETY: `env` is a valid `JNIEnv*`; the signature matches `RuneClipboard.kt`.
    unsafe { register_natives(env, c"dev/rune/RuneClipboard", &methods); }
}

unsafe fn replace_link_target(env: *mut JNIEnv, next: Option<LinkTarget>) {
    let old = {
        let mut guard = LINK_VIEW.lock().unwrap_or_else(|e| e.into_inner());
        std::mem::replace(&mut *guard, next)
    };
    if let Some(prev) = old {
        // SAFETY: `env` is valid and `prev.obj` was created by `NewGlobalRef`.
        unsafe { jni_delete_global_ref(env, prev.obj) };
    }
}

/// Binds `RuneView.openUrl` for link launches. Replaces any previous view's global ref.
pub(super) unsafe fn set_link_target(
    env: *mut JNIEnv,
    view: jobject,
    open_url: jmethodID,
    open_in_app_browser: jmethodID,
    open_app_settings: jmethodID,
) {
    if open_url.is_null() { return; }
    // SAFETY: `env` and `view` are valid JNI handles on the UI thread.
    let global = unsafe {
        let Some(new_global) = (**env).NewGlobalRef else { return };
        let g = new_global(env, view);
        if jni_clear_exception(env) || g.is_null() { return; }
        g
    };
    // SAFETY: `env` is valid on this thread and `global` is a live global ref.
    unsafe { replace_link_target(env, Some(LinkTarget { obj: global, open_url, open_in_app_browser, open_app_settings })) };
}

pub(super) unsafe fn clear_link_target(env: *mut JNIEnv) {
    // SAFETY: `env` is valid on this thread.
    unsafe { replace_link_target(env, None) };
}

/// Caches the process-wide `dev.rune.RuneClipboard` singleton from `RuneView.getClipboard()`
/// and seeds `CLIPBOARD_REVISION`.
pub(super) unsafe fn init_clipboard(env: *mut JNIEnv, view: jobject, get_clipboard: jmethodID) {
    if CLIPBOARD.get().is_some() || get_clipboard.is_null() {
        return;
    }
    // SAFETY: `env`, `view`, and `get_clipboard` are valid JNI handles on the UI thread.
    unsafe {
        let (Some(call_obj), Some(call_long), Some(get_class), Some(new_global)) = (
            (**env).CallObjectMethodA,
            (**env).CallLongMethodA,
            (**env).GetObjectClass,
            (**env).NewGlobalRef,
        ) else {
            return;
        };
        let cb_local = LocalRef::adopt(env, call_obj(env, view, get_clipboard, ptr::null()));
        if jni_clear_exception(env) || cb_local.obj().is_null() {
            return;
        }
        let cls = LocalRef::adopt(env, get_class(env, cb_local.obj()));
        if jni_clear_exception(env) || cls.obj().is_null() {
            return;
        }
        let revision_m = method_id(env, cls.obj(), c"revision", c"()J");
        let read_text = method_id(env, cls.obj(), c"readText", c"()Ljava/lang/String;");
        let read_content = method_id(env, cls.obj(), c"readContent", c"(Z)[Ljava/lang/Object;");
        let write_text = method_id(env, cls.obj(), c"writeText", c"(Ljava/lang/String;Z)Ljava/lang/String;");
        let write_html = method_id(env, cls.obj(), c"writeHtml", c"(Ljava/lang/String;Ljava/lang/String;)Ljava/lang/String;");
        let write_image = method_id(env, cls.obj(), c"writeImage", c"([B)Ljava/lang/String;");
        let clear = method_id(env, cls.obj(), c"clear", c"()Ljava/lang/String;");
        if [revision_m, read_text, read_content, write_text, write_html, write_image, clear].iter().any(|m| m.is_null()) {
            return;
        }

        let initial_rev = call_long(env, cb_local.obj(), revision_m, ptr::null());
        if !jni_clear_exception(env) && initial_rev > 0 {
            CLIPBOARD_REVISION.store(initial_rev as u64, Ordering::Release);
        }

        let global = new_global(env, cb_local.obj());
        if jni_clear_exception(env) || global.is_null() {
            return;
        }
        let bridge = ClipboardBridge {
            obj: global,
            read_text,
            read_content,
            write_text,
            write_html,
            write_image,
            clear,
        };
        if let Err(unused) = CLIPBOARD.set(bridge) {
            jni_delete_global_ref(env, unused.obj);
        }
    }
}

/// Opens a validated `http:`, `https:`, `mailto:`, `tel:`, or `sms:` link via `RuneView.openUrl`.
pub(crate) fn open_url(url: &str) -> Result<(), String> {
    call_link_method(url, false)
}

/// Opens a validated `http:` or `https:` link in a Custom Tab via `RuneView.openInAppBrowser`.
pub(crate) fn open_in_app_browser(url: &str) -> Result<(), String> {
    call_link_method(url, true)
}

fn call_link_method(url: &str, in_app: bool) -> Result<(), String> {
    with_jni_env(|env| {
        // SAFETY: `env` is attached to the current thread. Promote the cached view global ref to a
        // local ref under the lock so we never hold `LINK_VIEW` across the Java `startActivity` call.
        unsafe {
            let (view_local, method) = {
                let guard = LINK_VIEW.lock().unwrap_or_else(|e| e.into_inner());
                let Some(target) = guard.as_ref() else {
                    return Err("no active Android view".into());
                };
                let Some(local) = LocalRef::promote(env, target.obj) else {
                    return Err("no active Android view".into());
                };
                let method = if in_app && !target.open_in_app_browser.is_null() {
                    target.open_in_app_browser
                } else {
                    target.open_url
                };
                (local, method)
            };
            let Some(url_jstr) = to_jstring_ref(env, url) else {
                return Err("failed to encode link for Android".into());
            };
            let arg = jvalue { l: url_jstr.obj() };
            let ret = LocalRef::adopt(
                env,
                (**env)
                    .CallObjectMethodA
                    .map(|call| call(env, view_local.obj(), method, &arg))
                    .unwrap_or(ptr::null_mut()),
            );
            if jni_clear_exception(env) {
                return Err("Android link launch threw an exception".into());
            }
            if ret.obj().is_null() {
                return Ok(());
            }
            Err(from_jstring(env, ret.obj()).unwrap_or_else(|| "couldn't open link".into()))
        }
    })
    .unwrap_or_else(|| Err("Android JNI unavailable".into()))
}

pub(crate) fn clipboard_available() -> bool {
    CLIPBOARD.get().is_some()
}

pub(crate) fn clipboard_revision() -> Option<u64> {
    let rev = CLIPBOARD_REVISION.load(Ordering::Acquire);
    (rev != 0).then_some(rev)
}

unsafe fn call_string_result(
    env: *mut JNIEnv,
    obj: jobject,
    method: jmethodID,
    args: *const jvalue,
) -> Result<(), String> {
    // SAFETY: caller provides a valid attached `env`, live `obj`, matching `method`, and `args`.
    unsafe {
        let Some(call) = (**env).CallObjectMethodA else {
            return Err("JNI CallObjectMethodA unavailable".into());
        };
        let ret = LocalRef::adopt(env, call(env, obj, method, args));
        if jni_clear_exception(env) {
            return Err("Android clipboard call threw an exception".into());
        }
        if ret.obj().is_null() {
            return Ok(());
        }
        Err(from_jstring(env, ret.obj()).unwrap_or_else(|| "Android clipboard failed".into()))
    }
}

fn with_clipboard_result(f: impl FnOnce(*mut JNIEnv, &ClipboardBridge) -> Result<(), String>) -> Result<(), String> {
    let Some(cb) = CLIPBOARD.get() else { return Err("Android clipboard unavailable".into()) };
    with_jni_env(|env| f(env, cb)).unwrap_or_else(|| Err("Android JNI unavailable".into()))
}

pub(crate) fn clipboard_write_text(text: &str, sensitive: bool) -> Result<(), String> {
    with_clipboard_result(|env, cb| {
        // SAFETY: `env` is attached on this thread and `cb` holds process-wide global handles.
        unsafe {
            let Some(jtext) = to_jstring_ref(env, text) else { return Err("failed to encode clipboard text".into()) };
            let args = [jvalue { l: jtext.obj() }, jvalue { z: jni_bool(sensitive) }];
            call_string_result(env, cb.obj, cb.write_text, args.as_ptr())
        }
    })
}

pub(crate) fn clipboard_write_html(text: &str, html: &str) -> Result<(), String> {
    with_clipboard_result(|env, cb| {
        // SAFETY: `env` is attached on this thread and `cb` holds process-wide global handles.
        unsafe {
            let Some(jtext) = to_jstring_ref(env, text) else { return Err("failed to encode clipboard text".into()) };
            let Some(jhtml) = to_jstring_ref(env, html) else { return Err("failed to encode clipboard HTML".into()) };
            let args = [jvalue { l: jtext.obj() }, jvalue { l: jhtml.obj() }];
            call_string_result(env, cb.obj, cb.write_html, args.as_ptr())
        }
    })
}

pub(crate) fn clipboard_write_image(png: &[u8]) -> Result<(), String> {
    with_clipboard_result(|env, cb| {
        // SAFETY: `env` is attached on this thread and `cb` holds process-wide global handles.
        unsafe {
            let Some(jbytes) = to_jbyte_array(env, png) else { return Err("failed to allocate clipboard image buffer".into()) };
            let arg = jvalue { l: jbytes.obj() };
            call_string_result(env, cb.obj, cb.write_image, &arg)
        }
    })
}

pub(crate) fn clipboard_clear() -> Result<(), String> {
    with_clipboard_result(|env, cb| {
        // SAFETY: `env` is attached on this thread and `cb` holds process-wide global handles.
        unsafe { call_string_result(env, cb.obj, cb.clear, ptr::null()) }
    })
}

pub(crate) fn clipboard_read_text() -> Option<String> {
    let cb = CLIPBOARD.get()?;
    with_jni_env(|env| {
        // SAFETY: `env` is attached on this thread and `cb` holds process-wide global handles.
        unsafe {
            let call = (**env).CallObjectMethodA?;
            let ret = LocalRef::adopt(env, call(env, cb.obj, cb.read_text, ptr::null()));
            if jni_clear_exception(env) || ret.obj().is_null() {
                return None;
            }
            from_jstring(env, ret.obj())
        }
    })
    .flatten()
}

pub(crate) fn clipboard_read_content(
    include_image: bool,
) -> Option<(Option<String>, Option<String>, Option<Vec<u8>>)> {
    let cb = CLIPBOARD.get()?;
    with_jni_env(|env| {
        // SAFETY: `env` is attached on this thread and `cb` holds process-wide global handles.
        unsafe {
            let call = (**env).CallObjectMethodA?;
            let get_len = (**env).GetArrayLength?;
            let get_elem = (**env).GetObjectArrayElement?;
            let arg = jvalue { z: jni_bool(include_image) };
            let arr = LocalRef::adopt(env, call(env, cb.obj, cb.read_content, &arg));
            if jni_clear_exception(env) || arr.obj().is_null() { return None; }
            let len = get_len(env, arr.obj());
            if jni_clear_exception(env) || len < 3 { return None; }
            // Check after each read: the next JNI call must not run with an exception pending.
            let mut elems: [jobject; 3] = [ptr::null_mut(); 3];
            let mut failed = false;
            for (index, elem) in (0..).zip(elems.iter_mut()) {
                *elem = get_elem(env, arr.obj(), index);
                if jni_clear_exception(env) { failed = true; break; }
            }
            let [text_obj, html_obj, png_obj] = elems.map(|e| LocalRef::adopt(env, e));
            if failed { return None; }
            Some((
                from_jstring(env, text_obj.obj()),
                from_jstring(env, html_obj.obj()),
                from_jbyte_array(env, png_obj.obj()),
            ))
        }
    })
    .flatten()
}
