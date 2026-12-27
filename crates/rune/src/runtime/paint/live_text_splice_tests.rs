#[allow(unused_imports)]
use crate::runtime::paint::PaintSlotExt as _;
#[allow(unused_imports)]
use rune_runtime_paint::paint_ext::*;

use crate::render::Instance;
use crate::{Color, Cx, El, Env, LiveText, Runtime, TextStyle, col, el, row, text};

const BG: Color = Color { r: 0.1, g: 0.12, b: 0.16, a: 1.0 };
const SIB: Color = Color { r: 0.2, g: 0.24, b: 0.32, a: 1.0 };
const DT: f64 = 1.0 / 120.0;

type LayoutKey = (
    [f32; 4],
    [f32; 4],
    [f32; 4],
    [f32; 4],
    [f32; 4],
    [f32; 2],
    [f32; 4],
    [u32; 4],
);

fn layout_key(instances: &[Instance]) -> Vec<LayoutKey> {
    instances
        .iter()
        .map(|q| {
            (
                q.rect,
                q.radii,
                q.fill,
                q.border,
                q.params,
                [q.uv[2], q.uv[3]],
                q.clip,
                q.fade,
            )
        })
        .collect()
}

#[test]
fn fixed_box_live_text_splices_in_place_with_parity_and_strict_keep() {
    struct St {
        a: LiveText,
        b: LiveText,
        tick: u32,
    }

    fn view(s: &St, _: &mut Cx<St>) -> El {
        let style = TextStyle::new(12.0, 400.0).features("'tnum' 1");
        let badge_color = if s.tick % 2 == 0 { Color::WHITE } else { SIB };
        col()
            .key("root")
            .size(280.0, 180.0)
            .fill(BG)
            .padding(8.0)
            .gap(4.0)
            .child(el().key("top").size(200.0, 16.0).fill(SIB))
            .child(
                text("000.00")
                    .key("a")
                    .size(120.0, 20.0)
                    .font(style)
                    .color(Color::WHITE)
                    .live_text(&s.a),
            )
            .child(el().key("mid").size(200.0, 12.0).fill(SIB))
            .child(
                text("init")
                    .key("b")
                    .size(90.0, 20.0)
                    .font(style)
                    .color(Color::WHITE)
                    .live_text(&s.b),
            )
            .child(el().key("badge").size(40.0, 12.0).fill(badge_color))
    }

    let make = |a: &str, b: &str, tick: u32| {
        let mut rt = Runtime::new(
            St { a: LiveText::new(a), b: LiveText::new(b), tick },
            view,
            (280.0, 180.0),
            Env::new(true, 1.25),
        );
        rt.set_live_visible(true);
        assert!(!rt.frame(0.0));
        assert!(!rt.frame(DT));
        rt
    };

    let mut rt = make("100.00", "init", 0);
    let build0 = rt.core().tree.build_gen;
    let kb0 = rt.core().paint.keep.or_init().keep_begin_count;
    let commits0 = rt.stats.commits;
    let mut expected_splices = rt.core().paint.fast.or_init().live_text_splices;

    let steps: &[(&str, &str, &str)] = &[
        ("same-len", "987.65", "init"),
        ("consecutive same-len", "420.11", "init"),
        ("grow", "1234567890", "init"),
        ("shrink + multi-node", "7", "hello world"),
        ("to empty", "", "hello world"),
        ("from empty", "ok", "hello world"),
        ("overflow clip", "ok", "very long overflowing live text value 123456789"),
    ];
    let (mut cur_a, mut cur_b) = ("100.00", "init");
    for &(label, next_a, next_b) in steps {
        let paints_before = rt.core().paint_count();
        if next_a != cur_a {
            rt.state.a.set(next_a);
            cur_a = next_a;
        }
        if next_b != cur_b {
            rt.state.b.set(next_b);
            cur_b = next_b;
        }
        assert!(!rt.frame(DT), "{label}: must stay idle after splice");
        expected_splices += 1;
        assert_eq!(rt.stats.commits, commits0, "{label}: must not commit");
        assert_eq!(rt.core().tree.build_gen, build0, "{label}: must skip build()");
        assert_eq!(
            rt.core().paint.keep.or_init().keep_begin_count,
            kb0,
            "{label}: must skip keep_begin()",
        );
        assert_eq!(
            rt.core().paint.fast.or_init().live_text_splices,
            expected_splices,
            "{label}: expected live_text splice",
        );
        assert!(rt.core().paint_count() > paints_before, "{label}: paint_count must advance");

        let fresh = make(cur_a, cur_b, 0);
        assert_eq!(
            layout_key(&rt.core().instances),
            layout_key(&fresh.core().instances),
            "{label}: spliced instances must match a fresh runtime",
        );
    }

    // Same-atlas byte-for-byte parity against a forced full build with PaintKeep off.
    let spliced_bytes = bytemuck::cast_slice::<Instance, u8>(&rt.core().instances).to_vec();
    rt.core_mut().paint.keep.or_insert().off_once = true;
    rt.core_mut().build();
    assert_eq!(
        spliced_bytes,
        bytemuck::cast_slice::<Instance, u8>(&rt.core().instances),
        "spliced instances must match a fresh build on the same atlas byte-for-byte",
    );

    // Re-establish idle stamp, splice once more, then trigger an unrelated sibling commit and
    // verify PaintKeep stays mismatch-free and subsequent live_text updates splice again.
    assert!(!rt.frame(DT));
    let build1 = rt.core().tree.build_gen;
    rt.state.a.set("555.55");
    assert!(!rt.frame(DT));
    assert_eq!(rt.core().tree.build_gen, build1);
    expected_splices += 1;
    assert_eq!(rt.core().paint.fast.or_init().live_text_splices, expected_splices);

    rt.update(|s, tx| {
        s.tick += 1;
        tx.instant();
    });
    assert!(!rt.frame(DT));
    assert!(rt.core().tree.build_gen > build1);
    assert_eq!(rt.core().paint.keep.or_init().check_mismatches, 0);
    let fresh_after = make("555.55", cur_b, 1);
    assert_eq!(
        layout_key(&rt.core().instances),
        layout_key(&fresh_after.core().instances),
        "post-splice sibling commit must match a fresh runtime",
    );

    let build2 = rt.core().tree.build_gen;
    rt.state.a.set("777.77");
    assert!(!rt.frame(DT));
    assert_eq!(rt.core().tree.build_gen, build2, "must splice again after sibling commit");
    assert_eq!(rt.core().paint.fast.or_init().live_text_splices, expected_splices + 1);
}

