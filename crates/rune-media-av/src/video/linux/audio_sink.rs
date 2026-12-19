//! Pure-Rust GStreamer audio output sink normalization and factory selection for Linux `Player`.

#![forbid(unsafe_code)]

use std::ffi::CStr;

/// GStreamer audio sink element family used to route `Player` playback to a chosen Linux device.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum GstAudioSinkKind {
    /// PulseAudio sink (`pulsesink`, also handles PipeWire via `pipewire-pulse`).
    Pulse,
    /// Native PipeWire sink (`pipewiresink`).
    PipeWire,
    /// ALSA PCM sink (`alsasink`).
    Alsa,
}

impl GstAudioSinkKind {
    /// GStreamer element factory name passed to `gst_element_factory_make`.
    pub(super) const fn factory_name(self) -> &'static CStr {
        match self {
            Self::Pulse => c"pulsesink",
            Self::PipeWire => c"pipewiresink",
            Self::Alsa => c"alsasink",
        }
    }

    /// Ordered string property names specifying the target output device on this sink element.
    pub(super) const fn device_properties(self) -> &'static [&'static CStr] {
        match self {
            Self::Pulse | Self::Alsa => &[c"device"],
            Self::PipeWire => &[c"target-object", c"path"],
        }
    }
}

const ALSA_PREFIXES: &[&str] = &[
    "hw:",
    "plughw:",
    "sysdefault:",
    "default:",
    "front:",
    "rear:",
    "center_lfe:",
    "side:",
    "surround21:",
    "surround40:",
    "surround41:",
    "surround50:",
    "surround51:",
    "surround71:",
    "iec958:",
    "spdif:",
    "hdmi:",
    "dmix:",
    "dshare:",
    "dsnoop:",
    "asym:",
    "modem:",
    "phoneline:",
    "usbstream:",
    "a52:",
    "dca:",
];

const ALSA_EXACT: &[&str] = &[
    "sysdefault",
    "pulse",
    "pipewire",
    "front",
    "rear",
    "center_lfe",
    "side",
    "iec958",
    "spdif",
    "hdmi",
    "dmix",
    "dshare",
    "dsnoop",
    "jack",
    "oss",
];

const PULSE_FIRST: &[GstAudioSinkKind] = &[
    GstAudioSinkKind::Pulse,
    GstAudioSinkKind::PipeWire,
    GstAudioSinkKind::Alsa,
];

const ALSA_FIRST: &[GstAudioSinkKind] = &[GstAudioSinkKind::Alsa, GstAudioSinkKind::Pulse];

/// Normalizes a requested Linux audio output device ID for GStreamer sink routing.
///
/// Maps `None`, empty/whitespace-only strings, `"default"`, and `"@DEFAULT_SINK@"` to `None` so
/// `playbin` / `playbin3` keeps its default audio sink, and strips interior NUL bytes.
pub(super) fn normalize_gst_audio_device(device_id: Option<&str>) -> Option<String> {
    crate::audio::pulse_sink_param(device_id)
}

/// Returns `true` when `device_id` matches an ALSA PCM identifier returned by `snd_device_name_hint`
/// rather than a PulseAudio / PipeWire sink name (such as `alsa_output.pci-...`).
pub(super) fn is_alsa_device_id(device_id: &str) -> bool {
    ALSA_EXACT.contains(&device_id) || ALSA_PREFIXES.iter().any(|p| device_id.starts_with(p))
}

/// Returns the ordered GStreamer sink factories to try for a normalized non-default `device_id`.
pub(super) fn gst_audio_sink_candidates(device_id: &str) -> &'static [GstAudioSinkKind] {
    if is_alsa_device_id(device_id) {
        ALSA_FIRST
    } else {
        PULSE_FIRST
    }
}

/// Attempts to instantiate and configure the first available GStreamer audio sink for `device_id`.
pub(super) fn select_gst_audio_sink_with<E>(
    device_id: &str,
    mut try_make: impl FnMut(GstAudioSinkKind) -> Result<E, String>,
) -> Result<E, String> {
    let mut errors = Vec::new();
    for &kind in gst_audio_sink_candidates(device_id) {
        match try_make(kind) {
            Ok(sink) => return Ok(sink),
            Err(err) => errors.push(format!("{}: {err}", kind.factory_name().to_string_lossy())),
        }
    }
    Err(format!(
        "could not open GStreamer audio sink for device '{device_id}' ({})",
        errors.join("; ")
    ))
}

#[cfg(test)]
mod tests {
    use super::super::super::phases::Item;
    use super::super::super::{Control, Kind, MediaSource, Meta};
    use super::super::state::{DecodedFrame, LinuxMediaHost, run_linux_turn};
    use super::*;
    use rune_core::time::Instant;
    use std::time::Duration;

    #[test]
    fn normalize_maps_default_and_blank_to_none_and_strips_nuls() {
        assert_eq!(normalize_gst_audio_device(None), None);
        assert_eq!(normalize_gst_audio_device(Some("")), None);
        assert_eq!(normalize_gst_audio_device(Some("   ")), None);
        assert_eq!(normalize_gst_audio_device(Some("default")), None);
        assert_eq!(normalize_gst_audio_device(Some("@DEFAULT_SINK@")), None);
        assert_eq!(
            normalize_gst_audio_device(Some("  alsa_output.pci\0-0.stereo  ")),
            Some("alsa_output.pci-0.stereo".to_owned())
        );
    }

