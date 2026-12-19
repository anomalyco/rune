use super::devices::normalize_input_devices;
use super::linux_sources::{
    AlsaHintRecord, PA_ERR_NOENTITY, PA_INVALID_INDEX, PulseOpenError, PulseQuery,
    PulseSourceRecord, build_alsa_devices, build_pulse_devices, classify_open_failure,
    pulse_device_param, resolved_pulse_device_id, select_linux_devices,
};
use super::{AudioInputDevice, AudioInputError};
use std::cell::Cell;

fn real_source(name: &str, desc: Option<&str>, channels: u16, sample_rate: u32) -> PulseSourceRecord {
    PulseSourceRecord {
        name: name.to_owned(),
        description: desc.map(str::to_owned),
        channels,
        sample_rate,
        monitor_of_sink: PA_INVALID_INDEX,
        monitor_of_sink_name: None,
    }
}

fn monitor_source(name: &str, sink_index: u32, sink_name: Option<&str>) -> PulseSourceRecord {
    PulseSourceRecord {
        name: name.to_owned(),
        description: Some(format!("Monitor of {name}")),
        channels: 2,
        sample_rate: 48_000,
        monitor_of_sink: sink_index,
        monitor_of_sink_name: sink_name.map(str::to_owned),
    }
}

#[test]
fn pulse_sources_exclude_monitors_and_mark_default_first() {
    let query = PulseQuery {
        default_source: Some("alsa_input.pci-0000_07_00.6.analog-stereo".into()),
        sources: vec![
            monitor_source(
                "alsa_output.pci-0000_07_00.6.analog-stereo.monitor",
                0,
                Some("alsa_output.pci-0000_07_00.6.analog-stereo"),
            ),
            // Monitor flagged only by `monitor_of_sink_name` (even if index is invalid).
            monitor_source("hdmi.monitor", PA_INVALID_INDEX, Some("hdmi-sink")),
            // Monitor flagged only by `monitor_of_sink != PA_INVALID_INDEX`.
            monitor_source("bt.monitor", 4, None),
            real_source(
                "alsa_input.usb-Blue_Yeti-00.mono-fallback",
                Some("Blue Yeti USB Microphone"),
                1,
                44_100,
            ),
            real_source(
                "alsa_input.pci-0000_07_00.6.analog-stereo",
                Some("Ryzen HD Audio Controller Analog Stereo"),
                2,
                48_000,
            ),
            // Missing description falls back to source name; 0 channels/rate normalize to defaults.
            real_source("pipewire_virtual_mic", None, 0, 0),
        ],
    };

    let (raw, saw_any) = build_pulse_devices(&query);
    assert!(saw_any);
    let devices = normalize_input_devices(raw);
    assert_eq!(devices.len(), 3);

    // Default PulseAudio/PipeWire source comes first with real display name and format.
    assert_eq!(devices[0].id(), "alsa_input.pci-0000_07_00.6.analog-stereo");
    assert_eq!(devices[0].name(), "Ryzen HD Audio Controller Analog Stereo");
    assert!(devices[0].is_default());
    assert_eq!(devices[0].channels(), 2);
    assert_eq!(devices[0].sample_rate(), 48_000);

    // Remaining non-monitor inputs sorted alphabetically by display name.
    assert_eq!(devices[1].id(), "alsa_input.usb-Blue_Yeti-00.mono-fallback");
    assert_eq!(devices[1].name(), "Blue Yeti USB Microphone");
    assert!(!devices[1].is_default());
    assert_eq!(devices[1].channels(), 1);
    assert_eq!(devices[1].sample_rate(), 44_100);

    assert_eq!(devices[2].id(), "pipewire_virtual_mic");
    assert_eq!(devices[2].name(), "pipewire_virtual_mic");
    assert!(!devices[2].is_default());
    assert_eq!(devices[2].channels(), 1);
    assert_eq!(devices[2].sample_rate(), 48_000);
}

