#[allow(unused_imports)]
use crate::runtime::paint::PaintSlotExt as _;
use super::*;
use crate::{
    Color, Cx, Easing, El, Env, Key, KeyEvent, LoopSpec, Mods, Runtime, TextEdit, TextStyle, col,
    el, text, text_input,
};

const INTER: &[u8] = include_bytes!("../../../../assets/Inter-Regular.ttf");
const PLEX: &[u8] = include_bytes!("../../../../assets/IBMPlexMono-Regular.ttf");

/// Builds a `TextSystem` pinned to bundled static `Inter` and `IBM Plex Mono` so macOS
/// `ui-monospace` cannot resolve to variable `SFNSMono.ttf` and disable certified X-culling.
fn pinned_text() -> crate::text::TextSystem {
    let mut text = crate::text::TextSystem::new(&[INTER, PLEX], ("Inter", "IBM Plex Mono"));
    text.set_respect_user_font_smoothing(false);
    text
}

fn instance_bytes<S>(rt: &Runtime<S>) -> Vec<u8> {
    bytemuck::cast_slice::<Instance, u8>(&rt.instances).to_vec()
}

fn assert_instances_draw_bits_eq<S>(cached: &Runtime<S>, uncached: &Runtime<S>, ctx: &str) {
    assert_eq!(
        cached.instances.len(),
        uncached.instances.len(),
        "{ctx}: instance count mismatch"
    );
    for (idx, (a, b)) in cached.instances.iter().zip(&uncached.instances).enumerate() {
        assert_eq!(a.rect.map(f32::to_bits), b.rect.map(f32::to_bits), "{ctx}[{idx}]: rect");
        assert_eq!(a.radii.map(f32::to_bits), b.radii.map(f32::to_bits), "{ctx}[{idx}]: radii");
        assert_eq!(a.fill.map(f32::to_bits), b.fill.map(f32::to_bits), "{ctx}[{idx}]: fill");
        assert_eq!(a.border.map(f32::to_bits), b.border.map(f32::to_bits), "{ctx}[{idx}]: border");
        assert_eq!(a.params[0].to_bits(), b.params[0].to_bits(), "{ctx}[{idx}]: params[0]");
        assert_eq!(a.params[1].to_bits(), b.params[1].to_bits(), "{ctx}[{idx}]: params[1]");
        assert_eq!(a.params[3].to_bits(), b.params[3].to_bits(), "{ctx}[{idx}]: params[3]");
        assert_eq!(a.clip.map(f32::to_bits), b.clip.map(f32::to_bits), "{ctx}[{idx}]: clip");
        assert_eq!(a.fade, b.fade, "{ctx}[{idx}]: fade");
    }
}

fn sample_glyph_inst(x: f32, y: f32) -> Instance {
    Instance {
        rect: [x, y, 8.0, 12.0],
        radii: [0.0; 4],
        fill: [1.0, 1.0, 1.0, 1.0],
        border: [0.0; 4],
        params: [0.0, KIND_GLYPH, 0.0, 1.0],
        uv: [4.0, 8.0, 0.0, 0.0],
        clip: [0.0, 0.0, 500.0, 500.0],
        fade: [0; 4],
    }
}

fn sample_meta(key: u64, origin: [f32; 2], inst: &Instance) -> QuadMeta {
    let (x0, y0) = (inst.rect[0], inst.rect[1]);
    let (x1, y1) = (x0 + inst.rect[2], y0 + inst.rect[3]);
    QuadMeta {
        key,
        origin,
        cull: [x1, y1, x0, y0],
        bounds: [x0, y0, x1, y1],
        margin: 40.0,
        lead: [0.0, 0.0],
        min_half_dist: [0.1, 0.1],
        dyadic_pens: [true, true],
        ltr_unindented: true,
    }
}

struct EditorState {
    edit: TextEdit,
    width: f32,
}

