use std::sync::Arc;
use std::time::Duration;

use rune_motion::{Spring, Vec2};

use super::{DEFAULT_HISTORY_CAPACITY, FrameId, PropertyUpdate, RetainedLayerId, RetainedLayerSpec};
use crate::{App, AppSpec, Color, Cx, El, Env, IntoPressHandler, Runtime, Tx, WakeKey, el};

const BG: Color = Color {
    r: 0.05,
    g: 0.06,
    b: 0.09,
    a: 1.0,
};
const CARD: Color = Color {
    r: 0.17,
    g: 0.45,
    b: 0.88,
    a: 1.0,
};

fn click_at<S: 'static>(rt: &mut Runtime<S>, x: f32, y: f32) {
    rt.pointer_move(x, y);
    rt.pointer_down(x, y);
    rt.pointer_up(x, y);
    rt.frame(0.0);
}

#[test]
fn present_frame_and_present_secs_for_instant_roundtrip() {
    fn plain_view(_: &(), _: &mut Cx<()>) -> El {
        el().w_full().h_full().fill(BG)
    }

    let epoch = crate::time::now();
    let mut plain = Runtime::new((), plain_view, (320.0, 200.0), Env::new(true, 1.0));
    plain.core_mut().wall_start = Some(epoch);
    plain.frame(0.0);
    assert!(plain.present_frame(FrameId(1)).is_none());
    assert!(plain.present_secs_for_instant(epoch).is_none());

    fn retained_view(threaded: &bool, _: &mut Cx<bool>) -> El {
        let spec = RetainedLayerSpec::new(RetainedLayerId(1)).with_threaded(*threaded);
        el().w_full().h_full().fill(BG).child(
            el().key("card")
                .absolute(20.0, 20.0)
                .size(120.0, 60.0)
                .fill(CARD)
                .retained_layer(spec),
        )
    }

    let mut inline = Runtime::new(false, retained_view, (400.0, 200.0), Env::new(true, 1.0));
    inline.core_mut().wall_start = Some(epoch);
    inline.frame(0.0);
    let f0 = inline.present_latest_frame().unwrap();
    let f1 = inline
        .present_send_property(PropertyUpdate::SetTranslation {
            id: RetainedLayerId(1),
            target: Vec2::new(120.0, 0.0),
            spring: None,
        })
        .unwrap();
    let f2 = inline
        .present_send_property(PropertyUpdate::SetTranslation {
            id: RetainedLayerId(1),
            target: Vec2::new(240.0, 0.0),
            spring: None,
        })
        .unwrap();
    assert!(f0.frame_id < f1.frame_id && f1.frame_id < f2.frame_id);
    assert_eq!(inline.present_latest_frame().unwrap().frame_id, f2.frame_id);
    assert!(Arc::ptr_eq(&inline.present_frame(f0.frame_id).unwrap(), &f0));
    let fetched_f1 = inline.present_frame(f1.frame_id).unwrap();
    assert!(Arc::ptr_eq(&fetched_f1, &f1));
    assert!((fetched_f1.layer(RetainedLayerId(1)).unwrap().translation.x - 120.0).abs() < 1e-4);
    assert!(inline.present_frame(FrameId(u64::MAX)).is_none());

    assert_eq!(inline.present_secs_for_instant(epoch), Some(0.0));
    let later = inline
        .present_secs_for_instant(epoch + Duration::from_millis(125))
        .unwrap();
    assert!((later - 0.125).abs() < 1e-6);
    if let Some(before) = epoch.checked_sub(Duration::from_millis(10)) {
        assert_eq!(inline.present_secs_for_instant(before), Some(0.0));
    }

    // Pushing to DEFAULT_HISTORY_CAPACITY + 1 increments history_evictions by 1 even when every
    // frame is harvested immediately.
    let initial_submitted = inline.present_stats().unwrap().submitted_frames as usize;
    assert_eq!(inline.present_stats().unwrap().history_evictions, 0);
    for step in initial_submitted..=DEFAULT_HISTORY_CAPACITY {
        let f = inline
            .present_send_property(PropertyUpdate::SetTranslation {
                id: RetainedLayerId(1),
                target: Vec2::new(step as f32, 0.0),
                spring: None,
            })
            .unwrap();
        assert!(inline.present_frame(f.frame_id).is_some());
    }
    assert_eq!(inline.present_stats().unwrap().history_evictions, 1);

    #[cfg(not(target_arch = "wasm32"))]
    {
        let mut threaded = Runtime::new(true, retained_view, (400.0, 200.0), Env::new(true, 1.0));
        threaded.core_mut().wall_start = Some(epoch);
        threaded.frame(0.0);
        let t0 = threaded
            .present_send_property(PropertyUpdate::SetTranslation {
                id: RetainedLayerId(1),
                target: Vec2::new(40.0, 0.0),
                spring: None,
            })
            .unwrap();
        let t1 = threaded
            .present_send_property(PropertyUpdate::SetTranslation {
                id: RetainedLayerId(1),
                target: Vec2::new(160.0, 0.0),
                spring: None,
            })
            .unwrap();
        assert!(t0.frame_id < t1.frame_id);
        assert!(Arc::ptr_eq(
            &threaded.present_frame(t0.frame_id).unwrap(),
            &t0
        ));
        assert!(threaded.present_frame(FrameId(u64::MAX)).is_none());
        let t_later = threaded
            .present_secs_for_instant(epoch + Duration::from_millis(75))
            .unwrap();
        assert!((t_later - 0.075).abs() < 1e-6);
        threaded.present_shutdown();
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
enum PendingStall {
    #[default]
    Idle,
    Armed {
        due_s: f64,
    },
}

#[derive(Default)]
struct StallState {
    swapped: bool,
    pending: PendingStall,
    fired_at: Vec<f64>,
    poll_calls: u32,
}

fn stall_button<M>(key: &str, on_click: impl IntoPressHandler<M>) -> El {
    el().key(key)
        .absolute(10.0, 10.0)
        .size(100.0, 32.0)
        .fill(CARD)
        .on_press(on_click)
}

fn stall_view(s: &StallState, _: &mut Cx<StallState>) -> El {
    let target = if s.swapped {
        Vec2::new(240.0, 0.0)
    } else {
        Vec2::ZERO
    };
    let spec = RetainedLayerSpec::new(RetainedLayerId(1))
        .with_translation_spring(target, Spring::new(0.45, 0.08));
    el().w_full()
        .h_full()
        .fill(BG)
        .child(stall_button("btn_stall", |s: &mut StallState, tx: &mut Tx| {
            s.swapped = !s.swapped;
            let due_s = tx.clock() + 0.095;
            s.pending = PendingStall::Armed { due_s };
            tx.wake_at_key(WakeKey::new(1), due_s);
        }))
        .child(
            el().key("card_back")
                .absolute(10.0, 60.0)
                .size(80.0, 48.0)
                .fill(CARD)
                .retained_layer(spec),
        )
}

fn stall_poll(s: &mut StallState, now_s: f64, _tx: &mut Tx) -> bool {
    s.poll_calls += 1;
    if let PendingStall::Armed { due_s } = s.pending
        && now_s >= due_s
    {
        s.pending = PendingStall::Idle;
        s.fired_at.push(now_s);
    }
    false
}

#[test]
fn pending_stall_defers_for_95ms_on_virtual_clock() {
    let spec = AppSpec {
        poll: Some(stall_poll),
        ..AppSpec::new("StallDefer", (400.0, 200.0), StallState::default, stall_view)
    };
    let mut rt = App::new(spec).headless_runtime((400.0, 200.0), Env::new(true, 1.0));
    rt.frame(0.0);
    rt.frame(0.020);
    assert!(rt.state.fired_at.is_empty());

    let commits_before = rt.present_view_commits();
    click_at(&mut rt, 60.0, 26.0);
    assert!(rt.state.swapped);
    assert!(rt.present_view_commits() > commits_before);
    assert!(rt.state.fired_at.is_empty());
    assert!(matches!(
        rt.state.pending,
        PendingStall::Armed { due_s } if (due_s - 0.115).abs() < 1e-9
    ));

    // Animated frames before 95 ms (0.020 + 0.095 = 0.115) run poll without firing early.
    for _ in 0..5 {
        rt.frame(0.016);
    }
    rt.frame(0.010);
    assert!(rt.state.poll_calls >= 6);
    assert!(rt.state.fired_at.is_empty());
    assert!(matches!(rt.state.pending, PendingStall::Armed { .. }));

    // Crossing the 95 ms deadline fires once, resets to Idle, and triggers no view rebuild.
    let commits_before_fire = rt.present_view_commits();
    rt.frame(0.010);
    assert_eq!(rt.state.fired_at.len(), 1);
    assert!(rt.state.fired_at[0] >= 0.115 - 1e-9 && rt.state.fired_at[0] <= 0.120 + 1e-9);
    assert_eq!(rt.state.pending, PendingStall::Idle);
    assert_eq!(rt.present_view_commits(), commits_before_fire);

    // Subsequent frames never re-fire.
    rt.frame(0.016);
    assert_eq!(rt.state.fired_at.len(), 1);
}
