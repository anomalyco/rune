//! Thread-local [`FakeCamera`] test double for deterministic headless testing of camera permission
//! state and device enumeration without touching host hardware.

#![forbid(unsafe_code)]

use super::{CameraDevice, MediaPermission, clean_device_string, normalize_camera_devices};
use crate::lock::lock;
use std::cell::RefCell;
use std::fmt;
use std::marker::PhantomData;
use std::sync::{Arc, Mutex};

struct FakeCameraState {
    permission: MediaPermission,
    answer: MediaPermission,
    devices: Vec<CameraDevice>,
}

impl Default for FakeCameraState {
    fn default() -> Self {
        Self {
            permission: MediaPermission::Granted,
            answer: MediaPermission::Granted,
            devices: Vec::new(),
        }
    }
}

thread_local! {
    static INSTALLED_FAKE: RefCell<Option<FakeCamera>> = const { RefCell::new(None) };
}

/// Controllable, thread-local fake camera catalog and permission source for headless tests.
///
/// While installed on the current thread via [`install`](Self::install), [`Camera::permission`],
/// [`Camera::request_permission`], [`Camera::devices`], and [`Camera::devices_async`] read from
/// this instance instead of querying host hardware. Clones share the same underlying state, and
/// dropping the returned [`FakeCameraGuard`] restores whatever override was previously active on
/// the thread (including during panic unwinding).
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
        INSTALLED_FAKE.try_with(|cell| cell.borrow_mut().take()).ok();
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