#[test]
fn pulse_default_pointing_to_monitor_leaves_no_false_default() {
    let query = PulseQuery {
        default_source: Some("alsa_output.pci.monitor".into()),
        sources: vec![
            monitor_source("alsa_output.pci.monitor", 0, Some("alsa_output.pci")),
            real_source("mic_b", Some("Studio Mic B"), 1, 48_000),
            real_source("mic_a", Some("Desk Mic A"), 1, 48_000),
        ],
    };

    let (raw, saw_any) = build_pulse_devices(&query);
    assert!(saw_any);
    let devices = normalize_input_devices(raw);
    assert_eq!(devices.len(), 2);
    assert!(devices.iter().all(|d| !d.is_default()));
    assert_eq!(devices[0].id(), "mic_a");
    assert_eq!(devices[1].id(), "mic_b");
}

#[test]
fn select_linux_devices_prefers_pulse_avoids_alsa_noise_when_only_monitors_and_falls_back_cleanly() {
    // 1. PulseAudio returns real input sources -> ALSA fallback is NOT invoked.
    let alsa_called = Cell::new(false);
    let devices = select_linux_devices(
        Ok(PulseQuery {
            default_source: Some("alsa_input.mic".into()),
            sources: vec![real_source("alsa_input.mic", Some("Built-in Mic"), 2, 48_000)],
        }),
        || {
            alsa_called.set(true);
            vec![AudioInputDevice::new("lavrate", "lavrate", false, 1, 48_000)]
        },
    );
    assert!(!alsa_called.get());
    assert_eq!(devices.len(), 1);
    assert_eq!(devices[0].id(), "alsa_input.mic");

    // 2. PulseAudio/PipeWire is running with only sink monitors (no mic attached) -> returns empty
    //    rather than leaking ALSA plugin hints.
    let alsa_called = Cell::new(false);
    let devices = select_linux_devices(
        Ok(PulseQuery {
            default_source: Some("auto_null.monitor".into()),
            sources: vec![monitor_source("auto_null.monitor", 0, Some("auto_null"))],
        }),
        || {
            alsa_called.set(true);
            vec![AudioInputDevice::new("jack", "JACK Audio Connection Kit", false, 1, 48_000)]
        },
    );
    assert!(!alsa_called.get());
    assert!(devices.is_empty());

    // 3. PulseAudio unavailable (Err) -> falls back to ALSA.
    let alsa_called = Cell::new(false);
    let devices = select_linux_devices(Err("could not load libpulse.so.0".into()), || {
        alsa_called.set(true);
        vec![AudioInputDevice::new("default", "Default ALSA Device", true, 1, 48_000)]
    });
    assert!(alsa_called.get());
    assert_eq!(devices.len(), 1);
    assert_eq!(devices[0].id(), "default");

    // 4. PulseAudio reports zero sources at all -> falls back to ALSA.
    let alsa_called = Cell::new(false);
    let devices = select_linux_devices(Ok(PulseQuery::default()), || {
        alsa_called.set(true);
        vec![AudioInputDevice::new("hw:0,0", "USB Audio", false, 1, 48_000)]
    });
    assert!(alsa_called.get());
    assert_eq!(devices.len(), 1);
    assert_eq!(devices[0].id(), "hw:0,0");
}

#[test]
fn alsa_hint_filtering_excludes_outputs_and_null_and_uses_first_description_line() {
    let devices = normalize_input_devices(build_alsa_devices([
        AlsaHintRecord {
            name: "null".into(),
            description: Some("Discard all samples".into()),
            ioid: None,
        },
        AlsaHintRecord {
            name: "hdmi:CARD=NVidia,DEV=0".into(),
            description: Some("HDMI Output".into()),
            ioid: Some("Output".into()),
        },
        AlsaHintRecord {
            name: "hw:CARD=USB,DEV=0".into(),
            description: Some("USB Mic\nDirect hardware device".into()),
            ioid: Some("Input".into()),
        },
        AlsaHintRecord {
            name: "default".into(),
            description: Some("  Default Audio Device \nExtra line".into()),
            ioid: None,
        },
    ]));

    assert_eq!(devices.len(), 2);
    assert_eq!(devices[0].id(), "default");
    assert_eq!(devices[0].name(), "Default Audio Device");
    assert!(devices[0].is_default());
    assert_eq!(devices[1].id(), "hw:CARD=USB,DEV=0");
    assert_eq!(devices[1].name(), "USB Mic");
    assert!(!devices[1].is_default());
}

