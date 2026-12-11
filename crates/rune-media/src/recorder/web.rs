//! Web (`wasm32`) microphone recording via browser `navigator.mediaDevices.getUserMedia` and
//! `MediaRecorder` (`audio/webm;codecs=opus` -> `audio/webm` -> `audio/mp4` fallback), with live
//! `AnalyserNode` metering and clean track/listener teardown through `js_sys::Reflect` so zero
//! unstable `web-sys` features are required.

use super::{MicPermission, RecordFormat};

/// Picks the first MIME type supported by `MediaRecorder.isTypeSupported` for `format`.
pub(super) fn select_web_mime_type(
    format: RecordFormat,
    is_supported: impl Fn(&str) -> bool,
) -> Option<&'static str> {
    format.web_mime_candidates().iter().copied().find(|mime| is_supported(mime))
}

/// Maps a browser `Permissions` API microphone state string to [`MicPermission`].
pub(super) fn map_permission_state(state: &str) -> MicPermission {
    match state.trim() {
        "granted" => MicPermission::Granted,
        "denied" => MicPermission::Denied,
        "prompt" => MicPermission::Undetermined,
        _ => MicPermission::Undetermined,
    }
}

/// Maps a rejected `getUserMedia` DOMException `name` and `message` to a clear lowercase error.
pub(super) fn classify_get_user_media_error(name: &str, message: &str) -> String {
    let base = match name.trim() {
        "NotAllowedError" | "PermissionDeniedError" => "microphone access is denied",
        "NotFoundError" | "DevicesNotFoundError" | "OverconstrainedError" => {
            "no microphone is connected"
        }
        "NotReadableError" | "TrackStartError" => "the microphone is in use by another app",
        "SecurityError" => "microphone recording requires a secure context (HTTPS)",
        "AbortError" => "microphone startup was interrupted",
        _ => "couldn't open the microphone",
    };
    let detail = message.trim();
    if detail.is_empty() {
        base.into()
    } else {
        format!("{base}: {detail}")
    }
}

/// Computes `(peak_amplitude, mean_square)` from a time-domain float slice (such as
/// `AnalyserNode.getFloatTimeDomainData`).
pub(super) fn compute_time_domain_rms_peak(samples: &[f32]) -> (f64, f64) {
    let (mut peak, mut sum, mut count) = (0.0f64, 0.0f64, 0usize);
    for &s in samples {
        let v = if s.is_finite() { f64::from(s) } else { 0.0 };
        peak = peak.max(v.abs());
        sum += v * v;
        count += 1;
    }
    if count == 0 { (0.0, 0.0) } else { (peak, sum / count as f64) }
}

// ============================================================================
// Browser `MediaRecorder` backend (`wasm32-unknown-unknown` + `web-video`)
// ============================================================================