fn editor_view(s: &EditorState, _: &mut Cx<EditorState>) -> El {
    col().size(760.0, 900.0).padding(8.0).child(
        text_input(&s.edit, TextStyle::new(14.0, 400.0))
            .single_line()
            .key("field")
            .size(s.width, 28.0)
            .caret_blink(false)
            .on_edit(|s: &mut EditorState| &mut s.edit),
    )
}

fn make_editor_pair(content: &str, caret: usize, width: f32, scale: f32) -> (Runtime<EditorState>, Runtime<EditorState>) {
    let make = || {
        let mut edit = TextEdit::new(content);
        edit.set_caret(caret);
        edit.focused = true;
        let mut rt = Runtime::with_text(
            EditorState { edit, width },
            editor_view,
            (760.0, 900.0),
            Env::new(true, scale),
            pinned_text(),
        );
        rt.window_focus(true);
        rt.set_paint_keep_strict(true);
        rt
    };
    let cached = make();
    let mut uncached = make();
    uncached.paint.text_quads.or_insert().set_limits(0, 0);
    (cached, uncached)
}

/// 88 KiB stationary arrow movements hit `TextQuads` on every step (`12/12`), while 96 KiB typing
/// misses stay horizontally culled (`glyph_scratch.len() < 256`) with zero staged scratch.
#[test]
fn stationary_88k_hex_arrow_hits_and_96k_typing_stay_under_256_quads() {
    let _fonts = crate::text::with_fonts(&[INTER, PLEX], ("Inter", "IBM Plex Mono"));
    let hex_88k = "0123456789abcdef".repeat(88 * 64);
    let (mut cached, mut uncached) = make_editor_pair(&hex_88k, 1, 744.0, 2.0);
    cached.frame(0.0);
    uncached.frame(0.0);

    assert!(cached.paint.glyph_scratch.len() > 0 && cached.paint.glyph_scratch.len() < 256);
    assert_eq!(cached.paint.quad_inst_scratch.len(), 0);
    assert_eq!(cached.paint.text_quads.or_init().len(), 1);
    assert!(cached.paint.text_quads.or_init().bytes() < 16 * 1024);
    assert_eq!(instance_bytes(&cached), instance_bytes(&uncached));

    for step in 0..12 {
        let key = if step % 2 == 0 { Key::Right } else { Key::Left };
        let copies_before = cached.paint.quads_copied();
        let ev = KeyEvent { key, mods: Mods::default() };
        cached.key(ev.clone());
        uncached.key(ev);
        let dt = (step as f64 + 1.0) / 120.0;
        cached.frame(dt);
        uncached.frame(dt);

        assert_eq!(cached.paint.quads_copied(), copies_before + 1, "88 KiB step {step}: must hit TextQuads");
        assert_eq!(cached.paint.quad_inst_scratch.len(), 0);
        assert_eq!(cached.paint.text_quads.or_init().len(), 1);
        assert!(cached.paint.text_quads.or_init().bytes() < 16 * 1024);
        assert_eq!(cached.paint_keep_mismatches(), 0);
        assert_eq!(instance_bytes(&cached), instance_bytes(&uncached));
    }

    // 96 KiB continuous typing: every edit invalidates LayoutId and repaints < 256 quads.
    let hex_96k = "0123456789abcdef".repeat(96 * 64);
    let (mut cached_t, mut uncached_t) = make_editor_pair(&hex_96k, 1, 744.0, 2.0);
    cached_t.frame(0.0);
    uncached_t.frame(0.0);
    assert_eq!(instance_bytes(&cached_t), instance_bytes(&uncached_t));

    for step in 0..6 {
        let copies_before = cached_t.paint.quads_copied();
        let ev = KeyEvent { key: Key::Text("x".into()), mods: Mods::default() };
        cached_t.key(ev.clone());
        uncached_t.key(ev);
        let dt = (step as f64 + 1.0) / 120.0;
        cached_t.frame(dt);
        uncached_t.frame(dt);

        assert_eq!(cached_t.paint.quads_copied(), copies_before, "typing step {step}: new LayoutId must miss");
        assert!(
            cached_t.paint.glyph_scratch.len() > 0 && cached_t.paint.glyph_scratch.len() < 256,
            "typing step {step}: expected < 256 quads, got {}",
            cached_t.paint.glyph_scratch.len()
        );
        assert_eq!(cached_t.paint.quad_inst_scratch.len(), 0);
        assert_eq!(cached_t.paint.text_quads.or_init().len(), 1);
        assert!(cached_t.paint.text_quads.or_init().bytes() < 16 * 1024);
        assert_eq!(cached_t.paint_keep_mismatches(), 0);
        assert_eq!(instance_bytes(&cached_t), instance_bytes(&uncached_t));
    }
}

