//! Unit tests for [`AudioOutputDevice`], [`list_audio_output_devices`],
//! [`list_audio_output_devices_async`], [`AudioOutputSpec::device_id`], [`FakeAudioDevices`],
//! Linux PulseAudio/ALSA output filtering, and web `audiooutput` parsing.

use super::input::linux_sources::{AlsaHintRecord, PA_ERR_NOENTITY};
use super::output_devices::{
    PulseSinkQuery, PulseSinkRecord, build_alsa_output_devices, classify_linux_open_failure,
    normalize_output_devices, parse_web_output_devices, pulse_sink_param,
    select_linux_output_devices,
};
use super::{
    AudioBackend, AudioEvent, AudioInputDevice, AudioOutput, AudioOutputDevice, AudioOutputError,
    AudioOutputSpec, AudioOutputState, ClockFn, MAX_CHANNELS, MAX_SAMPLE_RATE, MIN_CHANNELS,
    MIN_SAMPLE_RATE, OpenedSink, SampleFormat, SinkDevice, SinkError, list_audio_input_devices,
    list_audio_output_devices, list_audio_output_devices_async, swap_headless_audio_for_thread,
};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

struct FakeGuard {
    _fake: super::FakeAudioDevicesGuard,
    prev_headless: Option<bool>,
}

impl FakeGuard {
    fn install(fake: &super::FakeAudioDevices) -> Self {
        let prev_headless = swap_headless_audio_for_thread(Some(true));
        let _fake = fake.install();
        Self { _fake, prev_headless }
    }
}

impl Drop for FakeGuard {
    fn drop(&mut self) {
        let _prev = swap_headless_audio_for_thread(self.prev_headless);
    }
}

fn wait_until(label: &str, mut cond: impl FnMut() -> bool) {
    let deadline = rune_core::time::now() + Duration::from_secs(3);
    while rune_core::time::now() < deadline {
        if cond() {
            return;
        }
        std::thread::sleep(Duration::from_millis(2));
    }
    panic!("timed out waiting for: {label}");
}

#[test]
fn normalize_output_devices_deduplicates_clamps_and_sorts_default_first() {
    let devices = normalize_output_devices(vec![
        AudioOutputDevice::new("  \0 ", "Ignored", true, 2, 48_000),
        AudioOutputDevice::new("usb-dac", "usb-dac", false, 0, 0),
        AudioOutputDevice::new("usb-dac\0 ", "  USB DAC ", false, 12, 999_999),
        AudioOutputDevice::new("hdmi", "HDMI Display", true, 2, 4_000),
        AudioOutputDevice::new("built-in", "Built-in Speakers", true, 4, 44_100),
        AudioOutputDevice::new("bt", "airpods", false, 2, 48_000),
    ]);

    assert_eq!(devices.len(), 4);
    assert_eq!(devices[0].id(), "hdmi");
    assert!(devices[0].is_default());
    assert_eq!(devices[0].sample_rate(), MIN_SAMPLE_RATE);
    assert_eq!(devices.iter().filter(|d| d.is_default()).count(), 1);

    assert_eq!(devices[1].id(), "bt");
    assert_eq!(devices[1].name(), "airpods");
    assert_eq!(devices[2].id(), "built-in");
    assert_eq!(devices[3].id(), "usb-dac");
    assert_eq!(devices[3].name(), "USB DAC");
    assert_eq!(devices[3].channels(), 2);
    assert_eq!(devices[3].sample_rate(), 48_000);

    let clamped = AudioOutputDevice::new("wide", "Wide", false, 32, 1_000_000);
    assert_eq!(clamped.channels(), MAX_CHANNELS);
    assert_eq!(clamped.sample_rate(), MAX_SAMPLE_RATE);
}

