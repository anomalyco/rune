use super::grade::{
    GradeCadence, MAX_GRADE_OUTPUT_SCALE, MAX_GRADE_SUBFRAMES, MIN_GRADE_OUTPUT_SCALE,
    any_grade_active, sanitize_output_scale, scaled_output_size,
};
use super::{Clock, Player};
use crate::grade::{CustomPass, GradeChain, MAX_TEMPORAL_HISTORY, PrimaryGrade};
use crate::lock::lock;
use std::time::Duration;

#[test]
fn player_grade_chain_defaults_identity_and_idempotence() {
    let player = Player::file("synthetic.mp4");
    assert_eq!(player.grade_chain(), None);
    assert_eq!(player.grade_output_scale(), 1.0);
    assert!(!player.shared.has_active_grade());

    let r0 = player.surface().revision();
    // Setting None when already None is a no-op.
    player.set_grade_chain(None);
    assert_eq!(player.surface().revision(), r0);

    // An empty/identity chain is stored and readable, yet stays inactive (zero-cost bypass).
    let identity = GradeChain::new().with_primary(PrimaryGrade::identity());
    player.set_grade_chain(Some(identity.clone()));
    assert_eq!(player.grade_chain(), Some(identity.clone()));
    assert!(!player.shared.has_active_grade());
    let r1 = player.surface().revision();
    assert!(r1 > r0);

    // Re-setting an equal chain does not bump the surface revision.
    player.set_grade_chain(Some(identity));
    assert_eq!(player.surface().revision(), r1);

    // A non-identity chain activates the player and bumps revision.
    let active = GradeChain::new().with_primary(PrimaryGrade::identity().with_exposure(1.0));
    player.set_grade_chain(Some(active.clone()));
    assert!(player.shared.has_active_grade());
    assert!(any_grade_active());
    assert!(super::grade::grader_factory_registered());
    let r2 = player.surface().revision();
    assert!(r2 > r1);

    // Updating a parameter bumps revision; repeating it does not.
    let updated = GradeChain::new().with_primary(PrimaryGrade::identity().with_exposure(0.5));
    player.set_grade_chain(Some(updated.clone()));
    let r3 = player.surface().revision();
    assert!(r3 > r2);
    player.set_grade_chain(Some(updated));
    assert_eq!(player.surface().revision(), r3);

    // Disabled custom pass is identity and deactivates the player.
    let disabled = GradeChain::new().with_custom(
        CustomPass::new(
            "fn grade_custom(a: vec4<f32>, _b: vec4<f32>, _uv: vec2<f32>, _p: array<vec4<f32>, 4>) -> vec4<f32> { return a; }",
        )
        .with_enabled(false),
    );
    player.set_grade_chain(Some(disabled));
    assert!(!player.shared.has_active_grade());
    let r4 = player.surface().revision();
    assert!(r4 > r3);

    // Clearing removes the chain and bumps revision.
    player.set_grade_chain(None);
    assert_eq!(player.grade_chain(), None);
    assert!(!player.shared.has_active_grade());
    assert!(player.surface().revision() > r4);
}

#[test]
fn player_grade_output_scale_sanitizes_and_clamps() {
    assert_eq!(sanitize_output_scale(f32::NAN), 1.0);
    assert_eq!(sanitize_output_scale(f32::INFINITY), 1.0);
    assert_eq!(sanitize_output_scale(f32::NEG_INFINITY), 1.0);
    assert_eq!(sanitize_output_scale(0.0), 1.0);
    assert_eq!(sanitize_output_scale(-2.0), 1.0);
    assert_eq!(sanitize_output_scale(0.05), MIN_GRADE_OUTPUT_SCALE);
    assert_eq!(sanitize_output_scale(16.0), MAX_GRADE_OUTPUT_SCALE);
    assert_eq!(sanitize_output_scale(2.0), 2.0);

    assert_eq!(scaled_output_size([1920, 1080], 2.0, 8192), [3840, 2160]);
    assert_eq!(scaled_output_size([1920, 1080], 4.0, 4096), [4096, 4096]);
    assert_eq!(scaled_output_size([2, 2], 0.25, 4096), [1, 1]);

    let player = Player::file("synthetic.mp4");
    let r0 = player.surface().revision();
    // Changing scale while no active chain is attached records the value without churning frames.
    player.set_grade_output_scale(2.0);
    assert_eq!(player.grade_output_scale(), 2.0);
    assert_eq!(player.surface().revision(), r0);

    // Once active, changing scale bumps revision.
    player.set_grade_chain(Some(
        GradeChain::new().with_primary(PrimaryGrade::identity().with_exposure(0.5)),
    ));
    let r1 = player.surface().revision();
    player.set_grade_output_scale(1.5);
    assert_eq!(player.grade_output_scale(), 1.5);
    let r2 = player.surface().revision();
    assert!(r2 > r1);
    player.set_grade_output_scale(1.5);
    assert_eq!(player.surface().revision(), r2);
}