/// Direct `TextQuads` matrix verifying windowed containment, rejection under `cycles_open`,
/// donor/displaced checks, unwindowed `by_layout` preservation, and `band_pen_metrics_in_x`.
#[test]
fn windowed_entry_unit_matrix_rejects_unsafe_and_preserves_unwindowed_donor() {
    let _fonts = crate::text::with_fonts(&[INTER, PLEX], ("Inter", "IBM Plex Mono"));
    let mut tq = TextQuads::new();
    let gens = [1u64; crate::text::MAX_OVERFLOW_PAGES];
    let stale_gens = [2u64; crate::text::MAX_OVERFLOW_PAGES];
    let inst = [sample_glyph_inst(16.0, 24.0)];
    let meta = sample_meta(77, [10.0, 20.0], &inst[0]);
    let win = [10.0, 20.0, 210.0, 60.0];
    let lid: LayoutId = 501;

    tq.begin_frame();
    tq.insert_glided_with_pages(NodeId(1), 0, GlideKey::REST, lid, meta, win, true, &inst, &[(0, 96)], &gens);

    // Same clip, narrowed clip, and rigid translation hit.
    assert!(tq.get_glided_with_pages(NodeId(1), 0, GlideKey::REST, lid, 77, [10.0, 20.0], win, 1.0, 1.0, &gens, false).is_some());
    assert!(tq.get_glided_with_pages(NodeId(1), 0, GlideKey::REST, lid, 77, [10.0, 20.0], [20.0, 22.0, 190.0, 58.0], 1.0, 1.0, &gens, false).is_some());
    let rigid = tq
        .get_glided_with_pages(NodeId(1), 0, GlideKey::REST, lid, 77, [26.0, 44.0], [26.0, 44.0, 226.0, 84.0], 1.0, 1.0, &gens, false)
        .expect("rigid translation with matching shifted clip must hit");
    assert_eq!(rigid.delta, [16.0, 24.0]);

    // Widening any edge, fixed-clip horizontal scroll, cycles_open, LayoutId, key, page gen, or glide change reject.
    for bad_clip in [
        [9.0, 20.0, 210.0, 60.0],
        [10.0, 19.0, 210.0, 60.0],
        [10.0, 20.0, 211.0, 60.0],
        [10.0, 20.0, 210.0, 61.0],
    ] {
        assert!(
            tq.get_glided_with_pages(NodeId(1), 0, GlideKey::REST, lid, 77, [10.0, 20.0], bad_clip, 1.0, 1.0, &gens, false).is_none(),
            "widened clip {bad_clip:?} must miss"
        );
    }
    assert!(tq.get_glided_with_pages(NodeId(1), 0, GlideKey::REST, lid, 77, [0.0, 20.0], win, 1.0, 1.0, &gens, false).is_none(), "horizontal scroll must miss");
    assert!(tq.get_glided_with_pages(NodeId(1), 0, GlideKey::REST, lid, 77, [10.0, 20.0], win, 1.0, 1.0, &gens, true).is_none(), "cycles_open must reject windowed entry");
    assert!(tq.get_glided_with_pages(NodeId(1), 0, GlideKey::REST, lid + 1, 77, [10.0, 20.0], win, 1.0, 1.0, &gens, false).is_none(), "LayoutId change must miss");
    assert!(tq.get_glided_with_pages(NodeId(1), 0, GlideKey::REST, lid, 78, [10.0, 20.0], win, 1.0, 1.0, &gens, false).is_none(), "draw key change must miss");
    assert!(tq.get_glided_with_pages(NodeId(1), 0, GlideKey::REST, lid, 77, [10.0, 20.0], win, 1.0, 1.0, &stale_gens, false).is_none(), "atlas page gen change must miss");
    assert!(tq.get_glided_with_pages(NodeId(1), 0, GlideKey { phase: 1, carry: [0, 0] }, lid, 77, [10.0, 20.0], win, 1.0, 1.0, &gens, false).is_none(), "glide phase change must miss");

    // Displaced windowed donor must also reject cycles_open and widened clips.
    let lid_other: LayoutId = 502;
    let inst2 = [sample_glyph_inst(16.0, 48.0)];
    let meta2 = sample_meta(88, [10.0, 44.0], &inst2[0]);
    tq.insert_glided_with_pages(NodeId(1), 1, GlideKey::REST, lid_other, meta2, UNWINDOWED_CLIP, true, &inst2, &[(0, 96)], &gens);
    tq.insert_glided_with_pages(NodeId(1), 0, GlideKey::REST, 503, sample_meta(99, [10.0, 20.0], &inst[0]), UNWINDOWED_CLIP, true, &inst, &[(0, 96)], &gens);
    assert!(tq.get_glided_with_pages(NodeId(99), 0, GlideKey::REST, lid, 77, [10.0, 20.0], win, 1.0, 1.0, &gens, true).is_none(), "displaced windowed donor must reject cycles_open");
    assert!(tq.get_glided_with_pages(NodeId(99), 0, GlideKey::REST, lid, 77, [10.0, 20.0], [10.0, 20.0, 250.0, 60.0], 1.0, 1.0, &gens, false).is_none(), "displaced windowed donor must reject widened clip");
    assert!(tq.get_glided_with_pages(NodeId(99), 0, GlideKey::REST, lid, 77, [10.0, 20.0], win, 1.0, 1.0, &gens, false).is_some(), "displaced windowed donor hits within window");

    // Unwindowed `by_layout` donor must never be overwritten by a later windowed slot.
    let shared_lid: LayoutId = 600;
    tq.insert_glided_with_pages(NodeId(10), 0, GlideKey::REST, shared_lid, meta, UNWINDOWED_CLIP, true, &inst, &[(0, 96)], &gens);
    tq.insert_glided_with_pages(NodeId(11), 0, GlideKey::REST, shared_lid, meta, win, true, &inst, &[(0, 96)], &gens);
    assert!(
        tq.get_glided_with_pages(NodeId(12), 0, GlideKey::REST, shared_lid, 77, [10.0, 20.0], [0.0, 0.0, 800.0, 600.0], 1.0, 1.0, &gens, true).is_some(),
        "existing unwindowed by_layout donor must survive a subsequent windowed insert"
    );

    // `band_pen_metrics_in_x` matches `band_pen_metrics` when `None` and stays finite/usable on
    // an 88 KiB line when bounded to a visible x window.
    let mut ts = pinned_text();
    let short_layout = ts.layout_rich(&"0123456789abcdef".repeat(16), &[], TextStyle::new(14.0, 400.0), 1.0, None);
    let m_full = band_pen_metrics(&short_layout, (0, 1), [12.0, 24.0], 1.0, 1.0, Some(true));
    let m_none = band_pen_metrics_in_x(&short_layout, (0, 1), [12.0, 24.0], 1.0, 1.0, Some(true), None);
    assert_eq!(m_full, m_none);

    let long_layout = ts.layout_rich(&"0123456789abcdef".repeat(88 * 64), &[], TextStyle::new(14.0, 400.0).mono(), 1.0, None);
    let (_, mhd_win, _) = band_pen_metrics_in_x(&long_layout, (0, 1), [12.0, 24.0], 1.0, 1.0, Some(true), Some(&(0.0..240.0)));
    let (_, mhd_all, _) = band_pen_metrics(&long_layout, (0, 1), [12.0, 24.0], 1.0, 1.0, Some(true));
    assert_eq!(mhd_all[0], 0.0, "full 88 KiB line exceeds MAX_PEN_COORD");
    assert!(mhd_win[0] > 0.0, "windowed pen metrics preserve non-zero clearance for visible glyphs");

    // Mono-centred runs must include `mono_center_shift_px` when evaluating `x_half_dist`: if a
    // shifted glyph lands on a quarter-pixel discontinuity `31.5 / 256`, `min_half_dist[0]` must
    // collapse to `0.0` rather than falsely passing with the unshifted pen.
    let mono_layout = ts.layout_rich("a日本ﾊb", &[], TextStyle::new(14.0, 400.0).mono(), 1.0, None);
    if let Some(line) = mono_layout.get(0) {
        let mut shifted_pen: Option<(f32, f32)> = None;
        for item in line.items() {
            let crate::text::PositionedItem::GlyphRun(gr) = item else { continue };
            let shift_x = gr.mono_shift_px();
            if shift_x != 0.0 {
                if let Some(g) = gr.glyphs().next() {
                    shifted_pen = Some((gr.offset() + g.x + shift_x, shift_x));
                }
                if shifted_pen.is_some() {
                    break;
                }
            }
        }
        if let Some((pen_x, shift_x)) = shifted_pen {
            let origin_on_edge = 16.0 + (31.5 / 256.0) - pen_x;
            let (_, mhd_shifted, _) =
                band_pen_metrics_in_x(&mono_layout, (0, 1), [origin_on_edge, 24.0], 1.0, 1.0, Some(true), None);
            assert!(
                mhd_shifted[0] < 1e-4,
                "mono-centred glyph (shift_x={shift_x}) on quarter-px boundary must report ~0 clearance, got {}",
                mhd_shifted[0]
            );
        }
    }
}

