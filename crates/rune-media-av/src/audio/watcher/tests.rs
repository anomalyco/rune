use super::{
    AudioDeviceEvent, AudioDeviceWatcher, DeviceSnapshot, PulseWatchAction,
    classify_pulse_subscription_event,
};
use crate::audio::{
    AudioInputDevice, AudioOutputDevice, FakeAudioDevices, FakeAudioDevicesGuard, MAX_EVENTS,
    list_audio_output_devices, swap_headless_audio_for_thread,
};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

struct ScopedFake {
    _fake: FakeAudioDevicesGuard,
    prev_headless: Option<bool>,
}

impl ScopedFake {
    fn install(fake: &FakeAudioDevices) -> Self {
        let prev_headless = swap_headless_audio_for_thread(Some(true));
        let _fake = fake.install();
        Self { _fake, prev_headless }
    }
}

impl Drop for ScopedFake {
    fn drop(&mut self) {
        let _prev = swap_headless_audio_for_thread(self.prev_headless);
    }
}

fn counting_waker() -> (rune_core::Waker, Arc<AtomicUsize>) {
    let count = Arc::new(AtomicUsize::new(0));
    let c = Arc::clone(&count);
    let waker: rune_core::Waker = Arc::new(move || {
        c.fetch_add(1, Ordering::AcqRel);
    });
    (waker, count)
}

#[test]
fn fake_watcher_receives_output_add_remove_and_default_change_events() {
    let fake = FakeAudioDevices::new();
    let _guard = ScopedFake::install(&fake);
    let (waker, wakes) = counting_waker();

    let watcher = AudioDeviceWatcher::open(waker).expect("fake watcher opens");
    assert!(watcher.take_events().is_empty());
    assert_eq!(wakes.load(Ordering::Acquire), 0);

    fake.add_output(AudioOutputDevice::new("spk-1", "Speakers", true, 2, 48_000));
    assert_eq!(
        watcher.take_events(),
        vec![
            AudioDeviceEvent::OutputDevicesChanged,
            AudioDeviceEvent::DefaultOutputChanged(Some("spk-1".to_owned())),
        ]
    );
    assert_eq!(wakes.load(Ordering::Acquire), 1);

    fake.add_output(AudioOutputDevice::new("hp-1", "Headphones", false, 2, 48_000));
    assert_eq!(watcher.take_events(), vec![AudioDeviceEvent::OutputDevicesChanged]);
    assert_eq!(wakes.load(Ordering::Acquire), 2);

    assert!(fake.set_default_output(Some("hp-1")));
    assert_eq!(
        watcher.take_events(),
        vec![AudioDeviceEvent::DefaultOutputChanged(Some("hp-1".to_owned()))]
    );
    assert_eq!(wakes.load(Ordering::Acquire), 3);

    // Setting the same default or an unknown default emits nothing.
    assert!(fake.set_default_output(Some("hp-1")));
    assert!(!fake.set_default_output(Some("missing")));
    assert!(watcher.take_events().is_empty());
    assert_eq!(wakes.load(Ordering::Acquire), 3);

    // Removing the default output emits both removal and default-cleared events.
    assert!(fake.remove_output("hp-1"));
    assert_eq!(
        watcher.take_events(),
        vec![
            AudioDeviceEvent::OutputDevicesChanged,
            AudioDeviceEvent::DefaultOutputChanged(None),
        ]
    );
    assert_eq!(wakes.load(Ordering::Acquire), 4);

    // Removing a missing device emits nothing.
    assert!(!fake.remove_output("hp-1"));
    assert!(watcher.take_events().is_empty());
}

#[test]
fn fake_watcher_receives_input_add_remove_and_default_change_events() {
    let fake = FakeAudioDevices::new();
    let _guard = ScopedFake::install(&fake);
    let (waker, wakes) = counting_waker();

    let watcher = AudioDeviceWatcher::open(waker).expect("fake watcher opens");
    fake.add_input(AudioInputDevice::new("mic-1", "Built-in Mic", true, 1, 48_000));
    assert_eq!(
        watcher.take_events(),
        vec![
            AudioDeviceEvent::InputDevicesChanged,
            AudioDeviceEvent::DefaultInputChanged(Some("mic-1".to_owned())),
        ]
    );
    assert_eq!(wakes.load(Ordering::Acquire), 1);

    fake.add_input(AudioInputDevice::new("mic-2", "USB Mic", false, 2, 48_000));
    assert!(fake.set_default_input(Some("mic-2")));
    assert!(!fake.set_default_input(Some("nope")));
    assert!(fake.remove_input("mic-2"));
    assert_eq!(
        watcher.take_events(),
        vec![
            AudioDeviceEvent::InputDevicesChanged,
            AudioDeviceEvent::DefaultInputChanged(Some("mic-2".to_owned())),
            AudioDeviceEvent::InputDevicesChanged,
            AudioDeviceEvent::DefaultInputChanged(None),
        ]
    );
}

