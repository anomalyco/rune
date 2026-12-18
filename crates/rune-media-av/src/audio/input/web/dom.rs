//! Browser `AudioWorklet` DOM session for `wasm32-unknown-unknown` + `web-audio`.

use super::super::{AudioInputDevice, AudioInputError, AudioInputStream, SharedInput};
use super::{
    AckGuard, PcmConverter, RESUME_TIMEOUT_MS, ResumeState, WORKLET_PROCESSOR_JS,
    WORKLET_PROCESSOR_NAME, classify_web_input_error, dropped_output_samples,
    parse_web_input_devices,
};
use rune_core::web_promise::{JsFuture, spawn_local};
use std::cell::RefCell;
use std::rc::Rc;
use std::sync::Arc;
use wasm_bindgen::closure::Closure;
use wasm_bindgen::{JsCast, JsValue};

#[derive(Default)]
struct RetiredClosures {
    _on_message: Option<Closure<dyn FnMut(JsValue)>>,
    _on_error: Option<Closure<dyn FnMut(JsValue)>>,
    _on_track_ended: Option<Closure<dyn FnMut(JsValue)>>,
}

fn retire_later(retired: RetiredClosures) {
    if retired._on_message.is_none()
        && retired._on_error.is_none()
        && retired._on_track_ended.is_none()
    {
        return;
    }
    spawn_local(async move {
        drop(retired);
    });
}

#[derive(Default)]
struct WebInputInner {
    stopped: bool,
    stream: Option<JsValue>,
    audio_ctx: Option<JsValue>,
    source_node: Option<JsValue>,
    worklet_node: Option<JsValue>,
    mute_gain: Option<JsValue>,
    on_message: Option<Closure<dyn FnMut(JsValue)>>,
    on_error: Option<Closure<dyn FnMut(JsValue)>>,
    on_track_ended: Option<Closure<dyn FnMut(JsValue)>>,
    abort_resume: Option<js_sys::Function>,
}

impl WebInputInner {
    fn teardown(&mut self) -> RetiredClosures {
        self.stopped = true;
        if let Some(reject) = self.abort_resume.take() {
            let err = make_js_error("AbortError", "audio input stopped during startup");
            let _ = reject.call1(&JsValue::UNDEFINED, &err);
        }
        if let Some(worklet) = self.worklet_node.take() {
            if let Ok(port) = js_sys::Reflect::get(&worklet, &JsValue::from_str("port"))
                && !port.is_null()
                && !port.is_undefined()
            {
                js_sys::Reflect::set(&port, &JsValue::from_str("onmessage"), &JsValue::NULL).ok();
                call_method1(&port, "postMessage", &JsValue::from_str("stop"));
                call_method0(&port, "close");
            }
            js_sys::Reflect::set(
                &worklet,
                &JsValue::from_str("onprocessorerror"),
                &JsValue::NULL,
            )
            .ok();
            call_method0(&worklet, "disconnect");
        }
        if let Some(source) = self.source_node.take() {
            call_method0(&source, "disconnect");
        }
        if let Some(gain) = self.mute_gain.take() {
            call_method0(&gain, "disconnect");
        }
        if let Some(ctx) = self.audio_ctx.take() {
            call_method0(&ctx, "close");
        }
        if let Some(stream) = self.stream.take() {
            clear_track_ended(&stream);
            stop_tracks(&stream);
        }
        RetiredClosures {
            _on_message: self.on_message.take(),
            _on_error: self.on_error.take(),
            _on_track_ended: self.on_track_ended.take(),
        }
    }
}

pub(crate) struct PlatformHandle(Option<Rc<RefCell<WebInputInner>>>);

// SAFETY: Browser `wasm32-unknown-unknown` without `atomics` runs single-threaded on the main thread.
#[allow(unsafe_code)]
unsafe impl Send for PlatformHandle {}

impl PlatformHandle {
    fn teardown_and_retire(&mut self) {
        if let Some(inner) = self.0.take()
            && let Ok(mut guard) = inner.try_borrow_mut()
        {
            retire_later(guard.teardown());
        }
    }

