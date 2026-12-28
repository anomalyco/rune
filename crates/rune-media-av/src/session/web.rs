//! Web (`wasm32-unknown-unknown`, `web-audio`) backend wrapping `navigator.mediaSession`.
//!
//! Uses `js_sys::Reflect` so no extra `web-sys` feature flags are required and browsers without
//! `MediaSession`, `MediaMetadata`, or `setPositionState` degrade cleanly.

#![forbid(unsafe_code)]

use super::{
    ActionSet, CommandSink, MAX_ARTWORK_BYTES, MediaAction, MediaArtwork, MediaCommand,
    MediaPlayback, MediaPlaybackState, MediaSessionConfig, MediaSessionError, NowPlaying,
    SessionBackend, SkipIntervals,
};
use std::cell::RefCell;
use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use wasm_bindgen::closure::Closure;
use wasm_bindgen::{JsCast, JsValue};

static NEXT_ID: AtomicU64 = AtomicU64::new(1);

const STALLED_POSITION_RATE: f64 = 1e-6;

const WEB_ACTIONS: [&str; 8] = [
    "play",
    "pause",
    "stop",
    "nexttrack",
    "previoustrack",
    "seekto",
    "seekforward",
    "seekbackward",
];

struct WebState {
    sink: CommandSink,
    handlers: Vec<(&'static str, Closure<dyn FnMut(JsValue)>)>,
    artwork_blob_url: Option<String>,
    duration: Option<f64>,
    playback: MediaPlayback,
}

thread_local! {
    static SESSIONS: RefCell<HashMap<u64, WebState>> = RefCell::new(HashMap::new());
}

struct WebBackend {
    id: u64,
}

pub(super) fn is_supported() -> bool {
    media_session_obj().is_some()
}

pub(super) fn open(
    _config: &MediaSessionConfig,
    sink: CommandSink,
) -> Result<Box<dyn SessionBackend>, MediaSessionError> {
    if media_session_obj().is_none() {
        return Err(MediaSessionError::Unavailable(
            "navigator.mediaSession is unavailable".to_owned(),
        ));
    }
    let id = NEXT_ID.fetch_add(1, Ordering::Relaxed);
    SESSIONS.with(|map| {
        map.borrow_mut().insert(
            id,
            WebState {
                sink,
                handlers: Vec::new(),
                artwork_blob_url: None,
                duration: None,
                playback: MediaPlayback::stopped(),
            },
        );
    });
    Ok(Box::new(WebBackend { id }))
}

impl SessionBackend for WebBackend {
    fn set_actions(&self, actions: ActionSet, _intervals: SkipIntervals) {
        let Some(ms) = media_session_obj() else {
            return;
        };
        SESSIONS.with(|map| {
            let mut map = map.borrow_mut();
            let Some(state) = map.get_mut(&self.id) else {
                return;
            };
            for (name, _) in state.handlers.drain(..) {
                set_action_handler(&ms, name, &JsValue::NULL);
            }
            for &name in &WEB_ACTIONS {
                let Some(closure) = make_handler(name, actions, &state.sink) else {
                    set_action_handler(&ms, name, &JsValue::NULL);
                    continue;
                };
                set_action_handler(&ms, name, closure.as_ref());
                state.handlers.push((name, closure));
            }
        });
    }

    fn set_now_playing(&self, metadata: Option<&NowPlaying>) {
        let Some(ms) = media_session_obj() else {
            return;
        };
        SESSIONS.with(|map| {
            let mut map = map.borrow_mut();
            let Some(state) = map.get_mut(&self.id) else {
                return;
            };
            if let Some(old_url) = state.artwork_blob_url.take() {
                let _ok = web_sys::Url::revoke_object_url(&old_url);
            }
            state.duration = metadata.and_then(|m| m.duration);
            let Some(meta) = metadata else {
                let _ok = js_sys::Reflect::set(&ms, &JsValue::from_str("metadata"), &JsValue::NULL);
                clear_position_state(&ms);
                return;
            };
            let init = js_sys::Object::new();
            if let Some(title) = &meta.title {
                let _ok = js_sys::Reflect::set(&init, &JsValue::from_str("title"), &JsValue::from_str(title));
            }
            if let Some(artist) = &meta.artist {
                let _ok = js_sys::Reflect::set(&init, &JsValue::from_str("artist"), &JsValue::from_str(artist));
            }
            if let Some(album) = &meta.album {
                let _ok = js_sys::Reflect::set(&init, &JsValue::from_str("album"), &JsValue::from_str(album));
            }
            if let Some(art) = &meta.artwork
                && let Some((src, mime, owned_blob)) = resolve_artwork(art)
            {
                if owned_blob {
                    state.artwork_blob_url = Some(src.clone());
                }
                let entry = js_sys::Object::new();
                let _ok = js_sys::Reflect::set(&entry, &JsValue::from_str("src"), &JsValue::from_str(&src));
                if let Some(mime) = mime {
                    let _ok = js_sys::Reflect::set(&entry, &JsValue::from_str("type"), &JsValue::from_str(&mime));
                }
                let list = js_sys::Array::new();
                list.push(&entry);
                let _ok = js_sys::Reflect::set(&init, &JsValue::from_str("artwork"), &list);
            }
            if let Some(ctor) = media_metadata_ctor()
                && let Ok(instance) = js_sys::Reflect::construct(&ctor, &js_sys::Array::of1(&init))
            {
                let _ok = js_sys::Reflect::set(&ms, &JsValue::from_str("metadata"), &instance);
            }
            apply_position_state(&ms, state.duration, state.playback);
        });
    }

