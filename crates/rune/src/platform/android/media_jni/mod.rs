//! JNI bridge between `rune-media-av`'s Android playback backend and `dev.rune.RuneMediaPlayer`.
//!
//! Caches the `dev/rune/RuneMediaPlayer` global class reference and all static/instance
//! `jmethodID`s during `JNI_OnLoad` so background threads attached via `AttachCurrentThread`
//! never rely on `FindClass` against the boot ClassLoader. Uses monotonic handle registries
//! for wake callbacks and `MediaStream` readers so callbacks racing with `Drop` / `close` never
//! dereference freed memory.

#![allow(unsafe_code)]

mod marshal;
mod session;

use std::collections::HashMap;
use std::ffi::{CStr, c_void};
use std::ptr;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};

use rune_core::android_ffi::{
    JNI_FALSE, JNI_TRUE, JNIEnv, jbyte, jbyteArray, jclass, jint, jlong, jmethodID, jobject,
    jsize, jvalue,
};
use rune_media_av::{MediaStream, ReadCancel};
use rune_media_av::video::android_bridge::{
    AndroidDecodedFrame, AndroidOpenSpec, AndroidPlayerFactory, AndroidPlayerSession,
    AndroidSessionStatus, AndroidSourceSpec, install_android_player_factory,
};

use self::marshal::{
    parse_frame_packet, parse_status_longs, take_exception_message, to_string_array,
};
use super::bridge::{
    self, LocalRef, from_jstring, jni_clear_exception, jni_delete_global_ref, jni_guard,
    jni_method, method_id, to_jstring_ref, with_jni_env,
};

const SOURCE_FILE_PATH: jint = 0;
const SOURCE_URI: jint = 1;
const SOURCE_STREAM: jint = 2;
const MAX_STREAM_READ_BYTES: usize = 1024 * 1024;
const STREAM_READ_INTERRUPTED: jint = -2;
const MAX_SPURIOUS_INTERRUPTS: usize = 8;

struct ActiveRead {
    id: u64,
    epoch: u64,
    token: ReadCancel,
}

#[derive(Default)]
struct StreamReadSlot {
    cancel_epoch: u64,
    closed: bool,
    next_read_id: u64,
    active: Vec<ActiveRead>,
}

struct StreamEntry {
    stream: MediaStream,
    read: Mutex<StreamReadSlot>,
}

struct ActiveReadGuard<'a> {
    entry: &'a StreamEntry,
    read_id: u64,
}

impl Drop for ActiveReadGuard<'_> {
    fn drop(&mut self) {
        let mut slot = self.entry.read.lock().unwrap_or_else(|e| e.into_inner());
        slot.active.retain(|item| item.id != self.read_id);
    }
}

static NEXT_HANDLE: AtomicU64 = AtomicU64::new(1);
static WAKE_REGISTRY: OnceLock<Mutex<HashMap<u64, Arc<dyn Fn() + Send + Sync>>>> = OnceLock::new();
static STREAM_REGISTRY: OnceLock<Mutex<HashMap<u64, Arc<StreamEntry>>>> = OnceLock::new();
static MEDIA_CLASS: OnceLock<MediaClassCache> = OnceLock::new();

fn wake_registry() -> &'static Mutex<HashMap<u64, Arc<dyn Fn() + Send + Sync>>> {
    WAKE_REGISTRY.get_or_init(|| Mutex::new(HashMap::new()))
}

fn stream_registry() -> &'static Mutex<HashMap<u64, Arc<StreamEntry>>> {
    STREAM_REGISTRY.get_or_init(|| Mutex::new(HashMap::new()))
}

fn register_wake(wake: Arc<dyn Fn() + Send + Sync>) -> u64 {
    let id = NEXT_HANDLE.fetch_add(1, Ordering::Relaxed);
    let mut map = wake_registry().lock().unwrap_or_else(|e| e.into_inner());
    map.insert(id, wake);
    id
}

fn unregister_wake(id: u64) {
    if id == 0 {
        return;
    }
    let mut map = wake_registry().lock().unwrap_or_else(|e| e.into_inner());
    map.remove(&id);
}

