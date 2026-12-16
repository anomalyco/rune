//! Process-wide JNI bridge for `dev.rune.RuneCredentials` (`AndroidKeyStore` AES-256-GCM +
//! `MODE_PRIVATE` `SharedPreferences`).
//!
//! Kept outside `host.rs`'s UI-thread `RefCell<Option<Host>>` so blocking `Credentials::system()`
//! calls running on background worker threads can attach to the JVM and invoke `RuneCredentials`
//! without locking or re-entering the UI host.

#![allow(unsafe_code)]

use std::ptr;
use std::sync::OnceLock;

use rune_core::android_ffi::{JNIEnv, jbyte, jbyteArray, jmethodID, jobject, jsize, jvalue};
use rune_core::zeroize::Zeroizing;

use crate::credentials::CredentialError;
use crate::credentials::android::{parse_delete_tag, parse_error_tag};

use super::bridge::{
    LocalRef, from_jstring, jni_clear_exception, jni_delete_global_ref, method_id, to_jbyte_array,
    to_jstring_ref, with_jni_env,
};

static CREDENTIALS: OnceLock<CredentialsBridge> = OnceLock::new();

struct CredentialsBridge {
    obj: jobject,
    get: jmethodID,
    set: jmethodID,
    delete: jmethodID,
    delete_prefix: jmethodID,
    list: jmethodID,
}

// SAFETY: JNI global references and `jmethodID`s are process-wide for the ART process lifetime.
unsafe impl Send for CredentialsBridge {}
// SAFETY: `RuneCredentials` synchronizes all Keystore/SharedPreferences operations internally and
// is invoked through a thread-attached `JNIEnv*`.
unsafe impl Sync for CredentialsBridge {}

/// Caches the process-wide `dev.rune.RuneCredentials` singleton from `RuneView.getCredentials()`.
///
/// # Safety
/// `env`, `view`, and `get_credentials` must be valid JNI handles on the calling thread.
pub(super) unsafe fn init_credentials(
    env: *mut JNIEnv,
    view: jobject,
    get_credentials: jmethodID,
) {
    if CREDENTIALS.get().is_some() || get_credentials.is_null() {
        return;
    }
    // SAFETY: caller upholds `env`, `view`, and `get_credentials` validity; every local ref is
    // owned by a `LocalRef` and every exception is cleared before returning.
    unsafe {
        let (Some(call_obj), Some(get_class), Some(new_global)) = (
            (**env).CallObjectMethodA,
            (**env).GetObjectClass,
            (**env).NewGlobalRef,
        ) else {
            return;
        };
        let creds_local = LocalRef::adopt(env, call_obj(env, view, get_credentials, ptr::null()));
        if jni_clear_exception(env) || creds_local.obj().is_null() {
            return;
        }
        let cls = LocalRef::adopt(env, get_class(env, creds_local.obj()));
        if jni_clear_exception(env) || cls.obj().is_null() {
            return;
        }
        let get = method_id(
            env,
            cls.obj(),
            c"get",
            c"(Ljava/lang/String;[B)[Ljava/lang/Object;",
        );
        let set = method_id(
            env,
            cls.obj(),
            c"set",
            c"(Ljava/lang/String;[B[BLjava/lang/String;)Ljava/lang/String;",
        );
        let delete = method_id(env, cls.obj(), c"delete", c"(Ljava/lang/String;)Ljava/lang/String;");
        let delete_prefix = method_id(
            env,
            cls.obj(),
            c"deletePrefix",
            c"(Ljava/lang/String;)Ljava/lang/String;",
        );
        let list = method_id(
            env,
            cls.obj(),
            c"list",
            c"(Ljava/lang/String;)[Ljava/lang/Object;",
        );
        if [get, set, delete, delete_prefix, list].iter().any(|m| m.is_null()) {
            return;
        }
        let global = new_global(env, creds_local.obj());
        if jni_clear_exception(env) || global.is_null() {
            return;
        }
        let bridge = CredentialsBridge {
            obj: global,
            get,
            set,
            delete,
            delete_prefix,
            list,
        };
        if let Err(unused) = CREDENTIALS.set(bridge) {
            jni_delete_global_ref(env, unused.obj);
        }
    }
}