#[test]
fn audio_player_ignores_grade_chain() {
    let audio = Player::audio("synthetic.wav");
    let r0 = audio.surface().revision();
    audio.set_grade_chain(Some(
        GradeChain::new().with_primary(PrimaryGrade::identity().with_exposure(1.0)),
    ));
    audio.set_grade_output_scale(2.0);
    assert_eq!(audio.grade_chain(), None);
    assert_eq!(audio.grade_output_scale(), 1.0);
    assert!(!audio.shared.has_active_grade());
    assert_eq!(audio.surface().revision(), r0);
}

#[test]
fn temporal_params_clamping_and_variant_hash() {
    let wgsl = "fn grade_custom(a: vec4<f32>, _b: vec4<f32>, _uv: vec2<f32>, _p: array<vec4<f32>, 4>) -> vec4<f32> { return a; }";
    let p0 = CustomPass::new(wgsl);
    assert_eq!(p0.history_frames, 0);
    assert!(!p0.is_temporal());

    let p1 = CustomPass::new(wgsl).with_history_frames(1);
    let p2 = CustomPass::new(wgsl).with_history_frames(2);
    let p_clamped = CustomPass::new(wgsl).with_history_frames(9);
    assert_eq!(p_clamped.history_frames, MAX_TEMPORAL_HISTORY);
    assert!(p1.is_temporal() && p2.is_temporal());

    assert_ne!(p0.variant_hash(), p1.variant_hash());
    assert_ne!(p1.variant_hash(), p2.variant_hash());
    assert_eq!(p2.variant_hash(), p_clamped.variant_hash());
    let p2_params = p2.clone().with_params([[1.0; 4]; 4]);
    assert_eq!(p2.variant_hash(), p2_params.variant_hash());

    let chain = GradeChain::new()
        .with_custom(p1.clone())
        .with_custom(p2.clone().with_enabled(false));
    assert_eq!(chain.history_frames(), 1);
    assert!(chain.is_temporal());

    let chain2 = chain.with_custom(p2);
    assert_eq!(chain2.history_frames(), 2);

    let disabled = GradeChain::new().with_custom(p1.with_enabled(false));
    assert_eq!(disabled.history_frames(), 0);
    assert!(!disabled.is_temporal());
}

#[test]
fn player_grade_cadence_normalization_stepping_and_discontinuities() {
    assert_eq!(GradeCadence::default(), GradeCadence::PerFrame);
    assert_eq!(GradeCadence::Subframes(0).normalized(), GradeCadence::PerFrame);
    assert_eq!(GradeCadence::Subframes(1).normalized(), GradeCadence::PerFrame);
    assert_eq!(
        GradeCadence::Subframes(99).normalized(),
        GradeCadence::Subframes(MAX_GRADE_SUBFRAMES)
    );

    let audio = Player::audio("synthetic.wav");
    audio.set_grade_cadence(GradeCadence::Subframes(2));
    assert_eq!(audio.grade_cadence(), GradeCadence::PerFrame);

    let player = Player::file("synthetic.mp4");
    assert_eq!(player.grade_cadence(), GradeCadence::PerFrame);
    let r0 = player.surface().revision();
    // Without an active temporal chain, changing cadence does not churn surface revisions.
    player.set_grade_cadence(GradeCadence::Subframes(2));
    assert_eq!(player.grade_cadence(), GradeCadence::Subframes(2));
    assert_eq!(player.surface().revision(), r0);

    let wgsl = "fn grade_custom(a: vec4<f32>, _b: vec4<f32>, _uv: vec2<f32>, _p: array<vec4<f32>, 4>) -> vec4<f32> { return a; }";
    player.set_grade_chain(Some(
        GradeChain::new().with_custom(CustomPass::new(wgsl).with_history_frames(1)),
    ));
    assert!(player.shared.grade.is_temporal());
    let r1 = player.surface().revision();
    player.set_grade_cadence(GradeCadence::DisplayRate);
    assert!(player.surface().revision() > r1);
    player.set_grade_cadence(GradeCadence::Subframes(2));

    let t0 = rune_core::time::now();
    let step = 0.1; // 100 ms frame
    let backend_due = Some(t0 + Duration::from_millis(100));

    // First decoded frame has no previous frame: phase stays 1.0, no extra wake.
    let (due, bump) =
        player.shared.grade.step_cadence(Clock::Display(t0), Some(1), true, 1.0, step, 0, backend_due);
    assert_eq!(due, backend_due);
    assert!(!bump);

    // Second decoded frame at t1: subframe 0 -> phase 0.5, wake tightened to t1 + 50 ms.
    let t1 = t0 + Duration::from_millis(100);
    let due_t2 = Some(t1 + Duration::from_millis(100));
    let (due, bump) =
        player.shared.grade.step_cadence(Clock::Display(t1), Some(2), true, 1.0, step, 0, due_t2);
    assert!(!bump);
    let tightened = due.expect("tightened due");
    let wait_ms = tightened.saturating_duration_since(t1).as_millis();
    assert!((49..=51).contains(&wait_ms), "wait_ms={wait_ms}");

    // Paused mid-interval: no extra wake, no bump, phase preserved.
    let t_mid = t1 + Duration::from_millis(55);
    let (due, bump) =
        player.shared.grade.step_cadence(Clock::Display(t_mid), Some(2), false, 1.0, step, 0, due_t2);
    assert_eq!(due, due_t2);
    assert!(!bump);

    // Resumed at t_mid: subframe 1 -> phase 1.0, bumps revision, returns backend due.
    let (due, bump) =
        player.shared.grade.step_cadence(Clock::Display(t_mid), Some(2), true, 1.0, step, 0, due_t2);
    assert_eq!(due, due_t2);
    assert!(bump);

    // DisplayRate asks for every refresh (`due == None`) while playing.
    player.set_grade_cadence(GradeCadence::DisplayRate);
    let t2 = t1 + Duration::from_millis(100);
    let (due, _) =
        player.shared.grade.step_cadence(Clock::Display(t2), Some(3), true, 1.0, step, 0, Some(t2 + Duration::from_millis(100)));
    assert_eq!(due, None);

    // Discontinuity while old frame 3 is still shown, then first post-seek frame 10: no extra wake.
    player.set_grade_cadence(GradeCadence::Subframes(2));
    let due_t3 = Some(t2 + Duration::from_millis(100));
    let (due, _) =
        player.shared.grade.step_cadence(Clock::Display(t2), Some(3), true, 1.0, step, 1, due_t3);
    assert_eq!(due, due_t3);
    let (due, _) =
        player.shared.grade.step_cadence(Clock::Display(t2), Some(10), true, 1.0, step, 1, due_t3);
    assert_eq!(due, due_t3);

    // Control discontinuity: pause and step(0) and same-rate do not bump; seek/step/rate do.
    let d0 = lock(&player.shared.ctl).discontinuity;
    player.play();
    player.pause();
    player.step(0);
    player.set_rate(1.0);
    assert_eq!(lock(&player.shared.ctl).discontinuity, d0);
    player.seek(1.0);
    let d1 = lock(&player.shared.ctl).discontinuity;
    assert_eq!(d1, d0 + 1);
    player.seek_fast(2.0);
    assert_eq!(lock(&player.shared.ctl).discontinuity, d1 + 1);
    player.step(1);
    assert_eq!(lock(&player.shared.ctl).discontinuity, d1 + 2);
    player.set_rate(2.0);
    assert_eq!(lock(&player.shared.ctl).discontinuity, d1 + 3);
    player.set_rate(2.0);
    assert_eq!(lock(&player.shared.ctl).discontinuity, d1 + 3);
}