/// Runtime checks for widening `clip[2]`, horizontal `single_line_scroll`, and `LoopSpec::slide`.
#[test]
fn windowed_runtime_widening_clip_horizontal_scroll_and_loop_slide() {
    let _fonts = crate::text::with_fonts(&[INTER, PLEX], ("Inter", "IBM Plex Mono"));
    let hex_88k = "0123456789abcdef".repeat(88 * 64);
    let (mut cached, mut uncached) = make_editor_pair(&hex_88k, 1, 200.0, 1.0);
    cached.frame(0.0);
    uncached.frame(0.0);
    assert_eq!(cached.paint.text_quads.or_init().len(), 1);
    assert_eq!(instance_bytes(&cached), instance_bytes(&uncached));

    // 1. Widening clip[2] must miss and expose newly visible right-side glyphs.
    let copies_before = cached.paint.quads_copied();
    for rt in [&mut cached, &mut uncached] {
        rt.update(|s, tx| {
            s.width = 420.0;
            tx.instant();
        });
        rt.frame(1.0 / 120.0);
    }
    assert_eq!(cached.paint.quads_copied(), copies_before, "widening clip[2] must miss windowed entry");
    assert!(cached.paint.glyph_scratch.len() > 0 && cached.paint.glyph_scratch.len() < 256);
    assert_eq!(cached.paint.quad_inst_scratch.len(), 0);
    assert_eq!(cached.paint_keep_mismatches(), 0);
    assert_eq!(instance_bytes(&cached), instance_bytes(&uncached));

    // 2. Horizontal single_line_scroll (Key::End jumps to tail): must miss, draw tail glyphs,
    //    then hit again on stationary arrow moves at the scrolled tail.
    let copies_before = cached.paint.quads_copied();
    let end_ev = KeyEvent { key: Key::End, mods: Mods::default() };
    cached.key(end_ev.clone());
    uncached.key(end_ev);
    cached.frame(2.0 / 120.0);
    uncached.frame(2.0 / 120.0);
    assert_eq!(cached.paint.quads_copied(), copies_before, "single_line_scroll must miss windowed entry");
    assert!(cached.paint.glyph_scratch.len() > 0 && cached.paint.glyph_scratch.len() < 256);
    assert_eq!(cached.paint.quad_inst_scratch.len(), 0);
    assert_eq!(cached.paint_keep_mismatches(), 0);
    assert_eq!(instance_bytes(&cached), instance_bytes(&uncached));

    for (step, key) in [Key::Left, Key::Right].into_iter().enumerate() {
        let before = cached.paint.quads_copied();
        let ev = KeyEvent { key, mods: Mods::default() };
        cached.key(ev.clone());
        uncached.key(ev);
        let dt = (step as f64 + 3.0) / 120.0;
        cached.frame(dt);
        uncached.frame(dt);
        assert_eq!(cached.paint.quads_copied(), before + 1, "stationary tail arrow {step} must hit");
        assert_eq!(cached.paint_keep_mismatches(), 0);
        assert_eq!(instance_bytes(&cached), instance_bytes(&uncached));
    }

    // 3. `LoopSpec::slide` (`cycles.open.is_some()`): windowed entry must not serve slide frames.
    struct SlideState {
        text: String,
        sliding: bool,
    }
    fn slide_view(s: &SlideState, _: &mut Cx<SlideState>) -> El {
        // Keep the unwrapped text box width within `MAX_MARQUEE_PX` so `LoopSpec::slide` opens
        // a marquee cycle while the 6,144-glyph line still overflows and triggers X-culling at rest.
        let mut inner = text(s.text.clone())
            .font(TextStyle::new(14.0, 400.0))
            .color(Color::WHITE)
            .w(220.0)
            .key("slide_text");
        if s.sliding {
            inner = inner.looping(
                LoopSpec::slide(2.0, [0.0, 0.0], [-0.25, 0.0]).easing(Easing::LINEAR),
            );
        }
        el().size(280.0, 60.0).child(
            el().absolute(16.0, 12.0)
                .size(220.0, 32.0)
                .clip_fade(0.0, 0.0, 0.0, 0.0)
                .child(inner),
        )
    }
    let long_6k = "0123456789abcdef".repeat(384); // 6,144 glyphs (> 4,096)
    let make_slide = || {
        let mut rt = Runtime::with_text(
            SlideState { text: long_6k.clone(), sliding: false },
            slide_view,
            (280.0, 60.0),
            Env::new(true, 1.0),
            pinned_text(),
        );
        rt.set_system_reduced_motion(false);
        rt.set_paint_keep_strict(true);
        rt
    };
    let mut s_cached = make_slide();
    let mut s_uncached = make_slide();
    s_uncached.paint.text_quads.or_insert().set_limits(0, 0);

    s_cached.frame(0.0);
    s_uncached.frame(0.0);
    assert!(s_cached.paint.glyph_scratch.len() < 256);
    assert_eq!(s_cached.paint.text_quads.or_init().len(), 1);
    assert_instances_draw_bits_eq(&s_cached, &s_uncached, "slide rest");

    #[cfg(not(target_arch = "wasm32"))]
    let copies_before = s_cached.paint.quads_copied();
    for rt in [&mut s_cached, &mut s_uncached] {
        rt.update(|s, tx| {
            s.sliding = true;
            tx.instant();
        });
    }
    for step in 1..=3 {
        let dt = step as f64 / 60.0;
        s_cached.frame(dt);
        s_uncached.frame(dt);
        #[cfg(not(target_arch = "wasm32"))]
        if step == 1 {
            assert_eq!(
                s_cached.paint.quads_copied(),
                copies_before,
                "windowed entry must not be reused while LoopSpec::slide opens a cycle"
            );
            assert!(
                s_cached.paint.glyph_scratch.len() >= 6_000,
                "slide frame must emit full unculled glyphs, got {}",
                s_cached.paint.glyph_scratch.len()
            );
        }
        assert_eq!(s_cached.paint_keep_mismatches(), 0, "slide step {step}: strict PaintKeep");
        assert_instances_draw_bits_eq(&s_cached, &s_uncached, &format!("slide step {step}"));
    }
}

