use super::*;
use crate::recorder::Recorder;
use super::ring::MAX_INPUT_BUFFER_SAMPLES;
use super::super::{MAX_CHANNELS, MAX_SAMPLE_RATE, MIN_CHANNELS, MIN_SAMPLE_RATE};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

#[test]
fn loopback_config_defaults_false_and_resolves_pulse_monitor_sources() {
    use super::linux_sources::{
        PA_INVALID_INDEX, PulseQuery, PulseSourceRecord, resolve_pulse_loopback_source,
    };

    assert!(!AudioInputConfig::default().validate().unwrap().loopback);
    assert!(AudioInputConfig::default().loopback(true).validate().unwrap().loopback);

    let query = PulseQuery {
        default_source: Some("mic.0".into()),
        sources: vec![
            PulseSourceRecord {
                name: "mic.0".into(),
                description: None,
                channels: 1,
                sample_rate: 48_000,
                monitor_of_sink: PA_INVALID_INDEX,
                monitor_of_sink_name: None,
            },
            PulseSourceRecord {
                name: "speakers.custom_mon".into(),
                description: None,
                channels: 2,
                sample_rate: 48_000,
                monitor_of_sink: 1,
                monitor_of_sink_name: Some("speakers".into()),
            },
        ],
    };

    assert_eq!(
        resolve_pulse_loopback_source(None, Some("speakers"), Some(&query)).as_deref(),
        Some("speakers.custom_mon")
    );
    assert_eq!(
        resolve_pulse_loopback_source(None, Some("hdmi"), Some(&query)).as_deref(),
        Some("hdmi.monitor")
    );
    assert_eq!(
        resolve_pulse_loopback_source(None, None, Some(&query)).as_deref(),
        Some("speakers.custom_mon")
    );
    assert_eq!(
        resolve_pulse_loopback_source(Some("speakers"), None, Some(&query)).as_deref(),
        Some("speakers.custom_mon")
    );
    assert_eq!(
        resolve_pulse_loopback_source(Some("speakers.custom_mon"), None, Some(&query)).as_deref(),
        Some("speakers.custom_mon")
    );
    assert_eq!(resolve_pulse_loopback_source(None, None, None), None);
}
#[test]
fn device_normalization_cleans_dedupes_and_sorts_default_first() {
    let raw = vec![
        AudioInputDevice {
            id: "  ".into(),
            name: "Empty ID".into(),
            is_default: true,
            channels: 1,
            sample_rate: 48_000,
        },
        AudioInputDevice {
            id: "usb-mic\0 ".into(),
            name: "  USB Studio Mic ".into(),
            is_default: false,
            channels: 0,
            sample_rate: 0,
        },
        AudioInputDevice {
            id: "builtin".into(),
            name: "".into(),
            is_default: true,
            channels: 16,
            sample_rate: 999_999,
        },
        // Duplicate of usb-mic with is_default=true; builtin was already default so only one
        // default remains, and duplicate does not create a second entry.
        AudioInputDevice {
            id: "usb-mic".into(),
            name: "USB Studio Mic".into(),
            is_default: true,
            channels: 2,
            sample_rate: 44_100,
        },
        AudioInputDevice {
            id: "aux-in".into(),
            name: "Aux Line In".into(),
            is_default: false,
            channels: 2,
            sample_rate: 1_000,
        },
    ];

    let devices = normalize_input_devices(raw);
    assert_eq!(devices.len(), 3);
    // Exactly one default, sorted first.
    assert_eq!(devices.iter().filter(|d| d.is_default()).count(), 1);
    assert!(devices[0].is_default());
    assert_eq!(devices[0].id(), "usb-mic");
    assert_eq!(devices[0].name(), "USB Studio Mic");
    assert_eq!(devices[0].channels(), DEFAULT_INPUT_CHANNELS);
    assert_eq!(devices[0].sample_rate(), DEFAULT_INPUT_SAMPLE_RATE);

    // Remaining devices sorted alphabetically by display name.
    assert_eq!(devices[1].id(), "aux-in");
    assert_eq!(devices[1].sample_rate(), MIN_SAMPLE_RATE);
    assert_eq!(devices[2].id(), "builtin");
    assert_eq!(devices[2].name(), "builtin");
    assert_eq!(devices[2].channels(), MAX_CHANNELS);
    assert_eq!(devices[2].sample_rate(), MAX_SAMPLE_RATE);
}

#[test]
fn config_validation_rejects_out_of_range_parameters() {
    assert!(matches!(
        AudioInputStream::open_silent(AudioInputConfig::new(0, 1)),
        Err(AudioInputError::InvalidConfig(_))
    ));
    assert!(matches!(
        AudioInputStream::open_silent(AudioInputConfig::new(48_000, 0)),
        Err(AudioInputError::InvalidConfig(_))
    ));
    assert!(matches!(
        AudioInputStream::open_silent(AudioInputConfig::new(48_000, 9)),
        Err(AudioInputError::InvalidConfig(_))
    ));
    assert!(matches!(
        AudioInputStream::open_silent(AudioInputConfig::default().buffer_capacity_samples(0)),
        Err(AudioInputError::InvalidConfig(_))
    ));

    // Blank device IDs normalize to None (default device).
    let stream = AudioInputStream::open_silent(AudioInputConfig::default().device_id("  \0 ")).unwrap();
    assert_eq!(stream.device_id(), None);
}

