//! Thread-local [`FakeAudioDevices`] catalog for deterministic headless testing of audio device
//! enumeration and pinned [`AudioOutput`] routing without touching host audio hardware.

#![forbid(unsafe_code)]

use super::input::{AudioInputDevice, clean_device_string, normalize_input_devices};
use super::output_devices::normalize_output_devices;
use super::silent::SilentDevice;
use super::{
    AudioBackend, AudioOutput, AudioOutputDevice, AudioOutputError, ClockFn, SinkDevice, SinkError,
    SinkWaker, ValidatedSpec,
};
use crate::lock::lock;
use std::cell::RefCell;
use std::fmt;
use std::marker::PhantomData;
use std::sync::atomic::{AtomicBool, Ordering, fence};
use std::sync::{Arc, Mutex, OnceLock, Weak};
use std::time::Duration;

struct FakeSinkHandle {
    pinned_id: String,
    disconnected: AtomicBool,
    waker: OnceLock<SinkWaker>,
}

#[derive(Default)]
struct FakeAudioState {
    inputs: Vec<AudioInputDevice>,
    outputs: Vec<AudioOutputDevice>,
    sinks: Vec<Weak<FakeSinkHandle>>,
}

impl FakeAudioState {
    fn disconnect_missing_sinks(&mut self) -> Vec<Arc<FakeSinkHandle>> {
        let mut to_wake = Vec::new();
        self.sinks.retain(|weak| {
            let Some(handle) = weak.upgrade() else {
                return false;
            };
            let present = self.outputs.iter().any(|dev| dev.id == handle.pinned_id);
            if !present {
                if !handle.disconnected.swap(true, Ordering::AcqRel) {
                    to_wake.push(handle);
                }
                false
            } else {
                true
            }
        });
        to_wake
    }
}

fn wake_sinks(handles: Vec<Arc<FakeSinkHandle>>) {
    if handles.is_empty() {
        return;
    }
    fence(Ordering::SeqCst);
    for handle in handles {
        if let Some(waker) = handle.waker.get() {
            waker.wake();
        }
    }
}

thread_local! {
    static INSTALLED_FAKE: RefCell<Option<FakeAudioDevices>> = const { RefCell::new(None) };
}

/// Controllable, thread-local fake audio device catalog for deterministic headless tests.
///
/// While installed on the current thread (via [`install`](Self::install)),
/// [`list_audio_output_devices`](super::list_audio_output_devices),
/// [`list_audio_output_devices_async`](super::list_audio_output_devices_async),
/// [`list_audio_input_devices`](super::list_audio_input_devices),
/// [`list_audio_input_devices_async`](super::list_audio_input_devices_async), and
/// [`AudioOutput::open`] read from this catalog instead of host audio hardware. Clones share the
/// same underlying state, so removing an output while a stream is pinned to it transitions that
/// stream to [`AudioOutputState::DeviceLost`](super::AudioOutputState::DeviceLost).
///
/// ```
/// use rune_media_av::{AudioOutputDevice, FakeAudioDevices, list_audio_output_devices};
///
/// let fake = FakeAudioDevices::new()
///     .output(AudioOutputDevice::new("spk", "Speakers", true, 2, 48_000));
/// let _guard = fake.install();
/// assert_eq!(list_audio_output_devices().len(), 1);
/// ```
#[derive(Clone, Default)]
pub struct FakeAudioDevices {
    state: Arc<Mutex<FakeAudioState>>,
}

impl fmt::Debug for FakeAudioDevices {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let g = lock(&self.state);
        f.debug_struct("FakeAudioDevices")
            .field("inputs", &g.inputs)
            .field("outputs", &g.outputs)
            .finish()
    }
}

impl FakeAudioDevices {
    /// Creates an empty fake audio device catalog.
    pub fn new() -> Self {
        Self::default()
    }

    /// Appends an output device descriptor to this catalog (builder style).
    pub fn output(self, device: AudioOutputDevice) -> Self {
        {
            let mut g = lock(&self.state);
            let mut list = std::mem::take(&mut g.outputs);
            list.push(device);
            g.outputs = normalize_output_devices(list);
        }
        self
    }

    /// Replaces all output device descriptors in this catalog (builder style).
    pub fn outputs(self, devices: impl IntoIterator<Item = AudioOutputDevice>) -> Self {
        self.set_outputs(devices);
        self
    }

