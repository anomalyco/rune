//! Minimal JNI 1.6 and Android NDK C ABI declarations shared by `rune`, `rune-a11y`, and
//! `rune-notify`, replacing external `jni-sys` and `ndk-sys` crates.
//!
//! Only the JNI 1.6 types, constants, and `JNINativeInterface_` / `JNIInvokeInterface_` function
//! table slots actually called by Rune's Android backends are typed; unused vtable slots are
//! preserved as opaque pointer-width padding and verified against the JNI 1.6 specification by
//! `offset_of!` layout tests below.

#![allow(unsafe_code, non_camel_case_types, non_snake_case, dead_code)]

#[cfg(target_os = "android")]
use std::ffi::c_int;
use std::ffi::{c_char, c_uint, c_void};

/// JNI `boolean` (`u8`: [`JNI_FALSE`] or [`JNI_TRUE`]).
pub type jboolean = u8;
/// JNI signed 8-bit integer (`byte`).
pub type jbyte = i8;
/// JNI unsigned 16-bit UTF-16 code unit (`char`).
pub type jchar = u16;
/// JNI signed 16-bit integer (`short`).
pub type jshort = i16;
/// JNI signed 32-bit integer (`int`).
pub type jint = i32;
/// JNI signed 64-bit integer (`long`).
pub type jlong = i64;
/// JNI 32-bit IEEE 754 float (`float`).
pub type jfloat = f32;
/// JNI 64-bit IEEE 754 float (`double`).
pub type jdouble = f64;
/// JNI length/index integer (`jsize` == `jint`).
pub type jsize = jint;

pub const JNI_FALSE: jboolean = 0;
pub const JNI_TRUE: jboolean = 1;

pub const JNI_OK: jint = 0;
pub const JNI_ERR: jint = -1;
pub const JNI_EDETACHED: jint = -2;
pub const JNI_EVERSION: jint = -3;

pub const JNI_VERSION_1_6: jint = 0x0001_0006;

/// Opaque JNI object sentinel pointed to by [`jobject`] and its reference aliases.
#[repr(C)]
pub struct _jobject {
    _private: [u8; 0],
}

/// Opaque JNI field identifier sentinel pointed to by [`jfieldID`].
#[repr(C)]
pub struct _jfieldID {
    _private: [u8; 0],
}

/// Opaque JNI method identifier sentinel pointed to by [`jmethodID`].
#[repr(C)]
pub struct _jmethodID {
    _private: [u8; 0],
}

pub type jobject = *mut _jobject;
pub type jclass = jobject;
pub type jthrowable = jobject;
pub type jstring = jobject;
pub type jarray = jobject;
pub type jbooleanArray = jarray;
pub type jbyteArray = jarray;
pub type jcharArray = jarray;
pub type jshortArray = jarray;
pub type jintArray = jarray;
pub type jlongArray = jarray;
pub type jfloatArray = jarray;
pub type jdoubleArray = jarray;
pub type jobjectArray = jarray;
pub type jweak = jobject;

pub type jfieldID = *mut _jfieldID;
pub type jmethodID = *mut _jmethodID;

/// JNI 1.6 `jvalue` argument union passed to `Call*MethodA` and `NewObjectA`.
#[repr(C)]
#[derive(Copy, Clone)]
pub union jvalue {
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

/// JNI 1.6 `JNINativeMethod` registration descriptor passed to `RegisterNatives`.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct JNINativeMethod {
    pub name: *mut c_char,
    pub signature: *mut c_char,
    pub fnPtr: *mut c_void,
}

/// JNI 1.6 `JavaVMAttachArgs` descriptor passed to `AttachCurrentThread*`.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct JavaVMAttachArgs {
    pub version: jint,
    pub name: *mut c_char,
    pub group: jobject,
}

/// JNI 1.6 `JavaVM` handle (pointer to a [`JNIInvokeInterface_`] function table).
pub type JavaVM = *const JNIInvokeInterface_;

/// JNI 1.6 `JNIEnv` handle (pointer to a [`JNINativeInterface_`] function table).
pub type JNIEnv = *const JNINativeInterface_;