    pub(crate) fn stop(mut self) {
        self.teardown_and_retire();
    }
}

impl Drop for PlatformHandle {
    fn drop(&mut self) {
        self.teardown_and_retire();
    }
}

fn js_error_name_and_message(err: &JsValue) -> (String, String) {
    let name = js_sys::Reflect::get(err, &JsValue::from_str("name"))
        .ok()
        .and_then(|v| v.as_string())
        .unwrap_or_default();
    let message = js_sys::Reflect::get(err, &JsValue::from_str("message"))
        .ok()
        .and_then(|v| v.as_string())
        .unwrap_or_default();
    (name, message)
}

fn call_method0(obj: &JsValue, name: &str) -> Option<JsValue> {
    let func = js_sys::Reflect::get(obj, &JsValue::from_str(name))
        .ok()
        .and_then(|v| v.dyn_into::<js_sys::Function>().ok())?;
    func.call0(obj).ok()
}

fn call_method1(obj: &JsValue, name: &str, arg: &JsValue) -> Option<JsValue> {
    let func = js_sys::Reflect::get(obj, &JsValue::from_str(name))
        .ok()
        .and_then(|v| v.dyn_into::<js_sys::Function>().ok())?;
    func.call1(obj, arg).ok()
}

fn call_method2(obj: &JsValue, name: &str, a0: &JsValue, a1: &JsValue) -> Option<JsValue> {
    js_sys::Reflect::get(obj, &JsValue::from_str(name))
        .ok()
        .and_then(|v| v.dyn_into::<js_sys::Function>().ok())?
        .call2(obj, a0, a1)
        .ok()
}

fn make_js_error(name: &str, message: &str) -> JsValue {
    let err = js_sys::Object::new();
    set_prop(err.as_ref(), "name", &JsValue::from_str(name));
    set_prop(err.as_ref(), "message", &JsValue::from_str(message));
    err.into()
}

fn post_worklet_ack(port: &JsValue, pcm_buf: Option<&JsValue>) {
    if let Some(buf) = pcm_buf.filter(|b| !b.is_null() && !b.is_undefined()) {
        let msg = js_sys::Object::new();
        set_prop(msg.as_ref(), "type", &JsValue::from_str("ack"));
        set_prop(msg.as_ref(), "buf", buf);
        let transfer = js_sys::Array::of1(buf);
        if call_method2(port, "postMessage", msg.as_ref(), transfer.as_ref()).is_some() {
            return;
        }
    }
    call_method1(port, "postMessage", &JsValue::from_str("ack"));
}

struct ResumeTimerGuard {
    window: web_sys::Window,
    inner: std::rc::Weak<RefCell<WebInputInner>>,
    id: Option<i32>,
    closure: Option<Closure<dyn FnMut()>>,
}

impl Drop for ResumeTimerGuard {
    fn drop(&mut self) {
        if let Some(id) = self.id.take() { self.window.clear_timeout_with_handle(id); }
        if let Some(cell) = self.inner.upgrade() && let Ok(mut g) = cell.try_borrow_mut() { g.abort_resume = None; }
        if let Some(cb) = self.closure.take() { spawn_local(async move { drop(cb); }); }
    }
}

/// Marks `promise` as handled using a single process-wide no-op JS closure (no per-call leak and
/// no `eval` / `new Function`) without altering `promise`'s own settlement for callers.
fn suppress_unhandled_rejection(promise: &js_sys::Promise) {
    thread_local! {
        static NOOP: Closure<dyn FnMut(JsValue)> = Closure::<dyn FnMut(JsValue)>::new(|_: JsValue| {});
    }
    NOOP.with(|noop| drop(promise.then2(noop, noop)));
}

