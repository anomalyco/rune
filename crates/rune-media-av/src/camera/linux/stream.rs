//! Linux GStreamer 1.0 live camera capture running on a dedicated worker thread using the crate's
//! runtime-loaded (`dlopen`) GStreamer bindings.
//!
//! Prefers `v4l2src device=<path>` (matching the `/dev/video<N>` IDs returned by
//! `Camera::devices()`), falling back to `pipewiresrc` only when `device_id` is `None` and no V4L2
//! video capture node is present. Negotiates `memory:DMABuf` into
//! [`NativeSurface::push_dmabuf`] when the active Vulkan device supports DMA-BUF import, and
//! falls back cleanly to pooled CPU `NV12` / `BGRA` / `RGBA` frames (inserting `videoconvert` when
//! required for formats such as `YUY2`).
//!
//! Dropping [`LinuxSession`] is strictly non-blocking: it marks `closed` and `CaptureState`
//! stopped without joining the worker thread. Pipeline teardown uses [`TeardownState`] so
//! quarantined DMA-BUF samples are released only after `GST_STATE_NULL` is confirmed and are never
//! drained on a second `Drop` call if `GST_STATE_NULL` failed.

#![forbid(unsafe_code)]

use super::imp::{list_devices, verify_v4l2_capture_device};
use super::{
    LinuxSourceKind, TeardownAction, TeardownState, build_camera_appsink_caps, classify_gst_error,
    is_negotiation_error, select_linux_source_kind,
};
use crate::camera::{CameraConfig, CameraError, CaptureState};
use crate::native_surface::{NativeSurface, linux as ns_linux};
use crate::video::linux::abi::{GstApi, GstState, GstStateChange, gst_api};
use crate::video::linux::caps::build_appsink_caps;
use crate::video::linux::ffi::{
    BusEvent, GstBusRef, GstCapsRef, GstElementRef, GstSampleRef, SampleUnpack,
};
use crate::video::linux::lifecycle::DmabufLifecycle;
use crate::frame::plane_pool::PlaneBufferPool;
use crate::video::linux::state::DecodedFrame;
use std::ffi::CString;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, mpsc};
use std::time::Duration;

const STARTUP_TIMEOUT: Duration = Duration::from_secs(5);
/// `appsink` pull timeout (20 ms) so the worker checks `closed` / bus messages promptly.
const PULL_TIMEOUT_NS: u64 = 20_000_000;
const MAX_CONSECUTIVE_FRAME_FAILURES: u32 = 8;

/// Active Linux GStreamer camera capture session handle owned by `Camera`.
pub(in crate::camera) struct LinuxSession {
    closed: Arc<AtomicBool>,
    state: Arc<CaptureState>,
}

impl Drop for LinuxSession {
    fn drop(&mut self) {
        self.closed.store(true, Ordering::Release);
        self.state.mark_stopped();
    }
}

struct CameraPipeline {
    appsink: Option<GstElementRef>,
    bus: Option<GstBusRef>,
    pipeline: Option<GstElementRef>,
    import_formats: Vec<(u32, u64)>,
    dmabuf_disabled: bool,
    used_videoconvert: bool,
    dmabuf_lifecycle: Option<Arc<DmabufLifecycle<GstSampleRef>>>,
    plane_pool: PlaneBufferPool,
    teardown_state: TeardownState,
}

impl Drop for CameraPipeline {
    fn drop(&mut self) {
        self.teardown();
    }
}

enum OpenFailure {
    /// Creating, adding, or linking the optional `videoconvert` element failed before starting the
    /// pipeline; all elements were already dropped cleanly in `GST_STATE_NULL`.
    VideoconvertFailed(CameraError),
    /// Opening or starting the pipeline failed (`quarantined` is `true` when `GST_STATE_NULL` was
    /// not confirmed during teardown).
    Failed { err: CameraError, quarantined: bool },
}

impl OpenFailure {
    fn fail(err: CameraError) -> Self {
        Self::Failed {
            err,
            quarantined: false,
        }
    }

    fn into_error(self) -> CameraError {
        match self {
            Self::VideoconvertFailed(err) | Self::Failed { err, .. } => err,
        }
    }
}

