use super::clock::{SimClock, schedule, step_time};
use super::layout::{
    Claim, GRID_GRACE_FRAMES, MAX_CELLS, MAX_GRID_AXIS, MIN_GRID_AXIS, PickQuery,
    REFINE_STABLE_FRAMES, ResizeSettle, cell_count, grid_extent, grid_layout, grid_placement,
    needs_refine, pick, refine_step_budget, reuse_cell,
};
use super::{DT, JACOBI, MAX_STEPS, WARMUP_STEPS, WARMUP_STEPS_PER_FRAME};
use crate::Rect;

/// `Sims::plan`'s bookkeeping without the GPU.
fn claim_domain_mode(
    grids: &mut Vec<Claim>,
    key: (u32, u32),
    origin: [f32; 2],
    domain: Rect,
    frame: u64,
    exact_size: bool,
) -> (usize, f32) {
    let (desired_n, desired_cell) = grid_layout(domain);
    let q = PickQuery {
        key,
        origin,
        domain,
        desired_n,
        desired_cell,
        frame,
        exact_size,
    };
    let (i, n, cell) = match pick(grids.iter().copied(), q) {
        Some((i, cell)) => (i, grids[i].n, cell),
        None => {
            grids.push(Claim {
                key,
                n: desired_n,
                origin,
                used: frame,
            });
            (grids.len() - 1, desired_n, desired_cell)
        }
    };
    grids[i] = Claim {
        key,
        n,
        origin,
        used: frame,
    };
    (i, cell)
}

fn claim_domain(
    grids: &mut Vec<Claim>,
    key: (u32, u32),
    origin: [f32; 2],
    domain: Rect,
    frame: u64,
) -> (usize, f32) {
    claim_domain_mode(grids, key, origin, domain, frame, false)
}

const DISPATCHES_PER_STEP: usize = 5 + JACOBI;

fn settled(t: f32) -> SimClock {
    SimClock {
        t: Some(t),
        target: Some(t),
        warmup_remaining: 0,
    }
}

#[test]
fn identical_fires_get_their_own_grids_and_free_them_after_grace() {
    let key = (1, 0);
    let dom = Rect::new(0.0, 0.0, 40.0, 30.0);
    let mut grids = Vec::new();
    let (a, _) = claim_domain(&mut grids, key, [0.0, 0.0], dom, 1);
    let (b, _) = claim_domain(&mut grids, key, [300.0, 0.0], dom, 1);
    assert_ne!(a, b, "same seed and size, two grids");
    // Next frame, listed the other way round and moved a little: each keeps its grid.
    assert_eq!(claim_domain(&mut grids, key, [302.0, 1.0], dom, 2).0, b);
    assert_eq!(claim_domain(&mut grids, key, [1.0, 0.0], dom, 2).0, a);
    assert_eq!(grids.len(), 2);
    // The second fire vanishes after frame 2: retained across the grace window, then dropped.
    for f in 3..=(2 + GRID_GRACE_FRAMES) {
        assert_eq!(claim_domain(&mut grids, key, [1.0, 0.0], dom, f).0, a);
        grids.retain(|c| c.alive(f + 1));
        assert_eq!(grids.len(), 2, "grid b retained during grace frame {f}");
    }
    let expiry_frame = 2 + 1 + GRID_GRACE_FRAMES + 1;
    claim_domain(&mut grids, key, [1.0, 0.0], dom, expiry_frame - 1);
    grids.retain(|c| c.alive(expiry_frame));
    assert_eq!(grids.len(), 1);
    assert_eq!(grids[0].origin, [1.0, 0.0]);
}

