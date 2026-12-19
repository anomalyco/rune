#[allow(unused_imports)]
use crate::runtime::paint::PaintSlotExt as _;
use super::*;
use crate::{
    Color, Cx, El, Env, FontSmoothing, Runtime, ScrollSpec, Span, TextStyle, col, rich, text,
};
use std::rc::Rc;

fn rgb(r: f32, g: f32, b: f32) -> Color {
    Color { r, g, b, a: 1.0 }
}

fn instance_bytes<S>(rt: &Runtime<S>) -> Vec<u8> {
    bytemuck::cast_slice::<Instance, u8>(&rt.instances).to_vec()
}

/// Bit-exact comparison of all geometric and visual instance fields (excluding atlas shelf UV/page
/// placement order, which may differ when `whole_piece` pre-rasterizes ahead of `vis_lines`).
fn assert_instances_draw_bits_eq<S>(cached: &Runtime<S>, uncached: &Runtime<S>, ctx: &str) {
    assert_eq!(
        cached.instances.len(),
        uncached.instances.len(),
        "{ctx}: instance count mismatch"
    );
    for (idx, (a, b)) in cached.instances.iter().zip(&uncached.instances).enumerate() {
        assert_eq!(
            a.rect.map(f32::to_bits),
            b.rect.map(f32::to_bits),
            "{ctx}[{idx}]: rect"
        );
        assert_eq!(
            a.radii.map(f32::to_bits),
            b.radii.map(f32::to_bits),
            "{ctx}[{idx}]: radii"
        );
        assert_eq!(
            a.fill.map(f32::to_bits),
            b.fill.map(f32::to_bits),
            "{ctx}[{idx}]: fill"
        );
        assert_eq!(
            a.border.map(f32::to_bits),
            b.border.map(f32::to_bits),
            "{ctx}[{idx}]: border"
        );
        assert_eq!(
            a.params[0].to_bits(),
            b.params[0].to_bits(),
            "{ctx}[{idx}]: params[0]"
        );
        assert_eq!(
            a.params[1].to_bits(),
            b.params[1].to_bits(),
            "{ctx}[{idx}]: params[1]"
        );
        assert_eq!(
            a.params[3].to_bits(),
            b.params[3].to_bits(),
            "{ctx}[{idx}]: params[3]"
        );
        assert_eq!(
            a.clip.map(f32::to_bits),
            b.clip.map(f32::to_bits),
            "{ctx}[{idx}]: clip"
        );
        assert_eq!(a.fade, b.fade, "{ctx}[{idx}]: fade");
    }
}

fn make_glyph(
    rect: [f32; 4],
    fill: [f32; 4],
    coverage: f32,
    page: u16,
    lcd: bool,
    uv: [f32; 4],
) -> Instance {
    Instance {
        rect,
        radii: [lcd as u8 as f32, 0.0, 0.0, 0.0],
        fill,
        border: [0.0; 4],
        params: [0.0, KIND_GLYPH, page as f32, coverage],
        uv,
        clip: [0.0, 0.0, 500.0, 500.0],
        fade: [0; 4],
    }
}

fn meta_with_dist(
    key: u64,
    origin: [f32; 2],
    min_half_dist: [f32; 2],
    instances: &[Instance],
) -> QuadMeta {
    let mut cull = [
        f32::INFINITY,
        f32::INFINITY,
        f32::NEG_INFINITY,
        f32::NEG_INFINITY,
    ];
    let mut bounds = [
        f32::INFINITY,
        f32::INFINITY,
        f32::NEG_INFINITY,
        f32::NEG_INFINITY,
    ];
    for inst in instances {
        let (x0, y0) = (inst.rect[0], inst.rect[1]);
        let (x1, y1) = (x0 + inst.rect[2], y0 + inst.rect[3]);
        cull = [
            cull[0].min(x1),
            cull[1].min(y1),
            cull[2].max(x0),
            cull[3].max(y0),
        ];
        bounds = [
            bounds[0].min(x0),
            bounds[1].min(y0),
            bounds[2].max(x1),
            bounds[3].max(y1),
        ];
    }
    QuadMeta {
        key,
        origin,
        cull,
        bounds,
        margin: 40.0,
        lead: [0.0, 0.0],
        min_half_dist,
        dyadic_pens: [false, false],
        ltr_unindented: true,
    }
}