fn register_stream(stream: MediaStream) -> u64 {
    let id = NEXT_HANDLE.fetch_add(1, Ordering::Relaxed);
    let entry = Arc::new(StreamEntry { stream, read: Mutex::new(StreamReadSlot::default()) });
    let mut map = stream_registry().lock().unwrap_or_else(|e| e.into_inner());
    map.insert(id, entry);
    id
}

fn cancel_stream_reads(id: u64, epoch: u64) {
    if id == 0 {
        return;
    }
    let entry = {
        let map = stream_registry().lock().unwrap_or_else(|e| e.into_inner());
        map.get(&id).cloned()
    };
    let Some(entry) = entry else { return };
    let to_cancel: Vec<ReadCancel> = {
        let mut slot = entry.read.lock().unwrap_or_else(|e| e.into_inner());
        if epoch > slot.cancel_epoch {
            slot.cancel_epoch = epoch;
        }
        let cutoff = slot.cancel_epoch;
        slot.active
            .iter()
            .filter(|item| item.epoch < cutoff)
            .map(|item| item.token.clone())
            .collect()
    };
    for token in to_cancel {
        token.cancel();
    }
}

fn unregister_stream(id: u64) {
    if id == 0 {
        return;
    }
    let entry = {
        let mut map = stream_registry().lock().unwrap_or_else(|e| e.into_inner());
        map.remove(&id)
    };
    let Some(entry) = entry else { return };
    let to_cancel: Vec<ReadCancel> = {
        let mut slot = entry.read.lock().unwrap_or_else(|e| e.into_inner());
        slot.closed = true;
        slot.active.iter().map(|item| item.token.clone()).collect()
    };
    for token in to_cancel {
        token.cancel();
    }
}

fn prepare_source_spec(spec: &AndroidSourceSpec) -> (jint, String, u64) {
    match spec {
        AndroidSourceSpec::FilePath(path) => (SOURCE_FILE_PATH, path.clone(), 0),
        AndroidSourceSpec::Uri(uri) => (SOURCE_URI, uri.clone(), 0),
        AndroidSourceSpec::Stream(stream) => (SOURCE_STREAM, String::new(), register_stream(stream.clone())),
    }
}

struct MediaClassCache {
    cls: jclass,
    string_cls: jclass,
    open: jmethodID,
    probe_metadata: jmethodID,
    decode_still: jmethodID,
    get_status_longs: jmethodID,
    get_error: jmethodID,
    set_rate: jmethodID,
    set_volume: jmethodID,
    set_muted: jmethodID,
    seek_to: jmethodID,
    restart: jmethodID,
    take_frame: jmethodID,
    pause_for_background: jmethodID,
    close: jmethodID,
}

// SAFETY: Global `jclass` references and `jmethodID`s remain valid across threads for the ART
// process lifetime once cached in `OnceLock`.
unsafe impl Send for MediaClassCache {}
// SAFETY: All fields are immutable after initialization in `OnceLock`.
unsafe impl Sync for MediaClassCache {}

unsafe fn static_method_id(env: *mut JNIEnv, cls: jclass, name: &CStr, sig: &CStr) -> jmethodID {
    // SAFETY: `env` is a valid attached `JNIEnv*` and `cls` is a live class reference.
    unsafe {
        let Some(get_static) = (**env).GetStaticMethodID else {
            return ptr::null_mut();
        };
        let id = get_static(env, cls, name.as_ptr(), sig.as_ptr());
        if jni_clear_exception(env) {
            return ptr::null_mut();
        }
        id
    }
}

