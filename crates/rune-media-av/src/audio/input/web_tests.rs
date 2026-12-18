use super::web::{
    PcmConverter, WORKLET_PROCESSOR_JS, WORKLET_PROCESSOR_NAME, classify_web_input_error,
    parse_web_input_devices,
};
use super::{AudioInputConfig, AudioInputError, AudioInputStream};
use std::sync::{Arc, Mutex};

#[test]
fn classify_web_input_error_maps_dom_exceptions() {
    assert!(matches!(
        classify_web_input_error("NotAllowedError", "denied", "getUserMedia"),
        AudioInputError::PermissionDenied(ref m) if m.contains("denied")
    ));
    assert!(matches!(
        classify_web_input_error("PermissionDeniedError", "", "getUserMedia"),
        AudioInputError::PermissionDenied(_)
    ));
    assert!(matches!(
        classify_web_input_error("SecurityError", "insecure", "getUserMedia"),
        AudioInputError::PermissionDenied(ref m) if m.contains("HTTPS")
    ));
    assert!(matches!(
        classify_web_input_error("NotFoundError", "no mic", "getUserMedia"),
        AudioInputError::DeviceNotFound(_)
    ));
    assert!(matches!(
        classify_web_input_error("OverconstrainedError", "deviceId", "getUserMedia"),
        AudioInputError::DeviceNotFound(_)
    ));
    assert!(matches!(
        classify_web_input_error("NotReadableError", "busy", "getUserMedia"),
        AudioInputError::OpenFailed(ref m) if m.contains("in use")
    ));
    assert!(matches!(
        classify_web_input_error("SecurityError", "CSP", "addModule"),
        AudioInputError::OpenFailed(ref m) if m.contains("Content-Security-Policy")
    ));
    assert!(matches!(
        classify_web_input_error("AbortError", "blocked", "addModule"),
        AudioInputError::OpenFailed(ref m) if m.contains("Content-Security-Policy")
    ));
}

#[test]
fn parse_web_input_devices_filters_audioinput_and_marks_default() {
    let parsed = parse_web_input_devices(vec![
        ("audiooutput".into(), "spk-1".into(), "Speakers".into()),
        ("videoinput".into(), "cam-1".into(), "Camera".into()),
        ("audioinput".into(), "".into(), "".into()),
        ("audioinput".into(), "usb-1".into(), "USB Mic".into()),
        (
            "audioinput".into(),
            "default".into(),
            "Default - Built-in Mic".into(),
        ),
        ("audioinput".into(), "usb-1".into(), "USB Mic".into()),
    ]);
    assert_eq!(parsed.len(), 2);
    assert!(parsed[0].is_default());
    assert_eq!(parsed[0].id(), "default");
    assert_eq!(parsed[0].name(), "Default - Built-in Mic");
    assert!(!parsed[1].is_default());
    assert_eq!(parsed[1].id(), "usb-1");
}

#[test]
fn pcm_converter_downmixes_upmixes_and_sanitizes() {
    let mut mono = PcmConverter::new(48_000, 48_000, 1);
    let out = mono.convert(&[0.5, -0.25, f32::NAN, 1.0, 0.2], 2);
    assert_eq!(out, &[0.125, 0.5]);

    let mut stereo = PcmConverter::new(48_000, 48_000, 2);
    assert_eq!(stereo.convert(&[0.5, -0.5], 1), &[0.5, 0.5, -0.5, -0.5]);

    let mut padded = PcmConverter::new(48_000, 48_000, 3);
    assert_eq!(padded.convert(&[0.25, 0.75], 2), &[0.25, 0.75, 0.0]);
}

#[test]
fn pcm_converter_resamples_across_chunk_boundaries_without_drift() {
    // 48 kHz -> 16 kHz (3:1) across three 128-frame stereo chunks = 384 -> 128 exact mono frames.
    let mut down = PcmConverter::new(48_000, 16_000, 1);
    let mut collected = Vec::new();
    for chunk_idx in 0..3usize {
        let mut stereo = Vec::with_capacity(128 * 2);
        for f in 0..128usize {
            let v = (chunk_idx * 128 + f) as f32;
            stereo.push(v);
            stereo.push(v);
        }
        collected.extend_from_slice(down.convert(&stereo, 2));
    }
    assert_eq!(collected.len(), 128);
    for (i, &v) in collected.iter().enumerate() {
        assert!((v - (i * 3) as f32).abs() < 1e-4, "idx {i}: got {v}");
    }

    // 16 kHz -> 48 kHz (1:3) linear interpolation stays continuous across chunk boundary.
    let mut up = PcmConverter::new(16_000, 48_000, 1);
    let mut ramp = Vec::new();
    ramp.extend_from_slice(up.convert(&[1.0, 4.0], 1));
    ramp.extend_from_slice(up.convert(&[7.0, 10.0], 1));
    assert_eq!(ramp.len(), 10);
    for (i, &v) in ramp.iter().enumerate() {
        assert!((v - (i + 1) as f32).abs() < 1e-4, "idx {i}: got {v}");
    }
}

#[test]
fn worklet_processor_script_registers_expected_name() {
    assert!(
        WORKLET_PROCESSOR_JS.contains(&format!("registerProcessor(\"{WORKLET_PROCESSOR_NAME}\""))
    );
    assert!(WORKLET_PROCESSOR_JS.contains("extends AudioWorkletProcessor"));
    assert!(WORKLET_PROCESSOR_JS.contains("this.port.postMessage"));
}

