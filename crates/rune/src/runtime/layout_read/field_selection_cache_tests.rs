#[allow(unused_imports)]
use crate::runtime::paint::PaintSlotExt as _;
use std::cell::{Cell, RefCell};
use std::ops::Range;
use std::rc::Rc;
use std::time::Duration;

use super::field_selection_of;
use super::selection_rects::{FieldLayoutId, take_field_selection_range_queries};
use crate::text::{
    BrokenParagraph, CaretSide, CaretStop, FontConfig, LineEnd, MeasuredLine, MeasuredText,
    TextLayout, TextMeasureRequest, TextMeasurer, TextSystem, VisualCluster,
};
use crate::{
    App, AppSpec, Cx, Direction, El, Env, FieldMenuRequest, Ime, Key, KeyEvent, Runtime,
    ScrollSpec, TextEdit, TextStyle, Tx, col, el, memo, text, text_input,
};

const INTER: &[u8] = include_bytes!("../../../assets/Inter-Regular.ttf");
const PLEX: &[u8] = include_bytes!("../../../assets/IBMPlexMono-Regular.ttf");

fn embedded_text() -> TextSystem {
    TextSystem::new(&[INTER, PLEX], ("Inter", "IBM Plex Mono"))
}

fn bits(boxes: &[[f32; 4]]) -> Vec<[u32; 4]> {
    boxes.iter().map(|b| b.map(f32::to_bits)).collect()
}

fn assert_cached_parity<S: 'static>(rt: &Runtime<S>, label: &str) {
    let core = rt.core();
    let expected = core.field_selection_boxes_uncached(&core.tree.nodes);
    let actual = core.field_selection_boxes_in(&core.tree.nodes);
    match (&expected, &actual) {
        (None, None) => {}
        (Some((ep, eb)), Some((ap, ab))) => {
            assert_eq!(&**ap, &**ep, "{label}: cached path mismatch");
            assert_eq!(bits(ab), bits(eb), "{label}: cached boxes differ (0-ULP)");
        }
        _ => panic!("{label}: cached presence mismatch ({expected:?} vs {actual:?})"),
    }
}

fn assert_seen_parity<S: 'static>(rt: &Runtime<S>, seen: &[[f32; 4]], key: &str, label: &str) {
    assert_cached_parity(rt, label);
    let core = rt.core();
    let expected = core.field_selection_boxes_uncached(&core.tree.nodes);
    assert_eq!(bits(seen), bits(field_selection_of(&expected, key)), "{label}: 0-ULP mismatch");
}

fn seen_boxes_rc<S: 'static>(rt: &Runtime<S>) -> Rc<[[f32; 4]]> {
    rt.core()
        .commit
        .layout_seen
        .rects
        .field_selection
        .as_ref()
        .map(|(_, b)| Rc::clone(b))
        .expect("expected active rects.field_selection")
}

fn has_cache<S: 'static>(rt: &Runtime<S>) -> bool {
    rt.core().commit.layout_seen.field_selection_cache.borrow().is_some()
}

fn paragraph_layout_id<S: 'static>(rt: &Runtime<S>, key: &str) -> std::num::NonZeroU64 {
    let node = rt.core().tree.nodes.iter().find(|n| n.named(key)).expect("named node");
    match node.text_layout() {
        Some(TextLayout::Paragraphs(p)) => p.id(),
        _ => panic!("expected ParagraphLayout for {key:?}"),
    }
}

fn single_layout_rc<S: 'static>(rt: &Runtime<S>, key: &str) -> Rc<BrokenParagraph> {
    let node = rt.core().tree.nodes.iter().find(|n| n.named(key)).expect("named node");
    match node.text_layout() {
        Some(TextLayout::Single(l)) => Rc::clone(l),
        _ => panic!("expected Single layout for {key:?}"),
    }
}

fn elem_single_scroll<S: 'static>(rt: &Runtime<S>, key: &str) -> f32 {
    rt.elements()
        .into_iter()
        .find(|e| e.key.as_deref() == Some(key))
        .expect("named element")
        .single_line_scroll
}

fn init_without_bg_fill<S: 'static>(rt: &mut Runtime<S>) {
    rt.commit(&Tx::default());
    let _ = rt.core_mut().scene.frame();
    let _ = rt.core_mut().step_scroll(0.0);
    rt.core_mut().paint.keep.or_insert().off_once = true;
    rt.build();
}

fn settle_frames<S: 'static>(rt: &mut Runtime<S>, max_frames: usize, label: &str) {
    let mut settled = false;
    for _ in 0..max_frames {
        if !rt.frame(1.0 / 60.0) {
            settled = true;
            break;
        }
    }
    assert!(settled, "{label}: frame transitions must settle within {max_frames} frames");
}