#[test]
fn animated_domain_height_reuses_grid_and_completes_warmup() {
    let key = (7, 0);
    let mut grids: Vec<Claim> = Vec::new();
    let mut clocks: Vec<SimClock> = Vec::new();
    let w = 509.5_f32;
    let base_y = 254.0_f32;
    // Mirrors an animated blaze sweeping height 64 -> 134 pt over 30 frames at 60 Hz.
    for f in 0..30u64 {
        let blaze = f as f32 / 29.0;
        let height = 64.0 + 70.0 * blaze;
        let h = (height * 2.6 + 16.0).max(182.4);
        let dom = Rect::new(0.0, base_y - h, w, h);
        let origin = [dom.x + dom.w * 0.5, dom.y + dom.h];
        let (idx, cell) = claim_domain(&mut grids, key, origin, dom, f + 1);
        if idx == clocks.len() {
            clocks.push(SimClock::default());
        }
        let n = grids[idx].n;
        assert!(f64::from(n[0]) * f64::from(cell) >= f64::from(w) * 0.999_99);
        assert!(f64::from(n[1]) * f64::from(cell) >= f64::from(h) * 0.999_99);
        let s = schedule(
            clocks[idx],
            (f + 1) as f32 * DT,
            false,
            WARMUP_STEPS_PER_FRAME,
        );
        assert_eq!(
            s.start.is_reset(),
            f == 0,
            "frame {f} must not reset warmup"
        );
        clocks[idx] = s.next;
    }
    assert_eq!(grids.len(), 1, "animated flame height must reuse one grid");
    assert_eq!(
        clocks[0].warmup_remaining, 0,
        "warmup must finish during animated resize"
    );
    // Drastic shrink or growth outside tolerance allocates a new grid instead of stretching/wasting.
    let big = Rect::new(0.0, 0.0, 1440.0, 360.0);
    let small = Rect::new(0.0, 0.0, 64.0, 64.0);
    let (bn, bc) = grid_layout(big);
    let (sn, sc) = grid_layout(small);
    assert!(
        reuse_cell(small, bn, sn, sc).is_none(),
        "drastic shrink must reallocate"
    );
    assert!(
        reuse_cell(big, sn, bn, bc).is_none(),
        "drastic growth must reallocate"
    );
}

#[test]
fn frozen_resize_reallocates_instead_of_stretching() {
    let key = (3, 0);
    let mut grids: Vec<Claim> = Vec::new();
    let d1 = Rect::new(0.0, 0.0, 260.0, 156.0);
    let d2 = Rect::new(0.0, -120.0, 260.0, 276.0);
    let origin = [130.0, 156.0];
    let (n1, c1) = grid_layout(d1);
    let (n2, c2) = grid_layout(d2);
    assert_ne!(n1, n2);
    // Active (non-frozen) mode would reuse d1's grid for d2.
    assert!(reuse_cell(d2, n1, n2, c2).is_some());
    // Frozen (reduced_motion) mode requires exact dimensions so a 0-step pose never stretches.
    let (i1, cell1) = claim_domain_mode(&mut grids, key, origin, d1, 1, true);
    assert_eq!((grids[i1].n, cell1), (n1, c1));
    let (i2, cell2) = claim_domain_mode(&mut grids, key, origin, d2, 2, true);
    assert_ne!(
        i1, i2,
        "frozen resize must allocate a fresh exact-size grid"
    );
    assert_eq!((grids[i2].n, cell2), (n2, c2));
    // Fresh frozen grid runs a full synchronous 72-step warmup to settle the new pose.
    let s = schedule(SimClock::default(), 1.0, true, WARMUP_STEPS_PER_FRAME);
    assert!(s.start.is_reset() && s.steps == WARMUP_STEPS && s.next == settled(1.0));
    // Returning to d1 within the grace window still finds the exact d1 grid cleanly.
    assert_eq!(
        claim_domain_mode(&mut grids, key, origin, d1, 3, true).0,
        i1
    );
}