#[cfg(all(target_arch = "wasm32", target_os = "unknown", feature = "web-video"))]
mod dom {
    use super::{
        classify_get_user_media_error, compute_time_domain_rms_peak, map_permission_state,
        select_web_mime_type,
    };
    use crate::recorder::control::StoppedDevice;
    use crate::recorder::meter::Meter;
    use crate::recorder::{MicPermission, Options, Recorder, Shared};
    use rune_core::machine::Attempt;
    use rune_core::time::Instant;
    use std::cell::RefCell;
    use std::path::{Path, PathBuf};
    use std::rc::Rc;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicU8, Ordering};
    use wasm_bindgen::closure::Closure;
    use wasm_bindgen::{JsCast, JsValue};

    pub(crate) const IS_SUPPORTED: bool = true;

    /// Recording timeslice in milliseconds so chunks accumulate continuously and are available
    /// synchronously when `stop()` builds the final `Blob`.
    const TIMESLICE_MS: i32 = 100;
    /// FFT window length for `AnalyserNode` time-domain level metering.
    const ANALYSER_FFT_SIZE: u32 = 1_024;

    const PERM_UNDETERMINED: u8 = 0;
    const PERM_GRANTED: u8 = 1;
    const PERM_DENIED: u8 = 2;
    const PERM_RESTRICTED: u8 = 3;

    static CACHED_PERMISSION: AtomicU8 = AtomicU8::new(PERM_UNDETERMINED);

    fn load_permission() -> MicPermission {
        match CACHED_PERMISSION.load(Ordering::Relaxed) {
            PERM_GRANTED => MicPermission::Granted,
            PERM_DENIED => MicPermission::Denied,
            PERM_RESTRICTED => MicPermission::Restricted,
            _ => MicPermission::Undetermined,
        }
    }

    fn store_permission(perm: MicPermission) {
        let encoded = match perm {
            MicPermission::Granted => PERM_GRANTED,
            MicPermission::Denied => PERM_DENIED,
            MicPermission::Restricted => PERM_RESTRICTED,
            MicPermission::Undetermined => PERM_UNDETERMINED,
        };
        CACHED_PERMISSION.store(encoded, Ordering::Relaxed);
    }

    fn get_media_devices() -> Result<(web_sys::Window, JsValue, js_sys::Function), String> {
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

    fn get_media_recorder_ctor(window: &web_sys::Window) -> Result<js_sys::Function, String> {
        js_sys::Reflect::get(window.as_ref(), &JsValue::from_str("MediaRecorder"))
            .ok()
            .and_then(|v| v.dyn_into::<js_sys::Function>().ok())
            .ok_or_else(|| "MediaRecorder isn't supported by this browser".to_owned())
    }

    fn is_mime_supported(ctor: &js_sys::Function, mime: &str) -> bool {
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

    fn stop_tracks(stream: &JsValue) {
        let Some(tracks) = call_method0(stream, "getTracks") else {
            return;
        };
        let arr = js_sys::Array::from(&tracks);
        for idx in 0..arr.length() {
            let track = arr.get(idx);
            call_method0(&track, "stop");
        }
    }

    fn recorder_state_str(recorder: &JsValue) -> String {
        js_sys::Reflect::get(recorder, &JsValue::from_str("state"))
            .ok()
            .and_then(|v| v.as_string())
            .unwrap_or_default()
    }

    fn clear_recorder_handlers(recorder: &JsValue) {
        js_sys::Reflect::set(recorder, &JsValue::from_str("ondataavailable"), &JsValue::NULL).ok();
        js_sys::Reflect::set(recorder, &JsValue::from_str("onerror"), &JsValue::NULL).ok();
        js_sys::Reflect::set(recorder, &JsValue::from_str("onstop"), &JsValue::NULL).ok();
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

    /// Closures detached from DOM targets; dropped immediately on synchronous teardown or on the
    /// next microtask when torn down from inside a JS callback so a closure never drops itself
    /// while executing.
    #[derive(Default)]
    struct RetiredClosures {
        _on_data: Option<Closure<dyn FnMut(JsValue)>>,
        _on_error: Option<Closure<dyn FnMut(JsValue)>>,
        _on_stop: Option<Closure<dyn FnMut(JsValue)>>,
        _on_track_ended: Option<Closure<dyn FnMut(JsValue)>>,
        _on_meter_tick: Option<Closure<dyn FnMut()>>,
    }

    impl RetiredClosures {
        fn merge(&mut self, other: Self) {
            if self._on_data.is_none() { self._on_data = other._on_data; }
            if self._on_error.is_none() { self._on_error = other._on_error; }
            if self._on_stop.is_none() { self._on_stop = other._on_stop; }
            if self._on_track_ended.is_none() { self._on_track_ended = other._on_track_ended; }
            if self._on_meter_tick.is_none() { self._on_meter_tick = other._on_meter_tick; }
        }
    }

    fn retire_later(retired: RetiredClosures) {
        wasm_bindgen_futures::spawn_local(async move {
            drop(retired);
        });
    }

    struct WebSessionInner {
        cancelled: bool,
        stop_pending: bool,
        mime: String,
        stream: Option<JsValue>,
        recorder: Option<JsValue>,
        audio_ctx: Option<JsValue>,
        meter_interval: Option<i32>,
        chunks: Vec<JsValue>,
        on_data: Option<Closure<dyn FnMut(JsValue)>>,
        on_error: Option<Closure<dyn FnMut(JsValue)>>,
        on_stop: Option<Closure<dyn FnMut(JsValue)>>,
        on_track_ended: Option<Closure<dyn FnMut(JsValue)>>,
        on_meter_tick: Option<Closure<dyn FnMut()>>,
        elapsed: f64,
        active_since: Option<Instant>,
    }

    impl WebSessionInner {
        fn new(mime: String) -> Self {
            Self {
                cancelled: false,
                stop_pending: false,
                mime,
                stream: None,
                recorder: None,
                audio_ctx: None,
                meter_interval: None,
                chunks: Vec::new(),
                on_data: None,
                on_error: None,
                on_stop: None,
                on_track_ended: None,
                on_meter_tick: None,
                elapsed: 0.0,
                active_since: None,
            }
        }

        fn current_elapsed(&self) -> f64 {
            match self.active_since {
                Some(since) => self.elapsed + since.elapsed().as_secs_f64(),
                None => self.elapsed,
            }
        }

        fn pause_clock(&mut self) {
            if let Some(since) = self.active_since.take() {
                self.elapsed += since.elapsed().as_secs_f64();
            }
        }

        fn resume_clock(&mut self) {
            if self.active_since.is_none() {
                self.active_since = Some(rune_core::time::now());
            }
        }

        fn stop_metering(&mut self) -> Option<Closure<dyn FnMut()>> {
            if let Some(id) = self.meter_interval.take()
                && let Some(window) = web_sys::window()
            {
                window.clear_interval_with_handle(id);
            }
            if let Some(ctx) = self.audio_ctx.take() {
                call_method0(&ctx, "close");
            }
            self.on_meter_tick.take()
        }

        fn detach_track_ended(&mut self) -> Option<Closure<dyn FnMut(JsValue)>> {
            if let Some(stream) = &self.stream {
                clear_track_ended(stream);
            }
            self.on_track_ended.take()
        }

        fn detach_recorder_and_tracks(&mut self) -> RetiredClosures {
            self.cancelled = true;
            self.stop_pending = false;
            self.pause_clock();
            let _on_meter_tick = self.stop_metering();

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
            }
        }
    }

    impl Drop for WebSessionInner {
        fn drop(&mut self) {
            let _retired = self.detach_recorder_and_tracks();
        }
    }

    /// Stops an active `MediaRecorder` while keeping `ondataavailable` attached until `onstop`
    /// fires, so the final `dataavailable` chunk emitted after `stop()` and right before `onstop`
    /// is preserved before `onstop` tears down closures and media tracks.
    fn begin_graceful_stop(inner: &Rc<RefCell<WebSessionInner>>) -> RetiredClosures {
        let (recorder_to_stop, mut retired) = {
            let mut guard = inner.borrow_mut();
            guard.cancelled = true;
            guard.pause_clock();
            let meter_cb = guard.stop_metering();
            let track_cb = guard.detach_track_ended();

            if guard.stop_pending {
                return RetiredClosures {
                    _on_meter_tick: meter_cb,
                    _on_track_ended: track_cb,
                    ..RetiredClosures::default()
                };
            }

            match guard.recorder.clone() {
                Some(recorder) if recorder_state_str(&recorder) != "inactive" => {
                    guard.stop_pending = true;
                    let state = Rc::clone(inner);
                    let on_stop = Closure::<dyn FnMut(JsValue)>::new(move |_ev: JsValue| {
                        let retired = state
                            .try_borrow_mut()
                            .ok()
                            .map(|mut g| g.detach_recorder_and_tracks());
                        if let Some(retired) = retired {
                            retire_later(retired);
                        }
                    });
                    js_sys::Reflect::set(&recorder, &JsValue::from_str("onstop"), on_stop.as_ref()).ok();
                    guard.on_stop = Some(on_stop);
                    (
                        Some(recorder),
                        RetiredClosures {
                            _on_meter_tick: meter_cb,
                            _on_track_ended: track_cb,
                            ..RetiredClosures::default()
                        },
                    )
                }
                _ => {
                    let mut retired = guard.detach_recorder_and_tracks();
                    retired.merge(RetiredClosures {
                        _on_meter_tick: meter_cb,
                        _on_track_ended: track_cb,
                        ..RetiredClosures::default()
                    });
                    (None, retired)
                }
            }
        };

        if let Some(recorder) = recorder_to_stop
            && call_method0(&recorder, "stop").is_none()
        {
            retired.merge(inner.borrow_mut().detach_recorder_and_tracks());
        }

        retired
    }

    pub(crate) struct Session(Option<Rc<RefCell<WebSessionInner>>>);

    impl Drop for Session {
        fn drop(&mut self) {
            if let Some(inner) = self.0.take()
                && let Ok(mut guard) = inner.try_borrow_mut()
                && !guard.stop_pending
            {
                let _retired = guard.detach_recorder_and_tracks();
            }
        }
    }

    #[cfg(all(target_arch = "wasm32", target_os = "unknown", not(target_feature = "atomics"), feature = "web-video"))]
    #[allow(unsafe_code)]
    // SAFETY: Browser `wasm32` without `atomics` runs single-threaded on the main thread.
    unsafe impl Send for Session {}

    pub(crate) fn preflight() -> Result<(), String> {
        let (window, _, _) = get_media_devices()?;
        get_media_recorder_ctor(&window)?;
        Ok(())
    }

    pub(crate) fn permission() -> MicPermission {
        if preflight().is_err() {
            return MicPermission::Restricted;
        }
        // Best-effort async refresh from `navigator.permissions.query({ name: "microphone" })`.
        if let Some(window) = web_sys::window()
            && let Ok(navigator) = js_sys::Reflect::get(window.as_ref(), &JsValue::from_str("navigator"))
            && let Ok(permissions) = js_sys::Reflect::get(&navigator, &JsValue::from_str("permissions"))
            && let Ok(query_fn) = js_sys::Reflect::get(&permissions, &JsValue::from_str("query"))
            && let Ok(query_fn) = query_fn.dyn_into::<js_sys::Function>()
        {
            let desc = js_sys::Object::new();
            js_sys::Reflect::set(&desc, &JsValue::from_str("name"), &JsValue::from_str("microphone")).ok();
            if let Ok(promise) = query_fn.call1(&permissions, &desc)
                && let Ok(promise) = promise.dyn_into::<js_sys::Promise>()
            {
                wasm_bindgen_futures::spawn_local(async move {
                    if let Ok(status) = wasm_bindgen_futures::JsFuture::from(promise).await
                        && let Ok(state) = js_sys::Reflect::get(&status, &JsValue::from_str("state"))
                        && let Some(state_str) = state.as_string()
                    {
                        store_permission(map_permission_state(&state_str));
                    }
                });
            }
        }
        load_permission()
    }

    pub(crate) fn request_permission(callback: Box<dyn FnOnce(MicPermission) + Send>) {
        let Ok((_, media_devices, get_user_media)) = get_media_devices() else {
            store_permission(MicPermission::Restricted);
            callback(MicPermission::Restricted);
            return;
        };
        let constraints = js_sys::Object::new();
        js_sys::Reflect::set(&constraints, &JsValue::from_str("audio"), &JsValue::TRUE).ok();
        let Ok(promise) = get_user_media.call1(&media_devices, &constraints) else {
            store_permission(MicPermission::Denied);
            callback(MicPermission::Denied);
            return;
        };
        let Ok(promise) = promise.dyn_into::<js_sys::Promise>() else {
            store_permission(MicPermission::Denied);
            callback(MicPermission::Denied);
            return;
        };
        wasm_bindgen_futures::spawn_local(async move {
            match wasm_bindgen_futures::JsFuture::from(promise).await {
                Ok(stream) => {
                    stop_tracks(&stream);
                    store_permission(MicPermission::Granted);
                    callback(MicPermission::Granted);
                }
                Err(err) => {
                    let (name, _) = js_error_name_and_message(&err);
                    let perm = match name.as_str() {
                        "NotAllowedError" | "PermissionDeniedError" => MicPermission::Denied,
                        "SecurityError" => MicPermission::Restricted,
                        _ => MicPermission::Denied,
                    };
                    store_permission(perm);
                    callback(perm);
                }
            }
        });
    }

    pub(crate) fn start(
        shared: &Arc<Shared>,
        attempt: Attempt,
        _path: &Path,
        opts: &Options,
    ) -> Result<Session, String> {
        let (window, media_devices, get_user_media) = get_media_devices()?;
        let media_recorder_ctor = get_media_recorder_ctor(&window)?;

        let chosen_mime = select_web_mime_type(opts.format, |mime| {
            is_mime_supported(&media_recorder_ctor, mime)
        });
        let fallback_mime = chosen_mime.unwrap_or(opts.format.mime_type()).to_owned();

        let constraints = js_sys::Object::new();
        let audio_constraint = match opts.device_id.as_deref() {
            Some(id) => {
                let audio = js_sys::Object::new();
                let exact = js_sys::Object::new();
                js_sys::Reflect::set(&exact, &JsValue::from_str("exact"), &JsValue::from_str(id)).ok();
                js_sys::Reflect::set(&audio, &JsValue::from_str("deviceId"), &exact).ok();
                JsValue::from(audio)
            }
            None => JsValue::TRUE,
        };
        js_sys::Reflect::set(&constraints, &JsValue::from_str("audio"), &audio_constraint).ok();

        let promise = get_user_media
            .call1(&media_devices, &constraints)
            .map_err(|e| {
                let (name, msg) = js_error_name_and_message(&e);
                classify_get_user_media_error(&name, &msg)
            })?
            .dyn_into::<js_sys::Promise>()
            .map_err(|_| "getUserMedia did not return a Promise".to_owned())?;

        let inner = Rc::new(RefCell::new(WebSessionInner::new(fallback_mime)));
        let inner_weak = Rc::downgrade(&inner);
        let weak = Arc::downgrade(shared);
        let chosen_mime_owned = chosen_mime.map(str::to_owned);

        wasm_bindgen_futures::spawn_local(async move {
            let stream = match wasm_bindgen_futures::JsFuture::from(promise).await {
                Ok(stream) => stream,
                Err(err) => {
                    let (name, msg) = js_error_name_and_message(&err);
                    if name == "NotAllowedError" || name == "PermissionDeniedError" {
                        store_permission(MicPermission::Denied);
                    }
                    if let Some(shared) = weak.upgrade() {
                        shared.failed(attempt, classify_get_user_media_error(&name, &msg));
                    }
                    return;
                }
            };
            store_permission(MicPermission::Granted);

            let Some(inner_task) = inner_weak.upgrade() else {
                stop_tracks(&stream);
                return;
            };
            if inner_task.borrow().cancelled {
                stop_tracks(&stream);
                return;
            }

            let Some(window) = web_sys::window() else {
                stop_tracks(&stream);
                if let Some(shared) = weak.upgrade() {
                    shared.failed(attempt, "browser window is unavailable".into());
                }
                return;
            };
            let ctor = match get_media_recorder_ctor(&window) {
                Ok(c) => c,
                Err(e) => {
                    stop_tracks(&stream);
                    if let Some(shared) = weak.upgrade() {
                        shared.failed(attempt, e);
                    }
                    return;
                }
            };

            let args = js_sys::Array::new();
            args.push(&stream);
            if let Some(mime) = chosen_mime_owned.as_deref() {
                let rec_opts = js_sys::Object::new();
                js_sys::Reflect::set(&rec_opts, &JsValue::from_str("mimeType"), &JsValue::from_str(mime)).ok();
                args.push(&rec_opts);
            }
            let recorder = match js_sys::Reflect::construct(&ctor, &args) {
                Ok(r) => r,
                Err(err) => {
                    stop_tracks(&stream);
                    let (_, msg) = js_error_name_and_message(&err);
                    if let Some(shared) = weak.upgrade() {
                        let detail = if msg.is_empty() {
                            "couldn't create MediaRecorder".into()
                        } else {
                            format!("couldn't create MediaRecorder: {msg}")
                        };
                        shared.failed(attempt, detail);
                    }
                    return;
                }
            };

            let actual_mime = js_sys::Reflect::get(&recorder, &JsValue::from_str("mimeType"))
                .ok()
                .and_then(|v| v.as_string())
                .filter(|s| !s.is_empty());

            let on_data = {
                let state = Rc::downgrade(&inner_task);
                Closure::<dyn FnMut(JsValue)>::new(move |ev: JsValue| {
                    let Some(inner) = state.upgrade() else {
                        return;
                    };
                    if let Ok(data) = js_sys::Reflect::get(&ev, &JsValue::from_str("data"))
                        && !data.is_null()
                        && !data.is_undefined()
                    {
                        let size = js_sys::Reflect::get(&data, &JsValue::from_str("size"))
                            .ok()
                            .and_then(|v| v.as_f64())
                            .unwrap_or(0.0);
                        if size > 0.0
                            && let Ok(mut guard) = inner.try_borrow_mut()
                        {
                            guard.chunks.push(data);
                        }
                    }
                })
            };
            js_sys::Reflect::set(&recorder, &JsValue::from_str("ondataavailable"), on_data.as_ref()).ok();

            let on_error = {
                let state = Rc::downgrade(&inner_task);
                let weak_err = weak.clone();
                Closure::<dyn FnMut(JsValue)>::new(move |ev: JsValue| {
                    let Some(inner) = state.upgrade() else {
                        return;
                    };
                    let err_obj = js_sys::Reflect::get(&ev, &JsValue::from_str("error")).unwrap_or(ev);
                    let (_, msg) = js_error_name_and_message(&err_obj);
                    let (was_stopping, duration, retired) = inner
                        .try_borrow_mut()
                        .map(|mut g| {
                            let stopping = g.stop_pending || g.cancelled;
                            let d = g.current_elapsed();
                            let r = g.detach_recorder_and_tracks();
                            (stopping, d, Some(r))
                        })
                        .unwrap_or((true, 0.0, None));
                    if let Some(retired) = retired {
                        retire_later(retired);
                    }
                    if !was_stopping
                        && let Some(shared) = weak_err.upgrade()
                    {
                        let reason = if msg.is_empty() {
                            "browser MediaRecorder encountered an error".into()
                        } else {
                            format!("browser MediaRecorder error: {msg}")
                        };
                        shared.interrupted(attempt, reason, duration);
                    }
                })
            };
            js_sys::Reflect::set(&recorder, &JsValue::from_str("onerror"), on_error.as_ref()).ok();

            let on_track_ended = {
                let state = Rc::downgrade(&inner_task);
                let weak_end = weak.clone();
                Closure::<dyn FnMut(JsValue)>::new(move |_ev: JsValue| {
                    let Some(inner) = state.upgrade() else {
                        return;
                    };
                    let (already_cancelled, duration) = inner
                        .try_borrow()
                        .map(|g| (g.cancelled, g.current_elapsed()))
                        .unwrap_or((true, 0.0));
                    if already_cancelled {
                        return;
                    }
                    retire_later(begin_graceful_stop(&inner));
                    if let Some(shared) = weak_end.upgrade() {
                        shared.interrupted(attempt, "the microphone went away".into(), duration);
                    }
                })
            };
            if let Some(tracks) = call_method0(&stream, "getAudioTracks") {
                let arr = js_sys::Array::from(&tracks);
                if arr.length() > 0 {
                    let track = arr.get(0);
                    js_sys::Reflect::set(&track, &JsValue::from_str("onended"), on_track_ended.as_ref()).ok();
                }
            }

            // Optional AnalyserNode metering via Web Audio API (no extra web-sys features).
            let (audio_ctx, meter_interval, on_meter_tick) =
                start_analyser_meter(&window, &stream, Rc::downgrade(&inner_task), weak.clone(), attempt);

            let start_ok = js_sys::Reflect::get(&recorder, &JsValue::from_str("start"))
                .ok()
                .and_then(|v| v.dyn_into::<js_sys::Function>().ok())
                .and_then(|f| f.call1(&recorder, &JsValue::from(TIMESLICE_MS)).ok())
                .is_some();

            if !start_ok {
                clear_recorder_handlers(&recorder);
                clear_track_ended(&stream);
                if let Some(id) = meter_interval {
                    window.clear_interval_with_handle(id);
                }
                if let Some(ctx) = audio_ctx {
                    call_method0(&ctx, "close");
                }
                stop_tracks(&stream);
                if let Some(shared) = weak.upgrade() {
                    shared.failed(attempt, "couldn't start MediaRecorder".into());
                }
                return;
            }

            {
                let mut guard = inner_task.borrow_mut();
                if guard.cancelled {
                    drop(guard);
                    clear_recorder_handlers(&recorder);
                    clear_track_ended(&stream);
                    if let Some(id) = meter_interval {
                        window.clear_interval_with_handle(id);
                    }
                    if let Some(ctx) = audio_ctx {
                        call_method0(&ctx, "close");
                    }
                    if recorder_state_str(&recorder) != "inactive" {
                        call_method0(&recorder, "stop");
                    }
                    stop_tracks(&stream);
                    return;
                }
                if let Some(mime) = actual_mime {
                    guard.mime = mime;
                }
                guard.stream = Some(stream);
                guard.recorder = Some(recorder);
                guard.audio_ctx = audio_ctx;
                guard.meter_interval = meter_interval;
                guard.on_data = Some(on_data);
                guard.on_error = Some(on_error);
                guard.on_track_ended = Some(on_track_ended);
                guard.on_meter_tick = on_meter_tick;
                guard.resume_clock();
            }

            if let Some(shared) = weak.upgrade() {
                shared.began(attempt);
            }
        });

        Ok(Session(Some(inner)))
    }

    fn start_analyser_meter(
        window: &web_sys::Window,
        stream: &JsValue,
        inner: std::rc::Weak<RefCell<WebSessionInner>>,
        weak: std::sync::Weak<Shared>,
        attempt: Attempt,
    ) -> (Option<JsValue>, Option<i32>, Option<Closure<dyn FnMut()>>) {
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
        let cb = Closure::<dyn FnMut()>::new(move || {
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
                    shared.metered(attempt, meter.level());
                }
            }
        });
        let interval_ms = Recorder::METER_INTERVAL.as_millis() as i32;
        let handle = window
            .set_interval_with_callback_and_timeout_and_arguments_0(cb.as_ref().unchecked_ref(), interval_ms)
            .ok();
        (Some(ctx), handle, Some(cb))
    }

    pub(crate) fn pause(session: &Session) {
        if let Some(inner) = &session.0
            && let Ok(mut guard) = inner.try_borrow_mut()
        {
            guard.pause_clock();
            if let Some(recorder) = &guard.recorder
                && recorder_state_str(recorder) == "recording"
            {
                call_method0(recorder, "pause");
            }
        }
    }

    pub(crate) fn resume(session: &Session) {
        if let Some(inner) = &session.0
            && let Ok(mut guard) = inner.try_borrow_mut()
        {
            if let Some(recorder) = &guard.recorder
                && recorder_state_str(recorder) == "paused"
            {
                call_method0(recorder, "resume");
            }
            guard.resume_clock();
        }
    }

    pub(crate) fn stop(mut session: Session) -> Result<StoppedDevice, String> {
        let Some(inner) = session.0.take() else {
            return Err("the recording already ended".into());
        };
        let duration = inner.borrow().current_elapsed();
        let _retired = begin_graceful_stop(&inner);

        let mut guard = inner.borrow_mut();
        let parts = js_sys::Array::new();
        for chunk in guard.chunks.drain(..) {
            parts.push(&chunk);
        }
        let bag = web_sys::BlobPropertyBag::new();
        bag.set_type(&guard.mime);
        let blob = web_sys::Blob::new_with_blob_sequence_and_options(parts.as_ref(), &bag)
            .map_err(|_| "couldn't assemble recorded audio Blob".to_owned())?;
        let url = web_sys::Url::create_object_url_with_blob(&blob)
            .map_err(|_| "couldn't create object URL for recorded audio".to_owned())?;
        Ok(StoppedDevice { duration, path: Some(PathBuf::from(url)) })
    }

    pub(crate) fn finish(mut session: Session) {
        if let Some(inner) = session.0.take() {
            let _retired = begin_graceful_stop(&inner);
        }
    }

    pub(crate) fn cancel(mut session: Session) {
        if let Some(inner) = session.0.take()
            && let Ok(mut guard) = inner.try_borrow_mut()
        {
            guard.chunks.clear();
            let _retired = guard.detach_recorder_and_tracks();
        }
    }
}

#[cfg(all(target_arch = "wasm32", target_os = "unknown", feature = "web-video"))]
pub(super) use dom::{
    IS_SUPPORTED, Session, cancel, finish, pause, permission, preflight, request_permission,
    resume, start, stop,
};