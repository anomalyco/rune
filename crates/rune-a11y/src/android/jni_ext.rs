//! Minimal raw `rune_core::android_ffi` wrapper for the Android accessibility bridge.
//!
//! Every JNI call checks and clears pending Java exceptions via `ExceptionCheck` /
//! `ExceptionClear` so a thrown Java exception never triggers ART CheckJNI aborts on
//! subsequent calls. Every temporary local reference is wrapped in [`Local`] so
//! `DeleteLocalRef` runs automatically on drop.

#![allow(unsafe_code)]
#![deny(unsafe_op_in_unsafe_fn)]

use core::ffi::CStr;
use core::marker::PhantomData;
use core::ptr;
use std::sync::OnceLock;

use rune_core::android_ffi::{
    JNI_FALSE, JNI_TRUE, JNIEnv, jboolean, jclass, jfieldID, jfloat, jint, jintArray, jmethodID,
    jobject, jsize, jstring, jvalue,
};

use super::util::Range;

#[inline]
pub(crate) fn jbool(value: bool) -> jboolean {
    if value { JNI_TRUE } else { JNI_FALSE }
}

#[inline]
fn args_ptr(args: &[jvalue]) -> *const jvalue {
    if args.is_empty() {
        ptr::null()
    } else {
        args.as_ptr()
    }
}

/// Thread-affine handle to a non-null `JNIEnv*` with a valid function table.
#[derive(Clone, Copy)]
pub(crate) struct Jni<'a> {
    env: *mut JNIEnv,
    _marker: PhantomData<fn(&'a ()) -> &'a ()>,
}

/// Owned JNI local reference deleted automatically when dropped unless released via [`Self::into_raw`].
pub(crate) struct Local<'a> {
    jni: Jni<'a>,
    raw: jobject,
}

impl<'a> Local<'a> {
    #[inline]
    pub(crate) fn new(jni: Jni<'a>, raw: jobject) -> Self {
        Self { jni, raw }
    }

    #[inline]
    pub(crate) fn raw(&self) -> jobject {
        self.raw
    }

    #[inline]
    pub(crate) fn is_null(&self) -> bool {
        self.raw.is_null()
    }

    /// Releases ownership of the local reference to pass back to the JVM without deleting it.
    #[inline]
    pub(crate) fn into_raw(self) -> jobject {
        let raw = self.raw;
        core::mem::forget(self);
        raw
    }
}

impl Drop for Local<'_> {
    fn drop(&mut self) {
        self.jni.delete_local_ref(self.raw);
    }
}

impl<'a> Jni<'a> {
    /// Wraps a raw `JNIEnv*` valid for the duration of the current JNI frame.
    ///
    /// # Safety
    /// `env` must be null or a valid `JNIEnv*` attached to the current thread for lifetime `'a`.
    pub(crate) unsafe fn from_raw(env: *mut JNIEnv) -> Option<Self> {
        if env.is_null() {
            return None;
        }
        // SAFETY: `env` is non-null and valid per caller contract; checking its vtable pointer.
        if unsafe { (*env).is_null() } {
            return None;
        }
        Some(Self {
            env,
            _marker: PhantomData,
        })
    }

    /// Returns `true` and clears the exception if one is currently pending on this thread.
    pub(crate) fn check_and_clear_exception(self) -> bool {
        // SAFETY: `self.env` and its `JNINativeInterface_` vtable are non-null for `'a`.
        unsafe {
            if let Some(check) = (**self.env).ExceptionCheck
                && check(self.env) != JNI_FALSE
            {
                if let Some(clear) = (**self.env).ExceptionClear {
                    clear(self.env);
                }
                return true;
            }
            false
        }
    }

    pub(crate) fn delete_local_ref(self, obj: jobject) {
        if obj.is_null() {
            return;
        }
        // SAFETY: `self.env` is valid and `obj` is an owned non-null local reference.
        unsafe {
            if let Some(del) = (**self.env).DeleteLocalRef {
                del(self.env, obj);
            }
        }
    }

    pub(crate) fn delete_global_ref(self, obj: jobject) {
        if obj.is_null() {
            return;
        }
        // SAFETY: `self.env` is valid and `obj` is an owned non-null global reference.
        unsafe {
            if let Some(del) = (**self.env).DeleteGlobalRef {
                del(self.env, obj);
            }
        }
    }