#[cfg(not(target_arch = "wasm32"))]
mod gpu {
    use super::super::Player;
    use super::super::grade::PlayerGrader;
    use crate::grade::{CustomPass, GradeChain, GradingSpace, WipeComposite};
    use crate::native_surface::{
        ByteFrame, ColorGamut, ColorInfo, Format, ImageFilter, Matrix, SurfaceDraw, SurfaceFit,
        SurfacePlace, SurfaceRenderer, Transfer,
    };
    use std::sync::{Mutex, OnceLock};

    static GPU_INIT: Mutex<()> = Mutex::new(());

    fn headless_gpu() -> Option<(rune_gpu::Device, rune_gpu::Queue)> {
        static INSTANCE: OnceLock<rune_gpu::Instance> = OnceLock::new();
        let instance = INSTANCE.get_or_init(|| {
            let _guard = GPU_INIT.lock().unwrap_or_else(|e| e.into_inner());
            let mut desc = rune_gpu::InstanceDescriptor::new_without_display_handle();
            #[cfg(target_os = "windows")]
            {
                desc.backends = rune_gpu::Backends::DX12;
            }
            desc.flags &= !rune_gpu::InstanceFlags::VALIDATION_INDIRECT_CALL;
            rune_gpu::Instance::new(desc)
        });
        let _guard = GPU_INIT.lock().unwrap_or_else(|e| e.into_inner());
        let pick = match rune_gpu::pick::pick(instance, None, false) {
            Ok(pick) => pick,
            Err(err) => {
                rune_gpu::skip_test_without_gpu(&err);
                return None;
            }
        };
        let required_features =
            pick.adapter.features() & rune_gpu::backend::free_features(&pick.adapter);
        let adapter_limits = pick.adapter.limits();
        let required_limits = rune_gpu::Limits::downlevel_defaults()
            .using_resolution(adapter_limits.clone())
            .using_alignment(adapter_limits);
        let (device, queue) = rune_core::task::block_on(pick.adapter.request_device(
            &rune_gpu::DeviceDescriptor {
                label: Some("rune-player-grade-test"),
                required_features,
                required_limits,
                memory_hints: rune_gpu::MemoryHints::MemoryUsage,
                ..Default::default()
            },
        ))
        .expect("request GPU device");
        Some((device, queue))
    }

    fn push_linear_bgra(player: &Player, width: u32, height: u32, bgra: Vec<u8>, frame_id: u64) {
        player
            .surface()
            .push_bytes(
                ByteFrame {
                    width,
                    height,
                    format: Format::Bgra,
                    color: ColorInfo {
                        matrix: Matrix::Bt709,
                        transfer: Transfer::Linear,
                        gamut: ColorGamut::Srgb,
                    },
                    planes: [bgra, Vec::new()],
                },
                frame_id,
            )
            .expect("push bgra frame");
    }

