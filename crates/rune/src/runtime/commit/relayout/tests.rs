#[allow(unused_imports)]
use rune_runtime_paint::paint_ext::*;
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use rune_motion::prop;

use crate::text::{LayoutId, TextLayout};
use crate::{
    Color, Cx, El, Env, InlineAlign, InlineBox, RetainedRegion, Runtime, Spring, TextStyle, col,
    el, memo, row, text,
};

const DT: f64 = 1.0 / 120.0;
const FIT: Spring = Spring::new(0.24, 0.0);
const WORDS: &str = "alpha bravo charlie delta echo foxtrot golf hotel";

fn body_font() -> TextStyle {
    TextStyle::new(14.0, 400.0).lh(20.0)
}

fn single_layout_id<S: 'static>(rt: &Runtime<S>, key: &str) -> Option<LayoutId> {
    let core = rt.core();
    let n = core
        .tree
        .nodes
        .iter()
        .find(|n| n.key.as_deref() == Some(key))
        .unwrap_or_else(|| panic!("missing node {key:?}"));
    match n.text_layout()? {
        TextLayout::Single(l) => core.text.layout_id(l),
        _ => None,
    }
}

fn single_rc_count<S: 'static>(rt: &Runtime<S>, key: &str) -> usize {
    let core = rt.core();
    let n = core
        .tree
        .nodes
        .iter()
        .find(|n| n.key.as_deref() == Some(key))
        .unwrap_or_else(|| panic!("missing node {key:?}"));
    match n.text_layout().expect("text_layout") {
        TextLayout::Single(l) => Rc::strong_count(l),
        other => panic!("expected TextLayout::Single on {key:?}, got {:?}", other.address()),
    }
}

fn is_paragraphs_layout<S: 'static>(rt: &Runtime<S>, key: &str) -> bool {
    let core = rt.core();
    let n = core
        .tree
        .nodes
        .iter()
        .find(|n| n.key.as_deref() == Some(key))
        .unwrap_or_else(|| panic!("missing node {key:?}"));
    matches!(n.text_layout(), Some(TextLayout::Paragraphs(_)))
}

fn laid_line_count<S: 'static>(rt: &Runtime<S>, key: &str) -> usize {
    let core = rt.core();
    let n = core
        .tree
        .nodes
        .iter()
        .find(|n| n.key.as_deref() == Some(key))
        .unwrap_or_else(|| panic!("missing node {key:?}"));
    match n.text_layout().expect("text_layout") {
        TextLayout::Single(l) => l.len(),
        other => other.view().pieces().map(|p| p.line_range().len()).sum(),
    }
}

fn rect_of<S: 'static>(rt: &Runtime<S>, key: &str) -> [f32; 4] {
    rt.elements()
        .into_iter()
        .find(|e| e.key.as_deref() == Some(key) && !e.exiting)
        .unwrap_or_else(|| panic!("missing element {key:?}"))
        .rect
}