#[test]
fn pulse_device_param_and_resolved_id_handle_default_aliases_and_explicit_sources() {
    assert_eq!(pulse_device_param(None), None);
    assert_eq!(pulse_device_param(Some("")), None);
    assert_eq!(pulse_device_param(Some("  \0 ")), None);
    assert_eq!(pulse_device_param(Some("default")), None);
    assert_eq!(pulse_device_param(Some("@DEFAULT_SOURCE@")), None);
    assert_eq!(
        pulse_device_param(Some(" alsa_input.pci-0000_07_00.6.analog-stereo\0 ")),
        Some("alsa_input.pci-0000_07_00.6.analog-stereo".into())
    );

    assert_eq!(
        resolved_pulse_device_id(
            Some("alsa_input.usb-mic"),
            Some("alsa_input.pci-default")
        ),
        "alsa_input.usb-mic"
    );
    assert_eq!(
        resolved_pulse_device_id(None, Some("alsa_input.pci-default")),
        "alsa_input.pci-default"
    );
    assert_eq!(
        resolved_pulse_device_id(Some("default"), Some("alsa_input.pci-default")),
        "alsa_input.pci-default"
    );
    assert_eq!(resolved_pulse_device_id(None, None), "default");
}

#[test]
fn classify_open_failure_distinguishes_missing_explicit_device_from_generic_open_error() {
    let err = classify_open_failure(
        Some("alsa_input.missing-mic"),
        PulseOpenError {
            code: PA_ERR_NOENTITY,
            message: "pa_simple_new failed: No such entity".into(),
        },
        "No such file or directory".into(),
    );
    assert_eq!(
        err,
        AudioInputError::DeviceNotFound("alsa_input.missing-mic".into())
    );

    // Default device request with NOENTITY still reports OpenFailed with both diagnostics.
    let err_default = classify_open_failure(
        None,
        PulseOpenError {
            code: PA_ERR_NOENTITY,
            message: "pa_simple_new failed: No such entity".into(),
        },
        "No such device".into(),
    );
    assert_eq!(
        err_default,
        AudioInputError::OpenFailed(
            "PulseAudio: pa_simple_new failed: No such entity; ALSA: No such device".into()
        )
    );

    // Non-NOENTITY error preserves both backend messages.
    let err_conn = classify_open_failure(
        Some("alsa_input.pci"),
        PulseOpenError {
            code: 6,
            message: "pa_simple_new failed: Connection refused".into(),
        },
        "Device or resource busy".into(),
    );
    assert_eq!(
        err_conn,
        AudioInputError::OpenFailed(
            "PulseAudio: pa_simple_new failed: Connection refused; ALSA: Device or resource busy"
                .into()
        )
    );
}

#[cfg(target_os = "linux")]
mod linux_ffi_tests {
    #![allow(unsafe_code, clippy::unwrap_used)]

    use super::*;
    use crate::audio::input::linux::{
        PA_CONTEXT_FAILED, PA_CONTEXT_READY, PA_OPERATION_CANCELLED, PA_OPERATION_RUNNING,
        PaCVolume, PaChannelMap, PaServerInfo, PaServerInfoCb, PaSinkInfoCb, PaSourceInfo,
        PaSourceInfoCb, PulseIntrospectFns, query_pulse_with_api,
    };
    use crate::audio::linux::{PA_SAMPLE_FLOAT32LE, PaSampleSpec};
    use std::ffi::{CString, c_char, c_int, c_void};
    use std::sync::Mutex;
    use std::time::Duration;

    const PA_OPERATION_DONE: c_int = 1;