#[test]
fn unchanged_frames_and_unrelated_commits_skip_range_queries_and_keep_unclipped_boxes() {
    struct State {
        edit: TextEdit,
        tick: u32,
        views: Cell<usize>,
        memo_builds: Cell<usize>,
        seen: RefCell<Vec<[f32; 4]>>,
    }
    fn view(s: &State, cx: &mut Cx<State>) -> El {
        s.views.set(s.views.get() + 1);
        let style = TextStyle::new(14.0, 400.0).lh(20.0);
        let bar = memo("sel-bar", 0u32, || {
            s.memo_builds.set(s.memo_builds.get() + 1);
            let boxes = cx.field_selection_rects("editor");
            let count = boxes.len();
            *s.seen.borrow_mut() = boxes;
            text(format!("boxes:{count}")).font(style)
        });
        col()
            .size(300.0, 160.0)
            .child(bar)
            .child(text(format!("tick:{}", s.tick)).key("tick").font(style))
            .child(
                col().key("scroller").size(260.0, 80.0).scroll(ScrollSpec { stick_bottom: false })
                    .child(
                        text_input(&s.edit, style).key("editor").w(240.0)
                            .on_edit(|s: &mut State| &mut s.edit),
                    ),
            )
    }

    let doc = (0..30).map(|i| format!("row {i:02} alpha beta")).collect::<Vec<_>>().join("\n");
    let mut edit = TextEdit::new(doc);
    let len = edit.text.len();
    edit.focused = true;
    edit.set_selection(0, len);

    let mut rt = Runtime::with_text(
        State { edit, tick: 0, views: Cell::new(0), memo_builds: Cell::new(0), seen: RefCell::new(Vec::new()) },
        view, (300.0, 160.0), Env::new(true, 1.0), embedded_text(),
    );
    rt.frame(0.0);
    let _ = rt.frame(1.0 / 60.0);

    let initial = rt.state.seen.borrow().clone();
    assert_eq!(initial.len(), 30, "all 30 lines must remain unclipped: {initial:?}");
    assert!(initial.iter().any(|b| b[1] > 180.0), "offscreen boxes must be preserved");
    assert!(has_cache(&rt));
    assert_seen_parity(&rt, &initial, "editor", "initial unclipped");

    // 10 unchanged frames do 0 range queries and return false.
    let (commits0, views0, memo0) = (rt.stats.commits, rt.state.views.get(), rt.state.memo_builds.get());
    let _ = take_field_selection_range_queries();
    for i in 0..10 {
        assert!(!rt.frame(1.0 / 60.0), "idle frame {i} must return false");
    }
    assert_eq!(take_field_selection_range_queries(), 0);
    assert_eq!((rt.stats.commits, rt.state.views.get(), rt.state.memo_builds.get()), (commits0, views0, memo0));

    // Unrelated commits do 0 range queries and keep the memo cached.
    for _ in 0..3 {
        rt.update(|s, _| s.tick += 1);
        rt.frame(1.0 / 60.0);
    }
    assert_eq!(take_field_selection_range_queries(), 0);
    assert_eq!(rt.state.memo_builds.get(), memo0);
    assert_seen_parity(&rt, &rt.state.seen.borrow(), "editor", "after unrelated commits");

    // flush_cold and shrink_tables keep the cache while boxes are shared with rects.field_selection.
    rt.core_mut().commit.layout_seen.flush_cold();
    rt.core_mut().commit.layout_seen.shrink_tables();
    assert!(has_cache(&rt));
    let _ = take_field_selection_range_queries();
    assert!(!rt.frame(1.0 / 60.0));
    assert_eq!(take_field_selection_range_queries(), 0);
}