/// JNI 1.6 `JNIInvokeInterface_` function table (slots 0..=7).
#[repr(C)]
#[derive(Copy, Clone)]
pub struct JNIInvokeInterface_ {
    pub reserved0: *mut c_void,
    pub reserved1: *mut c_void,
    pub reserved2: *mut c_void,
    pub DestroyJavaVM: Option<unsafe extern "system" fn(vm: *mut JavaVM) -> jint>,
    pub AttachCurrentThread: Option<
        unsafe extern "system" fn(
            vm: *mut JavaVM,
            penv: *mut *mut c_void,
            args: *mut c_void,
        ) -> jint,
    >,
    pub DetachCurrentThread: Option<unsafe extern "system" fn(vm: *mut JavaVM) -> jint>,
    pub GetEnv: Option<
        unsafe extern "system" fn(vm: *mut JavaVM, penv: *mut *mut c_void, version: jint) -> jint,
    >,
    pub AttachCurrentThreadAsDaemon: Option<
        unsafe extern "system" fn(
            vm: *mut JavaVM,
            penv: *mut *mut c_void,
            args: *mut c_void,
        ) -> jint,
    >,
}

/// JNI 1.6 `JNINativeInterface_` function table (slots 0..=232, ending at `GetObjectRefType`).
///
/// Unused slots are represented as opaque `*const c_void` padding fields so every named function
/// pointer stays at its exact JNI 1.6 C ABI byte offset without declaring unused variadic entries.
#[repr(C)]
#[derive(Copy, Clone)]
pub struct JNINativeInterface_ {
    pub _pad_000_005: [*const c_void; 6],
    // Slot 6
    pub FindClass: Option<unsafe extern "system" fn(env: *mut JNIEnv, name: *const c_char) -> jclass>,
    pub _pad_007_014: [*const c_void; 8],
    // Slot 15
    pub ExceptionOccurred: Option<unsafe extern "system" fn(env: *mut JNIEnv) -> jthrowable>,
    pub _pad_016: *const c_void,
    // Slot 17
    pub ExceptionClear: Option<unsafe extern "system" fn(env: *mut JNIEnv)>,
    pub _pad_018_020: [*const c_void; 3],
    // Slots 21..=25
    pub NewGlobalRef: Option<unsafe extern "system" fn(env: *mut JNIEnv, lobj: jobject) -> jobject>,
    pub DeleteGlobalRef: Option<unsafe extern "system" fn(env: *mut JNIEnv, gref: jobject)>,
    pub DeleteLocalRef: Option<unsafe extern "system" fn(env: *mut JNIEnv, obj: jobject)>,
    pub IsSameObject:
        Option<unsafe extern "system" fn(env: *mut JNIEnv, obj1: jobject, obj2: jobject) -> jboolean>,
    pub NewLocalRef: Option<unsafe extern "system" fn(env: *mut JNIEnv, ref_: jobject) -> jobject>,
    pub _pad_026_029: [*const c_void; 4],
    // Slots 30..=33
    pub NewObjectA: Option<
        unsafe extern "system" fn(
            env: *mut JNIEnv,
            clazz: jclass,
            methodID: jmethodID,
            args: *const jvalue,
        ) -> jobject,
    >,
    pub GetObjectClass: Option<unsafe extern "system" fn(env: *mut JNIEnv, obj: jobject) -> jclass>,
    pub IsInstanceOf:
        Option<unsafe extern "system" fn(env: *mut JNIEnv, obj: jobject, clazz: jclass) -> jboolean>,
    pub GetMethodID: Option<
        unsafe extern "system" fn(
            env: *mut JNIEnv,
            clazz: jclass,
            name: *const c_char,
            sig: *const c_char,
        ) -> jmethodID,
    >,
    pub _pad_034_035: [*const c_void; 2],
    // Slot 36
    pub CallObjectMethodA: Option<
        unsafe extern "system" fn(
            env: *mut JNIEnv,
            obj: jobject,
            methodID: jmethodID,
            args: *const jvalue,
        ) -> jobject,
    >,
    pub _pad_037_038: [*const c_void; 2],
    // Slot 39
    pub CallBooleanMethodA: Option<
        unsafe extern "system" fn(
            env: *mut JNIEnv,
            obj: jobject,
            methodID: jmethodID,
            args: *const jvalue,
        ) -> jboolean,
    >,
    pub _pad_040_050: [*const c_void; 11],
    // Slot 51
    pub CallIntMethodA: Option<
        unsafe extern "system" fn(
            env: *mut JNIEnv,
            obj: jobject,
            methodID: jmethodID,
            args: *const jvalue,
        ) -> jint,
    >,
    pub _pad_052_053: [*const c_void; 2],
    // Slot 54
    pub CallLongMethodA: Option<
        unsafe extern "system" fn(
            env: *mut JNIEnv,
            obj: jobject,
            methodID: jmethodID,
            args: *const jvalue,
        ) -> jlong,
    >,
    pub _pad_055_056: [*const c_void; 2],
    // Slot 57
    pub CallFloatMethodA: Option<
        unsafe extern "system" fn(
            env: *mut JNIEnv,
            obj: jobject,
            methodID: jmethodID,
            args: *const jvalue,
        ) -> jfloat,
    >,
    pub _pad_058_062: [*const c_void; 5],
    // Slot 63
    pub CallVoidMethodA: Option<
        unsafe extern "system" fn(
            env: *mut JNIEnv,
            obj: jobject,
            methodID: jmethodID,
            args: *const jvalue,
        ),
    >,
    pub _pad_064_093: [*const c_void; 30],
    // Slots 94..=95
    pub GetFieldID: Option<
        unsafe extern "system" fn(
            env: *mut JNIEnv,
            clazz: jclass,
            name: *const c_char,
            sig: *const c_char,
        ) -> jfieldID,
    >,
    pub GetObjectField:
        Option<unsafe extern "system" fn(env: *mut JNIEnv, obj: jobject, fieldID: jfieldID) -> jobject>,
    pub _pad_096_099: [*const c_void; 4],
    // Slot 100
    pub GetIntField:
        Option<unsafe extern "system" fn(env: *mut JNIEnv, obj: jobject, fieldID: jfieldID) -> jint>,
    pub _pad_101_104: [*const c_void; 4],
    // Slot 105
    pub SetBooleanField: Option<
        unsafe extern "system" fn(env: *mut JNIEnv, obj: jobject, fieldID: jfieldID, val: jboolean),
    >,
    pub _pad_106_112: [*const c_void; 7],
    // Slot 113
    pub GetStaticMethodID: Option<
        unsafe extern "system" fn(
            env: *mut JNIEnv,
            clazz: jclass,
            name: *const c_char,
            sig: *const c_char,
        ) -> jmethodID,
    >,
    pub _pad_114_115: [*const c_void; 2],
    // Slot 116
    pub CallStaticObjectMethodA: Option<
        unsafe extern "system" fn(
            env: *mut JNIEnv,
            clazz: jclass,
            methodID: jmethodID,
            args: *const jvalue,
        ) -> jobject,
    >,
    pub _pad_117_142: [*const c_void; 26],
    // Slots 143..=145
    pub CallStaticVoidMethodA: Option<
        unsafe extern "system" fn(
            env: *mut JNIEnv,
            cls: jclass,
            methodID: jmethodID,
            args: *const jvalue,
        ),
    >,
    pub GetStaticFieldID: Option<
        unsafe extern "system" fn(
            env: *mut JNIEnv,
            clazz: jclass,
            name: *const c_char,
            sig: *const c_char,
        ) -> jfieldID,
    >,
    pub GetStaticObjectField: Option<
        unsafe extern "system" fn(env: *mut JNIEnv, clazz: jclass, fieldID: jfieldID) -> jobject,
    >,
    pub _pad_146_149: [*const c_void; 4],
    // Slot 150
    pub GetStaticIntField:
        Option<unsafe extern "system" fn(env: *mut JNIEnv, clazz: jclass, fieldID: jfieldID) -> jint>,
    pub _pad_151_162: [*const c_void; 12],
    // Slots 163..=166
    pub NewString:
        Option<unsafe extern "system" fn(env: *mut JNIEnv, unicode: *const jchar, len: jsize) -> jstring>,
    pub GetStringLength: Option<unsafe extern "system" fn(env: *mut JNIEnv, str: jstring) -> jsize>,
    pub GetStringChars: Option<
        unsafe extern "system" fn(
            env: *mut JNIEnv,
            str: jstring,
            isCopy: *mut jboolean,
        ) -> *const jchar,
    >,
    pub ReleaseStringChars:
        Option<unsafe extern "system" fn(env: *mut JNIEnv, str: jstring, chars: *const jchar)>,
    pub _pad_167_170: [*const c_void; 4],
    // Slots 171..=174
    pub GetArrayLength: Option<unsafe extern "system" fn(env: *mut JNIEnv, array: jarray) -> jsize>,
    pub NewObjectArray: Option<
        unsafe extern "system" fn(
            env: *mut JNIEnv,
            len: jsize,
            clazz: jclass,
            init: jobject,
        ) -> jobjectArray,
    >,
    pub GetObjectArrayElement:
        Option<unsafe extern "system" fn(env: *mut JNIEnv, array: jobjectArray, index: jsize) -> jobject>,
    pub SetObjectArrayElement: Option<
        unsafe extern "system" fn(
            env: *mut JNIEnv,
            array: jobjectArray,
            index: jsize,
            val: jobject,
        ),
    >,
    pub _pad_175: *const c_void,
    // Slot 176
    pub NewByteArray: Option<unsafe extern "system" fn(env: *mut JNIEnv, len: jsize) -> jbyteArray>,
    pub _pad_177_178: [*const c_void; 2],
    // Slot 179
    pub NewIntArray: Option<unsafe extern "system" fn(env: *mut JNIEnv, len: jsize) -> jintArray>,
    pub _pad_180_199: [*const c_void; 20],
    // Slot 200
    pub GetByteArrayRegion: Option<
        unsafe extern "system" fn(
            env: *mut JNIEnv,
            array: jbyteArray,
            start: jsize,
            len: jsize,
            buf: *mut jbyte,
        ),
    >,
    pub _pad_201_202: [*const c_void; 2],
    // Slots 203..=204
    pub GetIntArrayRegion: Option<
        unsafe extern "system" fn(
            env: *mut JNIEnv,
            array: jintArray,
            start: jsize,
            len: jsize,
            buf: *mut jint,
        ),
    >,
    pub GetLongArrayRegion: Option<
        unsafe extern "system" fn(
            env: *mut JNIEnv,
            array: jlongArray,
            start: jsize,
            len: jsize,
            buf: *mut jlong,
        ),
    >,
    pub _pad_205_207: [*const c_void; 3],
    // Slot 208
    pub SetByteArrayRegion: Option<
        unsafe extern "system" fn(
            env: *mut JNIEnv,
            array: jbyteArray,
            start: jsize,
            len: jsize,
            buf: *const jbyte,
        ),
    >,
    pub _pad_209_210: [*const c_void; 2],
    // Slot 211
    pub SetIntArrayRegion: Option<
        unsafe extern "system" fn(
            env: *mut JNIEnv,
            array: jintArray,
            start: jsize,
            len: jsize,
            buf: *const jint,
        ),
    >,
    pub _pad_212_214: [*const c_void; 3],
    // Slot 215
    pub RegisterNatives: Option<
        unsafe extern "system" fn(
            env: *mut JNIEnv,
            clazz: jclass,
            methods: *const JNINativeMethod,
            nMethods: jint,
        ) -> jint,
    >,
    pub _pad_216_227: [*const c_void; 12],
    // Slot 228
    pub ExceptionCheck: Option<unsafe extern "system" fn(env: *mut JNIEnv) -> jboolean>,
    // Slots 229..=232 (NewDirectByteBuffer, GetDirectBufferAddress, GetDirectBufferCapacity, GetObjectRefType).
    pub _pad_229_232: [*const c_void; 4],
}

