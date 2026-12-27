//! Linux GStreamer 1.0 `pipewiresrc` -> `appsink` capture worker thread.
//!
//! Contains zero `unsafe` code: all `dlopen` GStreamer calls, GObject reference counts, and
//! zero-copy `memory:DMABuf` extractions delegate to [`crate::video::linux`]'s RAII wrappers.

#![forbid(unsafe_code)]

use super::portal::{self, CancelToken};
use super::{
    SCREEN_SYSTEM_APPSINK_CAPS, TeardownState, build_screen_appsink_caps, finalize_teardown,
    min_frame_interval_nanos, validate_start,
};
use crate::native_surface::{NativeSurface, linux as ns_linux};
use crate::screen::{
    ActiveBackend, CaptureState, ScreenCaptureConfig, ScreenCaptureError, ScreenTarget,
};
use crate::video::linux::abi::{GstApi, GstState, GstStateChange, gst_api};
use crate::video::linux::ffi::{
    BusEvent, GstBusRef, GstCapsRef, GstElementRef, GstSampleRef, SampleUnpack,
};
use crate::video::linux::lifecycle::DmabufLifecycle;
use crate::frame::plane_pool::PlaneBufferPool;
use crate::video::linux::state::DecodedFrame;
use rune_core::time::Instant;
use std::ffi::{CStr, CString};
use std::os::fd::{AsRawFd, OwnedFd};
use std::sync::Arc;

/// Poll slice for `appsink` sample pulls (16 ms in nanoseconds) so stop requests and
/// `Session::Closed` signals take effect promptly without busy-spinning.
const POLL_NS: u64 = 16_000_000;
/// `pipewiresrc` `keepalive-time` interval in milliseconds so static desktops keep delivering
/// periodic frames.
const KEEPALIVE_TIME_MS: i32 = 1000;
/// Maximum consecutive CPU-mode unpack errors before failing the capture session.
const MAX_UNPACK_ERRORS: u32 = 5;

/// Active Linux screen-capture session handle owned by `ScreenCapture`.
pub(in crate::screen) struct LinuxSession {
    cancel: Arc<CancelToken>,
    state: Arc<CaptureState>,
}

impl Drop for LinuxSession {
    fn drop(&mut self) {
        self.state.mark_stopped();
        // Never block or join the worker thread in `Drop`: callers may invoke `stop()` or drop
        // `ScreenCapture` on the UI thread or while holding a mutex. Signaling `cancel` wakes the
        // worker out of `poll_until` immediately during the portal handshake and stops the
        // `appsink` loop within one poll slice so the worker transitions GStreamer to
        // `GST_STATE_NULL`, drops the PipeWire FD, closes the portal session, and exits.
        self.cancel.cancel();
    }
}

/// Validates `target`/`config`, verifies `dlopen` GStreamer + `pipewiresrc` availability, and
/// starts the portal handshake + streaming worker thread.
pub(in crate::screen) fn start(
    target: &ScreenTarget,
    config: &ScreenCaptureConfig,
    surface: &NativeSurface,
    state: Arc<CaptureState>,
) -> Result<ActiveBackend, ScreenCaptureError> {
    validate_start(target, config)?;

    let api = gst_api().map_err(|msg| {
        ScreenCaptureError::Unsupported(format!("GStreamer 1.0 runtime is unavailable: {msg}"))
    })?;
    if !api.supports_pipeline_graph() {
        return Err(ScreenCaptureError::Unsupported(
            "GStreamer 1.0 runtime is missing pipeline construction symbols".into(),
        ));
    }
    if !GstElementRef::factory_exists(api, c"pipewiresrc") {
        return Err(ScreenCaptureError::Unsupported(
            "GStreamer element 'pipewiresrc' is not installed (install gstreamer1.0-pipewire)"
                .into(),
        ));
    }
    if !GstElementRef::factory_exists(api, c"appsink") {
        return Err(ScreenCaptureError::Unsupported(
            "GStreamer element 'appsink' is not installed (install gstreamer1.0-plugins-base)"
                .into(),
        ));
    }

    let cancel = Arc::new(CancelToken::new().map_err(|err| {
        ScreenCaptureError::Backend(format!("failed to create capture wakeup: {err}"))
    })?);
    let worker_cancel = Arc::clone(&cancel);
    let worker_state = Arc::clone(&state);
    let worker_surface = surface.clone();
    let fps = config.fps;
    let show_cursor = config.show_cursor;

    std::thread::Builder::new()
        .name("rune-screen-linux".into())
        .spawn(move || {
            run_worker(
                api,
                show_cursor,
                fps,
                worker_surface,
                worker_state,
                worker_cancel,
            );
        })
        .map_err(|err| {
            ScreenCaptureError::Backend(format!(
                "failed to spawn screen capture worker thread: {err}"
            ))
        })?;

    Ok(ActiveBackend::Linux(LinuxSession { cancel, state }))
}