#[test]
fn reused_grid_centers_horizontally_and_refines_within_budget_after_settling() {
    // Horizontal centering + bottom pinning on mismatched grid; exact match stays verbatim.
    let dom = Rect::new(100.0, 50.0, 509.5, 364.4);
    let (desired_n, desired_cell) = grid_layout(dom);
    assert_eq!(
        grid_placement(dom, desired_n, desired_n, desired_cell),
        ([dom.x, dom.y], grid_extent(desired_n, desired_cell), dom.w)
    );

    let coarse_n = [212, 76];
    let coarse_cell = reuse_cell(dom, coarse_n, desired_n, desired_cell).expect("within tolerance");
    let (orig, ext, fade_w) = grid_placement(dom, coarse_n, desired_n, coarse_cell);
    assert!(
        ((orig[0] + ext[0] * 0.5) - (dom.x + dom.w * 0.5)).abs() < 1e-3,
        "horizontally centered"
    );
    assert!(
        ((orig[0] + fade_w * 0.5) - (dom.x + dom.w * 0.5)).abs() < 1e-3,
        "fade window symmetric"
    );
    assert!(
        ((orig[1] + ext[1]) - (dom.y + dom.h)).abs() < 1e-2,
        "bottom edge pinned"
    );
    assert!(
        needs_refine(coarse_n, coarse_cell, desired_n, desired_cell),
        "coarsened grid should refine"
    );

    // Settle counter requires REFINE_STABLE_FRAMES consecutive identical desired_n values.
    let mut settle = ResizeSettle::default();
    for f in 1..REFINE_STABLE_FRAMES {
        assert!(!settle.observe(desired_n), "frame {f} too early");
    }
    assert!(settle.observe(desired_n));
    // Changing desired_n resets the counter.
    assert!(!settle.observe([desired_n[0], desired_n[1] + 1]));

    // Combined live + refine steps stay within WARMUP_STEPS_PER_FRAME every frame until complete.
    let mut live = settled(1.0);
    let mut refine = SimClock::default();
    let mut t = 1.0_f32;
    let mut frames = 0usize;
    while refine.t.is_none() || refine.warmup_remaining > 0 {
        t += DT;
        let r_full = schedule(refine, t, false, WARMUP_STEPS_PER_FRAME);
        let total_steps = if r_full.next.warmup_remaining == 0 {
            refine = r_full.next;
            r_full.steps
        } else {
            let g_s = schedule(live, t, false, WARMUP_STEPS_PER_FRAME);
            live = g_s.next;
            let rb = refine_step_budget(WARMUP_STEPS_PER_FRAME, g_s.steps);
            assert!(rb > 0);
            let r_s = schedule(refine, t, false, rb);
            refine = r_s.next;
            g_s.steps + r_s.steps
        };
        assert!(
            total_steps <= WARMUP_STEPS_PER_FRAME,
            "frame {frames} exceeded budget: {total_steps}"
        );
        frames += 1;
    }
    assert_eq!(refine, settled(t));
    assert_eq!(frames, 15, "72 steps at 5/frame (14x5 + 2) at 60 Hz");
}

#[test]
fn amortized_warmup_bounds_per_frame_budget_and_matches_sync_timestamps() {
    assert_eq!((1.2_f32 / DT).round() as usize, WARMUP_STEPS);
    assert_eq!(DISPATCHES_PER_STEP, 19);
    assert_eq!(WARMUP_STEPS_PER_FRAME * DISPATCHES_PER_STEP, 114);

    let target = 3.0;
    let sync = schedule(SimClock::default(), target, false, WARMUP_STEPS);
    assert!(sync.start.is_reset());
    assert_eq!(sync.steps, WARMUP_STEPS);
    assert_eq!(sync.next.warmup_remaining, 0);
    assert_eq!(sync.next.t, Some(target));
    let sync_times: Vec<u32> = (0..sync.steps)
        .map(|k| step_time(sync.anchor, sync.tail_steps, k).to_bits())
        .collect();

    let mut clock = SimClock::default();
    let mut frames = 0usize;
    let mut amort_times = Vec::new();
    while frames == 0 || clock.warmup_remaining > 0 {
        let s = schedule(clock, target, false, WARMUP_STEPS_PER_FRAME);
        assert!(
            (1..=WARMUP_STEPS_PER_FRAME).contains(&s.steps),
            "frame {frames} exceeded warmup budget: {}",
            s.steps
        );
        assert!(s.steps * DISPATCHES_PER_STEP <= 114);
        assert_eq!(s.start.is_reset(), frames == 0, "only frame 0 may reset");
        for k in 0..s.steps {
            amort_times.push(step_time(s.anchor, s.tail_steps, k).to_bits());
        }
        clock = s.next;
        frames += 1;
    }
    assert_eq!(frames, WARMUP_STEPS.div_ceil(WARMUP_STEPS_PER_FRAME));
    assert_eq!(amort_times.len(), WARMUP_STEPS);
    assert_eq!(
        amort_times, sync_times,
        "amortized timestamps must match sync warmup bit-for-bit"
    );
    assert_eq!(clock, settled(target));
    // Once settled at the same timestamp, zero steps are scheduled.
    let idle = schedule(clock, target, false, WARMUP_STEPS_PER_FRAME);
    assert_eq!(idle.steps, 0);
    assert!(!idle.start.is_reset());
}