async fn await_resume_with_timeout(
    window: &web_sys::Window,
    inner: &Rc<RefCell<WebInputInner>>,
    resume_promise: js_sys::Promise,
) -> Result<(), AudioInputError> {
    // Attach before checking cancellation or scheduling the timer so an early return never leaves
    // `AudioContext.resume()` as an unhandled rejection.
    suppress_unhandled_rejection(&resume_promise);
    if inner.borrow().stopped {
        return Err(AudioInputError::OpenFailed("audio input stopped during startup".into()));
    }
    let state = Rc::new(std::cell::Cell::new(ResumeState::Pending));
    let (mut timer_id, mut timeout_cb, mut schedule_failed) = (None, None, false);
    let timeout_promise = js_sys::Promise::new(&mut |_resolve, reject| {
        inner.borrow_mut().abort_resume = Some(reject.clone());
        let st = Rc::clone(&state);
        let cb = Closure::<dyn FnMut()>::new(move || {
            let mut s = st.get();
            if s.settle(ResumeState::TimedOut) {
                st.set(s);
                let err = make_js_error("TimeoutError", &format!("after {RESUME_TIMEOUT_MS} ms"));
                let _ = reject.call1(&JsValue::UNDEFINED, &err);
            }
        });
        match window.set_timeout_with_callback_and_timeout_and_arguments_0(cb.as_ref().unchecked_ref(), RESUME_TIMEOUT_MS) {
            Ok(id) => { timer_id = Some(id); timeout_cb = Some(cb); }
            Err(_) => schedule_failed = true,
        }
    });
    let guard = ResumeTimerGuard { window: window.clone(), inner: Rc::downgrade(inner), id: timer_id, closure: timeout_cb };
    if schedule_failed {
        let mut s = state.get();
        s.settle(ResumeState::ScheduleFailed);
        state.set(s);
        return Err(AudioInputError::OpenFailed("couldn't schedule AudioContext.resume timeout".into()));
    }
    let pair = js_sys::Array::of2(&resume_promise, &timeout_promise);
    let raced = JsFuture::from(js_sys::Promise::race(pair.as_ref())).await;
    drop(guard);
    match raced {
        Ok(_) => {
            let mut s = state.get();
            let next = if inner.try_borrow().is_ok_and(|g| g.stopped) { ResumeState::Cancelled } else { ResumeState::Resolved };
            s.settle(next);
            if s.needs_teardown() { Err(AudioInputError::OpenFailed("audio input stopped during startup".into())) } else { Ok(()) }
        }
        Err(e) => {
            let (name, msg) = js_error_name_and_message(&e);
            let mut s = state.get();
            s.settle(match name.as_str() { "TimeoutError" => ResumeState::TimedOut, "AbortError" => ResumeState::Cancelled, _ => ResumeState::Rejected });
            Err(classify_web_input_error(&name, &msg, "resume"))
        }
    }
}

fn get_media_devices() -> Result<(web_sys::Window, JsValue), AudioInputError> {
    let window = web_sys::window()
        .ok_or_else(|| AudioInputError::OpenFailed("browser window is unavailable".into()))?;
    let navigator = js_sys::Reflect::get(window.as_ref(), &JsValue::from_str("navigator"))
        .map_err(|_| AudioInputError::OpenFailed("browser navigator is unavailable".into()))?;
    let media_devices = js_sys::Reflect::get(&navigator, &JsValue::from_str("mediaDevices"))
        .ok()
        .filter(|v| !v.is_null() && !v.is_undefined())
        .ok_or_else(|| {
            AudioInputError::PermissionDenied(
                "navigator.mediaDevices is unavailable (HTTPS required)".into(),
            )
        })?;
    Ok((window, media_devices))
}

fn clear_track_ended(stream: &JsValue) {
    if let Some(tracks) = call_method0(stream, "getAudioTracks") {
        let arr = js_sys::Array::from(&tracks);
        for idx in 0..arr.length() {
            let track = arr.get(idx);
            js_sys::Reflect::set(&track, &JsValue::from_str("onended"), &JsValue::NULL).ok();
        }
    }
}

fn stop_tracks(stream: &JsValue) {
    if let Some(tracks) = call_method0(stream, "getTracks") {
        let arr = js_sys::Array::from(&tracks);
        for idx in 0..arr.length() {
            let track = arr.get(idx);
            call_method0(&track, "stop");
        }
    }
}

