//! `field.wgsl` tile culling must stream every primitive past `MAX_LOCAL = 256` per tile without
//! silent drops or atomic-race non-determinism, including on partially out-of-bounds edge tiles.
//! Skips cleanly when no adapter is found and `RUNE_ALLOW_NO_GPU=1` is set.

use rune::render::Gpu;
use rune_light::{FLAG_EMISSIVE, FLAG_GI_HINT, FLAG_OCCLUDER, Light, LightRenderer, Prim, Scene, Settings, cpu};

// Intentionally not multiples of 32 so `field_size = (50, 35)` exercises partially out-of-bounds
// 16x16 compute workgroups along both the right column (48..50) and bottom row (32..35).
const W: u32 = 100;
const H: u32 = 70;
const CLAMP: f32 = 256.0;

fn f16_to_f32(bits: u16) -> f32 {
    let sign = u32::from(bits >> 15) << 31;
    let exp = u32::from((bits >> 10) & 0x1f);
    let mant = u32::from(bits & 0x3ff);
    if exp == 0 {
        if mant == 0 {
            return f32::from_bits(sign);
        }
        let v = (mant as f32) * 2.0f32.powi(-24);
        return if sign != 0 { -v } else { v };
    }
    if exp == 31 {
        return f32::from_bits(sign | 0x7f80_0000 | (mant << 13));
    }
    f32::from_bits(sign | ((exp + 112) << 23) | (mant << 13))
}

fn solid_texture(device: &rune_gpu::Device, queue: &rune_gpu::Queue, format: rune_gpu::TextureFormat) -> rune_gpu::Texture {
    let tex = device.create_texture(&rune_gpu::TextureDescriptor {
        label: None,
        size: rune_gpu::Extent3d { width: W, height: H, depth_or_array_layers: 1 },
        mip_level_count: 1,
        sample_count: 1,
        dimension: rune_gpu::TextureDimension::D2,
        format,
        usage: rune_gpu::TextureUsages::RENDER_ATTACHMENT | rune_gpu::TextureUsages::TEXTURE_BINDING | rune_gpu::TextureUsages::COPY_SRC,
        view_formats: &[],
    });
    let view = tex.create_view(&Default::default());
    let mut enc = device.create_command_encoder(&Default::default());
    let pass = enc.begin_render_pass(&rune_gpu::RenderPassDescriptor {
        label: None,
        color_attachments: &[Some(rune_gpu::RenderPassColorAttachment {
            view: &view,
            depth_slice: None,
            resolve_target: None,
            ops: rune_gpu::Operations { load: rune_gpu::LoadOp::Clear(rune_gpu::Color::BLACK), store: rune_gpu::StoreOp::Store },
        })],
        ..Default::default()
    });
    drop(pass);
    queue.submit([enc.finish()]);
    tex
}

fn read_rgba16f_bytes(device: &rune_gpu::Device, queue: &rune_gpu::Queue, tex: &rune_gpu::Texture, w: u32, h: u32) -> Vec<u8> {
    let row_bytes = w * 8;
    let padded = row_bytes.div_ceil(256) * 256;
    let buf = device.create_buffer(&rune_gpu::BufferDescriptor {
        label: Some("field readback"),
        size: u64::from(padded * h),
        usage: rune_gpu::BufferUsages::COPY_DST | rune_gpu::BufferUsages::MAP_READ,
        mapped_at_creation: false,
    });
    let mut enc = device.create_command_encoder(&Default::default());
    enc.copy_texture_to_buffer(
        rune_gpu::TexelCopyTextureInfo { texture: tex, mip_level: 0, origin: rune_gpu::Origin3d::ZERO, aspect: rune_gpu::TextureAspect::All },
        rune_gpu::TexelCopyBufferInfo {
            buffer: &buf,
            layout: rune_gpu::TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(padded), rows_per_image: Some(h) },
        },
        rune_gpu::Extent3d { width: w, height: h, depth_or_array_layers: 1 },
    );
    queue.submit([enc.finish()]);
    let slice = buf.slice(..);
    slice.map_async(rune_gpu::MapMode::Read, |_| {});
    device.poll(rune_gpu::PollType::wait_indefinitely()).expect("poll");
    let data = slice.get_mapped_range().expect("mapped");
    let mut out = Vec::with_capacity((row_bytes * h) as usize);
    for y in 0..h as usize {
        out.extend_from_slice(&data[y * padded as usize..y * padded as usize + row_bytes as usize]);
    }
    drop(data);
    buf.unmap();
    out
}

fn decode_rgba16f(bytes: &[u8]) -> Vec<[f32; 4]> {
    bytes
        .as_chunks::<8>()
        .0
        .iter()
        .map(|px| {
            let f = |i: usize| f16_to_f32(u16::from_le_bytes([px[i], px[i + 1]]));
            [f(0), f(2), f(4), f(6)]
        })
        .collect()
}