#[test]
fn amortized_warmup_completes_across_framerates_and_hitches() {
    let expected_frames = WARMUP_STEPS.div_ceil(WARMUP_STEPS_PER_FRAME);
    for frame_dt in [DT * 0.5, DT, DT * 2.0, DT * 3.0, 10.0] {
        let mut clock = SimClock::default();
        let mut total_steps = 0usize;
        let mut prev_step_t = f32::NEG_INFINITY;
        let mut t = 1.0_f32;
        for f in 0..expected_frames {
            let s = schedule(clock, t, false, WARMUP_STEPS_PER_FRAME);
            assert!((1..=WARMUP_STEPS_PER_FRAME).contains(&s.steps));
            assert_eq!(s.start.is_reset(), f == 0);
            for k in 0..s.steps {
                let st = step_time(s.anchor, s.tail_steps, k);
                assert!(
                    st > prev_step_t,
                    "non-monotonic step time for dt={frame_dt}: {st} <= {prev_step_t}"
                );
                prev_step_t = st;
            }
            total_steps += s.steps;
            clock = s.next;
            if f + 1 < expected_frames {
                assert!(clock.warmup_remaining > 0);
                t += frame_dt;
            }
        }
        assert_eq!(total_steps, WARMUP_STEPS, "dt={frame_dt}");
        assert_eq!(clock.warmup_remaining, 0, "dt={frame_dt}");
        assert_eq!(clock.t, Some(t), "dt={frame_dt}");
        // Next frame is steady-state and capped by MAX_STEPS.
        let steady = schedule(clock, t + frame_dt, false, WARMUP_STEPS_PER_FRAME);
        assert!(!steady.start.is_reset());
        assert!(steady.steps <= MAX_STEPS);
    }
}

#[test]
fn frozen_grid_settles_synchronously_in_one_frame_then_freezes() {
    let t0_anchor = 2.5_f32;
    // Even with the default amortized budget (6), reduced_motion settles all 72 steps on frame 1.
    let f1 = schedule(SimClock::default(), t0_anchor, true, WARMUP_STEPS_PER_FRAME);
    assert!(f1.start.is_reset());
    assert_eq!(f1.steps, WARMUP_STEPS);
    assert_eq!(f1.next, settled(t0_anchor));
    let after = schedule(f1.next, 99.0, true, WARMUP_STEPS_PER_FRAME);
    assert_eq!(after.steps, 0);
    assert_eq!(after.next, settled(t0_anchor));

    // Toggling reduced_motion on mid-warmup finishes remaining steps in one pass without reset.
    let live = schedule(
        SimClock::default(),
        t0_anchor,
        false,
        WARMUP_STEPS_PER_FRAME,
    );
    assert_eq!(live.steps, WARMUP_STEPS_PER_FRAME);
    let finish = schedule(live.next, t0_anchor + 1.0, true, WARMUP_STEPS_PER_FRAME);
    assert!(!finish.start.is_reset());
    assert_eq!(finish.steps, WARMUP_STEPS - WARMUP_STEPS_PER_FRAME);
    assert_eq!(finish.next, settled(t0_anchor));
}