/// Registers `dev.rune.RuneMediaPlayer`'s native callbacks and caches its `jclass` and method IDs.
/// Missing class is handled non-fatally so custom hosts that omit `RuneMediaPlayer` still boot.
///
/// # Safety
/// `env` must be a valid `JNIEnv*` on the thread running `JNI_OnLoad`.
pub(super) unsafe fn register_media_natives(env: *mut JNIEnv) {
    // SAFETY: `env` is valid on the `JNI_OnLoad` thread; missing `RuneMediaSession` is non-fatal.
    unsafe { session::register_media_session_natives(env) };
    let methods = [
        jni_method(c"nativeOnEvent", c"(J)V", native_on_event as *const () as *mut c_void),
        jni_method(c"nativeStreamSize", c"(J)J", native_stream_size as *const () as *mut c_void),
        jni_method(c"nativeStreamRead", c"(JJ[BIIJ)I", native_stream_read as *const () as *mut c_void),
        jni_method(c"nativeStreamCancel", c"(JJ)V", native_stream_cancel as *const () as *mut c_void),
        jni_method(c"nativeStreamClose", c"(J)V", native_stream_close as *const () as *mut c_void),
    ];
    // SAFETY: `env` is valid and descriptors match `RuneMediaPlayer.kt`.
    if !unsafe { bridge::register_natives(env, c"dev/rune/RuneMediaPlayer", &methods) } {
        return;
    }
    // SAFETY: `env` is valid on the `JNI_OnLoad` thread where app classes resolve via `FindClass`.
    unsafe {
        let Some(find_class) = (**env).FindClass else { return };
        let Some(new_global) = (**env).NewGlobalRef else { return };

        let local_cls = LocalRef::adopt(env, find_class(env, c"dev/rune/RuneMediaPlayer".as_ptr()));
        if jni_clear_exception(env) || local_cls.obj().is_null() {
            return;
        }
        let local_str = LocalRef::adopt(env, find_class(env, c"java/lang/String".as_ptr()));
        if jni_clear_exception(env) || local_str.obj().is_null() {
            return;
        }

        let cls = local_cls.obj();
        let open = static_method_id(
            env,
            cls,
            c"open",
            c"(ILjava/lang/String;[Ljava/lang/String;[Ljava/lang/String;JZZFJ)Ldev/rune/RuneMediaPlayer;",
        );
        let probe_metadata = static_method_id(
            env,
            cls,
            c"probeMetadata",
            c"(ILjava/lang/String;[Ljava/lang/String;[Ljava/lang/String;JZ)[J",
        );
        let decode_still = static_method_id(
            env,
            cls,
            c"decodeStill",
            c"(ILjava/lang/String;[Ljava/lang/String;[Ljava/lang/String;JJ)[Ljava/lang/Object;",
        );
        let get_status_longs = method_id(env, cls, c"getStatusLongs", c"()[J");
        let get_error = method_id(env, cls, c"getError", c"()Ljava/lang/String;");
        let set_rate = method_id(env, cls, c"setRate", c"(F)V");
        let set_volume = method_id(env, cls, c"setVolume", c"(F)V");
        let set_muted = method_id(env, cls, c"setMuted", c"(Z)V");
        let seek_to = method_id(env, cls, c"seekTo", c"(JZ)V");
        let restart = method_id(env, cls, c"restart", c"(F)V");
        let take_frame = method_id(env, cls, c"takeFrame", c"()[Ljava/lang/Object;");
        let pause_for_background = method_id(env, cls, c"pauseForBackground", c"()V");
        let close = method_id(env, cls, c"close", c"()V");

        if open.is_null()
            || probe_metadata.is_null()
            || decode_still.is_null()
            || get_status_longs.is_null()
            || get_error.is_null()
            || set_rate.is_null()
            || set_volume.is_null()
            || set_muted.is_null()
            || seek_to.is_null()
            || restart.is_null()
            || take_frame.is_null()
            || pause_for_background.is_null()
            || close.is_null()
        {
            return;
        }

        let global_cls = new_global(env, cls);
        if jni_clear_exception(env) || global_cls.is_null() {
            return;
        }
        let global_str = new_global(env, local_str.obj());
        if jni_clear_exception(env) || global_str.is_null() {
            jni_delete_global_ref(env, global_cls);
            return;
        }

        let cache = MediaClassCache {
            cls: global_cls,
            string_cls: global_str,
            open,
            probe_metadata,
            decode_still,
            get_status_longs,
            get_error,
            set_rate,
            set_volume,
            set_muted,
            seek_to,
            restart,
            take_frame,
            pause_for_background,
            close,
        };
        if let Err(unused) = MEDIA_CLASS.set(cache) {
            jni_delete_global_ref(env, unused.cls);
            jni_delete_global_ref(env, unused.string_cls);
        }
    }
}

/// Installs this JNI media player factory into `rune-media-av`.
pub(super) fn install() {
    install_android_player_factory(Arc::new(JniMediaFactory));
    session::install();
}

