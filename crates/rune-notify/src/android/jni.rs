//! Minimal zero-dependency JNI 1.6 C ABI bindings for the Android notification backend.
//!
//! Uses the frozen JNI 1.6 function-table slot indices (`JNIInvokeInterface_` /
//! `JNINativeInterface_`) so `rune-notify` talks directly to Android's platform classes without
//! adding crates.io dependencies or modifying `Cargo.lock`. Every string crosses JNI via UTF-16
//! (`NewString` / `GetStringChars`) to handle supplementary-plane emoji and interior NUL bytes
//! safely under CheckJNI.

#![allow(unsafe_code, non_camel_case_types)]

use std::ffi::{CStr, c_char, c_int, c_void};
use std::mem::{size_of, transmute};
use std::ptr;

pub(super) type jboolean = u8;
pub(super) type jbyte = i8;
pub(super) type jchar = u16;
pub(super) type jshort = i16;
pub(super) type jint = i32;
pub(super) type jlong = i64;
pub(super) type jfloat = f32;
pub(super) type jdouble = f64;
pub(super) type jsize = jint;

pub(super) type jobject = *mut c_void;
pub(super) type jclass = jobject;
pub(super) type jstring = jobject;
pub(super) type jobjectArray = jobject;
pub(super) type jmethodID = *mut c_void;
pub(super) type jfieldID = *mut c_void;

/// Opaque JNI `JavaVM` handle (first word points to the frozen `JNIInvokeInterface_` table).
pub(super) type JavaVM = *const *const c_void;
/// Opaque JNI `JNIEnv` handle (first word points to the frozen `JNINativeInterface_` table).
pub(super) type JNIEnv = *const *const c_void;

#[repr(C)]
#[derive(Clone, Copy)]
pub(super) union jvalue {
    pub z: jboolean,
    pub b: jbyte,
    pub c: jchar,
    pub s: jshort,
    pub i: jint,
    pub j: jlong,
    pub f: jfloat,
    pub d: jdouble,
    pub l: jobject,
}

const _: () = assert!(size_of::<jvalue>() == 8);

pub(super) const JNI_FALSE: jboolean = 0;
pub(super) const JNI_TRUE: jboolean = 1;
pub(super) const JNI_OK: jint = 0;
pub(super) const JNI_EDETACHED: jint = -2;
pub(super) const JNI_VERSION_1_6: jint = 0x0001_0006;

// Frozen `JNIInvokeInterface_` vtable indices (JNI 1.6 specification).
const VM_ATTACH_CURRENT_THREAD: usize = 4;
const VM_DETACH_CURRENT_THREAD: usize = 5;
const VM_GET_ENV: usize = 6;

// Frozen `JNINativeInterface_` vtable indices (JNI 1.6 specification).
const ENV_FIND_CLASS: usize = 6;
const ENV_EXCEPTION_CLEAR: usize = 17;
const ENV_NEW_GLOBAL_REF: usize = 21;
const ENV_DELETE_GLOBAL_REF: usize = 22;
const ENV_DELETE_LOCAL_REF: usize = 23;
const ENV_NEW_LOCAL_REF: usize = 25;
const ENV_NEW_OBJECT_A: usize = 30;
const ENV_GET_OBJECT_CLASS: usize = 31;
const ENV_IS_INSTANCE_OF: usize = 32;
const ENV_GET_METHOD_ID: usize = 33;
const ENV_CALL_OBJECT_METHOD_A: usize = 36;
const ENV_CALL_BOOLEAN_METHOD_A: usize = 39;
const ENV_CALL_INT_METHOD_A: usize = 51;
const ENV_CALL_VOID_METHOD_A: usize = 63;
const ENV_GET_FIELD_ID: usize = 94;
const ENV_GET_INT_FIELD: usize = 100;
const ENV_GET_STATIC_METHOD_ID: usize = 113;
const ENV_CALL_STATIC_OBJECT_METHOD_A: usize = 116;
const ENV_CALL_STATIC_VOID_METHOD_A: usize = 143;
const ENV_GET_STATIC_FIELD_ID: usize = 144;
const ENV_GET_STATIC_INT_FIELD: usize = 150;
const ENV_NEW_STRING: usize = 163;
const ENV_GET_STRING_LENGTH: usize = 164;
const ENV_GET_STRING_CHARS: usize = 165;
const ENV_RELEASE_STRING_CHARS: usize = 166;
const ENV_NEW_OBJECT_ARRAY: usize = 172;
const ENV_EXCEPTION_CHECK: usize = 228;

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