const _: () = assert!(
    std::mem::size_of::<JNIInvokeInterface_>() == 8 * std::mem::size_of::<*const c_void>()
);
const _: () = assert!(
    std::mem::size_of::<JNINativeInterface_>() == 233 * std::mem::size_of::<*const c_void>()
);

/// Opaque Android NDK `ANativeWindow` handle.
#[repr(C)]
pub struct ANativeWindow {
    _private: [u8; 0],
}

/// Android NDK `android_LogPriority` (`<android/log.h>`).
#[repr(transparent)]
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub struct android_LogPriority(pub c_uint);

impl android_LogPriority {
    pub const ANDROID_LOG_VERBOSE: Self = Self(2);
    pub const ANDROID_LOG_DEBUG: Self = Self(3);
    pub const ANDROID_LOG_INFO: Self = Self(4);
    pub const ANDROID_LOG_WARN: Self = Self(5);
    pub const ANDROID_LOG_ERROR: Self = Self(6);
    pub const ANDROID_LOG_FATAL: Self = Self(7);
}

#[cfg(target_os = "android")]
#[link(name = "android")]
unsafe extern "C" {
    pub fn ANativeWindow_fromSurface(env: *mut JNIEnv, surface: jobject) -> *mut ANativeWindow;
    pub fn ANativeWindow_release(window: *mut ANativeWindow);
}