unsafe extern "system" fn native_on_event(_env: *mut JNIEnv, _cls: jclass, wake_handle: jlong) {
    jni_guard((), || {
        let Ok(id) = u64::try_from(wake_handle) else { return };
        let wake = {
            let map = wake_registry().lock().unwrap_or_else(|e| e.into_inner());
            map.get(&id).cloned()
        };
        if let Some(cb) = wake {
            cb();
        }
    });
}

unsafe extern "system" fn native_stream_size(
    _env: *mut JNIEnv,
    _cls: jclass,
    stream_handle: jlong,
) -> jlong {
    jni_guard(-1, || {
        let Ok(id) = u64::try_from(stream_handle) else { return -1 };
        let entry = {
            let map = stream_registry().lock().unwrap_or_else(|e| e.into_inner());
            map.get(&id).cloned()
        };
        let Some(entry) = entry else { return -1 };
        jlong::try_from(entry.stream.len()).unwrap_or(jlong::MAX)
    })
}

#[allow(clippy::too_many_arguments)]
unsafe extern "system" fn native_stream_read(
    env: *mut JNIEnv,
    _cls: jclass,
    stream_handle: jlong,
    position: jlong,
    buffer: jbyteArray,
    offset: jint,
    size: jint,
    epoch: jlong,
) -> jint {
    jni_guard(-1, || {
        if buffer.is_null() || position < 0 || offset < 0 || size < 0 {
            return -1;
        }
        if size == 0 {
            return 0;
        }
        let Ok(id) = u64::try_from(stream_handle) else { return -1 };
        let read_epoch = u64::try_from(epoch).unwrap_or(0);
        let entry = {
            let map = stream_registry().lock().unwrap_or_else(|e| e.into_inner());
            map.get(&id).cloned()
        };
        let Some(entry) = entry else { return -1 };

        // SAFETY: `env` and `buffer` are valid JNI handles for the `byte[]` argument.
        let arr_len = unsafe {
            let Some(get_len) = (**env).GetArrayLength else { return -1 };
            let len = get_len(env, buffer);
            if jni_clear_exception(env) || len < 0 {
                return -1;
            }
            len
        };
        let Some(avail) = arr_len.checked_sub(offset) else { return -1 };
        if avail <= 0 {
            return -1;
        }
        let (read_id, token) = {
            let mut slot = entry.read.lock().unwrap_or_else(|e| e.into_inner());
            if slot.closed || read_epoch < slot.cancel_epoch {
                return STREAM_READ_INTERRUPTED;
            }
            let read_id = slot.next_read_id;
            slot.next_read_id = read_id.wrapping_add(1);
            let token = ReadCancel::new();
            slot.active.push(ActiveRead { id: read_id, epoch: read_epoch, token: token.clone() });
            (read_id, token)
        };
        let _guard = ActiveReadGuard { entry: &entry, read_id };

        let want = (size.min(avail) as usize).min(MAX_STREAM_READ_BYTES);
        let mut scratch = vec![0u8; want];
        let mut spurious = 0usize;
        let read = loop {
            match entry.stream.read_at_cancellable(position as u64, &mut scratch, &token) {
                Ok(0) => {
                    if token.is_cancelled() {
                        return STREAM_READ_INTERRUPTED;
                    }
                    return -1;
                }
                Ok(n) => break n,
                Err(err) if err.kind() == std::io::ErrorKind::Interrupted => {
                    if token.is_cancelled() {
                        return STREAM_READ_INTERRUPTED;
                    }
                    spurious += 1;
                    if spurious >= MAX_SPURIOUS_INTERRUPTS {
                        return -1;
                    }
                }
                Err(_) => return -1,
            }
        };
        if token.is_cancelled() {
            return STREAM_READ_INTERRUPTED;
        }
        let Ok(n_jsize) = jsize::try_from(read) else { return -1 };
        // SAFETY: `env` and `buffer` are valid; `offset + n_jsize <= arr_len` and `scratch` holds
        // at least `read` initialized bytes.
        unsafe {
            let Some(set_region) = (**env).SetByteArrayRegion else { return -1 };
            set_region(env, buffer, offset, n_jsize, scratch.as_ptr().cast::<jbyte>());
            if jni_clear_exception(env) {
                return -1;
            }
        }
        n_jsize
    })
}

