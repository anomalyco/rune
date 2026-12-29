//! Stationary paint stability across fold disclosures:
//! 1. Detached `keep_on_screen` sticky-header fold collapse and reopen across fractional scales
//!    and refresh rates: glyph positions stay 0.00 px invariant through settle and trailing frames
//!    when the header rect never moves (#6619).
//! 2. Bottom-pinned fractional fold (`56 pt * 1.8125 = 101.5 px`) above a stationary following row
//!    inside a nested `growth + fold` subtree: glyph positions stay 0.00 px invariant on the commit
//!    frame (`dt = 0`) and every frame through open and close (#6620).
//! 3. Bottom-pinned vertical fold above a stationary `InlineImage` (flat and nested): horizontal
//!    and vertical destination rects stay 0.00 px invariant with zero horizontal resampling across
//!    every frame (#6620).

use rune::render::{Instance, KIND_GLYPH, KIND_IMAGE, Kind, SpatialNode, unpack_fade};
use rune::{Color, Cx, El, Env, FontSmoothing, GesturePhase, GrowthSpec, InlineImage, Pixels, Runtime, ScrollSpec, Spring, TextStyle, WheelEvent, col, el, row, text};

fn sticky_fold_view(open: &bool, _: &mut Cx<bool>) -> El {
    let header = row()
        .key("hdr")
        .w_full()
        .h(28.0)
        .center_y()
        .sticky_top(0.0)
        .child(text("Held"));
    let fold = col()
        .key("fold")
        .w_full()
        .fold_glide(Spring::new(0.20, 0.0))
        .child(header)
        .child(el().h(if *open { 1600.0 } else { 0.0 }));
    let rows = col()
        .w_full()
        .growth(GrowthSpec::default())
        .child(el().key("before").h(65.0))
        .child(fold)
        .child(el().key("after").h(1300.0));
    col().size(400.0, 820.0).pt(54.0).child(
        col()
            .key("v")
            .size(400.0, 658.0)
            .scroll(ScrollSpec::stick_bottom())
            .child(rows),
    )
}

fn live_rect<S: 'static>(r: &Runtime<S>, key: &str) -> [f32; 4] {
    r.elements()
        .into_iter()
        .find(|e| !e.exiting && e.key.as_deref() == Some(key))
        .unwrap_or_else(|| panic!("missing live element {key:?}"))
        .rect
}

fn resolve(nodes: &[SpatialNode], i: &Instance) -> ([f32; 4], [f32; 4]) {
    let Some(n) = (i.spatial_id() != 0).then(|| nodes.get(usize::from(i.spatial_id()))).flatten() else {
        return (i.rect, i.clip);
    };
    let [dx, dy] = n.offset;
    let r = [i.rect[0] + dx, i.rect[1] + dy, i.rect[2], i.rect[3]];
    let c = [(i.clip[0] + dx).max(n.clip[0]), (i.clip[1] + dy).max(n.clip[1]), (i.clip[2] + dx).min(n.clip[2]), (i.clip[3] + dy).min(n.clip[3])];
    (r, c)
}

fn glyph_tops<S: 'static>(r: &Runtime<S>) -> Vec<f32> {
    let nodes = r.spatial_nodes();
    r.instances.iter().filter(|i| i.kind() == Some(Kind::Glyph)).map(|i| resolve(nodes, i).0[1]).collect()
}

fn kind_rects<S: 'static>(r: &Runtime<S>, kind: f32) -> Vec<[f32; 4]> {
    let (nodes, want) = (r.spatial_nodes(), Kind::from_f32(kind));
    r.instances.iter().filter(|i| i.kind() == want).map(|i| resolve(nodes, i).0).collect()
}

#[test]
fn detached_keep_on_screen_sticky_header_glyphs_stay_invariant_through_settle_and_reopen() {
    let cases = [
        (1.0_f32, 300.37_f32, 60.0_f64),
        (1.25, 500.5, 60.0),
        (1.5, 300.37, 60.0),
        (1.5, 300.37, 120.0),
        (1.75, 300.37, 60.0),
        (1.8125, 300.0, 60.0),
        (2.0, 300.37, 60.0),
    ];
    for (scale, depth, hz) in cases {
        let dt = 1.0 / hz;
        let frames = if hz > 90.0 { 120 } else { 70 };
        let mut r = Runtime::new(true, sticky_fold_view, (400.0, 820.0), Env::new(true, scale));
        r.frame(0.0);
        for _ in 0..60 {
            r.frame(1.0 / 60.0);
        }
        r.update(move |_, tx| tx.scroll_to_instant("v", 0.0, depth));
        for _ in 0..20 {
            r.frame(1.0 / 60.0);
        }
        assert_eq!(r.scroll_at_bottom("v"), Some(false));
        let y0 = live_rect(&r, "hdr")[1];
        assert_eq!(y0, 54.0, "scale={scale} depth={depth} hz={hz}: header not stuck at 54 pt");
        let before = glyph_tops(&r);
        assert!(!before.is_empty());

        for action in ["close", "reopen"] {
            r.update(|open, tx| {
                *open = !*open;
                tx.keep_on_screen("hdr");
                tx.animated();
            });
            for f in 0..frames {
                r.frame(if f == 0 { 0.0 } else { dt });
                assert_eq!(
                    r.scroll_at_bottom("v"),
                    Some(false),
                    "scale={scale} depth={depth} hz={hz} {action} frame {f}: unexpectedly pinned to bottom"
                );
                assert_eq!(
                    live_rect(&r, "hdr")[1],
                    y0,
                    "scale={scale} depth={depth} hz={hz} {action} frame {f}: header y moved"
                );
                assert_eq!(
                    glyph_tops(&r),
                    before,
                    "scale={scale} depth={depth} hz={hz} {action} frame {f}: stationary sticky header glyphs shifted"
                );
            }
        }
    }
}