#[test]
fn reflow_text_reaching_target_width_before_frame_settles_restores_canonical_layout() {
    struct State {
        top_h: f32,
        width: f32,
    }

    fn view(s: &State, _: &mut Cx<State>) -> El {
        col()
            .w(400.0)
            .child(el().key("spacer").w(40.0).h(s.top_h))
            .child(
                text(WORDS)
                    .key("lbl")
                    .w(s.width)
                    .font(body_font())
                    .color(Color::WHITE)
                    .wrap()
                    .reflow_motion(FIT),
            )
            .child(
                text(WORDS)
                    .key("para")
                    .w(s.width)
                    .font(body_font())
                    .color(Color::WHITE)
                    .wrap()
                    .by_line()
                    .reflow_motion(FIT),
            )
    }

    // Case A: Only `y` animates on `prop::FRAME` (`w == target_w` on every moving tick).
    let mut rt = Runtime::new(
        State { top_h: 12.0, width: 180.0 },
        view,
        (400.0, 280.0),
        Env::new(true, 1.0),
    );
    rt.set_paint_keep_strict(true);
    rt.set_paint_keep_copies(true);
    rt.frame(0.0);
    let initial_id = single_layout_id(&rt, "lbl");
    assert!(initial_id.is_some(), "initial resting layout must be canonical");
    assert!(is_paragraphs_layout(&rt, "para"));

    rt.update(|s, _| s.top_h = 96.0);
    rt.frame(DT);
    let id = rt
        .core()
        .tree
        .nodes
        .iter()
        .find(|n| n.key.as_deref() == Some("lbl"))
        .unwrap()
        .id;
    let para_id = rt
        .core()
        .tree
        .nodes
        .iter()
        .find(|n| n.key.as_deref() == Some("para"))
        .unwrap()
        .id;
    assert!(rt.core().scene.store().is_animating(id, prop::FRAME));
    assert_eq!(rt.core().scene.get(id, prop::FRAME).unwrap().w, 180.0);
    assert_eq!(single_layout_id(&rt, "lbl"), initial_id, "y-only glide keeps canonical LayoutId");
    assert!(is_paragraphs_layout(&rt, "para"), "y-only glide keeps canonical Paragraphs layout");
    assert_eq!(rt.paint_keep_mismatches(), 0);

    for tick in 0..160 {
        let anim = rt.frame(DT);
        assert_eq!(rt.paint_keep_mismatches(), 0, "Case A tick {tick}: PaintKeep mismatch");
        if !anim {
            break;
        }
    }
    assert!(!rt.core().scene.store().is_animating(id, prop::FRAME));
    assert!(rt.core().motion.reflow_widths.is_empty());
    assert!(single_layout_id(&rt, "lbl").is_some());
    assert!(is_paragraphs_layout(&rt, "para"));

    // Case B: Both `w` and `y` animate (`110 -> 360`), and `w` lands at `360` a tick before
    // `prop::FRAME` finishes animating `y`.
    rt.update(|s, tx| {
        s.width = 110.0;
        s.top_h = 12.0;
        tx.settle();
    });
    rt.frame(0.0);
    assert!(laid_line_count(&rt, "lbl") >= 3);

    rt.update(|s, _| {
        s.width = 360.0;
        s.top_h = 120.0;
    });
    rt.frame(DT);
    assert!(rt.core().scene.store().is_animating(id, prop::FRAME));

    for _ in 0..4 {
        rt.frame(DT);
        assert_eq!(rt.paint_keep_mismatches(), 0);
    }
    // Trim unreferenced cached layouts while both nodes hold intermediate `W_mid` live layouts,
    // then land `w = 360.0` early while `y` continues springing on `prop::FRAME`.
    rt.core_mut().text.trim_unused();
    for nid in [id, para_id] {
        let cur_f = rt.core().scene.get(nid, prop::FRAME).unwrap();
        let target_f = rt.core().scene.store().target(nid, prop::FRAME).unwrap();
        assert!(cur_f.w < 355.0 && (cur_f.y - target_f.y).abs() > 10.0);
        rt.core_mut().scene.set(
            nid,
            prop::FRAME,
            rune_motion::Rect::new(cur_f.x, cur_f.y, 360.0, cur_f.h),
        );
        rt.core_mut().scene.animate(
            nid,
            prop::FRAME,
            target_f,
            FIT,
        );
    }
    rt.frame(DT);
    assert!(rt.core().scene.store().is_animating(id, prop::FRAME), "y must still animate");
    assert_eq!(rt.core().scene.get(id, prop::FRAME).unwrap().w, 360.0);
    assert_eq!(single_rc_count(&rt, "lbl"), 1, "still uncached live layout while prop::FRAME animates");
    assert!(!is_paragraphs_layout(&rt, "para"), "still live Single layout while prop::FRAME animates");
    assert_eq!(rt.paint_keep_mismatches(), 0);

    for tick in 0..160 {
        let anim = rt.frame(DT);
        assert_eq!(rt.paint_keep_mismatches(), 0, "Case B tick {tick}: PaintKeep mismatch");
        if !anim {
            break;
        }
    }
    assert!(!rt.core().scene.store().is_animating(id, prop::FRAME));
    assert!(rt.core().motion.reflow_widths.is_empty());
    assert_eq!(laid_line_count(&rt, "lbl"), 1);
    assert_eq!(
        single_rc_count(&rt, "lbl"),
        2,
        "canonical cached layout must be restored once prop::FRAME stops animating"
    );
    assert!(
        single_layout_id(&rt, "lbl").is_some(),
        "canonical LayoutId must be present once prop::FRAME stops animating"
    );
    assert!(
        is_paragraphs_layout(&rt, "para"),
        "canonical Paragraphs layout must be restored once prop::FRAME stops animating"
    );
}