#[test]
fn open_async_rejects_invalid_config_and_list_async_returns_ok_off_web() {
    let err_slot = Arc::new(Mutex::new(None));
    let err_ref = Arc::clone(&err_slot);
    AudioInputStream::open_async(AudioInputConfig::new(0, 1), move |res| {
        *err_ref.lock().unwrap() = Some(res.err());
    });
    assert!(matches!(
        err_slot.lock().unwrap().take(),
        Some(Some(AudioInputError::InvalidConfig(_)))
    ));

    #[cfg(not(all(target_arch = "wasm32", target_os = "unknown", not(target_feature = "atomics"), feature = "web-audio")))]
    {
        use super::list_audio_input_devices_async;
        let devs_slot = Arc::new(Mutex::new(None));
        let devs_ref = Arc::clone(&devs_slot);
        list_audio_input_devices_async(move |res| {
            *devs_ref.lock().unwrap() = Some(res);
        });
        assert!(devs_slot.lock().unwrap().take().unwrap().is_ok());
    }
}

#[test]
fn worklet_script_and_resume_state_enforce_bounds_and_first_wins() {
    use super::web::{
        AckGuard, MAX_IN_FLIGHT, RESUME_TIMEOUT_MS, ResumeState, dropped_output_samples,
    };

    assert_eq!(MAX_IN_FLIGHT, 16);
    assert_eq!(RESUME_TIMEOUT_MS, 3_000);
    assert!(WORKLET_PROCESSOR_JS.contains("_maxInFlight = 16"));
    assert!(WORKLET_PROCESSOR_JS.contains("_credits"));
    assert!(WORKLET_PROCESSOR_JS.contains("\"ack\""));

    assert!(matches!(
        classify_web_input_error("TimeoutError", "after 3000 ms", "resume"),
        AudioInputError::OpenFailed(ref m) if m.contains("timed out") && m.contains("3000 ms")
    ));
    assert!(matches!(
        classify_web_input_error("TimeoutError", "", "other"),
        AudioInputError::OpenFailed(ref m) if m.contains("timed out")
    ));

    let mut st = ResumeState::default();
    assert!(!st.should_clear_timer() && !st.needs_teardown());
    assert!(!st.settle(ResumeState::Pending));
    assert!(st.settle(ResumeState::TimedOut));
    assert!(!st.settle(ResumeState::Resolved));
    assert!(st.should_clear_timer() && st.needs_teardown());

    let mut ok = ResumeState::Pending;
    assert!(ok.settle(ResumeState::Resolved));
    assert!(!ok.settle(ResumeState::Cancelled));
    assert!(ok.should_clear_timer() && !ok.needs_teardown());

    let mut cancel = ResumeState::Pending;
    assert!(cancel.settle(ResumeState::Cancelled));
    assert!(cancel.needs_teardown());

    let mut rej = ResumeState::Pending;
    assert!(rej.settle(ResumeState::Rejected));
    assert!(rej.needs_teardown());

    let mut sched = ResumeState::Pending;
    assert!(sched.settle(ResumeState::ScheduleFailed));
    assert!(!sched.settle(ResumeState::Resolved));
    assert!(!sched.settle(ResumeState::TimedOut));
    assert!(!sched.settle(ResumeState::Rejected));
    assert!(!sched.settle(ResumeState::Cancelled));
    assert!(sched.needs_teardown());
    assert!(!sched.should_clear_timer());

    // AckGuard: drop (malformed early return) sends once via on_drop; send() sends once and disarms.
    let mut events = Vec::new();
    {
        let _malformed = AckGuard::new(Some("port-a"), |p| events.push((p, "plain")));
    }
    assert_eq!(events, vec![("port-a", "plain")]);

    let mut events2 = Vec::new();
    {
        let valid = AckGuard::new(Some("port-b"), |_| unreachable!("send must disarm drop"));
        valid.send(|p| events2.push((p, "with-buf")));
    }
    assert_eq!(events2, vec![("port-b", "with-buf")]);

    drop(AckGuard::new(None::<&str>, |_| {
        unreachable!("None port must not ack")
    }));
    let none_guard = AckGuard::new(None::<&str>, |_| unreachable!("None port must not ack"));
    none_guard.send(|_| unreachable!("None port must not ack"));

    // dropped_output_samples scales input frames by out_rate / in_rate (rounded) before channels.
    assert_eq!(dropped_output_samples(384, 48_000, 16_000, 1), 128);
    assert_eq!(dropped_output_samples(384, 48_000, 16_000, 2), 256);
    assert_eq!(dropped_output_samples(128, 48_000, 16_000, 1), 43);
    assert_eq!(dropped_output_samples(128, 16_000, 48_000, 1), 384);
    assert_eq!(dropped_output_samples(128, 16_000, 48_000, 2), 768);
    assert_eq!(dropped_output_samples(128, 48_000, 48_000, 2), 256);
    assert_eq!(dropped_output_samples(128, 0, 16_000, 2), 256);
    assert_eq!(dropped_output_samples(128, 48_000, 0, 2), 0);
    assert_eq!(dropped_output_samples(0, 48_000, 16_000, 2), 0);
    assert_eq!(
        dropped_output_samples(u64::MAX, 16_000, 48_000, 1),
        u64::MAX
    );
    assert_eq!(
        dropped_output_samples(u64::MAX, 48_000, 48_000, 2),
        u64::MAX
    );
}