struct FieldRig {
    gpu: Gpu,
    light: LightRenderer,
    base: rune_gpu::TextureView,
    text: rune_gpu::TextureView,
    target: rune_gpu::TextureView,
}

impl FieldRig {
    fn new() -> Option<Self> {
        let gpu = Gpu::test_headless()?;
        let base = solid_texture(&gpu.device, &gpu.queue, rune_gpu::TextureFormat::Rgba16Float).create_view(&Default::default());
        let text = solid_texture(&gpu.device, &gpu.queue, rune_gpu::TextureFormat::Rgba16Float).create_view(&Default::default());
        let target = solid_texture(&gpu.device, &gpu.queue, rune_gpu::TextureFormat::Rgba8Unorm).create_view(&Default::default());
        let light = LightRenderer::new(&gpu.device, &gpu.queue, W, H, rune_gpu::TextureFormat::Rgba8Unorm);
        Some(Self { gpu, light, base, text, target })
    }

    fn render_field_bytes(&mut self, prims: &[Prim]) -> ((u32, u32), Vec<u8>) {
        let lights = [Light::point(50.0, 35.0, 100.0)];
        let scene = Scene { prims, lights: &lights, settings: Settings::default(), emission: None };
        let mut enc = self.gpu.device.create_command_encoder(&Default::default());
        assert!(self.light.render(&self.gpu.device, &self.gpu.queue, &mut enc, &scene, &self.base, &self.text, &self.target));
        self.gpu.queue.submit([enc.finish()]);
        let size = self.light.field_size();
        let tex = self.light.inspect().field.texture().clone();
        let bytes = read_rgba16f_bytes(&self.gpu.device, &self.gpu.queue, &tex, size.0, size.1);
        (size, bytes)
    }
}

fn filler_occluder(i: usize) -> Prim {
    // Packed into [2..11, 2..11] so every primitive lies well within CLAMP=256 px of every tile.
    Prim::rect(2.0 + (i % 6) as f32, 2.0 + ((i / 6) % 6) as f32, 4.0, 4.0).floating(1.0, 5.0)
}

fn sd_box(pr: &Prim, p: [f32; 2]) -> f32 {
    let half = [pr.rect[2] * 0.5, pr.rect[3] * 0.5];
    let q = [(p[0] - pr.rect[0] - half[0]).abs() - half[0], (p[1] - pr.rect[1] - half[1]).abs() - half[1]];
    q[0].max(q[1]).min(0.0) + q[0].max(0.0).hypot(q[1].max(0.0))
}

#[test]
fn field_streams_past_max_local_without_dropping_occluders_or_emitters() {
    let Some(mut rig) = FieldRig::new() else { return };

    // 520 occluders force 3 streamed batches of MAX_LOCAL=256 on every tile (viewport diagonal ~122 < 256).
    let mut prims: Vec<Prim> = (0..520).map(filler_occluder).collect();
    // Index 520 (3rd batch): occluder inside the partially out-of-bounds bottom-right corner tile (wid=(3,2)).
    prims.push(Prim::rect(86.0, 56.0, 14.0, 14.0).floating(12.0, 28.0));
    // Index 521 (3rd batch): occluder inside tile (0,0).
    prims.push(Prim::rect(16.0, 16.0, 12.0, 12.0).floating(6.0, 18.0));
    // Index 522 (3rd batch): emissive-only primitive.
    prims.push(Prim::rect(48.0, 28.0, 12.0, 12.0).emissive([1.0, 0.5, 0.2]));
    // Index 523 (3rd batch): GI-hint-only primitive.
    prims.push(Prim::rect(24.0, 48.0, 10.0, 10.0).gi_hint());
    // Index 524 (3rd batch): flat surface (flags == 0) that must be ignored by the field shader.
    prims.push(Prim::rect(62.0, 48.0, 12.0, 12.0));

    let ((fw, fh), bytes) = rig.render_field_bytes(&prims);
    assert_eq!((fw, fh), (50, 35));
    let field = decode_rgba16f(&bytes);

    let at = |fx: u32, fy: u32| field[(fy * fw + fx) as usize];

    // Direct interior checks on third-batch primitives (all exact in f16).
    let edge_occ = at(48, 33); // device px (97, 67) inside [86..100, 56..70] on partial tile (3,2)
    assert_eq!([edge_occ[0], edge_occ[1], edge_occ[2]], [-3.0, 12.0, 28.0], "partial edge tile dropped prim 520: {edge_occ:?}");

    let tile0_occ = at(10, 10); // device px (21, 21) inside [16..28, 16..28] on tile (0,0)
    assert_eq!([tile0_occ[0], tile0_occ[1], tile0_occ[2]], [-5.0, 6.0, 18.0], "tile (0,0) dropped prim 521: {tile0_occ:?}");

    let emit_texel = at(26, 16); // device px (53, 33) inside [48..60, 28..40]
    assert_eq!(emit_texel[3], -5.0, "dropped emissive prim 522 from GI distance: {emit_texel:?}");

    let hint_texel = at(14, 26); // device px (29, 53) inside [24..34, 48..58]
    assert_eq!(hint_texel[3], -5.0, "dropped GI-hint prim 523 from GI distance: {hint_texel:?}");

    // Full-field parity against the exact CPU reference.
    for fy in 0..fh {
        for fx in 0..fw {
            let p = [(fx as f32 + 0.5) * 2.0, (fy as f32 + 0.5) * 2.0];
            let got = at(fx, fy);
            let occ = cpu::field(&prims, p);
            let want_d = occ[0].min(CLAMP);
            assert!(
                (got[0] - want_d).abs() < 0.15,
                "occluder SDF mismatch at ({fx},{fy}): got={} want={want_d}",
                got[0]
            );
            // Check nearest occluder z whenever two distinct z ranges are not tied within 1e-3 px.
            let mut other_z_best = CLAMP;
            for pr in prims.iter().filter(|pr| pr.flags() & FLAG_OCCLUDER != 0) {
                if [pr.z[0].to_bits(), pr.z[1].to_bits()] != [occ[1].to_bits(), occ[2].to_bits()] {
                    other_z_best = other_z_best.min(sd_box(pr, p));
                }
            }
            if other_z_best - want_d > 1e-3 {
                assert_eq!(
                    [got[1], got[2]],
                    [occ[1], occ[2]],
                    "nearest occluder z mismatch at ({fx},{fy}): got={:?} want={:?}",
                    [got[1], got[2]],
                    [occ[1], occ[2]]
                );
            }
            let want_gi = prims
                .iter()
                .filter(|pr| pr.flags() & (FLAG_EMISSIVE | FLAG_GI_HINT) != 0)
                .fold(CLAMP, |acc, pr| acc.min(sd_box(pr, p)));
            assert!(
                (got[3] - want_gi).abs() < 0.15,
                "GI distance mismatch at ({fx},{fy}): got={} want={want_gi}",
                got[3]
            );
        }
    }
}

