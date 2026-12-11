use std::sync::atomic::{AtomicU64, Ordering};

use crate::gpu_timer::{
    CompletedTimestamps, FrameDrawCounters, FrameDrawStats, GPU_TIMER_SLOTS, GpuTimestampSample,
    SlotEffect, SlotEvent, SlotPhase, advance_generation, pack_signal, read_signal, step_slot,
    ticks_to_gpu_us,
};

#[test]
fn slot_state_machine_non_metal_and_metal_deferred_lifecycle() {
    let mut phase = SlotPhase::default();
    assert_eq!(phase, SlotPhase::Idle);

    // Invalid events in Idle are no-ops.
    assert_eq!(
        step_slot(
            &mut phase,
            SlotEvent::Submitted {
                defer_resolve: false
            }
        ),
        None
    );
    assert_eq!(step_slot(&mut phase, SlotEvent::GpuWorkDone), None);
    assert_eq!(step_slot(&mut phase, SlotEvent::MapReady), None);
    assert_eq!(step_slot(&mut phase, SlotEvent::MapFailed), None);
    assert_eq!(step_slot(&mut phase, SlotEvent::AbortEncode), None);
    assert_eq!(phase, SlotPhase::Idle);

    // 1. Non-Metal cycle: Idle -> Recorded -> Mapping -> Idle.
    assert_eq!(
        step_slot(&mut phase, SlotEvent::Encode { frame_seq: 42 }),
        None
    );
    assert_eq!(phase, SlotPhase::Recorded { frame_seq: 42 });
    assert_eq!(
        step_slot(
            &mut phase,
            SlotEvent::Submitted {
                defer_resolve: false
            }
        ),
        Some(SlotEffect::RequestMap)
    );
    assert_eq!(phase, SlotPhase::Mapping { frame_seq: 42 });
    assert_eq!(
        step_slot(&mut phase, SlotEvent::MapReady),
        Some(SlotEffect::ReadAndUnmap { frame_seq: 42 })
    );
    assert_eq!(phase, SlotPhase::Idle);

    // 2. Metal deferred-resolve cycle: Idle -> Recorded -> AwaitingGpu -> Mapping -> Idle.
    assert_eq!(
        step_slot(&mut phase, SlotEvent::Encode { frame_seq: 77 }),
        None
    );
    assert_eq!(
        step_slot(
            &mut phase,
            SlotEvent::Submitted {
                defer_resolve: true
            }
        ),
        Some(SlotEffect::AwaitGpuDone)
    );
    assert_eq!(phase, SlotPhase::AwaitingGpu { frame_seq: 77 });
    // MapReady before GpuWorkDone is ignored.
    assert_eq!(step_slot(&mut phase, SlotEvent::MapReady), None);
    assert_eq!(phase, SlotPhase::AwaitingGpu { frame_seq: 77 });
    assert_eq!(
        step_slot(&mut phase, SlotEvent::GpuWorkDone),
        Some(SlotEffect::ResolveAndMap)
    );
    assert_eq!(phase, SlotPhase::Mapping { frame_seq: 77 });
    assert_eq!(
        step_slot(&mut phase, SlotEvent::MapReady),
        Some(SlotEffect::ReadAndUnmap { frame_seq: 77 })
    );
    assert_eq!(phase, SlotPhase::Idle);

    // 3. AbortEncode returns Recorded -> Idle without issuing map_async.
    assert_eq!(
        step_slot(&mut phase, SlotEvent::Encode { frame_seq: 7 }),
        None
    );
    assert_eq!(step_slot(&mut phase, SlotEvent::AbortEncode), None);
    assert_eq!(phase, SlotPhase::Idle);

    // 4. MapFailed returns Mapping -> Idle with RecoverStaging effect.
    assert_eq!(
        step_slot(&mut phase, SlotEvent::Encode { frame_seq: 8 }),
        None
    );
    assert_eq!(
        step_slot(
            &mut phase,
            SlotEvent::Submitted {
                defer_resolve: false
            }
        ),
        Some(SlotEffect::RequestMap)
    );
    assert_eq!(
        step_slot(&mut phase, SlotEvent::MapFailed),
        Some(SlotEffect::RecoverStaging)
    );
    assert_eq!(phase, SlotPhase::Idle);

    // 5. Reset while Mapping returns RecoverStaging; Reset while AwaitingGpu or Recorded returns None.
    assert_eq!(
        step_slot(&mut phase, SlotEvent::Encode { frame_seq: 9 }),
        None
    );
    assert_eq!(
        step_slot(
            &mut phase,
            SlotEvent::Submitted {
                defer_resolve: true
            }
        ),
        Some(SlotEffect::AwaitGpuDone)
    );
    assert_eq!(step_slot(&mut phase, SlotEvent::Reset), None);
    assert_eq!(phase, SlotPhase::Idle);

    assert_eq!(
        step_slot(&mut phase, SlotEvent::Encode { frame_seq: 10 }),
        None
    );
    assert_eq!(
        step_slot(
            &mut phase,
            SlotEvent::Submitted {
                defer_resolve: false
            }
        ),
        Some(SlotEffect::RequestMap)
    );
    assert_eq!(
        step_slot(&mut phase, SlotEvent::Reset),
        Some(SlotEffect::RecoverStaging)
    );
    assert_eq!(phase, SlotPhase::Idle);
}