/// Attempts to locate an already-running ART `JavaVM*` via `JNI_GetCreatedJavaVMs` without
/// loading new shared libraries (returns null in bare native test binaries).
pub(super) fn discover_java_vm() -> *mut JavaVM {
    // SAFETY: `dlsym` on `RTLD_DEFAULT` is read-only and returns null when absent.
    let direct = unsafe { dlsym(RTLD_DEFAULT, c"JNI_GetCreatedJavaVMs".as_ptr()) };
    if !direct.is_null() {
        // SAFETY: `JNI_GetCreatedJavaVMs` has the standard JNI Invocation API C signature.
        let get_vms: GetCreatedJavaVmsFn = unsafe { transmute(direct) };
        let vm = query_first_vm(get_vms);
        if !vm.is_null() {
            return vm;
        }
    }
    // On Android 12+ (API 31+), `libnativehelper.so` exports `JNI_GetCreatedJavaVMs`.
    // SAFETY: `RTLD_NOLOAD` never loads a missing library; any non-null handle is closed below.
    let handle = unsafe { dlopen(c"libnativehelper.so".as_ptr(), RTLD_NOLOAD | RTLD_NOW) };
    if handle.is_null() {
        return ptr::null_mut();
    }
    // SAFETY: `handle` is live until `dlclose` below.
    let sym = unsafe { dlsym(handle, c"JNI_GetCreatedJavaVMs".as_ptr()) };
    let vm = if sym.is_null() {
        ptr::null_mut()
    } else {
        // SAFETY: `JNI_GetCreatedJavaVMs` has the standard JNI Invocation API C signature.
        let get_vms: GetCreatedJavaVmsFn = unsafe { transmute(sym) };
        query_first_vm(get_vms)
    };
    // SAFETY: balances the `RTLD_NOLOAD` refcount increment from `dlopen` above.
    unsafe {
        let _ = dlclose(handle);
    }
    vm
}

fn query_first_vm(get_vms: GetCreatedJavaVmsFn) -> *mut JavaVM {
    let mut vm: *mut JavaVM = ptr::null_mut();
    let mut count: jsize = 0;
    // SAFETY: `vm` holds storage for 1 `JavaVM*` and `count` is a valid out-pointer.
    let rc = unsafe { get_vms(&mut vm, 1, &mut count) };
    if rc == JNI_OK && count > 0 { vm } else { ptr::null_mut() }
}

unsafe fn vm_slot(vm: *mut JavaVM, slot: usize) -> Option<*const c_void> {
    if vm.is_null() {
        return None;
    }
    // SAFETY: caller guarantees `vm` is a valid `JavaVM*` pointing to `JNIInvokeInterface_`.
    let table = unsafe { *vm };
    if table.is_null() {
        return None;
    }
    // SAFETY: `slot` is a frozen JNI 1.6 `JNIInvokeInterface_` index (< 8).
    let fp = unsafe { *table.add(slot) };
    (!fp.is_null()).then_some(fp)
}

unsafe fn env_slot(env: *mut JNIEnv, slot: usize) -> Option<*const c_void> {
    if env.is_null() {
        return None;
    }
    // SAFETY: caller guarantees `env` is a valid attached `JNIEnv*` pointing to `JNINativeInterface_`.
    let table = unsafe { *env };
    if table.is_null() {
        return None;
    }
    // SAFETY: `slot` is a frozen JNI 1.6 `JNINativeInterface_` index (< 234).
    let fp = unsafe { *table.add(slot) };
    (!fp.is_null()).then_some(fp)
}

struct DetachGuard(*mut JavaVM);