struct SuffixPage {
    open: bool,
    dh: f32,
    nested: bool,
    image: Option<Pixels>,
}

fn fold_col() -> El {
    col().w_full().fold_glide(Spring::new(0.2, 0.0))
}

fn suffix_view(s: &SuffixPage, _: &mut Cx<SuffixPage>) -> El {
    let changing = fold_col()
        .key("fold")
        .child(el().h(if s.open { 32.0 + s.dh } else { 32.0 }));
    let label = match &s.image {
        Some(px) => {
            text("Prefix = img").inline_image(9..12, InlineImage::new(px.clone(), 24.0, 13.25, 2.75))
        }
        None => row().w_full().h(28.0).center_y().child(text("Held")),
    };
    let suffix = col().w_full().key("suffix").h(96.0).child(label);
    let stack = || col().w_full().growth(GrowthSpec::default());
    let rows = stack().child(el().key("history").h(1600.0));
    let rows = if s.nested {
        rows.child(
            fold_col()
                .key("group")
                .child(stack().child(changing).child(suffix)),
        )
    } else {
        rows.child(changing).child(suffix)
    };
    col()
        .key("v")
        .size(400.0, 600.0)
        .scroll(ScrollSpec::stick_bottom())
        .child(rows)
}

fn make_checker_pixels() -> Pixels {
    let px = Pixels::new();
    let rgba: Vec<u8> = (0..384)
        .flat_map(|i| {
            if i % 2 == 0 {
                [255u8, 0, 0, 255]
            } else {
                [0, 255, 0, 255]
            }
        })
        .collect();
    px.set(24, 16, rgba);
    px
}

fn run_pinned_suffix_cycle(scale: f32, image: bool, nested: bool) {
    let px = image.then(make_checker_pixels);
    let mut r = Runtime::new(
        SuffixPage { open: false, dh: 56.0, nested, image: px },
        suffix_view,
        (400.0, 600.0),
        Env::new(true, scale),
    );
    r.frame(0.0);
    for _ in 0..60 {
        r.frame(1.0 / 60.0);
    }
    assert_eq!(r.scroll_pinned("v"), Some(true));
    let y0 = live_rect(&r, "suffix")[1];
    assert!(
        (y0 - 504.0).abs() < 1e-3,
        "scale={scale} image={image} nested={nested}: expected suffix y=504, got {y0}"
    );
    let kind = if image { KIND_IMAGE } else { KIND_GLYPH };
    let before = kind_rects(&r, kind);
    assert!(!before.is_empty(), "scale={scale} image={image} nested={nested}: expected painted instances");
    if image && (scale - 1.0).abs() < 1e-5 {
        assert_eq!(
            before[0][0],
            before[0][0].round(),
            "scale=1.0 nested={nested}: resting inline image x must be pixel-snapped: {:?}",
            before[0]
        );
    }
    r.frame(0.0);
    assert_eq!(kind_rects(&r, kind), before);

    for (phase, open) in [("open", true), ("close", false)] {
        r.update(move |s, tx| {
            s.open = open;
            tx.animated();
        });
        for f in 0..=100 {
            r.frame(if f == 0 { 0.0 } else { 1.0 / 120.0 });
            assert_eq!(
                r.scroll_pinned("v"),
                Some(true),
                "scale={scale} image={image} nested={nested} {phase} frame {f}: lost bottom pin"
            );
            let y = live_rect(&r, "suffix")[1];
            assert!(
                (y - y0).abs() <= 1e-3,
                "scale={scale} image={image} nested={nested} {phase} frame {f}: suffix moved {y0} -> {y}"
            );
            assert_eq!(
                kind_rects(&r, kind),
                before,
                "scale={scale} image={image} nested={nested} {phase} frame {f}: stationary suffix paint shifted"
            );
        }
    }
}