#[test]
fn generation_stamped_signals_isolate_stale_callbacks_from_reused_slots() {
    let signal = AtomicU64::new(0);
    let mut generation = 0u64;
    let gen1 = advance_generation(&mut generation);
    let gen2 = advance_generation(&mut generation);
    assert_eq!((gen1, gen2), (1, 2));

    // Stale callback from gen1 arrives AFTER slot advanced to gen2 -> ignored by read_signal(gen2).
    signal.fetch_max(pack_signal(gen1, 2), Ordering::AcqRel);
    assert_eq!(read_signal(&signal, gen2), 0);

    // Current gen2 callback completes -> visible to read_signal(gen2).
    signal.fetch_max(pack_signal(gen2, 2), Ordering::AcqRel);
    assert_eq!(read_signal(&signal, gen2), 2);

    // Another late gen1 error callback arrives AFTER gen2 completed -> fetch_max cannot overwrite gen2!
    signal.fetch_max(pack_signal(gen1, 3), Ordering::AcqRel);
    assert_eq!(read_signal(&signal, gen2), 2);
}

#[test]
fn slot_ring_handles_pipelined_frames_without_stalling() {
    let mut slots = [SlotPhase::Idle; GPU_TIMER_SLOTS];
    let mut next = 0usize;

    for seq in 100..(100 + GPU_TIMER_SLOTS as u64) {
        let idx = (0..GPU_TIMER_SLOTS)
            .map(|o| (next + o) % GPU_TIMER_SLOTS)
            .find(|&i| slots[i] == SlotPhase::Idle)
            .expect("idle slot");
        assert_eq!(
            step_slot(&mut slots[idx], SlotEvent::Encode { frame_seq: seq }),
            None
        );
        assert_eq!(
            step_slot(
                &mut slots[idx],
                SlotEvent::Submitted {
                    defer_resolve: false
                }
            ),
            Some(SlotEffect::RequestMap)
        );
        next = (idx + 1) % GPU_TIMER_SLOTS;
    }

    assert!(slots.iter().all(|s| matches!(s, SlotPhase::Mapping { .. })));

    assert_eq!(
        step_slot(&mut slots[0], SlotEvent::MapReady),
        Some(SlotEffect::ReadAndUnmap { frame_seq: 100 })
    );
    assert_eq!(slots[0], SlotPhase::Idle);
    assert_eq!(
        step_slot(&mut slots[0], SlotEvent::Encode { frame_seq: 200 }),
        None
    );
    assert_eq!(slots[0], SlotPhase::Recorded { frame_seq: 200 });
}

#[test]
fn ticks_to_gpu_us_converts_periods_rounds_saturates_and_rejects_invalid() {
    assert_eq!(ticks_to_gpu_us(10_000, 1_510_000, 1.0), Some(1_500));
    assert_eq!(ticks_to_gpu_us(100, 1_600, 1.0), Some(2));
    assert_eq!(ticks_to_gpu_us(100, 1_599, 1.0), Some(1));
    assert_eq!(ticks_to_gpu_us(1_000, 13_000, 83.333), Some(1_000));
    assert_eq!(ticks_to_gpu_us(50, 250_050, 10.0), Some(2_500));
    assert_eq!(ticks_to_gpu_us(42, 42, 1.0), Some(0));
    assert_eq!(ticks_to_gpu_us(0, u64::MAX, 1_000.0), Some(u32::MAX));

    assert_eq!(ticks_to_gpu_us(0, 0, 1.0), None);
    assert_eq!(ticks_to_gpu_us(500, 400, 1.0), None);
    assert_eq!(ticks_to_gpu_us(10, 1_000, 0.0), None);
    assert_eq!(ticks_to_gpu_us(10, 1_000, -1.0), None);
    assert_eq!(ticks_to_gpu_us(10, 1_000, f32::NAN), None);
    assert_eq!(ticks_to_gpu_us(10, 1_000, f32::INFINITY), None);
}

#[test]
fn frame_draw_counters_accumulate_saturate_and_reset() {
    let counters = FrameDrawCounters::new();
    assert_eq!(counters.take(), FrameDrawStats::default());

    counters.add_pass();
    counters.add_passes(2);
    counters.add_draws(7);
    counters.add_draws(5);
    assert_eq!(
        counters.take(),
        FrameDrawStats {
            draw_calls: 12,
            render_passes: 3,
        }
    );
    assert_eq!(counters.take(), FrameDrawStats::default());

    counters.add_draws(100_000);
    counters.add_passes(500);
    assert_eq!(
        counters.take(),
        FrameDrawStats {
            draw_calls: u16::MAX,
            render_passes: u8::MAX,
        }
    );

    let empty = CompletedTimestamps::default();
    assert!(empty.is_empty());
    assert_eq!(empty.len(), 0);
    let _sample = GpuTimestampSample {
        frame_seq: 1,
        gpu_us: 10,
    };
}
