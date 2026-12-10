//! Isolated headless parity gate for banded 2-stop linear gradient triangles,
//! comparing single-instance banded GPU rendering against legacy CPU band slicing.
//!
//! Renders every fixture through BOTH:
//!   (a) unmodified production Rune (`Runtime` + `Renderer` CPU-banded `Shape::fill_gradient`), and
//!   (b) the experimental 128-byte banded 2-stop `Instance` ABI + `banded.wgsl` pipeline,
//! then reports exact triangle-count / logical-byte reduction, conservative eligibility classifier
//! coverage and rejection reasons, and raw byte-level pixel diffs (`0` differing bytes target).
//!
//! Run:
//!   cargo run -p rune --example gradient_triangle_parity
//!   cargo run -p rune --example gradient_triangle_parity -- --strict

mod classify;
mod fixtures;
mod legacy;
mod pack;
mod pipeline;

use rune::render::{
    Gpu, Instance, KIND_LAYER, KIND_TRIANGLE, NO_CLIP, OFFSCREEN_FORMAT, OFFSCREEN_FORMAT_LINEAR,
    Offscreen, Renderer,
};
use rune::{Cx, El, Env, Runtime, canvas, el, wgpu};

use crate::fixtures::{Fixture, all_fixtures};
use crate::pack::{EmitMode, EmitStats, emit_shape_banded};
use crate::pipeline::{BandedPipeline, PixelDiff, diff_raw_bytes};

fn build_fixture_view(fixture: &Fixture, _: &mut Cx<Fixture>) -> El {
    let mut children = Vec::with_capacity(fixture.items.len());
    let offset = fixture.clip_box.map_or([0.0, 0.0], |cb| cb.origin_pt);
    for (idx, item) in fixture.items.iter().enumerate() {
        let mut node = canvas(item.shape.clone())
            .key(format!("grad-{idx}"))
            .absolute(item.origin_pt[0] - offset[0], item.origin_pt[1] - offset[1])
            .size(item.size_pt[0], item.size_pt[1]);
        if !fixture.pixel_snap {
            node = node.pixel_snap(false);
        }
        children.push(node);
    }

    let root = el().w_full().h_full().fill(fixture.bg);
    if let Some(cb) = fixture.clip_box {
        let mut box_el = el()
            .key("clip-box")
            .absolute(cb.origin_pt[0], cb.origin_pt[1])
            .size(cb.size_pt[0], cb.size_pt[1])
            .clip_soft(cb.soft_fade)
            .clip_rounded(cb.rounded_radius)
            .children(children);
        if !fixture.pixel_snap {
            box_el = box_el.pixel_snap(false);
        }
        root.child(box_el)
    } else {
        root.children(children)
    }
}

fn format_name(format: wgpu::TextureFormat) -> &'static str {
    match format {
        wgpu::TextureFormat::Rgba8Unorm => "Rgba8Unorm(srgb)",
        wgpu::TextureFormat::Rgba8UnormSrgb => "Rgba8UnormSrgb(lin)",
        wgpu::TextureFormat::Rgba16Float => "Rgba16Float(hdr)",
        _ => "Other",
    }
}

fn format_diff(diff: &PixelDiff, format: wgpu::TextureFormat) -> String {
    if diff.diff_bytes == 0 {
        return "diff_bytes=0 (EXACT)".to_string();
    }
    let delta = if format == wgpu::TextureFormat::Rgba16Float {
        format!("max_delta={:.6}", diff.max_f32_delta)
    } else {
        format!("max_lsb={}", diff.max_u8_delta)
    };
    let first = diff.first_diff.as_ref().map_or_else(String::new, |f| {
        format!(" first=({},{}) ref={} cand={}", f.x, f.y, f.reference, f.candidate)
    });
    format!("diff_bytes={} diff_px={} {delta}{first}", diff.diff_bytes, diff.diff_pixels)
}

fn pack_fixture(
    fixture: &Fixture,
    srgb_blend: bool,
    clip: [f32; 4],
    packed_fade: [u32; 4],
    mode: EmitMode,
) -> (Vec<Instance>, EmitStats) {
    let mut instances = Vec::new();
    let mut total = EmitStats::default();
    let s = fixture.scale;
    for item in &fixture.items {
        let origin = if fixture.pixel_snap {
            [(item.origin_pt[0] * s).round(), (item.origin_pt[1] * s).round()]
        } else {
            [item.origin_pt[0] * s, item.origin_pt[1] * s]
        };
        let st = emit_shape_banded(
            &mut instances,
            &item.shape,
            origin,
            [s, s],
            fixture.pixel_snap,
            1.0,
            srgb_blend,
            clip,
            packed_fade,
            mode,
        );
        total.add_assign(&st);
    }
    (instances, total)
}