#[test]
fn silent_stream_lifecycle_and_idempotent_stop() {
    let cfg = AudioInputConfig::new(44_100, 2)
        .device_id("virtual-mic")
        .buffer_duration(Duration::from_millis(100));
    let stream = AudioInputStream::open_silent(cfg).unwrap();
    assert_eq!(stream.sample_rate(), 44_100);
    assert_eq!(stream.channels(), 2);
    assert_eq!(stream.device_id().as_deref(), Some("virtual-mic"));
    assert!(stream.is_running());
    assert_eq!(stream.state(), AudioInputState::Running);
    assert_eq!(stream.available_samples(), 0);
    assert_eq!(stream.rms_level(), 0.0);
    assert_eq!(stream.peak_level(), 0.0);
    assert_eq!(stream.level(), Level::SILENT);

    let mut buf = [1.0f32; 16];
    assert_eq!(stream.try_read_samples(&mut buf), 0);

    stream.stop();
    assert!(!stream.is_running());
    assert_eq!(stream.state(), AudioInputState::Stopped);
    // Repeated stop is a safe no-op.
    stream.stop();
    assert_eq!(stream.state(), AudioInputState::Stopped);
}

#[test]
fn synthetic_stream_delivers_samples_backpressure_and_meters() {
    let wakes = Arc::new(AtomicUsize::new(0));
    let wakes_ref = Arc::clone(&wakes);
    let cfg = AudioInputConfig::new(48_000, 1)
        .buffer_capacity_samples(64)
        .waker(Arc::new(move || {
            wakes_ref.fetch_add(1, Ordering::SeqCst);
        }));
    let (stream, feeder) = AudioInputStream::open_synthetic(cfg).unwrap();
    assert!(feeder.is_active());
    assert_eq!(stream.capacity_samples(), 64);

    // Push 480 frames of a 1 kHz sine at amplitude 0.5 -> overflows 64-sample ring.
    let pushed = feeder.push_sine(1_000.0, 0.5, 480);
    assert_eq!(pushed, 480);
    assert_eq!(stream.available_samples(), 64);
    assert_eq!(stream.dropped_samples(), 480 - 64);
    assert!(wakes.load(Ordering::SeqCst) >= 1);

    // RMS of a full-cycle sine at amplitude 0.5 is 0.5 / sqrt(2) ~= 0.3536.
    let rms = stream.rms_level();
    let peak = stream.peak_level();
    assert!((rms - 0.3536).abs() < 0.02, "rms={rms}");
    assert!((peak - 0.5).abs() < 0.02, "peak={peak}");
    assert!(stream.level().meter() > 0.5, "meter={}", stream.level().meter());

    // Drain ring buffer cleanly.
    let mut read_buf = [0.0f32; 64];
    assert_eq!(stream.try_read_samples(&mut read_buf), 64);
    assert_eq!(stream.available_samples(), 0);
    assert!(read_buf.iter().any(|&s| s.abs() > 0.4));

    // Stopping resets meters to silent and rejects further synthetic pushes.
    stream.stop();
    assert!(!feeder.is_active());
    assert_eq!(stream.rms_level(), 0.0);
    assert_eq!(stream.peak_level(), 0.0);
    assert_eq!(stream.level(), Level::SILENT);
    assert_eq!(feeder.push_samples(&[0.5, 0.5]), 0);
}

#[test]
fn callback_runs_outside_locks_and_can_stop_without_deadlock() {
    let received = Arc::new(AtomicUsize::new(0));
    let received_ref = Arc::clone(&received);
    let (stream, feeder) = AudioInputStream::open_synthetic(AudioInputConfig::new(48_000, 1)).unwrap();
    let stream_in_cb = stream.clone();
    stream.set_callback(Some(Arc::new(move |samples: &[f32]| {
        received_ref.fetch_add(samples.len(), Ordering::SeqCst);
        assert!(stream_in_cb.rms_level() > 0.0);
        let mut scratch = [0.0f32; 8];
        let _ = stream_in_cb.try_read_samples(&mut scratch);
        stream_in_cb.stop();
    })));

    assert_eq!(feeder.push_samples(&[0.25, -0.25, 0.25, -0.25]), 4);
    assert_eq!(received.load(Ordering::SeqCst), 4);
    assert_eq!(stream.state(), AudioInputState::Stopped);
    // Subsequent pushes are ignored once stopped.
    assert_eq!(feeder.push_samples(&[0.5, 0.5]), 0);
    assert_eq!(received.load(Ordering::SeqCst), 4);
}