impl Drop for DetachGuard {
    fn drop(&mut self) {
        // SAFETY: `self.0` is the process `JavaVM*` that `with_env` attached on this thread.
        unsafe {
            if let Some(fp) = vm_slot(self.0, VM_DETACH_CURRENT_THREAD) {
                let detach: unsafe extern "system" fn(*mut JavaVM) -> jint = transmute(fp);
                let _ = detach(self.0);
            }
        }
    }
}

/// Runs `f` with a thread-attached `JNIEnv*`, automatically detaching if this call attached it.
///
/// # Safety
/// `vm` must be a live process `JavaVM*` (or null, in which case `None` is returned).
pub(super) unsafe fn with_env<R>(vm: *mut JavaVM, f: impl FnOnce(*mut JNIEnv) -> R) -> Option<R> {
    if vm.is_null() {
        return None;
    }
    let mut env_ptr: *mut c_void = ptr::null_mut();
    // SAFETY: `vm` is valid per caller contract; `GetEnv` writes the thread's `JNIEnv*`.
    let rc = unsafe {
        let fp = vm_slot(vm, VM_GET_ENV)?;
        let get_env: unsafe extern "system" fn(*mut JavaVM, *mut *mut c_void, jint) -> jint =
            transmute(fp);
        get_env(vm, &mut env_ptr, JNI_VERSION_1_6)
    };
    let _detach = if rc == JNI_EDETACHED {
        // SAFETY: attaching the current Rust thread writes a valid `JNIEnv*` to `env_ptr`.
        let attach_rc = unsafe {
            let fp = vm_slot(vm, VM_ATTACH_CURRENT_THREAD)?;
            let attach: unsafe extern "system" fn(
                *mut JavaVM,
                *mut *mut c_void,
                *mut c_void,
            ) -> jint = transmute(fp);
            attach(vm, &mut env_ptr, ptr::null_mut())
        };
        if attach_rc != JNI_OK || env_ptr.is_null() {
            return None;
        }
        Some(DetachGuard(vm))
    } else if rc == JNI_OK && !env_ptr.is_null() {
        None
    } else {
        return None;
    };
    Some(f(env_ptr.cast::<JNIEnv>()))
}

/// Runs `f` with a thread-attached `JNIEnv*`, discarding whether attachment succeeded.
///
/// # Safety
/// `vm` must be a live process `JavaVM*` (or null, in which case this is a no-op).
pub(super) unsafe fn with_env_void(vm: *mut JavaVM, f: impl FnOnce(*mut JNIEnv)) {
    // SAFETY: caller upholds `with_env`'s `vm` contract.
    if unsafe { with_env(vm, f) }.is_none() {}
}

/// Clears any pending Java exception on `env` and returns `true` if one was active.
pub(super) unsafe fn clear_exception(env: *mut JNIEnv) -> bool {
    // SAFETY: caller guarantees `env` is a valid attached `JNIEnv*`.
    unsafe {
        let Some(check_fp) = env_slot(env, ENV_EXCEPTION_CHECK) else {
            return false;
        };
        let check: unsafe extern "system" fn(*mut JNIEnv) -> jboolean = transmute(check_fp);
        if check(env) != JNI_FALSE {
            if let Some(clear_fp) = env_slot(env, ENV_EXCEPTION_CLEAR) {
                let clear: unsafe extern "system" fn(*mut JNIEnv) = transmute(clear_fp);
                clear(env);
            }
            return true;
        }
        false
    }
}

/// RAII owner of a JNI local reference, automatically deleted on drop (`!Send`, `!Sync`).
pub(super) struct LocalRef {
    env: *mut JNIEnv,
    obj: jobject,
}

impl LocalRef {
    /// Takes ownership of a newly created JNI local reference (null is a harmless no-op on drop).
    pub(super) unsafe fn adopt(env: *mut JNIEnv, obj: jobject) -> Self {
        Self { env, obj }
    }

    /// Promotes a live global or local reference into a new local reference owned by this guard.
    pub(super) unsafe fn promote(env: *mut JNIEnv, obj: jobject) -> Option<Self> {
        if obj.is_null() || env.is_null() {
            return None;
        }
        // SAFETY: `env` is attached on this thread and `obj` is live per caller contract.
        unsafe {
            let fp = env_slot(env, ENV_NEW_LOCAL_REF)?;
            let new_local: unsafe extern "system" fn(*mut JNIEnv, jobject) -> jobject =
                transmute(fp);
            let local = new_local(env, obj);
            if clear_exception(env) || local.is_null() {
                delete_local_ref(env, local);
                return None;
            }
            Some(Self { env, obj: local })
        }
    }