unsafe extern "system" fn native_stream_cancel(
    _env: *mut JNIEnv,
    _cls: jclass,
    stream_handle: jlong,
    epoch: jlong,
) {
    jni_guard((), || {
        if let (Ok(id), Ok(cancel_epoch)) = (u64::try_from(stream_handle), u64::try_from(epoch)) {
            cancel_stream_reads(id, cancel_epoch);
        }
    });
}

unsafe extern "system" fn native_stream_close(_env: *mut JNIEnv, _cls: jclass, stream_handle: jlong) {
    jni_guard((), || {
        if let Ok(id) = u64::try_from(stream_handle) {
            unregister_stream(id);
        }
    });
}

struct JniMediaFactory;

impl AndroidPlayerFactory for JniMediaFactory {
    fn open(&self, spec: AndroidOpenSpec) -> Result<Box<dyn AndroidPlayerSession>, String> {
        let cache = MEDIA_CLASS
            .get()
            .ok_or_else(|| "dev.rune.RuneMediaPlayer JNI class is unavailable".to_owned())?;
        let wake_id = register_wake(spec.wake);
        let (source_kind, source_str, stream_id) = prepare_source_spec(&spec.source);

        let result = with_jni_env(|env| -> Result<jobject, String> {
            // SAFETY: `env` is attached and `cache` holds live process-wide class/method handles.
            unsafe {
                let src_jstr = to_jstring_ref(env, &source_str)
                    .ok_or_else(|| "failed to allocate JNI media source string".to_owned())?;
                let keys_arr = to_string_array(env, cache.string_cls, &spec.headers, true)?;
                let vals_arr = to_string_array(env, cache.string_cls, &spec.headers, false)?;
                let args = [
                    jvalue { i: source_kind },
                    jvalue { l: src_jstr.obj() },
                    jvalue { l: keys_arr.obj() },
                    jvalue { l: vals_arr.obj() },
                    jvalue { j: stream_id as jlong },
                    jvalue { z: if spec.video_enabled { JNI_TRUE } else { JNI_FALSE } },
                    jvalue { z: if spec.muted { JNI_TRUE } else { JNI_FALSE } },
                    jvalue { f: spec.volume },
                    jvalue { j: wake_id as jlong },
                ];
                let call = (**env)
                    .CallStaticObjectMethodA
                    .ok_or_else(|| "JNI CallStaticObjectMethodA unavailable".to_owned())?;
                let local_obj = LocalRef::adopt(env, call(env, cache.cls, cache.open, args.as_ptr()));
                if let Some(err) = take_exception_message(env) {
                    return Err(err);
                }
                if local_obj.obj().is_null() {
                    return Err("RuneMediaPlayer.open returned null".into());
                }
                let new_global = (**env)
                    .NewGlobalRef
                    .ok_or_else(|| "JNI NewGlobalRef unavailable".to_owned())?;
                let global = new_global(env, local_obj.obj());
                if jni_clear_exception(env) || global.is_null() {
                    return Err("failed to create JNI global ref for RuneMediaPlayer".into());
                }
                Ok(global)
            }
        })
        .unwrap_or_else(|| Err("Android JVM is not initialized".to_owned()));

        match result {
            Ok(global) => Ok(Box::new(JniPlayerSession {
                obj: global,
                wake_id,
                stream_id,
                closed: AtomicBool::new(false),
            })),
            Err(err) => {
                unregister_wake(wake_id);
                unregister_stream(stream_id);
                Err(err)
            }
        }
    }