#[test]
fn memoized_reflow_text_reused_mid_spring_and_on_settle_never_strands_at_mid_width() {
    #[derive(Clone)]
    struct State {
        width: f32,
        unrelated: u32,
        streaming: bool,
    }

    fn view(s: &State, _: &mut Cx<State>) -> El {
        let (w, streaming) = (s.width, s.streaming);
        let card = memo("card", (w.to_bits(), streaming), move || {
            let t = text(WORDS)
                .key("lbl")
                .w(w)
                .font(body_font())
                .color(Color::WHITE)
                .wrap();
            col().key("card").child(if streaming { t.reflow_motion(FIT) } else { t })
        });
        col()
            .w(420.0)
            .child(card)
            .child(text(format!("tick-{}", s.unrelated)).key("other").color(Color::WHITE))
    }

    // 1. Unrelated commit mid-spring reusing memo, followed by natural spring completion.
    let mut rt = Runtime::new(
        State { width: 110.0, unrelated: 0, streaming: true },
        view,
        (420.0, 220.0),
        Env::new(true, 1.0),
    );
    rt.set_paint_keep_strict(true);
    rt.set_paint_keep_copies(true);
    rt.frame(0.0);
    assert!(laid_line_count(&rt, "lbl") >= 3);

    rt.update(|s, _| s.width = 360.0);
    rt.frame(DT);
    rt.frame(DT);
    assert!(laid_line_count(&rt, "lbl") >= 2, "mid-spring must still be wrapped at W_mid");
    assert_eq!(single_rc_count(&rt, "lbl"), 1, "mid-spring W_mid layout must be uncached Keep::Owned");
    let builds_before = rt.core().commit.memo_builds();

    // Unrelated commit reuses the memoized `card` subtree while `lbl` is wrapped at `W_mid`.
    rt.update(|s, _| s.unrelated = 1);
    rt.frame(DT);
    assert_eq!(rt.core().commit.memo_builds(), builds_before, "card memo must be reused");
    assert!(laid_line_count(&rt, "lbl") >= 2, "must not flash to 1 line mid-spring");
    assert_eq!(rt.paint_keep_mismatches(), 0);

    for tick in 0..160 {
        let anim = rt.frame(DT);
        assert_eq!(rt.paint_keep_mismatches(), 0, "memo natural tick {tick}: PaintKeep mismatch");
        if !anim {
            break;
        }
    }
    assert_eq!(laid_line_count(&rt, "lbl"), 1, "must settle at target_w = 360.0, never W_mid");
    assert_eq!(single_rc_count(&rt, "lbl"), 2, "must restore canonical cached layout on settle");
    assert!(single_layout_id(&rt, "lbl").is_some(), "must restore canonical LayoutId on settle");
    assert!(rt.core().motion.reflow_widths.is_empty());

    // 2. Mid-spring unrelated commit + `settle_all()` (`Commit::Settle` reusing the memo).
    rt.update(|s, tx| {
        s.width = 110.0;
        tx.settle();
    });
    rt.frame(0.0);
    assert!(laid_line_count(&rt, "lbl") >= 3);

    rt.update(|s, _| s.width = 360.0);
    rt.frame(DT);
    rt.frame(DT);
    assert!(laid_line_count(&rt, "lbl") >= 2);
    let builds_before_settle = rt.core().commit.memo_builds();

    rt.settle_all();
    rt.frame(0.0);
    assert_eq!(rt.core().commit.memo_builds(), builds_before_settle, "settle must reuse memo");
    assert_eq!(rt.paint_keep_mismatches(), 0);
    assert_eq!(laid_line_count(&rt, "lbl"), 1, "Commit::Settle must land at target_w, never W_mid");
    assert!(single_layout_id(&rt, "lbl").is_some(), "Commit::Settle must restore canonical LayoutId");
    assert!(rt.core().motion.reflow_widths.is_empty());

    // 3. `streaming: true -> false` mid-spring with `tx.instant()` (`keeps_flights == true`).
    rt.update(|s, tx| {
        s.width = 110.0;
        s.streaming = true;
        tx.settle();
    });
    rt.frame(0.0);
    rt.update(|s, _| s.width = 360.0);
    rt.frame(DT);
    rt.frame(DT);
    assert!(laid_line_count(&rt, "lbl") >= 2);

    rt.update(|s, tx| {
        s.streaming = false;
        tx.instant();
    });
    rt.frame(0.0);
    assert_eq!(rt.paint_keep_mismatches(), 0);
    assert!(laid_line_count(&rt, "lbl") >= 2, "instant stream close keeps in-flight wrap at dt=0");

    for tick in 0..160 {
        let anim = rt.frame(DT);
        assert_eq!(rt.paint_keep_mismatches(), 0, "stream-close tick {tick}: PaintKeep mismatch");
        if !anim {
            break;
        }
    }
    assert_eq!(laid_line_count(&rt, "lbl"), 1);
    assert!(single_layout_id(&rt, "lbl").is_some());
    assert!(rt.core().motion.reflow_widths.is_empty());

    // 4. `CommitKind::Relayout` (viewport resize mid-spring without rebuilding the view).
    rt.update(|s, tx| {
        s.width = 110.0;
        s.streaming = true;
        tx.settle();
    });
    rt.frame(0.0);
    rt.update(|s, _| s.width = 360.0);
    rt.frame(DT);
    rt.frame(DT);
    assert!(laid_line_count(&rt, "lbl") >= 2);
    rt.set_viewport((460.0, 220.0), 1.0);
    rt.frame(DT);
    assert_eq!(rt.stats.layout_commit_kind, Some("relayout"));
    assert_eq!(rt.paint_keep_mismatches(), 0);
    for tick in 0..160 {
        let anim = rt.frame(DT);
        assert_eq!(rt.paint_keep_mismatches(), 0, "relayout tick {tick}: PaintKeep mismatch");
        if !anim {
            break;
        }
    }
    assert_eq!(laid_line_count(&rt, "lbl"), 1);
    assert!(single_layout_id(&rt, "lbl").is_some());
    assert!(rt.core().motion.reflow_widths.is_empty());
}