fn fail_if_active(cancel: &CancelToken, state: &CaptureState, err: ScreenCaptureError) {
    if !cancel.is_cancelled() && !state.is_stopped() {
        state.fail(err);
    }
}

fn run_worker(
    api: GstApi,
    show_cursor: bool,
    fps: u32,
    surface: NativeSurface,
    state: Arc<CaptureState>,
    cancel: Arc<CancelToken>,
) {
    let (mut portal_session, pw_fd) = match portal::open(show_cursor, &cancel) {
        Ok(pair) => pair,
        Err(err) => {
            fail_if_active(&cancel, &state, err);
            return;
        }
    };
    if cancel.is_cancelled() || state.is_stopped() {
        return;
    }

    let mut pipe = match ScreenPipeline::start(api, pw_fd, portal_session.node_id(), fps) {
        Ok(pipe) => pipe,
        Err(err) => {
            fail_if_active(&cancel, &state, err);
            return;
        }
    };

    let min_interval_ns = u128::from(min_frame_interval_nanos(fps));
    let mut last_emitted: Option<Instant> = None;
    let mut frame_id: u64 = 1;
    let mut consecutive_unpack_errors: u32 = 0;

    'capture: loop {
        if cancel.is_cancelled() || state.is_stopped() {
            break;
        }
        if let Some(err) = portal_session.poll_closed() {
            fail_if_active(&cancel, &state, err);
            break;
        }
        while let Some(ev) = pipe.pop_bus() {
            match ev {
                BusEvent::Eos => {
                    fail_if_active(
                        &cancel,
                        &state,
                        ScreenCaptureError::Cancelled("screen capture stream ended".into()),
                    );
                    break 'capture;
                }
                BusEvent::Error { message: msg, .. } => {
                    fail_if_active(&cancel, &state, ScreenCaptureError::Backend(msg));
                    break 'capture;
                }
                _ => {}
            }
        }
        pipe.sync_dmabuf_downgrade();

        let Some(sample) = pipe.try_pull_sample(POLL_NS) else {
            continue;
        };
        if cancel.is_cancelled() || state.is_stopped() {
            drop(sample);
            break;
        }

        let now = rune_core::time::now();
        if let Some(prev) = last_emitted
            && now.saturating_duration_since(prev).as_nanos() < min_interval_ns
        {
            drop(sample);
            continue;
        }

        match sample.unpack_frame(
            &pipe.import_formats,
            &pipe.dmabuf_lifecycle,
            &pipe.plane_pool,
            None,
        ) {
            Ok(SampleUnpack::DowngradeDmabufAndSkip) => {
                pipe.downgrade_dmabuf();
            }
            Ok(SampleUnpack::Frame { frame, .. }) => {
                consecutive_unpack_errors = 0;
                let is_dmabuf = matches!(frame, DecodedFrame::Dmabuf(_));
                let push_res = match frame {
                    DecodedFrame::Bytes(bytes) => surface.push_bytes(bytes, frame_id),
                    DecodedFrame::PooledBytes(pooled) => pooled.push_to(&surface, frame_id),
                    DecodedFrame::MappedBytes(mapped) => surface.push_mapped_bytes(mapped, frame_id),
                    DecodedFrame::Dmabuf(dmabuf) => surface.push_dmabuf(dmabuf, frame_id),
                };
                match push_res {
                    Ok(()) => {
                        last_emitted = Some(now);
                        frame_id = frame_id.wrapping_add(1).max(1);
                    }
                    Err(_err) if is_dmabuf && !pipe.dmabuf_disabled => {
                        pipe.downgrade_dmabuf();
                    }
                    Err(err) => {
                        fail_if_active(&cancel, &state, ScreenCaptureError::Backend(err));
                        break;
                    }
                }
            }
            Err(err) => {
                consecutive_unpack_errors = consecutive_unpack_errors.saturating_add(1);
                if !pipe.dmabuf_disabled {
                    pipe.downgrade_dmabuf();
                } else if consecutive_unpack_errors >= MAX_UNPACK_ERRORS {
                    fail_if_active(&cancel, &state, ScreenCaptureError::Backend(err));
                    break;
                }
            }
        }
    }

    // Stop GStreamer and drop the PipeWire FD strictly before closing the portal session.
    pipe.teardown();
    drop(pipe);
    drop(portal_session);
}

