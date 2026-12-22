#[allow(unused_imports)]
use crate::runtime::paint::PaintSlotExt as _;
use super::*;
use crate::{
    Color, Cx, El, Env, Runtime, ScrollFade, ScrollSpec, Span, TextStyle, col, rich, row, text,
};

fn rgb(r: f32, g: f32, b: f32) -> Color {
    Color { r, g, b, a: 1.0 }
}

fn instance_bytes<S>(rt: &Runtime<S>) -> Vec<u8> {
    bytemuck::cast_slice::<Instance, u8>(&rt.instances).to_vec()
}

/// Translated unclipped text (1px, multi-px, horizontal, vertical and diagonal) hits `TextQuads`
/// directly with zero glyph re-emission and produces byte-identical instances to uncached paint.
#[test]
fn translated_unclipped_text_hits_quads_and_matches_uncached() {
    struct Pos {
        x: f32,
        y: f32,
    }
    fn view(s: &Pos, _: &mut Cx<Pos>) -> El {
        let spans = vec![
            Span { color: Some(rgb(0.9, 0.4, 0.2)), ..Span::new(0, 6) },
            Span { color: Some(rgb(0.3, 0.8, 0.5)), ..Span::new(12, 19) },
        ];
        col()
            .w_full()
            .h_full()
            .pl(s.x)
            .pt(s.y)
            .child(rich("steady textshifted cleanly", spans).w(300.0).font(TextStyle::new(14.0, 500.0)).key("t"))
    }

    for scale in [1.0, 2.0] {
        let mut cached = Runtime::new(Pos { x: 8.0, y: 12.0 }, view, (400.0, 240.0), Env::new(true, scale));
        let mut uncached = Runtime::new(Pos { x: 8.0, y: 12.0 }, view, (400.0, 240.0), Env::new(true, scale));
        uncached.paint.text_quads.or_insert().set_limits(0, 0);

        cached.frame(0.0);
        uncached.frame(0.0);
        assert_eq!(instance_bytes(&cached), instance_bytes(&uncached), "initial frame matches");
        let base_first = cached.instances.iter().find(|i| i.kind() == Some(crate::render::Kind::Glyph)).expect("glyph").rect;

        let steps = [
            (8.0, 13.0),
            (8.0, 16.0),
            (9.0, 16.0),
            (24.0, 35.0),
            (4.0, 6.0),
            (0.0, 0.0),
        ];
        for (idx, &(nx, ny)) in steps.iter().enumerate() {
            let copies_before = cached.paint.quads_copied();
            cached.update(|p, tx| {
                p.x = nx;
                p.y = ny;
                tx.instant();
            });
            cached.paint.keep.or_insert().off_once = true;
            cached.frame(1.0 / 120.0);

            uncached.update(|p, tx| {
                p.x = nx;
                p.y = ny;
                tx.instant();
            });
            uncached.paint.keep.or_insert().off_once = true;
            uncached.frame(1.0 / 120.0);

            let cur_first = cached.instances.iter().find(|i| i.kind() == Some(crate::render::Kind::Glyph)).expect("glyph").rect;
            assert_eq!(
                [cur_first[0] - base_first[0], cur_first[1] - base_first[1]],
                [(nx - 8.0) * scale, (ny - 12.0) * scale],
                "scale={scale} step={idx}: glyph quad shifted by exact pixel delta"
            );
            assert_eq!(
                cached.paint.quads_copied(),
                copies_before + 1,
                "scale={scale} step={idx} ({nx}, {ny}): expected TextQuads translation hit"
            );
            assert_eq!(
                instance_bytes(&cached),
                instance_bytes(&uncached),
                "scale={scale} step={idx} ({nx}, {ny}): translated instances must match uncached bit-for-bit"
            );
            assert_eq!(cached.stats.glyphs, uncached.stats.glyphs);
        }
    }
}

/// Partially-clipped scrolling text (crossing top/bottom scroll viewport edges, `ScrollFade`,
/// `truncate`, and `truncate_fade`) hits `TextQuads` across scroll steps and matches uncached
/// painting bit-for-bit with zero `PaintKeep` mismatches.
#[test]
fn translated_clipped_and_faded_text_hits_quads_and_matches_uncached() {
    fn scroll_view(_: &(), _: &mut Cx<()>) -> El {
        let mut content = col().w(360.0).gap(6.0).py(8.0);
        for i in 0..10 {
            content = content
                .child(
                    text(format!("Paragraph {i}: wrapped lines scrolling across the viewport clip boundary cleanly."))
                        .w(240.0)
                        .wrap()
                        .font(TextStyle::new(13.0, 400.0))
                        .key(format!("p{i}")),
                )
                .child(
                    row()
                        .w(180.0)
                        .gap(6.0)
                        .child(
                            text(format!("truncated-long-identifier-row-{i:02}-alpha-beta"))
                                .w(84.0)
                                .truncate()
                                .font(TextStyle::new(12.0, 400.0))
                                .key(format!("tr{i}")),
                        )
                        .child(
                            text(format!("faded-overflowing-title-row-{i:02}-gamma-delta"))
                                .w(84.0)
                                .truncate_fade()
                                .font(TextStyle::new(12.0, 400.0))
                                .key(format!("tf{i}")),
                        ),
                );
        }
        col().w_full().h_full().pl(16.0).pt(24.0).child(
            col()
                .key("vp")
                .w(280.0)
                .h(140.0)
                .scroll(ScrollSpec { stick_bottom: false })
                .scroll_fade(ScrollFade::strength(20.0))
                .child(content),
        )
    }

    let mut cached = Runtime::new((), scroll_view, (340.0, 220.0), Env::new(true, 2.0));
    let mut uncached = Runtime::new((), scroll_view, (340.0, 220.0), Env::new(true, 2.0));
    uncached.paint.text_quads.or_insert().set_limits(0, 0);

    for r in [&mut cached, &mut uncached] {
        for _ in 0..30 {
            if !r.frame(1.0 / 120.0) {
                break;
            }
        }
    }
    assert_eq!(instance_bytes(&cached), instance_bytes(&uncached));

    // Step 1: force paint_content to run on every scroll step (off_once = true) so TextQuads itself
    // handles both unclipped interior rows and rows partially clipped by the viewport & ScrollFade.
    for step in 0..24 {
        let dy = if step < 16 { -4.0 } else { 4.0 };
        let copies_before = cached.paint.quads_copied();
        cached.wheel(100.0, 80.0, dy);
        cached.paint.keep.or_insert().off_once = true;
        cached.frame(1.0 / 120.0);

        uncached.wheel(100.0, 80.0, dy);
        uncached.paint.keep.or_insert().off_once = true;
        uncached.frame(1.0 / 120.0);

        assert!(
            cached.paint.quads_copied() > copies_before,
            "step={step}: expected TextQuads hits while scrolling through clip & fade"
        );
        assert_eq!(
            instance_bytes(&cached),
            instance_bytes(&uncached),
            "step={step}: clipped/faded scroll frame must match uncached bit-for-bit"
        );
        assert_eq!(cached.stats.glyphs, uncached.stats.glyphs);
    }

    // Step 2: run with PaintKeep active as well and verify zero strict keep mismatches.
    for step in 0..16 {
        let dy = if step < 8 { -3.0 } else { 3.0 };
        cached.wheel(100.0, 80.0, dy);
        cached.frame(1.0 / 120.0);
        assert_eq!(cached.paint_keep_mismatches(), 0, "step={step}: PaintKeep mismatch");
    }
}