fn exact_live_bytes(tq: &TextQuads) -> usize {
    tq.entries.values().map(Entry::heap_bytes).sum()
}

/// Padded, inset, and centered text at fractional scales (`1.1`, `1.5`, `1.8`, `2.0`) under both
/// 4-phase (Windfoil/DirectWrite) and CoreGraphics (`FontSmoothing::On`) pipelines hits `TextQuads`
/// on integer device-pixel translations and matches uncached emission bit-for-bit.
#[test]
fn fractional_scales_padded_and_centered_text_hit_quads_and_match_uncached() {
    struct Pos {
        x: f32,
        y: f32,
    }
    fn view(p: &Pos, _: &mut Cx<Pos>) -> El {
        let spans = vec![
            Span {
                color: Some(rgb(0.9, 0.4, 0.2)),
                ..Span::new(0, 6)
            },
            Span {
                color: Some(rgb(0.2, 0.75, 0.55)),
                ..Span::new(7, 13)
            },
        ];
        col()
            .w_full()
            .h_full()
            .pl(p.x)
            .pt(p.y)
            .child(
                rich("steady labels shift cleanly", spans)
                    .w(240.0)
                    .pl(7.3)
                    .pt(3.3)
                    .font(TextStyle::new(13.0, 500.0))
                    .key("padded"),
            )
            .child(
                text("centered")
                    .w(180.0)
                    .pl(5.3)
                    .pt(4.3)
                    .align(crate::Align::Center)
                    .font(TextStyle::new(14.0, 400.0))
                    .key("centered"),
            )
    }

    for mode in [FontSmoothing::WindfoilChromium, FontSmoothing::On] {
        for scale in [1.1f32, 1.5, 1.8, 2.0] {
            let mut cached = Runtime::new(
                Pos { x: 10.0, y: 12.0 },
                view,
                (420.0, 320.0),
                Env::new(true, scale),
            );
            let mut uncached = Runtime::new(
                Pos { x: 10.0, y: 12.0 },
                view,
                (420.0, 320.0),
                Env::new(true, scale),
            );
            cached.set_font_smoothing(mode);
            uncached.set_font_smoothing(mode);
            uncached.paint.text_quads.or_insert().set_limits(0, 0);

            cached.frame(0.0);
            uncached.frame(0.0);
            assert_eq!(
                instance_bytes(&cached),
                instance_bytes(&uncached),
                "mode={mode:?} scale={scale}: initial frame must match uncached"
            );

            // Shift by exact integer device pixels (`k / scale` pt) vertically, horizontally, and
            // diagonally while the leaves keep non-dyadic `pl(7.3)/pt(3.3)` and centered origins.
            let px_steps: [(f32, f32); 6] = [
                (0.0, 1.0),
                (0.0, 17.0),
                (0.0, 140.0),
                (5.0, 140.0),
                (23.0, 95.0),
                (0.0, 12.0),
            ];
            let mut total_hits = 0u64;
            for (step, &(dx_px, dy_px)) in px_steps.iter().enumerate() {
                let nx = 10.0 + dx_px / scale;
                let ny = 12.0 + dy_px / scale;
                let copies_before = cached.paint.quads_copied();
                for rt in [&mut cached, &mut uncached] {
                    rt.update(|p, tx| {
                        p.x = nx;
                        p.y = ny;
                        tx.instant();
                    });
                    rt.paint.keep.or_insert().off_once = true;
                    rt.frame((step as f64 + 1.0) / 120.0);
                }
                total_hits += cached.paint.quads_copied() - copies_before;
                assert_eq!(
                    instance_bytes(&cached),
                    instance_bytes(&uncached),
                    "mode={mode:?} scale={scale} step={step} ({dx_px}, {dy_px}): translated quads must match uncached bit-for-bit"
                );
                assert_eq!(cached.stats.glyphs, uncached.stats.glyphs);
            }
            assert!(
                total_hits >= 6,
                "mode={mode:?} scale={scale}: expected fractional-scale TextQuads translation hits, got {total_hits}"
            );
        }
    }
}