#[test]
fn synthetic_disconnect_and_drop_teardown() {
    let (stream, feeder) = AudioInputStream::open_synthetic(AudioInputConfig::default()).unwrap();
    feeder.push_samples(&[0.5; 16]);
    assert!(stream.rms_level() > 0.4);

    feeder.disconnect("microphone unplugged");
    assert_eq!(stream.state(), AudioInputState::DeviceLost("microphone unplugged".into()));
    assert!(!stream.is_running());
    assert_eq!(stream.rms_level(), 0.0);
    assert_eq!(feeder.push_samples(&[0.5; 16]), 0);

    // Drop last clone -> feeder becomes inactive.
    let (stream2, feeder2) = AudioInputStream::open_synthetic(AudioInputConfig::default()).unwrap();
    assert!(feeder2.is_active());
    drop(stream2);
    assert!(!feeder2.is_active());
    assert_eq!(feeder2.push_samples(&[0.5; 4]), 0);
}

#[test]
fn recorder_device_id_builder_preserves_existing_api() {
    let rec = Recorder::to_file("voice-note.wav").device_id("  usb-mic-1\0 ");
    assert_eq!(rec.selected_device_id().as_deref(), Some("usb-mic-1"));

    let rec_default = rec.device_id("   ");
    assert_eq!(rec_default.selected_device_id(), None);
}

#[test]
fn list_audio_input_devices_is_safe_and_normalized() {
    let devices = list_audio_input_devices();
    assert!(devices.iter().filter(|d| d.is_default()).count() <= 1);
    for dev in &devices {
        assert!(!dev.id().is_empty());
        assert!(!dev.name().is_empty());
        assert!((MIN_CHANNELS..=MAX_CHANNELS).contains(&dev.channels()));
        assert!((MIN_SAMPLE_RATE..=MAX_SAMPLE_RATE).contains(&dev.sample_rate()));
    }
}

#[test]
fn buffer_duration_is_builder_order_independent_and_saturates_extreme_durations() {
    let a = AudioInputConfig::default()
        .buffer_duration(Duration::from_millis(500))
        .sample_rate(16_000)
        .channels(2);
    let b = AudioInputConfig::default()
        .sample_rate(16_000)
        .channels(2)
        .buffer_duration(Duration::from_millis(500));
    let sa = AudioInputStream::open_silent(a).unwrap();
    let sb = AudioInputStream::open_silent(b).unwrap();
    // 0.5 s at 16 kHz stereo = 8_000 frames * 2 channels = 16_000 samples (not 24_000).
    assert_eq!(sa.capacity_samples(), 16_000);
    assert_eq!(sb.capacity_samples(), 16_000);

    // Extreme durations saturate at MAX_INPUT_BUFFER_SAMPLES instead of wrapping modulo 2^64.
    let huge = AudioInputConfig::new(192_000, 8).buffer_duration(Duration::MAX);
    let shuge = AudioInputStream::open_silent(huge).unwrap();
    assert_eq!(shuge.capacity_samples(), MAX_INPUT_BUFFER_SAMPLES);

    // Zero duration clamps to one whole frame (`channels` samples).
    let tiny = AudioInputConfig::new(16_000, 2).buffer_duration(Duration::ZERO);
    let stiny = AudioInputStream::open_silent(tiny).unwrap();
    assert_eq!(stiny.capacity_samples(), 2);
}

#[test]
fn push_captured_catches_panics_in_callback_and_waker_without_losing_samples() {
    let cb_calls = Arc::new(AtomicUsize::new(0));
    let cb_calls_ref = Arc::clone(&cb_calls);
    let wake_calls = Arc::new(AtomicUsize::new(0));
    let wake_calls_ref = Arc::clone(&wake_calls);

    let cfg = AudioInputConfig::new(48_000, 2)
        .on_samples(move |_samples| {
            let n = cb_calls_ref.fetch_add(1, Ordering::SeqCst);
            if n == 0 {
                panic!("boom in user audio callback");
            }
        })
        .waker(Arc::new(move || {
            let n = wake_calls_ref.fetch_add(1, Ordering::SeqCst);
            if n == 0 {
                panic!("boom in user waker");
            }
        }));

    let (stream, feeder) = AudioInputStream::open_synthetic(cfg).unwrap();
    assert_eq!(feeder.push_samples(&[0.25, -0.25, 0.5, -0.5]), 4);
    assert!(stream.is_running());
    assert_eq!(cb_calls.load(Ordering::SeqCst), 1);
    // Even though the callback panicked, the waker still ran and samples remain buffered.
    assert_eq!(wake_calls.load(Ordering::SeqCst), 1);
    assert_eq!(stream.available_samples(), 4);

    // Subsequent pushes continue normally without any poisoned/stuck state.
    assert_eq!(feeder.push_samples(&[0.1, -0.1]), 2);
    assert_eq!(cb_calls.load(Ordering::SeqCst), 2);
    assert_eq!(wake_calls.load(Ordering::SeqCst), 2);
    assert_eq!(stream.available_samples(), 6);

    // Panicking waker on disconnect / stop is also caught cleanly.
    let wake_panic = Arc::new(move || panic!("boom on state transition"));
    stream.set_waker(wake_panic);
    feeder.disconnect("unplugged");
    assert_eq!(stream.state(), AudioInputState::DeviceLost("unplugged".into()));
}
