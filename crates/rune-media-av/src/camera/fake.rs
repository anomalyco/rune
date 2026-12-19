//! Thread-local [`FakeCamera`] test double for deterministic headless testing of camera permission
//! state, device enumeration, live capture sessions, and synthetic frame delivery without touching
//! host hardware.

#![forbid(unsafe_code)]

use super::{
    CameraConfig, CameraDevice, CameraError, CaptureState, MediaPermission, clean_device_string,
    normalize_camera_devices,
};
use crate::lock::lock;
use crate::native_surface::{ByteFrame, ColorInfo, Format, NativeSurface};
use std::cell::RefCell;
use std::fmt;
use std::marker::PhantomData;
use std::sync::{Arc, Mutex};

const INITIAL_FRAME_DIM: u32 = 4;

struct FakeActiveSession {
    id: u64,
    device_id: String,
    surface: NativeSurface,
    state: Arc<CaptureState>,
}

struct FakeCameraState {
    permission: MediaPermission,
    answer: MediaPermission,
    devices: Vec<CameraDevice>,
    emit_initial_frame: bool,
    start_error: Option<CameraError>,
    next_session_id: u64,
    frame_seq: u64,
    stop_count: usize,
    active: Vec<FakeActiveSession>,
    started: Vec<CameraConfig>,
}

impl Default for FakeCameraState {
    fn default() -> Self {
        Self {
            permission: MediaPermission::Granted,
            answer: MediaPermission::Granted,
            devices: Vec::new(),
            emit_initial_frame: true,
            start_error: None,
            next_session_id: 1,
            frame_seq: 0,
            stop_count: 0,
            active: Vec::new(),
            started: Vec::new(),
        }
    }
}

rune_core::tls::thread_local! {
    static INSTALLED_FAKE: RefCell<Option<FakeCamera>> = const { RefCell::new(None) };
}

/// Controllable, thread-local fake camera catalog, permission source, and capture backend for
/// headless tests.
///
/// While installed on the current thread via [`install`](Self::install), [`Camera::permission`],
/// [`Camera::request_permission`], [`Camera::devices`], [`Camera::devices_async`], and
/// [`Camera::start`] read from this instance instead of querying host hardware. Clones share the
/// same underlying state, and dropping the returned [`FakeCameraGuard`] restores whatever override
/// was previously active on the thread (including during panic unwinding).
///
/// ```
/// use rune_media_av::{Camera, CameraDevice, CameraPosition, FakeCamera, MediaPermission};
///
/// let fake = FakeCamera::new()
///     .permission(MediaPermission::Granted)
///     .device(CameraDevice::new("cam-1", "Front Cam", true, CameraPosition::Front));
/// let _guard = fake.install();
/// assert_eq!(Camera::permission(), MediaPermission::Granted);
/// assert_eq!(Camera::devices().len(), 1);
/// ```
///
/// [`Camera::permission`]: super::Camera::permission
/// [`Camera::request_permission`]: super::Camera::request_permission
/// [`Camera::devices`]: super::Camera::devices
/// [`Camera::devices_async`]: super::Camera::devices_async
/// [`Camera::start`]: super::Camera::start
#[derive(Clone, Default)]
pub struct FakeCamera {
    state: Arc<Mutex<FakeCameraState>>,
}

impl fmt::Debug for FakeCamera {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let g = lock(&self.state);
        f.debug_struct("FakeCamera")
            .field("permission", &g.permission)
            .field("answer", &g.answer)
            .field("devices", &g.devices)
            .field("active_count", &g.active.len())
            .field("stop_count", &g.stop_count)
            .finish()
    }
}

impl FakeCamera {
    /// Creates a fake camera with [`MediaPermission::Granted`] and no devices.
    pub fn new() -> Self {
        Self::default()
    }

    /// Sets the initial permission reported by [`Camera::permission`](super::Camera::permission)
    /// (builder style; default [`MediaPermission::Granted`]).
    pub fn permission(self, permission: MediaPermission) -> Self {
        self.set_permission(permission);
        self
    }

    /// Sets the outcome produced by [`Camera::request_permission`](super::Camera::request_permission)
    /// when the current permission is [`MediaPermission::Undetermined`] (builder style; default
    /// [`MediaPermission::Granted`]). Like a real OS prompt, the resolved state sticks.
    pub fn answers(self, answer: MediaPermission) -> Self {
        self.set_answer(answer);
        self
    }