#[test]
fn non_finite_layer_time_is_sanitized_for_active_and_frozen_grids() {
    for bad in [f32::NAN, f32::INFINITY, f32::NEG_INFINITY] {
        // New active grid falls back to 0.0 and stays finite & bounded.
        let a_new = schedule(SimClock::default(), bad, false, WARMUP_STEPS_PER_FRAME);
        assert!(a_new.start.is_reset());
        assert_eq!(a_new.steps, WARMUP_STEPS_PER_FRAME);
        assert_eq!(a_new.next.target, Some(0.0));
        assert!(a_new.next.t.is_some_and(f32::is_finite));
        for k in 0..a_new.steps {
            assert!(step_time(a_new.anchor, a_new.tail_steps, k).is_finite());
        }

        // New frozen grid falls back to 0.0 instead of permanently poisoning SimClock.
        let f_new = schedule(SimClock::default(), bad, true, WARMUP_STEPS_PER_FRAME);
        assert!(f_new.start.is_reset());
        assert_eq!(f_new.steps, WARMUP_STEPS);
        assert_eq!(f_new.next, settled(0.0));

        // Mid-warmup active grid preserves its prior target without spurious reset.
        let mid = schedule(SimClock::default(), 3.0, false, WARMUP_STEPS_PER_FRAME).next;
        let a_mid = schedule(mid, bad, false, WARMUP_STEPS_PER_FRAME);
        assert!(!a_mid.start.is_reset());
        assert_eq!(a_mid.steps, WARMUP_STEPS_PER_FRAME);
        assert_eq!(a_mid.next.target, Some(3.0));
        assert_eq!(
            a_mid.next.warmup_remaining,
            WARMUP_STEPS - 2 * WARMUP_STEPS_PER_FRAME
        );

        // Settled active & frozen grids emit 0 steps and retain their finite timestamp.
        let s_act = schedule(settled(2.0), bad, false, WARMUP_STEPS_PER_FRAME);
        assert_eq!(s_act.steps, 0);
        assert_eq!(s_act.next, settled(2.0));
        let s_frz = schedule(settled(2.0), bad, true, WARMUP_STEPS_PER_FRAME);
        assert_eq!(s_frz.steps, 0);
        assert_eq!(s_frz.next, settled(2.0));
    }
}

#[test]
fn mid_warmup_rewind_resets_and_sub_tolerance_jitter_stays_monotonic() {
    let f1 = schedule(SimClock::default(), 3.0, false, WARMUP_STEPS_PER_FRAME);
    let c1 = f1.next;
    let last_t1 = step_time(f1.anchor, f1.tail_steps, f1.steps - 1);
    // Tiny negative jitter inside 1e-4 continues without resetting or going backwards.
    let jitter = schedule(c1, 3.0 - 5e-5, false, WARMUP_STEPS_PER_FRAME);
    assert!(!jitter.start.is_reset());
    assert_eq!(
        jitter.next.warmup_remaining,
        WARMUP_STEPS - 2 * WARMUP_STEPS_PER_FRAME
    );
    assert!(step_time(jitter.anchor, jitter.tail_steps, 0) > last_t1);
    // Real rewind (2.5 > c1.t ≈ 1.9, yet < prev target 3.0) must reset warmup, still bounded.
    assert!(2.5 > c1.t.unwrap_or(f32::MAX));
    let rewind = schedule(c1, 2.5, false, WARMUP_STEPS_PER_FRAME);
    assert!(rewind.start.is_reset());
    assert_eq!(rewind.steps, WARMUP_STEPS_PER_FRAME);
    assert_eq!(
        rewind.next.warmup_remaining,
        WARMUP_STEPS - WARMUP_STEPS_PER_FRAME
    );
    assert_eq!(rewind.next.target, Some(2.5));
}