    fn set_playback(&self, playback: MediaPlayback) {
        let Some(ms) = media_session_obj() else {
            return;
        };
        SESSIONS.with(|map| {
            let mut map = map.borrow_mut();
            let Some(state) = map.get_mut(&self.id) else {
                return;
            };
            state.playback = playback;
            // Report `Buffering` as `"playing"` so browser and OS media panels keep the pause
            // button active and route play/pause media keys to `"pause"`.
            let label = match playback.state {
                MediaPlaybackState::Stopped => "none",
                MediaPlaybackState::Playing | MediaPlaybackState::Buffering => "playing",
                MediaPlaybackState::Paused => "paused",
            };
            let _ok = js_sys::Reflect::set(
                &ms,
                &JsValue::from_str("playbackState"),
                &JsValue::from_str(label),
            );
            apply_position_state(&ms, state.duration, playback);
        });
    }
}

impl Drop for WebBackend {
    fn drop(&mut self) {
        let state = SESSIONS.with(|map| map.borrow_mut().remove(&self.id));
        let Some(mut state) = state else {
            return;
        };
        if let Some(ms) = media_session_obj() {
            for (name, _) in state.handlers.drain(..) {
                set_action_handler(&ms, name, &JsValue::NULL);
            }
            let _ok = js_sys::Reflect::set(&ms, &JsValue::from_str("metadata"), &JsValue::NULL);
            let _ok = js_sys::Reflect::set(
                &ms,
                &JsValue::from_str("playbackState"),
                &JsValue::from_str("none"),
            );
            clear_position_state(&ms);
        }
        if let Some(url) = state.artwork_blob_url.take() {
            let _ok = web_sys::Url::revoke_object_url(&url);
        }
    }
}

fn media_session_obj() -> Option<JsValue> {
    let win = web_sys::window()?;
    let nav = js_sys::Reflect::get(&win, &JsValue::from_str("navigator")).ok()?;
    if nav.is_null() || nav.is_undefined() {
        return None;
    }
    let ms = js_sys::Reflect::get(&nav, &JsValue::from_str("mediaSession")).ok()?;
    (!ms.is_null() && !ms.is_undefined()).then_some(ms)
}

fn media_metadata_ctor() -> Option<js_sys::Function> {
    let win = web_sys::window()?;
    let ctor = js_sys::Reflect::get(&win, &JsValue::from_str("MediaMetadata")).ok()?;
    ctor.dyn_into::<js_sys::Function>().ok()
}

fn set_action_handler(ms: &JsValue, name: &str, handler: &JsValue) {
    let Ok(func) = js_sys::Reflect::get(ms, &JsValue::from_str("setActionHandler")) else {
        return;
    };
    let Ok(func) = func.dyn_into::<js_sys::Function>() else {
        return;
    };
    let _ok = func.call2(ms, &JsValue::from_str(name), handler);
}

fn make_handler(
    name: &'static str,
    actions: ActionSet,
    sink: &CommandSink,
) -> Option<Closure<dyn FnMut(JsValue)>> {
    let sink = sink.clone();
    match name {
        "play" => {
            let cmd = if actions.contains(MediaAction::Play) {
                MediaCommand::Play
            } else if actions.contains(MediaAction::TogglePlayPause) {
                MediaCommand::TogglePlayPause
            } else {
                return None;
            };
            Some(Closure::new(move |_| sink.push(cmd)))
        }
        "pause" => {
            let cmd = if actions.contains(MediaAction::Pause) {
                MediaCommand::Pause
            } else if actions.contains(MediaAction::TogglePlayPause) {
                MediaCommand::TogglePlayPause
            } else {
                return None;
            };
            Some(Closure::new(move |_| sink.push(cmd)))
        }
        "stop" if actions.contains(MediaAction::Stop) => {
            Some(Closure::new(move |_| sink.push(MediaCommand::Stop)))
        }
        "nexttrack" if actions.contains(MediaAction::NextTrack) => {
            Some(Closure::new(move |_| sink.push(MediaCommand::NextTrack)))
        }
        "previoustrack" if actions.contains(MediaAction::PreviousTrack) => {
            Some(Closure::new(move |_| sink.push(MediaCommand::PreviousTrack)))
        }
        "seekto" if actions.contains(MediaAction::SeekTo) => {
            Some(Closure::new(move |details: JsValue| {
                if let Some(secs) = read_f64_prop(&details, "seekTime") {
                    sink.push(MediaCommand::SeekTo(secs));
                }
            }))
        }
        "seekforward" if actions.contains(MediaAction::SkipForward) => {
            Some(Closure::new(move |details: JsValue| {
                sink.push(MediaCommand::SkipForward(read_f64_prop(&details, "seekOffset")));
            }))
        }
        "seekbackward" if actions.contains(MediaAction::SkipBackward) => {
            Some(Closure::new(move |details: JsValue| {
                sink.push(MediaCommand::SkipBackward(read_f64_prop(&details, "seekOffset")));
            }))
        }
        _ => None,
    }
}

fn read_f64_prop(obj: &JsValue, key: &str) -> Option<f64> {
    if obj.is_null() || obj.is_undefined() {
        return None;
    }
    js_sys::Reflect::get(obj, &JsValue::from_str(key)).ok()?.as_f64()
}

fn resolve_artwork(artwork: &MediaArtwork) -> Option<(String, Option<String>, bool)> {
    match artwork {
        MediaArtwork::Url { url, mime_type } if !url.is_empty() => {
            Some((url.clone(), mime_type.clone(), false))
        }
        MediaArtwork::Bytes { data, mime_type }
            if !data.is_empty() && data.len() <= MAX_ARTWORK_BYTES =>
        {
            let bytes = js_sys::Uint8Array::from(data.as_ref());
            let parts = js_sys::Array::of1(&bytes);
            let bag = web_sys::BlobPropertyBag::new();
            if !mime_type.is_empty() {
                bag.set_type(mime_type);
            }
            let blob = web_sys::Blob::new_with_u8_array_sequence_and_options(&parts, &bag).ok()?;
            let url = web_sys::Url::create_object_url_with_blob(&blob).ok()?;
            let mime = (!mime_type.is_empty()).then(|| mime_type.clone());
            Some((url, mime, true))
        }
        _ => None,
    }
}

fn apply_position_state(ms: &JsValue, duration: Option<f64>, playback: MediaPlayback) {
    if playback.state == MediaPlaybackState::Stopped {
        clear_position_state(ms);
        return;
    }
    let Some(duration) = duration.filter(|d| d.is_finite() && *d >= 0.0) else {
        return;
    };
    let Ok(func) = js_sys::Reflect::get(ms, &JsValue::from_str("setPositionState")) else {
        return;
    };
    let Ok(func) = func.dyn_into::<js_sys::Function>() else {
        return;
    };
    let pos = playback.position.clamp(0.0, duration);
    // W3C Media Session rejects `playbackRate == 0` in `setPositionState` with `TypeError`.
    // While paused the browser holds the clock regardless of rate; while playing with a zero
    // effective rate (buffering or explicit `0.0`), pass a tiny positive rate so the anchor
    // updates without throwing and the progress clock stays effectively still.
    let eff = playback.effective_rate();
    let rate = if playback.state == MediaPlaybackState::Paused {
        1.0
    } else if eff > 0.0 {
        eff
    } else {
        STALLED_POSITION_RATE
    };
    let dict = js_sys::Object::new();
    let _ok = js_sys::Reflect::set(&dict, &JsValue::from_str("duration"), &JsValue::from_f64(duration));
    let _ok = js_sys::Reflect::set(&dict, &JsValue::from_str("position"), &JsValue::from_f64(pos));
    let _ok = js_sys::Reflect::set(&dict, &JsValue::from_str("playbackRate"), &JsValue::from_f64(rate));
    let _ok = func.call1(ms, &dict);
}

fn clear_position_state(ms: &JsValue) {
    let Ok(func) = js_sys::Reflect::get(ms, &JsValue::from_str("setPositionState")) else {
        return;
    };
    let Ok(func) = func.dyn_into::<js_sys::Function>() else {
        return;
    };
    let _ok = func.call0(ms);
}