#[test]
fn fake_audio_devices_lists_sync_and_async_and_restores_on_uninstall() {
    let fake = super::FakeAudioDevices::new()
        .output(AudioOutputDevice::new("spk", "Speakers", false, 2, 44_100))
        .output(AudioOutputDevice::new("hp", "Headphones", true, 2, 96_000))
        .input(AudioInputDevice::new("mic", "Desk Mic", true, 1, 48_000));
    let _guard = FakeGuard::install(&fake);

    let outputs = list_audio_output_devices();
    assert_eq!(outputs.len(), 2);
    assert_eq!(outputs[0].id(), "hp");
    assert!(outputs[0].is_default());
    assert_eq!(outputs[1].id(), "spk");

    let inputs = list_audio_input_devices();
    assert_eq!(inputs.len(), 1);
    assert_eq!(inputs[0].id(), "mic");

    let received = Arc::new(Mutex::new(None));
    let slot = received.clone();
    list_audio_output_devices_async(move |res| {
        *slot.lock().unwrap() = Some(res);
    });
    assert_eq!(received.lock().unwrap().take().unwrap().unwrap(), outputs);

    assert!(fake.set_default_output(Some("spk")));
    assert!(!fake.set_default_output(Some("nonexistent")));
    let updated = list_audio_output_devices();
    assert_eq!(updated[0].id(), "spk");
    assert!(updated[0].is_default());

    assert!(fake.remove_output("hp"));
    assert!(!fake.remove_output("hp"));
    assert_eq!(list_audio_output_devices().len(), 1);
}

#[test]
fn fake_audio_devices_open_selects_default_or_explicit_and_rejects_missing() {
    let fake = super::FakeAudioDevices::new().outputs([
        AudioOutputDevice::new("spk", "Speakers", false, 4, 44_100),
        AudioOutputDevice::new("dac", "USB DAC", true, 2, 96_000),
    ]);
    let _guard = FakeGuard::install(&fake);

    // Invalid spec still fails before device lookup.
    assert!(matches!(
        AudioOutput::open(AudioOutputSpec::new(SampleFormat::F32, 0, 2)),
        Err(AudioOutputError::InvalidSpec(_))
    ));

    // Unpinned (and whitespace-only device_id) selects the default output and negotiates its format.
    let default_out = AudioOutput::open(
        AudioOutputSpec::new(SampleFormat::F32, 48_000, 1)
            .device_id("   \0 ")
            .negotiate_format(true),
    )
    .unwrap();
    assert_eq!(default_out.backend(), AudioBackend::Silent);
    assert_eq!(default_out.device_id(), None);
    assert_eq!(default_out.sample_rate(), 96_000);
    assert_eq!(default_out.channels(), 2);

    // Explicit device_id binds to that device and records its ID.
    let pinned = AudioOutput::open(
        AudioOutputSpec::new(SampleFormat::F32, 48_000, 2)
            .device_id(" spk ")
            .negotiate_format(true),
    )
    .unwrap();
    assert_eq!(pinned.device_id().as_deref(), Some("spk"));
    assert_eq!(pinned.sample_rate(), 44_100);
    assert_eq!(pinned.channels(), 4);

    // Unknown device fails with DeviceNotFound.
    assert_eq!(
        AudioOutput::open(AudioOutputSpec::new(SampleFormat::F32, 48_000, 2).device_id("missing"))
            .unwrap_err(),
        AudioOutputError::DeviceNotFound("missing".to_owned())
    );

    // Removing the device makes subsequent opens fail with DeviceNotFound and disconnects active pinned stream.
    let pcm = vec![0.0_f32; 4_096];
    let _written = pinned.push_f32(&pcm).unwrap();
    pinned.play();
    assert!(fake.remove_output("spk"));
    assert_eq!(
        AudioOutput::open(AudioOutputSpec::new(SampleFormat::F32, 48_000, 2).device_id("spk"))
            .unwrap_err(),
        AudioOutputError::DeviceNotFound("spk".to_owned())
    );
    wait_until("pinned stream transitions to DeviceLost on removal", || {
        matches!(pinned.state(), AudioOutputState::DeviceLost(_))
    });
    assert!(
        pinned
            .take_events()
            .iter()
            .any(|ev| matches!(ev, AudioEvent::DeviceLost(msg) if msg.contains("spk")))
    );

    // Empty catalog rejects default open cleanly.
    fake.set_outputs([]);
    assert!(matches!(
        AudioOutput::open(AudioOutputSpec::new(SampleFormat::I16, 48_000, 2)),
        Err(AudioOutputError::DeviceNotFound(_))
    ));
}

