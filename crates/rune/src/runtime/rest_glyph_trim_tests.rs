#[allow(unused_imports)]
use rune_runtime_paint::paint_ext::*;
#[allow(unused_imports)]
use crate::runtime::paint::PaintSlotExt as _;
use crate::{Color, Cx, El, Env, Runtime, ScrollSpec, TextStyle, col, el, text};

#[test]
fn runtime_trim_unused_preserves_visible_inline_masks_after_180_paint_keep_frames() {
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

    for _ in 0..16 {
        rt.wheel(160.0, 100.0, -8.0);
        rt.frame(1.0 / 60.0);
    }
    for _ in 0..40 {
        if !rt.frame(1.0 / 60.0) {
            break;
        }
    }

    rt.set_paint_keep_copies(true);
    for _ in 0..185 {
        rt.update(|s, tx| {
            s.badge = !s.badge;
            tx.instant();
        });
        rt.frame(1.0 / 60.0);
    }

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
    assert!(visible_layout.has_inline_mask_stamp());
    let placed_before = visible_layout.placed_inline_mask_count();
    assert!(placed_before > 0);

    rt.core_mut().trim_unused();
    assert_eq!(
        visible_layout.placed_inline_mask_count(),
        placed_before,
        "visible BrokenParagraph inline masks must stay warm across active trim_unused()"
    );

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
    assert!(!replay_out.is_empty());

    rt.set_paint_keep_copies(false);
    rt.frame(1.0 / 60.0);
    let after_inst: Vec<u8> = bytemuck::cast_slice(&rt.instances).to_vec();
    assert_eq!(after_inst, before_inst, "visible frame renders identically after trim_unused()");
}

/// Evicting an overflow atlas page (`page 1`) on `ColdTrim` invalidates ONLY `TextQuads` entries
/// sampling `page 1`, keeping `page 0` chrome `TextQuads` warm without re-emission.
#[test]
fn text_quads_per_page_validation_keeps_page0_warm_across_page1_reclaim() {
    static BIG_ICON: crate::text::Icon = crate::text::Icon {
        name: "test-overflow-rect",
        view: 24.0,
        body: r#"<rect x="2" y="2" width="20" height="20" fill="currentColor"/>"#,
    };

    fn view(_: &(), _: &mut Cx<()>) -> El {
        col()
            .key("root")
            .size(320.0, 120.0)
            .child(
                text("Chrome header on page zero")
                    .key("chrome")
                    .font(TextStyle::new(14.0, 500.0))
                    .color(Color::WHITE),
            )
            .child(
                text("Secondary caption on page zero")
                    .key("caption")
                    .font(TextStyle::new(12.0, 400.0))
                    .color(Color::WHITE),
            )
    }

    let mut rt = Runtime::new((), view, (320.0, 120.0), Env::new(true, 1.0));
    rt.frame(0.0);

    // Warm TextQuads on page 0.
    rt.paint.keep.or_insert().off_once = true;
    rt.frame(1.0 / 60.0);
    let hits_before = rt.paint.quads_copied();
    assert!(hits_before >= 2, "expected page-0 TextQuads hits, got {hits_before}");

    // Open an overflow page (`page 1`) via large icons at distinct sizes, then drain dirty rects.
    assert!(rt.text.icon_quad(&BIG_ICON, 1030, [0.0, 0.0]).is_some());
    assert!(rt.text.icon_quad(&BIG_ICON, 1031, [0.0, 0.0]).is_some());
    assert!(rt.text.atlas.page_count() >= 2, "expected overflow page 1");
    for p in 0..rt.text.atlas.page_count() {
        let _ = rt.text.atlas.take_dirty_rect(p);
    }

    // Two frames touching only page 0 leave overflow page 1 `Use::Idle`.
    for _ in 0..2 {
        rt.paint.keep.or_insert().off_once = true;
        rt.frame(1.0 / 60.0);
    }
    let hits_before_trim = rt.paint.quads_copied();

    // ColdTrim evicts and pops idle overflow page 1 without invalidating page 0 TextQuads.
    rt.core_mut().trim_after_view_close();
    assert_eq!(
        rt.text.atlas.page_count(),
        1,
        "ColdTrim must evict and pop trailing Use::Idle overflow page 1"
    );

    rt.paint.keep.or_insert().off_once = true;
    rt.frame(1.0 / 60.0);
    assert!(
        rt.paint.quads_copied() >= hits_before_trim + 2,
        "page-0 chrome TextQuads must stay warm after page-1 eviction: before={hits_before_trim}, after={}",
        rt.paint.quads_copied()
    );
    assert_eq!(rt.paint_keep_mismatches(), 0);
}