#[test]
fn fake_watcher_drop_stops_notifications_and_prunes_slot() {
    let fake = FakeAudioDevices::new();
    let _guard = ScopedFake::install(&fake);
    let (waker_a, wakes_a) = counting_waker();
    let (waker_b, wakes_b) = counting_waker();

    let watcher_a = AudioDeviceWatcher::open(waker_a).expect("watcher a opens");
    let watcher_b = AudioDeviceWatcher::open(waker_b).expect("watcher b opens");
    assert_eq!(fake.live_watcher_count(), 2);

    fake.emit_event(AudioDeviceEvent::OutputDevicesChanged);
    assert_eq!(wakes_a.load(Ordering::Acquire), 1);
    assert_eq!(wakes_b.load(Ordering::Acquire), 1);
    assert_eq!(watcher_a.take_events(), vec![AudioDeviceEvent::OutputDevicesChanged]);

    drop(watcher_a);
    fake.emit_event(AudioDeviceEvent::DefaultOutputChanged(Some("dac".to_owned())));
    assert_eq!(wakes_a.load(Ordering::Acquire), 1, "dropped watcher must not wake");
    assert_eq!(wakes_b.load(Ordering::Acquire), 2);
    assert_eq!(fake.live_watcher_count(), 1);
    assert_eq!(
        watcher_b.take_events(),
        vec![
            AudioDeviceEvent::OutputDevicesChanged,
            AudioDeviceEvent::DefaultOutputChanged(Some("dac".to_owned())),
        ]
    );

    drop(watcher_b);
    assert_eq!(fake.live_watcher_count(), 0);
}

#[test]
fn fake_watcher_set_waker_wakes_immediately_for_unread_events_and_allows_reentrant_reads() {
    let fake = FakeAudioDevices::new();
    let _guard = ScopedFake::install(&fake);
    let (first_waker, first_wakes) = counting_waker();

    let watcher = AudioDeviceWatcher::open(first_waker).expect("watcher opens");
    fake.emit_event(AudioDeviceEvent::InputDevicesChanged);
    assert_eq!(first_wakes.load(Ordering::Acquire), 1);

    let (second_waker, second_wakes) = counting_waker();
    watcher.set_waker(second_waker);
    assert_eq!(second_wakes.load(Ordering::Acquire), 1);
    assert_eq!(watcher.take_events(), vec![AudioDeviceEvent::InputDevicesChanged]);

    // Replacing waker when queue is empty does not fire immediately.
    let (third_waker, third_wakes) = counting_waker();
    watcher.set_waker(third_waker);
    assert_eq!(third_wakes.load(Ordering::Acquire), 0);

    // Waker can call `list_audio_output_devices` without deadlocking on `FakeAudioDevices`.
    let seen_len = Arc::new(AtomicUsize::new(0));
    let seen_clone = Arc::clone(&seen_len);
    watcher.set_waker(Arc::new(move || {
        seen_clone.store(list_audio_output_devices().len(), Ordering::Release);
    }));
    fake.add_output(AudioOutputDevice::new("spk-1", "Speakers", true, 2, 48_000));
    assert_eq!(seen_len.load(Ordering::Acquire), 1);
}

#[test]
fn fake_watcher_reentrant_drop_from_waker_does_not_deadlock() {
    let fake = FakeAudioDevices::new();
    let _guard = ScopedFake::install(&fake);
    let slot: Arc<Mutex<Option<AudioDeviceWatcher>>> = Arc::new(Mutex::new(None));
    let slot_cb = Arc::clone(&slot);
    let watcher = AudioDeviceWatcher::open(Arc::new(move || {
        let dropped = slot_cb.lock().unwrap().take();
        drop(dropped);
    }))
    .expect("watcher opens");
    *slot.lock().unwrap() = Some(watcher);

    fake.emit_event(AudioDeviceEvent::OutputDevicesChanged);
    assert!(slot.lock().unwrap().is_none());
    assert_eq!(fake.live_watcher_count(), 0);
}