fn first_track_device_id(stream: &JsValue) -> Option<String> {
    let tracks = call_method0(stream, "getAudioTracks")?;
    let arr = js_sys::Array::from(&tracks);
    if arr.length() == 0 {
        return None;
    }
    let track = arr.get(0);
    let settings = call_method0(&track, "getSettings")?;
    js_sys::Reflect::get(&settings, &JsValue::from_str("deviceId"))
        .ok()
        .and_then(|v| v.as_string())
        .filter(|s| !s.trim().is_empty())
}

fn any_track_ended(stream: &JsValue) -> bool {
    let Some(tracks) = call_method0(stream, "getAudioTracks") else {
        return false;
    };
    let arr = js_sys::Array::from(&tracks);
    for idx in 0..arr.length() {
        let track = arr.get(idx);
        let ended = js_sys::Reflect::get(&track, &JsValue::from_str("readyState"))
            .ok()
            .and_then(|v| v.as_string())
            .is_some_and(|s| s == "ended");
        if ended {
            return true;
        }
    }
    false
}

fn set_prop(obj: &JsValue, key: &str, val: &JsValue) {
    js_sys::Reflect::set(obj, &JsValue::from_str(key), val).ok();
}

fn make_audio_context(
    window: &web_sys::Window,
    sample_rate: u32,
) -> Result<JsValue, AudioInputError> {
    let ctor = js_sys::Reflect::get(window.as_ref(), &JsValue::from_str("AudioContext"))
        .ok()
        .and_then(|v| v.dyn_into::<js_sys::Function>().ok())
        .or_else(|| {
            js_sys::Reflect::get(window.as_ref(), &JsValue::from_str("webkitAudioContext"))
                .ok()
                .and_then(|v| v.dyn_into::<js_sys::Function>().ok())
        })
        .ok_or_else(|| {
            AudioInputError::OpenFailed("AudioContext isn't supported by this browser".into())
        })?;
    let opts = js_sys::Object::new();
    set_prop(
        opts.as_ref(),
        "sampleRate",
        &JsValue::from_f64(f64::from(sample_rate)),
    );
    let args = js_sys::Array::new();
    args.push(opts.as_ref());
    js_sys::Reflect::construct(&ctor, &args)
        .or_else(|_| js_sys::Reflect::construct(&ctor, &js_sys::Array::new()))
        .map_err(|e| {
            let (name, msg) = js_error_name_and_message(&e);
            classify_web_input_error(&name, &msg, "AudioContext")
        })
}

async fn load_worklet_module(ctx: &JsValue) -> Result<(), AudioInputError> {
    let worklet = js_sys::Reflect::get(ctx, &JsValue::from_str("audioWorklet"))
        .ok()
        .filter(|v| !v.is_null() && !v.is_undefined())
        .ok_or_else(|| {
            AudioInputError::OpenFailed(
                "AudioWorklet isn't supported by this browser (HTTPS required)".into(),
            )
        })?;
    let add_module = js_sys::Reflect::get(&worklet, &JsValue::from_str("addModule"))
        .ok()
        .and_then(|v| v.dyn_into::<js_sys::Function>().ok())
        .ok_or_else(|| {
            AudioInputError::OpenFailed(
                "audioWorklet.addModule isn't supported by this browser".into(),
            )
        })?;
    let parts = js_sys::Array::new();
    parts.push(&JsValue::from_str(WORKLET_PROCESSOR_JS));
    let bag = web_sys::BlobPropertyBag::new();
    bag.set_type("application/javascript");
    let blob = web_sys::Blob::new_with_str_sequence_and_options(parts.as_ref(), &bag)
        .map_err(|_| AudioInputError::OpenFailed("couldn't build AudioWorklet Blob".into()))?;
    let url = web_sys::Url::create_object_url_with_blob(&blob).map_err(|_| {
        AudioInputError::OpenFailed("couldn't create object URL for AudioWorklet".into())
    })?;
    let res = match add_module.call1(&worklet, &JsValue::from_str(&url)) {
        Ok(val) => match val.dyn_into::<js_sys::Promise>() {
            Ok(promise) => JsFuture::from(promise).await.map(|_| ()).map_err(|e| {
                let (name, msg) = js_error_name_and_message(&e);
                classify_web_input_error(&name, &msg, "addModule")
            }),
            Err(_) => Err(AudioInputError::OpenFailed(
                "audioWorklet.addModule did not return a Promise".into(),
            )),
        },
        Err(e) => {
            let (name, msg) = js_error_name_and_message(&e);
            Err(classify_web_input_error(&name, &msg, "addModule"))
        }
    };
    web_sys::Url::revoke_object_url(&url).ok();
    res
}