/// `valid_axis_delta`, `x_half_dist`, and `y_half_dist` admit integer translations on non-dyadic
/// fractional origins when strictly clear of rounding boundaries, and fail closed near `.5` /
/// subpixel-phase discontinuities (matching uncached emission bit-for-bit).
#[test]
fn valid_axis_delta_and_boundary_guards_fail_closed() {
    // Non-dyadic origin where `268.8f32 - 108.8f32 = 159.999985 != 160.0`:
    let old_y = 108.8f32;
    let new_y = 268.8f32;
    assert_ne!(new_y - old_y, 160.0);
    assert_eq!(valid_axis_delta_for_test(old_y, new_y, 0.0, false), None);
    assert_eq!(valid_axis_delta_for_test(old_y, new_y, 0.0, true), None);
    assert_eq!(
        valid_axis_delta_for_test(old_y, new_y, 0.05, false),
        Some(160.0)
    );
    // Inside the ULP guard band: fails closed to `None`.
    assert_eq!(valid_axis_delta_for_test(old_y, new_y, 1e-5, false), None);
    // Integer shortcut never bypasses `min_half_dist` when `old` is non-dyadic or pens are
    // non-dyadic across an `f32` ULP boundary; exact dyadic pens + exact endpoints still pass.
    assert_eq!(
        valid_axis_delta_for_test(100.00001, 1000.0, 0.0, true),
        None
    );
    assert_eq!(valid_axis_delta_for_test(10.0, 1000.0, 0.0, false), None);
    assert_eq!(valid_axis_delta_for_test(10.0, 14.0, 0.0, true), Some(4.0));
    // Genuine fractional pixel shift (+0.5 px / +0.25 px) never fits inside `min_half_dist`.
    assert_eq!(valid_axis_delta_for_test(10.0, 10.5, 0.49, false), None);
    assert_eq!(valid_axis_delta_for_test(10.0, 10.25, 0.125, false), None);
    // Non-finite or out-of-range coordinates always fail closed.
    assert_eq!(valid_axis_delta_for_test(f32::NAN, 10.0, 0.25, true), None);
    assert_eq!(
        valid_axis_delta_for_test(10.0, f32::INFINITY, 0.25, true),
        None
    );
    assert_eq!(valid_axis_delta_for_test(10.0, 16_384.0, 0.25, true), None);

    // Direct `TextQuads::get` check: clear `min_half_dist` hits with exact integer delta; zero or
    // guard-band `min_half_dist` fails closed to `None`.
    let sample = make_glyph(
        [13.0, 109.0, 8.0, 12.0],
        [1.0; 4],
        1.0,
        0,
        false,
        [4.0, 8.0, 0.0, 0.0],
    );
    let layout_id = LayoutId::default();
    let clip = [0.0, 0.0, 600.0, 600.0];
    let mut tq = TextQuads::new();
    let clear_meta = meta_with_dist(7, [13.2, old_y], [0.05, 0.2], &[sample]);
    tq.insert(
        NodeId(1),
        0,
        layout_id,
        clear_meta,
        true,
        &[sample],
        &[(0, 8)],
    );
    let hit = tq
        .get(
            NodeId(1),
            0,
            layout_id,
            7,
            [13.2 + 40.0, new_y],
            clip,
            1.0,
            1.0,
        )
        .expect("clear non-dyadic translation must hit");
    assert_eq!(hit.delta, [40.0, 160.0]);
    let tight_meta = meta_with_dist(8, [13.2, old_y], [1e-6, 1e-6], &[sample]);
    tq.insert(
        NodeId(2),
        0,
        layout_id,
        tight_meta,
        true,
        &[sample],
        &[(0, 8)],
    );
    assert!(
        tq.get(NodeId(2), 0, layout_id, 8, [13.2, new_y], clip, 1.0, 1.0)
            .is_none(),
        "guard-band min_half_dist must fail closed"
    );

    // Proven clearance admits scrolling across `Y = 0`, including when a visible glyph lands on
    // exact `y0 == 0.0`, because `CachedQuads::to_inst` canonicalizes `-0.0` to `+0.0`.
    let cross_glyph = make_glyph(
        [10.0, 15.0, 8.0, 12.0],
        [1.0; 4],
        1.0,
        0,
        false,
        [4.0, 8.0, 0.0, 0.0],
    );
    let cross_meta = meta_with_dist(9, [10.2, 10.2], [0.05, 0.2], &[cross_glyph]);
    tq.insert(
        NodeId(3),
        0,
        layout_id,
        cross_meta,
        true,
        &[cross_glyph],
        &[(0, 8)],
    );
    let cross_hit = tq
        .get(NodeId(3), 0, layout_id, 9, [10.2, -9.8], clip, 1.0, 1.0)
        .expect("proven clearance crossing Y=0 away from exact y0==0 must hit");
    assert_eq!(cross_hit.delta, [0.0, -20.0]);
    let zero_hit = tq
        .get(NodeId(3), 0, layout_id, 9, [10.2, -4.8], clip, 1.0, 1.0)
        .expect("visible glyph landing on exact y0 == 0.0 must hit and canonicalize to +0.0");
    assert_eq!(zero_hit.delta, [0.0, -15.0]);
    let mut emitted = Vec::new();
    let mut cycles = crate::runtime::paint::keep::cycle::CyclePaint::default();
    zero_hit.emit_into(&mut emitted, &mut cycles, clip, [0; 4]);
    assert_eq!(emitted.len(), 1);
    assert_eq!(emitted[0].rect[1], 0.0);
    assert_ne!(
        emitted[0].rect[1].to_bits(),
        (-0.0f32).to_bits(),
        "visible glyph landing on exact y0 == 0.0 must emit +0.0 sign bits"
    );

    // Exact boundary checks for `y_half_dist` and `x_half_dist`.
    assert_eq!(
        y_half_dist_for_test(10.5),
        0.0,
        "exact .5 Y boundary has zero clearance"
    );
    assert_eq!(
        y_half_dist_for_test(-10.5),
        0.0,
        "negative .5 Y boundary has zero clearance"
    );
    assert!(
        y_half_dist_for_test(10.2) > 0.29,
        "10.2 is ~0.3 px clear of .5"
    );
    // Quarter-pen (`windows::glyph_x`) jumps at `(64*m + 31.5) / 256`.
    assert_eq!(
        x_half_dist_for_test(31.5 / 256.0, 0.0, 0.0, 16.0, true),
        0.0,
        "quarter-pen 31.5/256 boundary has zero clearance"
    );
    assert!(
        x_half_dist_for_test(0.0, 0.0, 0.0, 16.0, true) > 0.12,
        "quarter-pen 0.0 is ~63/512 px clear"
    );
    // CoreGraphics `steps = 2` (ppem = 24.0) jumps at `127.5 / 256` and `-0.5 / 256`.
    assert_eq!(
        x_half_dist_for_test(127.5 / 256.0, 0.0, 0.0, 24.0, false),
        0.0,
        "CoreText steps=2 127.5/256 boundary has zero clearance"
    );
    let want_ct2 = if cfg!(all(target_arch = "wasm32", target_os = "unknown")) {
        0.12
    } else {
        0.24
    };
    assert!(
        x_half_dist_for_test(64.0 / 256.0, 0.0, 0.0, 24.0, false) > want_ct2,
        "CoreText steps=2 midpoint 64/256 is well clear of boundaries"
    );

    // End-to-end boundary test: place baseline within <1e-5 of `k + 0.5` at 1.1x and shift across
    // a large integer delta where `f32` rounding flips the baseline side of `.5`.
    fn y_view(y: &f32, _: &mut Cx<f32>) -> El {
        col().w_full().h_full().pt(*y).child(
            text("Boundary guard check")
                .w(240.0)
                .font(TextStyle::new(14.0, 400.0))
                .key("bg"),
        )
    }
    let scale = 1.1f32;
    let mut probe = Runtime::new(10.0f32, y_view, (300.0, 260.0), Env::new(true, scale));
    probe.frame(0.0);
    let baseline = probe
        .tree
        .nodes
        .iter()
        .find(|n| n.key.as_deref() == Some("bg"))
        .unwrap()
        .text_layout()
        .unwrap()
        .single()
        .unwrap()
        .get(0)
        .unwrap()
        .items()
        .find_map(|it| match it {
            crate::text::PositionedItem::GlyphRun(gr) => Some(gr.baseline()),
            _ => None,
        })
        .unwrap();
    // Target `origin_y + baseline == 40.5` (inside the ULP guard band around `.5`).
    let target_y_px = 40.5f32 - baseline;
    let y0_pt = target_y_px / scale;
    let mut cached = Runtime::new(y0_pt, y_view, (300.0, 260.0), Env::new(true, scale));
    let mut uncached = Runtime::new(y0_pt, y_view, (300.0, 260.0), Env::new(true, scale));
    uncached.paint.text_quads.or_insert().set_limits(0, 0);
    cached.frame(0.0);
    uncached.frame(0.0);
    assert_eq!(instance_bytes(&cached), instance_bytes(&uncached));

    for (step, &dy_px) in [1.0f32, 31.0, 128.0, 199.0].iter().enumerate() {
        let ny_pt = (target_y_px + dy_px) / scale;
        for rt in [&mut cached, &mut uncached] {
            rt.update(|y, tx| {
                *y = ny_pt;
                tx.instant();
            });
            rt.paint.keep.or_insert().off_once = true;
            rt.frame((step as f64 + 1.0) / 120.0);
        }
        assert_eq!(
            instance_bytes(&cached),
            instance_bytes(&uncached),
            "step={step} dy_px={dy_px}: near-.5 baseline shift must match uncached bit-for-bit"
        );
    }
}