#[test]
fn bottom_pinned_nested_growth_fold_text_stays_invariant_at_fractional_scales() {
    for scale in [1.0_f32, 1.25, 1.5, 1.8125] {
        for nested in [false, true] {
            run_pinned_suffix_cycle(scale, false, nested);
        }
    }
}

#[test]
fn bottom_pinned_vertical_fold_inline_image_keeps_horizontal_and_vertical_snap() {
    for scale in [1.0_f32, 1.25, 1.8125] {
        for nested in [false, true] {
            run_pinned_suffix_cycle(scale, true, nested);
        }
    }
}

#[test]
fn horizontal_scroll_inline_image_glides_subpixel_on_x_and_keeps_y_snapped() {
    fn hscroll_view(px: &Pixels, _: &mut Cx<Pixels>) -> El {
        col().key("strip").size(300.0, 80.0).scroll_x().child(
            row()
                .w(900.0)
                .h(80.0)
                .pl(80.0)
                .center_y()
                .child(
                    text("Prefix = img")
                        .inline_image(9..12, InlineImage::new(px.clone(), 24.0, 13.25, 2.75)),
                ),
        )
    }

    let mut r = Runtime::new(
        make_checker_pixels(),
        hscroll_view,
        (300.0, 80.0),
        Env::new(true, 1.0),
    );
    r.set_font_smoothing(FontSmoothing::WindfoilChromium);
    r.frame(0.0);
    for _ in 0..30 {
        r.frame(1.0 / 60.0);
    }
    let before = kind_rects(&r, KIND_IMAGE);
    assert_eq!(before.len(), 1, "expected one inline image");
    let img0 = before[0];
    assert_eq!(img0[0], img0[0].round(), "resting x must be integer-snapped: {img0:?}");
    assert_eq!(img0[1], img0[1].round(), "resting y must be integer-snapped: {img0:?}");
    assert_eq!((img0[2], img0[3]), (24.0, 16.0), "native size preserved at rest: {img0:?}");

    r.update(|_, tx| tx.scroll_to("strip", 60.0, 0.0));
    let mut saw_fractional_x = false;
    let mut prev_x = img0[0];
    for f in 0..180 {
        r.frame(if f == 0 { 0.0 } else { 1.0 / 120.0 });
        let cur = kind_rects(&r, KIND_IMAGE);
        assert_eq!(cur.len(), 1, "frame {f}: expected inline image");
        let img = cur[0];
        assert_eq!(img[1], img0[1], "frame {f}: y shifted during horizontal scroll: {img:?}");
        assert_eq!((img[2], img[3]), (24.0, 16.0), "frame {f}: size changed during horizontal scroll: {img:?}");
        assert!(
            img[0] <= prev_x + 1e-3,
            "frame {f}: horizontal scroll jumped backward ({prev_x} -> {})",
            img[0]
        );
        if (img[0] - img[0].round()).abs() > 1e-3 {
            saw_fractional_x = true;
        }
        prev_x = img[0];
    }
    assert!(
        saw_fractional_x,
        "expected inline image to glide through fractional horizontal positions while scrolling"
    );
    let after = kind_rects(&r, KIND_IMAGE)[0];
    assert_eq!(after[0], after[0].round(), "settled x must land on integer grid: {after:?}");
    assert!(
        (after[0] - (img0[0] - 60.0)).abs() <= 1e-3,
        "settled x mismatch: expected {}, got {}",
        img0[0] - 60.0,
        after[0]
    );
}