struct FormatRun {
    legacy_tris: usize,
    gated_stats: EmitStats,
    gated_diff: PixelDiff,
    ungated_stats: EmitStats,
    ungated_diff: PixelDiff,
    continuous_diff: Option<PixelDiff>,
}

fn run_fixture_format(
    gpu: &Gpu,
    renderer: &mut Renderer,
    banded: &BandedPipeline,
    fixture: &Fixture,
    format: wgpu::TextureFormat,
) -> FormatRun {
    let dw = (fixture.viewport_pt.0 * fixture.scale).round() as u32;
    let dh = (fixture.viewport_pt.1 * fixture.scale).round() as u32;
    let srgb_blend = renderer.srgb_blend();

    let mut rt = Runtime::new(
        fixture.clone(),
        build_fixture_view,
        fixture.viewport_pt,
        Env::new(true, fixture.scale),
    );
    rt.set_srgb_blend(srgb_blend);
    let _dirty = rt.frame(0.0);

    let layer_count = rt.instances().iter().filter(|i| i.params[1] == KIND_LAYER).count();
    assert_eq!(layer_count, 0, "fixture {} unexpectedly opened a KIND_LAYER", fixture.name);

    let legacy_tris = rt.instances().iter().filter(|i| i.params[1] == KIND_TRIANGLE).count();
    let (clip, packed_fade) = rt
        .instances()
        .iter()
        .find(|i| i.params[1] == KIND_TRIANGLE)
        .map_or((NO_CLIP, [0; 4]), |i| (i.clip, i.fade));

    let ref_target = Offscreen::with_format(&gpu.device, dw, dh, format);
    renderer.render_runtime_to_offscreen(&gpu.device, &gpu.queue, &ref_target, &mut rt);
    let ref_bytes = ref_target.read(&gpu.device);
    let clear = rt.clear_color();
    let fade_stops = rt.fade_stops();

    let (gated_insts, gated_stats) =
        pack_fixture(fixture, srgb_blend, clip, packed_fade, EmitMode::GatedHybrid);
    assert_eq!(
        gated_stats.legacy_tris_total, legacy_tris,
        "fixture {}: transform/cut mismatch against production Runtime ({} vs {})",
        fixture.name, gated_stats.legacy_tris_total, legacy_tris,
    );
    let gated_bytes = banded.render(&gpu.device, &gpu.queue, (dw, dh), clear, srgb_blend, fade_stops, &gated_insts);
    let gated_diff = diff_raw_bytes(&ref_bytes, &gated_bytes, dw, format);

    let (ungated_insts, ungated_stats) =
        pack_fixture(fixture, srgb_blend, clip, packed_fade, EmitMode::UngatedAll);
    let ungated_bytes = banded.render(&gpu.device, &gpu.queue, (dw, dh), clear, srgb_blend, fade_stops, &ungated_insts);
    let ungated_diff = diff_raw_bytes(&ref_bytes, &ungated_bytes, dw, format);

    let continuous_diff = fixture.test_continuous_control.then(|| {
        let (cont_insts, _) =
            pack_fixture(fixture, srgb_blend, clip, packed_fade, EmitMode::ContinuousControl);
        let cont_bytes = banded.render(&gpu.device, &gpu.queue, (dw, dh), clear, srgb_blend, fade_stops, &cont_insts);
        diff_raw_bytes(&ref_bytes, &cont_bytes, dw, format)
    });

    FormatRun { legacy_tris, gated_stats, gated_diff, ungated_stats, ungated_diff, continuous_diff }
}