/// Narrowing clip and rigid translation of a windowed 88 KiB line hit `TextQuads` across
/// `1.0x`, `1.25x`, `1.5x`, and `2.0x` scales with zero `PaintKeep` mismatches and bit-exact parity.
#[test]
fn windowed_narrowing_clip_and_rigid_translation_across_scales() {
    let _fonts = crate::text::with_fonts(&[INTER, PLEX], ("Inter", "IBM Plex Mono"));
    struct BoxState {
        text: String,
        ox: f32,
        oy: f32,
        w: f32,
    }
    fn box_view(s: &BoxState, _: &mut Cx<BoxState>) -> El {
        el().size(640.0, 240.0).child(
            el().absolute(s.ox, s.oy)
                .size(s.w, 32.0)
                .clip_fade(0.0, 0.0, 0.0, 0.0)
                .child(
                    text(s.text.clone())
                        .font(TextStyle::new(14.0, 400.0).mono())
                        .color(Color::WHITE)
                        .key("long_line"),
                ),
        )
    }

    let hex_88k = "0123456789abcdef".repeat(88 * 64);
    for scale in [1.0f32, 1.25, 1.5, 2.0] {
        let make = || {
            let mut rt = Runtime::with_text(
                BoxState { text: hex_88k.clone(), ox: 16.0, oy: 16.0, w: 320.0 },
                box_view,
                (640.0, 240.0),
                Env::new(true, scale),
                pinned_text(),
            );
            rt.set_paint_keep_strict(true);
            rt
        };
        let mut cached = make();
        let mut uncached = make();
        uncached.paint.text_quads.or_insert().set_limits(0, 0);

        cached.frame(0.0);
        uncached.frame(0.0);
        assert!(cached.paint.glyph_scratch.len() > 0 && cached.paint.glyph_scratch.len() < 256, "scale={scale}: initial cull");
        assert_eq!(cached.paint.quad_inst_scratch.len(), 0);
        assert_eq!(cached.paint.text_quads.or_init().len(), 1);
        assert!(cached.paint.text_quads.or_init().bytes() < 16 * 1024);
        assert_eq!(instance_bytes(&cached), instance_bytes(&uncached), "scale={scale}: initial parity");

        // 1. Narrowing clip width inside cached window: must hit `TextQuads`.
        let before = cached.paint.quads_copied();
        for rt in [&mut cached, &mut uncached] {
            rt.paint.keep.or_insert().off_once = true;
            rt.update(|s, tx| {
                s.w = 240.0;
                tx.instant();
            });
            rt.frame(1.0 / 120.0);
        }
        assert_eq!(cached.paint.quads_copied(), before + 1, "scale={scale}: narrowing clip must hit");
        assert_eq!(cached.paint_keep_mismatches(), 0);
        assert_eq!(instance_bytes(&cached), instance_bytes(&uncached), "scale={scale}: narrow parity");

        // 2. Rigid translation by exact integer device pixels (16*scale, 24*scale): must hit.
        let before = cached.paint.quads_copied();
        for rt in [&mut cached, &mut uncached] {
            rt.paint.keep.or_insert().off_once = true;
            rt.update(|s, tx| {
                s.ox = 32.0;
                s.oy = 40.0;
                tx.instant();
            });
            rt.frame(2.0 / 120.0);
        }
        assert_eq!(cached.paint.quads_copied(), before + 1, "scale={scale}: rigid translation must hit");
        assert_eq!(cached.paint_keep_mismatches(), 0);
        assert_eq!(instance_bytes(&cached), instance_bytes(&uncached), "scale={scale}: rigid parity");
    }
}