#[test]
fn extension_threshold_drift_scroll_resize_dpr_zoom_and_style_match_uncached() {
    struct State {
        multi: TextEdit,
        single: TextEdit,
        watch: &'static str,
        font_size: f32,
        line_h: f32,
        zoom: f32,
        views: Cell<usize>,
        seen: RefCell<Vec<[f32; 4]>>,
    }
    fn view(s: &State, cx: &mut Cx<State>) -> El {
        cx.zoom(s.zoom);
        s.views.set(s.views.get() + 1);
        *s.seen.borrow_mut() = cx.field_selection_rects(s.watch);
        let style = TextStyle::new(s.font_size, 400.0).lh(s.line_h);
        col().w_full().h_full().child(
            col().key("scroller").w_full().h(120.0).scroll(ScrollSpec { stick_bottom: false }).child(
                col().w_full()
                    .child(text_input(&s.multi, style).key("multi").w_full().on_edit(|s: &mut State| &mut s.multi))
                    .child(text_input(&s.single, style).single_line().key("single").size(90.0, 28.0).on_edit(|s: &mut State| &mut s.single))
                    .child(el().w_full().h(400.0)),
            ),
        )
    }

    let mut multi = TextEdit::new("alpha beta gamma delta epsilon zeta eta theta iota kappa");
    multi.focused = true;
    multi.set_selection(0, 5);
    let mut single = TextEdit::new("a very long single line string that overflows the narrow field width");
    single.set_selection(0, 5);

    let mut rt = Runtime::with_text(
        State { multi, single, watch: "multi", font_size: 14.0, line_h: 20.0, zoom: 1.0, views: Cell::new(0), seen: RefCell::new(Vec::new()) },
        view, (320.0, 240.0), Env::new(true, 2.0), embedded_text(),
    );
    rt.frame(0.0);
    let _ = rt.frame(1.0 / 60.0);
    assert_seen_parity(&rt, &rt.state.seen.borrow(), "multi", "baseline");

    // 1-byte endpoint extension issues exactly 1 range query.
    rt.update(|s, _| s.multi.set_selection(0, 6));
    let _ = take_field_selection_range_queries();
    rt.frame(1.0 / 60.0);
    assert_eq!(take_field_selection_range_queries(), 1, "1-byte extension must query once");
    assert_seen_parity(&rt, &rt.state.seen.borrow(), "multi", "1-byte extension");

    // Sub-threshold 0.3 pt drift: no re-run, unmoved_seen stamped, unshared bytes counted, 0-query idle follow-up.
    let (views0, commits0) = (rt.state.views.get(), rt.stats.commits);
    let seen_rc0 = seen_boxes_rc(&rt);
    let bytes_shared = rt.core().commit.layout_seen.estimated_bytes();
    rt.update_if(|_, tx| { tx.scroll_to_instant("scroller", 0.0, 0.3); false });
    let _ = take_field_selection_range_queries();
    rt.frame(1.0 / 60.0);
    assert_eq!((rt.state.views.get(), rt.stats.commits), (views0, commits0));
    assert!(Rc::ptr_eq(&seen_boxes_rc(&rt), &seen_rc0));
    assert!(rt.core().commit.layout_seen.field_selection_cache.borrow().as_ref()
        .is_some_and(|c| c.unmoved_seen.is_some() && !Rc::ptr_eq(&c.boxes, &seen_rc0)));
    assert!(rt.core().commit.layout_seen.estimated_bytes() > bytes_shared);
    assert_cached_parity(&rt, "0.3 pt drift");

    let _ = take_field_selection_range_queries();
    let _ = rt.frame(1.0 / 60.0);
    assert_eq!(take_field_selection_range_queries(), 0, "idle follow-up after 0.3 pt drift must do 0 queries");
    assert_eq!(rt.state.views.get(), views0);

    // flush_cold drops unshared cache while keeping the baseline in rects.field_selection.
    rt.core_mut().commit.layout_seen.flush_cold();
    assert!(!has_cache(&rt));
    assert!(Rc::ptr_eq(&seen_boxes_rc(&rt), &seen_rc0));

    // Second 0.3 pt drift (0.6 pt cumulative > 0.5 pt) wakes view.
    rt.update_if(|_, tx| { tx.scroll_to_instant("scroller", 0.0, 0.6); false });
    rt.frame(1.0 / 60.0);
    assert!(rt.state.views.get() > views0, "0.6 pt cumulative drift must wake view");
    assert_seen_parity(&rt, &rt.state.seen.borrow(), "multi", "0.6 pt cumulative drift");

    // Vertical scroll.
    let y_before = rt.state.seen.borrow()[0][1];
    rt.update_if(|_, tx| { tx.scroll_to_instant("scroller", 0.0, 48.0); false });
    rt.frame(1.0 / 60.0);
    assert!((rt.state.seen.borrow()[0][1] - (y_before - 47.4)).abs() < 0.05);
    assert_seen_parity(&rt, &rt.state.seen.borrow(), "multi", "vertical scroll");

    // Viewport width rewrap.
    rt.update(|s, tx| {
        tx.scroll_to_instant("scroller", 0.0, 0.0);
        let len = s.multi.text.len();
        s.multi.set_selection(0, len);
    });
    rt.set_viewport((100.0, 240.0), 2.0);
    rt.frame(1.0 / 60.0);
    assert!(rt.state.seen.borrow().len() >= 2);
    assert_cached_parity(&rt, "viewport width rewrap");

    // DPR change.
    rt.set_viewport((220.0, 240.0), 1.5);
    rt.frame(1.0 / 60.0);
    assert_cached_parity(&rt, "DPR change");

    // Cx::zoom change.
    rt.update(|s, _| s.zoom = 1.25);
    rt.frame(1.0 / 60.0);
    rt.frame(1.0 / 60.0);
    assert_cached_parity(&rt, "Cx::zoom change");

    // TextStyle size/lh change.
    let h_before = rt.state.seen.borrow()[0][3];
    rt.update(|s, _| { s.zoom = 1.0; s.font_size = 22.0; s.line_h = 30.0; });
    rt.frame(1.0 / 60.0);
    rt.frame(1.0 / 60.0);
    assert!(rt.state.seen.borrow()[0][3] > h_before);
    assert_cached_parity(&rt, "TextStyle size/lh change");

    // Single-line horizontal scroll.
    rt.update(|s, _| {
        s.font_size = 14.0;
        s.line_h = 20.0;
        s.multi.focused = false;
        s.single.focused = true;
        s.watch = "single";
        let end = s.single.text.len();
        s.single.set_selection(end - 10, end);
    });
    rt.frame(1.0 / 60.0);
    rt.frame(1.0 / 60.0);
    assert!(elem_single_scroll(&rt, "single") > 10.0);
    assert_seen_parity(&rt, &rt.state.seen.borrow(), "single", "single-line scrolled end");

    // `single_line_offset` tracks the active caret (`focus`), so return the caret to byte 0
    // first before restoring the forward `0..6` selection within the `90 pt` field.
    rt.update(|s, _| s.single.set_caret(0));
    rt.frame(1.0 / 60.0);
    rt.update(|s, _| s.single.set_selection(0, 6));
    rt.frame(1.0 / 60.0);
    rt.frame(1.0 / 60.0);
    assert_eq!(elem_single_scroll(&rt, "single"), 0.0);
    assert_seen_parity(&rt, &rt.state.seen.borrow(), "single", "single-line scrolled start");
}

