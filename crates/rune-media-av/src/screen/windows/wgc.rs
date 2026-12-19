//! `Windows.Graphics.Capture` live session running on a dedicated MTA worker thread.
//!
//! `FrameArrived` and `ItemClosed` WinRT callbacks are strictly lock-free: each owns an
//! `Arc<WgcNotifyState>`, flips an atomic flag, and signals `wake_event`. Dropping
//! [`WindowsSession`] flips `closed`, marks `CaptureState` stopped, and signals `wake_event`
//! without synchronously joining the worker thread (preventing lock inversion if the caller drops
//! `ScreenCapture` while holding a mutex or inside a `NativeSurface` waker callback).

#![allow(unsafe_code)]

use super::super::{
    ActiveBackend, CaptureState, ScreenCaptureConfig, ScreenCaptureError, ScreenTarget,
};
use super::d3d11::{CaptureDevice, FrameSink, create_capture_d3d11, device_is_removed};
use super::enumerate::{find_monitor, find_window};
use super::winrt::{
    self, AgileTypedEventHandler, EventRegistrationToken, IDirect3D11CaptureFrame,
    IDirect3D11CaptureFramePool, IDirect3DDevice, IGraphicsCaptureItem, IGraphicsCaptureSession,
    IID_HANDLER_FRAME_ARRIVED, IID_HANDLER_ITEM_CLOSED, SizeInt32,
};
use super::{
    MAX_CAPTURE_DIM, ParsedSourceId, allows_shared_texture, clamped_frame_crop,
    is_access_denied_hresult, is_device_lost_hresult, is_unsupported_hresult,
    min_frame_interval_nanos, parse_source_id, record_recreate_failure, validate_capture_config,
};
use crate::audio::wasapi::OwnedEvent;
use crate::native_surface::NativeSurface;
use crate::native_surface::windows::{adapter_luid, device_generation};
use crate::win_com::{ComPtr, DxWrapper, HResult, hr_message};
use rune_core::com::IUnknown;
use rune_gpu::win_com::{
    D3D11_TEXTURE2D_DESC, DXGI_FORMAT_B8G8R8A8_UNORM, ID3D11Device, ID3D11DeviceContext,
    IDXGIDevice,
};
use rune_win32::Win32::System::Threading::{INFINITE, SetEvent, WaitForSingleObject};
use rune_win32::Win32::UI::WindowsAndMessaging::{IsIconic, IsWindow};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, mpsc};
use std::time::Duration;

const STARTUP_TIMEOUT: Duration = Duration::from_secs(2);
const FRAME_POOL_BUFFERS: i32 = 2;

struct WgcNotifyState {
    closed: AtomicBool,
    frame_arrived: AtomicBool,
    item_closed: AtomicBool,
    wake_event: OwnedEvent,
}

impl WgcNotifyState {
    fn signal(&self) {
        // SAFETY: `self.wake_event` is an owned Win32 event kept alive by `Arc<WgcNotifyState>`.
        let _signaled = unsafe { SetEvent(self.wake_event.0) };
    }
}

/// Active Windows Graphics Capture session handle owned by `ScreenCapture`.
pub(in crate::screen) struct WindowsSession {
    notify: Arc<WgcNotifyState>,
    state: Arc<CaptureState>,
}

impl Drop for WindowsSession {
    fn drop(&mut self) {
        self.notify.closed.store(true, Ordering::Release);
        self.state.mark_stopped();
        // Never synchronously join the worker thread: it may invoke `NativeSurface` wakers while
        // the caller holds a mutex across `Drop` or drops re-entrantly. The detached worker wakes
        // on `wake_event`, removes event handlers, closes session and frame pool, drops D3D11/COM
        // resources, runs `RoUninitialize`, and exits.
        self.notify.signal();
    }
}

/// RAII guard closing a WinRT `IDirect3D11CaptureFrame` immediately on drop to return its buffer.
struct FrameGuard(ComPtr<IDirect3D11CaptureFrame>);

impl Drop for FrameGuard {
    fn drop(&mut self) {
        winrt::close_closable(&self.0);
    }
}

/// RAII guard closing the WinRT `IDirect3DDevice` wrapper after the session and frame pool close.
struct ClosableDevice(ComPtr<IDirect3DDevice>);

impl Drop for ClosableDevice {
    fn drop(&mut self) {
        winrt::close_closable(&self.0);
    }
}