#[test]
fn bottom_pinned_reversing_fold_and_empty_body_keep_zero_subpixel_drift() {
    let cases = [
        (1.8125_f32, false, 56.0_f32, false),
        (1.8125, false, 83.0, false),
        (1.8125, true, 83.0, false),
        (1.8125, false, 83.0, true),
        (1.8125, true, 83.0, true),
        (1.8, false, 56.0, true),
        (2.0, true, 164.0, true),
    ];
    for (scale, nested, dh, image) in cases {
        let px = image.then(make_checker_pixels);
        let mut r = Runtime::new(
            SuffixPage { open: false, dh, nested, image: px },
            suffix_view,
            (400.0, 600.0),
            Env::new(true, scale),
        );
        r.frame(0.0);
        for _ in 0..60 {
            r.frame(1.0 / 60.0);
        }
        assert_eq!(r.scroll_pinned("v"), Some(true));
        let kind = if image { KIND_IMAGE } else { KIND_GLYPH };
        let base = kind_rects(&r, kind);
        assert!(!base.is_empty(), "scale={scale} nested={nested} dh={dh} image={image}: missing instances");

        for f in 0..190 {
            let toggle = matches!(f, 0 | 12 | 24 | 108);
            if toggle {
                r.update(|s, tx| {
                    s.open = !s.open;
                    tx.animated();
                });
            }
            r.frame(if toggle { 0.0 } else { 1.0 / 120.0 });
            assert_eq!(
                r.scroll_pinned("v"),
                Some(true),
                "scale={scale} nested={nested} dh={dh} image={image} frame {f}: lost bottom pin"
            );
            assert_eq!(
                kind_rects(&r, kind),
                base,
                "scale={scale} nested={nested} dh={dh} image={image} frame {f}: stationary suffix drifted"
            );
        }
    }

    // Empty 46 pt fold body at 1.8125x paired against an unopened control runtime.
    #[derive(Clone, Copy)]
    struct EmptyFoldState {
        open: bool,
        hs: f32,
    }
    fn line_el(label: &str) -> El {
        row()
            .h(28.0)
            .center_y()
            .child(text(label.to_owned()).font(TextStyle::new(13.0, 440.0).lh(16.0)))
    }
    fn empty_fold_view(s: &EmptyFoldState, _: &mut Cx<EmptyFoldState>) -> El {
        let change = col()
            .w_full()
            .child(line_el("Above"))
            .children(s.open.then(|| col().key("detail").h(s.hs)));
        let rows = col()
            .key("rows")
            .w_full()
            .growth(GrowthSpec {
                spring: Spring::new(0.32, 0.0),
                ..GrowthSpec::default()
            })
            .instant_entrances()
            .child(el().h(1600.0))
            .child(
                col()
                    .w_full()
                    .child(change)
                    .fold_glide(Spring::new(0.20, 0.0))
                    .fold_feather(0.0)
                    .key("change"),
            )
            .child(col().w_full().child(line_el("Held").key("title")).key("held"))
            .child(el().h(68.0));
        col()
            .key("v")
            .size(400.0, 600.0)
            .scroll(ScrollSpec::stick_bottom())
            .child(rows)
    }

    let scale = 1.8125_f32;
    let make = || {
        let mut rt = Runtime::new(
            EmptyFoldState { open: false, hs: 46.0 },
            empty_fold_view,
            (400.0, 600.0),
            Env::new(true, scale),
        );
        rt.frame(0.0);
        for _ in 0..100 {
            rt.frame(1.0 / 60.0);
        }
        rt
    };
    let mut active = make();
    let mut control = make();
    let y_px = live_rect(&active, "title")[1] * scale;
    let title_glyphs = |rt: &Runtime<EmptyFoldState>| -> Vec<([f32; 4], [f32; 4])> {
        let nodes = rt.spatial_nodes();
        rt.instances.iter().filter(|i| i.kind() == Some(Kind::Glyph))
            .map(|i| resolve(nodes, i))
            .filter(|(r, _)| (y_px..y_px + 28.0 * scale).contains(&(r[1] + r[3] * 0.5)))
            .collect()
    };
    let orig = title_glyphs(&active);
    assert_eq!(orig.len(), 4);
    assert_eq!(title_glyphs(&control), orig);

    active.update(|s, tx| {
        s.open = true;
        tx.animated();
    });
    for f in 0..75 {
        let dt = if f == 0 { 0.0 } else { 1.0 / 120.0 };
        control.frame(dt);
        active.frame(dt);
        assert_eq!(active.scroll_pinned("v"), Some(true));
        assert_eq!(
            title_glyphs(&active),
            title_glyphs(&control),
            "empty 46 pt fold frame {f}: stationary title glyphs drifted vs control"
        );
    }
}

