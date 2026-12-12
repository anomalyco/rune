use super::web_lanes::{
    FG_BURST_LIMIT, FOREGROUND_RESERVE, FiberKind, IdleFibers, Lane, LaneQueues, SHARED_RUNNERS,
    StepItem,
};

#[test]
fn jspi_pool_partitions_16_fibers_into_12_shared_and_4_foreground_reserve() {
    assert_eq!(SHARED_RUNNERS, 12);
    assert_eq!(FOREGROUND_RESERVE, 4);
    assert_eq!(SHARED_RUNNERS + FOREGROUND_RESERVE, 16);
    assert_eq!(FG_BURST_LIMIT, 8);
}

#[test]
fn twelve_blocked_background_tasks_never_starve_four_foreground_reserve_slots() {
    let mut fibers = IdleFibers::<usize>::default();
    let mut lanes = LaneQueues::<&'static str, &'static str>::default();

    for id in 0..SHARED_RUNNERS {
        fibers.park(FiberKind::Shared, id);
    }
    for id in 0..FOREGROUND_RESERVE {
        fibers.park(FiberKind::Foreground, 100 + id);
    }
    assert_eq!(fibers.idle_counts(), (12, 4));

    // Saturate all 12 shared fibers with blocked background tasks, plus 4 extra queued behind them.
    let mut woken_bg = Vec::new();
    for _ in 0..(SHARED_RUNNERS + 4) {
        lanes.push_background("bg");
        if let Some(fiber_id) = fibers.pop_for(Lane::Background) {
            woken_bg.push(fiber_id);
        }
    }
    assert_eq!(
        woken_bg.len(),
        SHARED_RUNNERS,
        "only the 12 shared fibers may wake for background work"
    );
    assert!(
        woken_bg.iter().all(|&id| id < SHARED_RUNNERS),
        "background wakes must never pop a foreground-reserve fiber"
    );
    assert_eq!(
        fibers.idle_counts(),
        (0, FOREGROUND_RESERVE),
        "all 4 foreground-reserve fibers must remain free while 12 shared fibers are saturated"
    );

    // Each of the 12 shared fibers dequeues its background task, leaving 4 background tasks queued.
    for _ in 0..SHARED_RUNNERS {
        assert_eq!(lanes.pop_for_fiber(FiberKind::Shared), StepItem::Work("bg"));
    }
    assert_eq!(lanes.background.len(), 4);

    // Foreground drain and work arrive while all 12 shared fibers are still blocked:
    // all 4 foreground-reserve fibers wake cleanly and never touch the queued background tasks.
    lanes.register_drain("ch-fg");
    lanes.push_foreground("fg-1");
    lanes.push_foreground("fg-2");
    lanes.push_foreground("fg-3");

    let mut woken_fg = Vec::new();
    for _ in 0..FOREGROUND_RESERVE {
        let fiber_id = fibers
            .pop_for(Lane::Foreground)
            .expect("foreground reserve fiber must wake while all 12 shared fibers are busy");
        woken_fg.push(fiber_id);
    }
    assert_eq!(woken_fg.len(), FOREGROUND_RESERVE);
    assert!(woken_fg.iter().all(|&id| id >= 100));
    assert_eq!(fibers.idle_counts(), (0, 0));

    // Foreground fibers dequeue claimable drains first, then foreground work in FIFO order, and
    // stop once foreground work is empty even though 4 background tasks are still waiting.
    assert_eq!(
        lanes.pop_for_fiber(FiberKind::Foreground),
        StepItem::Drain(0, "ch-fg")
    );
    assert_eq!(lanes.finish_drain(0, "ch-fg", false), (false, None));
    assert_eq!(
        lanes.pop_for_fiber(FiberKind::Foreground),
        StepItem::Work("fg-1")
    );
    assert_eq!(
        lanes.pop_for_fiber(FiberKind::Foreground),
        StepItem::Work("fg-2")
    );
    assert_eq!(
        lanes.pop_for_fiber(FiberKind::Foreground),
        StepItem::Work("fg-3")
    );
    assert_eq!(
        lanes.pop_for_fiber(FiberKind::Foreground),
        StepItem::Empty,
        "foreground-reserve fibers must never dequeue background tasks"
    );
    assert_eq!(lanes.background.len(), 4);

    // Once a shared fiber finishes and returns, it drains the remaining background tasks.
    for _ in 0..4 {
        assert_eq!(lanes.pop_for_fiber(FiberKind::Shared), StepItem::Work("bg"));
    }
    assert_eq!(lanes.pop_for_fiber(FiberKind::Shared), StepItem::Empty);
}