#[test]
fn retained_region_splice_mid_spring_preserves_and_settles_exterior_reflow_text() {
    struct State {
        width: f32,
        badge_tick: u32,
        region: RetainedRegion,
        root_views: Arc<AtomicUsize>,
    }

    fn view(s: &State, _: &mut Cx<State>) -> El {
        s.root_views.fetch_add(1, Ordering::Relaxed);
        let status = s
            .region
            .view("status", |s: &State, _| {
                row()
                    .key("body")
                    .w_full()
                    .h_full()
                    .child(text(format!("tick {}", s.badge_tick)).key("tick").color(Color::WHITE))
            })
            .size(160.0, 28.0);
        col().size(420.0, 240.0).child(status).child(
            text(WORDS)
                .key("lbl")
                .w(s.width)
                .font(body_font())
                .color(Color::WHITE)
                .wrap()
                .reflow_motion(FIT),
        )
    }

    let root_views = Arc::new(AtomicUsize::new(0));
    let mut rt = Runtime::new(
        State {
            width: 110.0,
            badge_tick: 0,
            region: RetainedRegion::new(),
            root_views: Arc::clone(&root_views),
        },
        view,
        (420.0, 240.0),
        Env::new(true, 1.0),
    );
    rt.set_paint_keep_strict(true);
    rt.set_paint_keep_copies(true);
    rt.frame(0.0);
    assert!(laid_line_count(&rt, "lbl") >= 3);

    rt.update(|s, _| s.width = 360.0);
    rt.frame(DT);
    rt.frame(DT);
    assert!(laid_line_count(&rt, "lbl") >= 2);
    let views_before = root_views.load(Ordering::Relaxed);

    // Trigger an isolated `CommitKind::Retained` splice while `lbl` is mid-spring at `W_mid`.
    rt.update_retained(|s, tx| {
        s.badge_tick = 1;
        tx.instant();
        s.region.invalidate();
    });
    rt.frame(DT);
    assert_eq!(root_views.load(Ordering::Relaxed), views_before, "root view must not re-run");
    assert_eq!(rt.retained_stats().fallbacks, 0);
    assert!(rt.retained_stats().splices >= 1);
    assert!(laid_line_count(&rt, "lbl") >= 2, "exterior reflow text continues springing");
    assert_eq!(rt.paint_keep_mismatches(), 0);

    for tick in 0..160 {
        let anim = rt.frame(DT);
        assert_eq!(rt.paint_keep_mismatches(), 0, "retained tick {tick}: PaintKeep mismatch");
        if !anim {
            break;
        }
    }
    assert_eq!(laid_line_count(&rt, "lbl"), 1);
    assert!(single_layout_id(&rt, "lbl").is_some());
    assert!(rt.core().motion.reflow_widths.is_empty());
}

#[test]
fn inline_children_inside_reflow_motion_text_track_live_line_breaks_and_settle_cleanly() {
    #[derive(Clone)]
    struct State {
        width: f32,
        unrelated: u32,
    }

    fn build_view(s: &State) -> El {
        let w = s.width;
        let card = memo("inline-card", w.to_bits(), move || {
            let slot = InlineBox::new(88.0, 18.0).align(InlineAlign::TextCenter);
            let pill = row()
                .key("pill")
                .fill(Color::srgb(0x2563eb))
                .radius(4.0)
                .center()
                .child(
                    text("config.toml")
                        .key("pill-lbl")
                        .font(TextStyle::new(11.0, 500.0).mono())
                        .color(Color::WHITE),
                );
            col().key("inline-card").child(
                text("Inspect configuration file  before deploying.")
                    .key("line")
                    .w(w)
                    .font(body_font())
                    .color(Color::WHITE)
                    .wrap()
                    .inline(27, slot, pill)
                    .reflow_motion(FIT),
            )
        });
        col()
            .w(440.0)
            .padding(8.0)
            .child(card)
            .child(text(format!("n={}", s.unrelated)).key("side").color(Color::WHITE))
    }

    fn view(s: &State, _: &mut Cx<State>) -> El {
        build_view(s)
    }

    let mut rt = Runtime::new(
        State { width: 130.0, unrelated: 0 },
        view,
        (440.0, 240.0),
        Env::new(true, 1.0),
    );
    rt.set_paint_keep_strict(true);
    rt.set_paint_keep_copies(true);
    rt.frame(0.0);

    let line0 = rect_of(&rt, "line");
    let pill0 = rect_of(&rt, "pill");
    assert!(
        pill0[1] > line0[1] + 14.0,
        "at narrow width 130pt, inline pill must wrap below line 1: line={line0:?} pill={pill0:?}"
    );

    // Widen to 380pt so the entire sentence + 88pt inline pill fits on line 1 once wide enough.
    rt.update(|s, _| s.width = 380.0);
    rt.frame(DT);
    assert_eq!(rt.paint_keep_mismatches(), 0);
    let line_early = rect_of(&rt, "line");
    let pill_early = rect_of(&rt, "pill");
    assert!(
        pill_early[1] > line_early[1] + 14.0,
        "on tick 1 while presented width is still narrow, inline pill must stay on wrapped line: line={line_early:?} pill={pill_early:?}"
    );

    let line_id = rt
        .core()
        .tree
        .nodes
        .iter()
        .find(|n| n.key.as_deref() == Some("line"))
        .unwrap()
        .id;
    let mut moved_to_first_line_while_animating = false;
    for tick in 0..160 {
        if tick == 4 {
            // Exercise mid-spring memo reuse while inline child is moving across wrapped lines.
            rt.update(|s, _| s.unrelated = 1);
        }
        let anim = rt.frame(DT);
        assert_eq!(rt.paint_keep_mismatches(), 0, "inline tick {tick}: zero PaintKeep mismatches");
        let lr = rect_of(&rt, "line");
        let pr = rect_of(&rt, "pill");
        let lbl_r = rect_of(&rt, "pill-lbl");
        assert!(
            lbl_r[0] >= pr[0] - 1.0 && lbl_r[0] + lbl_r[2] <= pr[0] + pr[2] + 1.0,
            "tick {tick}: nested pill label must track pill box: lbl={lbl_r:?} pill={pr:?}"
        );
        if rt.core().scene.store().is_animating(line_id, prop::FRAME) && (pr[1] - lr[1]).abs() < 6.0 {
            moved_to_first_line_while_animating = true;
        }
        if !anim {
            break;
        }
    }
    assert!(
        moved_to_first_line_while_animating,
        "inline pill must move up to line 1 live during the spring before prop::FRAME settles"
    );
    assert!(single_layout_id(&rt, "line").is_some());
    assert!(rt.core().motion.reflow_widths.is_empty());

    // Compare settled geometry against a fresh runtime mounted directly at width = 380.0.
    let mut fresh = Runtime::new(
        State { width: 380.0, unrelated: 1 },
        view,
        (440.0, 240.0),
        Env::new(true, 1.0),
    );
    fresh.frame(0.0);
    let settled_pill = rect_of(&rt, "pill");
    let fresh_pill = rect_of(&fresh, "pill");
    for k in 0..4 {
        assert!(
            (settled_pill[k] - fresh_pill[k]).abs() < 0.05,
            "settled pill rect {settled_pill:?} must match fresh {fresh_pill:?}"
        );
    }

    // Also verify mid-spring `settle_all()` with reused memo + inline pill has 0 PaintKeep mismatches.
    rt.update(|s, tx| {
        s.width = 130.0;
        tx.settle();
    });
    rt.frame(0.0);
    rt.update(|s, _| s.width = 380.0);
    rt.frame(DT);
    rt.frame(DT);
    assert!(rect_of(&rt, "pill")[1] > rect_of(&rt, "line")[1] + 14.0);
    rt.settle_all();
    rt.frame(0.0);
    assert_eq!(rt.paint_keep_mismatches(), 0);
    let settled_pill2 = rect_of(&rt, "pill");
    for k in 0..4 {
        assert!(
            (settled_pill2[k] - fresh_pill[k]).abs() < 0.05,
            "settle_all pill rect {settled_pill2:?} must match fresh {fresh_pill:?}"
        );
    }
}