/// A fractional device-pixel translation (1 pt = 1.5 px at 1.5x scale) refreshes subpixel glyph
/// masks instead of translating integer quads onto half-pixels, then hits again on integer shifts.
#[test]
fn fractional_device_pixel_shift_refreshes_phase_and_matches_uncached() {
    fn view(x: &f32, _: &mut Cx<f32>) -> El {
        col().w_full().h_full().pl(*x).pt(10.0).child(
            text("Subpixel phase check").w(220.0).font(TextStyle::new(13.0, 400.0)).key("sp"),
        )
    }

    let mut cached = Runtime::new(4.0f32, view, (300.0, 120.0), Env::new(true, 1.5));
    let mut uncached = Runtime::new(4.0f32, view, (300.0, 120.0), Env::new(true, 1.5));
    uncached.paint.text_quads.or_insert().set_limits(0, 0);

    cached.frame(0.0);
    uncached.frame(0.0);
    assert_eq!(instance_bytes(&cached), instance_bytes(&uncached));

    // +1 pt at 1.5x = +1.5 device px: must miss and re-emit at the 0.5 px subpixel phase.
    let copies_before = cached.paint.quads_copied();
    cached.update(|x, tx| {
        *x = 5.0;
        tx.instant();
    });
    cached.paint.keep.or_insert().off_once = true;
    cached.frame(1.0 / 120.0);
    uncached.update(|x, tx| {
        *x = 5.0;
        tx.instant();
    });
    uncached.paint.keep.or_insert().off_once = true;
    uncached.frame(1.0 / 120.0);
    assert_eq!(cached.paint.quads_copied(), copies_before, "0.5 px phase change must not reuse old phase");
    assert_eq!(instance_bytes(&cached), instance_bytes(&uncached));

    // +2 pt more at 1.5x = +3.0 device px (integer delta from 5.0 pt): hits TextQuads!
    let copies_mid = cached.paint.quads_copied();
    cached.update(|x, tx| {
        *x = 7.0;
        tx.instant();
    });
    cached.paint.keep.or_insert().off_once = true;
    cached.frame(1.0 / 120.0);
    uncached.update(|x, tx| {
        *x = 7.0;
        tx.instant();
    });
    uncached.paint.keep.or_insert().off_once = true;
    uncached.frame(1.0 / 120.0);
    assert_eq!(cached.paint.quads_copied(), copies_mid + 1, "+3.0 px shift at same phase hits TextQuads");
    assert_eq!(instance_bytes(&cached), instance_bytes(&uncached));
}

/// Overwriting a node's cached quads across text edits recycles the existing `Vec<Instance>`
/// allocation instead of allocating a fresh vector on every update.
#[test]
fn overwriting_text_quads_reuses_instance_buffer_capacity() {
    fn view(v: &u32, _: &mut Cx<u32>) -> El {
        col().w_full().child(text(format!("reading: {v:04} kPa")).key("reading"))
    }

    let mut rt = Runtime::new(10u32, view, (300.0, 100.0), Env::new(true, 2.0));
    rt.frame(0.0);
    let node_id = rt.tree.iter_nodes().find(|n| n.key.as_deref() == Some("reading")).unwrap().id;
    let (ptr0, cap0) = rt.paint.text_quads.or_init().instance_ptr_and_cap(node_id, 0).expect("cached entry");
    assert!(cap0 >= 14);

    for step in 11..=20u32 {
        rt.update(|v, _| *v = step);
        rt.frame(step as f64 / 120.0);
        let (ptr, cap) = rt.paint.text_quads.or_init().instance_ptr_and_cap(node_id, 0).expect("cached entry");
        assert_eq!(ptr, ptr0, "step={step}: Vec<Instance> buffer pointer reused across overwrite");
        assert_eq!(cap, cap0, "step={step}: Vec<Instance> capacity preserved across overwrite");
    }

    // Tightening max_bytes below the entry's updated cost drops it cleanly with zero byte drift.
    let small_cap_limit = rt.paint.text_quads.or_init().bytes() - 1;
    rt.paint.text_quads.or_insert().set_limits(8, small_cap_limit);
    assert_eq!(rt.paint.text_quads.or_init().len(), 0);
    assert_eq!(rt.paint.text_quads.or_init().bytes(), 0);
}

