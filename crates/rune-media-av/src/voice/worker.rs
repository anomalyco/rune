//! Control worker coordinating [`machine::step`](super::machine::step) with a platform or fake
//! [`VoiceDevice`].
//!
//! Native targets spawn one dedicated `rune-voice` control thread parked on a `Condvar` (zero
//! polling when idle). `wasm32` executes transitions inline so [`FakeVoice`](super::FakeVoice)
//! works cleanly on every target without `std::thread::spawn`.

use super::machine::{Effect, Event, Phase, step};
use super::ring::StreamRings;
use super::{ValidatedSpec, VoiceError, VoiceEvent, VoiceState};
use crate::lock::lock;
use crate::video::WakerSlot;
use rune_core::machine::Seq;
use std::collections::VecDeque;
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex};
use std::time::Duration;
#[cfg(not(target_arch = "wasm32"))]
use std::sync::Condvar;
#[cfg(not(target_arch = "wasm32"))]
use std::thread::JoinHandle;

/// Maximum unread [`VoiceEvent`] entries retained before dropping the oldest.
const MAX_EVENTS: usize = 64;

/// Platform (or fake) duplex voice audio unit driven exclusively by the single control worker.
pub(super) trait VoiceDevice: Send {
    fn start(&mut self) -> Result<(), String>;
    fn stop(&mut self);
    fn rebuild(&mut self) -> Result<(), String>;
    fn set_muted(&mut self, muted: bool);
    fn set_echo_cancellation(&mut self, enabled: bool);
    fn dispose(&mut self);
}

/// Factory called on the control worker to construct the backend device.
pub(super) type DeviceFactory =
    Box<dyn FnOnce(ValidatedSpec, Arc<StreamRings>, Signal) -> Box<dyn VoiceDevice> + Send>;

/// Thread-safe handle allowing OS notification listeners (CoreAudio HAL property listeners, iOS
/// `NSNotificationCenter` blocks) and [`FakeVoice`](super::FakeVoice) to wake the control worker.
///
/// Never called from real-time CoreAudio input/render callbacks.
#[derive(Clone)]
pub(super) struct Signal {
    shared: Arc<Shared>,
}

impl Signal {
    #[allow(dead_code)]
    pub(super) fn device_changed(&self) {
        self.shared.push_event(Event::DeviceChanged {
            now: rune_core::time::now(),
        });
    }

    #[allow(dead_code)]
    pub(super) fn interruption_began(&self) {
        self.shared.push_event(Event::InterruptionBegan);
    }

    #[allow(dead_code)]
    pub(super) fn interruption_ended(&self, should_resume: bool) {
        self.shared
            .push_event(Event::InterruptionEnded { should_resume });
    }

    #[allow(dead_code)]
    pub(super) fn media_server_reset(&self) {
        self.shared.push_event(Event::MediaServerReset);
    }

    #[allow(dead_code)]
    pub(super) fn enter_background(&self) {
        self.shared.push_event(Event::EnterBackground);
    }

    #[allow(dead_code)]
    pub(super) fn enter_foreground(&self) {
        self.shared.push_event(Event::EnterForeground);
    }
}

struct ControlState {
    seq: Seq,
    phase: Phase,
    inbox: VecDeque<Event>,
    events: VecDeque<VoiceEvent>,
    generation: u64,
    shutdown: bool,
    #[cfg(target_arch = "wasm32")]
    device: Option<Box<dyn VoiceDevice>>,
}

pub(super) struct Shared {
    pub(super) rings: Arc<StreamRings>,
    settle_delay: Duration,
    state: Mutex<ControlState>,
    #[cfg(not(target_arch = "wasm32"))]
    wake: Condvar,
    waker: WakerSlot,
}

impl Shared {
    pub(super) fn spawn(
        spec: ValidatedSpec,
        rings: Arc<StreamRings>,
        settle_delay: Duration,
        factory: DeviceFactory,
    ) -> Result<WorkerHandle, VoiceError> {
        let waker_slot = WakerSlot::default();
        if let Some(waker) = spec.waker.clone() {
            waker_slot.set(waker);
        }
        let shared = Arc::new(Self {
            rings: Arc::clone(&rings),
            settle_delay,
            state: Mutex::new(ControlState {
                seq: Seq::default(),
                phase: Phase::Stopped,
                inbox: VecDeque::new(),
                events: VecDeque::new(),
                generation: 0,
                shutdown: false,
                #[cfg(target_arch = "wasm32")]
                device: None,
            }),
            #[cfg(not(target_arch = "wasm32"))]
            wake: Condvar::new(),
            waker: waker_slot,
        });

        let signal = Signal {
            shared: Arc::clone(&shared),
        };

        #[cfg_attr(target_arch = "wasm32", allow(unused_mut))]
        let mut device = factory(spec, rings, signal);

        #[cfg(not(target_arch = "wasm32"))]
        {
            let worker_shared = Arc::clone(&shared);
            let thread = std::thread::Builder::new()
                .name("rune-voice".to_owned())
                .spawn(move || {
                    run_loop(&worker_shared, device.as_mut());
                })
                .map_err(|err| {
                    VoiceError::OpenFailed(format!("couldn't spawn voice control thread: {err}"))
                })?;
            Ok(WorkerHandle {
                shared,
                thread: Some(thread),
            })
        }

        #[cfg(target_arch = "wasm32")]
        {
            lock(&shared.state).device = Some(device);
            Ok(WorkerHandle { shared })
        }
    }

    pub(super) fn state(&self) -> VoiceState {
        #[cfg(target_arch = "wasm32")]
        self.pump_inline();
        lock(&self.state).phase.public_state()
    }