    fn make_draw(player: &Player, rect: [f32; 4]) -> SurfaceDraw {
        SurfaceDraw {
            surface: player.surface().clone(),
            fit: SurfaceFit::Fill,
            place: SurfacePlace::default(),
            filter: ImageFilter::Linear,
            before_instance: 0,
            rect,
            radii: [0.0; 4],
            clip: [-1e6, -1e6, 1e6, 1e6],
            fade: [0; 4],
            opacity: 1.0,
        }
    }

    fn render_frame(
        device: &rune_gpu::Device,
        queue: &rune_gpu::Queue,
        renderer: &mut SurfaceRenderer,
        grader: &mut PlayerGrader,
        draws: &[SurfaceDraw],
        viewport: (u32, u32),
    ) -> Vec<[u8; 4]> {
        let (w, h) = viewport;
        let target = device.create_texture(&rune_gpu::TextureDescriptor {
            label: Some("player grade test target"),
            size: rune_gpu::Extent3d { width: w, height: h, depth_or_array_layers: 1 },
            mip_level_count: 1,
            sample_count: 1,
            dimension: rune_gpu::TextureDimension::D2,
            format: rune_gpu::TextureFormat::Rgba8Unorm,
            usage: rune_gpu::TextureUsages::RENDER_ATTACHMENT | rune_gpu::TextureUsages::COPY_SRC,
            view_formats: &[],
        });
        let view = target.create_view(&Default::default());

        grader.begin_prepare(device, queue);
        renderer.prepare_with_overrides(
            device,
            queue,
            draws,
            viewport,
            Some(&mut |surface, imported| grader.prepare_surface(surface, imported)),
        );
        grader.end_prepare();

        let mut encoder = device.create_command_encoder(&Default::default());
        renderer.encode_waits(&mut encoder);
        grader.encode(&mut encoder);
        // Calling encode a second time in the same frame (e.g. layers + main pass) is a no-op.
        grader.encode(&mut encoder);

        {
            let mut pass = encoder.begin_render_pass(&rune_gpu::RenderPassDescriptor {
                label: Some("player grade test pass"),
                color_attachments: &[Some(rune_gpu::RenderPassColorAttachment {
                    view: &view,
                    depth_slice: None,
                    resolve_target: None,
                    ops: rune_gpu::Operations {
                        load: rune_gpu::LoadOp::Clear(rune_gpu::Color::BLACK),
                        store: rune_gpu::StoreOp::Store,
                    },
                })],
                depth_stencil_attachment: None,
                timestamp_writes: None,
                occlusion_query_set: None,
                multiview_mask: None,
            });
            for i in 0..renderer.len() {
                renderer.draw(&mut pass, i);
            }
        }

        renderer.submit(queue, encoder);
        grader.note_submitted();

        let padded_row = (w * 4).div_ceil(256) * 256;
        let readback = device.create_buffer(&rune_gpu::BufferDescriptor {
            label: Some("player grade test readback"),
            size: u64::from(padded_row) * u64::from(h),
            usage: rune_gpu::BufferUsages::COPY_DST | rune_gpu::BufferUsages::MAP_READ,
            mapped_at_creation: false,
        });
        let mut copy = device.create_command_encoder(&Default::default());
        copy.copy_texture_to_buffer(
            rune_gpu::TexelCopyTextureInfo {
                texture: &target,
                mip_level: 0,
                origin: rune_gpu::Origin3d::ZERO,
                aspect: rune_gpu::TextureAspect::All,
            },
            rune_gpu::TexelCopyBufferInfo {
                buffer: &readback,
                layout: rune_gpu::TexelCopyBufferLayout {
                    offset: 0,
                    bytes_per_row: Some(padded_row),
                    rows_per_image: Some(h),
                },
            },
            rune_gpu::Extent3d { width: w, height: h, depth_or_array_layers: 1 },
        );
        queue.submit([copy.finish()]);
        let slice = readback.slice(..);
        slice.map_async(rune_gpu::MapMode::Read, |_| {});
        device.poll(rune_gpu::PollType::wait_indefinitely()).expect("poll readback");
        let data = slice.get_mapped_range().expect("mapped range");
        let mut out = Vec::with_capacity((w * h) as usize);
        for y in 0..h as usize {
            let row = y * padded_row as usize;
            for x in 0..w as usize {
                let off = row + x * 4;
                out.push([data[off], data[off + 1], data[off + 2], data[off + 3]]);
            }
        }
        drop(data);
        readback.unmap();
        out
    }