/// Scrolling low-bearing underscore glyphs (`"___"`, whose top sits >4 px below the baseline at
/// 2x) by 1 device pixel across `origin[1] + face.baseline == +0.5 -> -0.5` must match uncached
/// glyph emission bit-for-bit instead of shifting `y0` by 1 px, and wrapped `Align::Center`
/// overflow across `x == 0` likewise matches uncached bit-for-bit.
#[test]
fn underscore_zero_crossing_at_2x_and_centered_wrap_overflow_match_uncached() {
    fn y_view(y: &f32, _: &mut Cx<f32>) -> El {
        // IBMPlexMono upem=1000: 62.5pt at 2x = 125px (1/8 upem), underscore ymax=-95 (-11.875px < -4px),
        // and baseline sits on the 1/16 px binary grid so origin[1] + baseline hits +0.5 -> -0.5 exactly.
        let style = TextStyle { family: crate::Family::Mono, line_height: 80.0, ..TextStyle::new(62.5, 400.0) };
        col().w_full().h_full().child(
            crate::el().mt(*y).child(text("___\n___").font(style).key("u")),
        )
    }

    let mut probe = Runtime::new(0.0f32, y_view, (240.0, 240.0), Env::new(true, 2.0));
    probe.frame(0.0);
    let layout = probe.tree.iter_nodes().find(|n| n.key.as_deref() == Some("u")).unwrap()
        .text_layout().unwrap().single().unwrap();
    let baseline = layout.get(0).unwrap().items().find_map(|it| match it {
        crate::text::PositionedItem::GlyphRun(gr) => Some(gr.baseline()),
        _ => None,
    }).unwrap();
    let y0_pt = (0.5 - baseline) * 0.5;
    let y1_pt = (-0.5 - baseline) * 0.5;

    let mut cached = Runtime::new(y0_pt, y_view, (240.0, 240.0), Env::new(true, 2.0));
    let mut uncached = Runtime::new(y0_pt, y_view, (240.0, 240.0), Env::new(true, 2.0));
    uncached.paint.text_quads.or_insert().set_limits(0, 0);
    cached.frame(0.0);
    uncached.frame(0.0);
    assert_eq!(instance_bytes(&cached), instance_bytes(&uncached));

    for rt in [&mut cached, &mut uncached] {
        rt.update(|y, tx| {
            *y = y1_pt;
            tx.instant();
        });
        rt.paint.keep.or_insert().off_once = true;
        rt.frame(1.0 / 120.0);
    }
    assert_eq!(
        instance_bytes(&cached),
        instance_bytes(&uncached),
        "baseline={baseline} y0_pt={y0_pt} -> y1_pt={y1_pt}: underscore 2x baseline zero-crossing must match uncached bit-for-bit"
    );

    fn x_view(x: &f32, _: &mut Cx<f32>) -> El {
        col().w_full().h_full().pl(*x).pt(12.0).child(
            text("unbreakableoverflowword")
                .w(20.0)
                .wrap()
                .align(crate::Align::Center)
                .font(TextStyle::new(14.0, 400.0))
                .key("cx"),
        )
    }

    let mut cx_cached = Runtime::new(60.25f32, x_view, (300.0, 120.0), Env::new(true, 2.0));
    let mut cx_uncached = Runtime::new(60.25f32, x_view, (300.0, 120.0), Env::new(true, 2.0));
    cx_uncached.paint.text_quads.or_insert().set_limits(0, 0);
    cx_cached.frame(0.0);
    cx_uncached.frame(0.0);
    assert_eq!(instance_bytes(&cx_cached), instance_bytes(&cx_uncached));

    for step in 1..=120 {
        let nx = 60.25 - step as f32 * 0.5;
        for rt in [&mut cx_cached, &mut cx_uncached] {
            rt.update(|x, tx| {
                *x = nx;
                tx.instant();
            });
            rt.paint.keep.or_insert().off_once = true;
            rt.frame(1.0 / 120.0);
        }
        assert_eq!(
            instance_bytes(&cx_cached),
            instance_bytes(&cx_uncached),
            "step={step} nx={nx}: wrapped centered overflow x-shift must match uncached bit-for-bit"
        );
    }
}

/// `PaintState::rest` clears leaf scratch vectors before shrinking so partially-clipped text
/// leaves no retained `quad_inst_scratch` capacity after switching to a textless view.
#[test]
fn paint_state_rest_clears_and_shrinks_leaf_scratch_buffers() {
    fn view(show_text: &bool, _: &mut Cx<bool>) -> El {
        if *show_text {
            let body = "clipped paragraph words ".repeat(120);
            col().w_full().h_full().child(
                col()
                    .w(620.0)
                    .h(48.0)
                    .scroll(ScrollSpec { stick_bottom: false })
                    .child(text(body).w(600.0).wrap().font(TextStyle::new(13.0, 400.0)).key("big")),
            )
        } else {
            col().w_full().h_full()
        }
    }

    let mut rt = Runtime::new(true, view, (680.0, 120.0), Env::new(true, 2.0));
    rt.frame(0.0);
    assert!(rt.paint.quad_inst_scratch.len() > 128, "clipped text populated quad_inst_scratch: {}", rt.paint.quad_inst_scratch.len());

    rt.update(|s, tx| {
        *s = false;
        tx.instant();
    });
    rt.frame(1.0 / 60.0);
    rt.rest();
    assert!(rt.paint.quad_inst_scratch.is_empty(), "rest() cleared quad_inst_scratch");
    assert!(rt.paint.quad_inst_scratch.capacity() <= 64, "rest() shrank quad_inst_scratch: {}", rt.paint.quad_inst_scratch.capacity());
    assert!(rt.paint.glyph_scratch.is_empty() && rt.paint.glyph_scratch.capacity() <= 64);
    assert!(rt.paint.pages_scratch.is_empty() && rt.paint.pages_scratch.capacity() <= 16);
}

