//! Baseline "must not change" and performance tests for animated monochrome SVG icons.

use super::*;
use crate::atlas::Atlas;
use crate::icon::Facing;

fn compile_anim(body: &str, view: f32) -> CompiledAnim {
    match compile(body, view) {
        CompileOutcome::Animated(plan) => plan,
        CompileOutcome::StaticOnly => panic!("expected animated SVG, got StaticOnly"),
        CompileOutcome::Rejected => panic!("expected animated SVG, got Rejected"),
    }
}

fn read_atlas_slot(atlas: &Atlas, quad: GlyphQuad, px: u32) -> Vec<u8> {
    let page = (quad.uv[1] as u32) / ATLAS_SIZE;
    let x0 = quad.uv[0] as u32;
    let y0 = (quad.uv[1] as u32) % ATLAS_SIZE;
    let data = if page == 0 {
        &atlas.data
    } else {
        &atlas.pages[page as usize - 1].data
    };
    let mut out = Vec::with_capacity((px * px) as usize);
    for row in 0..px {
        let start = ((y0 + row) * ATLAS_SIZE + x0) as usize;
        out.extend_from_slice(&data[start..start + px as usize]);
    }
    out
}

const NESTED_OPACITY_SVG: &str = r#"<svg viewBox="0 0 24 24">
  <g opacity="0.7">
    <g opacity="0.5">
      <circle cx="9" cy="12" r="6" fill="currentColor">
        <animate attributeName="cx" values="6;18;6" dur="1s" repeatCount="indefinite"/>
      </circle>
    </g>
    <g opacity="0.4">
      <rect x="6" y="6" width="12" height="12" fill="currentColor">
        <animate attributeName="opacity" values="0.2;0.9;0.2" dur="1s" repeatCount="indefinite"/>
      </rect>
    </g>
  </g>
  <g opacity="0.6">
    <circle cx="15" cy="12" r="5" fill="currentColor"/>
  </g>
</svg>"#;

const FAST_SPINNER_SVG: &str = r#"<svg viewBox="0 0 24 24">
  <rect x="10" y="2" width="4" height="10" rx="2" fill="currentColor">
    <animateTransform attributeName="transform" type="rotate" from="0 12 12" to="360 12 12" dur="0.5s" repeatCount="indefinite"/>
  </rect>
</svg>"#;

const SLOW_OPACITY_SVG: &str = r#"<svg viewBox="0 0 24 24">
  <rect x="2" y="2" width="20" height="20" fill="currentColor">
    <animate attributeName="opacity" values="0.50;0.54" dur="10s" repeatCount="1" fill="freeze"/>
  </rect>
</svg>"#;

const FINITE_HOLD_SVG: &str = r#"<svg viewBox="0 0 24 24">
  <circle cx="12" cy="12" r="8" fill="currentColor">
    <animate attributeName="opacity" values="0.2;0.2;1.0" keyTimes="0;0.5;1" dur="0.4s" repeatCount="1" fill="freeze"/>
  </circle>
</svg>"#;

#[test]
fn nested_and_sibling_opacity_layers_render_consistently_across_sizes_and_times() {
    let plan = compile_anim(NESTED_OPACITY_SVG, 24.0);
    let mut anim = AnimatedIcons::default();
    let ptr = IconCacheKey::Static(0x1001usize);
    assert!(anim.insert_plan(ptr, plan.clone()));
    let mut atlas = Atlas::new();

    // Render large -> small -> medium to prove pooled layer buffers never leak stale tail bytes.
    for &(px, t) in &[(48u32, 0.0f64), (16, 0.25), (32, 0.5), (48, 0.75), (24, 0.9)] {
        let q = anim
            .frame_quad(&mut atlas, ptr, (px, px as f32), [0.0, 0.0], Facing::Upright, 1.0, AnimRate::ICON_DEFAULT, t, 0.0, 1)
            .expect("animated quad");
        let got = read_atlas_slot(&atlas, q.quad, px);
        let (want, _) = plan.render_test(px, t);
        assert_eq!(got, want, "opacity-layer mismatch at px={px} t={t}");
    }
}

#[test]
fn opacity_layer_pool_reuses_inner_buffers_without_dropping() {
    let plan = compile_anim(NESTED_OPACITY_SVG, 24.0);
    let px = 32u32;
    let len = (px * px) as usize;
    let mut acc = vec![0u8; len];
    let mut buf = vec![0u8; len];
    let mut pool = LayerPool::default();
    let mut overrides = Vec::new();
    let mut scopes = Vec::with_capacity(parse::MAX_DEPTH);

    plan.render_into(px, px as f32, Point::new(0.0, 0.0), 1.0, 0.1, 0.1, &mut acc, &mut buf, &mut pool, &mut overrides, &mut scopes);
    assert_eq!(pool.depth(), 0, "all layers popped after render_into");
    let ptrs_first = pool.slot_ptrs();
    assert_eq!(ptrs_first.len(), 2, "nested opacity depth 2 retains 2 pooled Vec<u8> buffers");

    // Subsequent renders at the same or smaller size must reuse the exact same heap allocations
    // and produce bit-identical coverage to a fresh LayerPool.
    for &t in &[0.2, 0.35, 0.6, 0.85] {
        plan.render_into(px, px as f32, Point::new(0.0, 0.0), 1.0, t, t, &mut acc, &mut buf, &mut pool, &mut overrides, &mut scopes);
        assert_eq!(pool.depth(), 0);
        assert_eq!(pool.slot_ptrs(), ptrs_first, "LayerPool reallocated buffers at t={t}");
        let (fresh, _) = plan.render_test(px, t);
        assert_eq!(acc, fresh, "pooled layer output drifted from fresh render at t={t}");
    }
}