    /// Appends a camera device descriptor (builder style).
    pub fn device(self, device: CameraDevice) -> Self {
        {
            let mut g = lock(&self.state);
            let mut list = std::mem::take(&mut g.devices);
            list.push(device);
            g.devices = normalize_camera_devices(list);
        }
        self
    }

    /// Replaces all camera device descriptors (builder style).
    pub fn devices(self, devices: impl IntoIterator<Item = CameraDevice>) -> Self {
        self.set_devices(devices);
        self
    }

    /// Controls whether [`Camera::start`](super::Camera::start) pushes an initial synthetic 4x4
    /// BGRA frame onto the camera's [`NativeSurface`] (builder style; default `true`).
    #[must_use]
    pub fn emit_initial_frame(self, emit: bool) -> Self {
        lock(&self.state).emit_initial_frame = emit;
        self
    }

    /// Forces subsequent [`Camera::start`](super::Camera::start) calls to fail with `error`
    /// (builder style; clear with [`set_start_error`](Self::set_start_error)).
    #[must_use]
    pub fn start_error(self, error: CameraError) -> Self {
        self.set_start_error(Some(error));
        self
    }

    /// Updates or clears the error returned by subsequent [`Camera::start`](super::Camera::start)
    /// calls.
    pub fn set_start_error(&self, error: Option<CameraError>) {
        lock(&self.state).start_error = error;
    }

    /// Updates the current permission state across all clones of this fake camera.
    pub fn set_permission(&self, permission: MediaPermission) {
        lock(&self.state).permission = permission;
    }

    /// Updates the permission answer returned when resolving [`MediaPermission::Undetermined`].
    pub fn set_answer(&self, answer: MediaPermission) {
        lock(&self.state).answer = answer;
    }

    /// Adds or replaces a camera device. If `device.is_default()` is `true`, clears the previous
    /// default flag first.
    pub fn add_device(&self, device: CameraDevice) {
        let cleaned_id = clean_device_string(&device.id);
        let mut g = lock(&self.state);
        let mut list = std::mem::take(&mut g.devices);
        if !cleaned_id.is_empty() {
            list.retain(|existing| existing.id != cleaned_id);
        }
        if device.is_default {
            for existing in &mut list {
                existing.is_default = false;
            }
        }
        list.push(device);
        g.devices = normalize_camera_devices(list);
    }

    /// Removes the camera device with matching `id`. Returns `true` if a device was removed.
    pub fn remove_device(&self, id: &str) -> bool {
        let target = clean_device_string(id);
        let mut g = lock(&self.state);
        let before = g.devices.len();
        g.devices.retain(|dev| dev.id != target);
        g.devices.len() != before
    }

    /// Sets the default camera device by `id` (or clears the default flag when `None`). Returns
    /// `false` if `Some(id)` does not match any device in this catalog.
    pub fn set_default_device(&self, id: Option<&str>) -> bool {
        let target = id.map(clean_device_string);
        let mut g = lock(&self.state);
        if let Some(target_id) = target.as_deref()
            && !g.devices.iter().any(|dev| dev.id == target_id)
        {
            return false;
        }
        let mut list = std::mem::take(&mut g.devices);
        for dev in &mut list {
            dev.is_default = target.as_deref() == Some(dev.id.as_str());
        }
        g.devices = normalize_camera_devices(list);
        true
    }

    /// Replaces all camera device descriptors in this catalog.
    pub fn set_devices(&self, devices: impl IntoIterator<Item = CameraDevice>) {
        let normalized = normalize_camera_devices(devices.into_iter().collect());
        lock(&self.state).devices = normalized;
    }

    /// Pushes a deterministic moving BGRA test frame of `width x height` to every active session.
    /// Returns the number of sessions that received the frame.
    pub fn push_test_frame(&self, width: u32, height: u32) -> Result<usize, String> {
        let (targets, seq) = {
            let mut g = lock(&self.state);
            g.frame_seq = g.frame_seq.wrapping_add(1);
            let seq = g.frame_seq;
            let targets: Vec<NativeSurface> = g.active.iter().map(|s| s.surface.clone()).collect();
            (targets, seq)
        };
        let len = (width as usize)
            .checked_mul(height as usize)
            .and_then(|n| n.checked_mul(4))
            .ok_or_else(|| "frame dimensions overflowed".to_owned())?;
        let bgra = make_pattern_bgra(len, seq);
        push_bgra_to_targets(&targets, width, height, &bgra, seq)?;
        Ok(targets.len())
    }