/// RAII guard unregistering event handlers and closing the WGC session before the frame pool.
struct SessionGuard {
    notify: Arc<WgcNotifyState>,
    item: ComPtr<IGraphicsCaptureItem>,
    frame_pool: ComPtr<IDirect3D11CaptureFramePool>,
    session: Option<ComPtr<IGraphicsCaptureSession>>,
    frame_token: Option<EventRegistrationToken>,
    closed_token: Option<EventRegistrationToken>,
    frame_handler: ComPtr<IUnknown>,
    closed_handler: ComPtr<IUnknown>,
}

impl Drop for SessionGuard {
    fn drop(&mut self) {
        self.notify.closed.store(true, Ordering::Release);
        if let Some(token) = self.frame_token.take() {
            winrt::frame_pool_remove_frame_arrived(&self.frame_pool, token);
        }
        if let Some(token) = self.closed_token.take() {
            winrt::item_remove_closed(&self.item, token);
        }
        if let Some(session) = self.session.take() {
            winrt::close_closable(&session);
        }
        winrt::close_closable(&self.frame_pool);
    }
}

/// Active worker state; fields drop strictly in declaration order:
/// buffered frame -> WGC session & pool -> WinRT `IDirect3DDevice` -> frame sink -> D3D11 context
/// -> D3D11 device (with `_ro` held in the caller frame so `RoUninitialize` runs last).
struct ActiveCapture {
    pending_frame: Option<FrameGuard>,
    session_guard: SessionGuard,
    d3d_device: ClosableDevice,
    sink: FrameSink,
    context: ID3D11DeviceContext,
    device: ID3D11Device,
    pool_size: SizeInt32,
    pinned_luid: Option<(i32, u32)>,
    initial_gen: u64,
    recreate_failures: u32,
    frame_id: u64,
}

fn not_found(source_id: &str) -> ScreenCaptureError {
    ScreenCaptureError::SourceNotFound(format!("screen source '{source_id}' was not found"))
}

pub(super) fn map_wgc_error(what: &str, hr: HResult) -> ScreenCaptureError {
    if is_unsupported_hresult(hr.0) {
        ScreenCaptureError::Unsupported(
            "Windows Graphics Capture requires Windows 10 1903 or later".into(),
        )
    } else if is_access_denied_hresult(hr.0) {
        ScreenCaptureError::PermissionDenied(format!("{what}: {}", hr_message(hr)))
    } else {
        ScreenCaptureError::Backend(format!("{what}: {}", hr_message(hr)))
    }
}

fn map_runtime_hr(what: &str, hr: HResult) -> ScreenCaptureError {
    if hr.0 == winrt::RO_E_CLOSED {
        ScreenCaptureError::Cancelled("captured display or window was closed".into())
    } else if is_device_lost_hresult(hr.0) {
        ScreenCaptureError::Backend("graphics device was lost during screen capture".into())
    } else {
        map_wgc_error(what, hr)
    }
}

fn create_capture_item(
    parsed: &ParsedSourceId,
    source_id: &str,
) -> Result<ComPtr<IGraphicsCaptureItem>, ScreenCaptureError> {
    let res = match parsed {
        ParsedSourceId::DisplayDevice(_) | ParsedSourceId::DisplayHandle(_) => {
            let monitor = find_monitor(parsed).ok_or_else(|| not_found(source_id))?;
            winrt::create_item_for_monitor(monitor.hmonitor)
        }
        ParsedSourceId::Window(hwnd_id) => {
            let hwnd = find_window(*hwnd_id).ok_or_else(|| not_found(source_id))?;
            // SAFETY: Plain validity and minimized checks on the resolved `HWND`.
            let valid = unsafe { IsWindow(hwnd) != 0 && IsIconic(hwnd) == 0 };
            if !valid {
                return Err(not_found(source_id));
            }
            winrt::create_item_for_window(hwnd)
        }
    };
    res.map_err(|hr| {
        if hr == HResult::E_INVALIDARG {
            not_found(source_id)
        } else {
            map_wgc_error("create GraphicsCaptureItem", hr)
        }
    })
}

fn fail_if_open(notify: &WgcNotifyState, state: &CaptureState, err: ScreenCaptureError) {
    if !notify.closed.load(Ordering::Acquire) {
        state.fail(err);
    }
}