#[test]
fn fake_watcher_set_lists_emit_only_on_change_and_queue_bounds_to_max_events() {
    let fake = FakeAudioDevices::new();
    let _guard = ScopedFake::install(&fake);
    let (waker, wakes) = counting_waker();
    let watcher = AudioDeviceWatcher::open(waker).expect("watcher opens");

    let list = vec![AudioOutputDevice::new("spk-1", "Speakers", true, 2, 48_000)];
    fake.set_outputs(list.clone());
    assert_eq!(wakes.load(Ordering::Acquire), 1);
    assert_eq!(watcher.take_events().len(), 2);

    // Replacing with an identical list emits nothing.
    fake.set_outputs(list);
    assert!(watcher.take_events().is_empty());
    assert_eq!(wakes.load(Ordering::Acquire), 1);

    for idx in 0..(MAX_EVENTS + 5) {
        fake.emit_event(AudioDeviceEvent::DefaultOutputChanged(Some(format!("dev-{idx}"))));
    }
    let drained = watcher.take_events();
    assert_eq!(drained.len(), MAX_EVENTS);
    assert_eq!(
        drained.first(),
        Some(&AudioDeviceEvent::DefaultOutputChanged(Some("dev-5".to_owned())))
    );
    assert_eq!(
        drained.last(),
        Some(&AudioDeviceEvent::DefaultOutputChanged(Some(format!(
            "dev-{}",
            MAX_EVENTS + 4
        ))))
    );
}

#[test]
fn headless_mode_without_fake_opens_silent_watcher() {
    let prev = swap_headless_audio_for_thread(Some(true));
    let (waker, wakes) = counting_waker();
    let watcher = AudioDeviceWatcher::open(waker).expect("headless watcher opens silently");
    assert!(format!("{watcher:?}").contains("Silent"));
    assert!(watcher.take_events().is_empty());
    assert_eq!(wakes.load(Ordering::Acquire), 0);
    drop(watcher);
    let _restored = swap_headless_audio_for_thread(prev);
}

#[test]
fn pulse_subscription_classification_filters_volume_changes() {
    // Sink NEW (0x0000) / REMOVE (0x0020) / CHANGE (0x0010).
    assert_eq!(
        classify_pulse_subscription_event(0x0000),
        Some(PulseWatchAction::OutputDevicesChanged)
    );
    assert_eq!(
        classify_pulse_subscription_event(0x0020),
        Some(PulseWatchAction::OutputDevicesChanged)
    );
    assert_eq!(classify_pulse_subscription_event(0x0010), None);

    // Source NEW (0x0001) / REMOVE (0x0021) / CHANGE (0x0011).
    assert_eq!(
        classify_pulse_subscription_event(0x0001),
        Some(PulseWatchAction::InputDevicesChanged)
    );
    assert_eq!(
        classify_pulse_subscription_event(0x0021),
        Some(PulseWatchAction::InputDevicesChanged)
    );
    assert_eq!(classify_pulse_subscription_event(0x0011), None);

    // Server CHANGE (0x0017) refreshes defaults; unrelated facilities (sink-input 0x0002) ignored.
    assert_eq!(
        classify_pulse_subscription_event(0x0017),
        Some(PulseWatchAction::ServerChanged)
    );
    assert_eq!(classify_pulse_subscription_event(0x0002), None);
    assert_eq!(classify_pulse_subscription_event(0x0025), None);
}

