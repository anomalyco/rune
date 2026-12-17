use std::sync::atomic::{AtomicU64, Ordering};

use crate::gpu_timer::{
    BenchmarkTimestampError, CompletedTimestamps, FrameDrawCounters, FrameDrawStats,
    GPU_TIMER_SLOTS, GpuTimestampSample, SlotEffect, SlotEvent, SlotPhase, advance_generation,
    pack_signal, read_signal, step_slot, strict_ticks_to_gpu_ms, summarize_strict_gpu_series_ms,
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

#[test]
fn strict_ticks_to_gpu_ms_accepts_ordered_pairs_including_near_u64_max() {
    let ms = strict_ticks_to_gpu_ms(1_000, 1_501_000, 1.0).expect("1.5 ms at 1 ns/tick");
    assert!((ms - 1.5).abs() < 1e-12, "got {ms}");

    // Apple Silicon ~83.333 ns/tick period (12 MHz / 24 MHz-derived counter ticks).
    let apple_ms =
        strict_ticks_to_gpu_ms(1_000, 13_000, 83.333_336).expect("1.0 ms at ~83.333 ns/tick");
    assert!((apple_ms - 1.0).abs() < 1e-6, "got {apple_ms}");

    let scaled = strict_ticks_to_gpu_ms(50, 250_050, 10.0).expect("2.5 ms at 10 ns/tick");
    assert!((scaled - 2.5).abs() < 1e-12, "got {scaled}");

    // Ordered pair near u64::MAX must preserve exact delta without f64 cancellation.
    let near_max = strict_ticks_to_gpu_ms(u64::MAX - 2_000_000, u64::MAX - 1_000_000, 1.0)
        .expect("1.0 ms near u64::MAX");
    assert!((near_max - 1.0).abs() < 1e-12, "got {near_max}");

    let min_step_near_max =
        strict_ticks_to_gpu_ms(u64::MAX - 2, u64::MAX - 1, 1.0).expect("1 tick near u64::MAX");
    assert!((min_step_near_max - 1e-6).abs() < 1e-18, "got {min_step_near_max}");

    let wide = strict_ticks_to_gpu_ms(1, u64::MAX - 1, 1.0).expect("wide span below u64::MAX");
    assert!(wide.is_finite() && wide > 0.0, "got {wide}");
}

#[test]
fn strict_ticks_to_gpu_ms_rejects_reversed_equal_zero_sentinel_and_invalid_periods() {
    // Exact reversed Apple Silicon Metal timestamp pair reported in #7196.
    let reversed_begin = 396_378_170_741_583;
    let reversed_end = 396_378_170_315_583;
    let err = strict_ticks_to_gpu_ms(reversed_begin, reversed_end, 1.0)
        .expect_err("reversed pair must fail");
    assert_eq!(
        err,
        BenchmarkTimestampError::Reversed {
            begin: reversed_begin,
            end: reversed_end,
        }
    );
    assert!(err.to_string().contains("reversed"));

    // Equal timestamps fail strictly for benchmarks while ticks_to_gpu_us stays unchanged.
    assert_eq!(
        strict_ticks_to_gpu_ms(42, 42, 1.0),
        Err(BenchmarkTimestampError::Equal { ticks: 42 })
    );
    assert_eq!(ticks_to_gpu_us(42, 42, 1.0), Some(0));

    // Zero ticks indicate unwritten slots.
    assert_eq!(
        strict_ticks_to_gpu_ms(0, 0, 1.0),
        Err(BenchmarkTimestampError::Unwritten { begin: 0, end: 0 })
    );
    assert_eq!(
        strict_ticks_to_gpu_ms(0, 500, 1.0),
        Err(BenchmarkTimestampError::Unwritten { begin: 0, end: 500 })
    );
    assert_eq!(
        strict_ticks_to_gpu_ms(500, 0, 1.0),
        Err(BenchmarkTimestampError::Unwritten { begin: 500, end: 0 })
    );

    // u64::MAX indicates driver/Metal counter error sentinel.
    assert_eq!(
        strict_ticks_to_gpu_ms(u64::MAX, 100, 1.0),
        Err(BenchmarkTimestampError::ErrorSentinel {
            begin: u64::MAX,
            end: 100,
        })
    );
    assert_eq!(
        strict_ticks_to_gpu_ms(100, u64::MAX, 1.0),
        Err(BenchmarkTimestampError::ErrorSentinel {
            begin: 100,
            end: u64::MAX,
        })
    );
    assert_eq!(
        strict_ticks_to_gpu_ms(u64::MAX, u64::MAX, 1.0),
        Err(BenchmarkTimestampError::ErrorSentinel {
            begin: u64::MAX,
            end: u64::MAX,
        })
    );

    // Invalid timestamp periods.
    assert_eq!(
        strict_ticks_to_gpu_ms(10, 1_000, 0.0),
        Err(BenchmarkTimestampError::InvalidPeriod { period_ns: 0.0 })
    );
    assert_eq!(
        strict_ticks_to_gpu_ms(10, 1_000, -1.0),
        Err(BenchmarkTimestampError::InvalidPeriod { period_ns: -1.0 })
    );
    assert_eq!(
        strict_ticks_to_gpu_ms(10, 1_000, f32::INFINITY),
        Err(BenchmarkTimestampError::InvalidPeriod {
            period_ns: f32::INFINITY,
        })
    );
    assert_eq!(
        strict_ticks_to_gpu_ms(10, 1_000, f32::NEG_INFINITY),
        Err(BenchmarkTimestampError::InvalidPeriod {
            period_ns: f32::NEG_INFINITY,
        })
    );
    assert!(matches!(
        strict_ticks_to_gpu_ms(10, 1_000, f32::NAN),
        Err(BenchmarkTimestampError::InvalidPeriod { period_ns }) if period_ns.is_nan()
    ));
}

#[test]
fn summarize_strict_gpu_series_ms_fails_closed_on_single_bad_sample_and_computes_exact_quantiles() {
    let mut scratch = vec![999.0];

    // Empty series fails closed.
    assert_eq!(
        summarize_strict_gpu_series_ms(&[], 1.0, &mut scratch),
        Err((0, BenchmarkTimestampError::Unwritten { begin: 0, end: 0 }))
    );

    // Invalid period fails closed.
    assert_eq!(
        summarize_strict_gpu_series_ms(&[[10, 20]], 0.0, &mut scratch),
        Err((0, BenchmarkTimestampError::InvalidPeriod { period_ns: 0.0 }))
    );

    // Unsorted 10-sample series (1.0 ms ..= 10.0 ms at 1 ns/tick):
    // sorted[len / 2] = sorted[5] = 6.0 ms, sorted[len * 9 / 10] = sorted[9] = 10.0 ms.
    let unsorted_ms = [7u64, 2, 10, 4, 1, 9, 3, 8, 5, 6];
    let pairs: Vec<[u64; 2]> = unsorted_ms
        .iter()
        .enumerate()
        .map(|(i, &ms)| {
            let begin = 10_000 + (i as u64) * 100_000;
            [begin, begin + ms * 1_000_000]
        })
        .collect();
    scratch.push(1234.5);
    let (median, p90) =
        summarize_strict_gpu_series_ms(&pairs, 1.0, &mut scratch).expect("valid series");
    assert!((median - 6.0).abs() < 1e-12, "median={median}");
    assert!((p90 - 10.0).abs() < 1e-12, "p90={p90}");

    // Single reversed sample in an otherwise valid series fails closed with exact sample index.
    let mut with_reversed = pairs.clone();
    with_reversed[3] = [396_378_170_741_583, 396_378_170_315_583];
    assert_eq!(
        summarize_strict_gpu_series_ms(&with_reversed, 1.0, &mut scratch),
        Err((
            3,
            BenchmarkTimestampError::Reversed {
                begin: 396_378_170_741_583,
                end: 396_378_170_315_583,
            }
        ))
    );

    // Single equal sample fails closed.
    let mut with_equal = pairs.clone();
    with_equal[2] = [500, 500];
    assert_eq!(
        summarize_strict_gpu_series_ms(&with_equal, 1.0, &mut scratch),
        Err((2, BenchmarkTimestampError::Equal { ticks: 500 }))
    );

    // Single sentinel sample fails closed.
    let mut with_sentinel = pairs;
    with_sentinel[1] = [100, u64::MAX];
    assert_eq!(
        summarize_strict_gpu_series_ms(&with_sentinel, 1.0, &mut scratch),
        Err((
            1,
            BenchmarkTimestampError::ErrorSentinel {
                begin: 100,
                end: u64::MAX,
            }
        ))
    );
}
