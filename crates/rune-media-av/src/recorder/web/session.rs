//! Browser DOM helpers, `AnalyserNode` metering, and session teardown state for Web (`wasm32`)
//! microphone recording.

use super::compute_time_domain_rms_peak;
use crate::recorder::meter::Meter;
use crate::recorder::{Recorder, Shared};
use rune_core::machine::Attempt;
use rune_core::time::Instant;
use rune_core::time::web_timers::{self, WebTimerCancel};
use std::cell::{Cell, RefCell};
use std::path::PathBuf;
use std::rc::{Rc, Weak as RcWeak};
use std::sync::Weak as ArcWeak;
use wasm_bindgen::closure::Closure;
use wasm_bindgen::{JsCast, JsValue};

/// Recording timeslice in milliseconds so chunks stream incrementally; final `Blob` assembly
/// still waits for `MediaRecorder::onstop` after the final `dataavailable` chunk arrives.
pub(super) const TIMESLICE_MS: i32 = 100;
/// Bounded safety fallback if a browser never dispatches `onstop` after `MediaRecorder.stop()`.
pub(super) const STOP_TIMEOUT_MS: i32 = 2_000;
/// FFT window length for `AnalyserNode` time-domain level metering.
const ANALYSER_FFT_SIZE: u32 = 1_024;

pub(super) fn get_media_devices() -> Result<(web_sys::Window, JsValue, js_sys::Function), String> {
    let window = web_sys::window().ok_or_else(|| "browser window is unavailable".to_owned())?;
    let navigator = js_sys::Reflect::get(window.as_ref(), &JsValue::from_str("navigator"))
        .map_err(|_| "browser navigator is unavailable".to_owned())?;
    let media_devices = js_sys::Reflect::get(&navigator, &JsValue::from_str("mediaDevices"))
        .ok()
        .filter(|v| !v.is_null() && !v.is_undefined())
        .ok_or_else(|| "navigator.mediaDevices is unavailable (HTTPS required)".to_owned())?;
    let get_user_media = js_sys::Reflect::get(&media_devices, &JsValue::from_str("getUserMedia"))
        .ok()
        .and_then(|v| v.dyn_into::<js_sys::Function>().ok())
        .ok_or_else(|| "getUserMedia isn't supported by this browser".to_owned())?;
    Ok((window, media_devices, get_user_media))
}

pub(super) fn get_media_recorder_ctor(window: &web_sys::Window) -> Result<js_sys::Function, String> {
    js_sys::Reflect::get(window.as_ref(), &JsValue::from_str("MediaRecorder"))
        .ok()
        .and_then(|v| v.dyn_into::<js_sys::Function>().ok())
        .ok_or_else(|| "MediaRecorder isn't supported by this browser".to_owned())
}

pub(super) fn is_mime_supported(ctor: &js_sys::Function, mime: &str) -> bool {
    let Ok(func) = js_sys::Reflect::get(ctor.as_ref(), &JsValue::from_str("isTypeSupported")) else {
        return false;
    };
    let Ok(func) = func.dyn_into::<js_sys::Function>() else {
        return false;
    };
    func.call1(ctor.as_ref(), &JsValue::from_str(mime))
        .ok()
        .and_then(|v| v.as_bool())
        .unwrap_or(false)
}

