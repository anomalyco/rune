//! Cross-platform audio device hot-plug and default-routing watcher ([`AudioDeviceWatcher`]).
//!
//! Zero OS listeners are registered while no [`AudioDeviceWatcher`] handle is alive. Platform
//! backends:
//! - **macOS:** CoreAudio HAL `AudioObjectAddPropertyListener` on the system object keyed by an
//!   opaque monotonic `usize` token in a process-global registry (never dereferencing raw
//!   userdata), for device list, default input, and default output changes.
//! - **Windows (`windows-media`):** `IMMNotificationClient` on a dedicated detached MTA worker
//!   thread, signaled via `Arc<OwnedEvent>` with a `closed` `AtomicBool` guard, non-blocking
//!   `Drop` teardown, and safe leak fallback if unregistration fails.
//! - **Linux:** Runtime-`dlopen` PulseAudio (`libpulse.so.0`, also served by `pipewire-pulse`)
//!   `pa_context_subscribe` on `pa_threaded_mainloop`, routing wakers and unlock-before-stop
//!   teardown through a detached coalescing notifier thread.
//! - **Web (`wasm32-unknown-unknown`, non-atomics, `web-audio`):** `navigator.mediaDevices`
//!   `devicechange` event listener stored in a thread-local registry with zero `unsafe`.
//! - **Headless / tests:** When a [`FakeAudioDevices`](super::FakeAudioDevices) catalog is
//!   installed on the current thread (or [`is_headless_audio`] is `true`), opens without touching
//!   host audio hardware.

#[cfg(target_os = "linux")]
mod linux;
#[cfg(target_os = "macos")]
mod macos;
#[cfg(any(target_os = "linux", all(test, not(target_arch = "wasm32"))))]
mod notify;
#[cfg(all(
    target_arch = "wasm32",
    target_os = "unknown",
    not(target_feature = "atomics"),
    feature = "web-audio"
))]
mod web;
#[cfg(all(target_os = "windows", feature = "windows-media"))]
mod windows;

#[cfg(test)]
mod tests;

use super::fake_devices::installed_fake;
use super::{AudioOutputError, MAX_EVENTS, is_headless_audio};
use crate::lock::lock;
use crate::video::WakerSlot;
use std::collections::VecDeque;
use std::fmt;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

/// Discrete audio device topology or default-routing change emitted by [`AudioDeviceWatcher`].
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum AudioDeviceEvent {
    /// One or more audio input devices were added, removed, or changed availability.
    InputDevicesChanged,
    /// One or more audio output devices were added, removed, or changed availability.
    OutputDevicesChanged,
    /// The system default audio input device changed to the reported ID, or `None` when no default
    /// input device is active.
    DefaultInputChanged(Option<String>),
    /// The system default audio output device changed to the reported ID, or `None` when no
    /// default output device is active.
    DefaultOutputChanged(Option<String>),
}

#[derive(Default)]
struct EventQueue {
    events: VecDeque<AudioDeviceEvent>,
    generation: u64,
}

/// Shared bounded event queue and waker slot owned jointly by [`AudioDeviceWatcher`] and its
/// active backend (or held weakly by [`FakeAudioDevices`](super::FakeAudioDevices)).
#[derive(Default)]
pub(in crate::audio) struct WatcherShared {
    closed: AtomicBool,
    queue: Mutex<EventQueue>,
    waker: WakerSlot,
}

impl WatcherShared {
    pub(in crate::audio) fn push(&self, event: AudioDeviceEvent) {
        if let Some(gen_id) = self.push_quiet(event) {
            self.waker.tell(gen_id);
        }
    }

    pub(in crate::audio) fn push_many(&self, events: impl IntoIterator<Item = AudioDeviceEvent>) {
        if let Some(gen_id) = self.push_many_quiet(events) {
            self.waker.tell(gen_id);
        }
    }

    pub(super) fn push_quiet(&self, event: AudioDeviceEvent) -> Option<u64> {
        if self.closed.load(Ordering::Acquire) {
            return None;
        }
        let mut q = lock(&self.queue);
        if self.closed.load(Ordering::Acquire) {
            return None;
        }
        if q.events.len() >= MAX_EVENTS {
            q.events.pop_front();
        }
        q.events.push_back(event);
        q.generation = q.generation.wrapping_add(1).max(1);
        Some(q.generation)
    }