    pub(super) fn obj(&self) -> jobject {
        self.obj
    }

    pub(super) fn is_null(&self) -> bool {
        self.obj.is_null()
    }
}

impl Drop for LocalRef {
    fn drop(&mut self) {
        // SAFETY: `self.obj` is owned by this guard and created on `self.env`'s thread.
        unsafe { delete_local_ref(self.env, self.obj) };
    }
}

unsafe fn delete_local_ref(env: *mut JNIEnv, obj: jobject) {
    if obj.is_null() || env.is_null() {
        return;
    }
    // SAFETY: `env` is valid and `obj` is an owned local reference.
    unsafe {
        if let Some(fp) = env_slot(env, ENV_DELETE_LOCAL_REF) {
            let del: unsafe extern "system" fn(*mut JNIEnv, jobject) = transmute(fp);
            del(env, obj);
        }
    }
}

pub(super) unsafe fn new_global_ref(env: *mut JNIEnv, obj: jobject) -> jobject {
    if obj.is_null() || env.is_null() {
        return ptr::null_mut();
    }
    // SAFETY: `env` and `obj` are valid JNI handles on this thread.
    unsafe {
        let Some(fp) = env_slot(env, ENV_NEW_GLOBAL_REF) else {
            return ptr::null_mut();
        };
        let new_global: unsafe extern "system" fn(*mut JNIEnv, jobject) -> jobject = transmute(fp);
        let g = new_global(env, obj);
        if clear_exception(env) { ptr::null_mut() } else { g }
    }
}

pub(super) unsafe fn delete_global_ref(env: *mut JNIEnv, obj: jobject) {
    if obj.is_null() || env.is_null() {
        return;
    }
    // SAFETY: `env` is valid and `obj` is an owned global reference.
    unsafe {
        if let Some(fp) = env_slot(env, ENV_DELETE_GLOBAL_REF) {
            let del: unsafe extern "system" fn(*mut JNIEnv, jobject) = transmute(fp);
            del(env, obj);
        }
    }
}

pub(super) unsafe fn find_class(env: *mut JNIEnv, name: &CStr) -> Option<LocalRef> {
    // SAFETY: `env` is attached and `name` is a NUL-terminated JNI class descriptor.
    unsafe {
        let fp = env_slot(env, ENV_FIND_CLASS)?;
        let find: unsafe extern "system" fn(*mut JNIEnv, *const c_char) -> jclass = transmute(fp);
        let cls = LocalRef::adopt(env, find(env, name.as_ptr()));
        if clear_exception(env) || cls.is_null() { None } else { Some(cls) }
    }
}

pub(super) unsafe fn get_object_class(env: *mut JNIEnv, obj: jobject) -> Option<LocalRef> {
    if obj.is_null() {
        return None;
    }
    // SAFETY: `env` is attached and `obj` is a non-null live reference.
    unsafe {
        let fp = env_slot(env, ENV_GET_OBJECT_CLASS)?;
        let get: unsafe extern "system" fn(*mut JNIEnv, jobject) -> jclass = transmute(fp);
        let cls = LocalRef::adopt(env, get(env, obj));
        if clear_exception(env) || cls.is_null() { None } else { Some(cls) }
    }
}

pub(super) unsafe fn is_instance_of(env: *mut JNIEnv, obj: jobject, cls: jclass) -> bool {
    if obj.is_null() || cls.is_null() {
        return false;
    }
    // SAFETY: `env`, `obj`, and `cls` are valid live JNI references.
    unsafe {
        let Some(fp) = env_slot(env, ENV_IS_INSTANCE_OF) else {
            return false;
        };
        let check: unsafe extern "system" fn(*mut JNIEnv, jobject, jclass) -> jboolean =
            transmute(fp);
        let res = check(env, obj, cls);
        !clear_exception(env) && res != JNI_FALSE
    }
}

