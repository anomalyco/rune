#[allow(unused_imports)]
use rune_runtime_paint::paint_ext::*;
#[allow(unused_imports)]
use crate::runtime::paint::PaintSlotExt as _;
use crate::el::ScrollSpec;
use crate::render::Instance;
use crate::{Color, Cx, El, Env, Link, LinkPaint, Runtime, col, el, row, text};

const DT: f64 = 1.0 / 60.0;

const fn rgb(r: f32, g: f32, b: f32) -> Color {
    Color { r, g, b, a: 1.0 }
}

#[test]
fn noop_pointer_move_skips_full_build_while_hover_visuals_always_repaint() {
    fn view(_: &(), _: &mut Cx<()>) -> El {
        let link_hover = LinkPaint::new().color(rgb(0.2, 0.6, 1.0)).underline(rgb(0.2, 0.6, 1.0));
        col()
            .key("root")
            .size(300.0, 260.0)
            .child(el().key("plain-a").size(280.0, 28.0).fill(rgb(0.1, 0.1, 0.1)))
            .child(
                el().key("plain-live-only")
                    .size(280.0, 28.0)
                    .fill(rgb(0.12, 0.12, 0.12))
                    .on_hover_change(|_: &mut (), _inside, tx| {
                        tx.live_only();
                    }),
            )
            .child(
                el().key("hover-row")
                    .size(280.0, 28.0)
                    .fill(rgb(0.15, 0.15, 0.15))
                    .hover(rgb(0.8, 0.2, 0.2)),
            )
            .child(
                row()
                    .key("group-row")
                    .size(280.0, 28.0)
                    .hover_group()
                    .child(
                        el().key("group-badge")
                            .size(60.0, 20.0)
                            .fill(rgb(0.2, 0.2, 0.2))
                            .group_fill(rgb(0.2, 0.9, 0.4)),
                    ),
            )
            .child(
                row()
                    .key("scrollbar-track")
                    .size(280.0, 28.0)
                    .hover_group()
                    .child(
                        el().key("scrollbar-thumb")
                            .size(40.0, 12.0)
                            .fill(Color::WHITE)
                            .group_opacity(0.25, 1.0),
                    ),
            )
            .child(
                el().key("help-row")
                    .size(280.0, 28.0)
                    .fill(rgb(0.18, 0.18, 0.18))
                    .help("Helpful tooltip"),
            )
            .child(
                text("Open docs link now")
                    .key("link-row")
                    .size(280.0, 28.0)
                    .color(Color::WHITE)
                    .link(Link::new(5..9, "docs").hover(link_hover)),
            )
    }

    let mut rt = Runtime::new((), view, (300.0, 260.0), Env::new(true, 1.0));
    rt.set_system_reduced_motion(true);
    assert!(!rt.frame(0.0));
    let paints0 = rt.core().paint_count();
    let skips0 = rt.core().idle_skip_counts().0;

    // 1. Moving across plain and no-op live_only rows skips full build().
    rt.pointer_move(40.0, 14.0);
    assert!(!rt.frame(DT));
    assert_eq!(rt.core().paint_count(), paints0, "plain-a move must skip full build");
    assert_eq!(rt.core().idle_skip_counts().0, skips0 + 1);

    rt.pointer_move(60.0, 42.0);
    assert!(!rt.frame(DT));
    assert_eq!(rt.core().paint_count(), paints0, "no-op live_only on_hover_change must skip full build");
    assert_eq!(rt.core().idle_skip_counts().0, skips0 + 2);

    rt.pointer_move(80.0, 14.0);
    assert!(!rt.frame(DT));
    assert_eq!(rt.core().paint_count(), paints0, "moving back to plain-a must keep skipping build");
    assert_eq!(rt.core().idle_skip_counts().0, skips0 + 3);

    // 2. Entering and leaving `.hover(...)` element MUST repaint immediately.
    let before = rt.core().paint_count();
    rt.pointer_move(40.0, 70.0);
    rt.frame(DT);
    assert!(rt.core().paint_count() > before, "entering .hover(...) must repaint immediately");
    let after_enter = rt.core().paint_count();
    rt.pointer_move(40.0, 14.0);
    rt.frame(DT);
    assert!(rt.core().paint_count() > after_enter, "leaving .hover(...) must repaint immediately");

    // 3. Entering and leaving `.hover_group()` + `.group_fill(...)` MUST repaint immediately.
    let before = rt.core().paint_count();
    rt.pointer_move(40.0, 98.0);
    rt.frame(DT);
    assert!(rt.core().paint_count() > before, "entering .hover_group() must repaint immediately");
    let after_enter = rt.core().paint_count();
    rt.pointer_move(40.0, 14.0);
    rt.frame(DT);
    assert!(rt.core().paint_count() > after_enter, "leaving .hover_group() must repaint immediately");

    // 4. Entering and leaving scrollbar-style hover-fade (`.group_opacity`) MUST repaint immediately.
    let before = rt.core().paint_count();
    rt.pointer_move(40.0, 126.0);
    rt.frame(DT);
    assert!(rt.core().paint_count() > before, "entering scrollbar hover fade must repaint immediately");
    let after_enter = rt.core().paint_count();
    rt.pointer_move(40.0, 14.0);
    rt.frame(DT);
    assert!(rt.core().paint_count() > after_enter, "leaving scrollbar hover fade must repaint immediately");

    // 5. Entering and leaving `.help(...)` tooltip element MUST repaint immediately.
    let before = rt.core().paint_count();
    rt.pointer_move(40.0, 154.0);
    rt.frame(DT);
    assert!(rt.core().paint_count() > before, "entering .help(...) must repaint immediately");
    let after_enter = rt.core().paint_count();
    rt.pointer_move(40.0, 14.0);
    rt.frame(DT);
    assert!(rt.core().paint_count() > after_enter, "leaving .help(...) must repaint immediately");

    // 6. Entering and leaving a text `.link(...)` MUST repaint immediately.
    let (lx, ly) = rt.core().find_link("docs").expect("docs link rect");
    let before = rt.core().paint_count();
    rt.pointer_move(lx, ly);
    rt.frame(DT);
    assert!(rt.core().paint_count() > before, "entering text link must repaint immediately");
    let after_enter = rt.core().paint_count();
    rt.pointer_move(40.0, 14.0);
    rt.frame(DT);
    assert!(rt.core().paint_count() > after_enter, "leaving text link must repaint immediately");
}