    struct FakeSource {
        name: CString,
        description: Option<CString>,
        channels: u8,
        rate: u32,
        monitor_of_sink: u32,
        monitor_of_sink_name: Option<CString>,
    }

    struct FakePulseIntrospect {
        connect_rc: c_int,
        context_state: c_int,
        fail_after_connect: bool,
        cancel_sources: bool,
        source_eol_error: bool,
        never_finish: bool,
        default_source: Option<CString>,
        sources: Vec<FakeSource>,
        server_cb: Option<(PaServerInfoCb, *mut c_void)>,
        source_cb: Option<(PaSourceInfoCb, *mut c_void)>,
        server_op_state: c_int,
        source_op_state: c_int,
        mainloop_freed: usize,
        context_disconnected: usize,
        context_unreffed: usize,
        ops_cancelled: usize,
        ops_unreffed: usize,
    }

    // SAFETY: Fake callbacks run synchronously on the test thread under `INTROSPECT_LOCK`.
    unsafe impl Send for FakePulseIntrospect {}

    impl Default for FakePulseIntrospect {
        fn default() -> Self {
            Self {
                connect_rc: 0,
                context_state: 1, // PA_CONTEXT_CONNECTING
                fail_after_connect: false,
                cancel_sources: false,
                source_eol_error: false,
                never_finish: false,
                default_source: None,
                sources: Vec::new(),
                server_cb: None,
                source_cb: None,
                server_op_state: PA_OPERATION_DONE,
                source_op_state: PA_OPERATION_DONE,
                mainloop_freed: 0,
                context_disconnected: 0,
                context_unreffed: 0,
                ops_cancelled: 0,
                ops_unreffed: 0,
            }
        }
    }

    static FAKE_INTROSPECT: Mutex<Option<FakePulseIntrospect>> = Mutex::new(None);
    static INTROSPECT_LOCK: Mutex<()> = Mutex::new(());

    const ML_PTR: *mut c_void = 0x1001 as *mut c_void;
    const ML_API_PTR: *const c_void = 0x1002 as *const c_void;
    const CTX_PTR: *mut c_void = 0x1003 as *mut c_void;
    const OP_SERVER_PTR: *mut c_void = 0x1004 as *mut c_void;
    const OP_SOURCES_PTR: *mut c_void = 0x1005 as *mut c_void;

    fn with_fake_introspect<R>(
        init: FakePulseIntrospect,
        f: impl FnOnce(PulseIntrospectFns) -> R,
    ) -> (R, FakePulseIntrospect) {
        let _serial = INTROSPECT_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        *FAKE_INTROSPECT.lock().unwrap() = Some(init);
        let api = PulseIntrospectFns {
            mainloop_new: fake_ml_new,
            mainloop_free: fake_ml_free,
            mainloop_get_api: fake_ml_get_api,
            mainloop_prepare: fake_ml_prepare,
            mainloop_poll: fake_ml_poll,
            mainloop_dispatch: fake_ml_dispatch,
            context_new: fake_ctx_new,
            context_connect: fake_ctx_connect,
            context_get_state: fake_ctx_get_state,
            context_disconnect: fake_ctx_disconnect,
            context_unref: fake_ctx_unref,
            context_get_server_info: fake_ctx_get_server_info,
            context_get_source_info_list: fake_ctx_get_source_info_list,
            context_get_sink_info_list: fake_ctx_get_sink_info_list,
            operation_get_state: fake_op_get_state,
            operation_cancel: fake_op_cancel,
            operation_unref: fake_op_unref,
        };
        let out = f(api);
        let final_state = FAKE_INTROSPECT.lock().unwrap().take().unwrap();
        (out, final_state)
    }

