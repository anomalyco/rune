//! Windows WASAPI (`IMMNotificationClient`) backend for [`AudioDeviceWatcher`].
//!
//! Runs COM initialization (`COINIT_MULTITHREADED`) and `IMMDeviceEnumerator` queries on a
//! dedicated worker thread so `IMMNotificationClient` callbacks stay strictly lock-free and never
//! invoke COM re-entrantly or block the caller thread. Reuses `Arc<OwnedEvent>`, a `closed`
//! `AtomicBool`, and `std::mem::forget` on failed unregistration.

#![allow(unsafe_code)]

use super::{DeviceSnapshot, WatcherShared};
use crate::audio::AudioOutputError;
use crate::audio::input::clean_device_string;
use crate::audio::input::windows::device_id_string;
use crate::audio::wasapi::{ComGuard, OwnedEvent};
use crate::win_com::hr_message;
use crate::win_com::wasapi::{
    IMMDeviceEnumerator, IMMNotificationClient, NotificationHandler, notification_client,
};
use rune_win32::Win32::Media::Audio::{
    DEVICE_STATE, DEVICE_STATE_ACTIVE, EDataFlow, ERole, eCapture, eConsole, eRender,
};
use rune_win32::Win32::System::Threading::{INFINITE, SetEvent, WaitForSingleObject};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, mpsc};
use std::time::Duration;

const STARTUP_TIMEOUT: Duration = Duration::from_secs(2);

struct WasapiNotifyState {
    closed: AtomicBool,
    devices_dirty: AtomicBool,
    default_input_dirty: AtomicBool,
    default_output_dirty: AtomicBool,
}

struct WatcherNotifier {
    state: Arc<WasapiNotifyState>,
    wake_event: Arc<OwnedEvent>,
}

impl WatcherNotifier {
    fn signal(&self) {
        // SAFETY: `self.wake_event` keeps the Win32 event handle alive via `Arc<OwnedEvent>` even
        // if unregistration fails and this COM wrapper is leaked on drop.
        unsafe {
            let _signaled = SetEvent(self.wake_event.0);
        }
    }
}

impl NotificationHandler for WatcherNotifier {
    fn on_device_state_changed(&self, _device_id: Option<&[u16]>, _state: DEVICE_STATE) {
        if self.state.closed.load(Ordering::Acquire) {
            return;
        }
        self.state.devices_dirty.store(true, Ordering::Release);
        self.signal();
    }

    fn on_device_added(&self) {
        if self.state.closed.load(Ordering::Acquire) {
            return;
        }
        self.state.devices_dirty.store(true, Ordering::Release);
        self.signal();
    }

    fn on_device_removed(&self, _device_id: Option<&[u16]>) {
        if self.state.closed.load(Ordering::Acquire) {
            return;
        }
        self.state.devices_dirty.store(true, Ordering::Release);
        self.signal();
    }

    fn on_default_device_changed(&self, flow: EDataFlow, role: ERole) {
        if self.state.closed.load(Ordering::Acquire) || role != eConsole {
            return;
        }
        if flow == eCapture {
            self.state.default_input_dirty.store(true, Ordering::Release);
            self.signal();
        } else if flow == eRender {
            self.state.default_output_dirty.store(true, Ordering::Release);
            self.signal();
        }
    }
}

struct RegistrationGuard {
    enumerator: IMMDeviceEnumerator,
    notifier: Option<IMMNotificationClient>,
    notify: Arc<WasapiNotifyState>,
}

impl Drop for RegistrationGuard {
    fn drop(&mut self) {
        self.notify.closed.store(true, Ordering::Release);
        if let Some(notifier) = self.notifier.take() {
            // SAFETY: Unregisters the notification client registered in `run_worker` on this MTA
            // thread while `ComGuard` is still live. `IMMDeviceEnumerator` does not `AddRef` the
            // callback, so if unregistration fails, intentionally leak `notifier` (whose `Arc`s
            // keep `WasapiNotifyState` and `OwnedEvent` alive) so any stray late callback sees
            // `closed == true` and returns `S_OK` without a use-after-free.
            if unsafe { self.enumerator.UnregisterEndpointNotificationCallback(&notifier) }.is_err()
            {
                std::mem::forget(notifier);
            }
        }
    }
}