#[test]
fn mid_wait_redraw_reuses_slot_and_wake_advances_pixel_identically() {
    let plan = compile_anim(FAST_SPINNER_SVG, 24.0);
    let mut anim = AnimatedIcons::default();
    let ptr = IconCacheKey::Static(0x1002usize);
    assert!(anim.insert_plan(ptr, plan.clone()));
    let mut atlas = Atlas::new();

    let q0 = anim
        .frame_quad(&mut atlas, ptr, (32, 32.0), [0.0, 0.0], Facing::Upright, 1.0, AnimRate::ICON_DEFAULT, 0.0, 0.0, 1)
        .expect("t=0");
    assert!(q0.changed);
    let AnimState::WaitingUntil(wake1) = q0.state else {
        panic!("expected WaitingUntil, got {:?}", q0.state);
    };
    assert!(wake1 > 0.0);
    // Simulate upload completing before the next frame.
    atlas.upload_gen = 1;

    // Mid-wait redraw must reuse slot with changed == false and identical UV.
    let mid = wake1 * 0.5;
    let q_mid = anim
        .frame_quad(&mut atlas, ptr, (32, 32.0), [0.0, 0.0], Facing::Upright, 1.0, AnimRate::ICON_DEFAULT, mid, 0.0, 1)
        .expect("mid-wait");
    assert!(!q_mid.changed, "mid-wait redraw must not mark changed");
    assert_eq!(q_mid.quad.uv, q0.quad.uv);

    // Waking at wake1 must advance, flip UV, and match direct render_test bit-for-bit.
    let q1 = anim
        .frame_quad(&mut atlas, ptr, (32, 32.0), [0.0, 0.0], Facing::Upright, 1.0, AnimRate::ICON_DEFAULT, wake1, 0.0, 1)
        .expect("wake1");
    assert!(q1.changed, "waking at next change must flip slot");
    assert_ne!(q1.quad.uv, q0.quad.uv);
    let got = read_atlas_slot(&atlas, q1.quad, 32);
    let (want, _) = plan.render_test(32, wake1);
    assert_eq!(got, want, "wake1 coverage must match render_test");
}

#[test]
fn probed_next_frame_reuses_cached_coverage_with_fewer_rasterizations() {
    // (a) Fast spinner (changes every 1/30 s tick):
    //     - t=0: 1 render + 1 probe (k=1) = 2 rasterizations, caches next frame at wake1.
    //     - t=wake1: 0 rasterizations (reuses cached next_cov AND skips speculative probing!).
    //     - Subsequent 1/30 s ticks: 1 rasterization per tick (not 2!).
    let fast = compile_anim(FAST_SPINNER_SVG, 24.0);
    let mut anim = AnimatedIcons::default();
    let ptr = IconCacheKey::Static(0x2001usize);
    assert!(anim.insert_plan(ptr, fast.clone()));
    let mut atlas = Atlas::new();

    let q0 = anim
        .frame_quad(&mut atlas, ptr, (32, 32.0), [0.0, 0.0], Facing::Upright, 1.0, AnimRate::ICON_DEFAULT, 0.0, 0.0, 1)
        .expect("fast t=0");
    assert_eq!(anim.rasterizations, 2, "initial frame renders current + probes k=1");
    let AnimState::WaitingUntil(mut t) = q0.state else { panic!("expected WaitingUntil") };
    atlas.upload_gen = 1;

    // Advancing to probed wake1 uses ZERO rasterizations and produces pixel-identical coverage.
    let q1 = anim
        .frame_quad(&mut atlas, ptr, (32, 32.0), [0.0, 0.0], Facing::Upright, 1.0, AnimRate::ICON_DEFAULT, t, 0.0, 1)
        .expect("fast wake1");
    assert_eq!(anim.rasterizations, 2, "advancing to probed next_t must perform 0 rasterizations");
    assert!(q1.changed);
    assert_eq!(read_atlas_slot(&atlas, q1.quad, 32), fast.render_test(32, t).0);
    let AnimState::WaitingUntil(next_t) = q1.state else { panic!("expected WaitingUntil") };
    t = next_t;
    atlas.upload_gen += 1;

    // 10 more steady-state ticks: exactly 1 rasterization per tick (skipping speculative probe).
    for step in 0..10 {
        let before = anim.rasterizations;
        let q = anim
            .frame_quad(&mut atlas, ptr, (32, 32.0), [0.0, 0.0], Facing::Upright, 1.0, AnimRate::ICON_DEFAULT, t, 0.0, 1)
            .expect("fast steady");
        assert_eq!(anim.rasterizations - before, 1, "steady spinner step {step} must rasterize once, not twice");
        assert_eq!(read_atlas_slot(&atlas, q.quad, 32), fast.render_test(32, t).0);
        let AnimState::WaitingUntil(nt) = q.state else { panic!("expected WaitingUntil") };
        t = nt;
        atlas.upload_gen += 1;
    }

    // (b) Slow opacity ramp (takes k > 1 probes per quantized change):
    //     Advancing to probed next_t skips re-rasterizing next_t itself (strictly fewer
    //     rasterizations than current+probes) and yields pixel-identical coverage.
    let slow = compile_anim(SLOW_OPACITY_SVG, 24.0);
    let mut anim_slow = AnimatedIcons::default();
    let sptr = IconCacheKey::Static(0x2002usize);
    assert!(anim_slow.insert_plan(sptr, slow.clone()));
    let mut atlas_slow = Atlas::new();

    // Find a starting timestamp where the next quantized step takes k in 2..=12 probes.
    let mut found_multi_probe = false;
    let mut cur_t = 0.0f64;
    for _ in 0..20 {
        let before = anim_slow.rasterizations;
        let q = anim_slow
            .frame_quad(&mut atlas_slow, sptr, (24, 24.0), [0.0, 0.0], Facing::Upright, 1.0, AnimRate::ICON_DEFAULT, cur_t, 0.0, 1)
            .expect("slow tick");
        let used = anim_slow.rasterizations - before;
        let AnimState::WaitingUntil(wake) = q.state else { break };
        let k_steps = ((wake - cur_t) / AnimRate::ICON_DEFAULT.step_secs().unwrap()).round() as usize;
        atlas_slow.upload_gen += 1;
        if (2..MAX_PIXEL_PROBES).contains(&k_steps) {
            // Confirm next_cov is cached and advancing to wake does NOT re-render wake itself.
            let key = slot_key(sptr, 24, 24.0, Facing::Upright, super::super::stroke_scale::DEFAULT_STROKE_SCALE_Q, AnimRate::ICON_DEFAULT, false, AnimPlayback::AUTO, 1);
            assert!(anim_slow.slots.get(&key).unwrap().next.is_some(), "probed next frame must be cached");
            let before_wake = anim_slow.rasterizations;
            let qw = anim_slow
                .frame_quad(&mut atlas_slow, sptr, (24, 24.0), [0.0, 0.0], Facing::Upright, 1.0, AnimRate::ICON_DEFAULT, wake, 0.0, 1)
                .expect("slow wake");
            let wake_rasters = anim_slow.rasterizations - before_wake;
            let AnimState::WaitingUntil(wake2) = qw.state else { panic!("expected WaitingUntil") };
            let k2 = ((wake2 - wake) / AnimRate::ICON_DEFAULT.step_secs().unwrap()).round() as usize;
            // Without cache, wake would cost 1 (current) + k2 (probes). With cache, it costs only k2!
            assert_eq!(wake_rasters, k2, "cached next_t must skip current rasterization (used {used} prior, {wake_rasters} on wake for k2={k2})");
            assert_eq!(read_atlas_slot(&atlas_slow, qw.quad, 24), slow.render_test(24, wake).0);
            found_multi_probe = true;
            break;
        }
        cur_t = wake;
    }
    assert!(found_multi_probe, "expected slow ramp to exercise multi-probe caching");
}

