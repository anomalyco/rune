//! Typed `jni-sys` JNI 1.6 C ABI helpers for the Android notification backend.
//!
//! Uses `jni_sys::JNIInvokeInterface_` and `jni_sys::JNINativeInterface_` named function-table
//! fields directly (matching `rune`'s Android host) instead of raw vtable slot indices or
//! slot-to-function `transmute` casts. Every string crosses JNI via UTF-16 (`NewString` /
//! `GetStringChars`) to handle supplementary-plane emoji and interior NUL bytes safely under
//! CheckJNI.
//!
//! Remaining FFI proof obligations: `JavaVM` process lifetime, `JNIEnv` thread affinity (scoped
//! via invariant [`Env<'a>`] and [`LocalRef<'a>`]), matching `jmethodID`/`jfieldID` runtime
//! descriptors against `jvalue` argument slices, `GlobalRef` lifecycle across `HostRefs`, and
//! the single POSIX `dlsym` pointer cast for `JNI_GetCreatedJavaVMs`.

#![allow(unsafe_code)]

mod calls;
mod strings;
mod vm;

use std::ffi::{CStr, c_void};
use std::marker::PhantomData;
use std::ptr::{self, NonNull};

use jni_sys::{
    _jobject, JNI_EDETACHED, JNI_OK, JNI_VERSION_1_6, JNIEnv, JNIInvokeInterface_,
    JNINativeInterface_, jclass, jfieldID, jmethodID,
};
pub(super) use self::vm::discover_java_vm;
pub(super) use jni_sys::{JNI_FALSE, JNI_TRUE, JavaVM, jint, jobject, jvalue};

/// Returns `vm`'s `JNIInvokeInterface_` function table when both `vm` and its table pointer are
/// non-null.
///
/// # Safety
/// `vm` must be null or a valid `JavaVM*` whose first word points to a live `JNIInvokeInterface_`
/// table for at least `'a`.
unsafe fn vm_table<'a>(vm: *mut JavaVM) -> Option<&'a JNIInvokeInterface_> {
    if vm.is_null() {
        return None;
    }
    // SAFETY: caller guarantees `vm` is valid and points to a live `JNIInvokeInterface_` pointer.
    unsafe { (*vm).as_ref() }
}

struct DetachGuard(NonNull<JavaVM>);

impl Drop for DetachGuard {
    fn drop(&mut self) {
        let vm = self.0.as_ptr();
        // SAFETY: `vm` is the live process `JavaVM*` that `with_env` attached on this thread.
        unsafe {
            if let Some(detach) = vm_table(vm).and_then(|t| t.DetachCurrentThread) {
                let _ = detach(vm);
            }
        }
    }
}

/// Scoped, thread-affine handle to an attached `JNIEnv*` whose `JNINativeInterface_` function
/// table pointer is non-null and whose entry state has no pending Java exception.
///
/// Invariant in `'a`, `!Send`, and `!Sync`, so neither `Env<'a>` nor any [`LocalRef<'a>`] derived
/// from it can escape [`with_env`] or cross threads.
#[derive(Clone, Copy)]
pub(super) struct Env<'a> {
    raw: NonNull<JNIEnv>,
    table: &'a JNINativeInterface_,
    /// Invariance marker for `'a`; `NonNull` already makes `Env` `!Send` and `!Sync`.
    _scope: PhantomData<fn(&'a ()) -> &'a ()>,
}