fn read_device_ids(enumerator: &IMMDeviceEnumerator, flow: EDataFlow) -> Vec<String> {
    // SAFETY: `enumerator` is a live COM `IMMDeviceEnumerator` on this MTA worker thread.
    unsafe {
        let Ok(collection) = enumerator.EnumAudioEndpoints(flow, DEVICE_STATE_ACTIVE) else {
            return Vec::new();
        };
        let Ok(count) = collection.GetCount() else {
            return Vec::new();
        };
        let mut ids = Vec::with_capacity(count as usize);
        for idx in 0..count {
            let Ok(device) = collection.Item(idx) else {
                continue;
            };
            let Some(raw) = device_id_string(&device) else {
                continue;
            };
            let cleaned = clean_device_string(&raw);
            if !cleaned.is_empty() {
                ids.push(cleaned);
            }
        }
        ids
    }
}

fn read_default_id(enumerator: &IMMDeviceEnumerator, flow: EDataFlow) -> Option<String> {
    // SAFETY: `enumerator` is a live COM `IMMDeviceEnumerator` on this MTA worker thread.
    let device = unsafe { enumerator.GetDefaultAudioEndpoint(flow, eConsole) }.ok()?;
    let raw = device_id_string(&device)?;
    let cleaned = clean_device_string(&raw);
    (!cleaned.is_empty()).then_some(cleaned)
}

fn read_snapshot(enumerator: &IMMDeviceEnumerator) -> DeviceSnapshot {
    DeviceSnapshot::new(
        read_device_ids(enumerator, eCapture),
        read_device_ids(enumerator, eRender),
        read_default_id(enumerator, eCapture),
        read_default_id(enumerator, eRender),
    )
}

fn run_worker(
    shared: Arc<WatcherShared>,
    notify: Arc<WasapiNotifyState>,
    wake_event: Arc<OwnedEvent>,
    tx: mpsc::SyncSender<Result<(), AudioOutputError>>,
) {
    let _com = match ComGuard::init() {
        Ok(guard) => guard,
        Err(msg) => {
            let _sent = tx.send(Err(AudioOutputError::OpenFailed(msg)));
            return;
        }
    };
    // SAFETY: COM is initialized in MTA mode above and remains alive until `_com` drops at exit.
    let enumerator = match unsafe { IMMDeviceEnumerator::create() } {
        Ok(enumerator) => enumerator,
        Err(err) => {
            let _sent = tx.send(Err(AudioOutputError::OpenFailed(hr_message(err))));
            return;
        }
    };
    let notifier_obj = notification_client(WatcherNotifier {
        state: Arc::clone(&notify),
        wake_event: Arc::clone(&wake_event),
    });
    // SAFETY: Registers a live agile COM notification client on `enumerator`. Only on success is
    // `notifier_obj` wrapped in `RegistrationGuard`, so a failed registration is never unregistered.
    if let Err(err) = unsafe { enumerator.RegisterEndpointNotificationCallback(&notifier_obj) } {
        let _sent = tx.send(Err(AudioOutputError::OpenFailed(format!(
            "failed to register WASAPI endpoint notifications: {}",
            hr_message(err)
        ))));
        return;
    }
    let reg = RegistrationGuard {
        enumerator,
        notifier: Some(notifier_obj),
        notify: Arc::clone(&notify),
    };
    let mut snapshot = read_snapshot(&reg.enumerator);
    if tx.send(Ok(())).is_err() {
        return;
    }

    loop {
        if notify.closed.load(Ordering::Acquire) {
            break;
        }
        let devices_dirty = notify.devices_dirty.swap(false, Ordering::AcqRel);
        let default_in_dirty = notify.default_input_dirty.swap(false, Ordering::AcqRel);
        let default_out_dirty = notify.default_output_dirty.swap(false, Ordering::AcqRel);
        if devices_dirty || default_in_dirty || default_out_dirty {
            let events = if devices_dirty {
                snapshot.update(read_snapshot(&reg.enumerator))
            } else {
                let next_in = default_in_dirty.then(|| read_default_id(&reg.enumerator, eCapture));
                let next_out = default_out_dirty.then(|| read_default_id(&reg.enumerator, eRender));
                snapshot.update_defaults(next_in, next_out)
            };
            if !events.is_empty() && !notify.closed.load(Ordering::Acquire) {
                shared.push_many(events);
            }
            continue;
        }
        // SAFETY: `wake_event` is an owned auto-reset Win32 event kept alive by `Arc<OwnedEvent>`.
        unsafe {
            let _waited = WaitForSingleObject(wake_event.0, INFINITE);
        }
    }
}