/// Owned `pipewiresrc` -> optional `videorate` -> `appsink` pipeline with ordered teardown.
///
/// `pipewiresrc` (`gstpipewirecore.c`) duplicates `fd` with `F_DUPFD_CLOEXEC` and does not close
/// the caller's descriptor, while keying its global core cache by the integer `fd`. We therefore
/// keep `pw_fd` open until strictly after the pipeline confirms `GST_STATE_NULL` (or retain it if
/// teardown fails to confirm `NULL`) so the kernel cannot recycle the descriptor number into an
/// active PipeWire core entry.
struct ScreenPipeline {
    api: GstApi,
    appsink: Option<GstElementRef>,
    bus: Option<GstBusRef>,
    pipeline: Option<GstElementRef>,
    pw_fd: Option<OwnedFd>,
    teardown_state: TeardownState,
    import_formats: Vec<(u32, u64)>,
    dmabuf_disabled: bool,
    dmabuf_lifecycle: Arc<DmabufLifecycle<GstSampleRef>>,
    plane_pool: PlaneBufferPool,
}

impl Drop for ScreenPipeline {
    fn drop(&mut self) {
        self.teardown();
    }
}

/// Builds and links an unstarted (`GST_STATE_NULL`) `pipewiresrc` -> optional `videorate` ->
/// `appsink` graph.
///
/// Returns `Ok(None)` only when an optional `videorate` element was instantiated and failed to
/// attach or link; dropping the `GST_STATE_NULL` elements on return releases every GObject
/// reference cleanly so the caller can rebuild a direct `pipewiresrc -> appsink` pipeline.
fn build_pipeline_graph(
    api: GstApi,
    pw_fd: i32,
    path_cstr: &CStr,
    caps: &GstCapsRef,
    fps: u32,
    try_videorate: bool,
) -> Result<Option<(GstElementRef, GstElementRef)>, ScreenCaptureError> {
    let pipeline = GstElementRef::make_pipeline(api, c"rune-screen-capture")
        .map_err(ScreenCaptureError::Backend)?;
    let src = GstElementRef::make(api, c"pipewiresrc").map_err(|_| {
        ScreenCaptureError::Unsupported(
            "GStreamer element 'pipewiresrc' is not installed (install gstreamer1.0-pipewire)"
                .into(),
        )
    })?;
    let sink = GstElementRef::make(api, c"appsink").map_err(|_| {
        ScreenCaptureError::Unsupported(
            "GStreamer element 'appsink' is not installed (install gstreamer1.0-plugins-base)"
                .into(),
        )
    })?;

    src.set_int_prop(c"fd", pw_fd);
    src.set_string_prop(c"path", path_cstr);
    if src.has_property(c"do-timestamp") {
        src.set_bool_prop(c"do-timestamp", true);
    }
    if src.has_property(c"keepalive-time") {
        src.set_int_prop(c"keepalive-time", KEEPALIVE_TIME_MS);
    }

    let videorate = try_videorate
        .then(|| GstElementRef::make(api, c"videorate").ok())
        .flatten()
        .filter(|vr| vr.has_property(c"drop-only") && vr.has_property(c"max-rate"));
    if let Some(vr) = &videorate {
        vr.set_bool_prop(c"drop-only", true);
        vr.set_int_prop(c"max-rate", fps.min(i32::MAX as u32) as i32);
        if vr.has_property(c"skip-to-first") {
            vr.set_bool_prop(c"skip-to-first", true);
        }
    }

    sink.appsink_configure(caps, false, true, 1);

    if !pipeline.bin_add(&src) || !pipeline.bin_add(&sink) {
        return Err(ScreenCaptureError::Backend(
            "failed to add GStreamer elements to screen capture pipeline".into(),
        ));
    }
    match &videorate {
        Some(vr) => {
            if pipeline.bin_add(vr) && src.link(vr) && vr.link(&sink) {
                Ok(Some((pipeline, sink)))
            } else {
                Ok(None)
            }
        }
        None => {
            if src.link(&sink) {
                Ok(Some((pipeline, sink)))
            } else {
                Err(ScreenCaptureError::Backend(
                    "failed to link GStreamer screen capture pipeline".into(),
                ))
            }
        }
    }
}