/// Runs `f` with a thread-attached [`Env`], automatically detaching on exit (including unwind) if
/// this call attached the thread.
///
/// Returns `None` if `vm` is null, attachment fails, the `JNIEnv` function table is null, or an
/// already-attached caller enters with a pending Java exception (preserving the caller's exception
/// untouched).
///
/// # Safety
/// `vm` must be null or a valid `JavaVM*` live for the remainder of the process lifetime.
pub(super) unsafe fn with_env<R>(
    vm: *mut JavaVM,
    f: impl for<'a> FnOnce(Env<'a>) -> R,
) -> Option<R> {
    let vm_nn = NonNull::new(vm)?;
    let mut env_ptr: *mut c_void = ptr::null_mut();
    // SAFETY: `vm` is valid for the process lifetime per caller contract; `GetEnv` writes the
    // calling thread's `JNIEnv*` into `env_ptr`.
    let (vtable, rc) = unsafe {
        let vtable = vm_table(vm)?;
        let rc = (vtable.GetEnv?)(vm, &mut env_ptr, JNI_VERSION_1_6);
        (vtable, rc)
    };
    let _detach = if rc == JNI_EDETACHED {
        // SAFETY: attaching the current Rust thread writes a valid `JNIEnv*` into `env_ptr`.
        let attach_rc = unsafe { (vtable.AttachCurrentThread?)(vm, &mut env_ptr, ptr::null_mut()) };
        if attach_rc != JNI_OK {
            return None;
        }
        Some(DetachGuard(vm_nn))
    } else if rc == JNI_OK {
        None
    } else {
        return None;
    };
    let raw = NonNull::new(env_ptr.cast::<JNIEnv>())?;
    // SAFETY: `raw` is attached to the current thread until `_detach` drops after `f` returns,
    // and its first word points to ART's static `JNINativeInterface_` table.
    let table = unsafe { (*raw.as_ptr()).as_ref()? };
    let env = Env {
        raw,
        table,
        _scope: PhantomData,
    };
    if env.has_pending_exception() {
        return None;
    }
    Some(f(env))
}

/// Runs `f` with a thread-attached [`Env`], discarding whether attachment succeeded.
///
/// # Safety
/// `vm` must be null or a valid `JavaVM*` live for the remainder of the process lifetime.
pub(super) unsafe fn with_env_void(vm: *mut JavaVM, f: impl for<'a> FnOnce(Env<'a>)) {
    // SAFETY: caller upholds `with_env`'s `vm` contract.
    if unsafe { with_env(vm, f) }.is_none() {}
}

/// RAII owner of a non-null JNI local reference scoped to an [`Env<'a>`] (`!Send`, `!Sync`).
///
/// Automatically calls `DeleteLocalRef` on drop. The invariant `'a` lifetime prevents returning a
/// local reference out of [`with_env`] past thread detachment.
pub(super) struct LocalRef<'a> {
    env: Env<'a>,
    obj: NonNull<_jobject>,
}

impl<'a> LocalRef<'a> {
    /// Clears any pending exception on `env` and adopts `obj`, dropping it if an exception was
    /// pending or returning `None` if `obj` is null.
    ///
    /// # Safety
    /// `obj` must be null or a newly created, unowned JNI local reference belonging to `env`.
    unsafe fn adopt_checked(env: Env<'a>, obj: jobject) -> Option<Self> {
        let threw = env.clear_exception();
        let guard = Self {
            env,
            obj: NonNull::new(obj)?,
        };
        if threw { None } else { Some(guard) }
    }

    /// Promotes a live global or local reference into a new local reference owned by this guard.
    ///
    /// # Safety
    /// `obj` must be null or a live JNI local/global reference valid on `env`'s thread.
    pub(super) unsafe fn promote(env: Env<'a>, obj: jobject) -> Option<Self> {
        if obj.is_null() {
            return None;
        }
        let new_local = env.table.NewLocalRef?;
        // SAFETY: `env` is attached with no pending exception, `obj` is live per caller contract,
        // and `NewLocalRef` returns null or a fresh unowned local reference.
        unsafe { Self::adopt_checked(env, new_local(env.as_ptr(), obj)) }
    }

    #[inline]
    pub(super) fn obj(&self) -> jobject {
        self.obj.as_ptr()
    }
}

impl Drop for LocalRef<'_> {
    fn drop(&mut self) {
        if let Some(del) = self.env.table.DeleteLocalRef {
            // SAFETY: `self.obj` is an owned non-null local reference created on `self.env`'s
            // thread; `DeleteLocalRef` is safe even if a Java exception is pending.
            unsafe { del(self.env.as_ptr(), self.obj.as_ptr()) };
        }
    }
}