#[test]
fn steady_state_paint_keep_with_sticky_clips_and_hover_matches_fresh_paint() {
    fn view(_: &(), _: &mut Cx<()>) -> El {
        let mut list = col()
            .key("list")
            .size(240.0, 180.0)
            .scroll(ScrollSpec { stick_bottom: false })
            .child(
                el().key("sticky-hdr")
                    .w_full()
                    .h(24.0)
                    .sticky_top(0.0)
                    .fill(rgb(0.2, 0.22, 0.28)),
            );
        for i in 0..32 {
            list = list.child(
                el().key(format!("card-{i}"))
                    .w_full()
                    .h(26.0)
                    .clip_rounded(4.0)
                    .fill(rgb(0.12, 0.13, 0.16))
                    .hover(rgb(0.25, 0.35, 0.55))
                    .child(text(format!("Item {i}"))),
            );
        }
        col().key("root").size(260.0, 200.0).child(list)
    }

    let make = || {
        let mut rt = Runtime::new((), view, (260.0, 200.0), Env::new(true, 1.5));
        rt.set_system_reduced_motion(true);
        rt
    };
    let mut copy = make();
    let mut fresh = make();
    copy.set_paint_keep_copies(true);

    copy.frame(0.0);
    fresh.frame(0.0);

    // Scroll so sticky header engages and cards sit inside scroll clip.
    for rt in [&mut copy, &mut fresh] {
        rt.update(|_, tx| tx.scroll_to_y("list", 40.0));
    }
    copy.frame(DT);
    fresh.core_mut().paint.keep.or_insert().off_once = true;
    fresh.frame(DT);

    // Sweep hover across multiple cards so PaintKeep copies untouched sibling subtrees with
    // sticky bands, inner clips, and same-topology reuse across frames.
    for step in 0..5 {
        let y = 44.0 + step as f32 * 26.0;
        copy.pointer_move(80.0, y);
        fresh.pointer_move(80.0, y);
        copy.frame(DT);
        fresh.core_mut().paint.keep.or_insert().off_once = true;
        fresh.frame(DT);
        assert_eq!(copy.paint_keep_mismatches(), 0, "step={step}: zero PaintKeep mismatches");
        assert!(copy.paint_keep_last_kept() >= 40, "step={step}: untouched cards must keep-copy");
        assert_eq!(
            bytemuck::cast_slice::<Instance, u8>(&copy.core().instances),
            bytemuck::cast_slice::<Instance, u8>(&fresh.core().instances),
            "step={step}: PaintKeep instances must match fresh paint byte-for-byte",
        );
        assert_eq!(copy.core().hit.hits, fresh.core().hit.hits, "step={step}: hits must match");
    }
}