#[cfg(target_os = "android")]
#[link(name = "log")]
unsafe extern "C" {
    pub fn __android_log_write(prio: c_int, tag: *const c_char, text: *const c_char) -> c_int;
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::mem::{offset_of, size_of};

    #[test]
    fn jni_invoke_interface_matches_jni_1_6_slot_offsets() {
        let p = size_of::<*const c_void>();
        assert_eq!(size_of::<JNIInvokeInterface_>(), 8 * p);
        assert_eq!(offset_of!(JNIInvokeInterface_, reserved0), 0);
        assert_eq!(offset_of!(JNIInvokeInterface_, reserved1), p);
        assert_eq!(offset_of!(JNIInvokeInterface_, reserved2), 2 * p);
        assert_eq!(offset_of!(JNIInvokeInterface_, DestroyJavaVM), 3 * p);
        assert_eq!(offset_of!(JNIInvokeInterface_, AttachCurrentThread), 4 * p);
        assert_eq!(offset_of!(JNIInvokeInterface_, DetachCurrentThread), 5 * p);
        assert_eq!(offset_of!(JNIInvokeInterface_, GetEnv), 6 * p);
        assert_eq!(offset_of!(JNIInvokeInterface_, AttachCurrentThreadAsDaemon), 7 * p);
    }

    #[test]
    fn jni_native_interface_matches_jni_1_6_slot_offsets() {
        let p = size_of::<*const c_void>();
        assert_eq!(size_of::<JNINativeInterface_>(), 233 * p);
        let checks: &[(&str, usize, usize)] = &[
            ("FindClass", offset_of!(JNINativeInterface_, FindClass), 6),
            ("ExceptionOccurred", offset_of!(JNINativeInterface_, ExceptionOccurred), 15),
            ("ExceptionClear", offset_of!(JNINativeInterface_, ExceptionClear), 17),
            ("NewGlobalRef", offset_of!(JNINativeInterface_, NewGlobalRef), 21),
            ("DeleteGlobalRef", offset_of!(JNINativeInterface_, DeleteGlobalRef), 22),
            ("DeleteLocalRef", offset_of!(JNINativeInterface_, DeleteLocalRef), 23),
            ("IsSameObject", offset_of!(JNINativeInterface_, IsSameObject), 24),
            ("NewLocalRef", offset_of!(JNINativeInterface_, NewLocalRef), 25),
            ("NewObjectA", offset_of!(JNINativeInterface_, NewObjectA), 30),
            ("GetObjectClass", offset_of!(JNINativeInterface_, GetObjectClass), 31),
            ("IsInstanceOf", offset_of!(JNINativeInterface_, IsInstanceOf), 32),
            ("GetMethodID", offset_of!(JNINativeInterface_, GetMethodID), 33),
            ("CallObjectMethodA", offset_of!(JNINativeInterface_, CallObjectMethodA), 36),
            ("CallBooleanMethodA", offset_of!(JNINativeInterface_, CallBooleanMethodA), 39),
            ("CallIntMethodA", offset_of!(JNINativeInterface_, CallIntMethodA), 51),
            ("CallLongMethodA", offset_of!(JNINativeInterface_, CallLongMethodA), 54),
            ("CallFloatMethodA", offset_of!(JNINativeInterface_, CallFloatMethodA), 57),
            ("CallVoidMethodA", offset_of!(JNINativeInterface_, CallVoidMethodA), 63),
            ("GetFieldID", offset_of!(JNINativeInterface_, GetFieldID), 94),
            ("GetObjectField", offset_of!(JNINativeInterface_, GetObjectField), 95),
            ("GetIntField", offset_of!(JNINativeInterface_, GetIntField), 100),
            ("SetBooleanField", offset_of!(JNINativeInterface_, SetBooleanField), 105),
            ("GetStaticMethodID", offset_of!(JNINativeInterface_, GetStaticMethodID), 113),
            ("CallStaticObjectMethodA", offset_of!(JNINativeInterface_, CallStaticObjectMethodA), 116),
            ("CallStaticVoidMethodA", offset_of!(JNINativeInterface_, CallStaticVoidMethodA), 143),
            ("GetStaticFieldID", offset_of!(JNINativeInterface_, GetStaticFieldID), 144),
            ("GetStaticObjectField", offset_of!(JNINativeInterface_, GetStaticObjectField), 145),
            ("GetStaticIntField", offset_of!(JNINativeInterface_, GetStaticIntField), 150),
            ("NewString", offset_of!(JNINativeInterface_, NewString), 163),
            ("GetStringLength", offset_of!(JNINativeInterface_, GetStringLength), 164),
            ("GetStringChars", offset_of!(JNINativeInterface_, GetStringChars), 165),
            ("ReleaseStringChars", offset_of!(JNINativeInterface_, ReleaseStringChars), 166),
            ("GetArrayLength", offset_of!(JNINativeInterface_, GetArrayLength), 171),
            ("NewObjectArray", offset_of!(JNINativeInterface_, NewObjectArray), 172),
            ("GetObjectArrayElement", offset_of!(JNINativeInterface_, GetObjectArrayElement), 173),
            ("SetObjectArrayElement", offset_of!(JNINativeInterface_, SetObjectArrayElement), 174),
            ("NewByteArray", offset_of!(JNINativeInterface_, NewByteArray), 176),
            ("NewIntArray", offset_of!(JNINativeInterface_, NewIntArray), 179),
            ("GetByteArrayRegion", offset_of!(JNINativeInterface_, GetByteArrayRegion), 200),
            ("GetIntArrayRegion", offset_of!(JNINativeInterface_, GetIntArrayRegion), 203),
            ("GetLongArrayRegion", offset_of!(JNINativeInterface_, GetLongArrayRegion), 204),
            ("SetByteArrayRegion", offset_of!(JNINativeInterface_, SetByteArrayRegion), 208),
            ("SetIntArrayRegion", offset_of!(JNINativeInterface_, SetIntArrayRegion), 211),
            ("RegisterNatives", offset_of!(JNINativeInterface_, RegisterNatives), 215),
            ("ExceptionCheck", offset_of!(JNINativeInterface_, ExceptionCheck), 228),
        ];
        for &(name, actual, slot) in checks {
            assert_eq!(actual, slot * p, "slot mismatch for {name}");
        }
    }

    #[test]
    fn jni_and_ndk_value_types_match_c_abi() {
        assert_eq!(size_of::<jvalue>(), 8);
        assert_eq!(size_of::<android_LogPriority>(), size_of::<c_uint>());
        assert_eq!(android_LogPriority::ANDROID_LOG_INFO.0, 4);
        assert_eq!(android_LogPriority::ANDROID_LOG_ERROR.0, 6);
        assert_eq!(JNI_VERSION_1_6, 0x0001_0006);
        assert_eq!(JNI_OK, 0);
        assert_eq!(JNI_ERR, -1);
        assert_eq!(JNI_EDETACHED, -2);
    }
}