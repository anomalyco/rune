#[cfg(not(target_arch = "wasm32"))]
use std::time::Duration;

#[cfg(not(target_arch = "wasm32"))]
use super::*;

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn sustained_unfocus_releases_retained_damage_and_spare_layers_and_recovers_on_refocus() {
    let Some(gpu) = Gpu::test_headless_or_noop() else { return };
    fn view(layer_on: &bool, _: &mut Cx<bool>) -> El {
        let mut root = el()
            .w_full()
            .h_full()
            .fill(Color { r: 0.1, g: 0.1, b: 0.12, a: 1.0 })
            .child(el().absolute(8.0, 8.0).size(24.0, 24.0).fill(Color { r: 0.2, g: 0.6, b: 0.9, a: 1.0 }));
        if *layer_on {
            // An opaque-parent container with overlapping painted children isolates into a real
            // offscreen layer target (`runtime/paint/build.rs`), parking a spare when hidden.
            root = root.child(
                el().absolute(4.0, 4.0)
                    .size(40.0, 40.0)
                    .opacity(0.6)
                    .child(el().absolute(0.0, 0.0).size(24.0, 24.0).fill(Color { r: 0.8, g: 0.3, b: 0.2, a: 1.0 }))
                    .child(el().absolute(10.0, 10.0).size(24.0, 24.0).fill(Color { r: 0.2, g: 0.8, b: 0.4, a: 1.0 })),
            );
        }
        root
    }

    let size = (64u32, 64u32);
    let mut rt = Runtime::new(true, view, (size.0 as f32, size.1 as f32), Env::new(true, 1.0));
    rt.frame(0.0);
    let mut renderer = Renderer::new(&gpu.device, OFFSCREEN_FORMAT);
    let tex = gpu.device.create_texture(&rune_gpu::TextureDescriptor {
        label: Some("unfocus-retained-target"),
        size: rune_gpu::Extent3d { width: size.0, height: size.1, depth_or_array_layers: 1 },
        mip_level_count: 1,
        sample_count: 1,
        dimension: rune_gpu::TextureDimension::D2,
        format: OFFSCREEN_FORMAT,
        usage: rune_gpu::TextureUsages::RENDER_ATTACHMENT | rune_gpu::TextureUsages::COPY_DST,
        view_formats: &[],
    });
    let tex_view = tex.create_view(&Default::default());

    let draw_armed = |renderer: &mut Renderer, rt: &mut Runtime<bool>| {
        let clear = rt.clear_color();
        renderer.prepare_ui(&gpu.device, &gpu.queue, &mut rt.text.atlas, &rt.instances, size);
        renderer.arm_damage_culled(
            &gpu.device,
            &gpu.queue,
            &rt.instances,
            &[[4, 4, 32, 32]],
            clear,
            size,
            OFFSCREEN_FORMAT,
            true,
        );
        let mut enc = renderer.create_command_encoder(&gpu.device, &Default::default());
        renderer.draw(&mut enc, &tex_view, clear);
        let drawn = renderer.damage_drawn();
        renderer.submit_tracked(&gpu.queue, enc);
        drawn
    };

    // Frame 1: allocate a real isolated layer target, then hide it so a spare layer parks.
    renderer.prepare_ui(&gpu.device, &gpu.queue, &mut rt.text.atlas, &rt.instances, size);
    assert!(
        renderer.layers_fx().targets.iter().any(Option::is_some),
        "overlapping children under opacity(0.6) must allocate an isolated layer target",
    );
    rt.update(|on, tx| {
        *on = false;
        tx.instant();
    });
    rt.frame(0.0);
    renderer.prepare_ui(&gpu.device, &gpu.queue, &mut rt.text.atlas, &rt.instances, size);
    assert!(renderer.spare_layers() > 0, "hiding isolated layer must park a spare layer before unfocus");

    assert_eq!(draw_armed(&mut renderer, &mut rt), Ok(KeptDraw::Whole));
    assert_eq!(draw_armed(&mut renderer, &mut rt), Ok(KeptDraw::Whole));
    assert_eq!(draw_armed(&mut renderer, &mut rt), Ok(KeptDraw::Partial));
    assert!(renderer.has_retained_damage());
    assert!(renderer.spare_layers() > 0);

    let t0 = crate::time::now();
    // Brief unfocus (< 2 s): keeps retained_damage and warm spare layers.
    assert!(!renderer.core.set_window_focused_at(false, t0));
    assert!(!renderer.core.trim_unfocused_resources(t0 + Duration::from_millis(1_999)));
    assert!(renderer.has_retained_damage());
    assert!(renderer.spare_layers() > 0);

    // Regaining focus before 2 s cancels the unfocus release timer cleanly.
    assert!(!renderer.core.set_window_focused_at(true, t0 + Duration::from_millis(1_500)));
    assert!(!renderer.core.trim_unfocused_resources(t0 + Duration::from_millis(3_500)));
    assert!(renderer.has_retained_damage());

    // Sustained unfocus (>= 2 s): releases both retained_damage and spare layers.
    let t1 = t0 + Duration::from_millis(3_600);
    assert!(!renderer.core.set_window_focused_at(false, t1));
    assert!(renderer.core.trim_unfocused_resources(t1 + UNFOCUSED_RETAINED_RELEASE_AFTER));
    assert!(!renderer.has_retained_damage(), "sustained unfocus >= 2 s must release retained_damage");
    assert_eq!(renderer.spare_layers(), 0, "sustained unfocus >= 2 s must release spare layers");
    assert!(matches!(lock(&renderer.damage).retained, RetainedState::ColdUnfocused { .. }));

    // Explicit release / format invalidation while unfocused preserves ColdUnfocused.
    renderer.release_damage_copy();
    assert!(matches!(lock(&renderer.damage).retained, RetainedState::ColdUnfocused { .. }));
    assert!(draw_armed(&mut renderer, &mut rt).is_err());
    assert!(!renderer.has_retained_damage());

    // Regaining focus resets to Cold and re-primes cleanly in two frames.
    assert!(!renderer.core.set_window_focused_at(true, t1 + Duration::from_secs(5)));
    assert!(matches!(lock(&renderer.damage).retained, RetainedState::Cold));
    assert_eq!(draw_armed(&mut renderer, &mut rt), Ok(KeptDraw::Whole));
    assert_eq!(draw_armed(&mut renderer, &mut rt), Ok(KeptDraw::Whole));
    assert_eq!(draw_armed(&mut renderer, &mut rt), Ok(KeptDraw::Partial));
    assert!(renderer.has_retained_damage());
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn unfocused_high_cadence_partial_reclaims_spare_layers_while_keeping_retained_damage() {
    let Some(gpu) = Gpu::test_headless_or_noop() else {
        return;
    };
    fn view(layer_on: &bool, _: &mut Cx<bool>) -> El {
        let mut root = el()
            .w_full()
            .h_full()
            .fill(Color {
                r: 0.1,
                g: 0.1,
                b: 0.12,
                a: 1.0,
            })
            .child(el().absolute(8.0, 8.0).size(24.0, 24.0).fill(Color {
                r: 0.2,
                g: 0.6,
                b: 0.9,
                a: 1.0,
            }));
        if *layer_on {
            root = root.child(
                el().absolute(4.0, 4.0)
                    .size(40.0, 40.0)
                    .opacity(0.6)
                    .child(el().absolute(0.0, 0.0).size(24.0, 24.0).fill(Color {
                        r: 0.8,
                        g: 0.3,
                        b: 0.2,
                        a: 1.0,
                    }))
                    .child(el().absolute(10.0, 10.0).size(24.0, 24.0).fill(Color {
                        r: 0.2,
                        g: 0.8,
                        b: 0.4,
                        a: 1.0,
                    })),
            );
        }
        root
    }

    let size = (64u32, 64u32);
    let mut rt = Runtime::new(
        true,
        view,
        (size.0 as f32, size.1 as f32),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    let mut renderer = Renderer::new(&gpu.device, OFFSCREEN_FORMAT);
    let tex = gpu.device.create_texture(&rune_gpu::TextureDescriptor {
        label: Some("unfocus-cadence-target"),
        size: rune_gpu::Extent3d {
            width: size.0,
            height: size.1,
            depth_or_array_layers: 1,
        },
        mip_level_count: 1,
        sample_count: 1,
        dimension: rune_gpu::TextureDimension::D2,
        format: OFFSCREEN_FORMAT,
        usage: rune_gpu::TextureUsages::RENDER_ATTACHMENT | rune_gpu::TextureUsages::COPY_DST,
        view_formats: &[],
    });
    let tex_view = tex.create_view(&Default::default());
    let draw_armed = |renderer: &mut Renderer, rt: &mut Runtime<bool>| {
        let clear = rt.clear_color();
        renderer.prepare_ui(
            &gpu.device,
            &gpu.queue,
            &mut rt.text.atlas,
            &rt.instances,
            size,
        );
        renderer.arm_damage_culled(
            &gpu.device,
            &gpu.queue,
            &rt.instances,
            &[[4, 4, 32, 32]],
            clear,
            size,
            OFFSCREEN_FORMAT,
            true,
        );
        let mut enc = renderer.create_command_encoder(&gpu.device, &Default::default());
        renderer.draw(&mut enc, &tex_view, clear);
        let drawn = renderer.damage_drawn();
        renderer.submit_tracked(&gpu.queue, enc);
        drawn
    };

    // Park a spare layer and prime retained_damage to Current.
    renderer.prepare_ui(
        &gpu.device,
        &gpu.queue,
        &mut rt.text.atlas,
        &rt.instances,
        size,
    );
    rt.update(|on, tx| {
        *on = false;
        tx.instant();
    });
    rt.frame(0.0);
    renderer.prepare_ui(
        &gpu.device,
        &gpu.queue,
        &mut rt.text.atlas,
        &rt.instances,
        size,
    );
    assert!(renderer.spare_layers() > 0);
    assert_eq!(draw_armed(&mut renderer, &mut rt), Ok(KeptDraw::Whole));
    assert_eq!(draw_armed(&mut renderer, &mut rt), Ok(KeptDraw::Whole));
    assert_eq!(draw_armed(&mut renderer, &mut rt), Ok(KeptDraw::Partial));
    assert!(renderer.has_retained_damage());

    let t0 = crate::time::now();
    let at = |ms| t0 + Duration::from_millis(ms);
    let policy = RetainedDamagePolicy::Standard;
    {
        let mut d = lock(&renderer.damage);
        d.retained
            .step_with_clock(RetainedEvent::FinishDraw { partial: true }, policy, || t0);
    }
    assert!(!renderer.core.set_window_focused_at(false, t0));

    // Drive 60 Hz partial frames across 3.2 s; at 2 s spare layers must reclaim while retained_damage stays warm.
    for step in 1u64..=200 {
        let now = at(step * 16);
        {
            let mut d = lock(&renderer.damage);
            d.retained
                .step_with_clock(RetainedEvent::BeginDraw, policy, || now);
            d.retained
                .step_with_clock(RetainedEvent::FinishDraw { partial: true }, policy, || now);
        }
        if step * 16 == 2_000 {
            assert!(renderer.core.is_damage_sustained_unfocused_at(now));
            assert!(renderer.core.trim_unfocused_resources(now));
            assert_eq!(
                renderer.spare_layers(),
                0,
                "spare layers must reclaim at 2 s unfocused"
            );
            assert!(
                renderer.has_retained_damage(),
                "retained_damage must stay warm at 60 Hz"
            );
        } else if step * 16 == 2_016 {
            assert!(renderer.core.is_damage_sustained_unfocused_at(now));
            assert!(!renderer.core.trim_unfocused_resources(now));
            assert!(renderer.has_retained_damage());
        }
    }
    // Once the animation stops at 3_200 ms, retained_damage reclaims after 2 s idle.
    assert!(!renderer.core.trim_unfocused_resources(at(5_199)));
    assert!(renderer.has_retained_damage());
    assert!(renderer.core.trim_unfocused_resources(at(5_200)));
    assert!(!renderer.has_retained_damage());
    assert!(matches!(
        lock(&renderer.damage).retained,
        RetainedState::ColdUnfocused { since } if since == t0
    ));
}