#[test]
fn mirrored_time_jump_and_in_place_updates_preserve_exact_pixels() {
    let plan = compile_anim(FAST_SPINNER_SVG, 24.0);
    let mut anim = AnimatedIcons::default();
    let ptr = IconCacheKey::Static(0x1003usize);
    assert!(anim.insert_plan(ptr, plan.clone()));
    let mut atlas = Atlas::new();

    // Prime double-buffered slots via frame_quad.
    let q0 = anim
        .frame_quad(&mut atlas, ptr, (24, 24.0), [0.0, 0.0], Facing::Mirrored, 1.0, AnimRate::ICON_DEFAULT, 0.0, 0.0, 1)
        .expect("prime mirrored");
    atlas.upload_gen = 1;
    assert!(anim.slots_ready(&atlas, ptr, (24, 24.0), Facing::Mirrored, 1.0, AnimRate::ICON_DEFAULT, AnimPlayback::AUTO, 1));

    // Advance in-place to the probed wake timestamp (0 rasters!), then jump arbitrarily, then jump backwards.
    let AnimState::WaitingUntil(w1) = q0.state else { panic!("expected WaitingUntil") };
    let rasters_before_w1 = anim.rasterizations;
    for &(idx, t) in &[(0usize, w1), (1, 0.31), (2, 0.07)] {
        let q = anim
            .frame_quad_in_place(atlas.in_place(), ptr, (24, 24.0), [0.0, 0.0], Facing::Mirrored, 1.0, AnimRate::ICON_DEFAULT, t, 0.0, 1)
            .expect("in-place");
        if idx == 0 {
            assert_eq!(anim.rasterizations, rasters_before_w1, "in-place wake at probed t must reuse cached next_cov");
        }
        atlas.upload_gen += 1;
        let got = read_atlas_slot(&atlas, q.quad, 24);
        let (mut want, _) = plan.render_test(24, t);
        want.as_chunks_mut::<24>().0.iter_mut().for_each(|row| row.reverse());
        assert_eq!(got, want, "mirrored in-place mismatch at t={t}");
    }
}

#[test]
fn finite_hold_and_finish_states_are_preserved() {
    let plan = compile_anim(FINITE_HOLD_SVG, 24.0);
    let mut anim = AnimatedIcons::default();
    let ptr = IconCacheKey::Static(0x1004usize);
    assert!(anim.insert_plan(ptr, plan.clone()));
    let mut atlas = Atlas::new();

    // t = 0.0 sits on the flat hold [0, 0.2s]: must wait until 0.2s.
    let q0 = anim
        .frame_quad(&mut atlas, ptr, (24, 24.0), [0.0, 0.0], Facing::Upright, 1.0, AnimRate::ICON_DEFAULT, 0.0, 0.0, 7)
        .expect("hold");
    match q0.state {
        AnimState::WaitingUntil(w) => assert!((w - 0.2).abs() < 1e-4, "expected hold wake ~0.2, got {w}"),
        other => panic!("expected WaitingUntil(0.2), got {other:?}"),
    }

    // Past completion (t = 0.5s >= 0.4s) must report Finished and reuse thereafter.
    atlas.upload_gen = 1;
    let q_end = anim
        .frame_quad(&mut atlas, ptr, (24, 24.0), [0.0, 0.0], Facing::Upright, 1.0, AnimRate::ICON_DEFAULT, 0.5, 0.0, 7)
        .expect("finished");
    assert_eq!(q_end.state, AnimState::Finished);
    let got = read_atlas_slot(&atlas, q_end.quad, 24);
    let (want, _) = plan.render_test(24, 0.5);
    assert_eq!(got, want);

    atlas.upload_gen = 2;
    let q_after = anim
        .frame_quad(&mut atlas, ptr, (24, 24.0), [0.0, 0.0], Facing::Upright, 1.0, AnimRate::ICON_DEFAULT, 1.0, 0.0, 7)
        .expect("after finished");
    assert_eq!(q_after.state, AnimState::Finished);
    assert!(!q_after.changed);
    assert_eq!(q_after.quad.uv, q_end.quad.uv);
}