#[test]
fn fake_audio_devices_guard_restores_previous_on_drop_and_panic() {
    let outer = super::FakeAudioDevices::new()
        .output(AudioOutputDevice::new("outer", "Outer", true, 2, 48_000));
    let inner = super::FakeAudioDevices::new()
        .output(AudioOutputDevice::new("inner", "Inner", true, 2, 44_100));

    assert!(super::fake_devices::installed_fake().is_none());
    {
        let _outer_guard = outer.install();
        assert_eq!(list_audio_output_devices()[0].id(), "outer");
        {
            let _inner_guard = inner.install();
            assert_eq!(list_audio_output_devices()[0].id(), "inner");
        }
        assert_eq!(list_audio_output_devices()[0].id(), "outer");

        let panicked = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let _panic_guard = inner.install();
            assert_eq!(list_audio_output_devices()[0].id(), "inner");
            panic!("simulated failure");
        }));
        assert!(panicked.is_err());
        assert_eq!(list_audio_output_devices()[0].id(), "outer");
    }
    assert!(super::fake_devices::installed_fake().is_none());
}

#[test]
fn pinned_stream_disconnects_before_play_and_while_paused() {
    let fake = super::FakeAudioDevices::new().outputs([
        AudioOutputDevice::new("spk", "Speakers", true, 2, 48_000),
        AudioOutputDevice::new("hp", "Headphones", false, 2, 48_000),
    ]);
    let _guard = FakeGuard::install(&fake);

    // 1) Removed before `play()` starts (initial `Paused` state).
    let before_play = AudioOutput::open(
        AudioOutputSpec::new(SampleFormat::F32, 48_000, 2).device_id("hp"),
    )
    .unwrap();
    assert_eq!(before_play.state(), AudioOutputState::Paused);
    assert!(fake.remove_output("hp"));
    wait_until("pinned stream before play transitions to DeviceLost", || {
        matches!(before_play.state(), AudioOutputState::DeviceLost(_))
    });
    assert!(
        before_play
            .take_events()
            .iter()
            .any(|ev| matches!(ev, AudioEvent::DeviceLost(msg) if msg.contains("hp")))
    );

    // 2) Removed while parked in `Paused` after playback began.
    fake.add_output(AudioOutputDevice::new("hp", "Headphones", false, 2, 48_000));
    let while_paused = AudioOutput::open(
        AudioOutputSpec::new(SampleFormat::F32, 48_000, 2).device_id("hp"),
    )
    .unwrap();
    let _written = while_paused.push_f32(&[0.0_f32; 4_096]).unwrap();
    while_paused.play();
    while_paused.pause();
    assert_eq!(while_paused.state(), AudioOutputState::Paused);
    std::thread::sleep(Duration::from_millis(20));
    assert!(fake.remove_output("hp"));
    wait_until("paused pinned stream transitions to DeviceLost", || {
        matches!(while_paused.state(), AudioOutputState::DeviceLost(_))
    });
    assert!(
        while_paused
            .take_events()
            .iter()
            .any(|ev| matches!(ev, AudioEvent::DeviceLost(msg) if msg.contains("hp")))
    );

    // 3) Removed while `Playing` idle with an empty buffer (parked waiting for audio).
    fake.add_output(AudioOutputDevice::new("hp", "Headphones", false, 2, 48_000));
    let idle_playing = AudioOutput::open(
        AudioOutputSpec::new(SampleFormat::F32, 48_000, 2).device_id("hp"),
    )
    .unwrap();
    idle_playing.play();
    std::thread::sleep(Duration::from_millis(20));
    assert!(fake.remove_output("hp"));
    wait_until("idle playing pinned stream transitions to DeviceLost", || {
        matches!(idle_playing.state(), AudioOutputState::DeviceLost(_))
    });
    assert!(
        idle_playing
            .take_events()
            .iter()
            .any(|ev| matches!(ev, AudioEvent::DeviceLost(msg) if msg.contains("hp")))
    );
}