impl ScreenPipeline {
    fn start(
        api: GstApi,
        pw_fd: OwnedFd,
        node_id: u32,
        fps: u32,
    ) -> Result<Self, ScreenCaptureError> {
        let path_cstr = CString::new(node_id.to_string())
            .map_err(|_| ScreenCaptureError::Backend("invalid PipeWire node id".into()))?;
        let allow_dmabuf = api.supports_dmabuf() && ns_linux::import_target().is_some();
        let import_formats = if allow_dmabuf {
            ns_linux::import_formats()
        } else {
            Vec::new()
        };
        let dmabuf_disabled = import_formats.is_empty();
        let caps_str = build_screen_appsink_caps(&import_formats, !dmabuf_disabled);
        let c_caps = CString::new(caps_str)
            .map_err(|_| ScreenCaptureError::Backend("invalid appsink caps literal".into()))?;
        let caps = GstCapsRef::from_str(api, &c_caps).map_err(ScreenCaptureError::Backend)?;

        let (pipeline, sink) =
            match build_pipeline_graph(api, pw_fd.as_raw_fd(), &path_cstr, &caps, fps, true)? {
                Some(pair) => pair,
                None => {
                    build_pipeline_graph(api, pw_fd.as_raw_fd(), &path_cstr, &caps, fps, false)?
                        .ok_or_else(|| {
                            ScreenCaptureError::Backend(
                                "failed to link GStreamer screen capture pipeline".into(),
                            )
                        })?
                }
            };

        let bus = pipeline.bus().ok_or_else(|| {
            ScreenCaptureError::Backend("GStreamer pipeline did not provide a message bus".into())
        })?;

        let mut pipe = Self {
            api,
            appsink: Some(sink),
            bus: Some(bus),
            pipeline: Some(pipeline),
            pw_fd: Some(pw_fd),
            teardown_state: TeardownState::Active,
            import_formats,
            dmabuf_disabled,
            dmabuf_lifecycle: Arc::new(DmabufLifecycle::new()),
            plane_pool: PlaneBufferPool::new(),
        };

        let start_ret = pipe
            .pipeline
            .as_ref()
            .expect("pipeline present before start")
            .set_state(GstState::Playing);
        if start_ret == GstStateChange::Failure {
            let mut msg = "failed to start GStreamer PipeWire capture pipeline".to_owned();
            while let Some(ev) = pipe.pop_bus() {
                if let BusEvent::Error { message: err, .. } = ev {
                    msg = err;
                    break;
                }
            }
            pipe.teardown();
            return Err(ScreenCaptureError::Backend(msg));
        }

        Ok(pipe)
    }

    fn pop_bus(&self) -> Option<BusEvent> {
        self.bus.as_ref().and_then(GstBusRef::pop)
    }

    fn try_pull_sample(&self, timeout_ns: u64) -> Option<GstSampleRef> {
        self.appsink
            .as_ref()
            .and_then(|sink| sink.appsink_try_pull_sample(timeout_ns))
    }

    fn sync_dmabuf_downgrade(&mut self) {
        if !self.dmabuf_disabled && self.dmabuf_lifecycle.is_downgrade_requested() {
            self.downgrade_dmabuf();
        }
    }

    fn downgrade_dmabuf(&mut self) {
        if self.dmabuf_disabled {
            return;
        }
        self.dmabuf_disabled = true;
        self.import_formats.clear();
        self.dmabuf_lifecycle.request_downgrade();
        if let Some(sink) = &self.appsink
            && let Ok(c_caps) = CString::new(SCREEN_SYSTEM_APPSINK_CAPS)
            && let Ok(caps) = GstCapsRef::from_str(self.api, &c_caps)
        {
            sink.appsink_set_caps_and_reconfigure(&caps);
        }
    }

    fn teardown(&mut self) {
        if self.teardown_state != TeardownState::Active {
            return;
        }
        if let Some(bus) = &self.bus {
            bus.set_flushing(true);
        }
        if let Some(appsink) = self.appsink.take() {
            appsink.send_flush_start();
            let _stopped = appsink.set_null();
            drop(appsink);
        }
        self.plane_pool.close();
        let confirmed_null = self.pipeline.take().is_some_and(|pipeline| {
            pipeline.send_flush_start();
            pipeline.set_null()
        });
        finalize_teardown(
            &mut self.teardown_state,
            confirmed_null,
            &self.dmabuf_lifecycle,
            &mut self.pw_fd,
        );
        drop(self.bus.take());
    }
}