#[test]
fn shared_edge_fold_clip_never_bleeds_into_next_row() {
    const FOLD_INK: Color = Color { r: 1.0, g: 0.0, b: 0.0, a: 1.0 };
    const HELD_INK: Color = Color { r: 0.0, g: 0.0, b: 1.0, a: 1.0 };

    #[derive(Clone, Copy)]
    struct ClipFoldState {
        open: bool,
        hs: f32,
    }
    fn line_el(label: &str, color: Color) -> El {
        row()
            .h(28.0)
            .center_y()
            .child(text(label.to_owned()).font(TextStyle::new(13.0, 440.0).lh(16.0)).color(color))
    }
    fn clip_fold_view(s: &ClipFoldState, _: &mut Cx<ClipFoldState>) -> El {
        let change = col()
            .w_full()
            .child(line_el("Above", FOLD_INK))
            .children(s.open.then(|| {
                col()
                    .key("detail")
                    .h(s.hs)
                    .child(el().h(s.hs - 28.0))
                    .child(line_el("edit abcdefghijklmnopqrstuv", FOLD_INK).key("tool"))
            }));
        let rows = col()
            .key("rows")
            .w_full()
            .growth(GrowthSpec {
                spring: Spring::new(0.32, 0.0),
                ..GrowthSpec::default()
            })
            .instant_entrances()
            .child(el().h(1600.0))
            .child(
                col()
                    .w_full()
                    .child(change)
                    .fold_glide(Spring::new(0.20, 0.0))
                    .fold_feather(0.0)
                    .key("change"),
            )
            .child(col().w_full().child(line_el("Held", HELD_INK).key("title")).key("held"))
            .child(el().h(68.0));
        col()
            .key("v")
            .size(400.0, 600.0)
            .scroll(ScrollSpec::stick_bottom())
            .child(rows)
    }

    let is_fold_glyph = |i: &rune::render::Instance| {
        i.kind() == Some(Kind::Glyph) && i.fill[0] > 0.5 && i.fill[2] < 0.1
    };
    let is_held_glyph = |i: &rune::render::Instance| {
        i.kind() == Some(Kind::Glyph) && i.fill[2] > 0.5 && i.fill[0] < 0.1
    };

    for (scale, hs, hz) in [(1.0_f32, 64.0_f32, 60.0_f64), (1.8125, 83.0, 120.0)] {
        let mut r = Runtime::new(
            ClipFoldState { open: false, hs },
            clip_fold_view,
            (400.0, 600.0),
            Env::new(true, scale),
        );
        r.frame(0.0);
        for _ in 0..100 {
            r.frame(1.0 / 60.0);
        }
        assert_eq!(r.scroll_pinned("v"), Some(true));
        let held_y_pt = live_rect(&r, "held")[1];
        let next_top_px = (held_y_pt * scale + 0.5).floor();
        let held_glyphs = |rt: &Runtime<ClipFoldState>| -> Vec<[f32; 4]> {
            let nodes = rt.spatial_nodes();
            rt.instances.iter().filter(|i| is_held_glyph(i)).map(|i| resolve(nodes, i).0).collect()
        };
        let orig_held = held_glyphs(&r);
        assert_eq!(orig_held.len(), 4);

        r.update(|s, tx| {
            s.open = true;
            tx.animated();
        });
        let full_h = 28.0 + hs;
        let mut saw_clipped_detail_glyph = false;
        let mut saw_fractional_change_top = false;
        for f in 0..75 {
            r.frame(if f == 0 { 0.0 } else { 1.0 / hz });
            assert_eq!(r.scroll_pinned("v"), Some(true));
            assert_eq!(
                held_glyphs(&r),
                orig_held,
                "scale={scale} frame {f}: stationary next-row glyphs drifted"
            );
            let change_r = live_rect(&r, "change");
            let actively_clipping = change_r[3] < full_h - 1e-3;
            if (change_r[1] * scale - (change_r[1] * scale).round()).abs() > 1e-3 {
                saw_fractional_change_top = true;
            }
            let nodes = r.spatial_nodes();
            for inst in r.instances.iter().filter(|i| is_fold_glyph(i)) {
                let (rect, clip) = resolve(nodes, inst);
                let painted_bottom = (rect[1] + rect[3]).min(clip[3]);
                assert!(
                    painted_bottom <= next_top_px,
                    "scale={scale} frame {f}: fold glyph painted bottom {painted_bottom} bled past next row top {next_top_px} (change={change_r:?})"
                );
                if actively_clipping && clip[3] < 1e5 {
                    assert!(
                        clip[3] <= next_top_px,
                        "scale={scale} frame {f}: active fold glyph clip bottom {} bled past next row top {next_top_px} (change={change_r:?})",
                        clip[3]
                    );
                    if rect[1] + rect[3] > next_top_px {
                        saw_clipped_detail_glyph = true;
                    }
                }
            }
        }
        assert!(
            saw_clipped_detail_glyph,
            "scale={scale}: expected moving fold body glyphs crossing shared edge to be clipped at <= {next_top_px}"
        );
        assert!(saw_fractional_change_top, "scale={scale}: expected fractional intermediate fold top");
    }
}