pub(super) fn js_error_name_and_message(err: &JsValue) -> (String, String) {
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

pub(super) fn call_method0(obj: &JsValue, name: &str) -> Option<JsValue> {
    let func = js_sys::Reflect::get(obj, &JsValue::from_str(name))
        .ok()
        .and_then(|v| v.dyn_into::<js_sys::Function>().ok())?;
    func.call0(obj).ok()
}

pub(super) fn stop_tracks(stream: &JsValue) {
    let Some(tracks) = call_method0(stream, "getTracks") else {
        return;
    };
    let arr = js_sys::Array::from(&tracks);
    for idx in 0..arr.length() {
        let track = arr.get(idx);
        call_method0(&track, "stop");
    }
}

pub(super) fn recorder_state_str(recorder: &JsValue) -> String {
    js_sys::Reflect::get(recorder, &JsValue::from_str("state"))
        .ok()
        .and_then(|v| v.as_string())
        .unwrap_or_default()
}

pub(super) fn clear_recorder_handlers(recorder: &JsValue) {
    js_sys::Reflect::set(recorder, &JsValue::from_str("ondataavailable"), &JsValue::NULL).ok();
    js_sys::Reflect::set(recorder, &JsValue::from_str("onerror"), &JsValue::NULL).ok();
    js_sys::Reflect::set(recorder, &JsValue::from_str("onstop"), &JsValue::NULL).ok();
}

pub(super) fn clear_track_ended(stream: &JsValue) {
    if let Some(tracks) = call_method0(stream, "getAudioTracks") {
        let arr = js_sys::Array::from(&tracks);
        for idx in 0..arr.length() {
            let track = arr.get(idx);
            js_sys::Reflect::set(&track, &JsValue::from_str("onended"), &JsValue::NULL).ok();
        }
    }
}

pub(super) fn assemble_blob_url(chunks: &mut Vec<JsValue>, mime: &str) -> Result<PathBuf, String> {
    let parts = js_sys::Array::new();
    for chunk in chunks.drain(..) {
        parts.push(&chunk);
    }
    let bag = web_sys::BlobPropertyBag::new();
    bag.set_type(mime);
    let blob = web_sys::Blob::new_with_blob_sequence_and_options(parts.as_ref(), &bag)
        .map_err(|_| "couldn't assemble recorded audio Blob".to_owned())?;
    let url = web_sys::Url::create_object_url_with_blob(&blob)
        .map_err(|_| "couldn't create object URL for recorded audio".to_owned())?;
    Ok(PathBuf::from(url))
}

/// Closures detached from DOM targets; dropped immediately on synchronous teardown or on the
/// next microtask when torn down from inside a JS callback so a closure never drops itself
/// while executing.
#[derive(Default)]
pub(super) struct RetiredClosures {
    pub(super) _on_data: Option<Closure<dyn FnMut(JsValue)>>,
    pub(super) _on_error: Option<Closure<dyn FnMut(JsValue)>>,
    pub(super) _on_stop: Option<Closure<dyn FnMut(JsValue)>>,
    pub(super) _on_track_ended: Option<Closure<dyn FnMut(JsValue)>>,
    pub(super) _on_meter_tick: Option<Closure<dyn FnMut()>>,
    pub(super) _on_stop_timeout: Option<Closure<dyn FnMut()>>,
}

impl RetiredClosures {
    pub(super) fn merge(&mut self, other: Self) {
        if self._on_data.is_none() { self._on_data = other._on_data; }
        if self._on_error.is_none() { self._on_error = other._on_error; }
        if self._on_stop.is_none() { self._on_stop = other._on_stop; }
        if self._on_track_ended.is_none() { self._on_track_ended = other._on_track_ended; }
        if self._on_meter_tick.is_none() { self._on_meter_tick = other._on_meter_tick; }
        if self._on_stop_timeout.is_none() { self._on_stop_timeout = other._on_stop_timeout; }
    }
}

pub(super) fn retire_later(retired: RetiredClosures) {
    rune_core::web_promise::spawn_local(async move {
        drop(retired);
    });
}

/// Where the finalized `Blob` URL assembled inside `MediaRecorder::onstop` should be delivered.
/// Holds only a `Weak<Shared>` so no ownership cycle can form.
pub(super) enum StopDisposition {
    Stop { shared: ArcWeak<Shared>, attempt: Attempt },
    Interrupted { shared: ArcWeak<Shared>, attempt: Attempt, reason: String },
}

pub(super) type TimerEntry = (WebTimerCancel, Rc<Cell<bool>>);

pub(super) fn cancel_meter(
    meter_interval: Option<TimerEntry>,
    on_meter_tick: Option<Closure<dyn FnMut()>>,
) {
    let cancelled = match meter_interval {
        Some((timer, active)) => {
            active.set(false);
            timer.cancel()
        }
        None => true,
    };
    if let Some(cb) = on_meter_tick {
        web_timers::drop_or_disarm_closure(cancelled, cb);
    }
}

pub(super) struct WebSessionInner {
    pub(super) cancelled: bool,
    pub(super) stop_pending: bool,
    pub(super) stop_disposition: Option<StopDisposition>,
    pub(super) mime: String,
    pub(super) stream: Option<JsValue>,
    pub(super) recorder: Option<JsValue>,
    pub(super) audio_ctx: Option<JsValue>,
    pub(super) meter_interval: Option<TimerEntry>,
    pub(super) stop_timeout: Option<TimerEntry>,
    pub(super) chunks: Vec<JsValue>,
    pub(super) on_data: Option<Closure<dyn FnMut(JsValue)>>,
    pub(super) on_error: Option<Closure<dyn FnMut(JsValue)>>,
    pub(super) on_stop: Option<Closure<dyn FnMut(JsValue)>>,
    pub(super) on_track_ended: Option<Closure<dyn FnMut(JsValue)>>,
    pub(super) on_meter_tick: Option<Closure<dyn FnMut()>>,
    pub(super) on_stop_timeout: Option<Closure<dyn FnMut()>>,
    pub(super) elapsed: f64,
    pub(super) active_since: Option<Instant>,
}

impl WebSessionInner {
    pub(super) fn new(mime: String) -> Self {
        Self {
            cancelled: false,
            stop_pending: false,
            stop_disposition: None,
            mime,
            stream: None,
            recorder: None,
            audio_ctx: None,
            meter_interval: None,
            stop_timeout: None,
            chunks: Vec::new(),
            on_data: None,
            on_error: None,
            on_stop: None,
            on_track_ended: None,
            on_meter_tick: None,
            on_stop_timeout: None,
            elapsed: 0.0,
            active_since: None,
        }
    }

    pub(super) fn current_elapsed(&self) -> f64 {
        match self.active_since {
            Some(since) => self.elapsed + since.elapsed().as_secs_f64(),
            None => self.elapsed,
        }
    }

    pub(super) fn pause_clock(&mut self) {
        if let Some(since) = self.active_since.take() {
            self.elapsed += since.elapsed().as_secs_f64();
        }
    }

    pub(super) fn resume_clock(&mut self) {
        if self.active_since.is_none() {
            self.active_since = Some(rune_core::time::now());
        }
    }

    pub(super) fn stop_metering(&mut self) -> Option<Closure<dyn FnMut()>> {
        let cancelled = match self.meter_interval.take() {
            Some((timer, active)) => {
                active.set(false);
                timer.cancel()
            }
            None => true,
        };
        if let Some(ctx) = self.audio_ctx.take() {
            call_method0(&ctx, "close");
        }
        let cb = self.on_meter_tick.take();
        if cancelled {
            cb
        } else {
            if let Some(cb) = cb {
                web_timers::drop_or_disarm_closure(false, cb);
            }
            None
        }
    }

    pub(super) fn clear_stop_timeout(&mut self) -> Option<Closure<dyn FnMut()>> {
        let cancelled = match self.stop_timeout.take() {
            Some((timer, active)) => !active.replace(false) || timer.cancel(),
            None => true,
        };
        let cb = self.on_stop_timeout.take();
        if cancelled {
            cb
        } else {
            if let Some(cb) = cb {
                web_timers::drop_or_disarm_closure(false, cb);
            }
            None
        }
    }

    pub(super) fn detach_track_ended(&mut self) -> Option<Closure<dyn FnMut(JsValue)>> {
        if let Some(stream) = &self.stream {
            clear_track_ended(stream);
        }
        self.on_track_ended.take()
    }

    pub(super) fn detach_recorder_and_tracks(&mut self) -> RetiredClosures {
        self.cancelled = true;
        self.stop_pending = false;
        self.stop_disposition = None;
        self.pause_clock();
        let _on_meter_tick = self.stop_metering();
        let _on_stop_timeout = self.clear_stop_timeout();

        if let Some(recorder) = self.recorder.take() {
            let state = recorder_state_str(&recorder);
            clear_recorder_handlers(&recorder);
            if state != "inactive" {
                call_method0(&recorder, "stop");
            }
        }

        if let Some(stream) = self.stream.take() {
            clear_track_ended(&stream);
            stop_tracks(&stream);
        }

        RetiredClosures {
            _on_data: self.on_data.take(),
            _on_error: self.on_error.take(),
            _on_stop: self.on_stop.take(),
            _on_track_ended: self.on_track_ended.take(),
            _on_meter_tick,
            _on_stop_timeout,
        }
    }
}

impl Drop for WebSessionInner {
    fn drop(&mut self) {
        let _retired = self.detach_recorder_and_tracks();
    }
}

pub(super) fn start_analyser_meter(
    window: &web_sys::Window,
    stream: &JsValue,
    inner: RcWeak<RefCell<WebSessionInner>>,
    weak: ArcWeak<Shared>,
    attempt: Attempt,
) -> (Option<JsValue>, Option<TimerEntry>, Option<Closure<dyn FnMut()>>) {
    let ctor = js_sys::Reflect::get(window.as_ref(), &JsValue::from_str("AudioContext"))
        .ok()
        .and_then(|v| v.dyn_into::<js_sys::Function>().ok())
        .or_else(|| {
            js_sys::Reflect::get(window.as_ref(), &JsValue::from_str("webkitAudioContext"))
                .ok()
                .and_then(|v| v.dyn_into::<js_sys::Function>().ok())
        });
    let Some(ctor) = ctor else {
        return (None, None, None);
    };
    let Ok(ctx) = js_sys::Reflect::construct(&ctor, &js_sys::Array::new()) else {
        return (None, None, None);
    };
    let Ok(create_src) = js_sys::Reflect::get(&ctx, &JsValue::from_str("createMediaStreamSource"))
        .and_then(JsCast::dyn_into::<js_sys::Function>)
    else {
        call_method0(&ctx, "close");
        return (None, None, None);
    };
    let Ok(source) = create_src.call1(&ctx, stream) else {
        call_method0(&ctx, "close");
        return (None, None, None);
    };
    let Some(analyser) = call_method0(&ctx, "createAnalyser") else {
        call_method0(&ctx, "close");
        return (None, None, None);
    };
    js_sys::Reflect::set(&analyser, &JsValue::from_str("fftSize"), &JsValue::from(ANALYSER_FFT_SIZE)).ok();
    if let Ok(connect) = js_sys::Reflect::get(&source, &JsValue::from_str("connect"))
        && let Ok(connect) = connect.dyn_into::<js_sys::Function>()
    {
        connect.call1(&source, &analyser).ok();
    }
    let Ok(read_fn) = js_sys::Reflect::get(&analyser, &JsValue::from_str("getFloatTimeDomainData"))
        .and_then(JsCast::dyn_into::<js_sys::Function>)
    else {
        call_method0(&ctx, "close");
        return (None, None, None);
    };

    let float_buf = js_sys::Float32Array::new_with_length(ANALYSER_FFT_SIZE);
    let mut scratch = vec![0.0f32; ANALYSER_FFT_SIZE as usize];
    let mut meter = Meter::default();
    let dt = Recorder::METER_INTERVAL.as_secs_f64();
    let active_flag = Rc::new(Cell::new(true));
    let cb_active = Rc::clone(&active_flag);
    let cb = Closure::<dyn FnMut()>::new(move || {
        if !cb_active.get() {
            return;
        }
        let active = inner.upgrade().is_some_and(|s| {
            s.try_borrow().is_ok_and(|g| !g.cancelled && g.active_since.is_some())
        });
        if !active {
            return;
        }
        if read_fn.call1(&analyser, float_buf.as_ref()).is_ok() {
            float_buf.copy_to(&mut scratch);
            let (peak, ms) = compute_time_domain_rms_peak(&scratch);
            meter.push(peak, ms, dt);
            if let Some(shared) = weak.upgrade() {
                shared.metered(attempt, meter.level(), meter.raw_level());
            }
        }
    });
    let interval_ms = Recorder::METER_INTERVAL.as_millis() as i32;
    let handle = web_timers::set_interval(window.as_ref(), cb.as_ref(), interval_ms)
        .map(|timer| (timer, active_flag));
    let cb = handle.is_some().then_some(cb);
    (Some(ctx), handle, cb)
}