#[test]
fn field_batch_boundaries_preserve_final_primitive() {
    let Some(mut rig) = FieldRig::new() else { return };

    for count in [0usize, 1, 255, 256, 257, 511, 512, 513] {
        let mut prims = Vec::with_capacity(count);
        if count > 0 {
            prims.extend((0..count - 1).map(filler_occluder));
            prims.push(Prim::rect(40.0, 24.0, 16.0, 16.0).floating(9.0, 21.0));
        }
        let ((fw, fh), bytes) = rig.render_field_bytes(&prims);
        let field = decode_rgba16f(&bytes);
        if count == 0 {
            assert!(
                field.iter().all(|&v| v == [CLAMP, 0.0, 0.0, CLAMP]),
                "empty scene must fill field with [CLAMP, 0, 0, CLAMP]"
            );
        } else {
            // Texel (23, 15) -> device px (47, 31) inside [40..56, 24..40] (distance -7.0, exact in f16).
            assert!(23 < fw && 15 < fh);
            let got = field[(15 * fw + 23) as usize];
            assert_eq!(got, [-7.0, 9.0, 21.0, CLAMP], "count={count} dropped or corrupted trailing prim: {got:?}");
        }
    }
}

#[test]
fn field_tiebreak_and_repeatability_are_deterministic_past_max_local() {
    let Some(mut rig) = FieldRig::new() else { return };

    let cases = [
        ("batch0-vs-batch1", 17usize, [3.0f32, 11.0], 400usize, [20.0f32, 44.0]),
        ("batch1-vs-batch2", 260, [7.0, 19.0], 540, [30.0, 50.0]),
        ("within-batch1", 310, [5.0, 15.0], 350, [25.0, 35.0]),
    ];

    for (label, low_idx, low_z, high_idx, high_z) in cases {
        let mut prims: Vec<Prim> = (0..600).map(filler_occluder).collect();
        prims[low_idx] = Prim::rect(40.0, 24.0, 20.0, 20.0).floating(low_z[0], low_z[1]);
        prims[high_idx] = Prim::rect(40.0, 24.0, 20.0, 20.0).floating(high_z[0], high_z[1]);

        let ((fw, _fh), first_bytes) = rig.render_field_bytes(&prims);
        let field = decode_rgba16f(&first_bytes);
        // Texel (24, 16) -> device px (49, 33) inside [40..60, 24..44] (distance -9.0, exact in f16).
        let got = field[(16 * fw + 24) as usize];
        assert_eq!(
            [got[0], got[1], got[2]],
            [-9.0, low_z[0], low_z[1]],
            "{label}: expected lowest index {low_idx} ({low_z:?}) to win tie over {high_idx} ({high_z:?}), got {got:?}"
        );

        // Repeat rendering 3 more times and confirm bit-identical raw f16 output (no atomic race drift).
        for run in 1..4 {
            let (_, next_bytes) = rig.render_field_bytes(&prims);
            assert_eq!(next_bytes, first_bytes, "{label}: field output drifted on repeat frame {run}");
        }
    }
}