    pub(super) fn push_many_quiet(
        &self,
        events: impl IntoIterator<Item = AudioDeviceEvent>,
    ) -> Option<u64> {
        if self.closed.load(Ordering::Acquire) {
            return None;
        }
        let mut q = lock(&self.queue);
        if self.closed.load(Ordering::Acquire) {
            return None;
        }
        let mut pushed = false;
        for event in events {
            if q.events.len() >= MAX_EVENTS {
                q.events.pop_front();
            }
            q.events.push_back(event);
            pushed = true;
        }
        if !pushed {
            return None;
        }
        q.generation = q.generation.wrapping_add(1).max(1);
        Some(q.generation)
    }

    #[cfg(any(target_os = "linux", all(test, not(target_arch = "wasm32"))))]
    pub(super) fn wake(&self, gen_id: u64) {
        if !self.closed.load(Ordering::Acquire) {
            self.waker.tell(gen_id);
        }
    }

    pub(super) fn close(&self) {
        self.closed.store(true, Ordering::Release);
        self.waker.clear();
    }

    fn set_waker(&self, waker: rune_core::Waker) {
        if self.closed.load(Ordering::Acquire) {
            return;
        }
        self.waker.set(waker);
        let gen_id = {
            let q = lock(&self.queue);
            (!q.events.is_empty()).then_some(q.generation)
        };
        if let Some(gen_id) = gen_id {
            self.waker.tell(gen_id);
        }
    }

    fn take_events(&self) -> Vec<AudioDeviceEvent> {
        let mut q = lock(&self.queue);
        if q.events.is_empty() {
            return Vec::new();
        }
        q.events.drain(..).collect()
    }

    fn queued_len(&self) -> usize {
        lock(&self.queue).events.len()
    }
}

enum Backend {
    Fake,
    Silent,
    #[cfg(target_os = "macos")]
    CoreAudio(macos::CoreAudioWatcher),
    #[cfg(all(target_os = "windows", feature = "windows-media"))]
    Wasapi(windows::WasapiWatcher),
    #[cfg(target_os = "linux")]
    PulseAudio(linux::PulseWatcher),
    #[cfg(all(
        target_arch = "wasm32",
        target_os = "unknown",
        not(target_feature = "atomics"),
        feature = "web-audio"
    ))]
    Web(web::WebWatcher),
}

impl Backend {
    const fn name(&self) -> &'static str {
        match self {
            Self::Fake => "Fake",
            Self::Silent => "Silent",
            #[cfg(target_os = "macos")]
            Self::CoreAudio(_) => "CoreAudio",
            #[cfg(all(target_os = "windows", feature = "windows-media"))]
            Self::Wasapi(_) => "Wasapi",
            #[cfg(target_os = "linux")]
            Self::PulseAudio(_) => "PulseAudio",
            #[cfg(all(
                target_arch = "wasm32",
                target_os = "unknown",
                not(target_feature = "atomics"),
                feature = "web-audio"
            ))]
            Self::Web(_) => "Web",
        }
    }
}

/// Active subscription for audio input/output hot-plug and default-device change notifications.
///
/// Dropping the watcher unregisters its OS listener so zero platform callbacks remain registered
/// when no handle is alive.
///
/// ```
/// use rune_media_av::{
///     AudioDeviceEvent, AudioDeviceWatcher, AudioOutputDevice, FakeAudioDevices,
/// };
/// use std::sync::Arc;
///
/// let fake = FakeAudioDevices::new();
/// let _guard = fake.install();
/// let watcher = AudioDeviceWatcher::open(Arc::new(|| {})).unwrap();
/// fake.add_output(AudioOutputDevice::new("spk-1", "Speakers", true, 2, 48_000));
/// assert_eq!(
///     watcher.take_events(),
///     vec![
///         AudioDeviceEvent::OutputDevicesChanged,
///         AudioDeviceEvent::DefaultOutputChanged(Some("spk-1".to_owned())),
///     ]
/// );
/// ```
pub struct AudioDeviceWatcher {
    /// Declared first so the OS backend unregisters and stops before `shared` drops.
    backend: Mutex<Backend>,
    shared: Arc<WatcherShared>,
}

impl Drop for AudioDeviceWatcher {
    fn drop(&mut self) {
        self.shared.close();
    }
}

impl fmt::Debug for AudioDeviceWatcher {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("AudioDeviceWatcher")
            .field("backend", &lock(&self.backend).name())
            .field("queued_events", &self.shared.queued_len())
            .finish()
    }
}