    unsafe extern "C" fn fake_ml_new() -> *mut c_void {
        ML_PTR
    }
    unsafe extern "C" fn fake_ml_free(_m: *mut c_void) {
        if let Some(st) = FAKE_INTROSPECT.lock().unwrap().as_mut() {
            st.mainloop_freed += 1;
        }
    }
    unsafe extern "C" fn fake_ml_get_api(_m: *const c_void) -> *const c_void {
        ML_API_PTR
    }
    unsafe extern "C" fn fake_ml_prepare(_m: *mut c_void, _timeout: c_int) -> c_int {
        0
    }
    unsafe extern "C" fn fake_ml_poll(_m: *mut c_void) -> c_int {
        0
    }
    unsafe extern "C" fn fake_ml_dispatch(_m: *mut c_void) -> c_int {
        let (server_cb, source_cb, default_src, sources, cancel_sources, source_eol_error) = {
            let mut g = FAKE_INTROSPECT.lock().unwrap();
            let st = g.as_mut().unwrap();
            if st.never_finish {
                std::thread::sleep(Duration::from_millis(5));
                return 0;
            }
            if st.context_state != PA_CONTEXT_READY && st.context_state != PA_CONTEXT_FAILED {
                st.context_state = if st.fail_after_connect {
                    PA_CONTEXT_FAILED
                } else {
                    PA_CONTEXT_READY
                };
                return 1;
            }
            let srv = st.server_cb.take();
            let src = st.source_cb.take();
            if srv.is_some() {
                st.server_op_state = PA_OPERATION_DONE;
            }
            if src.is_some() {
                st.source_op_state = if st.cancel_sources {
                    PA_OPERATION_CANCELLED
                } else {
                    PA_OPERATION_DONE
                };
            }
            (
                srv,
                src,
                st.default_source.clone(),
                std::mem::take(&mut st.sources),
                st.cancel_sources,
                st.source_eol_error,
            )
        };

        if let Some((cb, userdata)) = server_cb {
            let srv = PaServerInfo {
                user_name: c"user".as_ptr(),
                host_name: c"host".as_ptr(),
                server_version: c"17.0".as_ptr(),
                server_name: c"PulseAudio (on PipeWire)".as_ptr(),
                sample_spec: PaSampleSpec { format: PA_SAMPLE_FLOAT32LE, rate: 48_000, channels: 2 },
                default_sink_name: c"alsa_output.pci".as_ptr(),
                default_source_name: default_src
                    .as_ref()
                    .map_or(std::ptr::null(), |s| s.as_ptr()),
                cookie: 1,
                channel_map: PaChannelMap { channels: 2, map: [0; 32] },
            };
            // SAFETY: Valid test `PaServerInfo` and userdata pointer.
            unsafe { cb(CTX_PTR, &srv, userdata) };
        }

        if let Some((cb, userdata)) = source_cb
            && !cancel_sources
        {
            if source_eol_error {
                    // SAFETY: Signals error via `eol = -1`.
                    unsafe { cb(CTX_PTR, std::ptr::null(), -1, userdata) };
                } else {
                    for (idx, s) in sources.iter().enumerate() {
                        let info = PaSourceInfo {
                            name: s.name.as_ptr(),
                            index: idx as u32,
                            description: s
                                .description
                                .as_ref()
                                .map_or(std::ptr::null(), |d| d.as_ptr()),
                            sample_spec: PaSampleSpec {
                                format: PA_SAMPLE_FLOAT32LE,
                                rate: s.rate,
                                channels: s.channels,
                            },
                            channel_map: PaChannelMap { channels: s.channels, map: [0; 32] },
                            owner_module: 0,
                            volume: PaCVolume { channels: s.channels, values: [0; 32] },
                            mute: 0,
                            monitor_of_sink: s.monitor_of_sink,
                            monitor_of_sink_name: s
                                .monitor_of_sink_name
                                .as_ref()
                                .map_or(std::ptr::null(), |m| m.as_ptr()),
                        };
                        // SAFETY: Valid test `PaSourceInfo` and userdata pointer.
                        unsafe { cb(CTX_PTR, &info, 0, userdata) };
                    }
                // SAFETY: Signals end-of-list via `eol = 1`.
                unsafe { cb(CTX_PTR, std::ptr::null(), 1, userdata) };
            }
        }
        1
    }

