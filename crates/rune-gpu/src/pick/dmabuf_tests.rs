use std::ffi::OsStr;

use rune_wayland::WEnum;
use rune_wayland::wp::linux_dmabuf::zv1::client::zwp_linux_dmabuf_feedback_v1::{
    Event, TrancheFlags,
};

use super::{MAX_SAMPLING_DEVICES, RawFeedback, State, can_probe};

#[test]
fn dmabuf_probe_skips_when_wayland_socket_is_set() {
    let display = Some(OsStr::new("wayland-1"));
    let empty = Some(OsStr::new(""));
    let socket = Some(OsStr::new("3"));

    assert!(can_probe(display, None));
    assert!(can_probe(display, empty));
    assert!(!can_probe(display, socket));
    assert!(!can_probe(None, None));
    assert!(!can_probe(empty, None));
    assert!(!can_probe(None, socket));
}

#[test]
fn v5_feedback_keeps_main_device_and_ignores_sampling_tranches() {
    let mut state = State::new(5);
    state.apply_event(Event::MainDevice { device: vec![1] });
    state.apply_event(Event::TrancheTargetDevice { device: vec![2] });
    state.apply_event(Event::TrancheFlags { flags: WEnum::Value(TrancheFlags::Sampling) });
    state.apply_event(Event::TrancheDone);
    assert!(state.committed.is_none());
    state.apply_event(Event::Done);

    assert_eq!(
        state.committed,
        Some(RawFeedback { version: 5, main: Some(vec![1]), sampling: Vec::new() })
    );
}

#[test]
fn v6_feedback_collects_sampling_tranches_in_preference_order() {
    let mut state = State::new(6);
    // Scanout-only tranche is ignored.
    state.apply_event(Event::TrancheTargetDevice { device: vec![10] });
    state.apply_event(Event::TrancheFlags { flags: WEnum::Value(TrancheFlags::Scanout) });
    state.apply_event(Event::TrancheDone);
    // Sampling tranche is kept (even when flags arrive before target device).
    state.apply_event(Event::TrancheFlags { flags: WEnum::Value(TrancheFlags::Sampling) });
    state.apply_event(Event::TrancheTargetDevice { device: vec![1] });
    state.apply_event(Event::TrancheDone);
    // Combined Scanout | Sampling tranche is kept.
    state.apply_event(Event::TrancheTargetDevice { device: vec![2] });
    state.apply_event(Event::TrancheFlags {
        flags: WEnum::Value(TrancheFlags::Scanout | TrancheFlags::Sampling),
    });
    state.apply_event(Event::TrancheDone);
    // Duplicate raw dev_t is deduplicated.
    state.apply_event(Event::TrancheTargetDevice { device: vec![1] });
    state.apply_event(Event::TrancheFlags { flags: WEnum::Value(TrancheFlags::Sampling) });
    state.apply_event(Event::TrancheDone);
    // Unknown future flag bit does not mask Sampling.
    state.apply_event(Event::TrancheTargetDevice { device: vec![3] });
    state.apply_event(Event::TrancheFlags { flags: WEnum::Unknown(0x2 | 0x80) });
    state.apply_event(Event::TrancheDone);
    // Incomplete tranche without TrancheDone is dropped on Done.
    state.apply_event(Event::TrancheTargetDevice { device: vec![99] });
    state.apply_event(Event::TrancheFlags { flags: WEnum::Value(TrancheFlags::Sampling) });
    state.apply_event(Event::Done);

    assert_eq!(
        state.committed,
        Some(RawFeedback {
            version: 6,
            main: None,
            sampling: vec![vec![1], vec![2], vec![3]],
        })
    );

    // A partial follow-up batch does not clobber the committed batch until Done arrives.
    state.apply_event(Event::TrancheTargetDevice { device: vec![7] });
    state.apply_event(Event::TrancheFlags { flags: WEnum::Value(TrancheFlags::Sampling) });
    state.apply_event(Event::TrancheDone);
    assert_eq!(state.committed.as_ref().map(|f| f.sampling.len()), Some(3));
    state.apply_event(Event::Done);
    assert_eq!(
        state.committed,
        Some(RawFeedback { version: 6, main: None, sampling: vec![vec![7]] })
    );
}

#[test]
fn v6_feedback_bounds_sampling_device_count() {
    let mut state = State::new(6);
    for i in 0..(MAX_SAMPLING_DEVICES + 5) {
        state.apply_event(Event::TrancheTargetDevice { device: vec![i as u8] });
        state.apply_event(Event::TrancheFlags { flags: WEnum::Value(TrancheFlags::Sampling) });
        state.apply_event(Event::TrancheDone);
    }
    state.apply_event(Event::Done);
    assert_eq!(
        state.committed.as_ref().map(|f| f.sampling.len()),
        Some(MAX_SAMPLING_DEVICES)
    );
}
