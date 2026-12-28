//! JNI bridge between `rune-media-av`'s Android `MediaSession` backend and
//! `dev.rune.RuneMediaSession`.

#![allow(unsafe_code)]

use std::collections::HashMap;
use std::ffi::c_void;
use std::ptr;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};

use rune_core::android_ffi::{
    JNI_FALSE, JNI_TRUE, JNIEnv, jbyte, jclass, jint, jlong, jmethodID, jobject, jsize, jvalue,
};
use rune_media_av::session::android_bridge::{
    AndroidMediaSessionFactory, AndroidMediaSessionHandle, install_android_media_session_factory,
};
use rune_media_av::{
    MediaArtwork, MediaCommand, MediaCustomAction, MediaPlayback, MediaPlaybackState, NowPlaying,
};

use super::super::bridge::{
    self, LocalRef, jni_clear_exception, jni_delete_global_ref, jni_guard, jni_method, method_id,
    to_jstring_ref, with_jni_env,
};
use super::static_method_id;

const MAX_ARTWORK_BYTES: usize = 16 * 1024 * 1024;

const STATE_STOPPED: jint = 0;
const STATE_PLAYING: jint = 1;
const STATE_PAUSED: jint = 2;
const STATE_BUFFERING: jint = 3;

const CMD_PLAY: jint = 0;
const CMD_PAUSE: jint = 1;
const CMD_TOGGLE: jint = 2;
const CMD_STOP: jint = 3;
const CMD_NEXT: jint = 4;
const CMD_PREVIOUS: jint = 5;
const CMD_SEEK_TO: jint = 6;
const CMD_SKIP_FORWARD: jint = 7;
const CMD_SKIP_BACKWARD: jint = 8;
const CMD_CUSTOM: jint = 9;

type CommandCallback = Arc<dyn Fn(MediaCommand) + Send + Sync>;

static NEXT_HANDLE: AtomicU64 = AtomicU64::new(1);
static CALLBACKS: OnceLock<Mutex<HashMap<u64, CommandCallback>>> = OnceLock::new();
static SESSION_CLASS: OnceLock<SessionClassCache> = OnceLock::new();

struct SessionClassCache {
    cls: jclass,
    open: jmethodID,
    update_metadata: jmethodID,
    update_playback: jmethodID,
    update_custom_actions: jmethodID,
    update_reserved_slots: jmethodID,
    close: jmethodID,
}

// SAFETY: `cls` is a process-lifetime JNI global reference and `jmethodID`s are immutable.
unsafe impl Send for SessionClassCache {}
// SAFETY: All fields are read-only after initialization in `OnceLock`.
unsafe impl Sync for SessionClassCache {}

fn callbacks() -> &'static Mutex<HashMap<u64, CommandCallback>> {
    CALLBACKS.get_or_init(|| Mutex::new(HashMap::new()))
}

fn register_callback(cb: CommandCallback) -> u64 {
    let id = NEXT_HANDLE.fetch_add(1, Ordering::Relaxed);
    callbacks().lock().unwrap_or_else(|e| e.into_inner()).insert(id, cb);
    id
}

fn unregister_callback(id: u64) {
    if id != 0 {
        callbacks().lock().unwrap_or_else(|e| e.into_inner()).remove(&id);
    }
}

