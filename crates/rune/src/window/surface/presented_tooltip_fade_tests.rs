//! End-to-end `Presented` + `Gate::QuietTimer` tooltip fade regression tests (`#7987`):
//! overlay-only tooltip fade repaints must advance `paint_count()` so `Presented::digest_for`
//! never serves a stale cached digest, and `Presented::runtime_idle` must stay `false` mid-fade
//! (including under 120 Hz mid-vblank `next_tick`) while resting cleanly once settled or cleared.

use std::time::Duration;

use super::super::pacing::timer_wants_frame_core;
use super::*;
use crate::render::KIND_RECT;
use crate::{Color, Cx, El, Env, HelpLook, Runtime, col, el};

fn config() -> rune_gpu::SurfaceConfiguration {
    rune_gpu::SurfaceConfiguration {
        usage: rune_gpu::TextureUsages::RENDER_ATTACHMENT,
        format: rune_gpu::TextureFormat::Bgra8UnormSrgb,
        width: 400,
        height: 200,
        present_mode: rune_gpu::PresentMode::AutoVsync,
        desired_maximum_frame_latency: 2,
        alpha_mode: rune_gpu::CompositeAlphaMode::Opaque,
        view_formats: vec![],
        color_space: Default::default(),
    }
}

/// Simulates the GPU renderer consuming pending glyph/image atlas uploads when a frame presents.
fn simulate_gpu_upload<S: 'static>(rt: &mut Runtime<S>) {
    let core = rt.core_mut();
    let _ = core.text.atlas.take_fills();
    core.text.atlas.dirty = None;
    for p in &mut core.text.atlas.pages {
        p.dirty = None;
    }
    for p in &mut core.images.pages {
        p.dirty = None;
    }
}