    fn probe_metadata(
        &self,
        spec: &AndroidSourceSpec,
        headers: &[(String, String)],
        video_enabled: bool,
    ) -> Result<AndroidSessionStatus, String> {
        let cache = MEDIA_CLASS
            .get()
            .ok_or_else(|| "dev.rune.RuneMediaPlayer JNI class is unavailable".to_owned())?;
        let (source_kind, source_str, stream_id) = prepare_source_spec(spec);

        let result = with_jni_env(|env| -> Result<AndroidSessionStatus, String> {
            // SAFETY: `env` is attached and `cache` holds live process-wide class/method handles.
            unsafe {
                let src_jstr = to_jstring_ref(env, &source_str)
                    .ok_or_else(|| "failed to allocate JNI media source string".to_owned())?;
                let keys_arr = to_string_array(env, cache.string_cls, headers, true)?;
                let vals_arr = to_string_array(env, cache.string_cls, headers, false)?;
                let args = [
                    jvalue { i: source_kind },
                    jvalue { l: src_jstr.obj() },
                    jvalue { l: keys_arr.obj() },
                    jvalue { l: vals_arr.obj() },
                    jvalue { j: stream_id as jlong },
                    jvalue { z: if video_enabled { JNI_TRUE } else { JNI_FALSE } },
                ];
                let call = (**env)
                    .CallStaticObjectMethodA
                    .ok_or_else(|| "JNI CallStaticObjectMethodA unavailable".to_owned())?;
                let longs = LocalRef::adopt(env, call(env, cache.cls, cache.probe_metadata, args.as_ptr()));
                if let Some(err) = take_exception_message(env) {
                    return Err(err);
                }
                parse_status_longs(env, longs.obj(), None)
                    .ok_or_else(|| "RuneMediaPlayer.probeMetadata returned invalid data".to_owned())
            }
        })
        .unwrap_or_else(|| Err("Android JVM is not initialized".to_owned()));

        unregister_stream(stream_id);
        result
    }

    fn decode_still(
        &self,
        spec: &AndroidSourceSpec,
        headers: &[(String, String)],
        at_us: i64,
    ) -> Result<AndroidDecodedFrame, String> {
        let cache = MEDIA_CLASS
            .get()
            .ok_or_else(|| "dev.rune.RuneMediaPlayer JNI class is unavailable".to_owned())?;
        let (source_kind, source_str, stream_id) = prepare_source_spec(spec);

        let result = with_jni_env(|env| -> Result<AndroidDecodedFrame, String> {
            // SAFETY: `env` is attached and `cache` holds live process-wide class/method handles.
            unsafe {
                let src_jstr = to_jstring_ref(env, &source_str)
                    .ok_or_else(|| "failed to allocate JNI media source string".to_owned())?;
                let keys_arr = to_string_array(env, cache.string_cls, headers, true)?;
                let vals_arr = to_string_array(env, cache.string_cls, headers, false)?;
                let args = [
                    jvalue { i: source_kind },
                    jvalue { l: src_jstr.obj() },
                    jvalue { l: keys_arr.obj() },
                    jvalue { l: vals_arr.obj() },
                    jvalue { j: stream_id as jlong },
                    jvalue { j: at_us },
                ];
                let call = (**env)
                    .CallStaticObjectMethodA
                    .ok_or_else(|| "JNI CallStaticObjectMethodA unavailable".to_owned())?;
                let arr = LocalRef::adopt(env, call(env, cache.cls, cache.decode_still, args.as_ptr()));
                if let Some(err) = take_exception_message(env) {
                    return Err(err);
                }
                parse_frame_packet(env, arr.obj())
                    .ok_or_else(|| "RuneMediaPlayer.decodeStill returned no frame".to_owned())
            }
        })
        .unwrap_or_else(|| Err("Android JVM is not initialized".to_owned()));

        unregister_stream(stream_id);
        result
    }
}

struct JniPlayerSession {
    obj: jobject,
    wake_id: u64,
    stream_id: u64,
    closed: AtomicBool,
}

// SAFETY: `obj` is a JNI global ref accessed only through thread-attached `JNIEnv*` handles and
// deleted only once in `Drop` after `close()` stops the Kotlin worker.
unsafe impl Send for JniPlayerSession {}
// SAFETY: Kotlin `RuneMediaPlayer` synchronizes all mutable state internally.
unsafe impl Sync for JniPlayerSession {}

impl JniPlayerSession {
    fn call_void(&self, method_select: impl FnOnce(&MediaClassCache) -> jmethodID, args: &[jvalue]) {
        if self.closed.load(Ordering::Acquire) {
            return;
        }
        let Some(cache) = MEDIA_CLASS.get() else { return };
        let method = method_select(cache);
        with_jni_env(|env| {
            // SAFETY: `env` is attached, `self.obj` is a live global ref until `Drop`, and `method`
            // matches `args`.
            unsafe {
                if let Some(call) = (**env).CallVoidMethodA {
                    let arg_ptr = if args.is_empty() { ptr::null() } else { args.as_ptr() };
                    call(env, self.obj, method, arg_ptr);
                    jni_clear_exception(env);
                }
            }
        });
    }
}