    /// Appends an input device descriptor to this catalog (builder style).
    pub fn input(self, device: AudioInputDevice) -> Self {
        {
            let mut g = lock(&self.state);
            let mut list = std::mem::take(&mut g.inputs);
            list.push(device);
            g.inputs = normalize_input_devices(list);
        }
        self
    }

    /// Replaces all input device descriptors in this catalog (builder style).
    pub fn inputs(self, devices: impl IntoIterator<Item = AudioInputDevice>) -> Self {
        self.set_inputs(devices);
        self
    }

    /// Adds or replaces an output device. If `device.is_default()` is `true`, clears the previous
    /// default output flag first.
    pub fn add_output(&self, device: AudioOutputDevice) {
        let cleaned_id = clean_device_string(&device.id);
        let to_wake = {
            let mut g = lock(&self.state);
            let mut list = std::mem::take(&mut g.outputs);
            if !cleaned_id.is_empty() {
                list.retain(|existing| existing.id != cleaned_id);
            }
            if device.is_default {
                for existing in &mut list {
                    existing.is_default = false;
                }
            }
            list.push(device);
            g.outputs = normalize_output_devices(list);
            g.disconnect_missing_sinks()
        };
        wake_sinks(to_wake);
    }

    /// Removes the output device with matching `id`, marking any open pinned [`AudioOutput`]
    /// stream on that device as lost. Returns `true` if a device was removed.
    pub fn remove_output(&self, id: &str) -> bool {
        let target = clean_device_string(id);
        let (removed, to_wake) = {
            let mut g = lock(&self.state);
            let before = g.outputs.len();
            g.outputs.retain(|dev| dev.id != target);
            let removed = g.outputs.len() != before;
            let to_wake = if removed {
                g.disconnect_missing_sinks()
            } else {
                Vec::new()
            };
            (removed, to_wake)
        };
        wake_sinks(to_wake);
        removed
    }

    /// Sets the default output device by `id` (or clears the default flag when `None`). Returns
    /// `false` if `Some(id)` does not match any output device in this catalog.
    pub fn set_default_output(&self, id: Option<&str>) -> bool {
        let target = id.map(clean_device_string);
        let mut g = lock(&self.state);
        if let Some(ref target_id) = target
            && !g.outputs.iter().any(|dev| dev.id == *target_id)
        {
            return false;
        }
        let mut list = std::mem::take(&mut g.outputs);
        for dev in &mut list {
            dev.is_default = target.as_deref() == Some(dev.id.as_str());
        }
        g.outputs = normalize_output_devices(list);
        true
    }

    /// Replaces all output devices in this catalog, disconnecting any open pinned [`AudioOutput`]
    /// streams whose device ID is no longer present.
    pub fn set_outputs(&self, devices: impl IntoIterator<Item = AudioOutputDevice>) {
        let normalized = normalize_output_devices(devices.into_iter().collect());
        let to_wake = {
            let mut g = lock(&self.state);
            g.outputs = normalized;
            g.disconnect_missing_sinks()
        };
        wake_sinks(to_wake);
    }

    /// Replaces all input devices in this catalog.
    pub fn set_inputs(&self, devices: impl IntoIterator<Item = AudioInputDevice>) {
        let normalized = normalize_input_devices(devices.into_iter().collect());
        lock(&self.state).inputs = normalized;
    }

    /// Installs this catalog on the current thread (cloning its shared handle) and returns a
    /// [`FakeAudioDevicesGuard`] that restores the previously installed catalog on drop (including
    /// on early return or panic unwinding).
    pub fn install(&self) -> FakeAudioDevicesGuard {
        let next = self.clone();
        let previous = INSTALLED_FAKE
            .try_with(|cell| cell.borrow_mut().replace(next))
            .ok()
            .flatten();
        FakeAudioDevicesGuard {
            previous,
            _not_send: PhantomData,
        }
    }

    /// Removes any [`FakeAudioDevices`] installed on the current thread, restoring real platform
    /// device queries and headless fallback behavior.
    pub fn uninstall() {
        let _removed = INSTALLED_FAKE.try_with(|cell| cell.borrow_mut().take()).ok();
    }