    pub(crate) fn new_global_ref(self, obj: jobject) -> Option<jobject> {
        if obj.is_null() {
            return None;
        }
        // SAFETY: `self.env` is valid and `obj` is a live JNI reference.
        unsafe {
            let f = (**self.env).NewGlobalRef?;
            let g = f(self.env, obj);
            if self.check_and_clear_exception() || g.is_null() {
                return None;
            }
            Some(g)
        }
    }

    pub(crate) fn find_class(self, name: &CStr) -> Option<Local<'a>> {
        // SAFETY: `self.env` is valid and `name` is a NUL-terminated JNI class descriptor.
        unsafe {
            let f = (**self.env).FindClass?;
            let cls = Local::new(self, f(self.env, name.as_ptr()));
            if self.check_and_clear_exception() || cls.is_null() {
                return None;
            }
            Some(cls)
        }
    }

    pub(crate) fn get_object_class(self, obj: jobject) -> Option<Local<'a>> {
        if obj.is_null() {
            return None;
        }
        // SAFETY: `self.env` is valid and `obj` is a non-null live JNI object reference.
        unsafe {
            let f = (**self.env).GetObjectClass?;
            let cls = Local::new(self, f(self.env, obj));
            if self.check_and_clear_exception() || cls.is_null() {
                return None;
            }
            Some(cls)
        }
    }

    pub(crate) fn get_method_id(self, cls: jclass, name: &CStr, sig: &CStr) -> Option<jmethodID> {
        if cls.is_null() {
            return None;
        }
        // SAFETY: `self.env` and `cls` are valid; `name` and `sig` are NUL-terminated.
        unsafe {
            let f = (**self.env).GetMethodID?;
            let id = f(self.env, cls, name.as_ptr(), sig.as_ptr());
            if self.check_and_clear_exception() || id.is_null() {
                return None;
            }
            Some(id)
        }
    }

    pub(crate) fn get_static_method_id(
        self,
        cls: jclass,
        name: &CStr,
        sig: &CStr,
    ) -> Option<jmethodID> {
        if cls.is_null() {
            return None;
        }
        // SAFETY: `self.env` and `cls` are valid; `name` and `sig` are NUL-terminated.
        unsafe {
            let f = (**self.env).GetStaticMethodID?;
            let id = f(self.env, cls, name.as_ptr(), sig.as_ptr());
            if self.check_and_clear_exception() || id.is_null() {
                return None;
            }
            Some(id)
        }
    }

    pub(crate) fn get_static_field_id(
        self,
        cls: jclass,
        name: &CStr,
        sig: &CStr,
    ) -> Option<jfieldID> {
        if cls.is_null() {
            return None;
        }
        // SAFETY: `self.env` and `cls` are valid; `name` and `sig` are NUL-terminated.
        unsafe {
            let f = (**self.env).GetStaticFieldID?;
            let id = f(self.env, cls, name.as_ptr(), sig.as_ptr());
            if self.check_and_clear_exception() || id.is_null() {
                return None;
            }
            Some(id)
        }
    }

    pub(crate) fn get_static_obj_field(
        self,
        cls: jclass,
        name: &CStr,
        sig: &CStr,
    ) -> Option<Local<'a>> {
        let fid = self.get_static_field_id(cls, name, sig)?;
        // SAFETY: `self.env`, `cls`, and `fid` are valid static object field handles.
        unsafe {
            let f = (**self.env).GetStaticObjectField?;
            let obj = Local::new(self, f(self.env, cls, fid));
            if self.check_and_clear_exception() {
                return None;
            }
            Some(obj)
        }
    }

    pub(crate) fn new_object(self, cls: jclass, sig: &CStr, args: &[jvalue]) -> Option<Local<'a>> {
        let mid = self.get_method_id(cls, c"<init>", sig)?;
        // SAFETY: `self.env`, `cls`, `mid`, and `args` match the constructor signature `sig`.
        unsafe {
            let f = (**self.env).NewObjectA?;
            let obj = Local::new(self, f(self.env, cls, mid, args_ptr(args)));
            if self.check_and_clear_exception() || obj.is_null() {
                return None;
            }
            Some(obj)
        }
    }

    pub(crate) fn call_obj(
        self,
        obj: jobject,
        name: &CStr,
        sig: &CStr,
        args: &[jvalue],
    ) -> Option<Local<'a>> {
        let cls = self.get_object_class(obj)?;
        let mid = self.get_method_id(cls.raw(), name, sig)?;
        // SAFETY: `self.env`, `obj`, `mid`, and `args` match the Java method signature `sig`.
        unsafe {
            let f = (**self.env).CallObjectMethodA?;
            let res = Local::new(self, f(self.env, obj, mid, args_ptr(args)));
            if self.check_and_clear_exception() {
                return None;
            }
            Some(res)
        }
    }

    pub(crate) fn call_static_obj(
        self,
        cls: jclass,
        name: &CStr,
        sig: &CStr,
        args: &[jvalue],
    ) -> Option<Local<'a>> {
        let mid = self.get_static_method_id(cls, name, sig)?;
        // SAFETY: `self.env`, `cls`, `mid`, and `args` match the static method signature `sig`.
        unsafe {
            let f = (**self.env).CallStaticObjectMethodA?;
            let res = Local::new(self, f(self.env, cls, mid, args_ptr(args)));
            if self.check_and_clear_exception() {
                return None;
            }
            Some(res)
        }
    }

    pub(crate) fn call_void(
        self,
        obj: jobject,
        name: &CStr,
        sig: &CStr,
        args: &[jvalue],
    ) -> bool {
        let Some(cls) = self.get_object_class(obj) else {
            return false;
        };
        let Some(mid) = self.get_method_id(cls.raw(), name, sig) else {
            return false;
        };
        // SAFETY: `self.env`, `obj`, `mid`, and `args` match the void method signature `sig`.
        unsafe {
            let Some(f) = (**self.env).CallVoidMethodA else {
                return false;
            };
            f(self.env, obj, mid, args_ptr(args));
            !self.check_and_clear_exception()
        }
    }

    pub(crate) fn call_bool(
        self,
        obj: jobject,
        name: &CStr,
        sig: &CStr,
        args: &[jvalue],
    ) -> Option<bool> {
        let cls = self.get_object_class(obj)?;
        let mid = self.get_method_id(cls.raw(), name, sig)?;
        // SAFETY: `self.env`, `obj`, `mid`, and `args` match the boolean method signature `sig`.
        unsafe {
            let f = (**self.env).CallBooleanMethodA?;
            let val = f(self.env, obj, mid, args_ptr(args));
            if self.check_and_clear_exception() {
                return None;
            }
            Some(val != JNI_FALSE)
        }
    }

    pub(crate) fn call_int(
        self,
        obj: jobject,
        name: &CStr,
        sig: &CStr,
        args: &[jvalue],
    ) -> Option<jint> {
        let cls = self.get_object_class(obj)?;
        let mid = self.get_method_id(cls.raw(), name, sig)?;
        // SAFETY: `self.env`, `obj`, `mid`, and `args` match the int method signature `sig`.
        unsafe {
            let f = (**self.env).CallIntMethodA?;
            let val = f(self.env, obj, mid, args_ptr(args));
            if self.check_and_clear_exception() {
                return None;
            }
            Some(val)
        }
    }

    pub(crate) fn call_float(
        self,
        obj: jobject,
        name: &CStr,
        sig: &CStr,
        args: &[jvalue],
    ) -> Option<jfloat> {
        let cls = self.get_object_class(obj)?;
        let mid = self.get_method_id(cls.raw(), name, sig)?;
        // SAFETY: `self.env`, `obj`, `mid`, and `args` match the float method signature `sig`.
        unsafe {
            let f = (**self.env).CallFloatMethodA?;
            let val = f(self.env, obj, mid, args_ptr(args));
            if self.check_and_clear_exception() {
                return None;
            }
            Some(val)
        }
    }

    /// Encodes a Rust UTF-8 string into a Java `String` via UTF-16 (`NewString`), avoiding
    /// Modified UTF-8 aborts on supplementary-plane emoji and interior NULs.
    pub(crate) fn new_utf16_string(self, s: &str) -> Option<Local<'a>> {
        const STACK_CAP: usize = 256;
        let mut stack = [0u16; STACK_CAP];
        let heap: Vec<u16>;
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
        // SAFETY: `self.env` is valid; `NewString` reads `len` UTF-16 units without dereferencing when 0.
        unsafe {
            let f = (**self.env).NewString?;
            let obj = Local::new(self, f(self.env, utf16.as_ptr(), len));
            if self.check_and_clear_exception() || obj.is_null() {
                return None;
            }
            Some(obj)
        }
    }

    /// Decodes a non-null Java `String` into UTF-8 via UTF-16 (`GetStringLength` /
    /// `GetStringChars`), preserving supplementary-plane characters and interior NULs without
    /// Modified UTF-8 conversion hazards. Unpaired surrogates become `U+FFFD`.
    pub(crate) fn get_utf16_string(self, jstr: jstring) -> Option<String> {
        if jstr.is_null() {
            return None;
        }
        // SAFETY: `self.env` is valid and `jstr` is a non-null `java.lang.String` reference;
        // `GetStringChars` is paired with `ReleaseStringChars` on every non-null return.
        unsafe {
            let get_len = (**self.env).GetStringLength?;
            let len = get_len(self.env, jstr);
            if self.check_and_clear_exception() || len < 0 {
                return None;
            }
            if len == 0 {
                return Some(String::new());
            }
            let len_usize = usize::try_from(len).ok()?;
            let get_chars = (**self.env).GetStringChars?;
            let chars = get_chars(self.env, jstr, ptr::null_mut());
            if chars.is_null() {
                self.check_and_clear_exception();
                return None;
            }
            if self.check_and_clear_exception() {
                if let Some(release) = (**self.env).ReleaseStringChars {
                    release(self.env, jstr, chars);
                }
                return None;
            }
            let slice = core::slice::from_raw_parts(chars, len_usize);
            let decoded = String::from_utf16_lossy(slice);
            if let Some(release) = (**self.env).ReleaseStringChars {
                release(self.env, jstr, chars);
            }
            Some(decoded)
        }
    }

    pub(crate) fn new_int_array(self, len: jsize) -> Option<Local<'a>> {
        // SAFETY: `self.env` is valid and `len` is the requested Java `int[]` length.
        unsafe {
            let f = (**self.env).NewIntArray?;
            let arr = Local::new(self, f(self.env, len));
            if self.check_and_clear_exception() || arr.is_null() {
                return None;
            }
            Some(arr)
        }
    }

    pub(crate) fn get_int_array_region(self, arr: jintArray, buf: &mut [jint]) -> bool {
        if arr.is_null() {
            return false;
        }
        let Ok(len) = jsize::try_from(buf.len()) else {
            return false;
        };
        // SAFETY: `self.env` and `arr` are valid, and `buf` holds `len` writable `jint` elements.
        unsafe {
            let Some(f) = (**self.env).GetIntArrayRegion else {
                return false;
            };
            f(self.env, arr, 0, len, buf.as_mut_ptr());
            !self.check_and_clear_exception()
        }
    }
}