fn with_credentials<R>(
    f: impl FnOnce(*mut JNIEnv, &CredentialsBridge) -> Result<R, CredentialError>,
) -> Result<R, CredentialError> {
    let Some(creds) = CREDENTIALS.get() else {
        return Err(CredentialError::Failed(
            "Android credential store is not initialized".into(),
        ));
    };
    with_jni_env(|env| f(env, creds))
        .unwrap_or_else(|| Err(CredentialError::Failed("Android JNI unavailable".into())))
}

/// Overwrites a Java `byte[]` with zeros in bounded stack chunks so transient secret buffers do
/// not linger on the JVM heap.
unsafe fn zero_jbyte_array(env: *mut JNIEnv, arr: jbyteArray) {
    if env.is_null() || arr.is_null() {
        return;
    }
    // SAFETY: `env` and `arr` are valid JNI handles on this thread.
    unsafe {
        let (Some(get_len), Some(set_region)) =
            ((**env).GetArrayLength, (**env).SetByteArrayRegion)
        else {
            return;
        };
        let len = get_len(env, arr);
        if jni_clear_exception(env) || len <= 0 {
            return;
        }
        let zeros = [0 as jbyte; 256];
        let mut offset: jsize = 0;
        while offset < len {
            let chunk = (len - offset).min(zeros.len() as jsize);
            set_region(env, arr, offset, chunk, zeros.as_ptr());
            if jni_clear_exception(env) {
                return;
            }
            offset += chunk;
        }
    }
}

/// Copies a Java `byte[]` directly into a [`Zeroizing`] buffer and wipes the source `byte[]`.
unsafe fn from_jbyte_array_zeroizing(
    env: *mut JNIEnv,
    arr: jbyteArray,
) -> Option<Zeroizing<Vec<u8>>> {
    if arr.is_null() {
        return None;
    }
    // SAFETY: `env` and `arr` are valid JNI handles; `GetByteArrayRegion` reads `len` bytes.
    unsafe {
        let len = (**env).GetArrayLength?(env, arr);
        if jni_clear_exception(env) || len < 0 {
            return None;
        }
        if len == 0 {
            return Some(Zeroizing::new(Vec::new()));
        }
        let len_usize = usize::try_from(len).ok()?;
        let mut buf = Zeroizing::new(vec![0u8; len_usize]);
        let get_region = (**env).GetByteArrayRegion?;
        get_region(env, arr, 0, len, buf.as_mut_ptr().cast::<jbyte>());
        let failed = jni_clear_exception(env);
        zero_jbyte_array(env, arr);
        if failed {
            return None;
        }
        Some(buf)
    }
}