    pub(super) fn take_events(&self) -> Vec<VoiceEvent> {
        #[cfg(target_arch = "wasm32")]
        self.pump_inline();
        let mut g = lock(&self.state);
        g.events.drain(..).collect()
    }

    pub(super) fn set_waker(&self, waker: rune_core::Waker) {
        self.waker.set(waker);
    }

    pub(super) fn push_event(&self, event: Event) {
        {
            let mut g = lock(&self.state);
            if g.shutdown && !matches!(event, Event::Shutdown) {
                return;
            }
            if matches!(event, Event::Shutdown) {
                g.shutdown = true;
            }
            g.inbox.push_back(event);
        }
        #[cfg(not(target_arch = "wasm32"))]
        self.wake.notify_all();
        #[cfg(target_arch = "wasm32")]
        self.pump_inline();
    }

    fn record_emitted(&self, event: VoiceEvent) -> u64 {
        let mut g = lock(&self.state);
        if g.events.len() >= MAX_EVENTS {
            let _dropped = g.events.pop_front();
        }
        g.events.push_back(event);
        g.generation = g.generation.wrapping_add(1).max(1);
        g.generation
    }

    fn bump_generation(&self) -> u64 {
        let mut g = lock(&self.state);
        g.generation = g.generation.wrapping_add(1).max(1);
        g.generation
    }

    #[cfg(target_arch = "wasm32")]
    fn pump_inline(&self) {
        let Some(mut dev) = lock(&self.state).device.take() else {
            return;
        };
        loop {
            let next_event = {
                let mut g = lock(&self.state);
                if let Some(ev) = g.inbox.pop_front() {
                    Some(ev)
                } else if let Some((attempt, due)) = g.phase.settle_deadline() {
                    let now = rune_core::time::now();
                    (now >= due).then_some(Event::SettleDue { attempt, now })
                } else {
                    None
                }
            };
            let Some(event) = next_event else {
                break;
            };
            process_event(self, dev.as_mut(), event);
        }
        lock(&self.state).device = Some(dev);
    }
}

/// Owned handle to the control worker. `Drop` triggers `Shutdown` and joins the control thread so
/// audio-unit teardown finishes deterministically before [`Voice`](super::Voice) drops.
pub(super) struct WorkerHandle {
    pub(super) shared: Arc<Shared>,
    #[cfg(not(target_arch = "wasm32"))]
    thread: Option<JoinHandle<()>>,
}

impl Drop for WorkerHandle {
    fn drop(&mut self) {
        self.shared.rings.closed.store(true, Ordering::Release);
        self.shared.push_event(Event::Shutdown);
        #[cfg(not(target_arch = "wasm32"))]
        if let Some(handle) = self.thread.take() {
            let _joined = handle.join().is_ok();
        }
    }
}

#[cfg(not(target_arch = "wasm32"))]
fn run_loop(shared: &Shared, device: &mut dyn VoiceDevice) {
    loop {
        let event = {
            let mut g = lock(&shared.state);
            loop {
                if let Some(ev) = g.inbox.pop_front() {
                    break ev;
                }
                if g.shutdown {
                    return;
                }
                if let Some((attempt, due)) = g.phase.settle_deadline() {
                    let now = rune_core::time::now();
                    if now >= due {
                        break Event::SettleDue { attempt, now };
                    }
                    let wait = due.saturating_duration_since(now);
                    let (waited, _) = shared
                        .wake
                        .wait_timeout(g, wait)
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                    g = waited;
                } else {
                    g = shared
                        .wake
                        .wait(g)
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                }
            }
        };

        let is_shutdown = matches!(event, Event::Shutdown);
        process_event(shared, device, event);
        if is_shutdown {
            return;
        }
    }
}

fn process_event(shared: &Shared, device: &mut dyn VoiceDevice, event: Event) {
    let (effects, state_changed) = {
        let mut g = lock(&shared.state);
        let before = g.phase.public_state();
        let ControlState { seq, phase, .. } = &mut *g;
        let effects = step(seq, phase, event, shared.settle_delay);
        let changed = before != g.phase.public_state();
        (effects, changed)
    };

    let mut notify_gen = if state_changed {
        Some(shared.bump_generation())
    } else {
        None
    };

    for effect in effects {
        match effect {
            Effect::StartDevice => match device.start() {
                Ok(()) => {
                    enqueue_front(shared, Event::StartSucceeded);
                }
                Err(reason) => {
                    enqueue_front(shared, Event::StartFailed { reason });
                }
            },
            Effect::StopDevice => {
                device.stop();
            }
            Effect::RebuildDevice => match device.rebuild() {
                Ok(()) => {
                    enqueue_front(shared, Event::StartSucceeded);
                }
                Err(reason) => {
                    enqueue_front(shared, Event::StartFailed { reason });
                }
            },
            Effect::DisposeDevice => {
                device.dispose();
            }
            Effect::ApplyMute => {
                device.set_muted(shared.rings.muted.load(Ordering::Relaxed));
            }
            Effect::ApplyEchoCancellation => {
                device.set_echo_cancellation(
                    shared.rings.echo_cancellation.load(Ordering::Relaxed),
                );
            }
            Effect::WaitUntil(_) => {
                // Handled directly by `Phase::settle_deadline()` in `run_loop` / `pump_inline`.
            }
            Effect::Emit(voice_event) => {
                notify_gen = Some(shared.record_emitted(voice_event));
            }
        }
    }

    if let Some(generation) = notify_gen {
        // Call waker strictly with no internal locks held.
        shared.waker.tell(generation);
    }
}

fn enqueue_front(shared: &Shared, event: Event) {
    let mut g = lock(&shared.state);
    if !g.shutdown {
        g.inbox.push_front(event);
    }
}