/// RAII owner of a non-null `java.lang.Class` (`jclass`) local reference scoped to [`Env<'a>`].
///
/// Constructed exclusively by [`Env::find_class`] and [`Env::get_object_class`], guaranteeing
/// that class-only JNI calls (`GetMethodID`, `GetFieldID`, `IsInstanceOf`, etc.) receive an
/// actual `java.lang.Class` reference.
pub(super) struct LocalClass<'a>(LocalRef<'a>);

impl LocalClass<'_> {
    #[inline]
    pub(super) fn as_raw(&self) -> jclass {
        self.0.obj()
    }
}

#[inline]
fn args_ptr(args: &[jvalue]) -> *const jvalue {
    if args.is_empty() {
        ptr::null()
    } else {
        args.as_ptr()
    }
}

impl<'a> Env<'a> {
    #[inline]
    fn as_ptr(self) -> *mut JNIEnv {
        self.raw.as_ptr()
    }

    fn has_pending_exception(self) -> bool {
        let Some(check) = self.table.ExceptionCheck else {
            return false;
        };
        // SAFETY: `self` is an attached `JNIEnv*` on this thread; `ExceptionCheck` is safe to
        // call regardless of pending exception state.
        unsafe { check(self.as_ptr()) != JNI_FALSE }
    }

    fn clear_exception(self) -> bool {
        if !self.has_pending_exception() {
            return false;
        }
        if let Some(clear) = self.table.ExceptionClear {
            // SAFETY: `self` is an attached `JNIEnv*` on this thread; `ExceptionClear` is safe
            // to call with a pending exception.
            unsafe { clear(self.as_ptr()) };
        }
        true
    }

    #[inline]
    fn ok<T>(self, val: T) -> Option<T> {
        (!self.clear_exception()).then_some(val)
    }

    #[inline]
    fn ok_ptr<T>(self, ptr: *mut T) -> Option<*mut T> {
        (!self.clear_exception() && !ptr.is_null()).then_some(ptr)
    }

    /// Creates a new JNI global reference for `obj`, or returns null on failure (clearing any
    /// pending exception and releasing any non-null reference if an exception was pending).
    pub(super) fn new_global_ref(self, obj: &LocalRef<'a>) -> jobject {
        let Some(new_global) = self.table.NewGlobalRef else {
            return ptr::null_mut();
        };
        // SAFETY: `self` is attached with no pending exception and `obj` is a live non-null local
        // reference on this thread.
        let g = unsafe { new_global(self.as_ptr(), obj.obj()) };
        if self.clear_exception() {
            // SAFETY: `g` is null or a fresh unowned global reference created on `self`'s VM;
            // delete it so the global-reference table slot does not leak.
            unsafe { self.delete_global_ref(g) };
            ptr::null_mut()
        } else {
            g
        }
    }

    /// Releases an owned JNI global reference (null is a harmless no-op).
    ///
    /// # Safety
    /// `obj` must be null or an owned JNI global reference created by the same `JavaVM` as `self`
    /// that will not be used or deleted again after this call.
    pub(super) unsafe fn delete_global_ref(self, obj: jobject) {
        if obj.is_null() {
            return;
        }
        if let Some(del) = self.table.DeleteGlobalRef {
            // SAFETY: `self` is attached to the owning `JavaVM` and `obj` is an owned global ref.
            unsafe { del(self.as_ptr(), obj) };
        }
    }