impl AndroidPlayerSession for JniPlayerSession {
    fn status(&self) -> AndroidSessionStatus {
        if self.closed.load(Ordering::Acquire) {
            return AndroidSessionStatus::default();
        }
        let Some(cache) = MEDIA_CLASS.get() else {
            return AndroidSessionStatus::default();
        };
        with_jni_env(|env| {
            // SAFETY: `env` is attached and `self.obj` is a live global ref until `Drop`.
            unsafe {
                let Some(call) = (**env).CallObjectMethodA else {
                    return AndroidSessionStatus::default();
                };
                let longs = LocalRef::adopt(env, call(env, self.obj, cache.get_status_longs, ptr::null()));
                if jni_clear_exception(env) || longs.obj().is_null() {
                    return AndroidSessionStatus::default();
                }
                let mut parsed = parse_status_longs(env, longs.obj(), None).unwrap_or_default();
                if parsed.error.is_some() {
                    let err_obj = LocalRef::adopt(env, call(env, self.obj, cache.get_error, ptr::null()));
                    if !jni_clear_exception(env) && !err_obj.obj().is_null() {
                        parsed.error = from_jstring(env, err_obj.obj());
                    }
                }
                parsed
            }
        })
        .unwrap_or_default()
    }

    fn set_rate(&self, rate: f32) {
        self.call_void(|c| c.set_rate, &[jvalue { f: rate }]);
    }

    fn set_volume(&self, volume: f32) {
        self.call_void(|c| c.set_volume, &[jvalue { f: volume }]);
    }

    fn set_muted(&self, muted: bool) {
        self.call_void(|c| c.set_muted, &[jvalue { z: if muted { JNI_TRUE } else { JNI_FALSE } }]);
    }

    fn seek_to(&self, position_us: i64, exact: bool) {
        self.call_void(
            |c| c.seek_to,
            &[jvalue { j: position_us }, jvalue { z: if exact { JNI_TRUE } else { JNI_FALSE } }],
        );
    }

    fn restart(&self, rate: f32) {
        self.call_void(|c| c.restart, &[jvalue { f: rate }]);
    }

    fn take_frame(&self) -> Option<AndroidDecodedFrame> {
        if self.closed.load(Ordering::Acquire) {
            return None;
        }
        let cache = MEDIA_CLASS.get()?;
        with_jni_env(|env| {
            // SAFETY: `env` is attached and `self.obj` is a live global ref until `Drop`.
            unsafe {
                let call = (**env).CallObjectMethodA?;
                let arr = LocalRef::adopt(env, call(env, self.obj, cache.take_frame, ptr::null()));
                if jni_clear_exception(env) || arr.obj().is_null() {
                    return None;
                }
                parse_frame_packet(env, arr.obj())
            }
        })
        .flatten()
    }

    fn pause_for_background(&self) {
        self.call_void(|c| c.pause_for_background, &[]);
    }

    fn close(&self) {
        if self.closed.swap(true, Ordering::AcqRel) {
            return;
        }
        unregister_wake(self.wake_id);
        unregister_stream(self.stream_id);
        if let Some(cache) = MEDIA_CLASS.get() {
            with_jni_env(|env| {
                // SAFETY: `env` is attached and `self.obj` is still live until `Drop`.
                unsafe {
                    if let Some(call) = (**env).CallVoidMethodA {
                        call(env, self.obj, cache.close, ptr::null());
                        jni_clear_exception(env);
                    }
                }
            });
        }
    }
}

impl Drop for JniPlayerSession {
    fn drop(&mut self) {
        self.close();
        let obj = self.obj;
        self.obj = ptr::null_mut();
        with_jni_env(|env| {
            // SAFETY: `env` is attached and `obj` was allocated via `NewGlobalRef`.
            unsafe { jni_delete_global_ref(env, obj) };
        });
    }
}