#[test]
fn incomplete_or_empty_text_quads_entries_never_serve_translated_hits() {
    let mut rt = Runtime::new((), |_, _| text("seed").key("s"), (120.0, 60.0), Env::new(true, 2.0));
    rt.frame(0.0);
    let layout = rt.tree.iter_nodes().find(|n| n.key.as_deref() == Some("s")).unwrap()
        .text_layout().unwrap().single().unwrap().clone();
    let layout_id = rt.text.layout_id(&layout).unwrap();
    let sample = *rt.instances.iter().find(|i| i.kind() == Some(crate::render::Kind::Glyph)).unwrap();
    let clip = [0.0, 0.0, 240.0, 120.0];
    let meta = QuadMeta {
        key: 42,
        origin: [20.0, 30.0],
        cull: [sample.rect[0] + sample.rect[2], sample.rect[1] + sample.rect[3], sample.rect[0], sample.rect[1]],
        bounds: [sample.rect[0], sample.rect[1], sample.rect[0] + sample.rect[2], sample.rect[1] + sample.rect[3]],
        margin: 40.0,
        lead: [0.0, 0.0],
        min_half_dist: [0.0, 0.0],
        dyadic_pens: [true, true],
        ltr_unindented: true,
    };

    let mut tq = TextQuads::new();
    let id = NodeId(999);
    // Incomplete entry (any glyph in band was Rasterized::Unplaced): never hits at same or translated origin.
    tq.insert(id, 0, layout_id, meta, false, &[sample], &[(0, 16)]);
    assert!(tq.get(id, 0, layout_id, 42, [20.0, 30.0], clip, 1.0, 1.0).is_none());
    assert!(tq.get(id, 0, layout_id, 42, [20.0, 34.0], clip, 1.0, 1.0).is_none());

    // Overwriting with complete = true restores both same-origin and integer-translated hits.
    tq.insert(id, 0, layout_id, meta, true, &[sample], &[(0, 16)]);
    assert!(tq.get(id, 0, layout_id, 42, [20.0, 30.0], clip, 1.0, 1.0).is_some());
    assert_eq!(tq.get(id, 0, layout_id, 42, [20.0, 34.0], clip, 1.0, 1.0).unwrap().delta, [0.0, 4.0]);

    // Empty-instances entry: matches at exact recorded origin only, never on translated or zoomed origins.
    let empty_id = NodeId(1000);
    tq.insert(empty_id, 0, layout_id, meta, true, &[], &[]);
    assert!(tq.get(empty_id, 0, layout_id, 42, [20.0, 30.0], clip, 1.0, 1.0).is_some());
    assert!(tq.get(empty_id, 0, layout_id, 42, [20.0, 34.0], clip, 1.0, 1.0).is_none());
    assert!(tq.get(empty_id, 0, layout_id, 42, [20.5, 30.0], clip, 1.25, 1.0).is_none());
}

#[test]
fn text_quads_heap_gauge_tracks_insert_remove_rest_clear_and_drop() {
    if !procwatch::gauges_enabled() {
        return;
    }
    let sample = Instance {
        rect: [20.0, 30.0, 8.0, 12.0],
        radii: [0.0; 4],
        fill: [1.0; 4],
        border: [0.0; 4],
        params: [0.0, KIND_GLYPH, 0.0, 1.0],
        uv: [0.0, 0.0, 0.1, 0.1],
        clip: [0.0, 0.0, 200.0, 200.0],
        fade: [0; 4],
    };
    let meta = QuadMeta {
        key: 7,
        origin: [20.0, 30.0],
        cull: [28.0, 42.0, 20.0, 30.0],
        bounds: [20.0, 30.0, 28.0, 42.0],
        margin: 40.0,
        lead: [0.0, 0.0],
        min_half_dist: [0.0, 0.0],
        dyadic_pens: [true, true],
        ltr_unindented: true,
    };
    let layout_id = LayoutId::default();
    let mut tq = TextQuads::new();
    assert_eq!(tq.gauge_bytes(), 0);

    tq.insert(NodeId(1), 0, layout_id, meta, true, &[sample; 4], &[(0, 4)]);
    let after_one = tq.gauge_bytes();
    assert!(after_one >= tq.bytes() && after_one > 0);

    tq.insert(NodeId(2), 0, layout_id, meta, true, &[sample; 16], &[(0, 16)]);
    let after_two = tq.gauge_bytes();
    assert!(after_two > after_one);

    // Remove stashes spare buffer; `rest` drops spare and unmounted entries.
    tq.remove(NodeId(2), 0);
    let after_remove = tq.gauge_bytes();
    tq.rest(true, |id| id == NodeId(1));
    assert!(tq.gauge_bytes() <= after_remove);

    #[cfg(not(target_arch = "wasm32"))]
    {
        tq.clear();
        assert_eq!(tq.gauge_bytes(), 0);
    }

    tq.insert(NodeId(3), 0, layout_id, meta, true, &[sample; 8], &[(0, 8)]);
    assert!(tq.gauge_bytes() > 0);
    assert!(super::TEXT_QUADS_GAUGE.get() >= tq.gauge_bytes() as i64);
    assert_eq!(super::TEXT_QUADS_GAUGE.kind(), procwatch::GaugeKind::Heap);
    drop(tq);
}