pub(super) unsafe fn get_method_id(
    env: *mut JNIEnv,
    cls: jclass,
    name: &CStr,
    sig: &CStr,
) -> Option<jmethodID> {
    // SAFETY: `env` and `cls` are valid; `name` and `sig` are NUL-terminated JNI strings.
    unsafe {
        let fp = env_slot(env, ENV_GET_METHOD_ID)?;
        let get: unsafe extern "system" fn(
            *mut JNIEnv,
            jclass,
            *const c_char,
            *const c_char,
        ) -> jmethodID = transmute(fp);
        let id = get(env, cls, name.as_ptr(), sig.as_ptr());
        if clear_exception(env) || id.is_null() { None } else { Some(id) }
    }
}

pub(super) unsafe fn get_static_method_id(
    env: *mut JNIEnv,
    cls: jclass,
    name: &CStr,
    sig: &CStr,
) -> Option<jmethodID> {
    // SAFETY: `env` and `cls` are valid; `name` and `sig` are NUL-terminated JNI strings.
    unsafe {
        let fp = env_slot(env, ENV_GET_STATIC_METHOD_ID)?;
        let get: unsafe extern "system" fn(
            *mut JNIEnv,
            jclass,
            *const c_char,
            *const c_char,
        ) -> jmethodID = transmute(fp);
        let id = get(env, cls, name.as_ptr(), sig.as_ptr());
        if clear_exception(env) || id.is_null() { None } else { Some(id) }
    }
}

pub(super) unsafe fn get_field_id(
    env: *mut JNIEnv,
    cls: jclass,
    name: &CStr,
    sig: &CStr,
) -> Option<jfieldID> {
    // SAFETY: `env` and `cls` are valid; `name` and `sig` are NUL-terminated JNI strings.
    unsafe {
        let fp = env_slot(env, ENV_GET_FIELD_ID)?;
        let get: unsafe extern "system" fn(
            *mut JNIEnv,
            jclass,
            *const c_char,
            *const c_char,
        ) -> jfieldID = transmute(fp);
        let id = get(env, cls, name.as_ptr(), sig.as_ptr());
        if clear_exception(env) || id.is_null() { None } else { Some(id) }
    }
}

pub(super) unsafe fn get_static_field_id(
    env: *mut JNIEnv,
    cls: jclass,
    name: &CStr,
    sig: &CStr,
) -> Option<jfieldID> {
    // SAFETY: `env` and `cls` are valid; `name` and `sig` are NUL-terminated JNI strings.
    unsafe {
        let fp = env_slot(env, ENV_GET_STATIC_FIELD_ID)?;
        let get: unsafe extern "system" fn(
            *mut JNIEnv,
            jclass,
            *const c_char,
            *const c_char,
        ) -> jfieldID = transmute(fp);
        let id = get(env, cls, name.as_ptr(), sig.as_ptr());
        if clear_exception(env) || id.is_null() { None } else { Some(id) }
    }
}

pub(super) unsafe fn get_int_field(env: *mut JNIEnv, obj: jobject, field: jfieldID) -> Option<jint> {
    // SAFETY: caller provides a valid `env`, live `obj`, and matching `I` field ID.
    unsafe {
        let fp = env_slot(env, ENV_GET_INT_FIELD)?;
        let get: unsafe extern "system" fn(*mut JNIEnv, jobject, jfieldID) -> jint = transmute(fp);
        let val = get(env, obj, field);
        if clear_exception(env) { None } else { Some(val) }
    }
}

pub(super) unsafe fn get_static_int_field(
    env: *mut JNIEnv,
    cls: jclass,
    field: jfieldID,
) -> Option<jint> {
    // SAFETY: caller provides a valid `env`, live `cls`, and matching static `I` field ID.
    unsafe {
        let fp = env_slot(env, ENV_GET_STATIC_INT_FIELD)?;
        let get: unsafe extern "system" fn(*mut JNIEnv, jclass, jfieldID) -> jint = transmute(fp);
        let val = get(env, cls, field);
        if clear_exception(env) { None } else { Some(val) }
    }
}