impl AudioDeviceWatcher {
    /// Returns whether this target and enabled feature set provide a live OS audio device watcher
    /// backend (independent of [`FakeAudioDevices`](super::FakeAudioDevices) or headless mode).
    pub const fn is_supported() -> bool {
        cfg!(any(
            target_os = "macos",
            all(target_os = "windows", feature = "windows-media"),
            target_os = "linux",
            all(
                target_arch = "wasm32",
                target_os = "unknown",
                not(target_feature = "atomics"),
                feature = "web-audio"
            )
        ))
    }

    /// Starts observing audio device arrival, removal, and default-device changes, invoking
    /// `waker` whenever new events are queued.
    ///
    /// When a [`FakeAudioDevices`](super::FakeAudioDevices) instance is installed on the current
    /// thread, subscribes to that fake catalog without touching host audio hardware. When
    /// [`is_headless_audio`] is `true` and no fake is installed, returns a silent no-op watcher.
    /// Otherwise opens the active platform backend, returning [`AudioOutputError::Unsupported`] on
    /// targets without a native watcher backend.
    pub fn open(waker: rune_core::Waker) -> Result<Self, AudioOutputError> {
        let shared = Arc::new(WatcherShared::default());
        shared.waker.set(waker);

        if let Some(fake) = installed_fake() {
            fake.register_watcher(&shared);
            return Ok(Self {
                backend: Mutex::new(Backend::Fake),
                shared,
            });
        }
        if is_headless_audio() {
            return Ok(Self {
                backend: Mutex::new(Backend::Silent),
                shared,
            });
        }

        let backend = match open_platform_backend(Arc::clone(&shared)) {
            Ok(backend) => backend,
            Err(err) => {
                shared.close();
                return Err(err);
            }
        };
        Ok(Self {
            backend: Mutex::new(backend),
            shared,
        })
    }

    /// Replaces the waker invoked when new [`AudioDeviceEvent`] notifications arrive. If unread
    /// events are already queued, notifies `waker` once immediately.
    pub fn set_waker(&self, waker: rune_core::Waker) {
        self.shared.set_waker(waker);
    }

    /// Drains and returns all queued [`AudioDeviceEvent`] notifications in arrival order.
    pub fn take_events(&self) -> Vec<AudioDeviceEvent> {
        self.shared.take_events()
    }
}

fn open_platform_backend(shared: Arc<WatcherShared>) -> Result<Backend, AudioOutputError> {
    #[cfg(target_os = "macos")]
    {
        macos::CoreAudioWatcher::open(shared).map(Backend::CoreAudio)
    }
    #[cfg(all(target_os = "windows", feature = "windows-media"))]
    {
        windows::WasapiWatcher::open(shared).map(Backend::Wasapi)
    }
    #[cfg(target_os = "linux")]
    {
        linux::PulseWatcher::open(shared).map(Backend::PulseAudio)
    }
    #[cfg(all(
        target_arch = "wasm32",
        target_os = "unknown",
        not(target_feature = "atomics"),
        feature = "web-audio"
    ))]
    {
        web::WebWatcher::open(shared).map(Backend::Web)
    }
    #[cfg(not(any(
        target_os = "macos",
        all(target_os = "windows", feature = "windows-media"),
        target_os = "linux",
        all(
            target_arch = "wasm32",
            target_os = "unknown",
            not(target_feature = "atomics"),
            feature = "web-audio"
        )
    )))]
    {
        let _unused = shared;
        Err(AudioOutputError::Unsupported)
    }
}

/// Sorted, deduplicated snapshot of active device IDs and system defaults used by CoreAudio and
/// WASAPI backends to emit only real topology and default-routing deltas.
#[cfg(any(
    target_os = "macos",
    all(target_os = "windows", feature = "windows-media"),
    test
))]
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(super) struct DeviceSnapshot {
    inputs: Vec<String>,
    outputs: Vec<String>,
    default_input: Option<String>,
    default_output: Option<String>,
}

#[cfg(any(
    target_os = "macos",
    all(target_os = "windows", feature = "windows-media"),
    test
))]
impl DeviceSnapshot {
    pub(super) fn new(
        mut inputs: Vec<String>,
        mut outputs: Vec<String>,
        default_input: Option<String>,
        default_output: Option<String>,
    ) -> Self {
        inputs.sort_unstable();
        inputs.dedup();
        outputs.sort_unstable();
        outputs.dedup();
        Self {
            inputs,
            outputs,
            default_input,
            default_output,
        }
    }