#[test]
fn text_quads_rest_evicts_offscreen_and_stale_pieces_and_enforces_idle_cap() {
    let sample = Instance {
        rect: [20.0, 30.0, 8.0, 12.0],
        radii: [0.0; 4],
        fill: [1.0; 4],
        border: [0.0; 4],
        params: [0.0, KIND_GLYPH, 0.0, 1.0],
        uv: [0.0, 0.0, 0.1, 0.1],
        clip: [0.0, 0.0, 200.0, 200.0],
        fade: [0; 4],
    };
    let meta = QuadMeta {
        key: 9,
        origin: [20.0, 30.0],
        cull: [28.0, 42.0, 20.0, 30.0],
        bounds: [20.0, 30.0, 28.0, 42.0],
        margin: 40.0,
        lead: [0.0, 0.0],
        min_half_dist: [0.0, 0.0],
        dyadic_pens: [true, true],
        ltr_unindented: true,
    };
    let clip = [0.0, 0.0, 200.0, 200.0];
    let layout_id = LayoutId::default();
    let mut tq = TextQuads::new();

    // Frame 1: visible single-piece node (1), multi-piece node (2, piece 0), off-screen node (3).
    tq.begin_frame();
    tq.insert(NodeId(1), 0, layout_id, meta, true, &[sample; 12], &[(0, 12)]);
    // Overwrite with fewer glyphs to leave Vec slack (cap > len) before idle rest.
    tq.insert(NodeId(1), 0, layout_id, meta, true, &[sample; 7], &[(0, 7)]);
    tq.insert(NodeId(2), 0, layout_id, meta, true, &[sample; 16], &[(0, 16)]);
    tq.insert(NodeId(3), 0, layout_id, meta, true, &[sample; 32], &[(0, 32)]);

    // Frame 2: multi-piece node (2) scrolls to piece 1; node (1) stays visible via PaintKeep.
    tq.begin_frame();
    tq.insert(NodeId(2), 1, layout_id, meta, true, &[sample; 10], &[(0, 10)]);
    assert_eq!(tq.len(), 4);

    // Active soft trim (idle_rest = false) preserves all live nodes including off-screen (3)
    // and scrolled-off piece (2, 0).
    tq.rest(false, |_| true);
    assert_eq!(tq.len(), 4);

    let bytes_before = tq.bytes();
    let gauge_before = tq.gauge_bytes();

    // Idle rest (idle_rest = true) drops off-screen node (3), drops stale piece (2, 0),
    // keeps visible node (1) and active piece (2, 1), and reclaims per-entry Vec slack.
    tq.rest(true, |id| id == NodeId(1) || id == NodeId(2));
    assert_eq!(tq.len(), 2);
    assert!(tq.bytes() < bytes_before);
    assert!(tq.get(NodeId(1), 0, layout_id, 9, [20.0, 30.0], clip, 1.0, 1.0).is_some());
    assert!(tq.get(NodeId(2), 1, layout_id, 9, [20.0, 30.0], clip, 1.0, 1.0).is_some());
    assert!(tq.get(NodeId(2), 0, layout_id, 9, [20.0, 30.0], clip, 1.0, 1.0).is_none());
    assert!(tq.get(NodeId(3), 0, layout_id, 9, [20.0, 30.0], clip, 1.0, 1.0).is_none());
    assert_eq!(tq.instance_ptr_and_cap(NodeId(1), 0).unwrap().1, 7, "idle rest shrinks Vec slack");
    if procwatch::gauges_enabled() {
        assert!(tq.gauge_bytes() < gauge_before);
    }

    // Idle cap: even if > IDLE_TEXT_QUAD_BYTES of visible nodes are cached, idle rest bounds it.
    let big = vec![sample; 1024]; // ~40 KiB per entry (24 B quad + 16 B extra_uv)
    for i in 10..40u64 {
        tq.insert(NodeId(i), 0, layout_id, meta, true, &big, &[(0, 1024)]);
    }
    assert!(tq.bytes() > IDLE_TEXT_QUAD_BYTES);
    tq.rest(true, |_| true);
    assert!(tq.bytes() <= IDLE_TEXT_QUAD_BYTES, "idle rest exceeded cap: {}", tq.bytes());
    assert!(tq.len() <= IDLE_TEXT_QUAD_ENTRIES);

    // Empty idle rest releases the backing map so gauge drops to 0.
    tq.rest(true, |_| false);
    assert_eq!(tq.len(), 0);
    assert_eq!(tq.bytes(), 0);
    if procwatch::gauges_enabled() {
        assert_eq!(tq.gauge_bytes(), 0);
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

fn meta_for(key: u64, origin: [f32; 2], instances: &[Instance]) -> QuadMeta {
    let mut cull = [f32::INFINITY, f32::INFINITY, f32::NEG_INFINITY, f32::NEG_INFINITY];
    let mut bounds = [f32::INFINITY, f32::INFINITY, f32::NEG_INFINITY, f32::NEG_INFINITY];
    for inst in instances {
        let (x0, y0) = (inst.rect[0], inst.rect[1]);
        let (x1, y1) = (x0 + inst.rect[2], y0 + inst.rect[3]);
        cull = [cull[0].min(x1), cull[1].min(y1), cull[2].max(x0), cull[3].max(y0)];
        bounds = [bounds[0].min(x0), bounds[1].min(y0), bounds[2].max(x1), bounds[3].max(y1)];
    }
    QuadMeta {
        key,
        origin,
        cull,
        bounds,
        margin: 40.0,
        lead: [0.0, 0.0],
        min_half_dist: [0.0, 0.0],
        dyadic_pens: [true, true],
        ltr_unindented: true,
    }
}

fn assert_instance_bits_eq(actual: &Instance, expected: &Instance, ctx: &str) {
    assert_eq!(actual.rect.map(f32::to_bits), expected.rect.map(f32::to_bits), "{ctx}: rect");
    assert_eq!(actual.radii.map(f32::to_bits), expected.radii.map(f32::to_bits), "{ctx}: radii");
    assert_eq!(actual.fill.map(f32::to_bits), expected.fill.map(f32::to_bits), "{ctx}: fill");
    assert_eq!(actual.border.map(f32::to_bits), expected.border.map(f32::to_bits), "{ctx}: border");
    assert_eq!(actual.params.map(f32::to_bits), expected.params.map(f32::to_bits), "{ctx}: params");
    assert_eq!(actual.uv.map(f32::to_bits), expected.uv.map(f32::to_bits), "{ctx}: uv");
    assert_eq!(actual.clip.map(f32::to_bits), expected.clip.map(f32::to_bits), "{ctx}: clip");
    assert_eq!(actual.fade, expected.fade, "{ctx}: fade");
}

fn exact_live_bytes(tq: &TextQuads) -> usize {
    tq.entries.values().map(Entry::heap_bytes).sum()
}

fn side_lens(tq: &TextQuads, node: NodeId, piece: usize) -> Option<(usize, usize)> {
    tq.entries
        .get(&Slot::rest(node, piece))
        .map(|e| (e.extra_styles.len(), e.extra_uvs.len()))
}

#[test]
fn compact_glyph_quad_layout_and_bit_exact_roundtrip() {
    assert_eq!(size_of::<GlyphQuad>(), 24);
    assert_eq!(size_of::<QuadStyle>(), 20);
    assert_eq!(MAX_TEXT_QUAD_BYTES, 2 << 20);
    assert_eq!(ACTIVE_SOFT_TEXT_QUAD_BYTES, 1 << 20);
    assert_eq!(IDLE_TEXT_QUAD_BYTES, 512 << 10);

    let layout_id = LayoutId::default();
    let clip = [0.0, 0.0, 500.0, 500.0];
    let fade = [11u32, 22, 33, 44];
    let mut tq = TextQuads::new();

    // 1. Single-color paragraph with integer UVs (including u16::MAX, -0.0 fill, lcd false/true):
    //    zero extra_styles and zero extra_uvs allocations.
    let single_src = vec![
        make_glyph([10.0, 20.0, 8.0, 12.0], [1.0, -0.0, 0.25, 1.0], 1.15, 0, false, [0.0, 0.0, 0.0, 0.0]),
        make_glyph([20.0, 20.0, 8.0, 12.0], [1.0, -0.0, 0.25, 1.0], 1.15, 3, true, [128.0, 2047.0, 0.0, 0.0]),
        make_glyph(
            [30.0, 20.0, 8.0, 12.0],
            [1.0, -0.0, 0.25, 1.0],
            1.15,
            u16::MAX,
            false,
            [u16::MAX as f32, u16::MAX as f32, 0.0, 0.0],
        ),
    ];
    let single_meta = meta_for(1, [10.0, 20.0], &single_src);
    tq.insert(NodeId(1), 0, layout_id, single_meta, true, &single_src, &[(0, 10)]);
    assert_eq!(side_lens(&tq, NodeId(1), 0), Some((0, 0)));
    assert_eq!(tq.bytes(), exact_live_bytes(&tq));

    let mut out = Vec::new();
    let mut cycles = keep::cycle::CyclePaint::default();
    let cached = tq.get(NodeId(1), 0, layout_id, 1, [10.0, 20.0], clip, 1.0, 1.0).unwrap();
    assert_eq!(cached.emit_into(&mut out, &mut cycles, clip, fade), single_src.len());
    for (i, (got, want)) in out.iter().zip(&single_src).enumerate() {
        let mut expected = *want;
        expected.clip = clip;
        expected.fade = fade;
        assert_instance_bits_eq(got, &expected, &format!("single[{i}]"));
    }

    // Translated & partially clipped emission also matches bit-for-bit.
    out.clear();
    let sub_clip = [23.0, 15.0, 36.0, 40.0];
    let cached = tq.get(NodeId(1), 0, layout_id, 1, [14.0, 17.0], sub_clip, 1.0, 1.0).unwrap();
    assert_eq!(cached.delta, [4.0, -3.0]);
    assert_eq!(cached.emit_into(&mut out, &mut cycles, sub_clip, fade), 2);
    for (got, want) in out.iter().zip(&single_src[1..]) {
        let mut expected = *want;
        expected.rect[0] += 4.0;
        expected.rect[1] -= 3.0;
        expected.clip = sub_clip;
        expected.fade = fade;
        assert_instance_bits_eq(got, &expected, "single-clipped");
    }

    // 2. Multi-color (> STYLE_MAP_THRESHOLD) including +0.0 vs -0.0 fill and differing coverage.
    let mut multi_src = vec![
        make_glyph([10.0, 20.0, 8.0, 12.0], [0.0, 0.0, 0.0, 1.0], 1.0, 0, false, [4.0, 8.0, 0.0, 0.0]),
        make_glyph([20.0, 20.0, 8.0, 12.0], [-0.0, 0.0, 0.0, 1.0], 1.0, 0, true, [12.0, 8.0, 0.0, 0.0]),
        make_glyph([30.0, 20.0, 8.0, 12.0], [0.0, 0.0, 0.0, 1.0], 1.25, 1, false, [20.0, 8.0, 0.0, 0.0]),
    ];
    for i in 1..=12u16 {
        let fill = [i as f32 / 16.0, 0.5, 0.25, 1.0];
        multi_src.push(make_glyph(
            [40.0 + i as f32 * 10.0, 20.0, 8.0, 12.0],
            fill,
            1.0 + i as f32 * 0.05,
            i % 4,
            i % 2 == 1,
            [i as f32 * 8.0, 16.0, 0.0, 0.0],
        ));
    }
    multi_src.push(multi_src[0]);
    multi_src.push(multi_src[5]);
    let multi_meta = meta_for(2, [10.0, 20.0], &multi_src);
    tq.insert(NodeId(2), 0, layout_id, multi_meta, true, &multi_src, &[(0, 16)]);
    assert_eq!(side_lens(&tq, NodeId(2), 0), Some((14, 0)));
    assert_eq!(tq.bytes(), exact_live_bytes(&tq));

    out.clear();
    let cached = tq.get(NodeId(2), 0, layout_id, 2, [10.0, 20.0], clip, 1.0, 1.0).unwrap();
    assert_eq!(cached.emit_into(&mut out, &mut cycles, clip, fade), multi_src.len());
    for (i, (got, want)) in out.iter().zip(&multi_src).enumerate() {
        let mut expected = *want;
        expected.clip = clip;
        expected.fade = fade;
        assert_instance_bits_eq(got, &expected, &format!("multi[{i}]"));
    }

    // 3. Fallback extra_uvs for fractional, negative, -0.0, > u16::MAX, and non-zero uv[2..4].
    let uv_cases: [[f32; 4]; 9] = [
        [10.0, 20.0, 0.0, 0.0],           // inline
        [12.5, 34.25, 0.0, 0.0],          // fractional -> extra
        [-1.0, 4.0, 0.0, 0.0],            // negative -> extra
        [-0.0, 0.0, 0.0, 0.0],            // -0.0 in uv[0] -> extra
        [0.0, -0.0, 0.0, 0.0],            // -0.0 in uv[1] -> extra
        [0.0, 0.0, -0.0, 0.0],            // -0.0 in uv[2] -> extra
        [65536.0, 70000.0, 0.0, 0.0],     // > u16::MAX -> extra
        [16.0, 32.0, 8.0, 12.0],          // non-zero uv[2..4] -> extra
        [u16::MAX as f32, 0.0, 0.0, 0.0], // inline
    ];
    let uv_src: Vec<Instance> = uv_cases
        .iter()
        .enumerate()
        .map(|(i, &uv)| {
            make_glyph(
                [10.0 + i as f32 * 10.0, 20.0, 8.0, 12.0],
                [0.8, 0.7, 0.6, 1.0],
                1.0,
                (i % 3) as u16,
                i % 2 == 1,
                uv,
            )
        })
        .collect();
    let uv_meta = meta_for(3, [10.0, 20.0], &uv_src);
    tq.insert(NodeId(3), 0, layout_id, uv_meta, true, &uv_src, &[(0, 9)]);
    assert_eq!(side_lens(&tq, NodeId(3), 0), Some((0, 7)));
    assert_eq!(tq.bytes(), exact_live_bytes(&tq));
    if procwatch::gauges_enabled() {
        assert_eq!(tq.gauge_bytes(), tq.retained_bytes());
    }

    out.clear();
    let cached = tq.get(NodeId(3), 0, layout_id, 3, [10.0, 20.0], clip, 1.0, 1.0).unwrap();
    assert_eq!(cached.emit_into(&mut out, &mut cycles, clip, fade), uv_src.len());
    for (i, (got, want)) in out.iter().zip(&uv_src).enumerate() {
        let mut expected = *want;
        expected.clip = clip;
        expected.fade = fade;
        assert_instance_bits_eq(got, &expected, &format!("uv[{i}]"));
    }
}

#[test]
fn text_quads_style_overflow_guard_skips_cleanly_without_corrupting_meta() {
    let layout_id = LayoutId::default();
    let clip = [0.0, 0.0, 500.0, 500.0];
    let fade = [0u32; 4];
    let mut tq = TextQuads::new();

    // Boundary: 16,384 distinct styles (base_style + 16,383 extra_styles = MAX_EXTRA_STYLES).
    // Final glyph exercises max style_idx (0x3FFF) + lcd (bit 14) + extra_uv (bit 15) = 0xFFFF.
    let mut boundary: Vec<Instance> = (0..=MAX_EXTRA_STYLES)
        .map(|i| {
            let is_last = i == MAX_EXTRA_STYLES;
            make_glyph(
                [10.0, 20.0, 8.0, 12.0],
                [i as f32, 0.25, 0.5, 1.0],
                1.0,
                if is_last { 5 } else { 0 },
                is_last,
                if is_last { [12.5, 34.5, 8.0, 12.0] } else { [4.0, 8.0, 0.0, 0.0] },
            )
        })
        .collect();
    let meta = meta_for(77, [10.0, 20.0], &boundary);
    tq.insert(NodeId(1), 0, layout_id, meta, true, &boundary, &[(0, 16)]);
    assert_eq!(tq.len(), 1);
    assert_eq!(side_lens(&tq, NodeId(1), 0), Some((MAX_EXTRA_STYLES, 1)));
    assert_eq!(tq.bytes(), exact_live_bytes(&tq));

    let mut out = Vec::new();
    let mut cycles = keep::cycle::CyclePaint::default();
    let cached = tq.get(NodeId(1), 0, layout_id, 77, [10.0, 20.0], clip, 1.0, 1.0).unwrap();
    assert_eq!(cached.emit_into(&mut out, &mut cycles, clip, fade), boundary.len());
    for idx in [0usize, 1, 7, 8, 9, MAX_EXTRA_STYLES / 2, MAX_EXTRA_STYLES] {
        assert_instance_bits_eq(&out[idx], &boundary[idx], &format!("boundary[{idx}]"));
    }

    // Overflow: 16,385 distinct styles (16,384 extra) on a fresh slot skips cleanly.
    boundary.push(make_glyph(
        [10.0, 20.0, 8.0, 12.0],
        [(MAX_EXTRA_STYLES + 1) as f32, 0.25, 0.5, 1.0],
        1.0,
        0,
        false,
        [4.0, 8.0, 0.0, 0.0],
    ));
    let bytes_before = tq.bytes();
    tq.insert(NodeId(2), 0, layout_id, meta, true, &boundary, &[(0, 16)]);
    assert_eq!(tq.len(), 1);
    assert!(tq.get(NodeId(2), 0, layout_id, 77, [10.0, 20.0], clip, 1.0, 1.0).is_none());
    assert_eq!(tq.bytes(), bytes_before);
    assert_eq!(tq.bytes(), exact_live_bytes(&tq));

    // Overflow overwriting an existing cached slot removes the stale entry with zero drift.
    tq.insert(NodeId(1), 0, layout_id, meta, true, &boundary, &[(0, 16)]);
    assert_eq!(tq.len(), 0);
    assert_eq!(tq.bytes(), 0);
    assert_eq!(exact_live_bytes(&tq), 0);
    if procwatch::gauges_enabled() {
        assert_eq!(tq.gauge_bytes(), tq.retained_bytes());
    }
}

#[test]
fn text_quads_active_trim_unused_shrinks_slack_drops_stale_pieces_and_evicts_offscreen_to_soft_cap() {
    let sample = make_glyph([20.0, 30.0, 8.0, 12.0], [1.0; 4], 1.0, 0, false, [4.0, 8.0, 0.0, 0.0]);
    let meta = meta_for(11, [20.0, 30.0], &[sample]);
    let clip = [0.0, 0.0, 200.0, 200.0];
    let layout_id = LayoutId::default();
    let mut tq = TextQuads::new();

    // Frame 1: slack nodes (1 & 2), multi-piece nodes (3, 4, 5), and soon-unmounted node (6).
    tq.begin_frame();
    tq.insert(NodeId(1), 0, layout_id, meta, true, &[sample; 16], &[(0, 16)]);
    tq.insert(NodeId(1), 0, layout_id, meta, true, &[sample; 7], &[(0, 7)]); // 56% slack > 25%
    tq.insert(NodeId(2), 0, layout_id, meta, true, &[sample; 16], &[(0, 16)]);
    tq.insert(NodeId(2), 0, layout_id, meta, true, &[sample; 13], &[(0, 13)]); // 18.75% slack <= 25%
    tq.insert(NodeId(3), 0, layout_id, meta, true, &[sample; 8], &[(0, 8)]);
    tq.insert(NodeId(4), 0, layout_id, meta, true, &[sample; 8], &[(0, 8)]);
    tq.insert(NodeId(4), 1, layout_id, meta, true, &[sample; 8], &[(0, 8)]);
    tq.insert(NodeId(5), 1, layout_id, meta, true, &[sample; 8], &[(0, 8)]);
    tq.insert(NodeId(6), 0, layout_id, meta, true, &[sample; 8], &[(0, 8)]);

    // Advance past ACTIVE_STALE_PIECE_FRAMES (16) and paint node 3's newer piece 1.
    for _ in 0..20 {
        tq.begin_frame();
    }
    tq.insert(NodeId(3), 1, layout_id, meta, true, &[sample; 8], &[(0, 8)]);

    // Active trim: nodes 1..=5 mounted (6 unmounted); nodes 1, 2, 3, 5 seen (4 offscreen).
    tq.trim_unused(
        |id| (1..=5).contains(&id.0),
        |id| matches!(id.0, 1 | 2 | 3 | 5),
    );
    assert_eq!(tq.instance_ptr_and_cap(NodeId(1), 0).unwrap().1, 7, ">25% Vec slack shrunk");
    assert_eq!(tq.instance_ptr_and_cap(NodeId(2), 0).unwrap().1, 16, "<=25% Vec slack preserved");
    assert!(tq.get(NodeId(3), 0, layout_id, 11, [20.0, 30.0], clip, 1.0, 1.0).is_none(), "stale superseded piece dropped");
    assert!(tq.get(NodeId(3), 1, layout_id, 11, [20.0, 30.0], clip, 1.0, 1.0).is_some(), "active piece kept");
    assert!(tq.get(NodeId(4), 1, layout_id, 11, [20.0, 30.0], clip, 1.0, 1.0).is_none(), "stale offscreen piece>0 dropped");
    assert!(tq.get(NodeId(4), 0, layout_id, 11, [20.0, 30.0], clip, 1.0, 1.0).is_some(), "offscreen piece 0 kept under 1 MiB");
    assert!(tq.get(NodeId(5), 1, layout_id, 11, [20.0, 30.0], clip, 1.0, 1.0).is_some(), "seen PaintKeep piece>0 kept");
    assert!(tq.get(NodeId(6), 0, layout_id, 11, [20.0, 30.0], clip, 1.0, 1.0).is_none(), "unmounted node dropped");
    assert_eq!(tq.bytes(), exact_live_bytes(&tq));

    // Offscreen LRU eviction down to ACTIVE_SOFT_TEXT_QUAD_BYTES (1 MiB) while keeping seen warm.
    tq.clear();
    let chunk = vec![sample; 1024]; // ~24.8 KiB per entry
    for i in 100..116u64 {
        tq.insert(NodeId(i), 0, layout_id, meta, true, &chunk, &[(0, 1024)]);
    }
    for i in 200..244u64 {
        tq.insert(NodeId(i), 0, layout_id, meta, true, &chunk, &[(0, 1024)]);
    }
    // Bump NodeId(200) to newest stamp so LRU evicts 201.. before 200.
    assert!(tq.get(NodeId(200), 0, layout_id, 11, [20.0, 30.0], clip, 1.0, 1.0).is_some());
    assert!(tq.bytes() > ACTIVE_SOFT_TEXT_QUAD_BYTES);
    assert!(tq.bytes() <= MAX_TEXT_QUAD_BYTES);

    tq.trim_unused(|_| true, |id| (100..116).contains(&id.0));
    assert!(
        tq.bytes() <= ACTIVE_SOFT_TEXT_QUAD_BYTES,
        "active trim must cap offscreen bytes to 1 MiB, got {}",
        tq.bytes()
    );
    assert_eq!(tq.bytes(), exact_live_bytes(&tq));
    if procwatch::gauges_enabled() {
        assert_eq!(tq.gauge_bytes(), tq.retained_bytes());
    }
    for i in 100..116u64 {
        assert!(
            tq.get(NodeId(i), 0, layout_id, 11, [20.0, 30.0], clip, 1.0, 1.0).is_some(),
            "seen node {i} must stay warm"
        );
    }
    assert!(
        tq.get(NodeId(201), 0, layout_id, 11, [20.0, 30.0], clip, 1.0, 1.0).is_none(),
        "oldest unseen offscreen node must evict first"
    );
    assert!(
        tq.get(NodeId(200), 0, layout_id, 11, [20.0, 30.0], clip, 1.0, 1.0).is_some(),
        "recently touched unseen node must survive ahead of older offscreen entries"
    );
    assert!(
        tq.get(NodeId(243), 0, layout_id, 11, [20.0, 30.0], clip, 1.0, 1.0).is_some(),
        "newest unseen offscreen node must survive within 1 MiB budget"
    );

    // If seen entries alone exceed ACTIVE_SOFT_TEXT_QUAD_BYTES, trim_unused evicts all unseen
    // entries while preserving every seen entry.
    tq.clear();
    for i in 300..348u64 {
        tq.insert(NodeId(i), 0, layout_id, meta, true, &chunk, &[(0, 1024)]);
    }
    for i in 400..404u64 {
        tq.insert(NodeId(i), 0, layout_id, meta, true, &chunk, &[(0, 1024)]);
    }
    tq.trim_unused(|_| true, |id| (300..348).contains(&id.0));
    assert_eq!(tq.len(), 48, "all 48 seen entries survive while all 4 unseen entries evict");
    assert!(tq.bytes() > ACTIVE_SOFT_TEXT_QUAD_BYTES);
    assert_eq!(tq.bytes(), exact_live_bytes(&tq));
    if procwatch::gauges_enabled() {
        assert_eq!(tq.gauge_bytes(), tq.retained_bytes());
    }
}
