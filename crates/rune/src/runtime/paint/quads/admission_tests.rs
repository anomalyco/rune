#[allow(unused_imports)]
use crate::runtime::paint::PaintSlotExt as _;
use super::*;
use crate::{
    Color, Cx, El, Env, Key, KeyEvent, Mods, Runtime, Span, Spring, TextEdit, TextStyle, col, el,
    rich, text, text_input,
};

fn rgb(r: f32, g: f32, b: f32) -> Color {
    Color { r, g, b, a: 1.0 }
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

struct FieldState {
    edit: TextEdit,
}

fn field_view(s: &FieldState, _: &mut Cx<FieldState>) -> El {
    col().size(280.0, 60.0).padding(8.0).child(
        text_input(&s.edit, TextStyle::new(14.0, 400.0))
            .single_line()
            .key("field")
            .size(240.0, 28.0)
            .caret_blink(false)
            .on_edit(|s: &mut FieldState| &mut s.edit),
    )
}

fn make_field_pair(content: &str, scale: f32) -> (Runtime<FieldState>, Runtime<FieldState>) {
    let make = || {
        let mut edit = TextEdit::new(content);
        edit.set_caret(4);
        edit.focused = true;
        let mut rt = Runtime::new(FieldState { edit }, field_view, (280.0, 60.0), Env::new(true, scale));
        rt.window_focus(true);
        rt.set_paint_keep_strict(true);
        rt
    };
    let cached = make();
    let mut uncached = make();
    uncached.paint.text_quads.or_insert().set_limits(0, 0);
    (cached, uncached)
}

/// Direct unit verification of `can_admit_instances` and `remove_glided` across default/tight limits
/// and multi-phase glide slots.
#[test]
fn can_admit_instances_and_remove_glided_respect_limits_and_phases() {
    let mut tq = TextQuads::new();
    assert!(tq.can_admit_instances(0));
    assert!(tq.can_admit_instances(64 * 1024));
    assert!(tq.can_admit_instances(84 * 1024));
    assert!(!tq.can_admit_instances(88 * 1024));
    assert!(!tq.can_admit_instances(96 * 1024));
    assert!(!tq.can_admit_instances(usize::MAX));

    let exact_cap = (MAX_TEXT_QUAD_BYTES - entry_bytes(0, 1, 1, 0, 0)) / size_of::<GlyphQuad>();
    assert!(tq.can_admit_instances(exact_cap));
    assert!(!tq.can_admit_instances(exact_cap + 1));

    tq.set_limits(0, MAX_TEXT_QUAD_BYTES);
    assert!(!tq.can_admit_instances(0));
    tq.set_limits(4, 0);
    assert!(!tq.can_admit_instances(0));

    let tight_bytes = entry_bytes(10, 1, 1, 0, 0);
    tq.set_limits(4, tight_bytes);
    assert!(tq.can_admit_instances(10));
    assert!(!tq.can_admit_instances(11));

    // `remove_glided` removes only the targeted glide phase slot while leaving sibling phases intact.
    tq.set_limits(MAX_TEXT_QUAD_ENTRIES, MAX_TEXT_QUAD_BYTES);
    let inst = [Instance {
        rect: [10.0, 20.0, 8.0, 12.0],
        radii: [0.0; 4],
        fill: [1.0, 1.0, 1.0, 1.0],
        border: [0.0; 4],
        params: [0.0, KIND_GLYPH, 0.0, 1.0],
        uv: [4.0, 8.0, 0.0, 0.0],
        clip: [0.0, 0.0, 200.0, 100.0],
        fade: [0; 4],
    }];
    let meta = QuadMeta {
        key: 42,
        origin: [10.0, 20.0],
        cull: [18.0, 32.0, 10.0, 20.0],
        bounds: [10.0, 20.0, 18.0, 32.0],
        margin: 40.0,
        lead: [0.0, 0.0],
        min_half_dist: [0.0, 0.0],
        dyadic_pens: [true, true],
        ltr_unindented: true,
    };
    let rest = GlideKey::REST;
    let phase1 = GlideKey { phase: 1, carry: [0, 0] };
    tq.insert_glided(NodeId(7), 0, rest, LayoutId::default(), meta, true, &inst, &[(0, 96)]);
    tq.insert_glided(NodeId(7), 0, phase1, LayoutId::default(), meta, true, &inst, &[(0, 96)]);
    assert_eq!(tq.len(), 2);
    assert_eq!(tq.glide_len(), 1);

    tq.remove_glided(NodeId(7), 0, phase1);
    assert_eq!(tq.len(), 1);
    assert_eq!(tq.glide_len(), 0);
    assert!(tq.get_glided(NodeId(7), 0, phase1, LayoutId::default(), 42, [10.0, 20.0], [0.0, 0.0, 200.0, 100.0], 1.0, 1.0).is_none());
    assert!(tq.get_glided(NodeId(7), 0, rest, LayoutId::default(), 42, [10.0, 20.0], [0.0, 0.0, 200.0, 100.0], 1.0, 1.0).is_some());
}

/// On long horizontally overflowing single-line inputs (64–96 KiB), horizontal culling keeps
/// miss emission under 256 quads with 0 staged records in `quad_inst_scratch`, admits a compact
/// windowed `TextQuads` entry (< 16 KiB), hits `quads_copied` on every Left/Right arrow press,
/// keeps strict `PaintKeep` at 0 mismatches, and matches uncached paint byte-for-byte.
#[test]
fn arrow_keys_horizontally_cull_and_hit_windowed_cache_across_64k_to_96k() {
    for kib in [64usize, 84, 88, 96] {
        let content = "a".repeat(kib * 1024);
        let (mut cached, mut uncached) = make_field_pair(&content, 1.0);

        cached.frame(0.0);
        uncached.frame(0.0);
        assert_eq!(
            instance_bytes(&cached),
            instance_bytes(&uncached),
            "{kib} KiB initial frame must match uncached bit-for-bit"
        );
        assert!(
            cached.paint.glyph_scratch.len() > 0 && cached.paint.glyph_scratch.len() < 256,
            "{kib} KiB miss must build < 256 quads, got {}",
            cached.paint.glyph_scratch.len()
        );
        assert_eq!(
            cached.paint.quad_inst_scratch.len(),
            0,
            "{kib} KiB must stage 0 records in quad_inst_scratch"
        );
        assert_eq!(cached.paint.text_quads.or_init().len(), 1, "{kib} KiB must be admitted as a windowed entry");
        assert!(
            cached.paint.text_quads.or_init().bytes() < 16 * 1024,
            "{kib} KiB windowed entry must stay < 16 KiB, got {}",
            cached.paint.text_quads.or_init().bytes()
        );

        for (step, (key, expect_caret)) in [(Key::Right, 5usize), (Key::Left, 4usize)].into_iter().enumerate() {
            let copies_before = cached.paint.quads_copied();
            let ev = KeyEvent { key, mods: Mods::default() };
            cached.key(ev.clone());
            uncached.key(ev);
            let dt = (step as f64 + 1.0) / 120.0;
            cached.frame(dt);
            uncached.frame(dt);

            assert_eq!(cached.state.edit.range(), (expect_caret, expect_caret), "{kib} KiB step {step}: caret moved");
            assert_eq!(cached.paint_keep_mismatches(), 0, "{kib} KiB step {step}: strict PaintKeep");
            assert_eq!(
                instance_bytes(&cached),
                instance_bytes(&uncached),
                "{kib} KiB step {step}: arrow frame must match uncached bit-for-bit"
            );
            assert_eq!(
                cached.paint.quads_copied(),
                copies_before + 1,
                "{kib} KiB step {step}: arrow key must hit windowed TextQuads"
            );
            assert_eq!(cached.paint.text_quads.or_init().len(), 1);
            assert!(cached.paint.text_quads.or_init().bytes() < 16 * 1024);
            assert_eq!(
                cached.paint.quad_inst_scratch.len(),
                0,
                "{kib} KiB step {step}: 0 staged records in quad_inst_scratch"
            );
        }
    }
}

/// Growing a clipped single line from 64 KiB to 96 KiB stays compact (< 16 KiB) with < 256 quads,
/// while growing a non-overflowing wrapped block past the 2 MiB `TextQuads` ceiling still evicts
/// its prior smaller slot, stages 0 instances in `quad_inst_scratch`, and matches uncached paint.
#[test]
fn growing_line_past_2mib_evicts_prior_slot_without_staging() {
    // 1. Clipped single line stays horizontally culled and compact across 64 KiB -> 96 KiB growth.
    let small_line = "a".repeat(64 * 1024);
    let large_line = "a".repeat(96 * 1024);
    let (mut cached_line, mut uncached_line) = make_field_pair(&small_line, 1.0);
    cached_line.frame(0.0);
    uncached_line.frame(0.0);
    assert_eq!(cached_line.paint.text_quads.or_init().len(), 1);
    assert!(cached_line.paint.text_quads.or_init().bytes() < 16 * 1024);
    assert_eq!(instance_bytes(&cached_line), instance_bytes(&uncached_line));

    for rt in [&mut cached_line, &mut uncached_line] {
        rt.update(|s, tx| {
            let mut edit = TextEdit::new(large_line.clone());
            edit.set_caret(4);
            edit.focused = true;
            s.edit = edit;
            tx.instant();
        });
    }
    cached_line.frame(1.0 / 120.0);
    uncached_line.frame(1.0 / 120.0);
    assert!(cached_line.paint.glyph_scratch.len() > 0 && cached_line.paint.glyph_scratch.len() < 256);
    assert_eq!(cached_line.paint.quad_inst_scratch.len(), 0);
    assert_eq!(cached_line.paint.text_quads.or_init().len(), 1);
    assert!(cached_line.paint.text_quads.or_init().bytes() < 16 * 1024);
    assert_eq!(cached_line.paint_keep_mismatches(), 0);
    assert_eq!(instance_bytes(&cached_line), instance_bytes(&uncached_line));

    // 2. Non-overflowing wrapped paragraph growing past 2 MiB evicts prior slot with 0 staging.
    fn wrapped_view(s: &String, _: &mut Cx<String>) -> El {
        col().size(1000.0, 40_000.0).child(
            text(s.clone())
                .w(960.0)
                .wrap()
                .font(TextStyle::new(12.0, 400.0))
                .key("wrapped"),
        )
    }
    let small_wrap = "aaaaaaaaa ".repeat(6_000); // 54,000 visible glyphs (< 2 MiB)
    let large_wrap = "aaaaaaaaa ".repeat(10_500); // 94,500 visible glyphs (> 2 MiB)
    let mut cached = Runtime::new(small_wrap.clone(), wrapped_view, (1000.0, 40_000.0), Env::new(true, 1.0));
    let mut uncached = Runtime::new(small_wrap, wrapped_view, (1000.0, 40_000.0), Env::new(true, 1.0));
    cached.set_paint_keep_strict(true);
    uncached.paint.text_quads.or_insert().set_limits(0, 0);

    cached.frame(0.0);
    uncached.frame(0.0);
    assert_eq!(cached.paint.text_quads.or_init().len(), 1);
    assert!(cached.paint.text_quads.or_init().bytes() > 0);
    assert_eq!(instance_bytes(&cached), instance_bytes(&uncached));

    cached.paint.quad_inst_scratch.clear();
    for rt in [&mut cached, &mut uncached] {
        rt.update(|s, tx| {
            *s = large_wrap.clone();
            tx.instant();
        });
    }
    cached.frame(1.0 / 120.0);
    uncached.frame(1.0 / 120.0);

    assert_eq!(cached.paint.text_quads.or_init().len(), 0, "prior smaller slot must be evicted");
    assert_eq!(cached.paint.text_quads.or_init().bytes(), 0);
    assert_eq!(
        cached.paint.quad_inst_scratch.len(),
        0,
        "oversized replacement must stage 0 records in quad_inst_scratch"
    );
    assert_eq!(cached.paint_keep_mismatches(), 0);
    assert_eq!(instance_bytes(&cached), instance_bytes(&uncached));
}

/// A space-heavy line exceeding 96 KiB in UTF-8 bytes horizontally culls to < 256 quads, caches
/// cleanly under 16 KiB with 0 staged scratch, and hits `quads_copied` on Left/Right arrows.
#[test]
fn space_heavy_long_line_admitted_when_visible_quads_fit() {
    let content = "a    ".repeat(20_000);
    assert_eq!(content.len(), 100_000);
    let (mut cached, mut uncached) = make_field_pair(&content, 1.0);

    cached.frame(0.0);
    uncached.frame(0.0);
    assert!(
        cached.paint.glyph_scratch.len() > 0 && cached.paint.glyph_scratch.len() < 256,
        "horizontally culled space-heavy line must build < 256 quads, got {}",
        cached.paint.glyph_scratch.len()
    );
    assert_eq!(cached.paint.quad_inst_scratch.len(), 0);
    assert_eq!(cached.paint.text_quads.or_init().len(), 1, "visible quads must be admitted in TextQuads");
    assert!(cached.paint.text_quads.or_init().bytes() < 16 * 1024);
    assert_eq!(instance_bytes(&cached), instance_bytes(&uncached));

    for (step, (key, expect_caret)) in [(Key::Right, 5usize), (Key::Left, 4usize)].into_iter().enumerate() {
        let copies_before = cached.paint.quads_copied();
        let ev = KeyEvent { key, mods: Mods::default() };
        cached.key(ev.clone());
        uncached.key(ev);
        let dt = (step as f64 + 1.0) / 120.0;
        cached.frame(dt);
        uncached.frame(dt);

        assert_eq!(cached.state.edit.range(), (expect_caret, expect_caret));
        assert_eq!(cached.paint.quads_copied(), copies_before + 1, "step {step}: space-heavy line must hit TextQuads");
        assert_eq!(cached.paint_keep_mismatches(), 0);
        assert_eq!(instance_bytes(&cached), instance_bytes(&uncached));
    }
}

/// Tight `set_limits`, multi-colour spans, fractional scales, and glided spring phases respect
/// `can_admit_instances`, stage zero scratch when rejected, evict stale slots cleanly, and keep
/// strict `PaintKeep` and uncached draw parity.
#[test]
fn tight_limits_color_spans_fractional_scales_and_glided_phases() {
    struct SpanScene {
        text: String,
        x: f32,
        glided: bool,
        tick: u32,
    }
    fn view(s: &SpanScene, _: &mut Cx<SpanScene>) -> El {
        let n = s.text.len();
        let spans = vec![
            Span { color: Some(rgb(0.95, 0.35, 0.25)), ..Span::new(0, (n / 3).max(1)) },
            Span { color: Some(rgb(0.25, 0.85, 0.55)), ..Span::new(n / 3, (2 * n / 3).max(2)) },
            Span { color: Some(rgb(0.35, 0.6, 0.98)), ..Span::new(2 * n / 3, n) },
        ];
        let mut box_el = col().key("mover").size(160.0, 48.0).padding(4.0);
        if s.glided {
            box_el = box_el.offset(s.x, 0.0).offset_motion(Spring::new(0.25, 0.0));
        } else {
            box_el = box_el.pl(s.x);
        }
        col()
            .size(220.0, 80.0)
            .child(
                box_el.child(
                    rich(s.text.clone(), spans)
                        .w(120.0)
                        .font(TextStyle::new(13.0, 400.0))
                        .color(Color::WHITE)
                        .key("rich"),
                ),
            )
            .child(
                el().key("ticker")
                    .size(8.0, 8.0)
                    .fill(rgb(0.2 + (s.tick % 4) as f32 * 0.15, 0.4, 0.6)),
            )
    }

    // 1. Fractional scales + multi-colour spans under tight `set_limits` + strict PaintKeep.
    let tight_limit = entry_bytes(48, 1, 1, 0, 0) + 128;
    for scale in [1.25f32, 1.5] {
        let short = "abcd".repeat(8); // 32 glyphs (admissible under tight_limit)
        let long = "abcd".repeat(32); // 128 glyphs (rejected by can_admit_instances under tight_limit)

        let mut cached = Runtime::new(
            SpanScene { text: short.clone(), x: 4.0, glided: false, tick: 0 },
            view,
            (220.0, 80.0),
            Env::new(true, scale),
        );
        let mut uncached = Runtime::new(
            SpanScene { text: short, x: 4.0, glided: false, tick: 0 },
            view,
            (220.0, 80.0),
            Env::new(true, scale),
        );
        cached.paint.text_quads.or_insert().set_limits(8, tight_limit);
        cached.set_paint_keep_strict(true);
        uncached.paint.text_quads.or_insert().set_limits(0, 0);

        cached.frame(0.0);
        uncached.frame(0.0);
        assert_eq!(cached.paint.text_quads.or_init().len(), 1, "scale={scale}: 32-glyph coloured text admitted");
        assert_instances_draw_bits_eq(&cached, &uncached, &format!("scale={scale} short"));

        // Grow past tight_limit: must evict prior slot and stage 0 in quad_inst_scratch.
        cached.paint.quad_inst_scratch.clear();
        for rt in [&mut cached, &mut uncached] {
            rt.update(|s, tx| {
                s.text = long.clone();
                s.x = 8.0;
                tx.instant();
            });
            rt.frame(1.0 / 120.0);
        }
        assert_eq!(cached.paint.text_quads.or_init().len(), 0, "scale={scale}: oversized coloured text evicted prior slot");
        assert_eq!(cached.paint.text_quads.or_init().bytes(), 0);
        assert_eq!(cached.paint.quad_inst_scratch.len(), 0, "scale={scale}: 0 staged records");
        assert_eq!(cached.paint_keep_mismatches(), 0);
        assert_instances_draw_bits_eq(&cached, &uncached, &format!("scale={scale} long"));

        // Reuse-enabled strict PaintKeep pass (no off_once): mutate only the sibling ticker so
        // PaintKeep genuinely reuses the oversized rich-text subtree with zero mismatches.
        for step in 2..=4 {
            for rt in [&mut cached, &mut uncached] {
                rt.update(|s, tx| {
                    s.tick += 1;
                    tx.instant();
                });
                rt.frame(step as f64 / 120.0);
            }
            assert!(
                cached.paint.keep.or_init().last_kept >= 2,
                "scale={scale} step={step}: PaintKeep must reuse unchanged oversized text subtree (kept={})",
                cached.paint.keep.or_init().last_kept
            );
            assert_eq!(cached.paint.quad_inst_scratch.len(), 0, "scale={scale} step={step}: 0 staged");
            assert_eq!(cached.paint_keep_mismatches(), 0, "scale={scale} step={step}: strict PaintKeep");
            assert_instances_draw_bits_eq(&cached, &uncached, &format!("scale={scale} keep step={step}"));
        }
    }

    // 2. Glided spring phases at fractional scale: warm glided slot, then grow beyond tight_limit.
    let short_g = "abcd".repeat(6); // 24 glyphs
    let long_g = "abcd".repeat(32); // 128 glyphs
    let mut cached = Runtime::new(
        SpanScene { text: short_g.clone(), x: -24.0, glided: true, tick: 0 },
        view,
        (220.0, 80.0),
        Env::new(true, 1.5),
    );
    let mut uncached = Runtime::new(
        SpanScene { text: short_g, x: -24.0, glided: true, tick: 0 },
        view,
        (220.0, 80.0),
        Env::new(true, 1.5),
    );
    for rt in [&mut cached, &mut uncached] {
        rt.set_system_reduced_motion(false);
        rt.set_outline_gliding(false);
        rt.set_paint_keep_strict(true);
    }
    cached.paint.text_quads.or_insert().set_limits(16, tight_limit);
    uncached.paint.text_quads.or_insert().set_limits(0, 0);

    cached.frame(0.0);
    uncached.frame(0.0);
    for rt in [&mut cached, &mut uncached] {
        rt.update(|s, _| s.x = 20.0);
    }
    for step in 1..=6 {
        for rt in [&mut cached, &mut uncached] {
            rt.paint.keep.or_insert().off_once = true;
            rt.frame(step as f64 / 120.0);
        }
        assert_instances_draw_bits_eq(&cached, &uncached, &format!("glide warm step={step}"));
    }
    assert_ne!(cached.paint.text_quads.or_init().len(), 0, "glided short text must populate TextQuads");

    // Mid-glide, replace text with an oversized line exceeding tight_limit:
    // (a) force paint_text_glyphs directly (off_once) to verify 0 staged records on glide misses;
    // (b) continue gliding and settle with PaintKeep reuse enabled (no off_once) under strict check.
    cached.paint.quad_inst_scratch.clear();
    for rt in [&mut cached, &mut uncached] {
        rt.update(|s, _| {
            s.text = long_g.clone();
            s.x = -12.0;
        });
    }
    for step in 7..=10 {
        for rt in [&mut cached, &mut uncached] {
            rt.paint.keep.or_insert().off_once = true;
            rt.frame(step as f64 / 120.0);
        }
        assert_eq!(cached.paint.quad_inst_scratch.len(), 0, "glide oversized step={step}: 0 staged");
        assert_instances_draw_bits_eq(&cached, &uncached, &format!("glide oversized step={step}"));
    }
    for step in 11..=16 {
        for rt in [&mut cached, &mut uncached] {
            rt.update(|s, _| s.tick += 1);
            rt.frame(step as f64 / 120.0);
        }
        assert_eq!(cached.paint.quad_inst_scratch.len(), 0, "glide keep step={step}: 0 staged");
        assert_eq!(cached.paint_keep_mismatches(), 0, "glide keep step={step}: strict PaintKeep");
        assert_instances_draw_bits_eq(&cached, &uncached, &format!("glide keep step={step}"));
    }
    for rt in [&mut cached, &mut uncached] {
        rt.update(|s, tx| {
            s.x = 6.0;
            tx.instant();
        });
        rt.frame(17.0 / 120.0);
    }
    for step in 18..=20 {
        for rt in [&mut cached, &mut uncached] {
            rt.update(|s, tx| {
                s.tick += 1;
                tx.instant();
            });
            rt.frame(step as f64 / 120.0);
        }
        assert!(
            cached.paint.keep.or_init().last_kept >= 2,
            "glide settled keep step={step}: PaintKeep must reuse settled oversized subtree (kept={})",
            cached.paint.keep.or_init().last_kept
        );
        assert_eq!(cached.paint.quad_inst_scratch.len(), 0, "glide settled step={step}: 0 staged");
        assert_eq!(cached.paint_keep_mismatches(), 0, "glide settled step={step}: strict PaintKeep");
        assert_instances_draw_bits_eq(&cached, &uncached, &format!("glide settled step={step}"));
    }
}