fn fail_with(
    inner: &Rc<RefCell<WebInputInner>>,
    err: AudioInputError,
    callback: Box<dyn FnOnce(Result<AudioInputStream, AudioInputError>) + Send>,
) {
    if let Ok(mut guard) = inner.try_borrow_mut() {
        retire_later(guard.teardown());
    }
    callback(Err(err));
}

pub(crate) fn list_devices() -> Vec<AudioInputDevice> {
    Vec::new()
}

pub(crate) fn open_stream(
    _shared: &Arc<SharedInput>,
    _device_id: Option<&str>,
    _sample_rate: u32,
    _channels: u16,
) -> Result<PlatformHandle, AudioInputError> {
    Err(AudioInputError::Unsupported)
}

pub(crate) fn list_devices_async(
    callback: Box<dyn FnOnce(Result<Vec<AudioInputDevice>, AudioInputError>) + Send>,
) {
    let (_, media_devices) = match get_media_devices() {
        Ok(v) => v,
        Err(err) => {
            callback(Err(err));
            return;
        }
    };
    let Some(enum_fn) =
        js_sys::Reflect::get(&media_devices, &JsValue::from_str("enumerateDevices"))
            .ok()
            .and_then(|v| v.dyn_into::<js_sys::Function>().ok())
    else {
        callback(Err(AudioInputError::OpenFailed(
            "enumerateDevices isn't supported by this browser".into(),
        )));
        return;
    };
    let promise = match enum_fn.call0(&media_devices) {
        Ok(v) => match v.dyn_into::<js_sys::Promise>() {
            Ok(p) => p,
            Err(_) => {
                callback(Err(AudioInputError::OpenFailed(
                    "enumerateDevices did not return a Promise".into(),
                )));
                return;
            }
        },
        Err(e) => {
            let (name, msg) = js_error_name_and_message(&e);
            callback(Err(classify_web_input_error(
                &name,
                &msg,
                "enumerateDevices",
            )));
            return;
        }
    };
    spawn_local(async move {
        match JsFuture::from(promise).await {
            Ok(list) => {
                let arr = js_sys::Array::from(&list);
                let mut raw = Vec::with_capacity(arr.length() as usize);
                for idx in 0..arr.length() {
                    let item = arr.get(idx);
                    let kind = js_sys::Reflect::get(&item, &JsValue::from_str("kind"))
                        .ok()
                        .and_then(|v| v.as_string())
                        .unwrap_or_default();
                    let id = js_sys::Reflect::get(&item, &JsValue::from_str("deviceId"))
                        .ok()
                        .and_then(|v| v.as_string())
                        .unwrap_or_default();
                    let label = js_sys::Reflect::get(&item, &JsValue::from_str("label"))
                        .ok()
                        .and_then(|v| v.as_string())
                        .unwrap_or_default();
                    raw.push((kind, id, label));
                }
                callback(Ok(parse_web_input_devices(raw)));
            }
            Err(e) => {
                let (name, msg) = js_error_name_and_message(&e);
                callback(Err(classify_web_input_error(
                    &name,
                    &msg,
                    "enumerateDevices",
                )));
            }
        }
    });
}