#[test]
fn presented_quiet_timer_tooltip_fade_enter_settle_rest_and_exit() {
    fn view(_: &(), cx: &mut Cx<()>) -> El {
        cx.help_look(HelpLook::system(false).delay(0.7).fade(0.1, 0.1, 1.0));
        col().key("root").size(400.0, 200.0).child(
            el().key("btn")
                .size(160.0, 32.0)
                .fill(Color { r: 0.2, g: 0.3, b: 0.4, a: 1.0 })
                .help("Fading tooltip"),
        )
    }

    let mut rt = Runtime::new((), view, (400.0, 200.0), Env::new(false, 1.0));
    rt.set_live_visible(true);
    let cfg = config();
    let ps = PresentedSurface { swap: 1, has_alpha: false, corners: 0.0 };
    let mut presented: Option<Presented> = None;
    let wall_start = crate::time::now();

    let check_idle_120hz = |rt: &mut Runtime<()>, moving: bool| -> (bool, bool) {
        rt.wall_start = Some(wall_start);
        let now = wall_start + Duration::from_secs_f64(rt.clock);
        let next_tick = Some(now + Duration::from_millis(6));
        let timer_wants = timer_wants_frame_core(rt.core(), next_tick);
        let idle = Presented::runtime_idle(rt.core(), moving, next_tick);
        rt.wall_start = None;
        (timer_wants, idle)
    };
    let card_alpha = |rt: &Runtime<()>, base_len: usize| -> Option<f32> {
        rt.instances[base_len..]
            .iter()
            .find(|inst| inst.params[1] == KIND_RECT)
            .map(|inst| inst.fill[3])
    };

    // 1. Initial resting frame and hover-wait frame before the 0.7 s delay elapses.
    assert!(!rt.frame(0.0));
    assert!(!rt.core().tooltip_fading());
    let base_len = rt.instances.len();
    simulate_gpu_upload(&mut rt);
    assert!(Presented::settle_with_policy(
        &mut presented,
        rt.core(),
        &cfg,
        ps,
        false,
        None,
        true,
        false,
        true,
    ));
    assert!(Presented::is_valid(&presented));

    rt.pointer_move(40.0, 16.0);
    assert!(!rt.frame(0.01));
    assert!(rt.help_tooltip().is_none());
    assert!(!rt.core().tooltip_fading());
    simulate_gpu_upload(&mut rt);
    assert!(Presented::settle_with_policy(
        &mut presented,
        rt.core(),
        &cfg,
        ps,
        false,
        None,
        true,
        false,
        true,
    ));
    assert!(Presented::is_valid(&presented));

    // 2. Delay elapses: tooltip opens at alpha 0.0 while keeping RuntimeCore::animating == false.
    let open_anim = rt.frame(0.70);
    assert!(!open_anim, "tooltip fade must not set RuntimeCore::animating = true");
    assert_eq!(rt.help_tooltip().map(|(t, _)| t), Some("Fading tooltip"));
    assert!(rt.core().tooltip_fading(), "opening frame must report tooltip_fading()");
    let mut prev_alpha = card_alpha(&rt, base_len).expect("tooltip card rect");
    assert!(prev_alpha.abs() < 1e-6, "opening frame starts at alpha 0.0, got {prev_alpha}");
    {
        let p = presented.as_ref().unwrap();
        assert!(!p.unchanged_surface(rt.core(), &cfg, ps, false, None));
        assert!(!p.unchanged_tick_surface_with(rt.core(), &cfg, ps, false));
    }
    let (timer_wants_open, idle_120hz_open) = check_idle_120hz(&mut rt, false);
    assert!(!timer_wants_open, "120 Hz mid-vblank (now + 6 ms) precedes 8.33 ms RESUME_STEP fade wake");
    assert!(!idle_120hz_open, "runtime_idle must be false mid-fade under 120 Hz next_tick");
    assert!(!Presented::runtime_idle(rt.core(), false, None));
    simulate_gpu_upload(&mut rt);
    assert!(!Presented::settle_with_policy(
        &mut presented,
        rt.core(),
        &cfg,
        ps,
        false,
        None,
        true,
        false,
        true,
    ));
    assert!(Presented::has_shown(&presented));
    // Re-arm valid so Gate::QuietTimer unchanged_surface exercises digest_for() alongside
    // unchanged_tick_surface_with() on the next overlay-only fade step.
    Presented::mark_valid(&mut presented);

    // 3. Enter fade steps: overlay-only repaints keep build_gen constant, increment paint_count()
    //    by 1, advance fill[3] monotonically, fail both unchanged checks, and stay non-idle.
    let build_gen_open = rt.tree.build_gen;
    let tip_len = rt.instances.len();
    assert!(tip_len > base_len);

    for step in 1..=11u64 {
        let paint_before = rt.core().paint_count();
        let step_anim = rt.frame(1.0 / 120.0);
        assert!(!step_anim, "step {step}: tooltip fade must keep RuntimeCore::animating = false");
        assert_eq!(rt.tree.build_gen, build_gen_open, "step {step}: fade must skip full build()");
        assert_eq!(
            rt.core().paint_count(),
            paint_before + 1,
            "step {step}: overlay-only tooltip fade must increment paint_count() by 1",
        );
        assert_eq!(rt.instances.len(), tip_len, "step {step}: instance count stays constant");
        assert!(rt.core().tooltip_fading(), "step {step}: tooltip must remain fading");

        let alpha = card_alpha(&rt, base_len).expect("tooltip card rect");
        assert!(
            alpha > prev_alpha && alpha < 1.0,
            "step {step}: card fill[3] must rise monotonically in (0, 1): prev={prev_alpha}, cur={alpha}",
        );
        prev_alpha = alpha;

        {
            let p = presented.as_ref().unwrap();
            assert!(
                !p.unchanged_surface(rt.core(), &cfg, ps, false, None),
                "step {step}: Gate::QuietTimer unchanged_surface must return false mid-fade",
            );
            assert!(
                !p.unchanged_tick_surface_with(rt.core(), &cfg, ps, false),
                "step {step}: unchanged_tick_surface_with must return false mid-fade",
            );
        }

        let (timer_wants, idle_120hz) = check_idle_120hz(&mut rt, false);
        if step == 1 || step == 3 {
            assert!(!timer_wants, "step {step}: 120 Hz mid-vblank precedes fade wake deadline");
        }
        assert!(!idle_120hz, "step {step}: runtime_idle must be false under 120 Hz next_tick");
        assert!(!Presented::runtime_idle(rt.core(), false, None));
        simulate_gpu_upload(&mut rt);
        assert!(!Presented::settle_with_policy(
            &mut presented,
            rt.core(),
            &cfg,
            ps,
            false,
            None,
            true,
            false,
            true,
        ));
        Presented::mark_valid(&mut presented);
    }

    // 4. Landing frame: alpha reaches 1.0, both unchanged checks still return false so the final
    //    opaque frame presents, then tooltip_fading() clears and settle returns idle == true.
    let paint_before_land = rt.core().paint_count();
    assert!(!rt.frame(0.01));
    assert_eq!(rt.tree.build_gen, build_gen_open, "landing frame stays overlay-only");
    assert_eq!(rt.core().paint_count(), paint_before_land + 1);
    let landed_alpha = card_alpha(&rt, base_len).expect("landed tooltip card rect");
    assert!(landed_alpha > prev_alpha && (landed_alpha - 1.0).abs() < 1e-6, "landed alpha={landed_alpha}");
    {
        let p = presented.as_ref().unwrap();
        assert!(!p.unchanged_surface(rt.core(), &cfg, ps, false, None));
        assert!(!p.unchanged_tick_surface_with(rt.core(), &cfg, ps, false));
    }
    assert!(!rt.core().tooltip_fading(), "landing frame clears tooltip_fading()");
    assert_eq!(rt.core().motion_wake_deadline(), None, "landing frame leaves zero stale motion wake");
    assert_eq!(rt.wake_deadline(), None);
    let (timer_wants_land, idle_120hz_land) = check_idle_120hz(&mut rt, false);
    assert!(!timer_wants_land);
    assert!(idle_120hz_land, "settled tooltip must allow idle under 120 Hz next_tick");
    simulate_gpu_upload(&mut rt);
    assert!(Presented::settle_with_policy(
        &mut presented,
        rt.core(),
        &cfg,
        ps,
        false,
        None,
        true,
        false,
        true,
    ));
    assert!(Presented::is_valid(&presented));

    // 5. Resting frame after settle: zero-patch idle skip (paint_count unchanged) + unchanged == true.
    let paint_rest = rt.core().paint_count();
    let skips_rest = rt.core().idle_skip_counts().0;
    assert!(!rt.frame(1.0 / 60.0));
    assert_eq!(rt.tree.build_gen, build_gen_open);
    assert_eq!(rt.core().paint_count(), paint_rest, "resting tooltip must not bump paint_count()");
    assert_eq!(rt.core().idle_skip_counts().0, skips_rest + 1);
    assert!(!rt.core().tooltip_fading());
    assert!(Presented::runtime_idle(rt.core(), false, None));
    assert!(check_idle_120hz(&mut rt, false).1);
    {
        let p = presented.as_ref().unwrap();
        assert!(p.unchanged_surface(rt.core(), &cfg, ps, false, None));
        assert!(p.unchanged_tick_surface_with(rt.core(), &cfg, ps, false));
    }

    // 6. Pointer leaves: exit fade stays non-idle and returns unchanged == false on every fade-out
    //    step down to the clear frame, then settles back to idle == true.
    rt.pointer_move(380.0, 180.0);
    assert!(!rt.frame(1.0 / 60.0));
    assert!(rt.help_tooltip().is_none());
    assert!(rt.core().tooltip_fading(), "exit fade must report tooltip_fading()");
    let (timer_wants_exit0, idle_120hz_exit0) = check_idle_120hz(&mut rt, false);
    assert!(!timer_wants_exit0);
    assert!(!idle_120hz_exit0);
    simulate_gpu_upload(&mut rt);
    assert!(!Presented::settle_with_policy(
        &mut presented,
        rt.core(),
        &cfg,
        ps,
        false,
        None,
        true,
        false,
        true,
    ));
    Presented::mark_valid(&mut presented);

    let build_gen_exit = rt.tree.build_gen;
    let mut prev_exit_alpha = card_alpha(&rt, base_len).expect("leaving tooltip card rect");

    for step in 1..=11u64 {
        let paint_before = rt.core().paint_count();
        assert!(!rt.frame(1.0 / 120.0));
        assert_eq!(rt.tree.build_gen, build_gen_exit, "exit step {step}: stays overlay-only");
        assert_eq!(rt.core().paint_count(), paint_before + 1);
        assert!(rt.core().tooltip_fading(), "exit step {step}: still fading out");
        let alpha = card_alpha(&rt, base_len).expect("leaving tooltip card rect");
        assert!(
            alpha < prev_exit_alpha && alpha > 0.0,
            "exit step {step}: fill[3] must fall monotonically in (0, 1): prev={prev_exit_alpha}, cur={alpha}",
        );
        prev_exit_alpha = alpha;
        {
            let p = presented.as_ref().unwrap();
            assert!(!p.unchanged_surface(rt.core(), &cfg, ps, false, None));
            assert!(!p.unchanged_tick_surface_with(rt.core(), &cfg, ps, false));
        }
        assert!(!Presented::runtime_idle(rt.core(), false, None));
        assert!(!check_idle_120hz(&mut rt, false).1);
        simulate_gpu_upload(&mut rt);
        assert!(!Presented::settle_with_policy(
            &mut presented,
            rt.core(),
            &cfg,
            ps,
            false,
            None,
            true,
            false,
            true,
        ));
        Presented::mark_valid(&mut presented);
    }

    // Final clear frame: leaving tooltip disappears, unchanged == false, then idle == true.
    let paint_before_clear = rt.core().paint_count();
    assert!(!rt.frame(0.01));
    assert_eq!(rt.tree.build_gen, build_gen_exit, "exit clear frame stays overlay-only");
    assert_eq!(rt.core().paint_count(), paint_before_clear + 1);
    assert_eq!(rt.instances.len(), base_len);
    assert!(card_alpha(&rt, base_len).is_none());
    {
        let p = presented.as_ref().unwrap();
        assert!(!p.unchanged_surface(rt.core(), &cfg, ps, false, None));
        assert!(!p.unchanged_tick_surface_with(rt.core(), &cfg, ps, false));
    }
    assert!(!rt.core().tooltip_fading());
    assert_eq!(rt.core().motion_wake_deadline(), None);
    assert_eq!(rt.wake_deadline(), None);
    assert!(check_idle_120hz(&mut rt, false).1);
    simulate_gpu_upload(&mut rt);
    assert!(Presented::settle_with_policy(
        &mut presented,
        rt.core(),
        &cfg,
        ps,
        false,
        None,
        true,
        false,
        true,
    ));
    assert!(Presented::is_valid(&presented));
}