pub(crate) fn bundle_contains_key(jni: Jni<'_>, bundle: jobject, key: &str) -> Option<bool> {
    let key = jni.new_utf16_string(key)?;
    jni.call_bool(
        bundle,
        c"containsKey",
        c"(Ljava/lang/String;)Z",
        &[jvalue { l: key.raw() }],
    )
}

pub(crate) fn bundle_get_int(jni: Jni<'_>, bundle: jobject, key: &str) -> Option<jint> {
    let key = jni.new_utf16_string(key)?;
    jni.call_int(
        bundle,
        c"getInt",
        c"(Ljava/lang/String;)I",
        &[jvalue { l: key.raw() }],
    )
}

pub(crate) fn bundle_get_float(jni: Jni<'_>, bundle: jobject, key: &str) -> Option<jfloat> {
    let key = jni.new_utf16_string(key)?;
    jni.call_float(
        bundle,
        c"getFloat",
        c"(Ljava/lang/String;)F",
        &[jvalue { l: key.raw() }],
    )
}

pub(crate) fn bundle_get_bool(jni: Jni<'_>, bundle: jobject, key: &str) -> Option<bool> {
    let key = jni.new_utf16_string(key)?;
    jni.call_bool(
        bundle,
        c"getBoolean",
        c"(Ljava/lang/String;)Z",
        &[jvalue { l: key.raw() }],
    )
}