pub(crate) fn open_stream_async(
    shared: Arc<SharedInput>,
    device_id: Option<String>,
    sample_rate: u32,
    channels: u16,
    callback: Box<dyn FnOnce(Result<AudioInputStream, AudioInputError>) + Send>,
) {
    let (window, media_devices) = match get_media_devices() {
        Ok(v) => v,
        Err(err) => {
            callback(Err(err));
            return;
        }
    };
    let Some(get_user_media) =
        js_sys::Reflect::get(&media_devices, &JsValue::from_str("getUserMedia"))
            .ok()
            .and_then(|v| v.dyn_into::<js_sys::Function>().ok())
    else {
        callback(Err(AudioInputError::OpenFailed(
            "getUserMedia isn't supported by this browser".into(),
        )));
        return;
    };
    let Some(worklet_ctor) =
        js_sys::Reflect::get(window.as_ref(), &JsValue::from_str("AudioWorkletNode"))
            .ok()
            .and_then(|v| v.dyn_into::<js_sys::Function>().ok())
    else {
        callback(Err(AudioInputError::OpenFailed(
            "AudioWorkletNode isn't supported by this browser (HTTPS required)".into(),
        )));
        return;
    };

    let audio = js_sys::Object::new();
    if let Some(id) = device_id.as_deref() {
        let exact = js_sys::Object::new();
        set_prop(exact.as_ref(), "exact", &JsValue::from_str(id));
        set_prop(audio.as_ref(), "deviceId", exact.as_ref());
    }
    let ideal_rate = js_sys::Object::new();
    set_prop(
        ideal_rate.as_ref(),
        "ideal",
        &JsValue::from_f64(f64::from(sample_rate)),
    );
    set_prop(audio.as_ref(), "sampleRate", ideal_rate.as_ref());
    let ideal_ch = js_sys::Object::new();
    set_prop(
        ideal_ch.as_ref(),
        "ideal",
        &JsValue::from(u32::from(channels)),
    );
    set_prop(audio.as_ref(), "channelCount", ideal_ch.as_ref());
    let constraints = js_sys::Object::new();
    set_prop(constraints.as_ref(), "audio", audio.as_ref());

    let gum_promise = match get_user_media.call1(&media_devices, constraints.as_ref()) {
        Ok(v) => match v.dyn_into::<js_sys::Promise>() {
            Ok(p) => p,
            Err(_) => {
                callback(Err(AudioInputError::OpenFailed(
                    "getUserMedia did not return a Promise".into(),
                )));
                return;
            }
        },
        Err(e) => {
            let (name, msg) = js_error_name_and_message(&e);
            callback(Err(classify_web_input_error(&name, &msg, "getUserMedia")));
            return;
        }
    };

    let inner = Rc::new(RefCell::new(WebInputInner::default()));
    spawn_local(async move {
        let stream = match JsFuture::from(gum_promise).await {
            Ok(s) => s,
            Err(e) => {
                let (name, msg) = js_error_name_and_message(&e);
                fail_with(
                    &inner,
                    classify_web_input_error(&name, &msg, "getUserMedia"),
                    callback,
                );
                return;
            }
        };
        inner.borrow_mut().stream = Some(stream.clone());
        shared.set_resolved_device_id(first_track_device_id(&stream));

        let ctx = match make_audio_context(&window, sample_rate) {
            Ok(c) => c,
            Err(err) => {
                fail_with(&inner, err, callback);
                return;
            }
        };
        inner.borrow_mut().audio_ctx = Some(ctx.clone());

        if let Err(err) = load_worklet_module(&ctx).await {
            fail_with(&inner, err, callback);
            return;
        }

        let actual_rate = js_sys::Reflect::get(&ctx, &JsValue::from_str("sampleRate"))
            .ok()
            .and_then(|v| v.as_f64())
            .filter(|r| r.is_finite() && *r >= 1.0 && *r <= 1_000_000.0)
            .map_or(sample_rate, |r| r.round() as u32);

        let node_opts = js_sys::Object::new();
        set_prop(node_opts.as_ref(), "numberOfInputs", &JsValue::from(1u32));
        set_prop(node_opts.as_ref(), "numberOfOutputs", &JsValue::from(1u32));
        set_prop(
            node_opts.as_ref(),
            "channelCountMode",
            &JsValue::from_str("max"),
        );
        let node_args = js_sys::Array::new();
        node_args.push(&ctx);
        node_args.push(&JsValue::from_str(WORKLET_PROCESSOR_NAME));
        node_args.push(node_opts.as_ref());
        let worklet = match js_sys::Reflect::construct(&worklet_ctor, &node_args) {
            Ok(n) => n,
            Err(e) => {
                let (name, msg) = js_error_name_and_message(&e);
                fail_with(
                    &inner,
                    classify_web_input_error(&name, &msg, "AudioWorkletNode"),
                    callback,
                );
                return;
            }
        };
        inner.borrow_mut().worklet_node = Some(worklet.clone());

        let Some(port) = js_sys::Reflect::get(&worklet, &JsValue::from_str("port"))
            .ok()
            .filter(|v| !v.is_null() && !v.is_undefined())
        else {
            fail_with(
                &inner,
                AudioInputError::OpenFailed("AudioWorkletNode.port is unavailable".into()),
                callback,
            );
            return;
        };
        let Some(source) = call_method1(&ctx, "createMediaStreamSource", &stream) else {
            fail_with(
                &inner,
                AudioInputError::OpenFailed("couldn't create MediaStreamAudioSourceNode".into()),
                callback,
            );
            return;
        };
        inner.borrow_mut().source_node = Some(source.clone());

        let Some(gain) = call_method0(&ctx, "createGain") else {
            fail_with(
                &inner,
                AudioInputError::OpenFailed("couldn't create GainNode".into()),
                callback,
            );
            return;
        };
        if let Ok(param) = js_sys::Reflect::get(&gain, &JsValue::from_str("gain")) {
            set_prop(&param, "value", &JsValue::from_f64(0.0));
        }
        inner.borrow_mut().mute_gain = Some(gain.clone());

        let mut converter = PcmConverter::new(actual_rate, sample_rate, channels);
        let mut rx_scratch = Vec::<f32>::new();
        let msg_inner = Rc::downgrade(&inner);
        let msg_shared = Arc::downgrade(&shared);
        let on_message = Closure::<dyn FnMut(JsValue)>::new(move |ev: JsValue| {
            if msg_inner
                .upgrade()
                .is_none_or(|s| s.try_borrow().is_ok_and(|g| g.stopped))
            {
                return;
            }
            let Some(shared) = msg_shared.upgrade() else {
                return;
            };
            if shared.is_stopped() {
                return;
            }
            let ack_port = msg_inner
                .upgrade()
                .and_then(|s| s.try_borrow().ok().and_then(|g| g.worklet_node.clone()))
                .and_then(|w| js_sys::Reflect::get(&w, &JsValue::from_str("port")).ok())
                .filter(|v| !v.is_null() && !v.is_undefined());
            // Arm before any early return so malformed packets or PCM extraction failures still
            // return exactly one plain `"ack"` credit to the worklet.
            let ack = AckGuard::new(ack_port, |port| post_worklet_ack(&port, None));
            let Ok(data) = js_sys::Reflect::get(&ev, &JsValue::from_str("data")) else {
                return;
            };
            if !data.is_object() {
                return;
            }
            let dropped_frames = js_sys::Reflect::get(&data, &JsValue::from_str("dropped"))
                .ok()
                .and_then(|v| v.as_f64())
                .filter(|d| d.is_finite() && *d >= 1.0)
                .map_or(0u64, |d| d.min(u64::MAX as f64) as u64);
            if dropped_frames > 0 {
                shared.record_dropped(dropped_output_samples(
                    dropped_frames,
                    actual_rate,
                    shared.sample_rate,
                    shared.channels,
                ));
            }
            let in_ch = js_sys::Reflect::get(&data, &JsValue::from_str("ch"))
                .ok()
                .and_then(|v| v.as_f64())
                .filter(|c| c.is_finite() && *c >= 1.0 && *c <= 64.0)
                .map_or(1usize, |c| c as usize);
            let Ok(pcm_val) = js_sys::Reflect::get(&data, &JsValue::from_str("pcm")) else {
                return;
            };
            let Ok(pcm) = pcm_val.dyn_into::<js_sys::Float32Array>() else {
                return;
            };
            let pcm_buf = js_sys::Reflect::get(pcm.as_ref(), &JsValue::from_str("buffer")).ok();
            let len = pcm.length() as usize;
            if len == 0 {
                ack.send(|port| post_worklet_ack(&port, pcm_buf.as_ref()));
                return;
            }
            rx_scratch.resize(len, 0.0);
            pcm.copy_to(&mut rx_scratch);
            ack.send(|port| post_worklet_ack(&port, pcm_buf.as_ref()));
            let converted = converter.convert(&rx_scratch, in_ch);
            if !converted.is_empty() {
                shared.push_captured(converted);
            }
        });
        set_prop(&port, "onmessage", on_message.as_ref());

        let err_inner = Rc::downgrade(&inner);
        let err_shared = Arc::downgrade(&shared);
        let on_error = Closure::<dyn FnMut(JsValue)>::new(move |ev: JsValue| {
            let (_, msg) = js_error_name_and_message(&ev);
            let reason = if msg.is_empty() {
                "AudioWorklet processor error".to_owned()
            } else {
                format!("AudioWorklet processor error: {msg}")
            };
            if let Some(cell) = err_inner.upgrade()
                && let Ok(mut guard) = cell.try_borrow_mut()
            {
                if guard.stopped {
                    return;
                }
                retire_later(guard.teardown());
            }
            if let Some(shared) = err_shared.upgrade() {
                shared.mark_device_lost(reason);
            }
        });
        set_prop(&worklet, "onprocessorerror", on_error.as_ref());

        let end_inner = Rc::downgrade(&inner);
        let end_shared = Arc::downgrade(&shared);
        let on_track_ended = Closure::<dyn FnMut(JsValue)>::new(move |_ev: JsValue| {
            if let Some(cell) = end_inner.upgrade()
                && let Ok(mut guard) = cell.try_borrow_mut()
            {
                if guard.stopped {
                    return;
                }
                retire_later(guard.teardown());
            }
            if let Some(shared) = end_shared.upgrade() {
                shared.mark_device_lost("the microphone went away".into());
            }
        });
        if let Some(tracks) = call_method0(&stream, "getAudioTracks") {
            let arr = js_sys::Array::from(&tracks);
            for idx in 0..arr.length() {
                let track = arr.get(idx);
                set_prop(&track, "onended", on_track_ended.as_ref());
            }
        }
        {
            let mut guard = inner.borrow_mut();
            guard.on_message = Some(on_message);
            guard.on_error = Some(on_error);
            guard.on_track_ended = Some(on_track_ended);
        }

        if call_method1(&source, "connect", &worklet).is_none()
            || call_method1(&worklet, "connect", &gain).is_none()
        {
            fail_with(
                &inner,
                AudioInputError::OpenFailed("couldn't connect AudioWorklet capture graph".into()),
                callback,
            );
            return;
        }
        if let Ok(dest) = js_sys::Reflect::get(&ctx, &JsValue::from_str("destination"))
            && !dest.is_null()
            && !dest.is_undefined()
        {
            call_method1(&gain, "connect", &dest);
        }

        let suspended = js_sys::Reflect::get(&ctx, &JsValue::from_str("state"))
            .ok()
            .and_then(|v| v.as_string())
            .is_some_and(|s| s == "suspended");
        if suspended {
            let Some(promise) = call_method0(&ctx, "resume")
                .and_then(|p| p.dyn_into::<js_sys::Promise>().ok())
            else {
                fail_with(&inner, AudioInputError::OpenFailed("couldn't resume suspended AudioContext".into()), callback);
                return;
            };
            if let Err(err) = await_resume_with_timeout(&window, &inner, promise).await {
                fail_with(&inner, err, callback);
                return;
            }
        }

        if inner.borrow().stopped || shared.is_stopped() || any_track_ended(&stream) {
            fail_with(
                &inner,
                AudioInputError::DeviceNotFound(
                    "the microphone ended before capture started".into(),
                ),
                callback,
            );
            return;
        }

        let handle = PlatformHandle(Some(inner));
        *crate::lock::lock(&shared.backend) = Some(handle);
        if shared.is_stopped()
            && let Some(handle) = crate::lock::lock(&shared.backend).take()
        {
            handle.stop();
            callback(Err(AudioInputError::OpenFailed(
                "audio input stopped during startup".into(),
            )));
            return;
        }
        callback(Ok(AudioInputStream { shared }));
    });
}