    #[test]
    fn player_grader_bypass_custom_pass_cache_reuse_pause_and_toggle() {
        let Some((device, queue)) = headless_gpu() else { return };
        let mut renderer = SurfaceRenderer::new(&device, rune_gpu::TextureFormat::Rgba8Unorm);
        renderer.set_srgb_blend(false);
        let mut grader = PlayerGrader::new(&device, &queue);

        let player = Player::file("synthetic.mp4");
        // 4x4 linear BGRA with a bright center-left pixel and solid grey elsewhere.
        let mut bgra = vec![0u8; 4 * 4 * 4];
        for px in bgra.chunks_exact_mut(4) {
            px.copy_from_slice(&[50, 100, 150, 255]); // B=50, G=100, R=150
        }
        push_linear_bgra(&player, 4, 4, bgra, 1);
        let draw = [make_draw(&player, [0.0, 0.0, 4.0, 4.0])];

        // 1. Bypass when unset: zero encodes, zero cached outputs, raw RGBA (150, 100, 50).
        let raw = render_frame(&device, &queue, &mut renderer, &mut grader, &draw, (4, 4));
        assert_eq!(grader.encode_count(), 0);
        assert_eq!(grader.entry_count(), 0);
        assert!((i32::from(raw[5][0]) - 150).abs() <= 2, "raw={:?}", raw[5]);
        assert!((i32::from(raw[5][1]) - 100).abs() <= 2, "raw={:?}", raw[5]);
        assert!((i32::from(raw[5][2]) - 50).abs() <= 2, "raw={:?}", raw[5]);

        // 2. Attach custom WGSL pass using spatial helper `grade_sample` + `grade_texel_size`.
        let wgsl = r#"
fn grade_custom(
    primary: vec4<f32>,
    _secondary: vec4<f32>,
    uv: vec2<f32>,
    params: array<vec4<f32>, 4>,
) -> vec4<f32> {
    let tx = grade_texel_size();
    let neighbor = grade_sample(uv + vec2<f32>(tx.x, 0.0));
    let avg = 0.5 * (primary.rgb + neighbor.rgb);
    return vec4<f32>(avg * params[0].x + params[0].yzw, primary.a);
}
"#;
        let p1 = CustomPass::new(wgsl)
            .with_params([[0.5, 0.0, 0.0, 0.2], [0.0; 4], [0.0; 4], [0.0; 4]]);
        player.set_grade_chain(Some(GradeChain::new().with_custom(p1)));

        let g1 = render_frame(&device, &queue, &mut renderer, &mut grader, &draw, (4, 4));
        assert_eq!(grader.encode_count(), 1);
        assert_eq!(grader.entry_count(), 1);
        let stats1 = grader.primary_pipeline_stats().expect("runner created");
        assert!((i32::from(g1[5][0]) - 75).abs() <= 3, "g1={:?}", g1[5]);
        assert!((i32::from(g1[5][1]) - 50).abs() <= 3, "g1={:?}", g1[5]);
        assert!((i32::from(g1[5][2]) - 76).abs() <= 3, "g1={:?}", g1[5]);

        // 3. Paused frame with unchanged chain reuses cached graded texture (no re-encode).
        let g1_paused = render_frame(&device, &queue, &mut renderer, &mut grader, &draw, (4, 4));
        assert_eq!(grader.encode_count(), 1);
        assert_eq!(g1_paused[5], g1[5]);

        // 4. Updating uniform params re-encodes with zero pipeline recompilation.
        let p2 = CustomPass::new(wgsl)
            .with_params([[0.0, 0.2, 0.4, 0.6], [0.0; 4], [0.0; 4], [0.0; 4]]);
        player.set_grade_chain(Some(GradeChain::new().with_custom(p2)));
        let g2 = render_frame(&device, &queue, &mut renderer, &mut grader, &draw, (4, 4));
        assert_eq!(grader.encode_count(), 2);
        let stats2 = grader.primary_pipeline_stats().expect("runner retained");
        assert_eq!(stats2.compiles, stats1.compiles, "uniform edit must not recompile");
        assert!(stats2.hits > stats1.hits);
        assert!((i32::from(g2[5][0]) - 51).abs() <= 3, "g2={:?}", g2[5]);
        assert!((i32::from(g2[5][1]) - 102).abs() <= 3, "g2={:?}", g2[5]);
        assert!((i32::from(g2[5][2]) - 153).abs() <= 3, "g2={:?}", g2[5]);

        // 5. Runtime toggle off returns immediately to raw pixels and frees the output entry.
        player.set_grade_chain(None);
        let off = render_frame(&device, &queue, &mut renderer, &mut grader, &draw, (4, 4));
        assert_eq!(grader.encode_count(), 2);
        assert_eq!(grader.entry_count(), 0);
        assert!((i32::from(off[5][0]) - 150).abs() <= 2, "off={:?}", off[5]);
        assert!((i32::from(off[5][1]) - 100).abs() <= 2, "off={:?}", off[5]);
        assert!((i32::from(off[5][2]) - 50).abs() <= 2, "off={:?}", off[5]);
    }