    pub(super) fn update(&mut self, next: Self) -> Vec<AudioDeviceEvent> {
        let mut events = Vec::new();
        if self.inputs != next.inputs {
            self.inputs = next.inputs;
            events.push(AudioDeviceEvent::InputDevicesChanged);
        }
        if self.outputs != next.outputs {
            self.outputs = next.outputs;
            events.push(AudioDeviceEvent::OutputDevicesChanged);
        }
        if self.default_input != next.default_input {
            self.default_input = next.default_input.clone();
            events.push(AudioDeviceEvent::DefaultInputChanged(next.default_input));
        }
        if self.default_output != next.default_output {
            self.default_output = next.default_output.clone();
            events.push(AudioDeviceEvent::DefaultOutputChanged(next.default_output));
        }
        events
    }

    pub(super) fn update_defaults(
        &mut self,
        default_input: Option<Option<String>>,
        default_output: Option<Option<String>>,
    ) -> Vec<AudioDeviceEvent> {
        let mut events = Vec::new();
        if let Some(next_in) = default_input
            && self.default_input != next_in
        {
            self.default_input = next_in.clone();
            events.push(AudioDeviceEvent::DefaultInputChanged(next_in));
        }
        if let Some(next_out) = default_output
            && self.default_output != next_out
        {
            self.default_output = next_out.clone();
            events.push(AudioDeviceEvent::DefaultOutputChanged(next_out));
        }
        events
    }
}

/// PulseAudio subscription masks from `pulse/def.h`.
#[cfg(target_os = "linux")]
pub(super) const PA_SUBSCRIPTION_MASK_SINK: u32 = 0x0001;
#[cfg(target_os = "linux")]
pub(super) const PA_SUBSCRIPTION_MASK_SOURCE: u32 = 0x0002;
#[cfg(target_os = "linux")]
pub(super) const PA_SUBSCRIPTION_MASK_SERVER: u32 = 0x0080;

#[cfg(any(target_os = "linux", test))]
const PA_SUBSCRIPTION_EVENT_SINK: u32 = 0x0000;
#[cfg(any(target_os = "linux", test))]
const PA_SUBSCRIPTION_EVENT_SOURCE: u32 = 0x0001;
#[cfg(any(target_os = "linux", test))]
const PA_SUBSCRIPTION_EVENT_SERVER: u32 = 0x0007;
#[cfg(any(target_os = "linux", test))]
const PA_SUBSCRIPTION_EVENT_FACILITY_MASK: u32 = 0x000F;
#[cfg(any(target_os = "linux", test))]
const PA_SUBSCRIPTION_EVENT_NEW: u32 = 0x0000;
#[cfg(any(target_os = "linux", test))]
const PA_SUBSCRIPTION_EVENT_REMOVE: u32 = 0x0020;
#[cfg(any(target_os = "linux", test))]
const PA_SUBSCRIPTION_EVENT_TYPE_MASK: u32 = 0x0030;

/// Action derived from a raw PulseAudio `pa_subscription_event_type_t` value.
#[cfg(any(target_os = "linux", test))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum PulseWatchAction {
    InputDevicesChanged,
    OutputDevicesChanged,
    ServerChanged,
}

/// Classifies a PulseAudio `pa_context_subscribe_cb_t` event mask.
///
/// Ignores `PA_SUBSCRIPTION_EVENT_CHANGE` on sinks and sources so volume/mute adjustments do not
/// trigger spurious device-list refreshes; default sink/source switches arrive under
/// `PA_SUBSCRIPTION_EVENT_SERVER`.
#[cfg(any(target_os = "linux", test))]
pub(super) const fn classify_pulse_subscription_event(event_type: u32) -> Option<PulseWatchAction> {
    let facility = event_type & PA_SUBSCRIPTION_EVENT_FACILITY_MASK;
    let kind = event_type & PA_SUBSCRIPTION_EVENT_TYPE_MASK;
    match facility {
        PA_SUBSCRIPTION_EVENT_SINK
            if kind == PA_SUBSCRIPTION_EVENT_NEW || kind == PA_SUBSCRIPTION_EVENT_REMOVE =>
        {
            Some(PulseWatchAction::OutputDevicesChanged)
        }
        PA_SUBSCRIPTION_EVENT_SOURCE
            if kind == PA_SUBSCRIPTION_EVENT_NEW || kind == PA_SUBSCRIPTION_EVENT_REMOVE =>
        {
            Some(PulseWatchAction::InputDevicesChanged)
        }
        PA_SUBSCRIPTION_EVENT_SERVER => Some(PulseWatchAction::ServerChanged),
        _ => None,
    }
}