#[test]
fn single_line_truncate_resize_reuse_elision_and_alignment_parity() {
    fn start_only_view(_: &(), _: &mut Cx<()>) -> El {
        let mut list = col().key("root").w_full().padding(8.0).gap(4.0);
        for i in 0..8 {
            list = list.child(
                text(format!("Row {i}: single-line status label that fits wide and clips narrow"))
                    .key(format!("lbl-{i}"))
                    .font(body_font())
                    .w_full()
                    .truncate(),
            );
        }
        list
    }

    let env = Env::new(true, 2.0);
    let mut rt = Runtime::new((), start_only_view, (960.0, 400.0), env);
    rt.set_paint_keep_strict(true);
    rt.frame(0.0);

    let addrs0: Vec<usize> = (0..8)
        .map(|i| {
            let n = rt
                .core()
                .tree
                .nodes
                .iter()
                .find(|n| n.key.as_deref() == Some(&format!("lbl-{i}")))
                .unwrap();
            assert!(n.elided.is_none());
            n.text_layout().unwrap().address()
        })
        .collect();

    // Oscillating 960 <-> 1280 keeps all un-elided Start labels with 0 lay_out_text calls.
    let rebuilds0 = rt.stats.rebuilds;
    for width in [1280.0, 960.0, 1280.0] {
        let _ = super::take_lay_out_text_calls();
        rt.set_viewport((width, 400.0), 2.0);
        rt.frame(DT);
        assert_eq!(rt.stats.rebuilds, rebuilds0, "resize must stay on CommitKind::Relayout");
        assert_eq!(
            super::take_lay_out_text_calls(),
            0,
            "un-elided single-line Start truncate labels must skip lay_out_text across {width}px resize"
        );
        assert_eq!(rt.paint_keep_mismatches(), 0);
        for (i, &addr0) in addrs0.iter().enumerate() {
            let n = rt
                .core()
                .tree
                .nodes
                .iter()
                .find(|n| n.key.as_deref() == Some(&format!("lbl-{i}")))
                .unwrap();
            assert!(n.elided.is_none());
            assert_eq!(n.text_layout().unwrap().address(), addr0);
        }
    }

    // Shrinking below trunc_w MUST trigger ellipsis truncation identically to a fresh runtime.
    let _ = super::take_lay_out_text_calls();
    rt.set_viewport((140.0, 400.0), 2.0);
    rt.frame(DT);
    assert_eq!(super::take_lay_out_text_calls(), 8, "shrinking below trunc_w must elide all 8 labels");
    assert_eq!(rt.paint_keep_mismatches(), 0);
    let mut fresh_narrow = Runtime::new((), start_only_view, (140.0, 400.0), env);
    fresh_narrow.frame(0.0);
    for i in 0..8 {
        let key = format!("lbl-{i}");
        let a = rt.core().tree.nodes.iter().find(|n| n.key.as_deref() == Some(key.as_str())).unwrap();
        let b = fresh_narrow.core().tree.nodes.iter().find(|n| n.key.as_deref() == Some(key.as_str())).unwrap();
        assert!(a.elided.is_some(), "{key} must be elided at 140pt");
        assert_eq!(a.elided, b.elided, "{key} elision must match fresh layout");
        assert_eq!(
            a.text_layout().unwrap().view().full_width().to_bits(),
            b.text_layout().unwrap().view().full_width().to_bits()
        );
    }

    // Same-width height-only Relayout while elided must keep the ellipsis on every label.
    rt.set_viewport((140.0, 480.0), 2.0);
    rt.frame(DT);
    assert_eq!(rt.paint_keep_mismatches(), 0);
    for i in 0..8 {
        let key = format!("lbl-{i}");
        let a = rt.core().tree.nodes.iter().find(|n| n.key.as_deref() == Some(key.as_str())).unwrap();
        let b = fresh_narrow.core().tree.nodes.iter().find(|n| n.key.as_deref() == Some(key.as_str())).unwrap();
        assert_eq!(a.elided, b.elided, "{key} must keep ellipsis across same-width Relayout");
    }

    // Expanding back from elided MUST un-elide identically to a fresh runtime.
    let _ = super::take_lay_out_text_calls();
    rt.set_viewport((960.0, 400.0), 2.0);
    rt.frame(DT);
    assert_eq!(super::take_lay_out_text_calls(), 8, "expanding from elided must un-elide all 8 labels");
    assert_eq!(rt.paint_keep_mismatches(), 0);
    let mut fresh_wide = Runtime::new((), start_only_view, (960.0, 400.0), env);
    fresh_wide.frame(0.0);
    for i in 0..8 {
        let key = format!("lbl-{i}");
        let a = rt.core().tree.nodes.iter().find(|n| n.key.as_deref() == Some(key.as_str())).unwrap();
        let b = fresh_wide.core().tree.nodes.iter().find(|n| n.key.as_deref() == Some(key.as_str())).unwrap();
        assert!(a.elided.is_none(), "{key} must un-elide at 960pt");
        assert_eq!(
            a.text_layout().unwrap().view().full_width().to_bits(),
            b.text_layout().unwrap().view().full_width().to_bits()
        );
    }

    // Align::Center and Align::End must NEVER bypass re-layout on width change and must re-align
    // identically to a fresh runtime.
    fn aligned_view(_: &(), _: &mut Cx<()>) -> El {
        col()
            .key("root")
            .w_full()
            .gap(4.0)
            .child(text("Start").key("start").font(body_font()).w_full().align(crate::Align::Start).truncate())
            .child(text("Centered").key("center").font(body_font()).w_full().align(crate::Align::Center).truncate())
            .child(text("Right").key("end").font(body_font()).w_full().align(crate::Align::End).truncate())
    }

    let origin_x = |rt: &Runtime<()>, key: &str| -> f32 {
        let core = rt.core();
        let i = core.tree.nodes.iter().position(|n| n.key.as_deref() == Some(key)).unwrap();
        let n = &core.tree.nodes[i];
        let ins = core.node_inset(n);
        let (_, origin) = crate::runtime::commit::text_layout::text_extent(
            ins,
            n.text_spec().unwrap(),
            n.text_layout().unwrap().view(),
            core.node_target(i),
            2.0,
        );
        origin[0]
    };

    let mut rt_align = Runtime::new((), aligned_view, (960.0, 200.0), env);
    rt_align.set_paint_keep_strict(true);
    rt_align.frame(0.0);
    let center_x0 = origin_x(&rt_align, "center");
    let end_x0 = origin_x(&rt_align, "end");

    let _ = super::take_lay_out_text_calls();
    rt_align.set_viewport((1280.0, 200.0), 2.0);
    rt_align.frame(DT);
    assert_eq!(
        super::take_lay_out_text_calls(),
        2,
        "Center and End must not skip lay_out_text on width change, while Start skips"
    );
    assert_eq!(rt_align.paint_keep_mismatches(), 0);

    let mut fresh_align = Runtime::new((), aligned_view, (1280.0, 200.0), env);
    fresh_align.frame(0.0);
    for key in ["start", "center", "end"] {
        assert!(
            (origin_x(&rt_align, key) - origin_x(&fresh_align, key)).abs() < 1e-3,
            "{key} origin_x must match fresh runtime after resize"
        );
    }
    assert!((origin_x(&rt_align, "center") - (center_x0 + 160.0)).abs() < 0.5);
    assert!((origin_x(&rt_align, "end") - (end_x0 + 320.0)).abs() < 0.5);
}

