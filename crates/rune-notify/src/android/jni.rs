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

use std::ffi::{CStr, c_char, c_int, c_void};
use std::marker::PhantomData;
use std::mem::{size_of, transmute};
use std::ptr::{self, NonNull};

use jni_sys::{
    _jobject, JNI_EDETACHED, JNI_OK, JNI_VERSION_1_6, JNIEnv, JNIInvokeInterface_,
    JNINativeInterface_, jchar, jclass, jfieldID, jmethodID, jsize, jstring,
};
pub(super) use jni_sys::{JNI_FALSE, JNI_TRUE, JavaVM, jint, jobject, jvalue};

// Android bionic `<dlfcn.h>` constants (differ between LP64 and ILP32).
const RTLD_NOLOAD: c_int = 0x4;
#[cfg(target_pointer_width = "64")]
const RTLD_NOW: c_int = 2;
#[cfg(target_pointer_width = "32")]
const RTLD_NOW: c_int = 0;
#[cfg(target_pointer_width = "64")]
const RTLD_DEFAULT: *mut c_void = ptr::null_mut();
#[cfg(target_pointer_width = "32")]
const RTLD_DEFAULT: *mut c_void = (-1isize) as *mut c_void;

#[link(name = "dl")]
unsafe extern "C" {
    fn dlopen(filename: *const c_char, flags: c_int) -> *mut c_void;
    fn dlsym(handle: *mut c_void, symbol: *const c_char) -> *mut c_void;
    fn dlclose(handle: *mut c_void) -> c_int;
}

type GetCreatedJavaVmsFn =
    unsafe extern "system" fn(vm_buf: *mut *mut JavaVM, buf_len: jsize, n_vms: *mut jsize) -> jint;

struct DlHandle(NonNull<c_void>);

impl Drop for DlHandle {
    fn drop(&mut self) {
        // SAFETY: `self.0` was returned by `dlopen(..., RTLD_NOLOAD | RTLD_NOW)` and has not
        // yet been closed; `dlclose` balances the dynamic-loader refcount increment.
        unsafe {
            let _ = dlclose(self.0.as_ptr());
        }
    }
}

/// Resolves `JNI_GetCreatedJavaVMs` from `handle` and queries the first running `JavaVM*`.
///
/// # Safety
/// `handle` must be `RTLD_DEFAULT` or a live handle returned by `dlopen` that remains open until
/// this call returns.
unsafe fn query_vm_from_handle(handle: *mut c_void) -> *mut JavaVM {
    let mut vm: *mut JavaVM = ptr::null_mut();
    let mut count: jsize = 0;
    // SAFETY: `handle` is valid per caller contract; `JNI_GetCreatedJavaVMs` has the standard
    // JNI 1.6 Invocation API C signature (`GetCreatedJavaVmsFn`), pointer-sized on bionic ELF;
    // `vm` and `count` are valid aligned out-pointers for 1 element.
    let rc = unsafe {
        let sym = dlsym(handle, c"JNI_GetCreatedJavaVMs".as_ptr());
        if sym.is_null() {
            return ptr::null_mut();
        }
        let get_vms: GetCreatedJavaVmsFn = transmute(sym);
        get_vms(&mut vm, 1, &mut count)
    };
    if rc == JNI_OK && count > 0 {
        vm
    } else {
        ptr::null_mut()
    }
}

/// Attempts to locate an already-running ART `JavaVM*` via `JNI_GetCreatedJavaVMs` without
/// loading new shared libraries (returns null in bare native test binaries).
pub(super) fn discover_java_vm() -> *mut JavaVM {
    // SAFETY: `RTLD_DEFAULT` is a valid read-only pseudo-handle for `dlsym` on bionic.
    let direct = unsafe { query_vm_from_handle(RTLD_DEFAULT) };
    if !direct.is_null() {
        return direct;
    }
    // On Android 12+ (API 31+), `libnativehelper.so` exports `JNI_GetCreatedJavaVMs`.
    // SAFETY: `RTLD_NOLOAD` never loads a missing library; any non-null handle is closed by `DlHandle`.
    let raw = unsafe { dlopen(c"libnativehelper.so".as_ptr(), RTLD_NOLOAD | RTLD_NOW) };
    let Some(handle) = NonNull::new(raw).map(DlHandle) else {
        return ptr::null_mut();
    };
    // SAFETY: `handle.0` stays open until `handle` drops after `query_vm_from_handle` returns.
    unsafe { query_vm_from_handle(handle.0.as_ptr()) }
}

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