#[test]
fn plans_and_slots_enforce_dual_entry_and_byte_caps() {
    // 1. Plans entry cap (MAX_CACHED_PLANS).
    let small_plan = compile_anim(FAST_SPINNER_SVG, 24.0);
    let mut anim = AnimatedIcons::default();
    for i in 0..MAX_CACHED_PLANS {
        assert!(anim.insert_plan(IconCacheKey::Static(0x10_000 + i), small_plan.clone()), "plan {i} should fit");
    }
    assert!(!anim.insert_plan(IconCacheKey::Static(0x99_999), small_plan.clone()), "entry beyond MAX_CACHED_PLANS must be rejected");
    assert_eq!(anim.plans.len(), MAX_CACHED_PLANS);
    assert!(anim.plan_bytes <= PLAN_BYTES_BUDGET);

    // 2. Plans byte cap (PLAN_BYTES_BUDGET) triggers before MAX_CACHED_PLANS on heavy paths.
    let mut heavy_d = String::from("M0 0");
    for i in 1..700 {
        heavy_d.push_str(&format!(" L{} {}", i % 9, (i * 7) % 9));
    }
    let mut heavy_body = String::from(r#"<svg viewBox="0 0 24 24">"#);
    for _ in 0..5 {
        heavy_body.push_str(&format!(r#"<path d="{heavy_d}" fill="currentColor"/>"#));
    }
    heavy_body.push_str(
        r#"<circle cx="12" cy="12" r="4"><animate attributeName="opacity" values="0.2;1" dur="1s" repeatCount="indefinite"/></circle></svg>"#,
    );
    let heavy_plan = compile_anim(&heavy_body, 24.0);
    assert!(
        heavy_plan.estimated_bytes() > PLAN_BYTES_BUDGET / MAX_CACHED_PLANS,
        "heavy plan ({} B) must exceed per-entry share of PLAN_BYTES_BUDGET",
        heavy_plan.estimated_bytes()
    );
    let mut anim_heavy = AnimatedIcons::default();
    let mut accepted = 0usize;
    for i in 0..MAX_CACHED_PLANS {
        if anim_heavy.insert_plan(IconCacheKey::Static(0x20_000 + i), heavy_plan.clone()) {
            accepted += 1;
        } else {
            break;
        }
    }
    assert!(accepted > 0 && accepted < MAX_CACHED_PLANS, "byte cap must bound plans before MAX_CACHED_PLANS (accepted {accepted})");
    assert!(anim_heavy.plan_bytes <= PLAN_BYTES_BUDGET);

    // 3. Slots entry cap (MAX_SLOTS) with tiny icons (each 8x8 = 64 B, far below COVERAGE_BUDGET).
    let finite_plan = compile_anim(FINITE_HOLD_SVG, 24.0);
    let mut anim_slots = AnimatedIcons::default();
    let ptr = IconCacheKey::Static(0x30_000usize);
    assert!(anim_slots.insert_plan(ptr, finite_plan));
    let mut atlas = Atlas::new();
    // Without begin_frame, all slots are live in the same frame: beyond MAX_SLOTS returns None.
    for scope in 0..(MAX_SLOTS as u64 + 20) {
        let res = anim_slots.frame_quad(&mut atlas, ptr, (8, 8.0), [0.0, 0.0], Facing::Upright, 1.0, AnimRate::ICON_DEFAULT, 0.0, 0.0, scope);
        if (scope as usize) < MAX_SLOTS {
            assert!(res.is_some(), "slot {scope} must fit");
        } else {
            assert!(res.is_none(), "slot {scope} beyond MAX_SLOTS must be refused while all are live");
        }
    }
    assert_eq!(anim_slots.slots.len(), MAX_SLOTS);
    assert_eq!(anim_slots.cov_bytes, anim_slots.slots.values().map(SlotEntry::decoded_bytes).sum::<usize>());

    // After begin_frame marks earlier slots unused, inserting new slots evicts unused LRU entries
    // while keeping slots.len() <= MAX_SLOTS and cov_bytes exact.
    anim_slots.begin_frame();
    for scope in 10_000..10_020u64 {
        assert!(
            anim_slots.frame_quad(&mut atlas, ptr, (8, 8.0), [0.0, 0.0], Facing::Upright, 1.0, AnimRate::ICON_DEFAULT, 0.0, 0.0, scope).is_some(),
            "unused slots must evict to make room for scope {scope}"
        );
        assert!(anim_slots.slots.len() <= MAX_SLOTS);
    }
    assert_eq!(anim_slots.cov_bytes, anim_slots.slots.values().map(SlotEntry::decoded_bytes).sum::<usize>());

    // 4. Slots decoded-byte cap (COVERAGE_BUDGET) triggers well before MAX_SLOTS on large icons.
    let large_plan = compile_anim(SLOW_OPACITY_SVG, 24.0);
    let mut anim_bytes = AnimatedIcons::default();
    let lptr = IconCacheKey::Static(0x40_000usize);
    assert!(anim_bytes.insert_plan(lptr, large_plan));
    let mut atlas_large = Atlas::new();
    let px = 256u32; // 64 KiB per coverage buffer -> at most 32 buffers in 2 MiB budget.
    let mut placed = 0usize;
    for scope in 0..64u64 {
        if anim_bytes.frame_quad(&mut atlas_large, lptr, (px, px as f32), [0.0, 0.0], Facing::Upright, 1.0, AnimRate::ICON_DEFAULT, 0.0, 0.0, scope).is_some() {
            placed += 1;
        }
        assert!(anim_bytes.cov_bytes <= COVERAGE_BUDGET, "cov_bytes {} exceeded COVERAGE_BUDGET", anim_bytes.cov_bytes);
        assert!(anim_bytes.slots.len() <= MAX_SLOTS);
    }
    assert!(placed > 0 && placed < 64, "byte cap must stop large-slot growth before MAX_SLOTS (placed {placed})");
    assert_eq!(anim_bytes.cov_bytes, anim_bytes.slots.values().map(SlotEntry::decoded_bytes).sum::<usize>());
}

#[test]
fn custom_capped_rates_pace_waiting_until_at_configured_hz() {
    let fast = compile_anim(FAST_SPINNER_SVG, 24.0);
    for &(hz, label) in &[(30.0f32, "default-30hz"), (60.0, "custom-60hz"), (12.0, "custom-12hz")] {
        let rate = AnimRate::from_fps(hz);
        let step = 1.0 / f64::from(hz);
        let mut anim = AnimatedIcons::default();
        let ptr = IconCacheKey::Static(0x5001usize);
        assert!(anim.insert_plan(ptr, fast.clone()));
        let mut atlas = Atlas::new();

        let q0 = anim
            .frame_quad(&mut atlas, ptr, (32, 32.0), [0.0, 0.0], Facing::Upright, 1.0, rate, 0.0, 0.0, 1)
            .expect(label);
        let AnimState::WaitingUntil(w1) = q0.state else {
            panic!("{label}: expected WaitingUntil, got {:?}", q0.state);
        };
        assert!((w1 - step).abs() < 1e-6, "{label}: expected wake at {step}, got {w1}");
        atlas.upload_gen = 1;

        // Mid-interval redraw must reuse slot with zero re-rasterization and changed == false.
        let before_mid = anim.rasterizations;
        let q_mid = anim
            .frame_quad(&mut atlas, ptr, (32, 32.0), [0.0, 0.0], Facing::Upright, 1.0, rate, step * 0.5, 0.0, 1)
            .expect(label);
        assert_eq!(anim.rasterizations, before_mid, "{label}: mid-step must not rasterize");
        assert!(!q_mid.changed);
        assert_eq!(q_mid.quad.uv, q0.quad.uv);

        // Advancing to w1 reuses cached probed frame (0 rasters), flips UV, and schedules w1 + step.
        let before_w1 = anim.rasterizations;
        let q1 = anim
            .frame_quad(&mut atlas, ptr, (32, 32.0), [0.0, 0.0], Facing::Upright, 1.0, rate, w1, 0.0, 1)
            .expect(label);
        assert_eq!(anim.rasterizations, before_w1, "{label}: cached probe must use 0 rasters");
        assert!(q1.changed);
        assert_ne!(q1.quad.uv, q0.quad.uv);
        let AnimState::WaitingUntil(w2) = q1.state else {
            panic!("{label}: expected WaitingUntil on step 1, got {:?}", q1.state);
        };
        assert!(((w2 - w1) - step).abs() < 1e-6, "{label}: steady step must stay {step}, got {}", w2 - w1);
    }
}

#[test]
fn display_rate_returns_moving_with_one_raster_per_tick_and_skips_unchanged_coverage() {
    // 1. Fast spinner at DISPLAY_RATE: returns Moving on every tick with exactly 1 raster (zero probes).
    let fast = compile_anim(FAST_SPINNER_SVG, 24.0);
    let mut anim = AnimatedIcons::default();
    let ptr = IconCacheKey::Static(0x5101usize);
    assert!(anim.insert_plan(ptr, fast.clone()));
    let mut atlas = Atlas::new();

    let q0 = anim
        .frame_quad(&mut atlas, ptr, (32, 32.0), [0.0, 0.0], Facing::Upright, 1.0, AnimRate::DISPLAY_RATE, 0.0, 0.0, 1)
        .expect("display-rate t=0");
    assert_eq!(q0.state, AnimState::Moving, "DISPLAY_RATE active motion must return Moving");
    assert!(q0.changed);
    assert_eq!(anim.rasterizations, 1, "DISPLAY_RATE must perform 1 raster with zero forward probes");
    atlas.upload_gen = 1;

    // Stepping at 120 Hz advances pixels and flips UV with 1 raster per tick.
    let mut prev_uv = q0.quad.uv;
    let mut flips = 0usize;
    for tick in 1..=6 {
        let t = tick as f64 / 120.0;
        let before = anim.rasterizations;
        let q = anim
            .frame_quad(&mut atlas, ptr, (32, 32.0), [0.0, 0.0], Facing::Upright, 1.0, AnimRate::DISPLAY_RATE, t, 0.0, 1)
            .expect("display-rate 120hz tick");
        assert_eq!(q.state, AnimState::Moving);
        assert_eq!(anim.rasterizations - before, 1, "120 Hz tick {tick} must rasterize exactly once");
        if q.changed {
            assert_ne!(q.quad.uv, prev_uv);
            prev_uv = q.quad.uv;
            flips += 1;
        }
        assert_eq!(read_atlas_slot(&atlas, q.quad, 32), fast.render_test(32, t).0);
        atlas.upload_gen += 1;
    }
    assert!(flips >= 4, "fast spinner at 120 Hz should flip UV across distinct ticks (flips={flips})");

    // 2. Slow opacity ramp at DISPLAY_RATE: ticks with identical quantized coverage bytes MUST
    //    return changed == false, keep UV unchanged, and leave atlas.dirty untouched.
    let slow = compile_anim(SLOW_OPACITY_SVG, 24.0);
    let mut anim_slow = AnimatedIcons::default();
    let sptr = IconCacheKey::Static(0x5102usize);
    assert!(anim_slow.insert_plan(sptr, slow));
    let mut atlas_slow = Atlas::new();

    let sq0 = anim_slow
        .frame_quad(&mut atlas_slow, sptr, (24, 24.0), [0.0, 0.0], Facing::Upright, 1.0, AnimRate::DISPLAY_RATE, 0.0, 0.0, 1)
        .expect("slow display-rate t=0");
    assert_eq!(sq0.state, AnimState::Moving);
    assert!(sq0.changed);
    atlas_slow.upload_gen = 1;
    atlas_slow.dirty = None;
    for p in &mut atlas_slow.pages {
        p.dirty = None;
    }

    // One 120 Hz tick (8.33 ms) on a 10 s 0.50->0.54 ramp changes alpha by ~0.000033 (< 1/255).
    let sq1 = anim_slow
        .frame_quad(&mut atlas_slow, sptr, (24, 24.0), [0.0, 0.0], Facing::Upright, 1.0, AnimRate::DISPLAY_RATE, 1.0 / 120.0, 0.0, 1)
        .expect("slow display-rate unchanged tick");
    assert_eq!(sq1.state, AnimState::Moving);
    assert!(!sq1.changed, "unchanged quantized pixels must skip atlas write and UV flip");
    assert_eq!(sq1.quad.uv, sq0.quad.uv, "UV must stay unchanged when coverage matches");
    assert!(atlas_slow.dirty.is_none() && atlas_slow.pages.iter().all(|p| p.dirty.is_none()), "atlas must stay clean");

    // In-place path skips writes identically on unchanged coverage.
    let sq2 = anim_slow
        .frame_quad_in_place(atlas_slow.in_place(), sptr, (24, 24.0), [0.0, 0.0], Facing::Upright, 1.0, AnimRate::DISPLAY_RATE, 2.0 / 120.0, 0.0, 1)
        .expect("slow display-rate in-place unchanged tick");
    assert_eq!(sq2.state, AnimState::Moving);
    assert!(!sq2.changed);
    assert_eq!(sq2.quad.uv, sq0.quad.uv);
    assert!(atlas_slow.dirty.is_none() && atlas_slow.pages.iter().all(|p| p.dirty.is_none()));
}

#[test]
fn display_rate_preserves_flat_holds_finish_and_coexists_with_capped_rate_on_same_icon() {
    // 1. Flat hold [0, 0.2s] -> active Moving [0.2, 0.4s] -> Finished (>= 0.4s) under DISPLAY_RATE.
    let hold = compile_anim(FINITE_HOLD_SVG, 24.0);
    let mut anim = AnimatedIcons::default();
    let ptr = IconCacheKey::Static(0x5201usize);
    assert!(anim.insert_plan(ptr, hold));
    let mut atlas = Atlas::new();

    let q_hold = anim
        .frame_quad(&mut atlas, ptr, (24, 24.0), [0.0, 0.0], Facing::Upright, 1.0, AnimRate::DISPLAY_RATE, 0.0, 0.0, 3)
        .expect("hold");
    match q_hold.state {
        AnimState::WaitingUntil(w) => assert!((w - 0.2).abs() < 1e-4, "hold must still sleep until 0.2, got {w}"),
        other => panic!("expected WaitingUntil(0.2) during flat hold, got {other:?}"),
    }
    atlas.upload_gen = 1;

    let q_move = anim
        .frame_quad(&mut atlas, ptr, (24, 24.0), [0.0, 0.0], Facing::Upright, 1.0, AnimRate::DISPLAY_RATE, 0.25, 0.0, 3)
        .expect("active segment");
    assert_eq!(q_move.state, AnimState::Moving, "active ramp under DISPLAY_RATE must return Moving");
    atlas.upload_gen = 2;

    let q_done = anim
        .frame_quad(&mut atlas, ptr, (24, 24.0), [0.0, 0.0], Facing::Upright, 1.0, AnimRate::DISPLAY_RATE, 0.45, 0.0, 3)
        .expect("finished");
    assert_eq!(q_done.state, AnimState::Finished, "completed finite icon must still report Finished");

    // 2. Two instances of the same indefinite icon at 30 Hz and DISPLAY_RATE must not alias slots.
    let fast = compile_anim(FAST_SPINNER_SVG, 24.0);
    let fptr = IconCacheKey::Static(0x5202usize);
    assert!(anim.insert_plan(fptr, fast));
    let q_30 = anim
        .frame_quad(&mut atlas, fptr, (24, 24.0), [0.0, 0.0], Facing::Upright, 1.0, AnimRate::ICON_DEFAULT, 0.0, 0.0, 10)
        .expect("30hz");
    let q_disp = anim
        .frame_quad(&mut atlas, fptr, (24, 24.0), [0.0, 0.0], Facing::Upright, 1.0, AnimRate::DISPLAY_RATE, 0.0, 0.0, 11)
        .expect("display-rate");
    assert!(matches!(q_30.state, AnimState::WaitingUntil(_)), "30 Hz instance stays timer-paced");
    assert_eq!(q_disp.state, AnimState::Moving, "DISPLAY_RATE instance must not inherit 30 Hz WaitingUntil");
    assert_ne!(q_30.quad.uv, q_disp.quad.uv, "distinct rates must own independent slot pairs");
}

#[test]
fn controlled_playback_play_pause_reverse_loops_seek_reduced_motion_and_rate_composition() {
    // Non-cyclic opacity ramp with repeatCount="indefinite" (tests hold_end at progress=1.0 & PingPong apex).
    const RAMP_INDEF_SVG: &str = r#"<rect x="2" y="2" width="20" height="20" fill="currentColor"><animate attributeName="opacity" values="0.1;1.0" dur="0.5s" repeatCount="indefinite"/></rect>"#;

    let plan = compile_anim(RAMP_INDEF_SVG, 24.0);
    let (cov_start, _) = plan.render_test(24, 0.0);
    let (cov_mid, _) = plan.render_test(24, 0.25);
    assert_ne!(cov_start, cov_mid, "ramp coverage must change over time");

    let mut anim = AnimatedIcons::default();
    let ptr = IconCacheKey::Static(0x6100usize);
    assert!(anim.insert_plan(ptr, plan));
    assert_eq!(anim.clip_info(ptr), Some((0.5, true)));
    let mut atlas = Atlas::new();

    // 1. Explicit progress(0.0 / 0.5 / 1.0) and seconds(0.25) stay Finished with zero wakes.
    let mut clock = PlaybackClock::new();
    let pb0 = AnimPlayback::progress(0.0);
    clock.advance(pb0, 0.5, true, 0.0, false);
    let q0 = anim
        .frame_quad_controlled(
            &mut atlas,
            ptr,
            (24, 24.0),
            [0.0, 0.0],
            Facing::Upright,
            1.0,
            AnimRate::ICON_DEFAULT,
            0.0,
            0.0,
            PlaybackInput { playback: pb0, clock, reduced_motion: false },
            101,
        )
        .expect("progress 0");
    assert_eq!(q0.state, AnimState::Finished);
    let cov0 = anim.slots.values().find(|e| e.last_playback == pb0).unwrap().last_cov.clone();
    assert_eq!(cov0, cov_start);

    atlas.upload_gen = 1;
    let pb_half = AnimPlayback::progress(0.5);
    clock.advance(pb_half, 0.5, true, 0.0, false);
    let q_half = anim
        .frame_quad_controlled(
            &mut atlas,
            ptr,
            (24, 24.0),
            [0.0, 0.0],
            Facing::Upright,
            1.0,
            AnimRate::ICON_DEFAULT,
            0.0,
            0.0,
            PlaybackInput { playback: pb_half, clock, reduced_motion: false },
            101,
        )
        .expect("progress 0.5");
    assert_eq!(q_half.state, AnimState::Finished);
    assert!(q_half.changed, "progress seek must flip atlas slot");
    assert_ne!(q_half.quad.uv, q0.quad.uv);
    let cov_half = anim.slots.values().find(|e| e.last_playback == pb_half).unwrap().last_cov.clone();
    assert_eq!(cov_half, cov_mid);

    // progress(1.0) on an indefinite ramp must hold u = 1.0 (full opacity) instead of wrapping to 0.1.
    atlas.upload_gen = 2;
    let pb_end = AnimPlayback::progress(1.0);
    clock.advance(pb_end, 0.5, true, 0.0, false);
    let q_end = anim
        .frame_quad_controlled(
            &mut atlas,
            ptr,
            (24, 24.0),
            [0.0, 0.0],
            Facing::Upright,
            1.0,
            AnimRate::ICON_DEFAULT,
            0.0,
            0.0,
            PlaybackInput { playback: pb_end, clock, reduced_motion: true },
            101,
        )
        .expect("progress 1.0 under reduced motion");
    assert_eq!(q_end.state, AnimState::Finished);
    assert!(q_end.changed, "progress(1.0) must be honored under reduced motion and differ from 0.5");
    let cov_end = anim.slots.values().find(|e| e.last_playback == pb_end).unwrap().last_cov.clone();
    let max_start = cov_start.iter().copied().max().unwrap();
    let max_end = cov_end.iter().copied().max().unwrap();
    assert!(max_end > max_start * 4, "progress(1.0) must evaluate end opacity 1.0, not wrapped 0.1 ({max_end} vs {max_start})");

    // 2. Reverse Once at 2x speed with capped 30 Hz AnimRate probes backward and finishes at 0.0.
    let mut rev_clock = PlaybackClock::new();
    let rev_pb = AnimPlayback::play().once().speed(-2.0);
    rev_clock.advance(rev_pb, 0.5, true, 1.0, false);
    let qr0 = anim
        .frame_quad_controlled(
            &mut atlas,
            ptr,
            (24, 24.0),
            [0.0, 0.0],
            Facing::Upright,
            1.0,
            AnimRate::ICON_DEFAULT,
            1.0,
            0.0,
            PlaybackInput { playback: rev_pb, clock: rev_clock, reduced_motion: false },
            102,
        )
        .expect("reverse start");
    match qr0.state {
        AnimState::WaitingUntil(w) => assert!((w - (1.0 + 1.0 / 30.0)).abs() < 1e-4, "expected 30 Hz reverse wake, got {w}"),
        other => panic!("expected WaitingUntil for 30 Hz reverse playback, got {other:?}"),
    }
    atlas.upload_gen = 3;
    rev_clock.advance(rev_pb, 0.5, true, 1.3, false);
    let qr_done = anim
        .frame_quad_controlled(
            &mut atlas,
            ptr,
            (24, 24.0),
            [0.0, 0.0],
            Facing::Upright,
            1.0,
            AnimRate::ICON_DEFAULT,
            1.3,
            0.0,
            PlaybackInput { playback: rev_pb, clock: rev_clock, reduced_motion: false },
            102,
        )
        .expect("reverse end");
    assert_eq!(qr_done.state, AnimState::Finished, "2x reverse over 0.5s clip must finish by +0.3s");

    // 3. PingPong with DISPLAY_RATE returns Moving and bounces continuously.
    let mut pp_clock = PlaybackClock::new();
    let pp_pb = AnimPlayback::play().ping_pong();
    pp_clock.advance(pp_pb, 0.5, true, 0.0, false);
    let qpp0 = anim
        .frame_quad_controlled(
            &mut atlas,
            ptr,
            (24, 24.0),
            [0.0, 0.0],
            Facing::Upright,
            1.0,
            AnimRate::DISPLAY_RATE,
            0.0,
            0.0,
            PlaybackInput { playback: pp_pb, clock: pp_clock, reduced_motion: false },
            103,
        )
        .expect("ping pong display rate");
    assert_eq!(qpp0.state, AnimState::Moving, "PingPong + DISPLAY_RATE must return Moving");

    // 4. Default AUTO lockstep icon on the same icon_ptr uses scope=0 and never aliases controlled slots.
    let q_auto = anim
        .frame_quad(&mut atlas, ptr, (24, 24.0), [0.0, 0.0], Facing::Upright, 1.0, AnimRate::ICON_DEFAULT, 0.0, 0.0, 101)
        .expect("auto lockstep");
    assert_ne!(q_auto.quad.uv, q_end.quad.uv, "AUTO lockstep must not alias controlled instance on same scope_id");
}
const ALL_OPS_ANIM_SVG: &str = r#"<svg viewBox="0 0 24 24">
  <g>
    <animateTransform attributeName="transform" type="rotate" from="0 12 12" to="360 12 12" dur="1s" repeatCount="indefinite"/>
    <ellipse cx="12" cy="12" rx="6" ry="3" fill="currentColor"/>
    <ellipse cx="12" cy="12" rx="7" ry="5" fill="none" stroke="currentColor" stroke-width="2" stroke-linejoin="miter"/>
    <path d="M3 12 L7 11 Q12 3 17 11 C19 15 10 20 5 16 A6 4 0 0 1 18 9" fill="none" stroke="currentColor" stroke-width="0.5"/>
    <path d="M5 5 L12 5 L12 9 L9 9 L9 12 L5 12 Z" fill="currentColor"/>
  </g>
</svg>"#;

#[test]
fn steady_state_animation_reuses_scratch_and_shrinks_to_zero_on_idle() {
    use super::super::area;

    area::shrink_idle_scratch();
    assert_eq!(area::scratch_retained_bytes(), 0, "TLS scratch must start at 0 B after idle shrink");

    let plan = compile_anim(ALL_OPS_ANIM_SVG, 24.0);
    let px = 32u32;
    let len = (px * px) as usize;
    let mut acc = vec![0u8; len];
    let mut buf = vec![0xA5u8; len];
    let mut pool = LayerPool::default();
    let mut overrides = Vec::new();
    let mut scopes = Vec::with_capacity(parse::MAX_DEPTH);

    // Warm up across a full 32-frame cycle so every per-angle buffer reaches steady-state capacity.
    for i in 0..32 {
        let t = i as f64 / 32.0;
        plan.render_into(px, px as f32, Point::new(0.0, 0.0), 1.0, t, t, &mut acc, &mut buf, &mut pool, &mut overrides, &mut scopes);
    }
    let warm_bytes = area::scratch_retained_bytes();
    assert!(warm_bytes > 0, "expected nonzero retained TLS scratch after warmup");
    let warm_snap = area::scratch_snapshot();
    assert!(
        warm_snap.iter().filter(|&&(_, cap)| cap > 0).count() >= 22,
        "expected pooled TLS scratch vectors (including tess ring/candidate buffers) to be populated, got {warm_snap:?}"
    );
    let buf_snap = (buf.as_ptr(), buf.capacity());
    let acc_snap = (acc.as_ptr(), acc.capacity());

    // Steady-state 32 frames: every pooled `rune-text` TLS scratch buffer and frame scratch keeps
    // its pointer and capacity (non-convex paths still delegate to `rune-svg::aaa::fill`, which
    // owns its own internal vectors), and reused poisoned `buf` never leaks stale bytes outside
    // dirty rects.
    for i in 0..32 {
        let t = i as f64 / 32.0;
        buf.fill(0xA5);
        plan.render_into(px, px as f32, Point::new(0.0, 0.0), 1.0, t, t, &mut acc, &mut buf, &mut pool, &mut overrides, &mut scopes);
        assert_eq!(area::scratch_snapshot(), warm_snap, "TLS scratch reallocated on frame {i}");
        assert_eq!((buf.as_ptr(), buf.capacity()), buf_snap, "scratch buf reallocated on frame {i}");
        assert_eq!((acc.as_ptr(), acc.capacity()), acc_snap, "acc buf reallocated on frame {i}");
        let (fresh, _) = plan.render_test(px, t);
        assert_eq!(acc, fresh, "stale scratch byte leaked on frame {i}");
    }

    // AnimatedIcons driver also keeps `scratch_cov` and `scratch_buf` stable across 32 frames.
    let mut anim = AnimatedIcons::default();
    let key = IconCacheKey::Static(0xBEEFusize);
    assert!(anim.insert_plan(key, plan));
    let mut atlas = Atlas::new();
    for i in 0..32 {
        atlas.upload_gen = (i + 1) as u64;
        let t = i as f64 / 32.0;
        anim.frame_quad(&mut atlas, key, (px, px as f32), [0.0, 0.0], Facing::Upright, 1.0, AnimRate::DISPLAY_RATE, t, 0.0, 1)
            .expect("warmup quad");
    }
    let anim_cov_snap = (anim.scratch_cov.as_ptr(), anim.scratch_cov.capacity());
    let anim_buf_snap = (anim.scratch_buf.as_ptr(), anim.scratch_buf.capacity());
    for i in 0..32 {
        atlas.upload_gen = (33 + i) as u64;
        let t = 1.0 + i as f64 / 32.0;
        anim.frame_quad(&mut atlas, key, (px, px as f32), [0.0, 0.0], Facing::Upright, 1.0, AnimRate::DISPLAY_RATE, t, 0.0, 1)
            .expect("steady quad");
        assert_eq!((anim.scratch_cov.as_ptr(), anim.scratch_cov.capacity()), anim_cov_snap, "scratch_cov moved on frame {i}");
        assert_eq!((anim.scratch_buf.as_ptr(), anim.scratch_buf.capacity()), anim_buf_snap, "scratch_buf moved on frame {i}");
    }

    // Idle rest drops all retained TLS scratch back to 0 B.
    area::shrink_idle_scratch();
    assert_eq!(area::scratch_retained_bytes(), 0, "TLS scratch must drop to 0 B after shrink_idle_scratch");
    assert!(area::scratch_snapshot().iter().all(|&(_, cap)| cap == 0), "all TLS capacities must be 0 after shrink_idle_scratch");
}