pub(super) unsafe fn new_object(
    env: *mut JNIEnv,
    cls: jclass,
    ctor: jmethodID,
    args: &[jvalue],
) -> Option<LocalRef> {
    let args_ptr = if args.is_empty() { ptr::null() } else { args.as_ptr() };
    // SAFETY: caller matches `ctor` descriptor to `args`.
    unsafe {
        let fp = env_slot(env, ENV_NEW_OBJECT_A)?;
        let create: unsafe extern "system" fn(
            *mut JNIEnv,
            jclass,
            jmethodID,
            *const jvalue,
        ) -> jobject = transmute(fp);
        let obj = LocalRef::adopt(env, create(env, cls, ctor, args_ptr));
        if clear_exception(env) || obj.is_null() { None } else { Some(obj) }
    }
}

pub(super) unsafe fn call_object_method(
    env: *mut JNIEnv,
    obj: jobject,
    method: jmethodID,
    args: &[jvalue],
) -> Option<LocalRef> {
    let args_ptr = if args.is_empty() { ptr::null() } else { args.as_ptr() };
    // SAFETY: caller matches `method` descriptor to `args`.
    unsafe {
        let fp = env_slot(env, ENV_CALL_OBJECT_METHOD_A)?;
        let call: unsafe extern "system" fn(
            *mut JNIEnv,
            jobject,
            jmethodID,
            *const jvalue,
        ) -> jobject = transmute(fp);
        let ret = LocalRef::adopt(env, call(env, obj, method, args_ptr));
        if clear_exception(env) || ret.is_null() { None } else { Some(ret) }
    }
}

pub(super) unsafe fn call_static_object_method(
    env: *mut JNIEnv,
    cls: jclass,
    method: jmethodID,
    args: &[jvalue],
) -> Option<LocalRef> {
    let args_ptr = if args.is_empty() { ptr::null() } else { args.as_ptr() };
    // SAFETY: caller matches `method` descriptor to `args`.
    unsafe {
        let fp = env_slot(env, ENV_CALL_STATIC_OBJECT_METHOD_A)?;
        let call: unsafe extern "system" fn(
            *mut JNIEnv,
            jclass,
            jmethodID,
            *const jvalue,
        ) -> jobject = transmute(fp);
        let ret = LocalRef::adopt(env, call(env, cls, method, args_ptr));
        if clear_exception(env) || ret.is_null() { None } else { Some(ret) }
    }
}

pub(super) unsafe fn call_boolean_method(
    env: *mut JNIEnv,
    obj: jobject,
    method: jmethodID,
    args: &[jvalue],
) -> Option<bool> {
    let args_ptr = if args.is_empty() { ptr::null() } else { args.as_ptr() };
    // SAFETY: caller matches `method` descriptor to `args`.
    unsafe {
        let fp = env_slot(env, ENV_CALL_BOOLEAN_METHOD_A)?;
        let call: unsafe extern "system" fn(
            *mut JNIEnv,
            jobject,
            jmethodID,
            *const jvalue,
        ) -> jboolean = transmute(fp);
        let ret = call(env, obj, method, args_ptr);
        if clear_exception(env) { None } else { Some(ret != JNI_FALSE) }
    }
}

pub(super) unsafe fn call_int_method(
    env: *mut JNIEnv,
    obj: jobject,
    method: jmethodID,
    args: &[jvalue],
) -> Option<jint> {
    let args_ptr = if args.is_empty() { ptr::null() } else { args.as_ptr() };
    // SAFETY: caller matches `method` descriptor to `args`.
    unsafe {
        let fp = env_slot(env, ENV_CALL_INT_METHOD_A)?;
        let call: unsafe extern "system" fn(
            *mut JNIEnv,
            jobject,
            jmethodID,
            *const jvalue,
        ) -> jint = transmute(fp);
        let ret = call(env, obj, method, args_ptr);
        if clear_exception(env) { None } else { Some(ret) }
    }
}

pub(super) unsafe fn call_void_method(
    env: *mut JNIEnv,
    obj: jobject,
    method: jmethodID,
    args: &[jvalue],
) -> bool {
    let args_ptr = if args.is_empty() { ptr::null() } else { args.as_ptr() };
    // SAFETY: caller matches `method` descriptor to `args`.
    unsafe {
        let Some(fp) = env_slot(env, ENV_CALL_VOID_METHOD_A) else {
            return false;
        };
        let call: unsafe extern "system" fn(*mut JNIEnv, jobject, jmethodID, *const jvalue) =
            transmute(fp);
        call(env, obj, method, args_ptr);
        !clear_exception(env)
    }
}