    #[test]
    fn player_grader_upscale_2x_and_invalid_chain_fallback() {
        let Some((device, queue)) = headless_gpu() else { return };
        let mut renderer = SurfaceRenderer::new(&device, rune_gpu::TextureFormat::Rgba8Unorm);
        renderer.set_srgb_blend(false);
        let mut grader = PlayerGrader::new(&device, &queue);

        let player = Player::file("synthetic.mp4");
        let mut bgra = vec![128u8; 4 * 4 * 4];
        for px in bgra.chunks_exact_mut(4) {
            px[3] = 255;
        }
        push_linear_bgra(&player, 4, 4, bgra, 1);

        // Encode `source_size.x / 16.0` in R and `output_size.x / 16.0` in G.
        let wgsl = r#"
fn grade_custom(
    _primary: vec4<f32>,
    _secondary: vec4<f32>,
    _uv: vec2<f32>,
    _params: array<vec4<f32>, 4>,
) -> vec4<f32> {
    let src = grade_source_size();
    let dst = grade_output_size();
    return vec4<f32>(src.x / 16.0, dst.x / 16.0, 0.0, 1.0);
}
"#;
        player.set_grade_output_scale(2.0);
        player.set_grade_chain(Some(
            GradeChain::new()
                .with_space(GradingSpace::Linear)
                .with_custom(CustomPass::new(wgsl)),
        ));
        let draw = [make_draw(&player, [0.0, 0.0, 8.0, 8.0])];
        let out = render_frame(&device, &queue, &mut renderer, &mut grader, &draw, (8, 8));
        assert_eq!(grader.output_size(player.surface()), Some([8, 8]));
        // src.x = 4 -> 0.25 (~64), dst.x = 8 -> 0.5 (~128).
        assert!((i32::from(out[10][0]) - 64).abs() <= 3, "out={:?}", out[10]);
        assert!((i32::from(out[10][1]) - 128).abs() <= 3, "out={:?}", out[10]);

        // Secondary-input chain (Wipe) falls back cleanly to the ungraded frame.
        player.set_grade_chain(Some(GradeChain::new().with_wipe(WipeComposite::default())));
        let fb = render_frame(&device, &queue, &mut renderer, &mut grader, &draw, (8, 8));
        assert_eq!(grader.entry_count(), 0);
        assert!((i32::from(fb[10][0]) - 128).abs() <= 3, "fb={:?}", fb[10]);
        assert!((i32::from(fb[10][1]) - 128).abs() <= 3, "fb={:?}", fb[10]);
        assert!((i32::from(fb[10][2]) - 128).abs() <= 3, "fb={:?}", fb[10]);
    }

    #[test]
    fn player_grader_two_concurrent_players_keep_distinct_uniforms() {
        let Some((device, queue)) = headless_gpu() else { return };
        let mut renderer = SurfaceRenderer::new(&device, rune_gpu::TextureFormat::Rgba8Unorm);
        renderer.set_srgb_blend(false);
        let mut grader = PlayerGrader::new(&device, &queue);

        let a = Player::file("a.mp4");
        let b = Player::file("b.mp4");
        let white = vec![255u8; 4 * 4 * 4];
        push_linear_bgra(&a, 4, 4, white.clone(), 1);
        push_linear_bgra(&b, 4, 4, white, 1);

        let wgsl = r#"
fn grade_custom(
    _primary: vec4<f32>,
    _secondary: vec4<f32>,
    _uv: vec2<f32>,
    params: array<vec4<f32>, 4>,
) -> vec4<f32> {
    return vec4<f32>(params[0].rgb, 1.0);
}
"#;
        a.set_grade_chain(Some(GradeChain::new().with_custom(
            CustomPass::new(wgsl).with_params([[1.0, 0.0, 0.0, 1.0], [0.0; 4], [0.0; 4], [0.0; 4]]),
        )));
        b.set_grade_chain(Some(GradeChain::new().with_custom(
            CustomPass::new(wgsl).with_params([[0.0, 0.0, 1.0, 1.0], [0.0; 4], [0.0; 4], [0.0; 4]]),
        )));

        let draws = [
            make_draw(&a, [0.0, 0.0, 4.0, 4.0]),
            make_draw(&b, [4.0, 0.0, 4.0, 4.0]),
        ];
        let out = render_frame(&device, &queue, &mut renderer, &mut grader, &draws, (8, 4));
        let left = out[8 + 1];
        let right = out[8 + 5];
        assert!(left[0] > 240 && left[2] < 10, "left={left:?}");
        assert!(right[2] > 240 && right[0] < 10, "right={right:?}");
    }

    fn solid_bgra(w: u32, h: u32, r: u8) -> Vec<u8> {
        let mut buf = vec![0u8; (w * h * 4) as usize];
        for px in buf.chunks_exact_mut(4) {
            px.copy_from_slice(&[0, 0, r, 255]);
        }
        buf
    }

    fn set_pts(player: &Player, pts: f64) {
        let mut c = crate::lock::lock(&player.shared.ctl);
        c.presented = Some(pts);
        c.time = pts;
    }

    fn assert_rgb_near(actual: [u8; 4], expected: [u8; 3], label: &str) {
        for ch in 0..3 {
            assert!(
                (i32::from(actual[ch]) - i32::from(expected[ch])).abs() <= 3,
                "{label}: actual={actual:?}, expected={expected:?}",
            );
        }
    }