    /// Pushes caller-supplied packed BGRA8 pixels (`width * height * 4` bytes) to every active
    /// session. Returns the number of sessions that received the frame.
    pub fn push_bgra_frame(&self, width: u32, height: u32, bgra: &[u8]) -> Result<usize, String> {
        let (targets, seq) = {
            let mut g = lock(&self.state);
            g.frame_seq = g.frame_seq.wrapping_add(1);
            let seq = g.frame_seq;
            let targets: Vec<NativeSurface> = g.active.iter().map(|s| s.surface.clone()).collect();
            (targets, seq)
        };
        push_bgra_to_targets(&targets, width, height, bgra, seq)?;
        Ok(targets.len())
    }

    /// Pushes packed BGRA8 pixels only to active sessions capturing `device_id`.
    pub fn push_bgra_frame_for(
        &self,
        device_id: &str,
        width: u32,
        height: u32,
        bgra: &[u8],
    ) -> Result<usize, String> {
        let cleaned = clean_device_string(device_id);
        let (targets, seq) = {
            let mut g = lock(&self.state);
            g.frame_seq = g.frame_seq.wrapping_add(1);
            let seq = g.frame_seq;
            let targets: Vec<NativeSurface> = g
                .active
                .iter()
                .filter(|s| s.device_id == cleaned)
                .map(|s| s.surface.clone())
                .collect();
            (targets, seq)
        };
        push_bgra_to_targets(&targets, width, height, bgra, seq)?;
        Ok(targets.len())
    }

    /// Simulates an unexpected backend failure with `error` on all currently active fake sessions.
    /// Returns the number of sessions terminated. Does not increment
    /// [`stop_count`](Self::stop_count).
    pub fn fail_active(&self, error: CameraError) -> usize {
        let states: Vec<Arc<CaptureState>> = {
            let mut g = lock(&self.state);
            g.active.drain(..).map(|s| s.state).collect()
        };
        let count = states.len();
        for state in states {
            state.fail(error.clone());
        }
        count
    }

    /// Number of currently active capture sessions started against this fake.
    pub fn active_count(&self) -> usize {
        lock(&self.state).active.len()
    }

    /// Number of active sessions stopped by caller [`Camera::stop`](super::Camera::stop) or by
    /// dropping the final [`Camera`](super::Camera) clone.
    pub fn stop_count(&self) -> usize {
        lock(&self.state).stop_count
    }

    /// Snapshot of every normalized [`CameraConfig`] passed to a successful
    /// [`Camera::start`](super::Camera::start) call on this fake.
    pub fn started_configs(&self) -> Vec<CameraConfig> {
        lock(&self.state).started.clone()
    }

    /// Installs this fake camera on the current thread (cloning its shared handle) and returns a
    /// [`FakeCameraGuard`] that restores the previous override on drop.
    pub fn install(&self) -> FakeCameraGuard {
        let next = self.clone();
        let previous = INSTALLED_FAKE
            .try_with(|cell| cell.borrow_mut().replace(next))
            .ok()
            .flatten();
        FakeCameraGuard {
            previous,
            _not_send: PhantomData,
        }
    }

    /// Clears any [`FakeCamera`] installed on the current thread.
    pub fn uninstall() {
        INSTALLED_FAKE
            .try_with(|cell| cell.borrow_mut().take())
            .ok();
    }
}

/// Scoped RAII guard returned by [`FakeCamera::install`].
///
/// Restores whichever [`FakeCamera`] was previously installed on the current thread (or none)
/// when dropped, including on early return or panic unwinding.
#[must_use = "dropping FakeCameraGuard immediately restores the previous thread-local fake camera"]
pub struct FakeCameraGuard {
    previous: Option<FakeCamera>,
    _not_send: PhantomData<*const ()>,
}

impl fmt::Debug for FakeCameraGuard {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("FakeCameraGuard")
            .field("has_previous", &self.previous.is_some())
            .finish()
    }
}

impl Drop for FakeCameraGuard {
    fn drop(&mut self) {
        let previous = self.previous.take();
        INSTALLED_FAKE
            .try_with(|cell| std::mem::replace(&mut *cell.borrow_mut(), previous))
            .ok();
    }
}

pub(super) struct FakeSessionHandle {
    state: Arc<Mutex<FakeCameraState>>,
    session_id: u64,
}