#[test]
fn live_text_splice_fails_closed_on_reflow_effects_and_rounded_overflow() {
    struct St {
        fixed_reflow: LiveText,
        auto_reflow: LiveText,
        bright: LiveText,
        faded: LiveText,
        rounded: LiveText,
    }

    fn view(s: &St, _: &mut Cx<St>) -> El {
        let style = TextStyle::new(12.0, 400.0);
        col()
            .key("root")
            .size(300.0, 220.0)
            .fill(BG)
            .padding(8.0)
            .gap(4.0)
            .child(
                text("10")
                    .key("fixed_reflow")
                    .size(100.0, 20.0)
                    .font(style)
                    .color(Color::WHITE)
                    .live_text_reflow(&s.fixed_reflow),
            )
            .child(
                row()
                    .key("auto_row")
                    .gap(4.0)
                    .child(
                        text("a")
                            .key("auto_reflow")
                            .font(style)
                            .color(Color::WHITE)
                            .live_text_reflow(&s.auto_reflow),
                    )
                    .child(el().key("after_auto").size(16.0, 16.0).fill(SIB)),
            )
            .child(
                text("hi")
                    .key("bright")
                    .size(100.0, 20.0)
                    .font(style)
                    .color(Color::WHITE)
                    .brightness(1.15)
                    .live_text(&s.bright),
            )
            .child(
                text("hi")
                    .key("faded")
                    .size(100.0, 20.0)
                    .font(style)
                    .color(Color::WHITE)
                    .opacity(0.5)
                    .live_text(&s.faded),
            )
            .child(
                el()
                    .key("rcard")
                    .size(80.0, 20.0)
                    .clip_rounded(10.0)
                    .child(
                        text("ok")
                            .key("rounded")
                            .size(60.0, 20.0)
                            .font(style)
                            .color(Color::WHITE)
                            .live_text(&s.rounded),
                    ),
            )
    }

    let make = |fr: &str, ar: &str, br: &str, fa: &str, rd: &str| {
        let mut rt = Runtime::new(
            St {
                fixed_reflow: LiveText::new(fr),
                auto_reflow: LiveText::new(ar),
                bright: LiveText::new(br),
                faded: LiveText::new(fa),
                rounded: LiveText::new(rd),
            },
            view,
            (300.0, 220.0),
            Env::new(true, 1.0),
        );
        rt.set_live_visible(true);
        assert!(!rt.frame(0.0));
        assert!(!rt.frame(DT));
        rt
    };

    let mut rt = make("10", "a", "hi", "hi", "ok");

    // 1. Fixed-box live_text_reflow does not reflow, so it splices in place.
    let (b0, s0) = (rt.core().tree.build_gen, rt.core().paint.fast.or_init().live_text_splices);
    rt.state.fixed_reflow.set("20");
    assert!(!rt.frame(DT));
    assert_eq!(rt.core().tree.build_gen, b0);
    assert_eq!(rt.core().paint.fast.or_init().live_text_splices, s0 + 1);

    // 2. Auto-sized live_text_reflow whose width changes fails closed to full build().
    let (b1, s1) = (rt.core().tree.build_gen, rt.core().paint.fast.or_init().live_text_splices);
    rt.state.auto_reflow.set_instant("much wider text");
    let _ = rt.frame(DT);
    assert!(rt.core().tree.build_gen > b1, "reflowing live_text must rebuild");
    assert_eq!(rt.core().paint.fast.or_init().live_text_splices, s1);
    for _ in 0..4 {
        let _ = rt.frame(DT);
    }

    // 3. Brightness filter fails closed to full build().
    let (b2, s2) = (rt.core().tree.build_gen, rt.core().paint.fast.or_init().live_text_splices);
    rt.state.bright.set("yo");
    assert!(!rt.frame(DT));
    assert!(rt.core().tree.build_gen > b2, "brightness live_text must rebuild");
    assert_eq!(rt.core().paint.fast.or_init().live_text_splices, s2);

    // 4. Faded node fails closed to full build().
    let (b3, s3) = (rt.core().tree.build_gen, rt.core().paint.fast.or_init().live_text_splices);
    rt.state.faded.set("yo");
    assert!(!rt.frame(DT));
    assert!(rt.core().tree.build_gen > b3, "faded live_text must rebuild");
    assert_eq!(rt.core().paint.fast.or_init().live_text_splices, s3);

    // 5. Fitting text inside clip_rounded splices in place; overflowing into the rounded corner
    //    fails closed to full build() so rounded-clip isolation matches.
    let (b4, s4) = (rt.core().tree.build_gen, rt.core().paint.fast.or_init().live_text_splices);
    rt.state.rounded.set("go");
    assert!(!rt.frame(DT));
    assert_eq!(rt.core().tree.build_gen, b4, "fitting rounded live_text must splice");
    assert_eq!(rt.core().paint.fast.or_init().live_text_splices, s4 + 1);
    let fresh_fit = make("20", "much wider text", "yo", "yo", "go");
    assert_eq!(layout_key(&rt.core().instances), layout_key(&fresh_fit.core().instances));

    let (b5, s5) = (rt.core().tree.build_gen, rt.core().paint.fast.or_init().live_text_splices);
    rt.state.rounded.set("overflowing past the rounded card corners 12345");
    assert!(!rt.frame(DT));
    assert!(rt.core().tree.build_gen > b5, "rounded-corner overflow must rebuild");
    assert_eq!(rt.core().paint.fast.or_init().live_text_splices, s5);
    let fresh_ov = make(
        "20",
        "much wider text",
        "yo",
        "yo",
        "overflowing past the rounded card corners 12345",
    );
    assert_eq!(layout_key(&rt.core().instances), layout_key(&fresh_ov.core().instances));
}