pub(crate) fn set(
    storage_key: &str,
    aad: &[u8],
    secret: &[u8],
    replace_prefix: Option<&str>,
) -> Result<(), CredentialError> {
    with_credentials(|env, creds| {
        // SAFETY: `env` is attached on this thread and `creds` holds process-wide JNI handles;
        // every local ref is owned by `LocalRef` and `jsecret` is wiped before drop.
        unsafe {
            let Some(call) = (**env).CallObjectMethodA else {
                return Err(CredentialError::Failed("JNI CallObjectMethodA unavailable".into()));
            };
            let Some(jkey) = to_jstring_ref(env, storage_key) else {
                return Err(CredentialError::Failed("failed to encode credential storage key".into()));
            };
            let Some(jaad) = to_jbyte_array(env, aad) else {
                return Err(CredentialError::Failed("failed to encode credential AAD".into()));
            };
            let jprefix = match replace_prefix {
                Some(prefix) => Some(to_jstring_ref(env, prefix).ok_or_else(|| {
                    CredentialError::Failed("failed to encode credential service prefix".into())
                })?),
                None => None,
            };
            let Some(jsecret) = to_jbyte_array(env, secret) else {
                return Err(CredentialError::Failed("failed to allocate credential secret buffer".into()));
            };
            let args = [
                jvalue { l: jkey.obj() },
                jvalue { l: jaad.obj() },
                jvalue { l: jsecret.obj() },
                jvalue {
                    l: jprefix.as_ref().map_or(ptr::null_mut(), LocalRef::obj),
                },
            ];
            let ret = LocalRef::adopt(env, call(env, creds.obj, creds.set, args.as_ptr()));
            let threw = jni_clear_exception(env);
            zero_jbyte_array(env, jsecret.obj());
            if threw {
                return Err(CredentialError::Failed("Android credential write threw an exception".into()));
            }
            if ret.obj().is_null() {
                return Ok(());
            }
            let tag = from_jstring(env, ret.obj()).unwrap_or_default();
            Err(parse_error_tag(&tag))
        }
    })
}

pub(crate) fn get(
    storage_key: &str,
    aad: &[u8],
) -> Result<Option<Zeroizing<Vec<u8>>>, CredentialError> {
    with_credentials(|env, creds| {
        // SAFETY: `env` is attached on this thread and `creds` holds process-wide JNI handles;
        // every local ref is owned by `LocalRef` and any returned secret array is wiped.
        unsafe {
            let (Some(call), Some(get_len), Some(get_elem)) = (
                (**env).CallObjectMethodA,
                (**env).GetArrayLength,
                (**env).GetObjectArrayElement,
            ) else {
                return Err(CredentialError::Failed("JNI array/method functions unavailable".into()));
            };
            let Some(jkey) = to_jstring_ref(env, storage_key) else {
                return Err(CredentialError::Failed("failed to encode credential storage key".into()));
            };
            let Some(jaad) = to_jbyte_array(env, aad) else {
                return Err(CredentialError::Failed("failed to encode credential AAD".into()));
            };
            let args = [jvalue { l: jkey.obj() }, jvalue { l: jaad.obj() }];
            let arr = LocalRef::adopt(env, call(env, creds.obj, creds.get, args.as_ptr()));
            if jni_clear_exception(env) || arr.obj().is_null() {
                return Err(CredentialError::Failed("Android credential read failed in JNI".into()));
            }
            let len = get_len(env, arr.obj());
            if jni_clear_exception(env) || len < 2 {
                return Err(CredentialError::Failed("Android credential read returned malformed result".into()));
            }
            let tag_obj = LocalRef::adopt(env, get_elem(env, arr.obj(), 0));
            if jni_clear_exception(env) {
                return Err(CredentialError::Failed("Android credential read failed reading status".into()));
            }
            let payload_obj = LocalRef::adopt(env, get_elem(env, arr.obj(), 1));
            if jni_clear_exception(env) {
                return Err(CredentialError::Failed("Android credential read failed reading payload".into()));
            }
            let Some(tag) = from_jstring(env, tag_obj.obj()) else {
                zero_jbyte_array(env, payload_obj.obj());
                return Err(CredentialError::Failed("Android credential read returned missing status".into()));
            };
            match tag.as_str() {
                "ok" => from_jbyte_array_zeroizing(env, payload_obj.obj())
                    .map(Some)
                    .ok_or_else(|| {
                        CredentialError::Failed("Android credential read returned invalid secret payload".into())
                    }),
                "missing" => Ok(None),
                other => {
                    zero_jbyte_array(env, payload_obj.obj());
                    Err(parse_error_tag(other))
                }
            }
        }
    })
}

