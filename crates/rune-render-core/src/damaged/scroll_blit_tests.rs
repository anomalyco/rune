//! Unit tests for [`ScrollBlit`] validation, complement-strip viewport partitioning, and dirty
//! strip skip logic.

#![forbid(unsafe_code)]

use super::*;

#[test]
fn scroll_blit_validation_rejects_empty_zero_delta_overflow_and_oob() {
    let size = (1920, 1080);

    // Valid vertical scroll up (dy = -24) and horizontal slide left (dx = -12).
    let v = ScrollBlit { src_x: 240, src_y: 64, dst_x: 240, dst_y: 40, width: 1660, height: 1000 };
    assert!(v.is_valid_for(size));
    assert_eq!(v.delta(), (0, -24));
    assert_eq!(v.src_xywh(), [240, 64, 1660, 1000]);
    assert_eq!(v.dst_xywh(), [240, 40, 1660, 1000]);
    assert_eq!(v.src_rect_i32(), [240, 64, 1900, 1064]);
    assert_eq!(v.dst_rect_i32(), [240, 40, 1900, 1040]);

    let h = ScrollBlit { src_x: 264, src_y: 40, dst_x: 252, dst_y: 40, width: 1636, height: 1020 };
    assert!(h.is_valid_for(size));
    assert_eq!(h.delta(), (-12, 0));

    // Zero delta rejected.
    assert!(!ScrollBlit { src_x: 10, src_y: 10, dst_x: 10, dst_y: 10, width: 100, height: 100 }.is_valid_for(size));
    // Zero width or height rejected.
    assert!(!ScrollBlit { src_x: 10, src_y: 20, dst_x: 10, dst_y: 10, width: 0, height: 100 }.is_valid_for(size));
    assert!(!ScrollBlit { src_x: 10, src_y: 20, dst_x: 10, dst_y: 10, width: 100, height: 0 }.is_valid_for(size));
    // Out-of-bounds src or dst rejected.
    assert!(!ScrollBlit { src_x: 1900, src_y: 20, dst_x: 1890, dst_y: 20, width: 21, height: 100 }.is_valid_for(size));
    assert!(!ScrollBlit { src_x: 10, src_y: 10, dst_x: 10, dst_y: 1000, width: 100, height: 81 }.is_valid_for(size));
    // Arithmetic overflow rejected.
    assert!(!ScrollBlit { src_x: u32::MAX, src_y: 0, dst_x: 0, dst_y: 0, width: 1, height: 1 }.is_valid_for(size));
    assert!(!ScrollBlit { src_x: 0, src_y: 0, dst_x: 0, dst_y: u32::MAX, width: 1, height: 1 }.is_valid_for(size));
}

#[test]
fn complement_strips_partition_viewport_exactly_with_zero_overlap_and_zero_gaps() {
    let cases = [
        // Interior pane with margins on all 4 sides -> 4 strips.
        ((64u32, 48u32), ScrollBlit { src_x: 12, src_y: 14, dst_x: 10, dst_y: 8, width: 40, height: 30 }, 4usize),
        // Full-width top-aligned pane -> bottom strip only (1 strip).
        ((64, 48), ScrollBlit { src_x: 0, src_y: 8, dst_x: 0, dst_y: 0, width: 64, height: 40 }, 1),
        // Full-height left-aligned pane -> right strip only (1 strip).
        ((64, 48), ScrollBlit { src_x: 8, src_y: 0, dst_x: 0, dst_y: 0, width: 56, height: 48 }, 1),
        // Full-height right-aligned pane -> left strip only (1 strip).
        ((64, 48), ScrollBlit { src_x: 0, src_y: 0, dst_x: 8, dst_y: 0, width: 56, height: 48 }, 1),
        // Bottom-right pane -> top and left strips (2 strips).
        ((64, 48), ScrollBlit { src_x: 6, src_y: 12, dst_x: 10, dst_y: 12, width: 54, height: 36 }, 2),
    ];

    for (size, blit, expected_strips) in cases {
        let (strips, count) = blit.complement_strips(size);
        assert_eq!(count, expected_strips, "unexpected strip count for {blit:?}");

        // Paint coverage count per pixel across the whole viewport: every pixel must be hit once.
        let (w, h) = (size.0 as usize, size.1 as usize);
        let mut hits = vec![0u8; w * h];
        let mut mark = |[x, y, rw, rh]: [u32; 4]| {
            for py in y..y + rh {
                for px in x..x + rw {
                    hits[py as usize * w + px as usize] += 1;
                }
            }
        };
        mark(blit.dst_xywh());
        for &strip in &strips[..count] {
            mark(strip);
        }
        assert!(
            hits.iter().all(|&c| c == 1),
            "viewport partition failed for {blit:?}: zero_hits={}, multi_hits={}",
            hits.iter().filter(|&&c| c == 0).count(),
            hits.iter().filter(|&&c| c > 1).count(),
        );
    }

    // Invalid blit emits zero strips.
    let invalid = ScrollBlit { src_x: 0, src_y: 0, dst_x: 0, dst_y: 0, width: 10, height: 10 };
    assert_eq!(invalid.complement_strips((64, 48)).1, 0);
}

