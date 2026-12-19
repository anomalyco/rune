//! Web (`wasm32`) microphone recording via browser `navigator.mediaDevices.getUserMedia` and
//! `MediaRecorder` (`audio/webm;codecs=opus` -> `audio/webm` -> `audio/mp4` fallback), with live
//! `AnalyserNode` metering and clean track/listener teardown through `js_sys::Reflect` so zero
//! unstable `web-sys` features are required.

use super::{MicPermission, RecordFormat, RecorderError};

#[cfg(all(target_arch = "wasm32", target_os = "unknown", feature = "web-video"))]
mod session;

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

/// Maps a rejected `getUserMedia` DOMException `name` and `message` to a typed [`RecorderError`].
pub(super) fn classify_get_user_media_recorder_error(name: &str, message: &str) -> RecorderError {
    let msg = classify_get_user_media_error(name, message);
    match name.trim() {
        "NotAllowedError" | "PermissionDeniedError" | "SecurityError" => {
            RecorderError::PermissionDenied(msg)
        }
        "NotFoundError" | "DevicesNotFoundError" | "OverconstrainedError" => {
            RecorderError::DeviceNotFound(msg)
        }
        _ => RecorderError::Backend(msg),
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
    use super::session::{
        RetiredClosures, STOP_TIMEOUT_MS, StopDisposition, TIMESLICE_MS, WebSessionInner,
        assemble_blob_url, call_method0, cancel_meter, clear_recorder_handlers, clear_track_ended,
        get_media_devices, get_media_recorder_ctor, is_mime_supported, js_error_name_and_message,
        recorder_state_str, retire_later, start_analyser_meter, stop_tracks,
    };
    use super::{classify_get_user_media_recorder_error, map_permission_state, select_web_mime_type};
    use crate::recorder::control::{StopOutcome, StoppedDevice};
    use crate::recorder::{MicPermission, Options, RecorderError, Shared};
    use rune_core::machine::Attempt;
    use rune_core::time::web_timers;
    use std::cell::{Cell, RefCell};
    use std::path::{Path, PathBuf};
    use std::rc::Rc;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicU8, Ordering};
    use wasm_bindgen::closure::Closure;
    use wasm_bindgen::{JsCast, JsValue};

    pub(crate) const IS_SUPPORTED: bool = true;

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

    /// Assembles the final `Blob` strictly inside `MediaRecorder::onstop` (or its bounded timeout
    /// fallback) after the final `dataavailable` chunk has arrived, then tears down handlers and
    /// delivers the finalized `blob:` URL to [`Shared`].
    fn complete_pending_stop(inner: &Rc<RefCell<WebSessionInner>>, timed_out: bool) {
        let outcome = inner.try_borrow_mut().ok().map(|mut g| {
            let g = &mut *g;
            let disposition = g.stop_disposition.take();
            let duration = g.current_elapsed();
            let has_receiver = match &disposition {
                Some(StopDisposition::Stop { shared, .. })
                | Some(StopDisposition::Interrupted { shared, .. }) => shared.strong_count() > 0,
                None => false,
            };
            let blob_result = if !has_receiver {
                Err("the recording already ended".to_owned())
            } else if timed_out && g.chunks.is_empty() {
                Err("the recorder didn't stop".to_owned())
            } else {
                assemble_blob_url(&mut g.chunks, &g.mime)
            };
            let retired = g.detach_recorder_and_tracks();
            (disposition, duration, blob_result, retired)
        });
        let Some((disposition, duration, blob_result, retired)) = outcome else {
            return;
        };
        retire_later(retired);
        deliver_stop_disposition(disposition, duration, blob_result);
    }

    fn deliver_stop_disposition(
        disposition: Option<StopDisposition>,
        duration: f64,
        blob_result: Result<PathBuf, String>,
    ) {
        match disposition {
            Some(StopDisposition::Stop { shared, attempt }) => {
                if let Some(shared) = shared.upgrade() {
                    let result = blob_result
                        .map(|url| StoppedDevice { duration, path: Some(url), bytes: None })
                        .map_err(RecorderError::Backend);
                    shared.stopped(attempt, result);
                }
            }
            Some(StopDisposition::Interrupted { shared, attempt, reason }) => {
                if let Some(shared) = shared.upgrade() {
                    shared.interrupted_with_path(
                        attempt,
                        RecorderError::DeviceLost(reason),
                        duration,
                        blob_result.ok(),
                    );
                }
            }
            None => {}
        }
    }

    /// Stops an active `MediaRecorder` while keeping `ondataavailable` attached until `onstop`
    /// fires so the final `dataavailable` chunk is included in the `Blob` assembled inside
    /// `onstop`. Both `onstop` and its fallback timeout capture only `Weak<RefCell<WebSessionInner>>`
    /// so zero `Rc` cycle exists even if `onstop` never fires.
    ///
    /// Returns `(true, retired)` when `onstop` is in flight and will deliver `disposition`, or
    /// `(false, retired)` when the recorder was already inactive or `stop()` threw synchronously.
    fn begin_graceful_stop(
        inner: &Rc<RefCell<WebSessionInner>>,
        disposition: StopDisposition,
    ) -> (bool, RetiredClosures) {
        let (recorder_to_stop, mut retired) = {
            let mut guard = inner.borrow_mut();
            guard.cancelled = true;
            guard.pause_clock();
            let meter_cb = guard.stop_metering();
            let track_cb = guard.detach_track_ended();

            if guard.stop_pending {
                guard.stop_disposition = Some(disposition);
                return (
                    true,
                    RetiredClosures {
                        _on_meter_tick: meter_cb,
                        _on_track_ended: track_cb,
                        ..RetiredClosures::default()
                    },
                );
            }

            match guard.recorder.clone() {
                Some(recorder) if recorder_state_str(&recorder) != "inactive" => {
                    guard.stop_pending = true;
                    guard.stop_disposition = Some(disposition);

                    let state = Rc::downgrade(inner);
                    let on_stop = Closure::<dyn FnMut(JsValue)>::new(move |_ev: JsValue| {
                        if let Some(inner) = state.upgrade() {
                            complete_pending_stop(&inner, false);
                        }
                    });
                    js_sys::Reflect::set(&recorder, &JsValue::from_str("onstop"), on_stop.as_ref()).ok();
                    guard.on_stop = Some(on_stop);

                    if let Some(window) = web_sys::window() {
                        let timeout_state = Rc::downgrade(inner);
                        let active = Rc::new(Cell::new(true));
                        let cb_active = Rc::clone(&active);
                        let on_timeout = Closure::<dyn FnMut()>::new(move || {
                            if cb_active.replace(false)
                                && let Some(inner) = timeout_state.upgrade()
                            {
                                complete_pending_stop(&inner, true);
                            }
                        });
                        if let Some(timer) = web_timers::set_timeout(
                            window.as_ref(),
                            on_timeout.as_ref(),
                            STOP_TIMEOUT_MS,
                        ) {
                            guard.stop_timeout = Some((timer, active));
                            guard.on_stop_timeout = Some(on_timeout);
                        }
                    }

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

        let Some(recorder) = recorder_to_stop else {
            return (false, retired);
        };

        if call_method0(&recorder, "stop").is_none() {
            retired.merge(inner.borrow_mut().detach_recorder_and_tracks());
            return (false, retired);
        }

        (true, retired)
    }

    pub(crate) struct Session(Option<Rc<RefCell<WebSessionInner>>>);

    impl Drop for Session {
        fn drop(&mut self) {
            if let Some(inner) = self.0.take()
                && let Ok(mut guard) = inner.try_borrow_mut()
            {
                let _retired = guard.detach_recorder_and_tracks();
            }
        }
    }

    #[cfg(all(target_arch = "wasm32", target_os = "unknown", not(target_feature = "atomics"), feature = "web-video"))]
    #[allow(unsafe_code)]
    // SAFETY: Browser `wasm32` without `atomics` runs single-threaded on the main thread.
    unsafe impl Send for Session {}

    pub(crate) fn preflight() -> Result<(), RecorderError> {
        let (window, _, _) = get_media_devices().map_err(RecorderError::Unsupported)?;
        get_media_recorder_ctor(&window).map_err(RecorderError::Unsupported)?;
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
                rune_core::web_promise::spawn_local(async move {
                    if let Ok(status) = rune_core::web_promise::JsFuture::from(promise).await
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
        rune_core::web_promise::spawn_local(async move {
            match rune_core::web_promise::JsFuture::from(promise).await {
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
        path: Option<&Path>,
        opts: &Options,
    ) -> Result<Session, RecorderError> {
        if path.is_none() {
            return Err(RecorderError::Unsupported(
                "in-memory recording isn't supported on web; use Recorder::to_file".into(),
            ));
        }
        if opts.max_duration.is_some() {
            return Err(RecorderError::Unsupported(
                "max_duration isn't supported on web; browser MediaRecorder does not expose sample-exact duration caps".into(),
            ));
        }
        let (window, media_devices, get_user_media) = get_media_devices().map_err(RecorderError::Unsupported)?;
        let media_recorder_ctor = get_media_recorder_ctor(&window).map_err(RecorderError::Unsupported)?;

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
                classify_get_user_media_recorder_error(&name, &msg)
            })?
            .dyn_into::<js_sys::Promise>()
            .map_err(|_| RecorderError::Backend("getUserMedia did not return a Promise".to_owned()))?;

        let inner = Rc::new(RefCell::new(WebSessionInner::new(fallback_mime)));
        let inner_weak = Rc::downgrade(&inner);
        let weak = Arc::downgrade(shared);
        let chosen_mime_owned = chosen_mime.map(str::to_owned);

        rune_core::web_promise::spawn_local(async move {
            let stream = match rune_core::web_promise::JsFuture::from(promise).await {
                Ok(stream) => stream,
                Err(err) => {
                    let (name, msg) = js_error_name_and_message(&err);
                    if name == "NotAllowedError" || name == "PermissionDeniedError" {
                        store_permission(MicPermission::Denied);
                    }
                    if let Some(shared) = weak.upgrade() {
                        shared.failed(attempt, classify_get_user_media_recorder_error(&name, &msg));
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
                    shared.failed(attempt, RecorderError::Unsupported("browser window is unavailable".into()));
                }
                return;
            };
            let ctor = match get_media_recorder_ctor(&window) {
                Ok(c) => c,
                Err(e) => {
                    stop_tracks(&stream);
                    if let Some(shared) = weak.upgrade() {
                        shared.failed(attempt, RecorderError::Unsupported(e));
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
                        shared.failed(attempt, RecorderError::Backend(detail));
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
                    let reason = if msg.is_empty() {
                        "browser MediaRecorder encountered an error".into()
                    } else {
                        format!("browser MediaRecorder error: {msg}")
                    };
                    let outcome = inner.try_borrow_mut().ok().map(|mut g| {
                        let g = &mut *g;
                        let disposition = g.stop_disposition.take();
                        let was_cancelled = g.cancelled;
                        let duration = g.current_elapsed();
                        let preserve_partial = match &disposition {
                            Some(StopDisposition::Stop { .. }) => false,
                            Some(StopDisposition::Interrupted { shared, .. }) => shared.strong_count() > 0,
                            None => !was_cancelled && weak_err.strong_count() > 0,
                        };
                        let partial_url = if preserve_partial && !g.chunks.is_empty() {
                            assemble_blob_url(&mut g.chunks, &g.mime).ok()
                        } else {
                            None
                        };
                        let retired = g.detach_recorder_and_tracks();
                        (disposition, was_cancelled, duration, partial_url, retired)
                    });
                    let Some((disposition, was_cancelled, duration, partial_url, retired)) = outcome else {
                        return;
                    };
                    retire_later(retired);
                    match disposition {
                        Some(StopDisposition::Stop { shared, attempt }) => {
                            if let Some(shared) = shared.upgrade() {
                                shared.stopped(attempt, Err(RecorderError::Backend(reason)));
                            }
                        }
                        Some(StopDisposition::Interrupted { shared, attempt, reason: orig_reason }) => {
                            if let Some(shared) = shared.upgrade() {
                                shared.interrupted_with_path(
                                    attempt,
                                    RecorderError::DeviceLost(orig_reason),
                                    duration,
                                    partial_url,
                                );
                            }
                        }
                        None if !was_cancelled => {
                            if let Some(shared) = weak_err.upgrade() {
                                shared.interrupted_with_path(
                                    attempt,
                                    RecorderError::Backend(reason),
                                    duration,
                                    partial_url,
                                );
                            }
                        }
                        None => {}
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
                    let disposition = StopDisposition::Interrupted {
                        shared: weak_end.clone(),
                        attempt,
                        reason: "the microphone went away".into(),
                    };
                    let (in_flight, retired) = begin_graceful_stop(&inner, disposition);
                    retire_later(retired);
                    if !in_flight {
                        let url = inner.try_borrow_mut().ok().and_then(|mut g| {
                            let g = &mut *g;
                            assemble_blob_url(&mut g.chunks, &g.mime).ok()
                        });
                        if let Some(shared) = weak_end.upgrade() {
                            shared.interrupted_with_path(
                                attempt,
                                RecorderError::DeviceLost("the microphone went away".into()),
                                duration,
                                url,
                            );
                        }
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
                cancel_meter(meter_interval, on_meter_tick);
                if let Some(ctx) = audio_ctx {
                    call_method0(&ctx, "close");
                }
                stop_tracks(&stream);
                if let Some(shared) = weak.upgrade() {
                    shared.failed(attempt, RecorderError::Backend("couldn't start MediaRecorder".into()));
                }
                return;
            }

            {
                let mut guard = inner_task.borrow_mut();
                if guard.cancelled {
                    drop(guard);
                    clear_recorder_handlers(&recorder);
                    clear_track_ended(&stream);
                    cancel_meter(meter_interval, on_meter_tick);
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

    pub(crate) fn stop(shared: &Arc<Shared>, attempt: Attempt, mut session: Session) -> StopOutcome {
        let Some(inner) = session.0.clone() else {
            return StopOutcome::Ready(Err(RecorderError::Backend("the recording already ended".into())));
        };
        let disposition = StopDisposition::Stop {
            shared: Arc::downgrade(shared),
            attempt,
        };
        let (in_flight, _retired) = begin_graceful_stop(&inner, disposition);
        if in_flight {
            // Keep `session` alive in `Shared.pending_stop` until `onstop` builds the final
            // `Blob` after the final `dataavailable` chunk arrives (or until `Recorder` drops).
            return StopOutcome::Pending(session);
        }

        // Recorder was already inactive (or `stop()` threw): assemble buffered chunks now.
        let _ = session.0.take();
        let mut guard = inner.borrow_mut();
        let guard = &mut *guard;
        let duration = guard.current_elapsed();
        let result = assemble_blob_url(&mut guard.chunks, &guard.mime)
            .map(|url| StoppedDevice { duration, path: Some(url), bytes: None })
            .map_err(RecorderError::Backend);
        StopOutcome::Ready(result)
    }

    pub(crate) fn finish(mut session: Session) {
        if let Some(inner) = session.0.take()
            && let Ok(mut guard) = inner.try_borrow_mut()
        {
            guard.chunks.clear();
            let _retired = guard.detach_recorder_and_tracks();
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