impl CameraPipeline {
    fn open(
        api: GstApi,
        source_kind: &LinuxSourceKind,
        config: &CameraConfig,
        allow_dmabuf: bool,
        use_videoconvert: bool,
    ) -> Result<Self, OpenFailure> {
        let mut import_formats = Vec::new();
        let dmabuf_enabled = allow_dmabuf
            && !use_videoconvert
            && api.supports_dmabuf()
            && ns_linux::import_target().is_some();
        if dmabuf_enabled {
            import_formats = ns_linux::import_formats();
        }
        let dmabuf_active = dmabuf_enabled && !import_formats.is_empty();
        let base_caps = build_appsink_caps(&import_formats, dmabuf_active);
        let caps_str =
            build_camera_appsink_caps(&base_caps, config.width, config.height, config.fps);
        let c_caps = CString::new(caps_str).map_err(|_| {
            OpenFailure::fail(CameraError::Backend(
                "invalid GStreamer caps literal".into(),
            ))
        })?;
        let caps = GstCapsRef::from_str(api, &c_caps)
            .map_err(|msg| OpenFailure::fail(CameraError::Backend(msg)))?;

        let pipeline = GstElementRef::make_pipeline(api, c"rune-camera")
            .map_err(|msg| OpenFailure::fail(CameraError::Backend(msg)))?;
        let source = match source_kind {
            LinuxSourceKind::V4l2(path) => {
                let elem = GstElementRef::make(api, c"v4l2src")
                    .map_err(|msg| OpenFailure::fail(CameraError::Unsupported(msg)))?;
                if !elem.has_property(c"device") {
                    return Err(OpenFailure::fail(CameraError::Unsupported(
                        "v4l2src element lacks 'device' property".into(),
                    )));
                }
                let c_path = CString::new(path.as_str()).map_err(|_| {
                    OpenFailure::fail(CameraError::DeviceNotFound(format!(
                        "camera device '{path}' was not found"
                    )))
                })?;
                elem.set_string_prop(c"device", &c_path);
                elem
            }
            LinuxSourceKind::PipeWire => GstElementRef::make(api, c"pipewiresrc")
                .map_err(|msg| OpenFailure::fail(CameraError::Unsupported(msg)))?,
        };
        let convert =
            if use_videoconvert {
                Some(GstElementRef::make(api, c"videoconvert").map_err(|msg| {
                    OpenFailure::VideoconvertFailed(CameraError::Unsupported(msg))
                })?)
            } else {
                None
            };
        let appsink = GstElementRef::make(api, c"appsink")
            .map_err(|msg| OpenFailure::fail(CameraError::Unsupported(msg)))?;
        // `sync=false`, `drop=true`, `max-buffers=1` (and `emit-signals=false` inside helper).
        appsink.appsink_configure(&caps, false, true, 1);

        let bus = pipeline.bus().ok_or_else(|| {
            OpenFailure::fail(CameraError::Backend(
                "failed to obtain GStreamer pipeline bus".into(),
            ))
        })?;

        // `GstElementRef` holds a sunk strong reference; any element whose `bin_add` fails (and any
        // not-yet-added element) is unreffed cleanly by `Drop` on early return.
        if !pipeline.bin_add(&source) {
            return Err(OpenFailure::fail(CameraError::Backend(
                "failed to add camera source element to pipeline".into(),
            )));
        }
        if let Some(ref conv) = convert
            && !pipeline.bin_add(conv)
        {
            return Err(OpenFailure::VideoconvertFailed(CameraError::Backend(
                "failed to add videoconvert element to pipeline".into(),
            )));
        }
        if !pipeline.bin_add(&appsink) {
            return Err(OpenFailure::fail(CameraError::Backend(
                "failed to add appsink element to pipeline".into(),
            )));
        }

        let linked = match convert.as_ref() {
            Some(conv) => source.link(conv) && conv.link(&appsink),
            None => source.link(&appsink),
        };
        if !linked {
            let err = CameraError::Backend("failed to link GStreamer camera pipeline".into());
            return Err(if use_videoconvert {
                OpenFailure::VideoconvertFailed(err)
            } else {
                OpenFailure::fail(err)
            });
        }
        drop(source);
        drop(convert);

        let mut active = Self {
            appsink: Some(appsink),
            bus: Some(bus),
            pipeline: Some(pipeline),
            import_formats,
            dmabuf_disabled: !dmabuf_active,
            used_videoconvert: use_videoconvert,
            dmabuf_lifecycle: Some(Arc::new(DmabufLifecycle::new())),
            plane_pool: PlaneBufferPool::new(),
            teardown_state: TeardownState::Active,
        };

        let change = active
            .pipeline
            .as_ref()
            .expect("pipeline present during open")
            .set_state(GstState::Playing);
        if change == GstStateChange::Failure {
            let err_msg = active
                .bus
                .as_ref()
                .and_then(drain_bus_error)
                .unwrap_or_else(|| "failed to start GStreamer camera pipeline".into());
            active.teardown();
            let quarantined = active.teardown_state == TeardownState::Quarantined;
            return Err(OpenFailure::Failed {
                err: classify_gst_error(&err_msg),
                quarantined,
            });
        }

        Ok(active)
    }

