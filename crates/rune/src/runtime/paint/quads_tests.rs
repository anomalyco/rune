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
        uncached.paint.text_quads.set_limits(0, 0);

        cached.frame(0.0);
        uncached.frame(0.0);
        assert_eq!(instance_bytes(&cached), instance_bytes(&uncached), "initial frame matches");
        let base_first = cached.instances.iter().find(|i| i.params[1] == KIND_GLYPH).expect("glyph").rect;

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
            cached.paint.keep.off_once = true;
            cached.frame(1.0 / 120.0);

            uncached.update(|p, tx| {
                p.x = nx;
                p.y = ny;
                tx.instant();
            });
            uncached.paint.keep.off_once = true;
            uncached.frame(1.0 / 120.0);

            let cur_first = cached.instances.iter().find(|i| i.params[1] == KIND_GLYPH).expect("glyph").rect;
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
    uncached.paint.text_quads.set_limits(0, 0);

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
        cached.paint.keep.off_once = true;
        cached.frame(1.0 / 120.0);

        uncached.wheel(100.0, 80.0, dy);
        uncached.paint.keep.off_once = true;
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
    uncached.paint.text_quads.set_limits(0, 0);

    cached.frame(0.0);
    uncached.frame(0.0);
    assert_eq!(instance_bytes(&cached), instance_bytes(&uncached));

    // +1 pt at 1.5x = +1.5 device px: must miss and re-emit at the 0.5 px subpixel phase.
    let copies_before = cached.paint.quads_copied();
    cached.update(|x, tx| {
        *x = 5.0;
        tx.instant();
    });
    cached.paint.keep.off_once = true;
    cached.frame(1.0 / 120.0);
    uncached.update(|x, tx| {
        *x = 5.0;
        tx.instant();
    });
    uncached.paint.keep.off_once = true;
    uncached.frame(1.0 / 120.0);
    assert_eq!(cached.paint.quads_copied(), copies_before, "0.5 px phase change must not reuse old phase");
    assert_eq!(instance_bytes(&cached), instance_bytes(&uncached));

    // +2 pt more at 1.5x = +3.0 device px (integer delta from 5.0 pt): hits TextQuads!
    let copies_mid = cached.paint.quads_copied();
    cached.update(|x, tx| {
        *x = 7.0;
        tx.instant();
    });
    cached.paint.keep.off_once = true;
    cached.frame(1.0 / 120.0);
    uncached.update(|x, tx| {
        *x = 7.0;
        tx.instant();
    });
    uncached.paint.keep.off_once = true;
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
    let node_id = rt.tree.nodes.iter().find(|n| n.key.as_deref() == Some("reading")).unwrap().id;
    let (ptr0, cap0) = rt.paint.text_quads.instance_ptr_and_cap(node_id, 0).expect("cached entry");
    assert!(cap0 >= 14);

    for step in 11..=20u32 {
        rt.update(|v, _| *v = step);
        rt.frame(step as f64 / 120.0);
        let (ptr, cap) = rt.paint.text_quads.instance_ptr_and_cap(node_id, 0).expect("cached entry");
        assert_eq!(ptr, ptr0, "step={step}: Vec<Instance> buffer pointer reused across overwrite");
        assert_eq!(cap, cap0, "step={step}: Vec<Instance> capacity preserved across overwrite");
    }

    // Tightening max_bytes below the entry's updated cost drops it cleanly with zero byte drift.
    let small_cap_limit = rt.paint.text_quads.bytes() - 1;
    rt.paint.text_quads.set_limits(8, small_cap_limit);
    assert_eq!(rt.paint.text_quads.len(), 0);
    assert_eq!(rt.paint.text_quads.bytes(), 0);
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
    let layout = probe.tree.nodes.iter().find(|n| n.key.as_deref() == Some("u")).unwrap()
        .text_layout().unwrap().single().unwrap();
    let baseline = layout.get(0).unwrap().items().find_map(|it| match it {
        parley::PositionedLayoutItem::GlyphRun(gr) => Some(gr.baseline()),
        _ => None,
    }).unwrap();
    let y0_pt = (0.5 - baseline) * 0.5;
    let y1_pt = (-0.5 - baseline) * 0.5;

    let mut cached = Runtime::new(y0_pt, y_view, (240.0, 240.0), Env::new(true, 2.0));
    let mut uncached = Runtime::new(y0_pt, y_view, (240.0, 240.0), Env::new(true, 2.0));
    uncached.paint.text_quads.set_limits(0, 0);
    cached.frame(0.0);
    uncached.frame(0.0);
    assert_eq!(instance_bytes(&cached), instance_bytes(&uncached));

    for rt in [&mut cached, &mut uncached] {
        rt.update(|y, tx| {
            *y = y1_pt;
            tx.instant();
        });
        rt.paint.keep.off_once = true;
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
    cx_uncached.paint.text_quads.set_limits(0, 0);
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
            rt.paint.keep.off_once = true;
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
    let layout = rt.tree.nodes.iter().find(|n| n.key.as_deref() == Some("s")).unwrap()
        .text_layout().unwrap().single().unwrap().clone();
    let layout_id = rt.text.layout_id(&layout).unwrap();
    let sample = *rt.instances.iter().find(|i| i.params[1] == KIND_GLYPH).unwrap();
    let clip = [0.0, 0.0, 240.0, 120.0];
    let meta = QuadMeta {
        key: 42,
        origin: [20.0, 30.0],
        cull: [sample.rect[0] + sample.rect[2], sample.rect[1] + sample.rect[3], sample.rect[0], sample.rect[1]],
        bounds: [sample.rect[0], sample.rect[1], sample.rect[0] + sample.rect[2], sample.rect[1] + sample.rect[3]],
        margin: 40.0,
        lead: [0.0, 0.0],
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
    let big = vec![sample; 1024]; // ~57 KiB per entry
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
