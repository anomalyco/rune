use super::grade::{
    MAX_GRADE_OUTPUT_SCALE, MIN_GRADE_OUTPUT_SCALE, any_grade_active, sanitize_output_scale,
    scaled_output_size,
};
use super::Player;
use crate::grade::{CustomPass, GradeChain, PrimaryGrade};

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
}
