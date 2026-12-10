use crate::{Color, Cx, El, Env, Runtime, ScrollSpec, TextStyle, col, el, text};

#[test]
fn runtime_trim_unused_preserves_visible_glyph_cache_after_600_paint_keep_frames_and_evicts_offscreen() {

    const LINE: &str = "Amber lantern orchard quiet harbor, copper meadow signal drift. ";
    struct S {
        badge: bool,
    }
    fn view(s: &S, _: &mut Cx<S>) -> El {
        let dot_bg = if s.badge { Color::WHITE } else { Color::BLACK };
        col()
            .key("root")
            .size(320.0, 200.0)
            .child(el().key("badge").size(12.0, 12.0).fill(dot_bg))
            .child(
                col()
                    .key("scroll")
                    .size(320.0, 180.0)
                    .scroll(ScrollSpec { stick_bottom: false })
                    .children((0..30).map(|i| {
                        text(format!("{i}. {}", LINE.repeat(3)))
                            .key(format!("p{i}"))
                            .font(TextStyle::new(13.0, 400.0))
                            .color(Color::WHITE)
                            .w_full()
                    })),
            )
    }

    let mut rt = Runtime::new(S { badge: false }, view, (320.0, 200.0), Env::new(true, 2.0));
    #[cfg(debug_assertions)]
    rt.set_paint_keep_strict(true);
    rt.frame(0.0);

    // Scroll down so early paragraphs stay mounted off-screen while later paragraphs are visible.
    for _ in 0..16 {
        rt.wheel(160.0, 100.0, -8.0);
        rt.frame(1.0 / 60.0);
    }
    for _ in 0..40 {
        if !rt.frame(1.0 / 60.0) {
            break;
        }
    }

    let glyph_before = rt.text.glyph_cache.len();
    let glyph_bytes_before = rt.text.glyph_cache.bytes();
    assert!(glyph_before >= 10, "expected off-screen + visible GlyphCache entries, got {glyph_before}");

    // Advance >= 600 frames via unrelated badge repaints where PaintKeep / TextQuads serve every
    // visible paragraph without re-querying GlyphCache.
    rt.set_paint_keep_copies(true);
    let flat_before_loop = rt.text.glyph_cache.flattened;
    for _ in 0..605 {
        rt.update(|s, _| s.badge = !s.badge);
        rt.frame(1.0 / 60.0);
    }
    assert_eq!(
        rt.text.glyph_cache.flattened, flat_before_loop,
        "unrelated repaints must not re-flatten visible paragraphs"
    );

    let before_inst: Vec<u8> = bytemuck::cast_slice(&rt.instances).to_vec();
    let visible_layout = rt
        .tree
        .nodes
        .iter()
        .enumerate()
        .find_map(|(i, n)| {
            rt.paint
                .was_seen(i, false)
                .then(|| n.text_layout().and_then(crate::text::TextLayout::single).cloned())
                .flatten()
        })
        .expect("at least one visible single-layout text node");

    // Active soft trim_unused() touches visible seen layouts before trimming, keeping them warm
    // across >= 600 PaintKeep/TextQuads-reused frames while evicting cold off-screen entries.
    rt.core_mut().trim_unused();
    let glyph_after = rt.text.glyph_cache.len();
    assert!(
        glyph_after > 0,
        "visible GlyphCache entries must survive active trim_unused after >= 600 PaintKeep frames"
    );
    assert!(
        glyph_after < glyph_before,
        "cold off-screen GlyphCache entries must evict on trim_unused after >= 600 frames: before={glyph_before}, after={glyph_after}"
    );
    assert!(rt.text.glyph_cache.bytes() < glyph_bytes_before);

    // Replaying the visible layout directly hits GlyphCache with zero Parley re-flattening.
    let flat_after_trim = rt.text.glyph_cache.flattened;
    let mut replay_out = Vec::new();
    rt.text.set_glyph_inks(Color::WHITE, &[]);
    rt.text.glyphs_in_band_cached(
        &visible_layout,
        [0.0, 0.0],
        1.0,
        false,
        f32::NEG_INFINITY..f32::INFINITY,
        &mut replay_out,
    );
    assert_eq!(
        rt.text.glyph_cache.flattened, flat_after_trim,
        "visible layout must stay warm in GlyphCache across active trim_unused()"
    );

    // Next frame renders bit-for-bit identical instances with zero PaintKeep mismatches.
    rt.set_paint_keep_copies(false);
    rt.frame(1.0 / 60.0);
    let after_inst: Vec<u8> = bytemuck::cast_slice(&rt.instances).to_vec();
    assert_eq!(after_inst, before_inst, "visible frame renders identically after trim_unused()");
}