    fn downgrade_to_cpu(&mut self, api: GstApi, config: &CameraConfig) {
        if self.dmabuf_disabled {
            return;
        }
        self.dmabuf_disabled = true;
        self.import_formats.clear();
        let cpu_base = build_appsink_caps(&[], false);
        let caps_str =
            build_camera_appsink_caps(&cpu_base, config.width, config.height, config.fps);
        if let Ok(c_caps) = CString::new(caps_str)
            && let Ok(caps) = GstCapsRef::from_str(api, &c_caps)
            && let Some(ref sink) = self.appsink
        {
            sink.appsink_set_caps_and_reconfigure(&caps);
        }
    }

    fn teardown(&mut self) {
        if self.teardown_state != TeardownState::Active {
            return;
        }
        let bus = self.bus.take();
        let appsink = self.appsink.take();
        let pipeline = self.pipeline.take();
        let action = self.teardown_state.finish(|| {
            if let Some(ref b) = bus {
                b.set_flushing(true);
            }
            let sink_ok = appsink.as_ref().is_none_or(|s| {
                s.send_flush_start();
                s.set_null()
            });
            self.plane_pool.close();
            let pipe_ok = pipeline.as_ref().is_none_or(|p| {
                p.send_flush_start();
                p.set_null()
            });
            sink_ok && pipe_ok
        });
        match action {
            Some(TeardownAction::DrainQuarantine) => {
                if let Some(lc) = self.dmabuf_lifecycle.take() {
                    lc.mark_pipeline_stopped();
                }
                drop(appsink);
                drop(bus);
                drop(pipeline);
            }
            Some(TeardownAction::RetainQuarantine) => {
                // Keep quarantined DMA-BUF samples and elements alive when `GST_STATE_NULL` could
                // not be confirmed so a still-running pipeline never overwrites or frees them.
                if let Some(lc) = self.dmabuf_lifecycle.take() {
                    lc.retain_unstopped();
                }
                drop(bus);
                std::mem::forget(appsink);
                std::mem::forget(pipeline);
            }
            None => {}
        }
    }
}

fn drain_bus_error(bus: &GstBusRef) -> Option<String> {
    let mut first_error = None;
    while let Some(event) = bus.pop() {
        if let BusEvent::Error { message, .. } = event
            && first_error.is_none()
        {
            first_error = Some(message);
        }
    }
    first_error
}

fn fail_if_open(closed: &AtomicBool, state: &CaptureState, err: CameraError) {
    if !closed.load(Ordering::Acquire) && !state.is_stopped() {
        state.fail(err);
    }
}