#[test]
fn device_snapshot_ignores_reordering_and_emits_exact_deltas() {
    let mut snap = DeviceSnapshot::new(
        vec!["mic-b".into(), "mic-a".into(), "mic-a".into()],
        vec!["spk-1".into()],
        Some("mic-a".into()),
        Some("spk-1".into()),
    );
    let reordered = DeviceSnapshot::new(
        vec!["mic-a".into(), "mic-b".into()],
        vec!["spk-1".into()],
        Some("mic-a".into()),
        Some("spk-1".into()),
    );
    assert!(snap.update(reordered).is_empty());

    let added_out = DeviceSnapshot::new(
        vec!["mic-a".into(), "mic-b".into()],
        vec!["spk-1".into(), "spk-2".into()],
        Some("mic-a".into()),
        Some("spk-2".into()),
    );
    assert_eq!(
        snap.update(added_out),
        vec![
            AudioDeviceEvent::OutputDevicesChanged,
            AudioDeviceEvent::DefaultOutputChanged(Some("spk-2".into())),
        ]
    );

    assert_eq!(
        snap.update_defaults(Some(Some("mic-b".into())), None),
        vec![AudioDeviceEvent::DefaultInputChanged(Some("mic-b".into()))]
    );
    assert!(snap.update_defaults(Some(Some("mic-b".into())), Some(Some("spk-2".into()))).is_empty());
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn wake_dispatcher_close_does_not_deadlock_while_waker_waits_on_caller_lock() {
    use super::WatcherShared;
    use super::notify::WakeDispatcher;
    use std::sync::{Condvar, PoisonError};
    use std::time::Duration;

    let app_lock = Arc::new(Mutex::new(()));
    let entered = Arc::new((Mutex::new(false), Condvar::new()));
    let wake_count = Arc::new(AtomicUsize::new(0));
    let waker_tid = Arc::new(Mutex::new(None::<std::thread::ThreadId>));

    let shared = Arc::new(WatcherShared::default());
    let app_cb = Arc::clone(&app_lock);
    let entered_cb = Arc::clone(&entered);
    let count_cb = Arc::clone(&wake_count);
    let tid_cb = Arc::clone(&waker_tid);
    shared.set_waker(Arc::new(move || {
        *tid_cb.lock().unwrap() = Some(std::thread::current().id());
        {
            let mut flag = entered_cb.0.lock().unwrap();
            *flag = true;
            entered_cb.1.notify_all();
        }
        let _guard = app_cb.lock().unwrap();
        count_cb.fetch_add(1, Ordering::AcqRel);
    }));

    let dispatcher = WakeDispatcher::spawn(Arc::clone(&shared)).expect("dispatcher spawns");
    let held = app_lock.lock().unwrap();
    dispatcher.notify(1);

    let (flag, _) = entered
        .1
        .wait_timeout_while(entered.0.lock().unwrap(), Duration::from_secs(2), |f| !*f)
        .unwrap_or_else(PoisonError::into_inner);
    assert!(*flag, "notifier thread should enter waker");
    drop(flag);

    let closed_done = Arc::new((Mutex::new(false), Condvar::new()));
    let done_cb = Arc::clone(&closed_done);
    let rejected = dispatcher.close_with(Box::new(move || {
        *done_cb.0.lock().unwrap() = true;
        done_cb.1.notify_all();
    }));
    assert!(rejected.is_none());
    dispatcher.notify(2);
    drop(held);

    let (done, _) = closed_done
        .1
        .wait_timeout_while(closed_done.0.lock().unwrap(), Duration::from_secs(2), |d| !*d)
        .unwrap_or_else(PoisonError::into_inner);
    assert!(*done, "teardown hook should run after in-flight waker returns");
    assert_eq!(wake_count.load(Ordering::Acquire), 1);
    assert_ne!(*waker_tid.lock().unwrap(), Some(std::thread::current().id()));
    drop(dispatcher);
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn wake_dispatcher_reentrant_close_from_waker_does_not_deadlock() {
    use super::WatcherShared;
    use super::notify::WakeDispatcher;
    use std::sync::{Condvar, PoisonError};
    use std::time::Duration;

    let shared = Arc::new(WatcherShared::default());
    let dispatcher = Arc::new(WakeDispatcher::spawn(Arc::clone(&shared)).expect("spawns"));
    let closed_done = Arc::new((Mutex::new(false), Condvar::new()));
    let disp_cb = Arc::clone(&dispatcher);
    let done_cb = Arc::clone(&closed_done);
    shared.set_waker(Arc::new(move || {
        let done_inner = Arc::clone(&done_cb);
        let rejected = disp_cb.close_with(Box::new(move || {
            *done_inner.0.lock().unwrap() = true;
            done_inner.1.notify_all();
        }));
        assert!(rejected.is_none());
    }));

    dispatcher.notify(1);
    let (done, _) = closed_done
        .1
        .wait_timeout_while(closed_done.0.lock().unwrap(), Duration::from_secs(2), |d| !*d)
        .unwrap_or_else(PoisonError::into_inner);
    assert!(*done, "re-entrant close_with teardown hook should complete");
    drop(dispatcher);
}