#[test]
fn enabling_sync_warmup_mid_flight_finishes_remaining_without_reset() {
    let f1 = schedule(SimClock::default(), 1.0, false, WARMUP_STEPS_PER_FRAME);
    assert_eq!(f1.steps, WARMUP_STEPS_PER_FRAME);
    let f2 = schedule(f1.next, 1.0, false, WARMUP_STEPS);
    assert!(!f2.start.is_reset());
    assert_eq!(f2.steps, WARMUP_STEPS - WARMUP_STEPS_PER_FRAME);
    assert_eq!(f2.next, settled(1.0));
}

#[test]
fn hitches_skip_time_and_only_new_or_rewound_grids_warm_up() {
    let s = schedule(SimClock::default(), 3.0, false, WARMUP_STEPS);
    assert!(s.start.is_reset() && s.steps == WARMUP_STEPS);
    // Sub-step advance (e.g. 120 Hz) emits 0 steps and leaves clock.t untouched so time accumulates.
    let half = schedule(settled(1.0), 1.0 + 0.5 * DT, false, WARMUP_STEPS_PER_FRAME);
    assert_eq!(half.steps, 0);
    assert_eq!(half.next, settled(1.0));
    let s = schedule(settled(1.0), 1.0 + 2.5 * DT, false, WARMUP_STEPS_PER_FRAME);
    assert!(!s.start.is_reset() && s.steps == 2 && (s.t0() - (1.0 + 0.5 * DT)).abs() < 1e-5);
    let s = schedule(settled(1.0), 3.0, false, WARMUP_STEPS_PER_FRAME);
    assert!(
        !s.start.is_reset()
            && s.steps == MAX_STEPS
            && (s.t0() + MAX_STEPS as f32 * DT - 3.0).abs() < 1e-5,
        "a 2 s hitch: {} steps",
        s.steps
    );
    let rewind = schedule(settled(2.0), 1.0, false, WARMUP_STEPS_PER_FRAME);
    assert!(
        rewind.start.is_reset() && rewind.steps == WARMUP_STEPS_PER_FRAME,
        "back in time starts over within budget"
    );
    assert_eq!(
        schedule(settled(1.0), 3.0, true, WARMUP_STEPS_PER_FRAME).steps,
        0,
        "frozen"
    );
}

#[test]
fn grid_layout_preserves_normal_domains_and_caps_oversized_domains() {
    let (n, cell) = grid_layout(Rect::new(0.0, 0.0, 100.0, 160.0));
    assert_eq!(n, [100, 160]);
    assert!((cell - 1.0).abs() < 1e-6);

    let (n, cell) = grid_layout(Rect::new(0.0, 0.0, 1440.0, 200.0));
    assert_eq!(n, [480, 67]);
    assert!((cell - 3.0).abs() < 1e-6);

    for (w, h) in [
        (3840.0_f32, 450.0_f32),
        (2000.0, 2000.0),
        (1999.0, 2001.0),
        (10_000.0, 10_000.0),
        (100_000.0, 200.0),
        (f32::MAX, f32::MAX),
        (0.0, -10.0),
        (f32::NAN, f32::INFINITY),
    ] {
        let (n, cell) = grid_layout(Rect::new(0.0, 0.0, w, h));
        assert!(
            (MIN_GRID_AXIS..=MAX_GRID_AXIS).contains(&n[0]),
            "({w}, {h}) -> nx={}",
            n[0]
        );
        assert!(
            (MIN_GRID_AXIS..=MAX_GRID_AXIS).contains(&n[1]),
            "({w}, {h}) -> ny={}",
            n[1]
        );
        assert!(cell_count(n) <= u64::from(MAX_CELLS), "({w}, {h}) -> {n:?}");
        assert!(cell.is_finite() && cell >= 1.0, "({w}, {h}) -> cell={cell}");
        if w.is_finite() && h.is_finite() && w > 0.0 && h > 0.0 {
            assert!(
                f64::from(n[0]) * f64::from(cell) >= f64::from(w) * 0.999_99,
                "({w}, {h}) width undercovered"
            );
            assert!(
                f64::from(n[1]) * f64::from(cell) >= f64::from(h) * 0.999_99,
                "({w}, {h}) height undercovered"
            );
        }
    }
}