fn print_run(name: &str, format: wgpu::TextureFormat, run: &FormatRun) {
    let t_leg = run.legacy_tris;
    let st = &run.gated_stats;
    let t_hyb = st.emitted_total;
    let saved_hyb = (t_leg as isize - t_hyb as isize) * 128;
    let ratio_hyb = if t_hyb == 0 { 0.0 } else { t_leg as f64 / t_hyb as f64 };
    let ratio_elig = if st.ears_eligible == 0 {
        0.0
    } else {
        st.legacy_tris_for_eligible as f64 / st.ears_eligible as f64
    };
    let saved_elig = (st.legacy_tris_for_eligible as isize - st.ears_eligible as isize) * 128;

    println!(
        "[{name} | {}] T_legacy={t_leg} -> T_hybrid={t_hyb} ({ratio_hyb:.2}x, {saved_hyb:+} B) | \
         eligible={}/{} ({:.1}%, eligible_only={:.2}x, {saved_elig:+} B) | GATED {}",
        format_name(format),
        st.ears_eligible,
        st.ears_eligible + st.ears_fallback,
        st.eligible_pct(),
        ratio_elig,
        format_diff(&run.gated_diff, format),
    );
    println!(
        "    ears: total={} eligible={} solid_outer={} fallback={} (fallback_tris={}) | rejects: {}",
        st.ears_total,
        st.ears_eligible,
        st.ears_solid_outer,
        st.ears_fallback,
        st.fallback_tris_emitted,
        st.rejects.format_nonzero(),
    );
    let u_emitted = run.ungated_stats.emitted_total;
    let u_ratio = if u_emitted == 0 { 0.0 } else { t_leg as f64 / u_emitted as f64 };
    let u_saved = (t_leg as isize - u_emitted as isize) * 128;
    println!(
        "    ungated probe: T_legacy={t_leg} -> E_all={u_emitted} ({u_ratio:.2}x, {u_saved:+} B) | {}",
        format_diff(&run.ungated_diff, format),
    );
    if let Some(cont) = &run.continuous_diff {
        println!(
            "    continuous control (8 px ramp): {}",
            format_diff(cont, format),
        );
    }
}

fn main() {
    let strict = std::env::args().any(|a| a == "--strict");
    let gpu = Gpu::headless();
    let info = gpu.adapter.get_info();
    println!(
        "=== Banded 2-Stop Gradient Triangle Parity Probe ===\n\
         adapter: {} ({:?}, {:?})\n",
        info.name, info.backend, info.device_type,
    );

    let formats = [OFFSCREEN_FORMAT, OFFSCREEN_FORMAT_LINEAR, wgpu::TextureFormat::Rgba16Float];
    let fixtures = all_fixtures();
    let mut gated_failures = 0usize;
    let mut total_checks = 0usize;
    let mut total_eligible_ears = 0usize;
    let mut continuous_control_checks = 0usize;
    let mut continuous_control_zero_diff = 0usize;

    for format in formats {
        let mut renderer = Renderer::new(&gpu.device, format);
        let banded = BandedPipeline::new(&gpu.device, format);
        println!("--- Target Format: {} ---", format_name(format));
        for fixture in &fixtures {
            if format != OFFSCREEN_FORMAT && !fixture.test_multi_format {
                continue;
            }
            if format == OFFSCREEN_FORMAT {
                println!("fixture `{}`: {}", fixture.name, fixture.description);
            }
            let run = run_fixture_format(&gpu, &mut renderer, &banded, fixture, format);
            print_run(fixture.name, format, &run);
            total_checks += 1;
            if format == OFFSCREEN_FORMAT {
                total_eligible_ears += run.gated_stats.ears_eligible;
            }
            if run.gated_diff.diff_bytes > 0 {
                gated_failures += 1;
            }
            if let Some(cont) = &run.continuous_diff {
                continuous_control_checks += 1;
                if cont.diff_bytes == 0 {
                    continuous_control_zero_diff += 1;
                }
            }
        }
        println!();
    }

    let continuous_ok = continuous_control_checks > 0 && continuous_control_zero_diff == 0;
    println!(
        "SUMMARY: checks={total_checks}, gated_exact_zero_byte_diff={}/{total_checks}, \
         gated_failures={gated_failures}, total_eligible_ears={total_eligible_ears}, \
         continuous_control_diverged={}/{continuous_control_checks}",
        total_checks - gated_failures,
        continuous_control_checks - continuous_control_zero_diff,
    );
    if strict && (gated_failures > 0 || total_eligible_ears == 0 || !continuous_ok) {
        if total_eligible_ears == 0 {
            eprintln!("STRICT FAIL: total_eligible_ears == 0 (gate cannot vacuously pass)");
        }
        if !continuous_ok {
            eprintln!(
                "STRICT FAIL: ContinuousControl showed 0 differing bytes on {continuous_control_zero_diff}/{continuous_control_checks} ramp checks"
            );
        }
        std::process::exit(1);
    }
}