#[test]
fn non_memo_rebuild_carries_unchanged_single_line_text_layout_with_exact_epochs() {
    #[derive(Clone)]
    struct State {
        tick: u32,
        cell_w: f32,
    }

    fn view(s: &State, _: &mut Cx<State>) -> El {
        let mut grid = col().key("root").w_full().gap(2.0);
        for i in 0..12 {
            grid = grid.child(
                row().key(format!("r-{i}")).size(s.cell_w, 24.0).px(4.0).center_y().child(
                    text(format!("R0C{i}"))
                        .key(format!("cell-{i}"))
                        .font(TextStyle::new(11.0, 400.0))
                        .truncate(),
                ),
            );
        }
        grid.child(text("Shared label").key("dup-keep").font(body_font()))
            .child(
                text(if s.tick == 0 { "Shared label" } else { "Shared label!" })
                    .key("dup-edit")
                    .font(body_font()),
            )
            .child(text(format!("tick {}", s.tick)).key("tick").font(body_font()))
    }

    let env = Env::new(true, 2.0);
    let mut rt = Runtime::new(State { tick: 0, cell_w: 96.0 }, view, (320.0, 480.0), env);
    rt.set_paint_keep_strict(true);
    rt.frame(0.0);

    let before: Vec<(usize, Option<LayoutId>, u32, u64)> = (0..12)
        .map(|i| {
            let key = format!("cell-{i}");
            let n = rt.core().tree.nodes.iter().find(|n| n.key.as_deref() == Some(key.as_str())).unwrap();
            (n.text_layout().unwrap().address(), single_layout_id(&rt, &key), n.epoch, n.text_epoch())
        })
        .collect();
    let dup_keep_id0 = single_layout_id(&rt, "dup-keep").expect("dup-keep layout id");
    let dup_keep_epoch0 = rt
        .core()
        .tree
        .nodes
        .iter()
        .find(|n| n.key.as_deref() == Some("dup-keep"))
        .unwrap()
        .epoch;

    // Non-memo Rebuild: unchanged cells carry their layout and PaintKeep epoch; dup-edit
    // supersedes "Shared label" while dup-keep still pins and touches it cleanly.
    let _ = super::take_lay_out_text_calls();
    rt.update(|s, _| s.tick += 1);
    rt.frame(DT);
    assert_eq!(
        super::take_lay_out_text_calls(),
        0,
        "carried unchanged single-line layouts and Taffy-measured fresh single-line labels need 0 lay_out_text calls"
    );
    assert_eq!(rt.paint_keep_mismatches(), 0);
    for (i, &(addr0, lid0, epoch0, te0)) in before.iter().enumerate() {
        let key = format!("cell-{i}");
        let n = rt.core().tree.nodes.iter().find(|n| n.key.as_deref() == Some(key.as_str())).unwrap();
        assert_eq!(n.text_layout().unwrap().address(), addr0, "{key} must carry exact layout Rc");
        assert_eq!(single_layout_id(&rt, &key), lid0, "{key} must keep exact LayoutId");
        assert_eq!(n.epoch, epoch0, "{key} must keep exact PaintKeep epoch");
        assert_eq!(n.text_epoch(), te0, "{key} must keep exact text_epoch");
    }
    assert_eq!(
        single_layout_id(&rt, "dup-keep"),
        Some(dup_keep_id0),
        "carried layout must survive sibling supersede of identical text"
    );
    assert_eq!(
        rt.core().tree.nodes.iter().find(|n| n.key.as_deref() == Some("dup-keep")).unwrap().epoch,
        dup_keep_epoch0
    );

    // Must remain pinned in the text cache across rest() too.
    rt.rest();
    assert_eq!(single_layout_id(&rt, "dup-keep"), Some(dup_keep_id0));

    // Non-memo Rebuild shrinking cell width below trunc_w must drop carried layout and truncate.
    rt.update(|s, _| s.cell_w = 24.0);
    rt.frame(DT);
    assert_eq!(rt.paint_keep_mismatches(), 0);
    let mut fresh_narrow = Runtime::new(State { tick: 1, cell_w: 24.0 }, view, (320.0, 480.0), env);
    fresh_narrow.frame(0.0);
    for i in 0..12 {
        let key = format!("cell-{i}");
        let a = rt.core().tree.nodes.iter().find(|n| n.key.as_deref() == Some(key.as_str())).unwrap();
        let b = fresh_narrow.core().tree.nodes.iter().find(|n| n.key.as_deref() == Some(key.as_str())).unwrap();
        assert!(a.elided.is_some(), "{key} must truncate when rebuilt narrower");
        assert_eq!(a.elided, b.elided);
    }
}