fn setup_capture(
    source_id: &str,
    parsed: &ParsedSourceId,
    config: &ScreenCaptureConfig,
    min_interval_ns: u64,
    notify: &Arc<WgcNotifyState>,
) -> Result<ActiveCapture, ScreenCaptureError> {
    if !winrt::has_d3d11_winrt_interop() {
        return Err(ScreenCaptureError::Unsupported(
            "Windows Graphics Capture requires Windows 10 1903 or later".into(),
        ));
    }
    if !winrt::is_capture_supported()
        .map_err(|hr| map_wgc_error("check Windows Graphics Capture support", hr))?
    {
        return Err(ScreenCaptureError::Unsupported(
            "Windows Graphics Capture is not supported on this system".into(),
        ));
    }
    let CaptureDevice {
        device,
        context,
        expected_luid,
        actual_luid,
        generation: initial_gen,
    } = create_capture_d3d11()?;
    let allow_shared = allows_shared_texture(expected_luid, actual_luid);
    let pinned_luid = actual_luid.filter(|_| allow_shared);
    let sink = FrameSink::new(&device, allow_shared);
    let dxgi_device: IDXGIDevice = device
        .cast()
        .map_err(|hr| map_wgc_error("query IDXGIDevice", hr))?;
    let d3d_device = ClosableDevice(
        winrt::direct3d_device_from_dxgi(&dxgi_device)
            .map_err(|hr| map_wgc_error("create WinRT Direct3D11 device", hr))?,
    );
    let item = create_capture_item(parsed, source_id)?;
    let raw_size =
        winrt::item_size(&item).map_err(|hr| map_wgc_error("read capture item size", hr))?;
    if raw_size.width <= 0 || raw_size.height <= 0 {
        return Err(ScreenCaptureError::SourceNotFound(
            "screen source is minimized or has zero size".into(),
        ));
    }
    let pool_size = SizeInt32 {
        width: raw_size.width.min(MAX_CAPTURE_DIM as i32),
        height: raw_size.height.min(MAX_CAPTURE_DIM as i32),
    };
    let frame_pool =
        winrt::create_frame_pool_free_threaded(&d3d_device.0, FRAME_POOL_BUFFERS, pool_size)
            .map_err(|hr| map_wgc_error("create Direct3D11CaptureFramePool", hr))?;

    let notify_frame = Arc::clone(notify);
    // SAFETY: `IID_HANDLER_FRAME_ARRIVED` is the exact parameterized 4-slot delegate IID for
    // `TypedEventHandler<Direct3D11CaptureFramePool, IInspectable>`.
    let frame_handler = unsafe {
        AgileTypedEventHandler::create(IID_HANDLER_FRAME_ARRIVED, move |_sender, _args| {
            if !notify_frame.closed.load(Ordering::Acquire) {
                notify_frame.frame_arrived.store(true, Ordering::Release);
                notify_frame.signal();
            }
            Ok(())
        })
    };
    let notify_closed = Arc::clone(notify);
    // SAFETY: `IID_HANDLER_ITEM_CLOSED` is the exact parameterized 4-slot delegate IID for
    // `TypedEventHandler<GraphicsCaptureItem, IInspectable>`.
    let closed_handler = unsafe {
        AgileTypedEventHandler::create(IID_HANDLER_ITEM_CLOSED, move |_sender, _args| {
            if !notify_closed.closed.load(Ordering::Acquire) {
                notify_closed.item_closed.store(true, Ordering::Release);
                notify_closed.signal();
            }
            Ok(())
        })
    };

    let mut session_guard = SessionGuard {
        notify: Arc::clone(notify),
        item,
        frame_pool,
        session: None,
        frame_token: None,
        closed_token: None,
        frame_handler,
        closed_handler,
    };
    session_guard.frame_token = Some(
        winrt::frame_pool_add_frame_arrived(
            &session_guard.frame_pool,
            &session_guard.frame_handler,
        )
        .map_err(|hr| map_wgc_error("subscribe FrameArrived", hr))?,
    );
    session_guard.closed_token = Some(
        winrt::item_add_closed(&session_guard.item, &session_guard.closed_handler)
            .map_err(|hr| map_wgc_error("subscribe GraphicsCaptureItem.Closed", hr))?,
    );
    let session = winrt::frame_pool_create_session(&session_guard.frame_pool, &session_guard.item)
        .map_err(|hr| map_wgc_error("create GraphicsCaptureSession", hr))?;
    winrt::session_configure(&session, config.show_cursor, (min_interval_ns / 100) as i64);
    if let Err(hr) = winrt::session_start(&session) {
        winrt::close_closable(&session);
        return Err(map_wgc_error("start Windows Graphics Capture", hr));
    }
    session_guard.session = Some(session);

    Ok(ActiveCapture {
        pending_frame: None,
        session_guard,
        d3d_device,
        sink,
        context,
        device,
        pool_size,
        pinned_luid,
        initial_gen,
        recreate_failures: 0,
        frame_id: 1,
    })
}