#[test]
fn suspended_channel_never_strands_sibling_channels_and_requeues_if_pumped_in_flight() {
    let mut fibers = IdleFibers::<usize>::default();
    let mut lanes = LaneQueues::<&'static str, &'static str>::default();

    for id in 0..4 {
        fibers.park(FiberKind::Shared, id);
    }
    lanes.register_drain("ch-a");
    lanes.register_drain("ch-b");

    // Pump reports 2 claimable channels -> wakes 2 idle fibers so both channels run concurrently.
    let claimable = lanes.mark_all_drains_pending();
    assert_eq!(claimable, 2);
    let woken: Vec<_> = (0..claimable)
        .filter_map(|_| fibers.pop_for(Lane::Foreground))
        .collect();
    assert_eq!(woken.len(), 2);

    // Fiber 1 claims Channel A and suspends in flight (handler has not called finish_drain yet).
    let StepItem::Drain(idx_a, ch_a) = lanes.pop_for_fiber(FiberKind::Shared) else {
        panic!("expected Fiber 1 to claim ch-a");
    };
    assert_eq!(ch_a, "ch-a");

    // Fiber 2 immediately claims Channel B while Channel A is still suspended!
    let StepItem::Drain(idx_b, ch_b) = lanes.pop_for_fiber(FiberKind::Shared) else {
        panic!("expected Fiber 2 to claim ch-b while ch-a is in flight");
    };
    assert_eq!(ch_b, "ch-b");

    // While Channel A is still suspended, Channel B completes cleanly.
    assert_eq!(lanes.finish_drain(idx_b, ch_b, false), (false, None));

    // A new message/pump arrives while Channel A is still in flight: Channel B becomes
    // immediately claimable (count == 1), and Channel A latches pending = true for when it returns.
    assert_eq!(lanes.mark_all_drains_pending(), 1);
    let StepItem::Drain(idx_b2, ch_b2) = lanes.pop_for_fiber(FiberKind::Foreground) else {
        panic!("expected ch-b to be claimable again while ch-a is still suspended");
    };
    assert_eq!((idx_b2, ch_b2), (idx_b, "ch-b"));
    assert_eq!(lanes.finish_drain(idx_b2, ch_b2, false), (false, None));

    // Channel A now resumes and finishes: finish_drain reports requeue = true because a pump
    // arrived while it was suspended, and it becomes immediately claimable again.
    assert_eq!(
        lanes.finish_drain(idx_a, ch_a, false),
        (true, None),
        "channel pumped while in flight must report requeue = true on finish"
    );
    assert!(lanes.has_claimable_drain());
    assert_eq!(
        lanes.pop_for_fiber(FiberKind::Shared),
        StepItem::Drain(idx_a, "ch-a")
    );
    // Marking Channel A done returns the retired handler so the caller drops it outside QUEUE.
    assert_eq!(
        lanes.finish_drain(idx_a, "ch-a", true),
        (false, Some("ch-a"))
    );
    assert!(!lanes.has_claimable_drain());
}

#[test]
fn continuous_foreground_bursts_guarantee_bounded_background_progress_on_shared_and_timer_slices() {
    let mut lanes = LaneQueues::<&'static str, &'static str>::default();
    for _ in 0..20 {
        lanes.push_foreground("fg");
    }
    lanes.push_background("bg-1");
    lanes.push_background("bg-2");

    // Shared fibers dispatch FG_BURST_LIMIT (8) consecutive foreground tasks, then admit 1
    // background task and reset the streak.
    let mut shared_seq = Vec::new();
    for _ in 0..(FG_BURST_LIMIT * 2 + 2) {
        let StepItem::Work(item) = lanes.pop_for_fiber(FiberKind::Shared) else {
            panic!("expected work item");
        };
        shared_seq.push(item);
    }
    assert_eq!(shared_seq[FG_BURST_LIMIT], "bg-1");
    assert_eq!(shared_seq[FG_BURST_LIMIT * 2 + 1], "bg-2");
    assert!(shared_seq[..FG_BURST_LIMIT].iter().all(|&x| x == "fg"));
    assert!(
        shared_seq[(FG_BURST_LIMIT + 1)..(FG_BURST_LIMIT * 2 + 1)]
            .iter()
            .all(|&x| x == "fg")
    );

    // Foreground-reserve fibers NEVER dequeue background work even if the shared streak is at limit.
    let mut reserve_lanes = LaneQueues::<&'static str, &'static str>::default();
    for _ in 0..FG_BURST_LIMIT {
        reserve_lanes.push_foreground("fg");
    }
    reserve_lanes.push_background("bg-only");
    for _ in 0..FG_BURST_LIMIT {
        assert_eq!(
            reserve_lanes.pop_for_fiber(FiberKind::Shared),
            StepItem::Work("fg")
        );
    }
    assert_eq!(
        reserve_lanes.pop_for_fiber(FiberKind::Foreground),
        StepItem::Empty,
        "foreground-reserve fibers must never run background tasks even at FG_BURST_LIMIT"
    );
    assert_eq!(
        reserve_lanes.pop_for_fiber(FiberKind::Shared),
        StepItem::Work("bg-only")
    );

    // Non-JSPI timer-slice fallback enforces the exact same FG_BURST_LIMIT fairness.
    let mut slice_lanes = LaneQueues::<&'static str, &'static str>::default();
    for _ in 0..(FG_BURST_LIMIT + 2) {
        slice_lanes.push_foreground("fg");
    }
    slice_lanes.push_background("bg-slice");
    let mut slice_seq = Vec::new();
    while let Some(item) = slice_lanes.pop_timer_slice() {
        slice_seq.push(item);
    }
    assert_eq!(slice_seq[FG_BURST_LIMIT], "bg-slice");
    assert_eq!(slice_lanes.next_pending_lane(), None);
}