    #[test]
    fn candidates_prefer_pulse_for_pulse_names_and_alsa_for_alsa_pcm_names() {
        assert_eq!(
            gst_audio_sink_candidates("alsa_output.pci-0000_00_1f.3.analog-stereo"),
            &[GstAudioSinkKind::Pulse, GstAudioSinkKind::PipeWire, GstAudioSinkKind::Alsa]
        );
        assert_eq!(
            gst_audio_sink_candidates("bluez_output.AA_BB_CC_DD_EE_FF.1"),
            &[GstAudioSinkKind::Pulse, GstAudioSinkKind::PipeWire, GstAudioSinkKind::Alsa]
        );
        for alsa_id in [
            "hw:0,0",
            "plughw:CARD=PCH,DEV=0",
            "sysdefault:CARD=Device",
            "front:CARD=PCH,DEV=0",
            "hdmi:CARD=NVidia,DEV=0",
            "sysdefault",
            "pipewire",
            "pulse",
        ] {
            assert_eq!(
                gst_audio_sink_candidates(alsa_id),
                &[GstAudioSinkKind::Alsa, GstAudioSinkKind::Pulse],
                "unexpected candidate order for {alsa_id}"
            );
        }
    }

    #[test]
    fn selector_falls_back_in_order_and_reports_factories_on_failure() {
        let mut tried = Vec::new();
        let chosen = select_gst_audio_sink_with("alsa_output.usb-dac", |kind| {
            tried.push(kind);
            if kind == GstAudioSinkKind::PipeWire {
                Ok("pw-sink")
            } else {
                Err("missing".to_owned())
            }
        })
        .expect("pipewiresink fallback succeeds");
        assert_eq!(chosen, "pw-sink");
        assert_eq!(tried, vec![GstAudioSinkKind::Pulse, GstAudioSinkKind::PipeWire]);

        let err = select_gst_audio_sink_with::<()>("hw:1,0", |_| Err("absent".to_owned()))
            .expect_err("all candidates missing");
        assert!(err.contains("hw:1,0"));
        assert!(err.contains("alsasink"));
        assert!(err.contains("pulsesink"));
        assert_eq!(GstAudioSinkKind::Pulse.device_properties(), &[c"device"]);
        assert_eq!(GstAudioSinkKind::Alsa.device_properties(), &[c"device"]);
        assert_eq!(
            GstAudioSinkKind::PipeWire.device_properties(),
            &[c"target-object", c"path"]
        );
    }

    #[derive(Default)]
    struct RoutingHost {
        running: bool,
        started_device: Option<Option<String>>,
        device_updates: Vec<Option<String>>,
    }

    impl LinuxMediaHost for RoutingHost {
        fn has_worker(&self) -> bool {
            self.running
        }
        fn start_worker(
            &mut self,
            _source: &MediaSource,
            _headers: &[(String, String)],
            _kind: Kind,
            _video_only: bool,
            _muted: bool,
            _volume: f32,
            output_device: Option<&str>,
        ) -> Result<(), String> {
            self.running = true;
            self.started_device = Some(output_device.map(str::to_owned));
            Ok(())
        }
        fn stop_worker(&mut self) {
            self.running = false;
        }
        fn item(&self) -> Item {
            Item::Ready
        }
        fn meta(&self) -> Option<Meta> {
            Some(Meta { duration: 10.0, size: None, frame: None, sound: true })
        }
        fn set_muted(&mut self, _muted: bool) {}
        fn set_volume(&mut self, _volume: f32) {}
        fn set_output_device(&mut self, device_id: Option<&str>) {
            self.device_updates.push(device_id.map(str::to_owned));
        }
        fn seek_to(&mut self, _at: f64, _exact: bool, _rate: f32) {}
        fn set_rate(&mut self, _rate: f32) {}
        fn restart(&mut self, _rate: f32) {}
        fn current_time(&self) -> f64 {
            0.0
        }
        fn seeking(&self) -> bool {
            false
        }
        fn ended(&self) -> bool {
            false
        }
        fn note_pulled(&mut self, _now: Instant) {}
        fn take_frame(
            &mut self,
            _alloc_id: &mut dyn FnMut() -> u64,
        ) -> Option<(DecodedFrame, f64, u64)> {
            None
        }
        fn push_frame(&mut self, _frame: DecodedFrame, _frame_id: u64) -> Result<(), String> {
            Ok(())
        }
    }

    #[test]
    fn run_linux_turn_forwards_initial_and_updated_output_device() {
        let mut ctl = Control { kind: Kind::Audio, muted: false, volume: 1.0, ..Control::default() };
        ctl.set_output_device(Some("alsa_output.dac"));
        let source = MediaSource::Url("https://example.com/clip.ogg".into());
        let mut host = RoutingHost::default();
        let t0 = rune_core::time::now();

        let _active = run_linux_turn(&mut ctl, &source, &[], &mut host, t0, false);
        assert_eq!(host.started_device, Some(Some("alsa_output.dac".to_owned())));
        assert_eq!(host.device_updates, vec![Some("alsa_output.dac".to_owned())]);

        // Unchanged turn emits no duplicate update.
        let _active =
            run_linux_turn(&mut ctl, &source, &[], &mut host, t0 + Duration::from_millis(16), false);
        assert_eq!(host.device_updates.len(), 1);

        // Switching to a new sink and back to system default forwards both updates.
        ctl.set_output_device(Some("hw:0,0"));
        let _active =
            run_linux_turn(&mut ctl, &source, &[], &mut host, t0 + Duration::from_millis(32), false);
        ctl.set_output_device(None);
        let _active =
            run_linux_turn(&mut ctl, &source, &[], &mut host, t0 + Duration::from_millis(48), false);
        assert_eq!(
            host.device_updates,
            vec![
                Some("alsa_output.dac".to_owned()),
                Some("hw:0,0".to_owned()),
                None,
            ]
        );
    }
}