#[test]
fn deferred_paragraph_fill_stays_in_place_and_invalidates_cache() {
    struct State { edit: TextEdit, seen: RefCell<Vec<[f32; 4]>> }
    fn view(s: &State, cx: &mut Cx<State>) -> El {
        *s.seen.borrow_mut() = cx.field_selection_rects("editor");
        col().size(520.0, 260.0).child(
            text_input(&s.edit, TextStyle::new(14.0, 400.0).lh(20.0))
                .key("editor").w(480.0).on_edit(|s: &mut State| &mut s.edit),
        )
    }

    let doc = (0..1_200)
        .map(|i| format!("line {i:04}: AVATAR To Wa 0123456789"))
        .collect::<Vec<_>>()
        .join("\n");
    let first_end = doc.find('\n').expect("newline");
    let mut edit = TextEdit::new(doc);
    edit.focused = true;
    edit.set_selection(0, first_end);

    let mut rt = Runtime::with_text(
        State { edit, seen: RefCell::new(Vec::new()) },
        view, (520.0, 260.0), Env::new(true, 1.0), embedded_text(),
    );
    init_without_bg_fill(&mut rt);
    rt.invalidate();
    init_without_bg_fill(&mut rt);
    assert!(has_cache(&rt));

    let (id_before, id_after) = {
        let core = rt.core_mut();
        let idx = core.tree.nodes.iter().position(|n| n.named("editor")).expect("editor node");
        let mut pl = match core.tree.nodes[idx].take_text_layout() {
            Some(TextLayout::Paragraphs(p)) => p,
            _ => panic!("expected ParagraphLayout"),
        };
        assert!(pl.waiting(), "1,200-line editor must retain waiting paragraphs");
        let (ptr_before, id_before) = (Rc::as_ptr(&pl), pl.id());
        let moved = core.text.fill_paragraphs_in_place(&mut pl, Duration::MAX, (0.0, f32::INFINITY), f32::INFINITY);
        assert!(moved.is_some());
        assert_eq!(Rc::as_ptr(&pl), ptr_before, "cache must not hold Rc/Weak blocking in-place fill");
        assert!(!pl.waiting());
        let id_after = pl.id();
        core.tree.nodes[idx].set_text_layout(Some(TextLayout::Paragraphs(pl)));
        (id_before, id_after)
    };
    assert!(id_after > id_before, "fill_paragraphs_in_place must advance ParagraphLayout::id()");

    let _ = take_field_selection_range_queries();
    let _ = rt.frame(1.0 / 60.0);
    assert_eq!(take_field_selection_range_queries(), 1);
    assert!(rt.core().commit.layout_seen.field_selection_cache.borrow().as_ref()
        .is_some_and(|c| c.layout_id == FieldLayoutId::Paragraphs(id_after)));
    assert_cached_parity(&rt, "after deferred fill");

    let _ = take_field_selection_range_queries();
    assert!(!rt.frame(1.0 / 60.0));
    assert_eq!(take_field_selection_range_queries(), 0);
}