    #[test]
    fn player_grader_temporal_history_ring_pause_and_flush() {
        let Some((device, queue)) = headless_gpu() else { return };
        let mut renderer = SurfaceRenderer::new(&device, rune_gpu::TextureFormat::Rgba8Unorm);
        renderer.set_srgb_blend(false);
        let mut grader = PlayerGrader::new(&device, &queue);

        let player = Player::file("temporal.mp4");
        // Mode 0: (curr.r, prev.r, prev2.r).
        // Mode 1: (history_count / 4, frame_index / 8, phase).
        // Mode 2: (pts, prev_pts, frame_duration).
        let wgsl = r#"
fn grade_custom(
    primary: vec4<f32>,
    _secondary: vec4<f32>,
    uv: vec2<f32>,
    params: array<vec4<f32>, 4>,
) -> vec4<f32> {
    if params[0].x > 1.5 {
        return vec4<f32>(grade_pts(), grade_prev_pts(), grade_frame_duration(), 1.0);
    }
    if params[0].x > 0.5 {
        return vec4<f32>(
            f32(grade_history_count()) / 4.0,
            f32(grade_frame_index()) / 8.0,
            grade_phase(),
            1.0,
        );
    }
    let p1 = grade_sample_prev(uv);
    let p2 = grade_sample_prev2(uv);
    return vec4<f32>(primary.r, p1.r, p2.r, 1.0);
}
"#;
        let make_chain = |mode: f32| {
            GradeChain::new().with_custom(
                CustomPass::new(wgsl)
                    .with_history_frames(2)
                    .with_params([[mode, 0.0, 0.0, 0.0], [0.0; 4], [0.0; 4], [0.0; 4]]),
            )
        };
        player.set_grade_chain(Some(make_chain(0.0)));
        let draw = [make_draw(&player, [0.0, 0.0, 4.0, 4.0])];

        // Frame 1: no history yet -> prev and prev2 fall back to curr.
        set_pts(&player, 0.1);
        push_linear_bgra(&player, 4, 4, solid_bgra(4, 4, 50), 1);
        let f1 = render_frame(&device, &queue, &mut renderer, &mut grader, &draw, (4, 4));
        assert_rgb_near(f1[5], [50, 50, 50], "f1");
        let compiles = grader.primary_pipeline_stats().expect("runner").compiles;

        // Frame 2: [100, 50, 50].
        set_pts(&player, 0.2);
        push_linear_bgra(&player, 4, 4, solid_bgra(4, 4, 100), 2);
        let f2 = render_frame(&device, &queue, &mut renderer, &mut grader, &draw, (4, 4));
        assert_rgb_near(f2[5], [100, 50, 50], "f2");

        // Frame 3: [150, 100, 50].
        set_pts(&player, 0.3);
        push_linear_bgra(&player, 4, 4, solid_bgra(4, 4, 150), 3);
        let f3 = render_frame(&device, &queue, &mut renderer, &mut grader, &draw, (4, 4));
        assert_rgb_near(f3[5], [150, 100, 50], "f3");

        // Frame 4: [200, 150, 100] — rotates and reuses oldest ring slot (1 output + 3 ring slots).
        set_pts(&player, 0.4);
        push_linear_bgra(&player, 4, 4, solid_bgra(4, 4, 200), 4);
        let f4 = render_frame(&device, &queue, &mut renderer, &mut grader, &draw, (4, 4));
        assert_rgb_near(f4[5], [200, 150, 100], "f4");
        let (used_bytes, pool_bytes, allocs) = grader.residency();
        let slot_bytes = crate::grade::target_byte_size(4, 4, rune_gpu::TextureFormat::Rgba16Float);
        assert_eq!(used_bytes, slot_bytes * 4);
        assert_eq!(pool_bytes, 0, "single temporal stage ingests straight into ring slot");
        assert_eq!(allocs, 4);

        // Pause + unchanged redraw skips re-encode and keeps output.
        player.pause();
        let enc_before = grader.encode_count();
        let f4_same = render_frame(&device, &queue, &mut renderer, &mut grader, &draw, (4, 4));
        assert_eq!(grader.encode_count(), enc_before);
        assert_eq!(f4_same[5], f4[5]);

        // Pause + uniform edit re-renders with preserved history, metadata, and timestamps.
        player.set_grade_chain(Some(make_chain(1.0)));
        let meta = render_frame(&device, &queue, &mut renderer, &mut grader, &draw, (4, 4));
        // history_count=2 -> 0.5 (128), frame_index=3 -> 0.375 (96), phase=1.0 (255).
        assert_rgb_near(meta[5], [128, 96, 255], "paused meta");

        player.set_grade_chain(Some(make_chain(2.0)));
        let timing = render_frame(&device, &queue, &mut renderer, &mut grader, &draw, (4, 4));
        // pts=0.4 (102), prev_pts=0.3 (77), frame_duration=0.1 (26).
        assert_rgb_near(timing[5], [102, 77, 26], "paused timing");

        player.set_grade_chain(Some(make_chain(0.0)));
        let f4_again = render_frame(&device, &queue, &mut renderer, &mut grader, &draw, (4, 4));
        assert_rgb_near(f4_again[5], [200, 150, 100], "paused preserved");
        assert_eq!(grader.primary_pipeline_stats().expect("runner").compiles, compiles);

        // Seek while old frame 4 is still on screen clears history, and first post-seek frame 5
        // also starts fresh without blending against stale frame 4.
        player.seek(0.8);
        let f4_seeking = render_frame(&device, &queue, &mut renderer, &mut grader, &draw, (4, 4));
        assert_rgb_near(f4_seeking[5], [200, 200, 200], "seek in flight");

        set_pts(&player, 0.8);
        push_linear_bgra(&player, 4, 4, solid_bgra(4, 4, 220), 5);
        let f5 = render_frame(&device, &queue, &mut renderer, &mut grader, &draw, (4, 4));
        assert_rgb_near(f5[5], [220, 220, 220], "post-seek f5");

        set_pts(&player, 0.9);
        push_linear_bgra(&player, 4, 4, solid_bgra(4, 4, 240), 6);
        let f6 = render_frame(&device, &queue, &mut renderer, &mut grader, &draw, (4, 4));
        assert_rgb_near(f6[5], [240, 220, 220], "f6");

        // Backwards PTS (native gapless loop) flushes history.
        set_pts(&player, 0.0);
        push_linear_bgra(&player, 4, 4, solid_bgra(4, 4, 60), 7);
        let f7 = render_frame(&device, &queue, &mut renderer, &mut grader, &draw, (4, 4));
        assert_rgb_near(f7[5], [60, 60, 60], "loop f7");

        // Rate change flushes history.
        player.set_rate(1.5);
        set_pts(&player, 0.1);
        push_linear_bgra(&player, 4, 4, solid_bgra(4, 4, 80), 8);
        let f8 = render_frame(&device, &queue, &mut renderer, &mut grader, &draw, (4, 4));
        assert_rgb_near(f8[5], [80, 80, 80], "rate f8");

        // Resolution change flushes history and resizes output + ring.
        set_pts(&player, 0.2);
        push_linear_bgra(&player, 8, 8, solid_bgra(8, 8, 120), 9);
        let draw8 = [make_draw(&player, [0.0, 0.0, 8.0, 8.0])];
        let f9 = render_frame(&device, &queue, &mut renderer, &mut grader, &draw8, (8, 8));
        assert_eq!(grader.output_size(player.surface()), Some([8, 8]));
        assert_rgb_near(f9[10], [120, 120, 120], "resize f9");

        // Clearing the chain frees the output entry and all history ring slots.
        player.set_grade_chain(None);
        let _ = render_frame(&device, &queue, &mut renderer, &mut grader, &draw8, (8, 8));
        assert_eq!(grader.entry_count(), 0);
        assert_eq!(grader.residency().0, 0);
    }