/// Reads `Bundle.getCharSequence(key)` as UTF-8, returning `Some(None)` when the key is absent or
/// mapped to `null` (or `toString()` returns `null`), and `None` if a JNI call fails or throws.
pub(crate) fn bundle_get_char_sequence(
    jni: Jni<'_>,
    bundle: jobject,
    key: &str,
) -> Option<Option<Box<str>>> {
    let key = jni.new_utf16_string(key)?;
    let seq = jni.call_obj(
        bundle,
        c"getCharSequence",
        c"(Ljava/lang/String;)Ljava/lang/CharSequence;",
        &[jvalue { l: key.raw() }],
    )?;
    if seq.is_null() {
        return Some(None);
    }
    let jstr = jni.call_obj(seq.raw(), c"toString", c"()Ljava/lang/String;", &[])?;
    if jstr.is_null() {
        return Some(None);
    }
    jni.get_utf16_string(jstr.raw())
        .map(|s| Some(s.into_boxed_str()))
}

pub(crate) fn get_package_name<'a>(jni: Jni<'a>, view: jobject) -> Option<Local<'a>> {
    let ctx = jni.call_obj(view, c"getContext", c"()Landroid/content/Context;", &[])?;
    if ctx.is_null() {
        return None;
    }
    let pkg = jni.call_obj(ctx.raw(), c"getPackageName", c"()Ljava/lang/String;", &[])?;
    (!pkg.is_null()).then_some(pkg)
}