    unsafe extern "C" fn fake_ctx_new(_ml: *const c_void, _name: *const c_char) -> *mut c_void {
        CTX_PTR
    }
    unsafe extern "C" fn fake_ctx_connect(
        _c: *mut c_void,
        _server: *const c_char,
        _flags: u32,
        _api: *const c_void,
    ) -> c_int {
        FAKE_INTROSPECT.lock().unwrap().as_ref().unwrap().connect_rc
    }
    unsafe extern "C" fn fake_ctx_get_state(_c: *const c_void) -> c_int {
        FAKE_INTROSPECT.lock().unwrap().as_ref().unwrap().context_state
    }
    unsafe extern "C" fn fake_ctx_disconnect(_c: *mut c_void) {
        if let Some(st) = FAKE_INTROSPECT.lock().unwrap().as_mut() {
            st.context_disconnected += 1;
        }
    }
    unsafe extern "C" fn fake_ctx_unref(_c: *mut c_void) {
        if let Some(st) = FAKE_INTROSPECT.lock().unwrap().as_mut() {
            st.context_unreffed += 1;
        }
    }
    unsafe extern "C" fn fake_ctx_get_server_info(
        _c: *mut c_void,
        cb: PaServerInfoCb,
        userdata: *mut c_void,
    ) -> *mut c_void {
        let mut g = FAKE_INTROSPECT.lock().unwrap();
        let st = g.as_mut().unwrap();
        st.server_cb = Some((cb, userdata));
        st.server_op_state = PA_OPERATION_RUNNING;
        OP_SERVER_PTR
    }
    unsafe extern "C" fn fake_ctx_get_sink_info_list(
        _c: *mut c_void,
        _cb: PaSinkInfoCb,
        _userdata: *mut c_void,
    ) -> *mut c_void {
        std::ptr::null_mut()
    }
    unsafe extern "C" fn fake_ctx_get_source_info_list(
        _c: *mut c_void,
        cb: PaSourceInfoCb,
        userdata: *mut c_void,
    ) -> *mut c_void {
        let mut g = FAKE_INTROSPECT.lock().unwrap();
        let st = g.as_mut().unwrap();
        st.source_cb = Some((cb, userdata));
        st.source_op_state = PA_OPERATION_RUNNING;
        OP_SOURCES_PTR
    }
    unsafe extern "C" fn fake_op_get_state(o: *const c_void) -> c_int {
        let g = FAKE_INTROSPECT.lock().unwrap();
        let st = g.as_ref().unwrap();
        if o == OP_SERVER_PTR {
            st.server_op_state
        } else {
            st.source_op_state
        }
    }
    unsafe extern "C" fn fake_op_cancel(_o: *mut c_void) {
        if let Some(st) = FAKE_INTROSPECT.lock().unwrap().as_mut() {
            st.ops_cancelled += 1;
        }
    }
    unsafe extern "C" fn fake_op_unref(_o: *mut c_void) {
        if let Some(st) = FAKE_INTROSPECT.lock().unwrap().as_mut() {
            st.ops_unreffed += 1;
        }
    }