pub(super) struct WasapiWatcher {
    notify: Arc<WasapiNotifyState>,
    wake_event: Arc<OwnedEvent>,
    shared: Arc<WatcherShared>,
}

impl WasapiWatcher {
    pub(super) fn open(shared: Arc<WatcherShared>) -> Result<Self, AudioOutputError> {
        let wake_event = OwnedEvent::create(false, false)
            .map(Arc::new)
            .map_err(|err| AudioOutputError::OpenFailed(hr_message(err)))?;
        let notify = Arc::new(WasapiNotifyState {
            closed: AtomicBool::new(false),
            devices_dirty: AtomicBool::new(false),
            default_input_dirty: AtomicBool::new(false),
            default_output_dirty: AtomicBool::new(false),
        });
        let (tx, rx) = mpsc::sync_channel::<Result<(), AudioOutputError>>(1);
        let worker_shared = Arc::clone(&shared);
        let worker_notify = Arc::clone(&notify);
        let worker_event = Arc::clone(&wake_event);
        let _worker = std::thread::Builder::new()
            .name("rune-audio-watch".into())
            .spawn(move || run_worker(worker_shared, worker_notify, worker_event, tx))
            .map_err(|err| {
                AudioOutputError::OpenFailed(format!(
                    "failed to spawn WASAPI audio device watcher thread: {err}"
                ))
            })?;

        match rx.recv_timeout(STARTUP_TIMEOUT) {
            Ok(Ok(())) => Ok(Self {
                notify,
                wake_event,
                shared,
            }),
            Ok(Err(err)) => {
                notify.closed.store(true, Ordering::Release);
                shared.close();
                // SAFETY: `wake_event` is an `Arc<OwnedEvent>` kept alive for this call.
                unsafe {
                    let _signaled = SetEvent(wake_event.0);
                }
                Err(err)
            }
            Err(mpsc::RecvTimeoutError::Timeout) => {
                notify.closed.store(true, Ordering::Release);
                shared.close();
                // SAFETY: `wake_event` is an `Arc<OwnedEvent>` kept alive for this call.
                unsafe {
                    let _signaled = SetEvent(wake_event.0);
                }
                Err(AudioOutputError::OpenFailed(
                    "timed out starting WASAPI audio device watcher".to_owned(),
                ))
            }
            Err(mpsc::RecvTimeoutError::Disconnected) => {
                notify.closed.store(true, Ordering::Release);
                shared.close();
                Err(AudioOutputError::OpenFailed(
                    "WASAPI audio device watcher exited during startup".to_owned(),
                ))
            }
        }
    }
}

impl Drop for WasapiWatcher {
    fn drop(&mut self) {
        self.notify.closed.store(true, Ordering::Release);
        self.shared.close();
        // SAFETY: `self.wake_event` is kept alive by `Arc<OwnedEvent>` across signaling, by the
        // detached worker thread, and by any leaked `WatcherNotifier` if unregistration fails.
        // Never synchronously `join()` here: the worker may be running the app waker and waiting on
        // a caller mutex held across `Drop`, or invoking `Drop` re-entrantly. The worker wakes on
        // `wake_event`, unregisters `IMMNotificationClient` (whose COM refcount keeps its `Arc`s
        // alive until the final `Release`), releases COM objects, calls `CoUninitialize`, and exits.
        unsafe {
            let _signaled = SetEvent(self.wake_event.0);
        }
    }
}
