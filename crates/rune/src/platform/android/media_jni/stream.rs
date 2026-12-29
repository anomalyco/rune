//! Monotonic handle registry and JNI callbacks for `MediaStream`-backed Android `MediaDataSource`
//! readers.

#![allow(unsafe_code)]

use std::collections::HashMap;
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex, OnceLock};

use rune_core::android_ffi::{JNIEnv, jbyte, jbyteArray, jclass, jint, jlong, jsize};
use rune_media_av::video::android_bridge::AndroidLiveStreamReader;
use rune_media_av::{MediaStream, ReadCancel};

use super::NEXT_HANDLE;
use super::super::bridge::{jni_clear_exception, jni_guard};

const MAX_STREAM_READ_BYTES: usize = 1024 * 1024;
const STREAM_READ_INTERRUPTED: jint = -2;
const STREAM_READ_CANCELLED: jint = -3;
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
    live: Option<AndroidLiveStreamReader>,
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

static STREAM_REGISTRY: OnceLock<Mutex<HashMap<u64, Arc<StreamEntry>>>> = OnceLock::new();

fn stream_registry() -> &'static Mutex<HashMap<u64, Arc<StreamEntry>>> {
    STREAM_REGISTRY.get_or_init(|| Mutex::new(HashMap::new()))
}

pub(super) fn register_stream(stream: MediaStream) -> u64 {
    let id = NEXT_HANDLE.fetch_add(1, Ordering::Relaxed);
    let live = AndroidLiveStreamReader::new(&stream);
    let entry = Arc::new(StreamEntry { stream, live, read: Mutex::new(StreamReadSlot::default()) });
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

pub(super) fn unregister_stream(id: u64) {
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

pub(super) unsafe extern "system" fn native_stream_size(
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
        if entry.live.is_some() {
            return -1;
        }
        jlong::try_from(entry.stream.len()).unwrap_or(jlong::MAX)
    })
}

#[allow(clippy::too_many_arguments)]
pub(super) unsafe extern "system" fn native_stream_read(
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
            let outcome = match &entry.live {
                Some(live) => live.read_at(position as u64, &mut scratch, &token),
                None => entry.stream.read_at_cancellable(position as u64, &mut scratch, &token),
            };
            match outcome {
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
                Err(err)
                    if entry.live.is_some() && err.kind() == std::io::ErrorKind::BrokenPipe =>
                {
                    return STREAM_READ_CANCELLED;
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

pub(super) unsafe extern "system" fn native_stream_cancel(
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

pub(super) unsafe extern "system" fn native_stream_close(
    _env: *mut JNIEnv,
    _cls: jclass,
    stream_handle: jlong,
) {
    jni_guard((), || {
        if let Ok(id) = u64::try_from(stream_handle) {
            unregister_stream(id);
        }
    });
}