fn open_pipeline_with_fallback(
    api: GstApi,
    source_kind: &LinuxSourceKind,
    config: &CameraConfig,
    has_videoconvert: bool,
) -> Result<CameraPipeline, CameraError> {
    let prefer_dmabuf = api.supports_dmabuf() && ns_linux::import_target().is_some();
    let initial_videoconvert = !prefer_dmabuf && has_videoconvert;
    match CameraPipeline::open(
        api,
        source_kind,
        config,
        prefer_dmabuf,
        initial_videoconvert,
    ) {
        Ok(pipe) => Ok(pipe),
        Err(OpenFailure::VideoconvertFailed(err)) => {
            if initial_videoconvert {
                CameraPipeline::open(api, source_kind, config, false, false)
                    .map_err(OpenFailure::into_error)
            } else {
                Err(err)
            }
        }
        Err(OpenFailure::Failed { err, quarantined }) => {
            if !quarantined && !initial_videoconvert && has_videoconvert {
                match CameraPipeline::open(api, source_kind, config, false, true) {
                    Ok(pipe) => Ok(pipe),
                    Err(OpenFailure::VideoconvertFailed(_)) => {
                        CameraPipeline::open(api, source_kind, config, false, false)
                            .map_err(OpenFailure::into_error)
                    }
                    Err(OpenFailure::Failed { err: retry_err, .. }) => Err(retry_err),
                }
            } else {
                Err(err)
            }
        }
    }
}

fn run_worker(
    api: GstApi,
    source_kind: LinuxSourceKind,
    has_videoconvert: bool,
    config: CameraConfig,
    surface: NativeSurface,
    state: Arc<CaptureState>,
    closed: Arc<AtomicBool>,
    tx: mpsc::SyncSender<Result<(), CameraError>>,
) {
    let mut pipeline =
        match open_pipeline_with_fallback(api, &source_kind, &config, has_videoconvert) {
            Ok(pipe) => pipe,
            Err(err) => {
                tx.send(Err(err)).ok();
                return;
            }
        };
    if closed.load(Ordering::Acquire) || state.is_stopped() || tx.send(Ok(())).is_err() {
        pipeline.teardown();
        return;
    }

    let mut frame_id: u64 = 0;
    let mut consecutive_failures: u32 = 0;

    'capture: while !closed.load(Ordering::Acquire) && !state.is_stopped() {
        let needs_downgrade = !pipeline.dmabuf_disabled
            && pipeline
                .dmabuf_lifecycle
                .as_ref()
                .is_some_and(|lc| lc.is_downgrade_requested());
        if needs_downgrade {
            pipeline.downgrade_to_cpu(api, &config);
        }

        let mut bus_error: Option<(String, bool)> = None;
        let mut saw_eos = false;
        if let Some(ref bus) = pipeline.bus {
            while let Some(event) = bus.pop() {
                match event {
                    BusEvent::Error {
                        message,
                        not_negotiated,
                    } => {
                        bus_error = Some((message, not_negotiated));
                        break;
                    }
                    BusEvent::Eos => {
                        saw_eos = true;
                        break;
                    }
                    BusEvent::AsyncDone
                    | BusEvent::Buffering { .. }
                    | BusEvent::DurationChanged
                    | BusEvent::StreamCollection { .. }
                    | BusEvent::ImageOrientation(_)
                    | BusEvent::Other => {}
                }
            }
        }
        if let Some((msg, not_negotiated)) = bus_error {
            if !pipeline.used_videoconvert
                && has_videoconvert
                && (not_negotiated || is_negotiation_error(&msg))
            {
                pipeline.teardown();
                if pipeline.teardown_state == TeardownState::Quarantined {
                    fail_if_open(&closed, &state, classify_gst_error(&msg));
                    break 'capture;
                }
                match CameraPipeline::open(api, &source_kind, &config, false, true) {
                    Ok(next) => {
                        pipeline = next;
                        continue 'capture;
                    }
                    Err(failure) => {
                        fail_if_open(&closed, &state, failure.into_error());
                        break 'capture;
                    }
                }
            }
            fail_if_open(&closed, &state, classify_gst_error(&msg));
            break 'capture;
        }
        if saw_eos {
            fail_if_open(
                &closed,
                &state,
                CameraError::DeviceNotFound("camera stream ended".into()),
            );
            break 'capture;
        }

        let sample = pipeline
            .appsink
            .as_ref()
            .and_then(|s| s.appsink_try_pull_sample(PULL_TIMEOUT_NS));
        if closed.load(Ordering::Acquire) || state.is_stopped() {
            break 'capture;
        }
        let Some(sample) = sample else {
            continue;
        };
        let unpacked = {
            let Some(ref lc) = pipeline.dmabuf_lifecycle else {
                break 'capture;
            };
            sample.unpack_frame(&pipeline.import_formats, lc, &pipeline.plane_pool, None)
        };
        match unpacked {
            Ok(SampleUnpack::Frame { frame, .. }) => {
                frame_id = frame_id.wrapping_add(1).max(1);
                let pushed = match frame {
                    DecodedFrame::Bytes(bytes) => surface.push_bytes(bytes, frame_id),
                    DecodedFrame::PooledBytes(pooled) => pooled.push_to(&surface, frame_id),
                    DecodedFrame::MappedBytes(mapped) => surface.push_mapped_bytes(mapped, frame_id),
                    DecodedFrame::Dmabuf(dmabuf) => surface.push_dmabuf(dmabuf, frame_id),
                };
                match pushed {
                    Ok(()) => consecutive_failures = 0,
                    Err(msg) => {
                        consecutive_failures += 1;
                        if consecutive_failures >= MAX_CONSECUTIVE_FRAME_FAILURES {
                            fail_if_open(&closed, &state, CameraError::Backend(msg));
                            break 'capture;
                        }
                    }
                }
            }
            Ok(SampleUnpack::DowngradeDmabufAndSkip) => {
                pipeline.downgrade_to_cpu(api, &config);
            }
            Err(msg) => {
                consecutive_failures += 1;
                if consecutive_failures >= MAX_CONSECUTIVE_FRAME_FAILURES {
                    fail_if_open(&closed, &state, CameraError::Backend(msg));
                    break 'capture;
                }
            }
        }
    }

    pipeline.teardown();
}