/// Registers `dev.rune.RuneMediaSession`'s native callback and caches its class and method IDs.
/// Missing class is handled non-fatally so custom hosts that omit `RuneMediaSession` still boot.
///
/// # Safety
/// `env` must be a valid `JNIEnv*` on the thread running `JNI_OnLoad`.
pub(super) unsafe fn register_media_session_natives(env: *mut JNIEnv) {
    let methods = [jni_method(
        c"nativeOnCommand",
        c"(JIJ)V",
        native_on_command as *const () as *mut c_void,
    )];
    // SAFETY: `env` is valid and descriptor matches `RuneMediaSession.kt`.
    if !unsafe { bridge::register_natives(env, c"dev/rune/RuneMediaSession", &methods) } {
        return;
    }
    // SAFETY: `env` is valid on the `JNI_OnLoad` thread where app classes resolve via `FindClass`.
    unsafe {
        let Some(find_class) = (**env).FindClass else { return };
        let Some(new_global) = (**env).NewGlobalRef else { return };
        let local_cls =
            LocalRef::adopt(env, find_class(env, c"dev/rune/RuneMediaSession".as_ptr()));
        if jni_clear_exception(env) || local_cls.obj().is_null() {
            return;
        }
        let cls = local_cls.obj();
        let open = static_method_id(
            env,
            cls,
            c"open",
            c"(Landroid/content/Context;Ljava/lang/String;J)Ldev/rune/RuneMediaSession;",
        );
        let update_metadata = method_id(
            env,
            cls,
            c"updateMetadata",
            c"(ZLjava/lang/String;Ljava/lang/String;Ljava/lang/String;Ljava/lang/String;JILjava/lang/String;[B)V",
        );
        let update_playback = method_id(env, cls, c"updatePlayback", c"(IJFI)V");
        let update_custom_actions = method_id(
            env,
            cls,
            c"updateCustomActions",
            c"([I[Ljava/lang/String;[Ljava/lang/String;[I)V",
        );
        let update_reserved_slots = method_id(env, cls, c"updateReservedSlots", c"(ZZ)V");
        let close = method_id(env, cls, c"close", c"()V");
        if open.is_null()
            || update_metadata.is_null()
            || update_playback.is_null()
            || update_custom_actions.is_null()
            || update_reserved_slots.is_null()
            || close.is_null()
        {
            return;
        }
        let global_cls = new_global(env, cls);
        if jni_clear_exception(env) || global_cls.is_null() {
            return;
        }
        let cache = SessionClassCache {
            cls: global_cls,
            open,
            update_metadata,
            update_playback,
            update_custom_actions,
            update_reserved_slots,
            close,
        };
        if let Err(unused) = SESSION_CLASS.set(cache) {
            jni_delete_global_ref(env, unused.cls);
        }
    }
}

/// Installs the JNI `MediaSession` factory into `rune-media-av`.
pub(super) fn install() {
    install_android_media_session_factory(Arc::new(JniSessionFactory));
}

unsafe extern "system" fn native_on_command(
    _env: *mut JNIEnv,
    _cls: jclass,
    handle: jlong,
    command_code: jint,
    value_ms: jlong,
) {
    jni_guard((), || {
        let Ok(id) = u64::try_from(handle) else { return };
        let cmd = match command_code {
            CMD_PLAY => MediaCommand::Play,
            CMD_PAUSE => MediaCommand::Pause,
            CMD_TOGGLE => MediaCommand::TogglePlayPause,
            CMD_STOP => MediaCommand::Stop,
            CMD_NEXT => MediaCommand::NextTrack,
            CMD_PREVIOUS => MediaCommand::PreviousTrack,
            CMD_SEEK_TO if value_ms >= 0 => MediaCommand::SeekTo((value_ms as f64) / 1000.0),
            CMD_SKIP_FORWARD => MediaCommand::SkipForward(None),
            CMD_SKIP_BACKWARD => MediaCommand::SkipBackward(None),
            CMD_CUSTOM => {
                let Ok(custom_id) = u32::try_from(value_ms) else { return };
                MediaCommand::Custom(custom_id)
            }
            _ => return,
        };
        let cb = callbacks().lock().unwrap_or_else(|e| e.into_inner()).get(&id).cloned();
        if let Some(cb) = cb {
            cb(cmd);
        }
    });
}

struct JniSessionFactory;

