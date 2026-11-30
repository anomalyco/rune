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