/// When `Atlas::reclaim_idle_pages` evicts or pops an idle page during `rest()` or
/// `trim_after_view_close()`, `RuntimeCore` invalidates `PaintKeep`, `cycles.paint`,
/// `IdlePaintStamp`, and `commit.dirty` so the next `LoopOnly` frame never reuses stale glyph UVs.
#[test]
fn reclaim_idle_pages_invalidates_paint_keep_cycles_and_idle_stamp_for_loop_only_frames() {
    static BIG_ICON: crate::text::Icon = crate::text::Icon {
        name: "test-reclaim-invalidate-icon",
        view: 24.0,
        body: r#"<rect x="2" y="2" width="20" height="20" fill="currentColor"/>"#,
    };

    fn view(_: &(), _: &mut Cx<()>) -> El {
        col()
            .key("root")
            .size(320.0, 120.0)
            .child(
                text("Live header across reclaim")
                    .key("hdr")
                    .font(TextStyle::new(14.0, 500.0))
                    .color(Color::WHITE),
            )
    }

    let drain_atlas = |rt: &mut Runtime<()>| {
        for p in 0..rt.text.atlas.page_count() {
            let _ = rt.text.atlas.take_dirty_rect(p);
        }
        let _ = rt.text.atlas.take_fills();
    };

    let mut rt = Runtime::new((), view, (320.0, 120.0), Env::new(true, 1.0));
    rt.frame(0.0);
    drain_atlas(&mut rt);
    rt.invalidate();
    rt.frame(1.0 / 60.0);
    assert!(rt.core().paint.fast.or_init().idle_stamp.is_some(), "idle_stamp arms on steady frame");

    // 1. ColdTrim and active `trim_unused` with no reclaimable idle page leave `cycles.paint`,
    // `idle_stamp`, and `commit.dirty` untouched so quiet follow-up frames skip rebuilding.
    let paint_cycle_before_noop = rt.paint_count();
    let skips_before_noop = rt.core().paint.fast.or_init().idle_build_skips;
    rt.core_mut().trim_after_view_close();
    assert_eq!(rt.paint_count(), paint_cycle_before_noop);
    assert!(rt.core().paint.fast.or_init().idle_stamp.is_some(), "no-op ColdTrim must preserve IdlePaintStamp");
    assert!(!rt.core().commit.dirty);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.paint_count(), paint_cycle_before_noop);
    assert_eq!(rt.core().paint.fast.or_init().idle_build_skips, skips_before_noop + 1);
    rt.core_mut().trim_unused();
    assert!(rt.core().paint.fast.or_init().idle_stamp.is_some(), "active trim_unused must preserve IdlePaintStamp");
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.paint_count(), paint_cycle_before_noop);
    assert_eq!(rt.core().paint.fast.or_init().idle_build_skips, skips_before_noop + 2);

    // 2. Open an overflow page (`page 1`), drain dirty rects, let 2 builds mark page 1 `Use::Idle`.
    assert!(rt.text.icon_quad(&BIG_ICON, 1030, [0.0, 0.0]).is_some());
    assert!(rt.text.icon_quad(&BIG_ICON, 1031, [0.0, 0.0]).is_some());
    assert!(rt.text.atlas.page_count() >= 2);
    drain_atlas(&mut rt);
    for _ in 0..2 {
        rt.invalidate();
        rt.frame(1.0 / 60.0);
    }
    assert!(rt.core().paint.fast.or_init().idle_stamp.is_some());
    assert!(!rt.core().commit.dirty);

    // ColdTrim evicts & pops page 1 -> invalidates PaintKeep, cycles.paint, idle_stamp, and dirty.
    let paint_cycle_before = rt.paint_count();
    let skips_before = rt.core().paint.fast.or_init().idle_build_skips;
    rt.core_mut().trim_after_view_close();
    assert_eq!(rt.text.atlas.page_count(), 1);
    assert_ne!(rt.paint_count(), paint_cycle_before, "reclaim must bump cycles.paint");
    assert!(rt.core().paint.keep.or_init().off_once && !rt.core().paint.keep.or_init().has_key(), "reclaim must invalidate PaintKeep");
    assert!(rt.core().paint.fast.or_init().idle_stamp.is_none(), "reclaim must invalidate IdlePaintStamp");
    assert!(rt.core().commit.dirty, "reclaim must mark runtime dirty so LoopOnly rebuilds UVs");

    // Next frame must rebuild instead of taking the idle skip path.
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.core().paint.fast.or_init().idle_build_skips, skips_before);
    assert_eq!(rt.paint_keep_mismatches(), 0);

    // 3. Repeat for `RuntimeCore::rest()` reclaiming an idle overflow page.
    assert!(rt.text.icon_quad(&BIG_ICON, 1032, [0.0, 0.0]).is_some());
    assert!(rt.text.icon_quad(&BIG_ICON, 1033, [0.0, 0.0]).is_some());
    assert!(rt.text.atlas.page_count() >= 2);
    drain_atlas(&mut rt);
    for _ in 0..2 {
        rt.invalidate();
        rt.frame(1.0 / 60.0);
    }
    assert!(rt.core().paint.fast.or_init().idle_stamp.is_some());
    assert!(!rt.core().commit.dirty);

    let paint_cycle_before_rest = rt.paint_count();
    let skips_before_rest = rt.core().paint.fast.or_init().idle_build_skips;
    rt.core_mut().rest();
    assert_eq!(rt.text.atlas.page_count(), 1);
    assert_ne!(rt.paint_count(), paint_cycle_before_rest, "rest reclaim must bump cycles.paint");
    assert!(rt.core().paint.keep.or_init().off_once && !rt.core().paint.keep.or_init().has_key());
    assert!(rt.core().paint.fast.or_init().idle_stamp.is_none());
    assert!(rt.core().commit.dirty);

    rt.frame(1.0 / 60.0);
    assert_eq!(rt.core().paint.fast.or_init().idle_build_skips, skips_before_rest);
    assert_eq!(rt.paint_keep_mismatches(), 0);
    assert!(rt.core().paint.fast.or_init().idle_stamp.is_some());
    rt.core_mut().rest();
    assert!(rt.core().paint.fast.or_init().idle_stamp.is_none(), "idle rest must clear IdlePaintStamp");
}