impl AndroidMediaSessionFactory for JniSessionFactory {
    fn open(
        &self,
        tag: &str,
        on_command: CommandCallback,
    ) -> Result<Box<dyn AndroidMediaSessionHandle>, String> {
        let cache = SESSION_CLASS
            .get()
            .ok_or_else(|| "dev.rune.RuneMediaSession JNI class is unavailable".to_owned())?;
        let app_ctx = bridge::application_context()
            .ok_or_else(|| "Android Application Context is not yet available".to_owned())?;
        let cb_id = register_callback(on_command);

        let opened = with_jni_env(|env| -> Result<jobject, String> {
            // SAFETY: `env` is attached, `cache` holds process-lifetime handles, and `app_ctx` is
            // a process-lifetime JNI global reference to the `Application` `Context`.
            unsafe {
                let tag_str = to_jstring_ref(env, tag)
                    .ok_or_else(|| "failed to allocate JNI session tag".to_owned())?;
                let args = [
                    jvalue { l: app_ctx.as_ptr().cast() },
                    jvalue { l: tag_str.obj() },
                    jvalue { j: cb_id as jlong },
                ];
                let call = (**env)
                    .CallStaticObjectMethodA
                    .ok_or_else(|| "JNI CallStaticObjectMethodA unavailable".to_owned())?;
                let local = LocalRef::adopt(env, call(env, cache.cls, cache.open, args.as_ptr()));
                if jni_clear_exception(env) || local.obj().is_null() {
                    return Err("RuneMediaSession.open failed".to_owned());
                }
                let new_global = (**env)
                    .NewGlobalRef
                    .ok_or_else(|| "JNI NewGlobalRef unavailable".to_owned())?;
                let global = new_global(env, local.obj());
                if jni_clear_exception(env) || global.is_null() {
                    return Err("failed to retain RuneMediaSession global ref".to_owned());
                }
                Ok(global)
            }
        })
        .unwrap_or_else(|| Err("failed to attach JNIEnv".to_owned()));

        match opened {
            Ok(obj) => Ok(Box::new(JniSessionHandle { obj, cb_id })),
            Err(err) => {
                unregister_callback(cb_id);
                Err(err)
            }
        }
    }
}

struct JniSessionHandle {
    obj: jobject,
    cb_id: u64,
}

// SAFETY: `obj` is a JNI global reference valid across attached threads and `RuneMediaSession`
// synchronizes its internal state on the JVM side.
unsafe impl Send for JniSessionHandle {}
// SAFETY: `obj` is never mutated after construction; it is deleted only in `Drop`.
unsafe impl Sync for JniSessionHandle {}

impl AndroidMediaSessionHandle for JniSessionHandle {
    fn update_metadata(&self, metadata: Option<&NowPlaying>) {
        let Some(cache) = SESSION_CLASS.get() else { return };
        let _ok = with_jni_env(|env| {
            // SAFETY: `env` is attached and `self.obj` is a live `RuneMediaSession` global ref.
            unsafe {
                let Some(call) = (**env).CallVoidMethodA else { return };
                let Some(meta) = metadata else {
                    let args = [
                        jvalue { z: JNI_FALSE },
                        jvalue { l: ptr::null_mut() },
                        jvalue { l: ptr::null_mut() },
                        jvalue { l: ptr::null_mut() },
                        jvalue { l: ptr::null_mut() },
                        jvalue { j: -1 },
                        jvalue { i: 0 },
                        jvalue { l: ptr::null_mut() },
                        jvalue { l: ptr::null_mut() },
                    ];
                    call(env, self.obj, cache.update_metadata, args.as_ptr());
                    jni_clear_exception(env);
                    return;
                };
                let title = meta.title.as_deref().and_then(|s| to_jstring_ref(env, s));
                let artist = meta.artist.as_deref().and_then(|s| to_jstring_ref(env, s));
                let album = meta.album.as_deref().and_then(|s| to_jstring_ref(env, s));
                let album_artist =
                    meta.album_artist.as_deref().and_then(|s| to_jstring_ref(env, s));
                let duration_ms = meta.duration.map_or(-1, secs_to_ms);
                let track_num =
                    meta.track_number.and_then(|n| jint::try_from(n).ok()).unwrap_or(0);
                let mut art_uri: Option<LocalRef> = None;
                let mut art_bytes: Option<LocalRef> = None;
                match &meta.artwork {
                    Some(MediaArtwork::Url { url, .. }) if !url.is_empty() => {
                        art_uri = to_jstring_ref(env, url);
                    }
                    Some(MediaArtwork::Bytes { data, .. })
                        if !data.is_empty() && data.len() <= MAX_ARTWORK_BYTES =>
                    {
                        art_bytes = to_byte_array(env, data);
                    }
                    _ => {}
                }
                let args = [
                    jvalue { z: JNI_TRUE },
                    jvalue { l: title.as_ref().map_or(ptr::null_mut(), LocalRef::obj) },
                    jvalue { l: artist.as_ref().map_or(ptr::null_mut(), LocalRef::obj) },
                    jvalue { l: album.as_ref().map_or(ptr::null_mut(), LocalRef::obj) },
                    jvalue { l: album_artist.as_ref().map_or(ptr::null_mut(), LocalRef::obj) },
                    jvalue { j: duration_ms },
                    jvalue { i: track_num },
                    jvalue { l: art_uri.as_ref().map_or(ptr::null_mut(), LocalRef::obj) },
                    jvalue { l: art_bytes.as_ref().map_or(ptr::null_mut(), LocalRef::obj) },
                ];
                call(env, self.obj, cache.update_metadata, args.as_ptr());
                jni_clear_exception(env);
            }
        });
    }