#[test]
fn rounded_and_feathered_folds_preserve_interior_without_bleeding_shared_edge() {
    const FOLD_INK: Color = Color { r: 1.0, g: 0.0, b: 0.0, a: 1.0 };
    const HELD_INK: Color = Color { r: 0.0, g: 0.0, b: 1.0, a: 1.0 };
    const FOLD_BG: Color = Color { r: 0.0, g: 1.0, b: 0.0, a: 1.0 };

    #[derive(Clone, Copy)]
    struct StyledFoldState {
        open: bool,
        hs: f32,
        feather: f32,
        round_r: f32,
    }
    fn line_el(label: &str, color: Color) -> El {
        row()
            .h(28.0)
            .center_y()
            .child(text(label.to_owned()).font(TextStyle::new(13.0, 440.0).lh(16.0)).color(color))
    }
    fn view(s: &StyledFoldState, _: &mut Cx<StyledFoldState>) -> El {
        let change = col()
            .w_full()
            .child(line_el("Above", FOLD_INK))
            .children(s.open.then(|| {
                col()
                    .key("detail")
                    .h(s.hs)
                    .child(el().h(s.hs - 28.0))
                    .child(line_el("edit abcdefghijklmnopqrstuv", FOLD_INK).key("tool"))
            }));
        let mut fold = col()
            .w_full()
            .fill(FOLD_BG)
            .child(change)
            .fold_glide(Spring::new(0.20, 0.0))
            .fold_feather(s.feather)
            .key("change");
        if s.round_r > 0.0 {
            fold = fold.clip_rounded(s.round_r);
        }
        let rows = col()
            .key("rows")
            .w_full()
            .growth(GrowthSpec {
                spring: Spring::new(0.32, 0.0),
                ..GrowthSpec::default()
            })
            .instant_entrances()
            .child(el().h(1600.0))
            .child(fold)
            .child(col().w_full().child(line_el("Held", HELD_INK).key("title")).key("held"))
            .child(el().h(68.0));
        col()
            .key("v")
            .size(400.0, 600.0)
            .scroll(ScrollSpec::stick_bottom())
            .child(rows)
    }

    let is_fold_glyph = |i: &rune::render::Instance| {
        i.kind() == Some(Kind::Glyph) && i.fill[0] > 0.5 && i.fill[2] < 0.1
    };
    let is_held_glyph = |i: &rune::render::Instance| {
        i.kind() == Some(Kind::Glyph) && i.fill[2] > 0.5 && i.fill[0] < 0.1
    };
    let is_fold_bg = |i: &rune::render::Instance| {
        i.kind() == Some(Kind::Rect) && i.fill[1] > 0.5 && i.fill[0] < 0.1 && i.fill[2] < 0.1
    };

    for (scale, hs, hz, feather, round_r) in [
        (1.0_f32, 64.0_f32, 60.0_f64, 16.0_f32, 0.0_f32),
        (1.8125, 83.0, 120.0, 16.0, 0.0),
        (1.0, 64.0, 60.0, 0.0, 8.0),
        (1.8125, 83.0, 120.0, 0.0, 8.0),
        (1.0, 64.0, 60.0, 16.0, 8.0),
    ] {
        let mut r = Runtime::new(
            StyledFoldState { open: false, hs, feather, round_r },
            view,
            (400.0, 600.0),
            Env::new(true, scale),
        );
        r.frame(0.0);
        for _ in 0..100 {
            r.frame(1.0 / 60.0);
        }
        let next_top_px = (live_rect(&r, "held")[1] * scale + 0.5).floor();
        let held_glyphs = |rt: &Runtime<StyledFoldState>| -> Vec<[f32; 4]> {
            let nodes = rt.spatial_nodes();
            rt.instances.iter().filter(|i| is_held_glyph(i)).map(|i| resolve(nodes, i).0).collect()
        };
        let orig_held = held_glyphs(&r);
        assert_eq!(orig_held.len(), 4);

        let mut saw_feather = false;
        let mut saw_interior_above = false;
        for (phase, open) in [("open", true), ("close", false)] {
            r.update(move |s, tx| {
                s.open = open;
                tx.animated();
            });
            let target_h = if open { 28.0 + hs } else { 28.0 };
            for f in 0..75 {
                r.frame(if f == 0 { 0.0 } else { 1.0 / hz });
                assert_eq!(r.scroll_pinned("v"), Some(true));
                assert_eq!(
                    held_glyphs(&r),
                    orig_held,
                    "scale={scale} feather={feather} round_r={round_r} {phase} frame {f}: next-row glyphs drifted"
                );
                let change_r = live_rect(&r, "change");
                let actively_clipping = (change_r[3] - target_h).abs() > 1e-3;
                let nodes = r.spatial_nodes();
                let bg = resolve(nodes, r.instances.iter().find(|i| is_fold_bg(i)).expect("expected fold background rect")).0;
                assert!(
                    bg[1] + bg[3] <= next_top_px + 1e-4,
                    "scale={scale} feather={feather} round_r={round_r} {phase} frame {f}: fold bg bottom {} exceeded {next_top_px}",
                    bg[1] + bg[3]
                );
                assert!(
                    bg[3] >= change_r[3] * scale - 1.5,
                    "scale={scale} feather={feather} round_r={round_r} {phase} frame {f}: fold bg height {} over-clipped vs {}",
                    bg[3],
                    change_r[3] * scale
                );
                let has_bottom_fade = |i: &Instance| {
                    unpack_fade(i.fade).0[3] > 0.0
                        || (i.spatial_id() != 0 && nodes.get(usize::from(i.spatial_id())).is_some_and(|n| unpack_fade(n.fade).0[3] > 0.0))
                };
                let mut layer_clips: Vec<f32> = Vec::new();
                for inst in &r.instances {
                    let (rect, clip) = resolve(nodes, inst);
                    if inst.kind() == Some(Kind::Layer) {
                        layer_clips.push(clip[3]);
                        if feather > 0.0 && has_bottom_fade(inst) {
                            saw_feather = true;
                        }
                        if (actively_clipping || round_r > 0.0) && clip[3] < 1e5 && clip[1] < next_top_px {
                            assert!(
                                clip[3] <= next_top_px,
                                "scale={scale} feather={feather} round_r={round_r} {phase} frame {f}: layer clip {} > {next_top_px}",
                                clip[3]
                            );
                        }
                        continue;
                    }
                    if inst.kind() == Some(Kind::LayerEnd) {
                        layer_clips.pop();
                        continue;
                    }
                    if !is_fold_glyph(inst) {
                        continue;
                    }
                    let eff_clip_b = layer_clips.iter().copied().fold(clip[3], f32::min);
                    let painted_bottom = (rect[1] + rect[3]).min(eff_clip_b);
                    assert!(
                        painted_bottom <= next_top_px,
                        "scale={scale} feather={feather} round_r={round_r} {phase} frame {f}: fold glyph painted bottom {painted_bottom} > {next_top_px}"
                    );
                    if actively_clipping && eff_clip_b < 1e5 {
                        assert!(
                            eff_clip_b <= next_top_px,
                            "scale={scale} feather={feather} round_r={round_r} {phase} frame {f}: active fold glyph clip {eff_clip_b} > {next_top_px}"
                        );
                    }
                    if rect[1] + rect[3] < change_r[1] * scale + 28.0 * scale + 2.0 {
                        // Top header line ("Above") sits well above the bottom feather/corner and stays unclipped.
                        assert!(rect[1] + rect[3] <= eff_clip_b);
                        saw_interior_above = true;
                    }
                    if feather > 0.0 && has_bottom_fade(inst) {
                        saw_feather = true;
                    }
                }
            }
        }
        assert!(saw_interior_above, "scale={scale} feather={feather} round_r={round_r}: missing interior fold text");
        if feather > 0.0 {
            assert!(saw_feather, "scale={scale}: expected active bottom feather during fold close");
        }
    }
}