    #[test]
    fn pulse_introspect_c_abi_enumerates_pipewire_sources_and_cleans_up() {
        let init = FakePulseIntrospect {
            default_source: Some(
                CString::new("alsa_input.pci-0000_07_00.6.analog-stereo").unwrap(),
            ),
            sources: vec![
                FakeSource {
                    name: CString::new("alsa_output.pci-0000_07_00.6.analog-stereo.monitor")
                        .unwrap(),
                    description: Some(CString::new("Monitor of Ryzen HD Audio").unwrap()),
                    channels: 2,
                    rate: 48_000,
                    monitor_of_sink: 0,
                    monitor_of_sink_name: Some(
                        CString::new("alsa_output.pci-0000_07_00.6.analog-stereo").unwrap(),
                    ),
                },
                FakeSource {
                    name: CString::new("alsa_input.pci-0000_07_00.6.analog-stereo").unwrap(),
                    description: Some(
                        CString::new("Ryzen HD Audio Controller Analog Stereo").unwrap(),
                    ),
                    channels: 2,
                    rate: 48_000,
                    monitor_of_sink: PA_INVALID_INDEX,
                    monitor_of_sink_name: None,
                },
            ],
            ..Default::default()
        };

        let (res, st) = with_fake_introspect(init, |api| {
            query_pulse_with_api(api, true, Duration::from_secs(1))
        });
        let query = res.unwrap();
        let devices = normalize_input_devices(select_linux_devices(Ok(query), Vec::new));
        assert_eq!(devices.len(), 1);
        assert_eq!(devices[0].id(), "alsa_input.pci-0000_07_00.6.analog-stereo");
        assert_eq!(devices[0].name(), "Ryzen HD Audio Controller Analog Stereo");
        assert!(devices[0].is_default());
        assert_eq!(devices[0].channels(), 2);
        assert_eq!(devices[0].sample_rate(), 48_000);

        // Zero leaked PulseAudio resources.
        assert_eq!(st.ops_unreffed, 2);
        assert_eq!(st.ops_cancelled, 0);
        assert_eq!(st.context_disconnected, 1);
        assert_eq!(st.context_unreffed, 1);
        assert_eq!(st.mainloop_freed, 1);
    }

    #[test]
    fn pulse_introspect_c_abi_handles_connection_failure_cancellation_and_timeout_without_leaks() {
        // Connection failure cleans up context + mainloop.
        let (res, st) = with_fake_introspect(
            FakePulseIntrospect { fail_after_connect: true, ..Default::default() },
            |api| query_pulse_with_api(api, true, Duration::from_secs(1)),
        );
        assert!(res.is_err());
        assert_eq!(st.context_disconnected, 1);
        assert_eq!(st.context_unreffed, 1);
        assert_eq!(st.mainloop_freed, 1);

        // Timeout cancels both running operations and cleans up all resources.
        let (res, st) = with_fake_introspect(
            FakePulseIntrospect {
                context_state: PA_CONTEXT_READY,
                never_finish: true,
                ..Default::default()
            },
            |api| query_pulse_with_api(api, true, Duration::from_millis(20)),
        );
        assert!(res.is_err());
        assert_eq!(st.ops_cancelled, 2);
        assert_eq!(st.ops_unreffed, 2);
        assert_eq!(st.context_disconnected, 1);
        assert_eq!(st.context_unreffed, 1);
        assert_eq!(st.mainloop_freed, 1);

        // Cancelled source operation returns Err and cleans up.
        let (res, st) = with_fake_introspect(
            FakePulseIntrospect { cancel_sources: true, ..Default::default() },
            |api| query_pulse_with_api(api, true, Duration::from_secs(1)),
        );
        assert!(res.is_err());
        assert_eq!(st.ops_unreffed, 2);
        assert_eq!(st.mainloop_freed, 1);

        // Source callback error (`eol < 0`) returns Err.
        let (res, st) = with_fake_introspect(
            FakePulseIntrospect { source_eol_error: true, ..Default::default() },
            |api| query_pulse_with_api(api, true, Duration::from_secs(1)),
        );
        assert!(res.is_err());
        assert_eq!(st.ops_unreffed, 2);
        assert_eq!(st.mainloop_freed, 1);

        // Default-source-only query skips source list op and returns server default cleanly.
        let (res, st) = with_fake_introspect(
            FakePulseIntrospect {
                default_source: Some(CString::new("alsa_input.usb-mic").unwrap()),
                ..Default::default()
            },
            |api| query_pulse_with_api(api, false, Duration::from_secs(1)),
        );
        let q = res.unwrap();
        assert_eq!(q.default_source.as_deref(), Some("alsa_input.usb-mic"));
        assert!(q.sources.is_empty());
        assert_eq!(st.ops_unreffed, 1);
        assert_eq!(st.mainloop_freed, 1);
    }
}