impl Drop for FakeSessionHandle {
    fn drop(&mut self) {
        let mut g = lock(&self.state);
        let before = g.active.len();
        g.active.retain(|s| s.id != self.session_id);
        if g.active.len() != before {
            g.stop_count += 1;
        }
    }
}

fn push_bgra_to_targets(
    targets: &[NativeSurface],
    width: u32,
    height: u32,
    bgra: &[u8],
    seq: u64,
) -> Result<(), String> {
    for surface in targets {
        surface.push_bytes(
            ByteFrame {
                width,
                height,
                format: Format::Bgra,
                color: ColorInfo::default(),
                planes: [bgra.to_vec(), Vec::new()],
            },
            seq,
        )?;
    }
    Ok(())
}

fn make_pattern_bgra(len: usize, seq: u64) -> Vec<u8> {
    let shift = (seq & 0xff) as u8;
    let mut out = vec![0u8; len];
    for (idx, px) in out.chunks_exact_mut(4).enumerate() {
        let v = (idx as u8).wrapping_add(shift);
        px[0] = v;
        px[1] = v.wrapping_mul(3);
        px[2] = v.wrapping_add(64);
        px[3] = 255;
    }
    out
}

fn installed() -> Option<FakeCamera> {
    INSTALLED_FAKE
        .try_with(|cell| cell.borrow().clone())
        .ok()
        .flatten()
}

pub(super) fn installed_permission() -> Option<MediaPermission> {
    installed().map(|fake| lock(&fake.state).permission)
}

pub(super) fn request_installed_permission() -> Option<MediaPermission> {
    installed().map(|fake| {
        let mut g = lock(&fake.state);
        if g.permission == MediaPermission::Undetermined {
            g.permission = g.answer;
        }
        g.permission
    })
}

pub(super) fn installed_devices() -> Option<Vec<CameraDevice>> {
    installed().map(|fake| lock(&fake.state).devices.clone())
}

pub(super) fn start_installed(
    config: &CameraConfig,
    surface: &NativeSurface,
    capture_state: Arc<CaptureState>,
) -> Option<Result<FakeSessionHandle, CameraError>> {
    let fake = installed()?;
    let (session_id, emit_seq) = {
        let mut g = lock(&fake.state);
        if let Some(ref err) = g.start_error {
            return Some(Err(err.clone()));
        }
        match g.permission {
            MediaPermission::Granted => {}
            MediaPermission::Denied | MediaPermission::Restricted => {
                return Some(Err(CameraError::PermissionDenied(
                    "camera permission is denied".into(),
                )));
            }
            MediaPermission::Undetermined => {
                return Some(Err(CameraError::PermissionDenied(
                    "camera permission has not been granted".into(),
                )));
            }
        }
        let resolved_id = match config.device_id.as_deref() {
            Some(id) => {
                if !g.devices.iter().any(|dev| dev.id == id) {
                    return Some(Err(CameraError::DeviceNotFound(format!(
                        "camera device '{id}' was not found"
                    ))));
                }
                id.to_owned()
            }
            None => match g
                .devices
                .iter()
                .find(|dev| dev.is_default)
                .or_else(|| g.devices.first())
            {
                Some(dev) => dev.id.clone(),
                None => {
                    return Some(Err(CameraError::DeviceNotFound(
                        "no camera device is available".into(),
                    )));
                }
            },
        };

        let session_id = g.next_session_id;
        g.next_session_id = g.next_session_id.wrapping_add(1);
        g.active.push(FakeActiveSession {
            id: session_id,
            device_id: resolved_id,
            surface: surface.clone(),
            state: capture_state,
        });
        g.started.push(config.clone());
        let emit_seq = if g.emit_initial_frame {
            g.frame_seq = g.frame_seq.wrapping_add(1);
            Some(g.frame_seq)
        } else {
            None
        };
        (session_id, emit_seq)
    };

    if let Some(seq) = emit_seq {
        let len = (INITIAL_FRAME_DIM * INITIAL_FRAME_DIM * 4) as usize;
        let bgra = make_pattern_bgra(len, seq);
        push_bgra_to_targets(
            &[surface.clone()],
            INITIAL_FRAME_DIM,
            INITIAL_FRAME_DIM,
            &bgra,
            seq,
        )
        .ok();
    }

    Some(Ok(FakeSessionHandle {
        state: fake.state,
        session_id,
    }))
}