fn call_delete_op(
    select: impl FnOnce(&CredentialsBridge) -> jmethodID,
    arg: &str,
) -> Result<bool, CredentialError> {
    with_credentials(|env, creds| {
        // SAFETY: `env` is attached on this thread and `creds` holds process-wide JNI handles.
        unsafe {
            let Some(call) = (**env).CallObjectMethodA else {
                return Err(CredentialError::Failed("JNI CallObjectMethodA unavailable".into()));
            };
            let Some(jarg) = to_jstring_ref(env, arg) else {
                return Err(CredentialError::Failed("failed to encode credential delete target".into()));
            };
            let jval = jvalue { l: jarg.obj() };
            let ret = LocalRef::adopt(env, call(env, creds.obj, select(creds), &jval));
            if jni_clear_exception(env) || ret.obj().is_null() {
                return Err(CredentialError::Failed("Android credential delete failed in JNI".into()));
            }
            let Some(tag) = from_jstring(env, ret.obj()) else {
                return Err(CredentialError::Failed("Android credential delete returned invalid status".into()));
            };
            parse_delete_tag(&tag)
        }
    })
}

pub(crate) fn delete(storage_key: &str) -> Result<bool, CredentialError> {
    call_delete_op(|creds| creds.delete, storage_key)
}

pub(crate) fn delete_prefix(service_prefix: &str) -> Result<bool, CredentialError> {
    call_delete_op(|creds| creds.delete_prefix, service_prefix)
}

pub(crate) fn list(service_prefix: &str) -> Result<Vec<String>, CredentialError> {
    with_credentials(|env, creds| {
        // SAFETY: `env` is attached on this thread and `creds` holds process-wide JNI handles;
        // per-item `LocalRef` inside the loop keeps JNI local reference usage O(1).
        unsafe {
            let (Some(call), Some(get_len), Some(get_elem)) = (
                (**env).CallObjectMethodA,
                (**env).GetArrayLength,
                (**env).GetObjectArrayElement,
            ) else {
                return Err(CredentialError::Failed("JNI array/method functions unavailable".into()));
            };
            let Some(jprefix) = to_jstring_ref(env, service_prefix) else {
                return Err(CredentialError::Failed("failed to encode credential service prefix".into()));
            };
            let jval = jvalue { l: jprefix.obj() };
            let arr = LocalRef::adopt(env, call(env, creds.obj, creds.list, &jval));
            if jni_clear_exception(env) || arr.obj().is_null() {
                return Err(CredentialError::Failed("Android credential list failed in JNI".into()));
            }
            let len = get_len(env, arr.obj());
            if jni_clear_exception(env) || len < 2 {
                return Err(CredentialError::Failed("Android credential list returned malformed result".into()));
            }
            let tag_obj = LocalRef::adopt(env, get_elem(env, arr.obj(), 0));
            if jni_clear_exception(env) {
                return Err(CredentialError::Failed("Android credential list failed reading status".into()));
            }
            let keys_obj = LocalRef::adopt(env, get_elem(env, arr.obj(), 1));
            if jni_clear_exception(env) {
                return Err(CredentialError::Failed("Android credential list failed reading keys".into()));
            }
            let Some(tag) = from_jstring(env, tag_obj.obj()) else {
                return Err(CredentialError::Failed("Android credential list returned missing status".into()));
            };
            if tag != "ok" {
                return Err(parse_error_tag(&tag));
            }
            if keys_obj.obj().is_null() {
                return Ok(Vec::new());
            }
            let count = get_len(env, keys_obj.obj());
            if jni_clear_exception(env) || count < 0 {
                return Err(CredentialError::Failed("Android credential list returned invalid key array".into()));
            }
            let mut keys = Vec::with_capacity(count as usize);
            for idx in 0..count {
                let item = LocalRef::adopt(env, get_elem(env, keys_obj.obj(), idx));
                if jni_clear_exception(env) {
                    return Err(CredentialError::Failed("Android credential list failed reading key element".into()));
                }
                let Some(key) = from_jstring(env, item.obj()) else {
                    return Err(CredentialError::Failed("Android credential list returned null key element".into()));
                };
                keys.push(key);
            }
            Ok(keys)
        }
    })
}