    fn update_playback(&self, playback: MediaPlayback, actions_mask: u16) {
        let Some(cache) = SESSION_CLASS.get() else { return };
        let state_code = match playback.state {
            MediaPlaybackState::Playing => STATE_PLAYING,
            MediaPlaybackState::Paused => STATE_PAUSED,
            MediaPlaybackState::Buffering => STATE_BUFFERING,
            MediaPlaybackState::Stopped | _ => STATE_STOPPED,
        };
        let pos_ms = secs_to_ms(playback.position);
        let speed = playback.effective_rate() as f32;
        let _ok = with_jni_env(|env| {
            // SAFETY: `env` is attached and `self.obj` is a live `RuneMediaSession` global ref.
            unsafe {
                let Some(call) = (**env).CallVoidMethodA else { return };
                let args = [
                    jvalue { i: state_code },
                    jvalue { j: pos_ms },
                    jvalue { f: speed },
                    jvalue { i: jint::from(actions_mask) },
                ];
                call(env, self.obj, cache.update_playback, args.as_ptr());
                jni_clear_exception(env);
            }
        });
    }

    fn update_custom_actions(&self, actions: &[MediaCustomAction]) {
        let Some(cache) = SESSION_CLASS.get() else { return };
        let ids: Vec<jint> = actions.iter().map(|a| a.id as jint).collect();
        let icon_res: Vec<jint> = actions.iter().map(|a| a.android_icon_res as jint).collect();
        let _ok = with_jni_env(|env| {
            // SAFETY: `env` is attached and `self.obj` is a live `RuneMediaSession` global ref.
            unsafe {
                let Some(call) = (**env).CallVoidMethodA else { return };
                let Some(ids_arr) = to_int_array(env, &ids) else { return };
                let Some(labels_arr) = to_jstring_array(env, actions, |a| &a.label) else { return };
                let Some(icons_arr) = to_jstring_array(env, actions, |a| &a.icon) else { return };
                let Some(res_arr) = to_int_array(env, &icon_res) else { return };
                let args = [
                    jvalue { l: ids_arr.obj() },
                    jvalue { l: labels_arr.obj() },
                    jvalue { l: icons_arr.obj() },
                    jvalue { l: res_arr.obj() },
                ];
                call(env, self.obj, cache.update_custom_actions, args.as_ptr());
                jni_clear_exception(env);
            }
        });
    }

    fn update_reserved_slots(&self, reserve_previous: bool, reserve_next: bool) {
        let Some(cache) = SESSION_CLASS.get() else { return };
        let _ok = with_jni_env(|env| {
            // SAFETY: `env` is attached and `self.obj` is a live `RuneMediaSession` global ref.
            unsafe {
                let Some(call) = (**env).CallVoidMethodA else { return };
                let args = [
                    jvalue { z: if reserve_previous { JNI_TRUE } else { JNI_FALSE } },
                    jvalue { z: if reserve_next { JNI_TRUE } else { JNI_FALSE } },
                ];
                call(env, self.obj, cache.update_reserved_slots, args.as_ptr());
                jni_clear_exception(env);
            }
        });
    }
}