#[test]
fn pinned_stream_reports_device_lost_instead_of_rebinding() {
    struct RebindOnceSink(bool);
    impl SinkDevice for RebindOnceSink {
        fn backend(&self) -> AudioBackend {
            AudioBackend::Silent
        }
        fn write(&mut self, _pcm: &[u8]) -> Result<usize, SinkError> {
            if !self.0 {
                self.0 = true;
                return Err(SinkError::Rebind("unplugged".to_owned()));
            }
            Ok(0)
        }
        fn latency_frames(&mut self) -> Result<u64, SinkError> {
            Ok(0)
        }
        fn flush(&mut self) -> Result<(), SinkError> {
            Ok(())
        }
    }

    let reopen_called = Arc::new(AtomicBool::new(false));
    let reopen_flag = reopen_called.clone();
    let clock: ClockFn = Arc::new(rune_core::time::now);
    let spec = AudioOutputSpec::new(SampleFormat::F32, 48_000, 2)
        .device_id("usb-headset")
        .validate()
        .unwrap();
    let reopen = Arc::new(move |_: &super::ReopenSpec| -> Result<OpenedSink, AudioOutputError> {
        reopen_flag.store(true, Ordering::SeqCst);
        Err(AudioOutputError::OpenFailed("should not reopen".to_owned()))
    });

    let out = AudioOutput::from_device_with_reopen(spec, Box::new(RebindOnceSink(false)), reopen, clock)
        .unwrap();
    let _written = out.push_f32(&[0.0_f32; 256]).unwrap();
    out.play();
    wait_until("pinned sink becomes DeviceLost", || {
        matches!(out.state(), AudioOutputState::DeviceLost(_))
    });
    assert!(!reopen_called.load(Ordering::SeqCst));
    assert!(matches!(
        out.take_events().as_slice(),
        [AudioEvent::DeviceLost(reason)] if reason == "unplugged"
    ));
}