/// Partially-clipped multi-line code blocks up to 64 lines keep a stable whole-piece `TextQuads`
/// key as `vis_lines` shifts across scroll steps, hitting the cache on every step while clipping
/// per-glyph identically to uncached emission; blocks over 64 lines stay on the `vis_lines` path
/// and likewise match uncached output bit-for-bit.
#[test]
fn partially_clipped_code_block_up_to_64_lines_hits_quads_across_scroll() {
    const INTER: &[u8] = include_bytes!("../../../assets/Inter-Regular.ttf");
    const PLEX: &[u8] = include_bytes!("../../../assets/IBMPlexMono-Regular.ttf");
    let _fonts = crate::text::with_fonts(&[INTER, PLEX], ("Inter", "IBM Plex Mono"));
    let make_text = || crate::text::TextSystem::new(&[INTER, PLEX], ("Inter", "IBM Plex Mono"));
    fn code_view(line_count: &usize, _: &mut Cx<usize>) -> El {
        let mut body = String::new();
        let mut spans = Vec::new();
        for i in 0..*line_count {
            let start = body.len();
            body.push_str(&format!("let row_{i:02} = compute_value({i});\n"));
            spans.push(Span {
                color: Some(rgb(0.85, 0.45, 0.25)),
                ..Span::new(start, start + 3)
            });
            spans.push(Span {
                color: Some(rgb(0.35, 0.72, 0.92)),
                ..Span::new(start + 13, start + 26)
            });
        }
        let style = TextStyle {
            family: crate::Family::Mono,
            line_height: 18.0,
            ..TextStyle::new(13.0, 400.0)
        };
        col().w_full().h_full().pl(12.0).pt(10.0).child(
            col()
                .key("vp")
                .w(320.0)
                .h(120.0)
                .scroll(ScrollSpec {
                    stick_bottom: false,
                })
                .child(
                    rich(body, spans)
                        .w(300.0)
                        .pl(6.3)
                        .pt(4.3)
                        .font(style)
                        .key("code"),
                ),
        )
    }

    for scale in [1.1f32, 1.8, 2.0] {
        // 48-line block (<= 64): whole-piece cache survives vis_lines shifts across scroll steps.
        let mut cached = Runtime::with_text(48usize, code_view, (380.0, 200.0), Env::new(true, scale), make_text());
        let mut uncached = Runtime::with_text(48usize, code_view, (380.0, 200.0), Env::new(true, scale), make_text());
        uncached.paint.text_quads.or_insert().set_limits(0, 0);

        for r in [&mut cached, &mut uncached] {
            r.set_font_smoothing(FontSmoothing::WindfoilChromium);
            r.set_outline_gliding(false);
            r.set_wheel_glide(false);
            for _ in 0..10 {
                if !r.frame(1.0 / 120.0) {
                    break;
                }
            }
        }
        assert!(!uncached.paint.text_quads.or_init().is_enabled());
        assert_instances_draw_bits_eq(
            &cached,
            &uncached,
            &format!("48-line scale={scale} initial"),
        );

        let mut hits = 0u64;
        // Exact `-20.0` device px per scroll step keeps non-dyadic `.pt(4.3)` origins on integer
        // deltas while shifting `vis_lines` on every step. `uncached` (`set_limits(0, 0)`) takes
        // the `vis_lines` path while `cached` uses whole-piece caching.
        let step_pt = -20.0 / scale;
        for step in 0..16 {
            let copies_before = cached.paint.quads_copied();
            for r in [&mut cached, &mut uncached] {
                r.wheel(100.0, 60.0, step_pt);
                r.paint.keep.or_insert().off_once = true;
                r.frame(1.0 / 120.0);
            }
            hits += cached.paint.quads_copied() - copies_before;
            assert_instances_draw_bits_eq(
                &cached,
                &uncached,
                &format!("48-line scale={scale} step={step}"),
            );
            for (idx, inst) in cached.instances.iter().enumerate() {
                if inst.kind() == Some(crate::render::Kind::Glyph) && inst.rect[1] == 0.0 {
                    assert_eq!(
                        inst.rect[1].to_bits(),
                        0.0f32.to_bits(),
                        "48-line scale={scale} step={step} inst[{idx}]: rect[1] == 0.0 must be +0.0"
                    );
                }
            }
            assert_eq!(cached.stats.glyphs, uncached.stats.glyphs);
        }
        assert!(
            hits >= 12,
            "48-line scale={scale}: expected whole-piece TextQuads hits across vis_lines shifts, got {hits}/16"
        );
    }

    // Whole-piece uncacheable ring remembers layouts with offscreen colour/outline/incomplete fills
    // and clears on idle `rest` / `clear`.
    let mut ring_tq = TextQuads::new();
    let lid = LayoutId::default();
    assert!(ring_tq.is_enabled());
    assert!(!ring_tq.is_whole_uncacheable(lid));
    ring_tq.mark_whole_uncacheable(lid);
    assert!(ring_tq.is_whole_uncacheable(lid));
    ring_tq.rest(true, |_| true);
    assert!(!ring_tq.is_whole_uncacheable(lid));
    ring_tq.mark_whole_uncacheable(lid);
    ring_tq.clear();
    assert!(!ring_tq.is_whole_uncacheable(lid));

    // 72-line block (> 64): stays on vis_lines keying and still matches uncached bit-for-bit.
    let mut cached72 = Runtime::with_text(72usize, code_view, (380.0, 200.0), Env::new(true, 1.8), make_text());
    let mut uncached72 = Runtime::with_text(72usize, code_view, (380.0, 200.0), Env::new(true, 1.8), make_text());
    for r in [&mut cached72, &mut uncached72] {
        r.set_font_smoothing(FontSmoothing::WindfoilChromium);
        r.set_outline_gliding(false);
        r.set_wheel_glide(false);
    }
    uncached72.paint.text_quads.or_insert().set_limits(0, 0);
    cached72.frame(0.0);
    uncached72.frame(0.0);
    for step in 0..6 {
        for r in [&mut cached72, &mut uncached72] {
            r.wheel(100.0, 60.0, -20.0 / 1.8);
            r.paint.keep.or_insert().off_once = true;
            r.frame(1.0 / 120.0);
        }
        assert_eq!(
            instance_bytes(&cached72),
            instance_bytes(&uncached72),
            "72-line step={step}: must match uncached bit-for-bit"
        );
        assert_eq!(cached72.stats.glyphs, uncached72.stats.glyphs);
    }
}