impl Drop for JniSessionHandle {
    fn drop(&mut self) {
        unregister_callback(self.cb_id);
        let _ok = with_jni_env(|env| {
            // SAFETY: `env` is attached and `self.obj` is a live `RuneMediaSession` global ref
            // owned exclusively by `self`.
            unsafe {
                if let Some(cache) = SESSION_CLASS.get()
                    && let Some(call) = (**env).CallVoidMethodA
                {
                    call(env, self.obj, cache.close, ptr::null());
                    jni_clear_exception(env);
                }
                jni_delete_global_ref(env, self.obj);
            }
        });
    }
}

/// # Safety
/// `env` must be a valid attached `JNIEnv*`.
unsafe fn to_byte_array(env: *mut JNIEnv, bytes: &[u8]) -> Option<LocalRef> {
    let len = jsize::try_from(bytes.len()).ok()?;
    // SAFETY: `env` is attached and `bytes` has `len` initialized bytes.
    unsafe {
        let new_arr = (**env).NewByteArray?;
        let set_region = (**env).SetByteArrayRegion?;
        let arr = LocalRef::adopt(env, new_arr(env, len));
        if jni_clear_exception(env) || arr.obj().is_null() {
            return None;
        }
        set_region(env, arr.obj(), 0, len, bytes.as_ptr().cast::<jbyte>());
        if jni_clear_exception(env) {
            return None;
        }
        Some(arr)
    }
}

/// # Safety
/// `env` must be a valid attached `JNIEnv*`.
unsafe fn to_int_array(env: *mut JNIEnv, values: &[jint]) -> Option<LocalRef> {
    let len = jsize::try_from(values.len()).ok()?;
    // SAFETY: `env` is attached and `values` has `len` initialized `jint` elements.
    unsafe {
        let new_arr = (**env).NewIntArray?;
        let set_region = (**env).SetIntArrayRegion?;
        let arr = LocalRef::adopt(env, new_arr(env, len));
        if jni_clear_exception(env) || arr.obj().is_null() {
            return None;
        }
        if len > 0 {
            set_region(env, arr.obj(), 0, len, values.as_ptr());
            if jni_clear_exception(env) {
                return None;
            }
        }
        Some(arr)
    }
}

/// # Safety
/// `env` must be a valid attached `JNIEnv*`.
unsafe fn to_jstring_array(
    env: *mut JNIEnv,
    actions: &[MediaCustomAction],
    field: impl Fn(&MediaCustomAction) -> &str,
) -> Option<LocalRef> {
    let len = jsize::try_from(actions.len()).ok()?;
    // SAFETY: `env` is attached; `java/lang/String` is a bootstrap class and every allocated
    // reference is owned by `LocalRef`.
    unsafe {
        let find_class = (**env).FindClass?;
        let new_array = (**env).NewObjectArray?;
        let set_elem = (**env).SetObjectArrayElement?;
        let str_cls = LocalRef::adopt(env, find_class(env, c"java/lang/String".as_ptr()));
        if jni_clear_exception(env) || str_cls.obj().is_null() {
            return None;
        }
        let arr = LocalRef::adopt(env, new_array(env, len, str_cls.obj(), ptr::null_mut()));
        if jni_clear_exception(env) || arr.obj().is_null() {
            return None;
        }
        for (idx, action) in actions.iter().enumerate() {
            let jstr = to_jstring_ref(env, field(action))?;
            set_elem(env, arr.obj(), idx as jsize, jstr.obj());
            if jni_clear_exception(env) {
                return None;
            }
        }
        Some(arr)
    }
}

fn secs_to_ms(secs: f64) -> jlong {
    if !secs.is_finite() || secs <= 0.0 {
        return 0;
    }
    let ms = secs * 1000.0;
    if ms >= jlong::MAX as f64 { jlong::MAX } else { ms.round() as jlong }
}