    pub(super) fn open_output(
        &self,
        mut spec: ValidatedSpec,
        clock: ClockFn,
    ) -> Result<AudioOutput, AudioOutputError> {
        let (device, handle) = {
            let mut g = lock(&self.state);
            let device = match spec.device_id.as_deref() {
                Some(id) => g
                    .outputs
                    .iter()
                    .find(|dev| dev.id == id)
                    .cloned()
                    .ok_or_else(|| AudioOutputError::DeviceNotFound(id.to_owned()))?,
                None => g.outputs.first().cloned().ok_or_else(|| {
                    AudioOutputError::DeviceNotFound("no default audio output device".to_owned())
                })?,
            };
            let handle = spec.device_id.as_ref().map(|pinned_id| {
                let h = Arc::new(FakeSinkHandle {
                    pinned_id: pinned_id.clone(),
                    disconnected: AtomicBool::new(false),
                    waker: OnceLock::new(),
                });
                g.sinks.retain(|weak| weak.strong_count() > 0);
                g.sinks.push(Arc::downgrade(&h));
                h
            });
            (device, handle)
        };

        if spec.negotiate_format {
            spec.sample_rate = device.sample_rate;
            spec.channels = device.channels;
            spec.frame_bytes = spec.format.bytes_per_sample() * usize::from(device.channels);
        }
        let sink = FakeOutputSink {
            inner: SilentDevice::new(&spec, clock.clone()),
            handle,
        };
        AudioOutput::from_device(spec, Box::new(sink), clock)
    }
}

/// Scoped guard returned by [`FakeAudioDevices::install`].
///
/// Restores whichever [`FakeAudioDevices`] catalog was previously installed on the current thread
/// (or none, restoring real platform device queries and headless fallback) when dropped, including
/// on early return or panic unwinding.
#[must_use = "dropping FakeAudioDevicesGuard immediately restores the previous thread-local catalog"]
pub struct FakeAudioDevicesGuard {
    previous: Option<FakeAudioDevices>,
    _not_send: PhantomData<*const ()>,
}

impl fmt::Debug for FakeAudioDevicesGuard {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("FakeAudioDevicesGuard")
            .field("has_previous", &self.previous.is_some())
            .finish()
    }
}

impl Drop for FakeAudioDevicesGuard {
    fn drop(&mut self) {
        let previous = self.previous.take();
        let _replaced = INSTALLED_FAKE
            .try_with(|cell| std::mem::replace(&mut *cell.borrow_mut(), previous))
            .ok();
    }
}

pub(super) fn installed_fake() -> Option<FakeAudioDevices> {
    INSTALLED_FAKE
        .try_with(|cell| cell.borrow().clone())
        .ok()
        .flatten()
}

pub(super) fn installed_fake_outputs() -> Option<Vec<AudioOutputDevice>> {
    installed_fake().map(|fake| lock(&fake.state).outputs.clone())
}

pub(super) fn installed_fake_inputs() -> Option<Vec<AudioInputDevice>> {
    installed_fake().map(|fake| lock(&fake.state).inputs.clone())
}

struct FakeOutputSink {
    inner: SilentDevice,
    handle: Option<Arc<FakeSinkHandle>>,
}

impl FakeOutputSink {
    fn check_connected(&self) -> Result<(), SinkError> {
        if let Some(handle) = &self.handle
            && handle.disconnected.load(Ordering::Acquire)
        {
            return Err(SinkError::Lost(format!(
                "audio output device '{}' disconnected",
                handle.pinned_id
            )));
        }
        Ok(())
    }
}

impl SinkDevice for FakeOutputSink {
    fn backend(&self) -> AudioBackend {
        AudioBackend::Silent
    }

    fn set_waker(&mut self, waker: SinkWaker) {
        if let Some(handle) = &self.handle {
            let installed = handle.waker.get_or_init(|| waker);
            fence(Ordering::SeqCst);
            if handle.disconnected.load(Ordering::Acquire) {
                installed.wake();
            }
        }
    }

    fn poll_status(&mut self) -> Result<(), SinkError> {
        self.check_connected()
    }

    fn available_frames(&mut self) -> Result<Option<usize>, SinkError> {
        self.check_connected()?;
        self.inner.available_frames()
    }

    fn write(&mut self, pcm: &[u8]) -> Result<usize, SinkError> {
        self.check_connected()?;
        self.inner.write(pcm)
    }

    fn flush_pending(&mut self) -> Result<(), SinkError> {
        self.check_connected()?;
        self.inner.flush_pending()
    }

    fn latency_frames(&mut self) -> Result<u64, SinkError> {
        self.check_connected()?;
        self.inner.latency_frames()
    }

    fn flush(&mut self) -> Result<(), SinkError> {
        self.check_connected()?;
        self.inner.flush()
    }

    fn resume(&mut self) -> Result<(), SinkError> {
        self.check_connected()
    }

    fn pace(&self) -> Duration {
        self.inner.pace()
    }
}