impl ActiveCapture {
    fn drain_frames(&mut self) -> Result<(), ScreenCaptureError> {
        loop {
            match winrt::frame_pool_try_get_next_frame(&self.session_guard.frame_pool) {
                Ok(Some(frame)) => self.pending_frame = Some(FrameGuard(frame)),
                Ok(None) => return Ok(()),
                Err(hr) => return Err(map_runtime_hr("acquire captured frame", hr)),
            }
        }
    }

    fn process_pending(&mut self, surface: &NativeSurface) -> Result<bool, ScreenCaptureError> {
        let Some(frame) = self.pending_frame.take() else {
            return Ok(false);
        };
        let content_size = winrt::frame_content_size(&frame.0)
            .map_err(|hr| map_runtime_hr("read captured frame size", hr))?;
        let texture = winrt::frame_texture(&frame.0)
            .map_err(|hr| map_runtime_hr("extract captured D3D11 texture", hr))?;
        let mut desc = D3D11_TEXTURE2D_DESC::default();
        // SAFETY: `texture` is a live `ID3D11Texture2D` and `desc` is a valid out-pointer.
        unsafe { texture.GetDesc(&mut desc) };
        let mut pushed = false;
        if desc.Format == DXGI_FORMAT_B8G8R8A8_UNORM
            && let Some(crop) = clamped_frame_crop(
                content_size.width,
                content_size.height,
                desc.Width,
                desc.Height,
            )
        {
            self.sink.push_texture(
                &self.device,
                &self.context,
                &texture,
                crop,
                surface,
                self.frame_id,
            )?;
            self.frame_id = self.frame_id.wrapping_add(1).max(1);
            pushed = true;
        }
        // Close the captured frame before recreating the frame pool.
        drop(texture);
        drop(frame);

        if content_size.width > 0 && content_size.height > 0 {
            let next_size = SizeInt32 {
                width: content_size.width.min(MAX_CAPTURE_DIM as i32),
                height: content_size.height.min(MAX_CAPTURE_DIM as i32),
            };
            if next_size != self.pool_size {
                match winrt::frame_pool_recreate(
                    &self.session_guard.frame_pool,
                    &self.d3d_device.0,
                    FRAME_POOL_BUFFERS,
                    next_size,
                ) {
                    Ok(()) => {
                        self.pool_size = next_size;
                        self.recreate_failures = 0;
                    }
                    Err(hr)
                        if hr.0 == winrt::RO_E_CLOSED
                            || is_device_lost_hresult(hr.0)
                            || device_is_removed(&self.device) =>
                    {
                        return Err(map_runtime_hr("recreate capture frame pool", hr));
                    }
                    Err(hr) => {
                        if record_recreate_failure(&mut self.recreate_failures) {
                            return Err(map_runtime_hr("recreate capture frame pool", hr));
                        }
                    }
                }
            } else {
                self.recreate_failures = 0;
            }
        }
        Ok(pushed)
    }
}