#[test]
fn relayout_scan_cache_gates_and_invalidates_across_rebuild() {
    #[derive(Clone)]
    struct State {
        with_extras: bool,
    }

    fn view(s: &State, _: &mut Cx<State>) -> El {
        let mut root = col()
            .key("root")
            .w_full()
            .h_full()
            .gap(4.0)
            .child(text("Plain status line").key("plain").w_full().truncate());
        if s.with_extras {
            root = root
                .child(el().key("fit_box").aspect_fit(2.0).fill(Color::WHITE))
                .child(
                    text("Message with trailing badge")
                        .key("trail_msg")
                        .w_full()
                        .wrap()
                        .trailing_on_last_line(6.0, text("12:00").key("ts")),
                );
        }
        root
    }

    let env = Env::new(true, 1.0);
    let mut rt = Runtime::new(State { with_extras: false }, view, (400.0, 300.0), env);
    rt.set_paint_keep_strict(true);
    rt.frame(0.0);
    assert_eq!((rt.core().commit.reuse.layout_scan_seeds, rt.core().commit.reuse.layout_scan_hits), (0, 0));

    // Relayout #1 seeds from NodeIndex; Relayout #2+ hits RelayoutScanCache with all flags false.
    for (idx, w) in [520.0, 440.0, 600.0].into_iter().enumerate() {
        rt.set_viewport((w, 300.0), 1.0);
        rt.frame(DT);
        assert_eq!(rt.paint_keep_mismatches(), 0);
        assert_eq!((rt.core().commit.reuse.layout_scan_seeds, rt.core().commit.reuse.layout_scan_hits), (1, idx as u64));
        let scan = rt.core().commit.reuse.layout_scan.expect("RelayoutScanCache populated");
        assert!(!scan.has_aspect_fit && !scan.has_trailing && !scan.has_auto_line_widgets);
    }

    // Rebuild introducing aspect_fit + trailing_on_last_line invalidates the cached scan and
    // re-seeds from NodeIndex even if public stats counters are mutated.
    rt.update(|s, _| s.with_extras = true);
    rt.frame(DT);
    assert!(rt.core().commit.reuse.layout_scan.is_none(), "Rebuild must clear RelayoutScanCache");
    rt.stats.rebuilds = 0;
    rt.stats.remounts = 0;
    rt.set_viewport((320.0, 240.0), 1.0);
    rt.frame(DT);
    assert_eq!(rt.paint_keep_mismatches(), 0);
    assert_eq!((rt.core().commit.reuse.layout_scan_seeds, rt.core().commit.reuse.layout_scan_hits), (2, 2));
    let scan = rt.core().commit.reuse.layout_scan.expect("RelayoutScanCache refreshed");
    assert!(scan.has_aspect_fit && scan.has_trailing && !scan.has_auto_line_widgets);

    let mut fresh = Runtime::new(State { with_extras: true }, view, (320.0, 240.0), env);
    fresh.frame(0.0);
    for key in ["fit_box", "trail_msg", "ts"] {
        let a = rect_of(&rt, key);
        let b = rect_of(&fresh, key);
        for k in 0..4 {
            assert!((a[k] - b[k]).abs() < 0.05, "{key} rect {a:?} != fresh {b:?}");
        }
    }
    // Dropping both caches forces the fused full scan without missing flags, then caches again.
    let len = rt.core().tree.nodes.len();
    rt.core_mut().tree.node_index.mark_synced_unscanned(len);
    rt.core_mut().commit.reuse.layout_scan = None;
    rt.set_viewport((360.0, 240.0), 1.0);
    rt.frame(DT);
    assert_eq!((rt.core().commit.reuse.layout_scan_seeds, rt.core().commit.reuse.layout_scan_hits), (2, 2));
    let scan = rt.core().commit.reuse.layout_scan.expect("RelayoutScanCache rescanned");
    assert!(scan.has_aspect_fit && scan.has_trailing && !scan.has_auto_line_widgets);
}
#[test]
fn steady_state_virtual_relayout_reuses_anchor_buffer_and_marks_quiet_rows() {
    fn view(_: &(), _: &mut Cx<()>) -> El {
        col()
            .key("vp")
            .size(400.0, 240.0)
            .scroll(crate::ScrollSpec::default())
            .child(
                col().key("list").w_full().growth(crate::GrowthSpec::default()).virtual_rows(
                    200,
                    24.0,
                    |_: &(), i| std::borrow::Cow::Owned(format!("r{i:03}")),
                    |_: &(), i| el().key(format!("r{i:03}")).w_full().h(24.0).child(text(format!("Row {i}"))),
                ),
            )
    }

    let mut rt = Runtime::new((), view, (400.0, 240.0), Env::new(true, 1.0));
    rt.set_paint_keep_strict(true);
    rt.frame(0.0);
    for _ in 0..8 {
        rt.frame(DT);
    }
    rt.update(|_, tx| tx.scroll_to_instant("vp", 0.0, 120.0));
    rt.frame(DT);

    // Warm one Relayout resize so the anchor String buffer is established.
    rt.set_viewport((440.0, 240.0), 1.0);
    rt.frame(DT);
    let anchor_ptr = rt.core().commit.virtuals.values().next().unwrap().anchor.as_ref().unwrap().0.as_ptr();
    let rebuilds_before = rt.stats.rebuilds;
    let relayouts_before = rt.stats.relayouts;

    for w in [480.0, 420.0, 500.0] {
        rt.set_viewport((w, 240.0), 1.0);
        rt.frame(DT);
        assert_eq!(rt.paint_keep_mismatches(), 0);
        let v = rt.core().commit.virtuals.values().next().unwrap();
        assert_eq!(v.anchor.as_ref().unwrap().0.as_ptr(), anchor_ptr, "anchor buffer must not reallocate");
    }
    assert_eq!(rt.stats.rebuilds, rebuilds_before, "steady resize must stay on Relayout");
    assert_eq!(rt.stats.relayouts, relayouts_before + 3);
    let list_idx = rt.core().tree.nodes.iter().position(|n| n.key.as_deref() == Some("list")).unwrap();
    let mounted_rows: Vec<_> = rt.core().tree.nodes.iter().filter(|n| n.parent() == Some(list_idx)).collect();
    assert!(!mounted_rows.is_empty() && mounted_rows.iter().all(|n| n.virtual_mount()));
}