#[test]
fn detached_scrollport_fling_momentum_stays_identical_under_offscreen_growth() {
    fn view(tail_h: &f32, _: &mut Cx<f32>) -> El {
        let label = row().key("label").h(28.0).center_y().child(text("Held"));
        let rows = col()
            .w_full()
            .growth(GrowthSpec::default())
            .child(el().key("above").h(1600.0))
            .child(label)
            .child(el().key("gap").h(420.0))
            .child(el().key("tail").h(*tail_h).streaming(true));
        col()
            .key("v")
            .size(400.0, 600.0)
            .scroll(ScrollSpec::stick_bottom())
            .child(rows)
    }

    let make = |scale: f32| {
        let mut r = Runtime::new(20.0_f32, view, (400.0, 600.0), Env::new(true, scale));
        r.set_font_smoothing(FontSmoothing::WindfoilChromium);
        r.set_trackpad_momentum(true);
        r.frame(0.0);
        for _ in 0..75 {
            r.frame(1.0 / 60.0);
        }
        r
    };

    for scale in [1.75_f32, 1.8125] {
        let (mut a, mut b) = (make(scale), make(scale));
        // Phased trackpad flick upward to detach and engage ScrollMode::Momentum coasting.
        for r in [&mut a, &mut b] {
            r.wheel_event(
                WheelEvent::new(0.0, 40.0)
                    .precise(true)
                    .phase(GesturePhase::Began)
                    .at(165.0, 300.0),
            );
            r.frame(1.0 / 60.0);
        }
        for _ in 0..3 {
            for r in [&mut a, &mut b] {
                r.wheel_event(
                    WheelEvent::new(0.0, 6.0)
                        .precise(true)
                        .phase(GesturePhase::Moved)
                        .at(165.0, 300.0),
                );
                r.frame(1.0 / 60.0);
            }
        }
        for r in [&mut a, &mut b] {
            r.wheel_event(
                WheelEvent::new(0.0, 0.0)
                    .precise(true)
                    .phase(GesturePhase::Ended)
                    .at(165.0, 300.0),
            );
        }
        let label_y_at_lift = live_rect(&a, "label")[1];
        let mut saw_fractional_coast = false;
        for n in 0..220 {
            if n % 7 == 2 && n < 120 {
                b.update(|h, tx| {
                    *h += 34.0;
                    tx.animated();
                });
                a.frame(0.0);
                b.frame(0.0);
            }
            for r in [&mut a, &mut b] {
                r.frame(1.0 / 120.0);
                assert_eq!(r.scroll_pinned("v"), Some(false), "scale={scale} frame {n}: expected detached");
                assert!(
                    live_rect(r, "tail")[1] >= 600.0,
                    "scale={scale} frame {n}: offscreen tail unexpectedly entered viewport"
                );
            }
            let (ga, gb) = (kind_rects(&a, KIND_GLYPH), kind_rects(&b, KIND_GLYPH));
            assert!(!ga.is_empty(), "scale={scale} frame {n}: expected visible label glyphs during fling");
            assert_eq!(
                ga, gb,
                "scale={scale} frame {n}: offscreen streaming growth perturbed detached fling/momentum glyphs"
            );
            if (ga[0][1] - ga[0][1].round()).abs() > 1e-3 {
                saw_fractional_coast = true;
            }
        }
        let label_y_after = live_rect(&a, "label")[1];
        assert!(
            label_y_after > label_y_at_lift + 40.0,
            "scale={scale}: expected momentum fling to coast label ({label_y_at_lift} -> {label_y_after})"
        );
        assert!(
            saw_fractional_coast,
            "scale={scale}: expected smooth subpixel momentum coasting"
        );
    }
}