struct StringCharsGuard<'a> {
    env: Env<'a>,
    jstr: jstring,
    chars: *const jchar,
}

impl Drop for StringCharsGuard<'_> {
    fn drop(&mut self) {
        if let Some(release) = self.env.table.ReleaseStringChars {
            // SAFETY: `self.chars` is a non-null pointer returned by
            // `GetStringChars(self.env, self.jstr, null)` and not yet released;
            // `ReleaseStringChars` is safe even if a Java exception is pending.
            unsafe { release(self.env.as_ptr(), self.jstr, self.chars) };
        }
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

    /// Reads an instance `int` (`I`) field from `obj`.
    ///
    /// # Safety
    /// `field` must be a valid instance field ID of type `I` belonging to `obj`'s runtime class
    /// (or a superclass/interface thereof).
    pub(super) unsafe fn get_int_field(self, obj: &LocalRef<'a>, field: jfieldID) -> Option<jint> {
        if field.is_null() {
            return None;
        }
        let get = self.table.GetIntField?;
        // SAFETY: `self` is attached with no pending exception, `obj` is live, and `field` is a
        // matching instance `I` field ID per caller contract.
        let val = unsafe { get(self.as_ptr(), obj.obj(), field) };
        self.ok(val)
    }

    /// Reads a static `int` (`I`) field from `cls`.
    ///
    /// # Safety
    /// `field` must be a valid static field ID of type `I` belonging to `cls`.
    pub(super) unsafe fn get_static_int_field(
        self,
        cls: &LocalClass<'a>,
        field: jfieldID,
    ) -> Option<jint> {
        if field.is_null() {
            return None;
        }
        let get = self.table.GetStaticIntField?;
        // SAFETY: `self` is attached with no pending exception, `cls` is live, and `field` is a
        // matching static `I` field ID per caller contract.
        let val = unsafe { get(self.as_ptr(), cls.as_raw(), field) };
        self.ok(val)
    }

    /// Allocates and constructs a new instance of `cls` using `ctor` (`<init>`).
    ///
    /// # Safety
    /// `ctor` must be a valid `<init>` `jmethodID` for `cls` whose parameter count and types match
    /// `args`, with every object `jvalue.l` in `args` null or a live JNI reference on this thread.
    pub(super) unsafe fn new_object(
        self,
        cls: &LocalClass<'a>,
        ctor: jmethodID,
        args: &[jvalue],
    ) -> Option<LocalRef<'a>> {
        if ctor.is_null() {
            return None;
        }
        let create = self.table.NewObjectA?;
        // SAFETY: `self` is attached with no pending exception, `cls` is live, `ctor`/`args` match
        // per caller contract, and `NewObjectA` returns null or a fresh local reference.
        unsafe {
            LocalRef::adopt_checked(
                self,
                create(self.as_ptr(), cls.as_raw(), ctor, args_ptr(args)),
            )
        }
    }

    /// Calls an object-returning instance method on `obj`.
    ///
    /// # Safety
    /// `method` must be a valid object-returning instance `jmethodID` for `obj`'s class whose
    /// parameter count and types match `args`, with every object `jvalue.l` live or null.
    pub(super) unsafe fn call_object_method(
        self,
        obj: &LocalRef<'a>,
        method: jmethodID,
        args: &[jvalue],
    ) -> Option<LocalRef<'a>> {
        if method.is_null() {
            return None;
        }
        let call = self.table.CallObjectMethodA?;
        // SAFETY: `self` is attached with no pending exception, `obj` is live, `method`/`args`
        // match per caller contract, and `CallObjectMethodA` returns null or a fresh local ref.
        unsafe {
            LocalRef::adopt_checked(self, call(self.as_ptr(), obj.obj(), method, args_ptr(args)))
        }
    }

    /// Calls an object-returning static method on `cls`.
    ///
    /// # Safety
    /// `method` must be a valid object-returning static `jmethodID` for `cls` whose parameter count
    /// and types match `args`, with every object `jvalue.l` live or null.
    pub(super) unsafe fn call_static_object_method(
        self,
        cls: &LocalClass<'a>,
        method: jmethodID,
        args: &[jvalue],
    ) -> Option<LocalRef<'a>> {
        if method.is_null() {
            return None;
        }
        let call = self.table.CallStaticObjectMethodA?;
        // SAFETY: `self` is attached with no pending exception, `cls` is live, `method`/`args`
        // match per caller contract, and `CallStaticObjectMethodA` returns null or a fresh ref.
        unsafe {
            LocalRef::adopt_checked(
                self,
                call(self.as_ptr(), cls.as_raw(), method, args_ptr(args)),
            )
        }
    }

    /// Calls a `boolean`-returning instance method on `obj`.
    ///
    /// # Safety
    /// `method` must be a valid `Z`-returning instance `jmethodID` for `obj`'s class whose
    /// parameter count and types match `args`, with every object `jvalue.l` live or null.
    pub(super) unsafe fn call_boolean_method(
        self,
        obj: &LocalRef<'a>,
        method: jmethodID,
        args: &[jvalue],
    ) -> Option<bool> {
        if method.is_null() {
            return None;
        }
        let call = self.table.CallBooleanMethodA?;
        // SAFETY: `self` is attached with no pending exception, `obj` is live, and `method`/`args`
        // match per caller contract.
        let ret = unsafe { call(self.as_ptr(), obj.obj(), method, args_ptr(args)) };
        self.ok(ret != JNI_FALSE)
    }

    /// Calls an `int`-returning instance method on `obj`.
    ///
    /// # Safety
    /// `method` must be a valid `I`-returning instance `jmethodID` for `obj`'s class whose
    /// parameter count and types match `args`, with every object `jvalue.l` live or null.
    pub(super) unsafe fn call_int_method(
        self,
        obj: &LocalRef<'a>,
        method: jmethodID,
        args: &[jvalue],
    ) -> Option<jint> {
        if method.is_null() {
            return None;
        }
        let call = self.table.CallIntMethodA?;
        // SAFETY: `self` is attached with no pending exception, `obj` is live, and `method`/`args`
        // match per caller contract.
        let ret = unsafe { call(self.as_ptr(), obj.obj(), method, args_ptr(args)) };
        self.ok(ret)
    }

    /// Calls a `void` instance method on `obj`, returning `true` when no Java exception was thrown.
    ///
    /// # Safety
    /// `method` must be a valid `V`-returning instance `jmethodID` for `obj`'s class whose
    /// parameter count and types match `args`, with every object `jvalue.l` live or null.
    pub(super) unsafe fn call_void_method(
        self,
        obj: &LocalRef<'a>,
        method: jmethodID,
        args: &[jvalue],
    ) -> bool {
        if method.is_null() {
            return false;
        }
        let Some(call) = self.table.CallVoidMethodA else {
            return false;
        };
        // SAFETY: `self` is attached with no pending exception, `obj` is live, and `method`/`args`
        // match per caller contract.
        unsafe { call(self.as_ptr(), obj.obj(), method, args_ptr(args)) };
        !self.clear_exception()
    }

    /// Calls a `void` static method on `cls`, returning `true` when no Java exception was thrown.
    ///
    /// # Safety
    /// `method` must be a valid `V`-returning static `jmethodID` for `cls` whose parameter count
    /// and types match `args`, with every object `jvalue.l` live or null.
    pub(super) unsafe fn call_static_void_method(
        self,
        cls: &LocalClass<'a>,
        method: jmethodID,
        args: &[jvalue],
    ) -> bool {
        if method.is_null() {
            return false;
        }
        let Some(call) = self.table.CallStaticVoidMethodA else {
            return false;
        };
        // SAFETY: `self` is attached with no pending exception, `cls` is live, and `method`/`args`
        // match per caller contract.
        unsafe { call(self.as_ptr(), cls.as_raw(), method, args_ptr(args)) };
        !self.clear_exception()
    }

    /// Allocates a Java object array of length `len` and element class `element_cls`.
    ///
    /// # Safety
    /// If `initial` is `Some`, the referenced object must be assignable to `element_cls`.
    pub(super) unsafe fn new_object_array(
        self,
        len: jsize,
        element_cls: &LocalClass<'a>,
        initial: Option<&LocalRef<'a>>,
    ) -> Option<LocalRef<'a>> {
        if len < 0 {
            return None;
        }
        let make = self.table.NewObjectArray?;
        let init_raw = initial.map_or(ptr::null_mut(), LocalRef::obj);
        // SAFETY: `self` is attached with no pending exception, `len >= 0`, `element_cls` is a
        // live class, `init_raw` is null or assignable to `element_cls` per caller contract, and
        // `NewObjectArray` returns null or a fresh local reference.
        unsafe {
            LocalRef::adopt_checked(
                self,
                make(self.as_ptr(), len, element_cls.as_raw(), init_raw),
            )
        }
    }

    /// Encodes a Rust UTF-8 string into a Java `String` via UTF-16 (`NewString`).
    pub(super) fn to_jstring(self, s: &str) -> Option<LocalRef<'a>> {
        let utf16: Vec<u16> = s.encode_utf16().collect();
        let len = jsize::try_from(utf16.len()).ok()?;
        let make = self.table.NewString?;
        // SAFETY: `self` is attached with no pending exception; `utf16.as_ptr()` is non-null,
        // `jchar`-aligned, and valid for `len` initialized UTF-16 code units (0 reads when empty);
        // `NewString` returns null or a fresh `jstring` local reference.
        unsafe { LocalRef::adopt_checked(self, make(self.as_ptr(), utf16.as_ptr(), len)) }
    }

    /// Decodes a Java `String` into a Rust `String` via UTF-16 (`GetStringChars`).
    ///
    /// # Safety
    /// `jstr` must refer to a live `java.lang.String` instance.
    pub(super) unsafe fn read_jstring(self, jstr: &LocalRef<'a>) -> Option<String> {
        let get_len = self.table.GetStringLength?;
        // SAFETY: `self` is attached with no pending exception and caller guarantees `jstr` is a
        // live `java.lang.String` instance on this thread.
        let len = unsafe { get_len(self.as_ptr(), jstr.obj()) };
        if self.clear_exception() {
            return None;
        }
        if len == 0 {
            return Some(String::new());
        }
        let len = usize::try_from(len).ok()?;
        let byte_len = len.checked_mul(size_of::<jchar>())?;
        if byte_len > isize::MAX as usize {
            return None;
        }
        let get_chars = self.table.GetStringChars?;
        // SAFETY: `self` is attached with no pending exception and caller guarantees `jstr` is a
        // live `java.lang.String` instance on this thread.
        let chars = unsafe { get_chars(self.as_ptr(), jstr.obj(), ptr::null_mut()) };
        // Always clear any pending exception (e.g. `OutOfMemoryError`) even when `chars` is null,
        // and arm `StringCharsGuard` before checking `threw` so `ReleaseStringChars` always runs.
        let threw = self.clear_exception();
        if chars.is_null() {
            return None;
        }
        let guard = StringCharsGuard {
            env: self,
            jstr: jstr.obj(),
            chars,
        };
        if threw {
            return None;
        }
        // SAFETY: `GetStringChars` returned a non-null `jchar`-aligned pointer to `len`
        // initialized UTF-16 code units (`byte_len <= isize::MAX`) pinned until `guard` drops.
        let slice = unsafe { std::slice::from_raw_parts(guard.chars, len) };
        Some(String::from_utf16_lossy(slice))
    }
}