#[test]
fn strip_covered_by_dirty_skips_only_fully_contained_strips() {
    let dirty = [[0, 40, 64, 8], [56, 0, 8, 48]];
    assert!(strip_covered_by_dirty([0, 40, 64, 8], &dirty));
    assert!(strip_covered_by_dirty([4, 42, 32, 4], &dirty));
    assert!(strip_covered_by_dirty([56, 8, 8, 30], &dirty));
    // Partially covered strip must NOT be skipped.
    assert!(!strip_covered_by_dirty([0, 38, 64, 10], &dirty));
    assert!(!strip_covered_by_dirty([0, 0, 10, 40], &dirty));
}

#[test]
fn scroll_back_idle_grace_exceeds_short_burst_pauses() {
    assert!(
        SCROLL_BACK_IDLE_FRAMES >= 45,
        "ScrollBack idle grace must cover >= 45 frames to keep active scroll bursts warm",
    );
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn scroll_back_survives_catch_up_whole_draw_and_35_non_blit_frames_then_releases_on_lifecycle() {
    use super::super::hazards::RetainedHazards;
    use super::super::retained::{
        Retained, RetainedDamagePolicy, RetainedEffect, RetainedEvent, RetainedSpec, RetainedState,
    };

    let instance = rune_gpu::Instance::new(rune_gpu::InstanceDescriptor::new_without_display_handle());
    let adapter = rune_core::task::block_on(instance.request_adapter(&rune_gpu::RequestAdapterOptions::default())).ok();
    let Some((device, queue)) = adapter.and_then(|a| {
        rune_core::task::block_on(a.request_device(&rune_gpu::DeviceDescriptor::default())).ok()
    }) else {
        return;
    };

    let size = (64u32, 64u32);
    let format = rune_gpu::TextureFormat::Rgba8Unorm;
    let policy = RetainedDamagePolicy::Standard;

    let make_retained = |sz: (u32, u32)| -> Retained {
        let texture = device.create_texture(&rune_gpu::TextureDescriptor {
            label: Some("scroll-back-lifecycle-kept"),
            size: rune_gpu::Extent3d { width: sz.0, height: sz.1, depth_or_array_layers: 1 },
            mip_level_count: 1,
            sample_count: 1,
            dimension: rune_gpu::TextureDimension::D2,
            format,
            usage: rune_gpu::TextureUsages::RENDER_ATTACHMENT
                | rune_gpu::TextureUsages::COPY_SRC
                | rune_gpu::TextureUsages::COPY_DST,
            view_formats: &[],
        });
        let view = texture.create_view(&Default::default());
        Retained {
            texture: texture.into(),
            view,
            view_format: format,
            blit_bind: None,
            hazards: RetainedHazards::default(),
            scroll_back: Some(ScrollBack::allocate(&device, sz, format, format, false, None, None, None)),
        }
    };

    // 1. State-machine + ScrollBack lifecycle: survives a catch-up whole draw and 35 non-blit
    //    frames, then releases on explicit Release and on resize.
    let mut st = RetainedState::Cold;
    st.install(make_retained(size));
    assert!(st.as_allocated().unwrap().scroll_back.is_some());
    // Catch-up whole draw (`partial: false`) ticks idle once without dropping ScrollBack.
    assert!(st.tick_scroll_back_idle().is_none());
    st.step_with_policy(RetainedEvent::FinishDraw { partial: false }, policy);
    assert!(st.is_current());
    assert!(st.as_allocated().unwrap().scroll_back.is_some());
    for _ in 0..35 {
        assert!(st.tick_scroll_back_idle().is_none());
    }
    assert!(
        st.as_allocated().unwrap().scroll_back.is_some(),
        "ScrollBack must survive catch-up whole draw + 35 non-blit frames",
    );
    // Explicit Release drops Retained together with ScrollBack.
    let (_, retired) = st.step_with_policy(RetainedEvent::Release, policy);
    assert!(retired.is_some_and(|r| r.scroll_back.is_some()));
    assert!(st.as_allocated().is_none());

    // Resize releases the old Retained + ScrollBack cleanly.
    st.install(make_retained(size));
    st.step_with_policy(RetainedEvent::FinishDraw { partial: false }, policy);
    let resized = RetainedSpec { size: (96, 64), format, view_format: format, needs_blit: false };
    let (eff, retired_resize) = st.step_with_policy(RetainedEvent::ArmScroll { spec: resized }, policy);
    assert_eq!(eff, RetainedEffect::PrimeDirect);
    assert!(retired_resize.is_some_and(|r| r.scroll_back.is_some()));

    // 2. End-to-end Renderer::draw_armed: catch-up whole draw + 35 non-blit partial draws keep
    //    ScrollBack resident (2x DamageCopy) without reallocating, then release_damage_retained drops it.
    let mut renderer = crate::Renderer::new(&device, format);
    let mut atlas = rune_text::Atlas::new();
    let target = device.create_texture(&rune_gpu::TextureDescriptor {
        label: Some("scroll-back-dst"),
        size: rune_gpu::Extent3d { width: size.0, height: size.1, depth_or_array_layers: 1 },
        mip_level_count: 1,
        sample_count: 1,
        dimension: rune_gpu::TextureDimension::D2,
        format,
        usage: rune_gpu::TextureUsages::RENDER_ATTACHMENT | rune_gpu::TextureUsages::COPY_DST,
        view_formats: &[],
    });
    let target_view = target.create_view(&Default::default());
    let clear = [0.1, 0.1, 0.12, 1.0];
    let blit = ScrollBlit { src_x: 0, src_y: 8, dst_x: 0, dst_y: 0, width: 64, height: 56 };
    let strip = [[0u32, 56, 64, 8]];
    let insts: Vec<crate::Instance> = vec![crate::Instance {
        rect: [0.0, 0.0, 64.0, 64.0],
        fill: clear,
        params: [0.0, crate::KIND_RECT, 0.0, 1.0],
        clip: crate::NO_CLIP,
        ..bytemuck::Zeroable::zeroed()
    }];
    let one_tex_bytes = u64::from(size.0) * u64::from(size.1) * 4;

    // Prime (frame 0), allocate & catch up (frame 1), then live ScrollBlit allocating ScrollBack (frame 2).
    for step in 0..3 {
        assert!(renderer.arm_damage_scroll_culled(&device, &queue, &insts, blit, &strip, clear, size, format, true));
        renderer.prepare_ui(&device, &queue, &mut atlas, &insts, size);
        let mut enc = device.create_command_encoder(&Default::default());
        renderer.draw(&mut enc, &target_view, clear);
        let want = if step < 2 { crate::KeptDraw::Whole } else { crate::KeptDraw::Partial };
        assert_eq!(renderer.damage_drawn(), Ok(want));
        renderer.submit(&queue, enc);
    }
    assert_eq!(renderer.retained_damage_residency(), Some((one_tex_bytes * 2, true)));

    // One ordinary unarmed whole frame transitions Current -> Behind via damaged.rs while
    // preserving ScrollBack, followed by a catch-up whole armed draw via draw_armed.rs.
    renderer.prepare_ui(&device, &queue, &mut atlas, &insts, size);
    let mut enc = device.create_command_encoder(&Default::default());
    renderer.draw(&mut enc, &target_view, clear);
    let drawn_unarmed = renderer.damage_drawn();
    renderer.submit(&queue, enc);
    assert_eq!(drawn_unarmed, Err("not armed"));
    assert_eq!(
        renderer.retained_damage_residency(),
        Some((one_tex_bytes * 2, false)),
        "ordinary unarmed whole frame must keep ScrollBack resident while Behind",
    );

    renderer.arm_damage_culled(&device, &queue, &insts, &strip, clear, size, format, true);
    renderer.prepare_ui(&device, &queue, &mut atlas, &insts, size);
    let mut enc = device.create_command_encoder(&Default::default());
    renderer.draw(&mut enc, &target_view, clear);
    let drawn_catchup = renderer.damage_drawn();
    renderer.submit(&queue, enc);
    assert_eq!(drawn_catchup, Ok(crate::KeptDraw::Whole));
    assert_eq!(
        renderer.retained_damage_residency(),
        Some((one_tex_bytes * 2, true)),
        "catch-up whole draw must keep ScrollBack allocated",
    );

    // 35 consecutive non-blit partial draws must keep ScrollBack allocated.
    for _ in 0..35 {
        renderer.arm_damage_culled(&device, &queue, &insts, &strip, clear, size, format, true);
        renderer.prepare_ui(&device, &queue, &mut atlas, &insts, size);
        let mut enc = device.create_command_encoder(&Default::default());
        renderer.draw(&mut enc, &target_view, clear);
        let drawn = renderer.damage_drawn();
        renderer.submit(&queue, enc);
        assert_eq!(drawn, Ok(crate::KeptDraw::Partial));
    }
    assert_eq!(renderer.retained_damage_residency(), Some((one_tex_bytes * 2, true)));

    // Explicit release drops both Retained and ScrollBack.
    assert!(renderer.release_damage_retained());
    assert_eq!(renderer.retained_damage_residency(), None);
}

#[test]
fn pack_render_pass_offset_packs_signed_src_minus_dst_and_rejects_overflow() {
    let up = ScrollBlit { src_x: 10, src_y: 40, dst_x: 10, dst_y: 24, width: 100, height: 80 };
    assert_eq!(
        crate::pass::blit::unpack_texel_offset(up.pack_render_pass_offset().expect("up")),
        [0, 16],
    );
    let down = ScrollBlit { src_x: 10, src_y: 24, dst_x: 10, dst_y: 40, width: 100, height: 80 };
    assert_eq!(
        crate::pass::blit::unpack_texel_offset(down.pack_render_pass_offset().expect("down")),
        [0, -16],
    );
    let left = ScrollBlit { src_x: 64, src_y: 0, dst_x: 48, dst_y: 0, width: 100, height: 80 };
    assert_eq!(
        crate::pass::blit::unpack_texel_offset(left.pack_render_pass_offset().expect("left")),
        [16, 0],
    );
    // Out-of-range offsets (> 32767 or < -32768) and (32767, 32767) fail closed.
    let oob_pos = ScrollBlit { src_x: 40_000, src_y: 0, dst_x: 0, dst_y: 0, width: 1, height: 1 };
    assert!(oob_pos.pack_render_pass_offset().is_none());
    let oob_neg = ScrollBlit { src_x: 0, src_y: 0, dst_x: 0, dst_y: 40_000, width: 1, height: 1 };
    assert!(oob_neg.pack_render_pass_offset().is_none());
    let max_sentinel = ScrollBlit { src_x: 32_767, src_y: 32_767, dst_x: 0, dst_y: 0, width: 1, height: 1 };
    assert!(max_sentinel.pack_render_pass_offset().is_none());
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn scroll_back_render_pass_matches_fail_closed_and_retires_2_to_1_on_copy_dst_false() {
    let instance = rune_gpu::Instance::new(rune_gpu::InstanceDescriptor::new_without_display_handle());
    let Ok(adapter) =
        rune_core::task::block_on(instance.request_adapter(&rune_gpu::RequestAdapterOptions::default()))
    else {
        return;
    };
    let has_base_vertex = true;
    let Ok((device, queue)) =
        rune_core::task::block_on(adapter.request_device(&rune_gpu::DeviceDescriptor::default()))
    else {
        return;
    };

    let size = (64u32, 64u32);
    let tex_fmt = rune_gpu::TextureFormat::Rgba8UnormSrgb;
    let view_fmt = rune_gpu::TextureFormat::Rgba8Unorm;
    let blit_pipe = super::super::Blit::new(&device, view_fmt);
    let offset_pipe = super::super::OffsetBlit::new(&device, view_fmt);
    let kept_tex = device.create_texture(&rune_gpu::TextureDescriptor {
        label: Some("scroll-back-rp-kept"),
        size: rune_gpu::Extent3d { width: size.0, height: size.1, depth_or_array_layers: 1 },
        mip_level_count: 1,
        sample_count: 1,
        dimension: rune_gpu::TextureDimension::D2,
        format: tex_fmt,
        usage: rune_gpu::TextureUsages::RENDER_ATTACHMENT
            | rune_gpu::TextureUsages::COPY_SRC
            | rune_gpu::TextureUsages::TEXTURE_BINDING,
        view_formats: &[view_fmt],
    });
    let kept_view = kept_tex.create_view(&rune_gpu::TextureViewDescriptor {
        format: Some(view_fmt),
        ..Default::default()
    });

    // 1. ScrollBack::matches distinguishes (size, format, view_format, needs_blit).
    let copy_back = ScrollBack::allocate(&device, size, tex_fmt, view_fmt, false, None, None, None);
    assert!(copy_back.matches(size, tex_fmt, view_fmt, false));
    assert!(!copy_back.matches(size, tex_fmt, view_fmt, true));
    assert!(!copy_back.matches(size, tex_fmt, tex_fmt, false));
    assert!(copy_back.blit_bind.is_none());
    assert!(copy_back.offset_blit_bind.is_none());
    assert!(copy_back.kept_offset_blit_bind.is_none());
    assert!(copy_back.texture.usage().contains(rune_gpu::TextureUsages::COPY_DST));
    assert!(!copy_back.texture.usage().contains(rune_gpu::TextureUsages::TEXTURE_BINDING));

    let rp_back = ScrollBack::allocate(
        &device,
        size,
        tex_fmt,
        view_fmt,
        true,
        Some(&blit_pipe),
        Some(&offset_pipe),
        Some(&kept_view),
    );
    assert!(rp_back.matches(size, tex_fmt, view_fmt, true));
    assert!(!rp_back.matches(size, tex_fmt, view_fmt, false));
    assert!(!rp_back.matches(size, tex_fmt, tex_fmt, true));
    assert!(rp_back.blit_bind.is_some());
    assert!(rp_back.offset_blit_bind.is_some());
    assert!(rp_back.kept_offset_blit_bind.is_some());
    assert!(rp_back.texture.usage().contains(rune_gpu::TextureUsages::TEXTURE_BINDING));
    assert!(!rp_back.texture.usage().contains(rune_gpu::TextureUsages::COPY_DST));

    // 2. Fail-closed when !supports_first_instance or non-float view_format.
    let mut renderer = crate::Renderer::new(&device, view_fmt);
    let mut atlas = rune_text::Atlas::new();
    let clear = [0.1, 0.1, 0.12, 1.0];
    let blit = ScrollBlit { src_x: 0, src_y: 8, dst_x: 0, dst_y: 0, width: 64, height: 56 };
    let strip = [[0u32, 56, 64, 8]];
    let insts: Vec<crate::Instance> = vec![crate::Instance {
        rect: [0.0, 0.0, 64.0, 64.0],
        fill: clear,
        params: [0.0, crate::KIND_RECT, 0.0, 1.0],
        clip: crate::NO_CLIP,
        ..bytemuck::Zeroable::zeroed()
    }];

    renderer.set_supports_first_instance(false);
    assert!(!renderer.arm_damage_scroll_culled(
        &device, &queue, &insts, blit, &strip, clear, size, view_fmt, false,
    ));
    assert!(!renderer.armed());
    assert_eq!(renderer.retained_damage_residency(), None);

    renderer.set_supports_first_instance(true);
    let saved_fmt = renderer.format;
    renderer.format = rune_gpu::TextureFormat::Rgba8Uint;
    assert!(!renderer.arm_damage_scroll_culled(
        &device, &queue, &insts, blit, &strip, clear, size, view_fmt, false,
    ));
    assert!(!renderer.armed());
    renderer.format = saved_fmt;

    if !has_base_vertex {
        return;
    }

    // 3. Live render-pass ScrollBlit on copy_dst = false allocates 2 textures, then retires 2 -> 1
    //    after SCROLL_BACK_IDLE_FRAMES non-scroll partial frames.
    let target = device.create_texture(&rune_gpu::TextureDescriptor {
        label: Some("scroll-back-rp-dst"),
        size: rune_gpu::Extent3d { width: size.0, height: size.1, depth_or_array_layers: 1 },
        mip_level_count: 1,
        sample_count: 1,
        dimension: rune_gpu::TextureDimension::D2,
        format: view_fmt,
        usage: rune_gpu::TextureUsages::RENDER_ATTACHMENT | rune_gpu::TextureUsages::COPY_SRC,
        view_formats: &[],
    });
    let target_view = target.create_view(&Default::default());
    let one_tex_bytes = u64::from(size.0) * u64::from(size.1) * 4;

    for step in 0..3 {
        assert!(renderer.arm_damage_scroll_culled(
            &device, &queue, &insts, blit, &strip, clear, size, view_fmt, false,
        ));
        renderer.prepare_ui(&device, &queue, &mut atlas, &insts, size);
        let mut enc = device.create_command_encoder(&Default::default());
        renderer.draw(&mut enc, &target_view, clear);
        let (path, restore) = {
            let d = super::super::lock(&renderer.damage);
            (d.last_scroll_blit.path(), d.last_restore.get())
        };
        let want = if step < 2 { crate::KeptDraw::Whole } else { crate::KeptDraw::Partial };
        assert_eq!(renderer.damage_drawn(), Ok(want));
        renderer.submit(&queue, enc);
        if step == 2 {
            assert_eq!(path, Some(ScrollBlitPath::RenderPass));
            assert_eq!(restore, Some(super::super::restore::RestorePath::Blit));
        }
    }
    assert_eq!(
        renderer.retained_damage_residency_with_count(),
        Some((one_tex_bytes * 2, 2, true)),
    );

    for _ in 0..SCROLL_BACK_IDLE_FRAMES {
        renderer.arm_damage_culled(&device, &queue, &insts, &strip, clear, size, view_fmt, false);
        renderer.prepare_ui(&device, &queue, &mut atlas, &insts, size);
        let mut enc = device.create_command_encoder(&Default::default());
        renderer.draw(&mut enc, &target_view, clear);
        assert_eq!(renderer.damage_drawn(), Ok(crate::KeptDraw::Partial));
        renderer.submit(&queue, enc);
    }
    assert_eq!(
        renderer.retained_damage_residency_with_count(),
        Some((one_tex_bytes, 1, true)),
        "copy_dst = false ScrollBack must retire 2 -> 1 after SCROLL_BACK_IDLE_FRAMES",
    );
    assert!(renderer.release_damage_retained());
    assert_eq!(renderer.retained_damage_residency(), None);
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn scroll_blit_copy_dst_false_to_true_transition_reallocates_and_runs_copy_path() {
    let instance = rune_gpu::Instance::new(rune_gpu::InstanceDescriptor::new_without_display_handle());
    let Ok(adapter) =
        rune_core::task::block_on(instance.request_adapter(&rune_gpu::RequestAdapterOptions::default()))
    else {
        return;
    };
    let has_base_vertex = true;
    let Ok((device, queue)) =
        rune_core::task::block_on(adapter.request_device(&rune_gpu::DeviceDescriptor::default()))
    else {
        return;
    };

    let size = (64u32, 64u32);
    let format = rune_gpu::TextureFormat::Rgba8Unorm;
    let blit_pipe = super::super::Blit::new(&device, format);
    let tb_tex = device.create_texture(&rune_gpu::TextureDescriptor {
        label: Some("scroll-transition-tb-only"),
        size: rune_gpu::Extent3d { width: size.0, height: size.1, depth_or_array_layers: 1 },
        mip_level_count: 1,
        sample_count: 1,
        dimension: rune_gpu::TextureDimension::D2,
        format,
        usage: rune_gpu::TextureUsages::RENDER_ATTACHMENT
            | rune_gpu::TextureUsages::COPY_SRC
            | rune_gpu::TextureUsages::TEXTURE_BINDING,
        view_formats: &[],
    });
    let tb_view = tb_tex.create_view(&Default::default());
    let tb_blit_bind = Some(blit_pipe.bind(&device, &tb_view));
    let tb_retained = super::super::Retained {
        texture: tb_tex.into(),
        view: tb_view,
        view_format: format,
        blit_bind: tb_blit_bind,
        hazards: Default::default(),
        scroll_back: None,
    };
    let copy_spec = super::super::RetainedSpec { size, format, view_format: format, needs_blit: false };
    let blit_spec = super::super::RetainedSpec { size, format, view_format: format, needs_blit: true };
    // Non-scroll copy restore still reuses a TEXTURE_BINDING texture, while scroll-blit requires
    // COPY_DST so ping-pong copies reallocate cleanly instead of failing closed every frame.
    assert!(tb_retained.matches(copy_spec));
    assert!(tb_retained.matches_scroll(blit_spec));
    assert!(!tb_retained.matches_scroll(copy_spec));

    if !has_base_vertex {
        return;
    }

    let mut renderer = crate::Renderer::new(&device, format);
    let mut atlas = rune_text::Atlas::new();
    let target = device.create_texture(&rune_gpu::TextureDescriptor {
        label: Some("scroll-transition-dst"),
        size: rune_gpu::Extent3d { width: size.0, height: size.1, depth_or_array_layers: 1 },
        mip_level_count: 1,
        sample_count: 1,
        dimension: rune_gpu::TextureDimension::D2,
        format,
        usage: rune_gpu::TextureUsages::RENDER_ATTACHMENT
            | rune_gpu::TextureUsages::COPY_SRC
            | rune_gpu::TextureUsages::COPY_DST,
        view_formats: &[],
    });
    let target_view = target.create_view(&Default::default());
    let clear = [0.1, 0.1, 0.12, 1.0];
    let blit = ScrollBlit { src_x: 0, src_y: 8, dst_x: 0, dst_y: 0, width: 64, height: 56 };
    let strip = [[0u32, 56, 64, 8]];
    let insts: Vec<crate::Instance> = vec![crate::Instance {
        rect: [0.0, 0.0, 64.0, 64.0],
        fill: clear,
        params: [0.0, crate::KIND_RECT, 0.0, 1.0],
        clip: crate::NO_CLIP,
        ..bytemuck::Zeroable::zeroed()
    }];

    let mut run = |copy_dst: bool| {
        assert!(renderer.arm_damage_scroll_culled(
            &device, &queue, &insts, blit, &strip, clear, size, format, copy_dst,
        ));
        renderer.prepare_ui(&device, &queue, &mut atlas, &insts, size);
        let mut enc = device.create_command_encoder(&Default::default());
        renderer.draw(&mut enc, &target_view, clear);
        let (path, restore) = {
            let d = super::super::lock(&renderer.damage);
            (d.last_scroll_blit.path(), d.last_restore.get())
        };
        let drawn = renderer.damage_drawn();
        renderer.submit(&queue, enc);
        (drawn, path, restore)
    };

    // Establish live render-pass ScrollBlit (copy_dst = false).
    assert_eq!(run(false).0, Ok(crate::KeptDraw::Whole));
    assert_eq!(run(false).0, Ok(crate::KeptDraw::Whole));
    assert_eq!(
        run(false),
        (
            Ok(crate::KeptDraw::Partial),
            Some(ScrollBlitPath::RenderPass),
            Some(super::super::restore::RestorePath::Blit),
        ),
    );

    // Switch copy_dst = false -> true at unchanged geometry: one Whole reallocation catches up
    // into a COPY_DST-capable Retained, then the very next frame executes ScrollBlitPath::Copy.
    let (d_up, _, r_up) = run(true);
    assert_eq!(d_up, Ok(crate::KeptDraw::Whole));
    assert_eq!(r_up, Some(super::super::restore::RestorePath::Copy));
    assert_eq!(
        run(true),
        (
            Ok(crate::KeptDraw::Partial),
            Some(ScrollBlitPath::Copy),
            Some(super::super::restore::RestorePath::Copy),
        ),
    );

    // Switch back copy_dst = true -> false at unchanged geometry: reallocates TEXTURE_BINDING
    // Retained once, then resumes ScrollBlitPath::RenderPass.
    let (d_dn, _, r_dn) = run(false);
    assert_eq!(d_dn, Ok(crate::KeptDraw::Whole));
    assert_eq!(r_dn, Some(super::super::restore::RestorePath::Blit));
    assert_eq!(
        run(false),
        (
            Ok(crate::KeptDraw::Partial),
            Some(ScrollBlitPath::RenderPass),
            Some(super::super::restore::RestorePath::Blit),
        ),
    );
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn unarmed_spatial_update_and_prepare_chunks_preserve_scroll_back() {
    let instance = rune_gpu::Instance::new(rune_gpu::InstanceDescriptor::new_without_display_handle());
    let adapter = rune_core::task::block_on(instance.request_adapter(&rune_gpu::RequestAdapterOptions::default())).ok();
    let Some((device, queue)) = adapter.and_then(|a| {
        rune_core::task::block_on(a.request_device(&rune_gpu::DeviceDescriptor::default())).ok()
    }) else { return };
    let (size, format, clear) = ((64u32, 64u32), rune_gpu::TextureFormat::Rgba8Unorm, [0.1, 0.1, 0.12, 1.0]);
    let mut renderer = crate::Renderer::new(&device, format);
    let mut atlas = rune_text::Atlas::new();
    let target = device.create_texture(&rune_gpu::TextureDescriptor {
        label: Some("scroll-back-unarmed-spatial"),
        size: rune_gpu::Extent3d { width: size.0, height: size.1, depth_or_array_layers: 1 },
        mip_level_count: 1, sample_count: 1, dimension: rune_gpu::TextureDimension::D2, format,
        usage: rune_gpu::TextureUsages::RENDER_ATTACHMENT | rune_gpu::TextureUsages::COPY_DST,
        view_formats: &[],
    });
    let target_view = target.create_view(&Default::default());
    let blit = ScrollBlit { src_x: 0, src_y: 8, dst_x: 0, dst_y: 0, width: 64, height: 56 };
    let strip = [[0u32, 56, 64, 8]];
    let insts = [crate::Instance {
        rect: [0.0, 0.0, 64.0, 64.0], fill: clear, params: [0.0, crate::KIND_RECT, 0.0, 1.0],
        clip: crate::NO_CLIP, ..bytemuck::Zeroable::zeroed()
    }];
    let two_tex = u64::from(size.0) * u64::from(size.1) * 4 * 2;
    for step in 0..3 {
        assert!(renderer.arm_damage_scroll_culled(&device, &queue, &insts, blit, &strip, clear, size, format, true));
        renderer.prepare_ui(&device, &queue, &mut atlas, &insts, size);
        let mut enc = device.create_command_encoder(&Default::default());
        renderer.draw(&mut enc, &target_view, clear);
        assert_eq!(renderer.damage_drawn(), Ok(if step < 2 { crate::KeptDraw::Whole } else { crate::KeptDraw::Partial }));
        renderer.submit(&queue, enc);
    }
    assert!(!renderer.armed());
    assert_eq!(renderer.retained_damage_residency(), Some((two_tex, true)));
    let nodes = |dy| [rune_paint::SpatialNode::IDENTITY, rune_paint::SpatialNode { offset: [0.0, dy], ..rune_paint::SpatialNode::IDENTITY }];
    let chunk_inst = [insts[0].with_spatial_id(1)];
    let chunks = [crate::DrawChunkRef { chunk_id: 1, revision: 1, spatial_id: 1, instances: &chunk_inst }];
    renderer.set_spatial_nodes(&nodes(-4.0));
    assert_eq!(renderer.retained_damage_residency(), Some((two_tex, true)), "unarmed set_spatial_nodes must keep ScrollBack");
    renderer.prepare_chunks(&device, &queue, &mut atlas, &nodes(-4.0), &chunks, size);
    assert_eq!(renderer.retained_damage_residency(), Some((two_tex, true)), "unarmed prepare_chunks must keep ScrollBack");
    assert!(renderer.arm_damage_scroll_culled(&device, &queue, &chunk_inst, blit, &strip, clear, size, format, true));
    renderer.set_spatial_nodes(&nodes(-8.0));
    assert!(!renderer.armed(), "armed set_spatial_nodes must still disarm");
    assert!(renderer.arm_damage_scroll_culled(&device, &queue, &chunk_inst, blit, &strip, clear, size, format, true));
    renderer.prepare_chunks(&device, &queue, &mut atlas, &nodes(-12.0), &chunks, size);
    assert!(!renderer.armed(), "armed prepare_chunks must still disarm");
}