#[test]
fn linux_output_filtering_and_error_classification() {
    let query = PulseSinkQuery {
        default_sink: Some("alsa_output.usb".to_owned()),
        sinks: vec![
            PulseSinkRecord {
                name: "alsa_output.pci".to_owned(),
                description: Some("Built-in Audio".to_owned()),
                channels: 2,
                sample_rate: 48_000,
            },
            PulseSinkRecord {
                name: "alsa_output.usb".to_owned(),
                description: Some("USB Headphones".to_owned()),
                channels: 2,
                sample_rate: 96_000,
            },
        ],
    };
    let pulse_devs = normalize_output_devices(select_linux_output_devices(Ok(query), || {
        panic!("ALSA fallback should not run when PulseAudio returned sinks")
    }));
    assert_eq!(pulse_devs.len(), 2);
    assert_eq!(pulse_devs[0].id(), "alsa_output.usb");
    assert!(pulse_devs[0].is_default());

    let alsa_devs = normalize_output_devices(build_alsa_output_devices([
        AlsaHintRecord {
            name: "default".to_owned(),
            description: Some("Default Output\nExtra line".to_owned()),
            ioid: None,
        },
        AlsaHintRecord {
            name: "hw:0,1".to_owned(),
            description: Some("Mic Only".to_owned()),
            ioid: Some("Input".to_owned()),
        },
        AlsaHintRecord {
            name: "null".to_owned(),
            description: Some("Discard".to_owned()),
            ioid: Some("Output".to_owned()),
        },
        AlsaHintRecord {
            name: "hw:1,0".to_owned(),
            description: Some("USB DAC".to_owned()),
            ioid: Some("Output".to_owned()),
        },
    ]));
    assert_eq!(alsa_devs.len(), 2);
    assert_eq!(alsa_devs[0].id(), "default");
    assert_eq!(alsa_devs[0].name(), "Default Output");
    assert_eq!(alsa_devs[1].id(), "hw:1,0");

    assert_eq!(pulse_sink_param(None), None);
    assert_eq!(pulse_sink_param(Some("")), None);
    assert_eq!(pulse_sink_param(Some("default")), None);
    assert_eq!(pulse_sink_param(Some("@DEFAULT_SINK@")), None);
    assert_eq!(pulse_sink_param(Some(" alsa_output.usb ")).as_deref(), Some("alsa_output.usb"));

    assert_eq!(
        classify_linux_open_failure(Some("gone"), PA_ERR_NOENTITY, "no entity", false, "err"),
        AudioOutputError::DeviceNotFound("gone".to_owned())
    );
    assert_eq!(
        classify_linux_open_failure(Some("hw:9,0"), 0, "no pulse", true, "No such device"),
        AudioOutputError::DeviceNotFound("hw:9,0".to_owned())
    );
    assert_eq!(
        classify_linux_open_failure(None, PA_ERR_NOENTITY, "p", true, "a"),
        AudioOutputError::OpenFailed("PulseAudio: p; ALSA: a".to_owned())
    );
}

#[test]
fn parse_web_output_devices_filters_audiooutput_and_marks_default() {
    let devices = parse_web_output_devices([
        ("audioinput".to_owned(), "mic-1".to_owned(), "Mic".to_owned()),
        ("videoinput".to_owned(), "cam-1".to_owned(), "Cam".to_owned()),
        ("audiooutput".to_owned(), "".to_owned(), "".to_owned()),
        ("audiooutput".to_owned(), "spk-2".to_owned(), "Monitor".to_owned()),
        ("audiooutput".to_owned(), "default".to_owned(), "Default - Speakers".to_owned()),
    ]);
    assert_eq!(devices.len(), 2);
    assert_eq!(devices[0].id(), "default");
    assert!(devices[0].is_default());
    assert_eq!(devices[0].name(), "Default - Speakers");
    assert_eq!(devices[1].id(), "spk-2");
    assert!(!devices[1].is_default());
}

#[test]
fn list_audio_output_devices_is_safe_and_normalized() {
    let devices = list_audio_output_devices();
    assert!(devices.iter().filter(|d| d.is_default()).count() <= 1);
    for dev in &devices {
        assert!(!dev.id().is_empty());
        assert!(!dev.name().is_empty());
        assert!((MIN_CHANNELS..=MAX_CHANNELS).contains(&dev.channels()));
        assert!((MIN_SAMPLE_RATE..=MAX_SAMPLE_RATE).contains(&dev.sample_rate()));
    }
}

#[test]
fn player_supports_output_device_matches_target_capabilities() {
    let supported = crate::Player::supports_output_device();
    #[cfg(any(
        all(target_os = "macos", feature = "macos-media"),
        all(target_os = "windows", feature = "windows-media"),
        target_os = "linux"
    ))]
    assert!(supported);
    #[cfg(not(any(
        all(target_os = "macos", feature = "macos-media"),
        all(target_os = "windows", feature = "windows-media"),
        target_os = "linux",
        all(target_arch = "wasm32", target_os = "unknown", feature = "web-audio")
    )))]
    assert!(!supported);
    #[cfg(all(target_arch = "wasm32", target_os = "unknown", feature = "web-audio"))]
    let _ = supported;
}
