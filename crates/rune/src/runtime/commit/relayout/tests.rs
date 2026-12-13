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