pub(super) unsafe fn call_static_void_method(
    env: *mut JNIEnv,
    cls: jclass,
    method: jmethodID,
    args: &[jvalue],
) -> bool {
    let args_ptr = if args.is_empty() { ptr::null() } else { args.as_ptr() };
    // SAFETY: caller matches `method` descriptor to `args`.
    unsafe {
        let Some(fp) = env_slot(env, ENV_CALL_STATIC_VOID_METHOD_A) else {
            return false;
        };
        let call: unsafe extern "system" fn(*mut JNIEnv, jclass, jmethodID, *const jvalue) =
            transmute(fp);
        call(env, cls, method, args_ptr);
        !clear_exception(env)
    }
}

pub(super) unsafe fn new_object_array(
    env: *mut JNIEnv,
    len: jsize,
    element_cls: jclass,
    initial: jobject,
) -> Option<LocalRef> {
    // SAFETY: `env` and `element_cls` are valid live references; `initial` may be null.
    unsafe {
        let fp = env_slot(env, ENV_NEW_OBJECT_ARRAY)?;
        let make: unsafe extern "system" fn(
            *mut JNIEnv,
            jsize,
            jclass,
            jobject,
        ) -> jobjectArray = transmute(fp);
        let arr = LocalRef::adopt(env, make(env, len, element_cls, initial));
        if clear_exception(env) || arr.is_null() { None } else { Some(arr) }
    }
}

/// Encodes a Rust UTF-8 string into a Java `String` via UTF-16 (`NewString`).
pub(super) unsafe fn to_jstring(env: *mut JNIEnv, s: &str) -> Option<LocalRef> {
    let utf16: Vec<u16> = s.encode_utf16().collect();
    let len = jsize::try_from(utf16.len()).ok()?;
    // SAFETY: `NewString` reads `len` UTF-16 code units without dereferencing when `len == 0`.
    unsafe {
        let fp = env_slot(env, ENV_NEW_STRING)?;
        let make: unsafe extern "system" fn(*mut JNIEnv, *const jchar, jsize) -> jstring =
            transmute(fp);
        let jstr = LocalRef::adopt(env, make(env, utf16.as_ptr(), len));
        if clear_exception(env) || jstr.is_null() { None } else { Some(jstr) }
    }
}

/// Decodes a Java `String` into a Rust `String` via UTF-16 (`GetStringChars`).
pub(super) unsafe fn from_jstring(env: *mut JNIEnv, jstr: jstring) -> Option<String> {
    if jstr.is_null() {
        return None;
    }
    // SAFETY: `env` and `jstr` are valid JNI handles; `GetStringChars` is paired with `ReleaseStringChars`.
    unsafe {
        let len_fp = env_slot(env, ENV_GET_STRING_LENGTH)?;
        let get_len: unsafe extern "system" fn(*mut JNIEnv, jstring) -> jsize = transmute(len_fp);
        let len = get_len(env, jstr);
        if clear_exception(env) {
            return None;
        }
        if len <= 0 {
            return Some(String::new());
        }
        let chars_fp = env_slot(env, ENV_GET_STRING_CHARS)?;
        let get_chars: unsafe extern "system" fn(
            *mut JNIEnv,
            jstring,
            *mut jboolean,
        ) -> *const jchar = transmute(chars_fp);
        let chars = get_chars(env, jstr, ptr::null_mut());
        if chars.is_null() || clear_exception(env) {
            return None;
        }
        let slice = std::slice::from_raw_parts(chars, len as usize);
        let out = String::from_utf16_lossy(slice);
        if let Some(rel_fp) = env_slot(env, ENV_RELEASE_STRING_CHARS) {
            let release: unsafe extern "system" fn(*mut JNIEnv, jstring, *const jchar) =
                transmute(rel_fp);
            release(env, jstr, chars);
        }
        Some(out)
    }
}