struct GlobalObj(jobject);
// SAFETY: JNI global references are process-wide for the ART process lifetime and safe to read
// across threads through a thread-attached `JNIEnv*`.
unsafe impl Send for GlobalObj {}
// SAFETY: `AccessibilityManager.isEnabled()` is safe to call from the UI thread via a shared global ref.
unsafe impl Sync for GlobalObj {}

pub(crate) fn is_accessibility_enabled(jni: Jni<'_>, view: jobject) -> bool {
    static MANAGER: OnceLock<GlobalObj> = OnceLock::new();
    let manager = if let Some(cached) = MANAGER.get() {
        cached.0
    } else {
        let Some(ctx) = jni.call_obj(view, c"getContext", c"()Landroid/content/Context;", &[])
        else {
            return false;
        };
        if ctx.is_null() {
            return false;
        }
        let Some(svc_name) = jni.new_utf16_string("accessibility") else {
            return false;
        };
        let Some(mgr_local) = jni.call_obj(
            ctx.raw(),
            c"getSystemService",
            c"(Ljava/lang/String;)Ljava/lang/Object;",
            &[jvalue { l: svc_name.raw() }],
        ) else {
            return false;
        };
        if mgr_local.is_null() {
            return false;
        }
        let Some(global) = jni.new_global_ref(mgr_local.raw()) else {
            return false;
        };
        if let Err(unused) = MANAGER.set(GlobalObj(global)) {
            jni.delete_global_ref(unused.0);
        }
        let Some(cached) = MANAGER.get() else {
            return false;
        };
        cached.0
    };
    jni.call_bool(manager, c"isEnabled", c"()Z", &[])
        .unwrap_or(false)
}

pub(crate) fn range_to_java<'a>(jni: Jni<'a>, range: Range) -> Option<Local<'a>> {
    let cls = jni.find_class(c"android/view/accessibility/AccessibilityNodeInfo$RangeInfo")?;
    let info = jni.call_static_obj(
        cls.raw(),
        c"obtain",
        c"(IFFF)Landroid/view/accessibility/AccessibilityNodeInfo$RangeInfo;",
        &[
            jvalue { i: range.range_type() },
            jvalue { f: range.min as jfloat },
            jvalue { f: range.max as jfloat },
            jvalue { f: range.current as jfloat },
        ],
    )?;
    (!info.is_null()).then_some(info)
}