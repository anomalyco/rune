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
    fresh.core_mut().paint.keep.off_once = true;
    fresh.frame(DT);

    // Sweep hover across multiple cards so PaintKeep copies untouched sibling subtrees with
    // sticky bands, inner clips, and same-topology reuse across frames.
    for step in 0..5 {
        let y = 44.0 + step as f32 * 26.0;
        copy.pointer_move(80.0, y);
        fresh.pointer_move(80.0, y);
        copy.frame(DT);
        fresh.core_mut().paint.keep.off_once = true;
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