#[test]
fn multi_caret_conceal_replace_bidi_preedit_focus_menu_secure_and_custom_measurer() {
    struct FieldState {
        edit: TextEdit,
        other: TextEdit,
        conceal: Vec<Range<usize>>,
        replacements: Vec<(Range<usize>, String)>,
        rtl_parent: bool,
        byte_order: bool,
        watch: bool,
        seen: RefCell<Vec<[f32; 4]>>,
    }
    fn field_view(s: &FieldState, cx: &mut Cx<FieldState>) -> El {
        if s.watch { *s.seen.borrow_mut() = cx.field_selection_rects("field"); }
        let style = TextStyle::new(14.0, 400.0).lh(20.0);
        let mut inp = text_input(&s.edit, style).key("field").w_full().on_edit(|s: &mut FieldState| &mut s.edit);
        if !s.conceal.is_empty() { inp = inp.conceal(s.conceal.clone()); }
        if !s.replacements.is_empty() { inp = inp.replace_ranges(s.replacements.clone()); }
        if s.byte_order { inp = inp.text_byte_order(true); }
        let mut root = col().size(360.0, 240.0);
        if s.rtl_parent { root = root.dir(Direction::Rtl); }
        root.child(inp).child(text_input(&s.other, style).key("other").w_full().on_edit(|s: &mut FieldState| &mut s.other))
    }

    // 1. Multi-caret (unsorted insertion order exercises sort_unstable).
    let mut edit = TextEdit::new("alpha\nbeta\ngamma");
    edit.focused = true;
    edit.set_selection(12, 14);
    assert!(edit.add_selection(1, 3));
    assert!(edit.add_selection(7, 9));
    let mut rt = Runtime::with_text(
        FieldState {
            edit, other: TextEdit::new("second field"), conceal: Vec::new(),
            replacements: Vec::new(), rtl_parent: false, byte_order: false,
            watch: true, seen: RefCell::new(Vec::new()),
        },
        field_view, (360.0, 240.0), Env::new(true, 1.0), embedded_text(),
    );
    rt.frame(0.0);
    let _ = rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.seen.borrow().len(), 3);
    assert_seen_parity(&rt, &rt.state.seen.borrow(), "field", "multi-caret");
    let _ = take_field_selection_range_queries();
    assert!(!rt.frame(1.0 / 60.0));
    assert_eq!(take_field_selection_range_queries(), 0);

    // 2. El::conceal (visible, fully concealed clears cache, then cleared).
    rt.update(|s, _| {
        s.edit = TextEdit::new("**bold** text");
        s.edit.focused = true;
        s.edit.set_selection(0, 8);
        s.conceal = vec![0..2, 6..8];
    });
    rt.frame(1.0 / 60.0);
    assert_cached_parity(&rt, "conceal active");
    rt.update(|s, _| s.edit.set_selection(0, 2));
    rt.frame(1.0 / 60.0);
    assert!(rt.state.seen.borrow().is_empty() && !has_cache(&rt));
    rt.update(|s, _| { s.conceal.clear(); s.edit.set_selection(0, 8); });
    rt.frame(1.0 / 60.0);
    assert_cached_parity(&rt, "conceal cleared");

    // 3. El::replace_ranges.
    rt.update(|s, _| {
        s.edit = TextEdit::new("hi :wave: ok");
        s.edit.focused = true;
        s.edit.set_selection(0, 12);
        s.replacements = vec![(3..9, "W".to_owned())];
    });
    rt.frame(1.0 / 60.0);
    assert_cached_parity(&rt, "replace_ranges");
    // Let the default 0.3 s SETTLE height spring from the 3-line -> 1-line edit finish.
    settle_frames(&mut rt, 180, "replace_ranges");
    let _ = take_field_selection_range_queries();
    assert!(!rt.frame(1.0 / 60.0));
    assert_eq!(take_field_selection_range_queries(), 0);

    // 4. RTL/bidi + text_byte_order(true).
    rt.update(|s, _| {
        s.replacements.clear();
        s.rtl_parent = true;
        s.byte_order = true;
        s.edit = TextEdit::new("مرحبا hello بالعالم");
        s.edit.focused = true;
        s.edit.set_selection(0, "مرحبا".len());
    });
    rt.frame(1.0 / 60.0);
    assert_cached_parity(&rt, "rtl byte_order");
    settle_frames(&mut rt, 180, "rtl byte_order");
    let _ = take_field_selection_range_queries();
    assert!(!rt.frame(1.0 / 60.0));
    assert_eq!(take_field_selection_range_queries(), 0);

    // 5. Ime::Preedit clears cache; clearing preedit restores parity.
    rt.update(|s, _| {
        s.rtl_parent = false;
        s.byte_order = false;
        s.edit = TextEdit::new("compose here");
        s.edit.focused = true;
        s.edit.set_selection(0, 7);
    });
    rt.frame(1.0 / 60.0);
    assert!(has_cache(&rt));
    rt.ime(Ime::Preedit("a".into(), Some((0, 1)), Vec::new()));
    rt.frame(1.0 / 60.0);
    assert!(rt.state.seen.borrow().is_empty() && !has_cache(&rt));
    rt.ime(Ime::Preedit(String::new(), None, Vec::new()));
    rt.frame(1.0 / 60.0);
    assert_cached_parity(&rt, "after preedit");

    // 6. Focus switch + unwatch cache drop.
    rt.update(|s, _| { s.edit.focused = false; s.other.focused = true; s.other.set_selection(0, 0); });
    rt.frame(1.0 / 60.0);
    assert!(rt.state.seen.borrow().is_empty() && !has_cache(&rt));
    rt.update(|s, _| { s.other.focused = false; s.edit.focused = true; s.edit.set_selection(0, 7); });
    rt.frame(1.0 / 60.0);
    assert!(has_cache(&rt));
    rt.update(|s, _| s.watch = false);
    rt.frame(1.0 / 60.0);
    assert!(!has_cache(&rt) && rt.core().commit.layout_seen.rects.field_selection.is_none());

    // 7. TextEdit::secure() hidden and revealed stay empty and uncached.
    rt.update(|s, _| {
        s.watch = true;
        s.edit = TextEdit::new("topsecret").secure();
        s.edit.focused = true;
        s.edit.set_selection(0, 5);
    });
    rt.frame(1.0 / 60.0);
    assert!(rt.state.seen.borrow().is_empty() && !has_cache(&rt));
    rt.update(|s, _| s.edit.set_revealed(true));
    rt.frame(1.0 / 60.0);
    assert!(rt.state.seen.borrow().is_empty() && !has_cache(&rt));

    // 8. Held in-window field menu keeps selection rects, parity, and 0 idle queries.
    struct MenuState { edit: TextEdit, menu: Option<FieldMenuRequest>, rects: RefCell<Vec<[f32; 4]>> }
    fn menu_view(s: &MenuState, cx: &mut Cx<MenuState>) -> El {
        *s.rects.borrow_mut() = cx.field_selection_rects("field");
        let mut root = col().size(400.0, 260.0).child(
            text_input(&s.edit, TextStyle::new(14.0, 400.0)).key("field").single_line()
                .size(200.0, 32.0).on_edit(|s: &mut MenuState| &mut s.edit),
        );
        if let Some(req) = &s.menu {
            root = root.child(
                col().key("field-menu").role("menu").focus_group().absolute(req.point().x, req.point().y)
                    .modal_tx(true, |s: &mut MenuState, tx: &mut Tx| { s.menu = None; tx.resolve_field_menu(None); })
                    .child(el().key("fm-copy").role("menuitem").size(100.0, 24.0).focusable(true)),
            );
        }
        root
    }
    let spec = AppSpec::new("field-sel-cache-menu", (400.0, 260.0), || MenuState {
        edit: TextEdit::new("hello world menu"), menu: None, rects: RefCell::new(Vec::new()),
    }, menu_view);
    let mut mrt = App::new(spec)
        .on_field_menu(|s: &mut MenuState, req: FieldMenuRequest, _| s.menu = Some(req))
        .headless_runtime((400.0, 260.0), Env::new(true, 1.0));
    mrt.core_mut().host.force_field_menu_fallback = true;
    mrt.window_focus(true);
    mrt.frame(0.0);
    mrt.update(|_, tx| tx.focus("field", false));
    mrt.frame(0.0);
    mrt.update(|s, _| s.edit.set_selection(0, 5));
    mrt.frame(0.0);
    mrt.frame(0.0);
    mrt.key(KeyEvent::from(Key::ContextMenu));
    mrt.frame(0.0);
    mrt.frame(0.0);
    let info = mrt.elements().into_iter().find(|e| e.key.as_deref() == Some("field")).expect("field");
    assert!(!info.focused && mrt.state.rects.borrow().len() == 1);
    assert_seen_parity(&mrt, &mrt.state.rects.borrow(), "field", "held field menu");
    let _ = take_field_selection_range_queries();
    let _ = mrt.frame(1.0 / 60.0);
    assert_eq!(take_field_selection_range_queries(), 0);

    // 9. Custom TextMeasurer (TextLayout::Custom) bypasses caching and keeps 0-ULP parity.
    struct FixedGridMeasurer { cell_w: f32, line_h: f32 }
    impl TextMeasurer for FixedGridMeasurer {
        fn layout(&self, req: &TextMeasureRequest<'_>) -> Option<MeasuredText> {
            let s = req.display;
            let (mut x, mut clusters) = (0.0f32, Vec::new());
            let mut carets = vec![CaretStop { byte: 0, side: CaretSide::Downstream, x: 0.0 }];
            for (start, ch) in s.char_indices() {
                let end = start + ch.len_utf8();
                clusters.push(VisualCluster { bytes: start..end, x: x..(x + self.cell_w) });
                x += self.cell_w;
                carets.push(CaretStop { byte: end, side: CaretSide::Downstream, x });
            }
            Some(MeasuredText {
                lines: vec![MeasuredLine {
                    bytes: 0..s.len(), end: LineEnd::EndOfText, top: 0.0, height: self.line_h,
                    baseline: self.line_h * 0.8, advance: x, full_advance: x, clusters, carets,
                }],
            })
        }
    }
    struct CustomState { edit: TextEdit, seen: RefCell<Vec<[f32; 4]>> }
    fn custom_view(s: &CustomState, cx: &mut Cx<CustomState>) -> El {
        *s.seen.borrow_mut() = cx.field_selection_rects("custom");
        col().size(300.0, 80.0).child(
            text_input(&s.edit, TextStyle::new(14.0, 400.0).lh(20.0)).single_line()
                .key("custom").size(200.0, 28.0).on_edit(|s: &mut CustomState| &mut s.edit),
        )
    }
    let mut cedit = TextEdit::new("hello world");
    cedit.focused = true;
    cedit.set_selection(1, 4);
    let custom_text = TextSystem::with_config(
        FontConfig::new().system_fonts(false).measurer(Rc::new(FixedGridMeasurer { cell_w: 10.0, line_h: 20.0 })),
    );
    let mut crt = Runtime::with_text(
        CustomState { edit: cedit, seen: RefCell::new(Vec::new()) },
        custom_view, (300.0, 80.0), Env::new(true, 1.0), custom_text,
    );
    crt.frame(0.0);
    let _ = crt.frame(1.0 / 60.0);
    let is_custom = crt.core().tree.nodes.iter().find(|n| n.named("custom"))
        .and_then(|n| n.text_layout()).is_some_and(|l| matches!(l, TextLayout::Custom(_)));
    assert!(is_custom && !has_cache(&crt));
    assert_seen_parity(&crt, &crt.state.seen.borrow(), "custom", "custom measurer");
    let _ = take_field_selection_range_queries();
    let _ = crt.frame(1.0 / 60.0);
    assert!(take_field_selection_range_queries() >= 1);
}