    /// Looks up a class by ASCII JNI internal name (e.g. `c"android/content/Context"`).
    pub(super) fn find_class(self, name: &CStr) -> Option<LocalClass<'a>> {
        if !name.to_bytes().is_ascii() {
            return None;
        }
        let find = self.table.FindClass?;
        // SAFETY: `self` is attached with no pending exception, ASCII `CStr` is valid
        // NUL-terminated Modified UTF-8, and `FindClass` returns null or a fresh `jclass` ref.
        unsafe { LocalRef::adopt_checked(self, find(self.as_ptr(), name.as_ptr())) }.map(LocalClass)
    }

    /// Returns the runtime `java.lang.Class` of `obj`.
    pub(super) fn get_object_class(self, obj: &LocalRef<'a>) -> Option<LocalClass<'a>> {
        let get = self.table.GetObjectClass?;
        // SAFETY: `self` is attached with no pending exception, `obj` is a live non-null local
        // reference, and `GetObjectClass` returns null or a fresh `jclass` local reference.
        unsafe { LocalRef::adopt_checked(self, get(self.as_ptr(), obj.obj())) }.map(LocalClass)
    }

    /// Reports whether `obj` is an instance of `cls`.
    pub(super) fn is_instance_of(self, obj: &LocalRef<'a>, cls: &LocalClass<'a>) -> bool {
        let Some(check) = self.table.IsInstanceOf else {
            return false;
        };
        // SAFETY: `self` is attached with no pending exception, `obj` is a live local reference,
        // and `cls` is a live `java.lang.Class` local reference.
        let res = unsafe { check(self.as_ptr(), obj.obj(), cls.as_raw()) };
        !self.clear_exception() && res != JNI_FALSE
    }

    /// Resolves an instance method ID using ASCII JNI name and descriptor strings.
    pub(super) fn get_method_id(
        self,
        cls: &LocalClass<'a>,
        name: &CStr,
        sig: &CStr,
    ) -> Option<jmethodID> {
        if !name.to_bytes().is_ascii() || !sig.to_bytes().is_ascii() {
            return None;
        }
        let get = self.table.GetMethodID?;
        // SAFETY: `self` is attached with no pending exception, `cls` is a live `java.lang.Class`,
        // and ASCII `CStr`s are valid NUL-terminated Modified UTF-8 strings.
        let id = unsafe { get(self.as_ptr(), cls.as_raw(), name.as_ptr(), sig.as_ptr()) };
        self.ok_ptr(id)
    }

    /// Resolves a static method ID using ASCII JNI name and descriptor strings.
    pub(super) fn get_static_method_id(
        self,
        cls: &LocalClass<'a>,
        name: &CStr,
        sig: &CStr,
    ) -> Option<jmethodID> {
        if !name.to_bytes().is_ascii() || !sig.to_bytes().is_ascii() {
            return None;
        }
        let get = self.table.GetStaticMethodID?;
        // SAFETY: `self` is attached with no pending exception, `cls` is a live `java.lang.Class`,
        // and ASCII `CStr`s are valid NUL-terminated Modified UTF-8 strings.
        let id = unsafe { get(self.as_ptr(), cls.as_raw(), name.as_ptr(), sig.as_ptr()) };
        self.ok_ptr(id)
    }

    /// Resolves an instance field ID using ASCII JNI name and descriptor strings.
    pub(super) fn get_field_id(
        self,
        cls: &LocalClass<'a>,
        name: &CStr,
        sig: &CStr,
    ) -> Option<jfieldID> {
        if !name.to_bytes().is_ascii() || !sig.to_bytes().is_ascii() {
            return None;
        }
        let get = self.table.GetFieldID?;
        // SAFETY: `self` is attached with no pending exception, `cls` is a live `java.lang.Class`,
        // and ASCII `CStr`s are valid NUL-terminated Modified UTF-8 strings.
        let id = unsafe { get(self.as_ptr(), cls.as_raw(), name.as_ptr(), sig.as_ptr()) };
        self.ok_ptr(id)
    }

    /// Resolves a static field ID using ASCII JNI name and descriptor strings.
    pub(super) fn get_static_field_id(
        self,
        cls: &LocalClass<'a>,
        name: &CStr,
        sig: &CStr,
    ) -> Option<jfieldID> {
        if !name.to_bytes().is_ascii() || !sig.to_bytes().is_ascii() {
            return None;
        }
        let get = self.table.GetStaticFieldID?;
        // SAFETY: `self` is attached with no pending exception, `cls` is a live `java.lang.Class`,
        // and ASCII `CStr`s are valid NUL-terminated Modified UTF-8 strings.
        let id = unsafe { get(self.as_ptr(), cls.as_raw(), name.as_ptr(), sig.as_ptr()) };
        self.ok_ptr(id)
    }
}