pub(in crate::camera) fn start(
    config: &CameraConfig,
    surface: &NativeSurface,
    state: Arc<CaptureState>,
) -> Result<LinuxSession, CameraError> {
    let api = gst_api().map_err(CameraError::Unsupported)?;
    if !api.supports_pipeline_graph() {
        return Err(CameraError::Unsupported(
            "GStreamer pipeline construction symbols are unavailable".into(),
        ));
    }
    if !GstElementRef::factory_exists(api, c"appsink") {
        return Err(CameraError::Unsupported(
            "GStreamer appsink plugin is unavailable".into(),
        ));
    }
    let has_v4l2 = GstElementRef::factory_exists(api, c"v4l2src");
    let has_pipewire = GstElementRef::factory_exists(api, c"pipewiresrc");
    let has_videoconvert = GstElementRef::factory_exists(api, c"videoconvert");

    let first_v4l2 = if config.device_id.is_none() {
        list_devices().into_iter().next().map(|dev| dev.id)
    } else {
        None
    };
    let source_kind = select_linux_source_kind(
        config.device_id.as_deref(),
        first_v4l2.as_deref(),
        has_v4l2,
        has_pipewire,
    )?;
    if let LinuxSourceKind::V4l2(ref path) = source_kind {
        verify_v4l2_capture_device(path)?;
    }

    let closed = Arc::new(AtomicBool::new(false));
    let (tx, rx) = mpsc::sync_channel::<Result<(), CameraError>>(1);
    let worker_config = config.clone();
    let worker_surface = surface.clone();
    let worker_state = Arc::clone(&state);
    let worker_closed = Arc::clone(&closed);
    std::thread::Builder::new()
        .name("rune-camera-gst".into())
        .spawn(move || {
            run_worker(
                api,
                source_kind,
                has_videoconvert,
                worker_config,
                worker_surface,
                worker_state,
                worker_closed,
                tx,
            );
        })
        .map_err(|err| {
            CameraError::Backend(format!("failed to spawn camera worker thread: {err}"))
        })?;

    match rx.recv_timeout(STARTUP_TIMEOUT) {
        Ok(Ok(())) => Ok(LinuxSession { closed, state }),
        Ok(Err(err)) => {
            closed.store(true, Ordering::Release);
            state.mark_stopped();
            Err(err)
        }
        Err(mpsc::RecvTimeoutError::Timeout) => {
            closed.store(true, Ordering::Release);
            state.mark_stopped();
            Err(CameraError::Backend(
                "timed out starting Linux camera capture".into(),
            ))
        }
        Err(mpsc::RecvTimeoutError::Disconnected) => {
            closed.store(true, Ordering::Release);
            state.mark_stopped();
            Err(CameraError::Backend(
                "Linux camera worker exited during startup".into(),
            ))
        }
    }
}