#[test]
fn detached_scrollport_offscreen_streaming_growth_keeps_above_label_identical() {
    fn view(tail_h: &f32, _: &mut Cx<f32>) -> El {
        let label = row().key("label").h(28.0).center_y().child(text("Held"));
        let rows = col()
            .w_full()
            .growth(GrowthSpec::default())
            .child(el().key("above").h(1600.0))
            .child(label)
            .child(el().key("gap").h(210.0))
            .child(el().key("tail").h(*tail_h).streaming(true));
        col()
            .key("v")
            .size(400.0, 600.0)
            .scroll(ScrollSpec::stick_bottom())
            .child(rows)
    }

    let make = |scale: f32, wheel_glide: bool| {
        let mut r = Runtime::new(20.0_f32, view, (400.0, 600.0), Env::new(true, scale));
        r.set_font_smoothing(FontSmoothing::WindfoilChromium);
        r.set_wheel_glide(wheel_glide);
        r.frame(0.0);
        for _ in 0..75 {
            r.frame(1.0 / 60.0);
        }
        r
    };

    for scale in [1.0_f32, 1.75, 1.8125] {
        let (mut a, mut b) = (make(scale, true), make(scale, true));
        let mut saw_fractional_wheel = false;
        for n in 0..150 {
            let dy = match n {
                0 => 186.0,
                12 => 12.0,
                24 | 32 | 45 | 60 | 75 => 3.0,
                _ => 0.0,
            };
            if dy > 0.0 {
                for r in [&mut a, &mut b] {
                    r.wheel_event(WheelEvent::new(0.0, dy).precise(true).at(165.0, 300.0));
                }
            }
            if n % 7 == 2 && n < 90 {
                b.update(|h, tx| {
                    *h += 34.0;
                    tx.animated();
                });
                a.frame(0.0);
                b.frame(0.0);
            }
            for r in [&mut a, &mut b] {
                r.frame(1.0 / 120.0);
                assert_eq!(r.scroll_pinned("v"), Some(false), "scale={scale} frame {n}: expected detached");
                assert!(
                    live_rect(r, "tail")[1] >= 600.0,
                    "scale={scale} frame {n}: tail unexpectedly entered viewport"
                );
            }
            let (ga, gb) = (kind_rects(&a, KIND_GLYPH), kind_rects(&b, KIND_GLYPH));
            assert!(!ga.is_empty(), "scale={scale} frame {n}: expected visible label glyphs");
            assert_eq!(
                ga, gb,
                "scale={scale} frame {n}: offscreen streaming growth perturbed detached label glyphs"
            );
            if (ga[0][1] - ga[0][1].round()).abs() > 1e-3 {
                saw_fractional_wheel = true;
            }
        }
        if scale > 1.0 {
            assert!(
                saw_fractional_wheel,
                "scale={scale}: expected smooth subpixel wheel glide on detached viewport"
            );
        }
    }

    // Discrete wheel notches (`wheel_glide(false)`) with active offscreen growth also stay identical.
    let (mut a, mut b) = (make(1.8125, false), make(1.8125, false));
    for n in 0..90 {
        if matches!(n, 0 | 12 | 24 | 36) {
            let dy = if n == 0 { 186.0 } else { 12.0 };
            for r in [&mut a, &mut b] {
                r.wheel_event(WheelEvent::new(0.0, dy).notch(true).at(165.0, 300.0));
            }
        }
        if n % 7 == 2 && n < 70 {
            b.update(|h, tx| {
                *h += 34.0;
                tx.animated();
            });
            a.frame(0.0);
            b.frame(0.0);
        }
        for r in [&mut a, &mut b] {
            r.frame(1.0 / 120.0);
            assert_eq!(r.scroll_pinned("v"), Some(false));
            assert!(live_rect(r, "tail")[1] >= 600.0);
        }
        assert_eq!(
            kind_rects(&a, KIND_GLYPH),
            kind_rects(&b, KIND_GLYPH),
            "discrete notch frame {n}: offscreen streaming growth perturbed detached label glyphs"
        );
    }
}