#[test]
fn foreground_wake_prefers_shared_fibers_before_touching_reserve() {
    let mut fibers = IdleFibers::<&'static str>::default();
    fibers.park(FiberKind::Shared, "shared-0");
    fibers.park(FiberKind::Foreground, "fg-0");

    assert_eq!(fibers.pop_for(Lane::Foreground), Some("shared-0"));
    assert_eq!(fibers.idle_counts(), (0, 1));
    assert_eq!(fibers.pop_for(Lane::Background), None);
    assert_eq!(fibers.pop_for(Lane::Foreground), Some("fg-0"));
    assert_eq!(fibers.idle_counts(), (0, 0));
}

#[test]
fn shared_fiber_and_non_jspi_timer_slice_prioritize_drains_then_foreground_then_background() {
    let mut lanes = LaneQueues::<&'static str, &'static str>::default();
    lanes.push_background("bg-1");
    lanes.push_foreground("fg-1");
    lanes.register_drain("ch-1");

    // Shared fiber order: claimable drain -> foreground -> background.
    assert_eq!(
        lanes.pop_for_fiber(FiberKind::Shared),
        StepItem::Drain(0, "ch-1")
    );
    assert_eq!(lanes.finish_drain(0, "ch-1", false), (false, None));
    assert_eq!(
        lanes.pop_for_fiber(FiberKind::Shared),
        StepItem::Work("fg-1")
    );
    assert_eq!(
        lanes.pop_for_fiber(FiberKind::Shared),
        StepItem::Work("bg-1")
    );
    assert_eq!(lanes.pop_for_fiber(FiberKind::Shared), StepItem::Empty);

    // Non-JSPI timer-slice fallback order: foreground before background, with accurate pending lane.
    lanes.push_background("bg-slice");
    assert_eq!(lanes.next_pending_lane(), Some(Lane::Background));
    lanes.push_foreground("fg-slice");
    assert_eq!(lanes.next_pending_lane(), Some(Lane::Foreground));
    assert_eq!(lanes.pop_timer_slice(), Some("fg-slice"));
    assert_eq!(lanes.next_pending_lane(), Some(Lane::Background));
    assert_eq!(lanes.pop_timer_slice(), Some("bg-slice"));
    assert_eq!(lanes.next_pending_lane(), None);
    assert_eq!(lanes.pop_timer_slice(), None);
}

#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
#[test]
fn queue_send_delivers_fifo_across_idle_wakes_clones_and_disconnects_on_break() {
    use std::ops::ControlFlow;
    use std::sync::mpsc;
    use std::time::Duration;

    let (done_tx, done_rx) = mpsc::channel();
    let q = super::queue("queue-order-test", move |msg: u32| {
        done_tx.send(msg).ok();
        if msg == 99 {
            ControlFlow::Break(())
        } else {
            ControlFlow::Continue(())
        }
    });
    let q_clone = q.clone();

    // First burst: strict FIFO order across original and cloned senders.
    q.send(1).expect("send 1");
    q_clone.send(2).expect("send 2");
    q.send(3).expect("send 3");
    let first_batch = [
        done_rx
            .recv_timeout(Duration::from_secs(5))
            .expect("recv 1"),
        done_rx
            .recv_timeout(Duration::from_secs(5))
            .expect("recv 2"),
        done_rx
            .recv_timeout(Duration::from_secs(5))
            .expect("recv 3"),
    ];
    assert_eq!(first_batch, [1, 2, 3]);

    // Second burst after the queue drained idle: wakes immediately and preserves FIFO order.
    q_clone.send(4).expect("send 4");
    q.send(99).expect("send break sentinel");
    assert_eq!(
        done_rx
            .recv_timeout(Duration::from_secs(5))
            .expect("recv 4"),
        4
    );
    assert_eq!(
        done_rx
            .recv_timeout(Duration::from_secs(5))
            .expect("recv 99"),
        99
    );

    // Wait until the handler finishes returning Break(()) and drops its inbox handler.
    let deadline = crate::time::now() + Duration::from_secs(5);
    loop {
        match q.send(100) {
            Err(err) => {
                assert_eq!(err.0, 100);
                break;
            }
            Ok(()) if crate::time::now() < deadline => {
                std::thread::sleep(Duration::from_millis(2));
            }
            Ok(()) => panic!("queue never disconnected after ControlFlow::Break"),
        }
    }
}

#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
#[test]
fn spawn_background_runs_work_on_native_pool() {
    use std::sync::mpsc;
    use std::time::Duration;

    let (tx, rx) = mpsc::channel();
    super::super::spawn_background("bg-test", move || {
        tx.send(42u32).ok();
    })
    .expect("spawn_background");
    assert_eq!(
        rx.recv_timeout(Duration::from_secs(5))
            .expect("background result"),
        42
    );
}