/// Overwriting a multi-style + extra-UV `TextQuads` entry reuses `extra_styles`, `extra_uvs`, and
/// `style_map_scratch` capacity in place with exact byte accounting; `trim_unused` and idle `rest`
/// reclaim slack and release scratch buffers cleanly, including `piece_color_scratch`.
#[test]
fn reusable_side_buffers_and_scratch_avoid_realloc_and_trim_on_rest() {
    let layout_id = LayoutId::default();
    let mut tq = TextQuads::new();

    let build_src = |style_count: usize, uv_count: usize| -> Vec<Instance> {
        let n = style_count.max(uv_count);
        (0..n)
            .map(|i| {
                let s = i % style_count;
                let uv = if i < uv_count {
                    [12.5 + i as f32, 34.25, 0.0, 0.0]
                } else {
                    [4.0, 8.0, 0.0, 0.0]
                };
                make_glyph(
                    [10.0 + i as f32 * 8.0, 20.0, 8.0, 12.0],
                    [s as f32 / 32.0, 0.4, 0.7, 1.0],
                    1.0,
                    0,
                    false,
                    uv,
                )
            })
            .collect()
    };

    // Initial insert with 14 distinct styles (> STYLE_MAP_THRESHOLD = 8) and 10 extra UVs.
    let src14 = build_src(14, 10);
    let meta = meta_with_dist(1, [10.0, 20.0], [0.05, 0.2], &src14);
    tq.insert(NodeId(1), 0, layout_id, meta, true, &src14, &[(0, 14)]);
    assert_eq!(tq.bytes(), exact_live_bytes(&tq));
    let ((s_ptr0, s_cap0), (u_ptr0, u_cap0)) =
        tq.extra_ptrs_and_caps(NodeId(1), 0).expect("cached entry");
    assert!(s_cap0 >= 13 && u_cap0 >= 10);
    let (map_cap0, _) = tq.scratch_caps();
    assert!(
        map_cap0 >= 8,
        "style_map_scratch populated once for >=8 styles"
    );

    // Repeated overwrites at the same size reuse `extra_styles` and `extra_uvs` in place.
    for step in 1..=8u64 {
        let meta_step = meta_with_dist(step + 1, [10.0, 20.0], [0.05, 0.2], &src14);
        tq.insert(NodeId(1), 0, layout_id, meta_step, true, &src14, &[(0, 14)]);
        let ((s_ptr, s_cap), (u_ptr, u_cap)) =
            tq.extra_ptrs_and_caps(NodeId(1), 0).expect("cached entry");
        assert_eq!(
            (s_ptr, s_cap),
            (s_ptr0, s_cap0),
            "step={step}: extra_styles reused in place"
        );
        assert_eq!(
            (u_ptr, u_cap),
            (u_ptr0, u_cap0),
            "step={step}: extra_uvs reused in place"
        );
        assert_eq!(tq.bytes(), exact_live_bytes(&tq));
        if procwatch::gauges_enabled() {
            assert_eq!(tq.gauge_bytes(), tq.retained_bytes());
        }
    }

    // Overwrite with fewer styles/UVs leaving >25% slack, then active trim shrinks side slack.
    let src9 = build_src(9, 4);
    let meta9 = meta_with_dist(99, [10.0, 20.0], [0.05, 0.2], &src9);
    tq.insert(NodeId(1), 0, layout_id, meta9, true, &src9, &[(0, 9)]);
    assert_eq!(tq.bytes(), exact_live_bytes(&tq));
    tq.trim_unused(|_| true, |_| true);
    let ((_, s_cap_trim), (_, u_cap_trim)) =
        tq.extra_ptrs_and_caps(NodeId(1), 0).expect("cached entry");
    assert_eq!(s_cap_trim, 8, "active trim shrinks >25% extra_styles slack");
    assert_eq!(u_cap_trim, 4, "active trim shrinks >25% extra_uvs slack");
    assert_eq!(tq.bytes(), exact_live_bytes(&tq));

    // Idle rest releases style_map_scratch while keeping live entry exact.
    tq.rest(true, |_| true);
    assert_eq!(
        tq.scratch_caps(),
        (0, 0),
        "idle rest releases scratch tables"
    );
    assert_eq!(tq.bytes(), exact_live_bytes(&tq));
    if procwatch::gauges_enabled() {
        assert_eq!(tq.gauge_bytes(), tq.retained_bytes());
    }

    // End-to-end `piece_color_scratch` reuse across multi-paragraph `ColorSpan`s and drop on `rest`.
    let content: Rc<str> = Rc::from("first line alpha\nsecond line beta\nthird line gamma");
    let cspans: Rc<[crate::text::ColorSpan]> = Rc::from([
        crate::text::ColorSpan::new(0, 5, rgb(0.9, 0.3, 0.2)),
        crate::text::ColorSpan::new(17, 23, rgb(0.2, 0.8, 0.4)),
        crate::text::ColorSpan::new(34, 39, rgb(0.3, 0.5, 0.9)),
    ]);
    let mut rt = Runtime::new(
        (Rc::clone(&content), Rc::clone(&cspans)),
        |(c, s), _| {
            col().size(300.0, 160.0).child(
                rich(Rc::clone(c), Vec::new())
                    .color_spans_shared(Rc::clone(s))
                    .by_line()
                    .w_full()
                    .key("cs"),
            )
        },
        (320.0, 180.0),
        Env::new(true, 1.5),
    );
    rt.frame(0.0);
    assert!(
        rt.paint.text_quads.or_init().scratch_caps().1 > 0,
        "multi-paragraph ColorSpans populate reusable piece_color_scratch"
    );
    rt.rest();
    assert_eq!(
        rt.paint.text_quads.or_init().scratch_caps(),
        (0, 0),
        "Runtime::rest() drops TextQuads scratch buffers"
    );
}