#[test]
fn layout_id_advance_with_bit_identical_rects_skips_rerun_and_followup_queries() {
    // Part A: real viewport-width reflow advances ParagraphLayout::id() while line 1 is bit-identical.
    struct ParaState { edit: TextEdit, views: Cell<usize>, seen: RefCell<Vec<[f32; 4]>> }
    fn para_view(s: &ParaState, cx: &mut Cx<ParaState>) -> El {
        s.views.set(s.views.get() + 1);
        *s.seen.borrow_mut() = cx.field_selection_rects("editor");
        col().w_full().h_full().child(
            col().key("scroller").w_full().h_full().scroll(ScrollSpec { stick_bottom: false }).child(
                col().w_full()
                    .child(text_input(&s.edit, TextStyle::new(14.0, 400.0).lh(20.0)).key("editor").w_full().on_edit(|s: &mut ParaState| &mut s.edit))
                    .child(el().w_full().h(400.0)),
            ),
        )
    }
    let mut edit = TextEdit::new(format!("short\n{}", "word ".repeat(40)));
    edit.focused = true;
    edit.set_selection(0, 5);
    let mut prt = Runtime::with_text(
        ParaState { edit, views: Cell::new(0), seen: RefCell::new(Vec::new()) },
        para_view, (420.0, 240.0), Env::new(true, 1.0), embedded_text(),
    );
    prt.frame(0.0);
    let _ = prt.frame(1.0 / 60.0);
    let (pid0, pseen0, pviews0) = (paragraph_layout_id(&prt, "editor"), seen_boxes_rc(&prt), prt.state.views.get());

    prt.set_viewport((260.0, 240.0), 1.0);
    prt.frame(1.0 / 60.0);
    assert!(paragraph_layout_id(&prt, "editor") > pid0, "reflow must advance ParagraphLayout::id()");
    assert_eq!(prt.state.views.get(), pviews0, "bit-identical reflow must not re-run view");
    assert!(Rc::ptr_eq(&seen_boxes_rc(&prt), &pseen0), "rects.field_selection must stay on prior Rc");
    assert_seen_parity(&prt, &prt.state.seen.borrow(), "editor", "post-reflow bit-identical");

    let _ = take_field_selection_range_queries();
    for _ in 0..4 {
        let _ = prt.frame(1.0 / 60.0);
    }
    assert_eq!(take_field_selection_range_queries(), 0, "4 follow-up frames must do 0 range queries");
    assert_eq!(prt.state.views.get(), pviews0);

    prt.update_if(|_, tx| { tx.scroll_to_instant("scroller", 0.0, 4.0); false });
    prt.frame(1.0 / 60.0);
    assert!(prt.state.views.get() > pviews0, "subsequent > 0.5 pt move must wake view");
    assert_seen_parity(&prt, &prt.state.seen.borrow(), "editor", "post-reflow scroll wake");

    // Part B: Single layout_id advances (restamp) with bit-identical rects, then with 0.3 pt drift (unmoved_seen).
    struct SingleState { edit: TextEdit, views: Cell<usize>, seen: RefCell<Vec<[f32; 4]>> }
    fn single_view(s: &SingleState, cx: &mut Cx<SingleState>) -> El {
        s.views.set(s.views.get() + 1);
        *s.seen.borrow_mut() = cx.field_selection_rects("single");
        col().size(300.0, 120.0).child(
            col().key("scroller").size(300.0, 120.0).scroll(ScrollSpec { stick_bottom: false }).child(
                col().w_full()
                    .child(text_input(&s.edit, TextStyle::new(14.0, 400.0).lh(20.0)).single_line().key("single").size(220.0, 28.0).on_edit(|s: &mut SingleState| &mut s.edit))
                    .child(el().w_full().h(300.0)),
            ),
        )
    }
    let mut sedit = TextEdit::new("hello world");
    sedit.focused = true;
    sedit.set_selection(0, 5);
    let mut srt = Runtime::with_text(
        SingleState { edit: sedit, views: Cell::new(0), seen: RefCell::new(Vec::new()) },
        single_view, (300.0, 120.0), Env::new(true, 1.0), embedded_text(),
    );
    srt.frame(0.0);
    let _ = srt.frame(1.0 / 60.0);
    let (sviews0, sseen0) = (srt.state.views.get(), seen_boxes_rc(&srt));
    let bp = single_layout_rc(&srt, "single");
    let sid0 = srt.core().text.layout_id(&bp).expect("stamped single layout");
    srt.core_mut().text.restamp_for_test(&bp);
    assert!(srt.core().text.layout_id(&bp).expect("restamped") > sid0);

    let _ = take_field_selection_range_queries();
    assert!(!srt.frame(1.0 / 60.0));
    assert_eq!(take_field_selection_range_queries(), 1);
    assert_eq!(srt.state.views.get(), sviews0);
    assert!(Rc::ptr_eq(&seen_boxes_rc(&srt), &sseen0));
    for _ in 0..4 {
        assert!(!srt.frame(1.0 / 60.0));
    }
    assert_eq!(take_field_selection_range_queries(), 0);
    assert_eq!(srt.state.views.get(), sviews0);

    // Apply 0.3 pt drift first so origin is already shifted, then advance layout_id: exercises unmoved_seen.
    srt.update_if(|_, tx| { tx.scroll_to_instant("scroller", 0.0, 0.3); false });
    let _ = srt.frame(1.0 / 60.0);
    assert_eq!(srt.state.views.get(), sviews0);
    srt.core_mut().text.restamp_for_test(&bp);
    let _ = take_field_selection_range_queries();
    let _ = srt.frame(1.0 / 60.0);
    assert_eq!(take_field_selection_range_queries(), 1);
    assert_eq!(srt.state.views.get(), sviews0);
    assert!(Rc::ptr_eq(&seen_boxes_rc(&srt), &sseen0));
    assert!(srt.core().commit.layout_seen.field_selection_cache.borrow().as_ref()
        .is_some_and(|c| c.unmoved_seen.is_some() && !Rc::ptr_eq(&c.boxes, &sseen0)));
    for _ in 0..4 {
        let _ = srt.frame(1.0 / 60.0);
    }
    assert_eq!(take_field_selection_range_queries(), 0);
    assert_eq!(srt.state.views.get(), sviews0);

    srt.update_if(|_, tx| { tx.scroll_to_instant("scroller", 0.0, 0.8); false });
    srt.frame(1.0 / 60.0);
    assert!(srt.state.views.get() > sviews0);
    assert_seen_parity(&srt, &srt.state.seen.borrow(), "single", "post-restamp scroll wake");
}