fn run_worker(
    source_id: String,
    parsed: ParsedSourceId,
    config: ScreenCaptureConfig,
    surface: NativeSurface,
    state: Arc<CaptureState>,
    notify: Arc<WgcNotifyState>,
    tx: mpsc::SyncSender<Result<(), ScreenCaptureError>>,
) {
    let _ro = match winrt::init_winrt_mta() {
        Ok(guard) => guard,
        Err(hr) => {
            let _sent = tx.send(Err(map_wgc_error("initialize Windows Runtime", hr)));
            return;
        }
    };
    let min_interval_ns = min_frame_interval_nanos(config.fps);
    let mut capture = match setup_capture(&source_id, &parsed, &config, min_interval_ns, &notify) {
        Ok(active) => active,
        Err(err) => {
            let _sent = tx.send(Err(err));
            return;
        }
    };
    if tx.send(Ok(())).is_err() {
        return;
    }

    let min_interval = Duration::from_nanos(min_interval_ns);
    let mut last_pushed = None;
    loop {
        if notify.closed.load(Ordering::Acquire) {
            break;
        }
        if notify.item_closed.load(Ordering::Acquire) {
            fail_if_open(
                &notify,
                &state,
                ScreenCaptureError::Cancelled("captured display or window was closed".into()),
            );
            break;
        }
        if let Some(pinned_luid) = capture.pinned_luid {
            let current_gen = device_generation();
            if current_gen != capture.initial_gen {
                if device_is_removed(&capture.device) {
                    fail_if_open(
                        &notify,
                        &state,
                        ScreenCaptureError::Backend(
                            "graphics device was lost during screen capture".into(),
                        ),
                    );
                    break;
                }
                capture.initial_gen = current_gen;
                if !allows_shared_texture(adapter_luid(), Some(pinned_luid)) {
                    capture.sink.switch_to_staging();
                    capture.pinned_luid = None;
                }
            }
        }
        if notify.frame_arrived.swap(false, Ordering::AcqRel)
            && let Err(err) = capture.drain_frames()
        {
            fail_if_open(&notify, &state, err);
            break;
        }
        let timeout_ms = if capture.pending_frame.is_some() {
            match last_pushed {
                Some(prev) => {
                    let elapsed = rune_core::time::now().saturating_duration_since(prev);
                    if elapsed < min_interval {
                        u32::try_from((min_interval - elapsed).as_millis().max(1))
                            .unwrap_or(INFINITE - 1)
                    } else {
                        0
                    }
                }
                None => 0,
            }
        } else {
            INFINITE
        };
        if timeout_ms == 0 && capture.pending_frame.is_some() {
            match capture.process_pending(&surface) {
                Ok(true) => last_pushed = Some(rune_core::time::now()),
                Ok(false) => {}
                Err(err) => {
                    fail_if_open(&notify, &state, err);
                    break;
                }
            }
            continue;
        }
        if notify.closed.load(Ordering::Acquire) {
            break;
        }
        // SAFETY: `wake_event` is an auto-reset Win32 event kept alive by `Arc<WgcNotifyState>`.
        let _waited = unsafe { WaitForSingleObject(notify.wake_event.0, timeout_ms) };
    }
}

pub(in crate::screen) fn start(
    target: &ScreenTarget,
    config: &ScreenCaptureConfig,
    surface: &NativeSurface,
    state: Arc<CaptureState>,
) -> Result<ActiveBackend, ScreenCaptureError> {
    let source_id = match target {
        ScreenTarget::Source(id) => id.clone(),
        ScreenTarget::SystemPicker => {
            return Err(ScreenCaptureError::Unsupported(
                "Windows screen capture requires ScreenTarget::Source from ScreenSource::list"
                    .into(),
            ));
        }
    };
    let parsed = parse_source_id(&source_id).ok_or_else(|| not_found(&source_id))?;
    validate_capture_config(&parsed, config)?;
    let wake_event = OwnedEvent::create(false, false).map_err(|hr| {
        ScreenCaptureError::Backend(format!("create capture event: {}", hr_message(hr)))
    })?;
    let notify = Arc::new(WgcNotifyState {
        closed: AtomicBool::new(false),
        frame_arrived: AtomicBool::new(false),
        item_closed: AtomicBool::new(false),
        wake_event,
    });
    let (tx, rx) = mpsc::sync_channel::<Result<(), ScreenCaptureError>>(1);
    let worker_surface = surface.clone();
    let worker_config = config.clone();
    let worker_state = Arc::clone(&state);
    let worker_notify = Arc::clone(&notify);
    let _worker = std::thread::Builder::new()
        .name("rune-screen-wgc".into())
        .spawn(move || {
            run_worker(
                source_id,
                parsed,
                worker_config,
                worker_surface,
                worker_state,
                worker_notify,
                tx,
            );
        })
        .map_err(|err| {
            ScreenCaptureError::Backend(format!("failed to spawn capture worker thread: {err}"))
        })?;

    match rx.recv_timeout(STARTUP_TIMEOUT) {
        Ok(Ok(())) => Ok(ActiveBackend::Windows(WindowsSession { notify, state })),
        Ok(Err(err)) => {
            notify.closed.store(true, Ordering::Release);
            state.mark_stopped();
            notify.signal();
            Err(err)
        }
        Err(mpsc::RecvTimeoutError::Timeout) => {
            notify.closed.store(true, Ordering::Release);
            state.mark_stopped();
            notify.signal();
            Err(ScreenCaptureError::Backend(
                "timed out starting Windows Graphics Capture".into(),
            ))
        }
        Err(mpsc::RecvTimeoutError::Disconnected) => {
            notify.closed.store(true, Ordering::Release);
            state.mark_stopped();
            Err(ScreenCaptureError::Backend(
                "Windows Graphics Capture worker exited during startup".into(),
            ))
        }
    }
}