#[test]
fn noop_live_wake_skips_full_build_while_real_live_mutation_repaints() {
    struct LiveScene {
        opacity: crate::Live<f32>,
        label: crate::LiveText,
    }

    fn view(s: &LiveScene, _: &mut Cx<LiveScene>) -> El {
        col()
            .key("root")
            .size(260.0, 120.0)
            .fill(rgb(0.08, 0.09, 0.12))
            .child(
                el().key("badge")
                    .size(48.0, 24.0)
                    .fill(rgb(0.2, 0.5, 0.9))
                    .live_opacity(&s.opacity),
            )
            .child(
                text("steady")
                    .key("lbl")
                    .size(180.0, 24.0)
                    .color(Color::WHITE)
                    .live_text(&s.label),
            )
    }

    let opacity = crate::Live::new(1.0f32);
    let label = crate::LiveText::new("steady");
    let mut rt = Runtime::new(
        LiveScene { opacity: opacity.clone(), label: label.clone() },
        view,
        (260.0, 120.0),
        Env::new(true, 1.0),
    );
    rt.set_live_visible(true);
    assert!(!rt.frame(0.0));
    let paints0 = rt.core().paint_count();
    let skips0 = rt.core().idle_skip_counts().0;

    // 1. No-op Live wake (same value + raw live_notifier pulse): latch_live sees zero mutations,
    //    so frame_quiet stays true and try_skip_idle_build skips self.build() + keep_swap().
    opacity.set(1.0);
    label.set("steady");
    rt.core().live_notifier()();
    assert!(!rt.frame(DT));
    assert_eq!(
        rt.core().paint_count(),
        paints0,
        "no-op Live wake must skip full build()"
    );
    assert_eq!(
        rt.core().idle_skip_counts().0,
        skips0 + 1,
        "no-op Live wake must increment idle_build_skips"
    );

    // 2. Real LiveText mutation must repaint immediately.
    label.set("changed");
    let _ = rt.frame(DT);
    assert!(
        rt.core().paint_count() > paints0,
        "real LiveText mutation must run build() immediately"
    );
    let paints1 = rt.core().paint_count();

    // 3. Real Live<f32> mutation must repaint immediately.
    opacity.set(0.5);
    let _ = rt.frame(DT);
    assert!(
        rt.core().paint_count() > paints1,
        "real Live<f32> mutation must run build() immediately"
    );
}

#[test]
fn settled_post_hover_quiet_frame_skips_build_while_hover_change_repaints() {
    fn view(_: &(), _: &mut Cx<()>) -> El {
        col()
            .key("root")
            .size(260.0, 140.0)
            .fill(rgb(0.08, 0.09, 0.12))
            .child(el().key("plain").size(240.0, 32.0).fill(rgb(0.12, 0.13, 0.16)))
            .child(
                el().key("btn")
                    .size(240.0, 32.0)
                    .fill(rgb(0.16, 0.18, 0.22))
                    .hover(rgb(0.85, 0.25, 0.25))
                    .on_hover_change(|_: &mut (), _inside, tx| {
                        tx.live_only();
                    }),
            )
    }

    let mut rt = Runtime::new((), view, (260.0, 140.0), Env::new(true, 1.0));
    rt.set_live_visible(true);
    assert!(!rt.frame(0.0));

    // 1. Enter hover button -> real hover spring + live_only handler must repaint immediately,
    //    then settle naturally and arm idle_stamp.
    let paints_before_hover = rt.core().paint_count();
    rt.pointer_move(60.0, 48.0);
    let _ = rt.frame(DT);
    assert!(
        rt.core().paint_count() > paints_before_hover,
        "entering hover button must repaint immediately"
    );
    for _ in 0..120 {
        if !rt.frame(DT) && rt.core().paint.fast.or_init().idle_stamp.is_some() {
            break;
        }
    }
    assert!(
        rt.core().paint.fast.or_init().idle_stamp.is_some(),
        "settled post-hover frame must arm idle_stamp"
    );

    // 2. Settled post-hover Gate::QuietTimer (PassiveShapeMode::Hold) wakes (including a no-op
    //    live wake) must skip self.build() and keep_swap() completely.
    let paints_settled = rt.core().paint_count();
    let skips_settled = rt.core().idle_skip_counts().0;
    rt.core_mut().paint.passive_shape_mode = crate::el::PassiveShapeMode::Hold;
    assert!(!rt.frame(DT));
    rt.core().live_notifier()();
    assert!(!rt.frame(DT));
    assert_eq!(
        rt.core().paint_count(),
        paints_settled,
        "settled post-hover quiet wakes must skip self.build()"
    );
    assert_eq!(
        rt.core().idle_skip_counts().0,
        skips_settled + 2,
        "settled post-hover quiet wakes must increment idle_build_skips"
    );
    rt.core_mut().paint.passive_shape_mode = crate::el::PassiveShapeMode::Live;

    // 3. Leaving the hover button MUST repaint immediately, then settle and skip quiet wakes again.
    rt.pointer_move(60.0, 16.0);
    let _ = rt.frame(DT);
    assert!(
        rt.core().paint_count() > paints_settled,
        "leaving hover button must repaint immediately"
    );
    for _ in 0..120 {
        if !rt.frame(DT) && rt.core().paint.fast.or_init().idle_stamp.is_some() {
            break;
        }
    }
    assert!(rt.core().paint.fast.or_init().idle_stamp.is_some());
    let paints_left = rt.core().paint_count();
    let skips_left = rt.core().idle_skip_counts().0;
    rt.core_mut().paint.passive_shape_mode = crate::el::PassiveShapeMode::Hold;
    assert!(!rt.frame(DT));
    assert_eq!(rt.core().paint_count(), paints_left);
    assert_eq!(rt.core().idle_skip_counts().0, skips_left + 1);
    rt.core_mut().paint.passive_shape_mode = crate::el::PassiveShapeMode::Live;
}