    #[test]
    fn player_grader_temporal_interpolation_subframes_and_depth_one() {
        use super::super::Clock;
        use super::super::grade::GradeCadence;

        let Some((device, queue)) = headless_gpu() else { return };
        let mut renderer = SurfaceRenderer::new(&device, rune_gpu::TextureFormat::Rgba8Unorm);
        renderer.set_srgb_blend(false);
        let mut grader = PlayerGrader::new(&device, &queue);

        let player = Player::file("interp.mp4");
        let wgsl = r#"
fn grade_custom(
    primary: vec4<f32>,
    _secondary: vec4<f32>,
    uv: vec2<f32>,
    _params: array<vec4<f32>, 4>,
) -> vec4<f32> {
    let prev = grade_sample_prev(uv);
    let blended = mix(prev.r, primary.r, grade_phase());
    return vec4<f32>(blended, f32(grade_history_count()) / 2.0, grade_phase(), 1.0);
}
"#;
        player.set_grade_cadence(GradeCadence::Subframes(2));
        player.set_grade_chain(Some(
            GradeChain::new().with_custom(CustomPass::new(wgsl).with_history_frames(1)),
        ));
        let draw = [make_draw(&player, [0.0, 0.0, 4.0, 4.0])];

        set_pts(&player, 0.0);
        push_linear_bgra(&player, 4, 4, solid_bgra(4, 4, 0), 1);
        player.shared.grade.step_cadence(Clock::Virtual(0.0), Some(1), true, 1.0, 0.1, 0, None);
        let f1 = render_frame(&device, &queue, &mut renderer, &mut grader, &draw, (4, 4));
        assert_rgb_near(f1[5], [0, 0, 255], "interp f1");

        // Frame 2 arrives at t=0.1 -> subframe 0 (phase 0.5 -> midpoint 100).
        set_pts(&player, 0.1);
        push_linear_bgra(&player, 4, 4, solid_bgra(4, 4, 200), 2);
        player.shared.grade.step_cadence(Clock::Virtual(0.1), Some(2), true, 1.0, 0.1, 0, None);
        let mid = render_frame(&device, &queue, &mut renderer, &mut grader, &draw, (4, 4));
        assert_rgb_near(mid[5], [100, 128, 128], "interp mid");

        // Subframe 1 at t=0.15 -> phase 1.0 -> full frame 2 (200), without pushing a new frame.
        let (_, bump) =
            player.shared.grade.step_cadence(Clock::Virtual(0.15), Some(2), true, 1.0, 0.1, 0, None);
        assert!(bump);
        let end = render_frame(&device, &queue, &mut renderer, &mut grader, &draw, (4, 4));
        assert_rgb_near(end[5], [200, 128, 255], "interp end");

        // Depth 1 caps residency at 1 output + 2 ring slots (3 textures total).
        assert_eq!(grader.residency().2, 3);
    }
}
