//! Debug builds' check of `Tx::live_only` handlers: what its warning names, and hover rows,
//! whose paint changes without a commit, that it must not flag.
use super::*;
use crate::{Cx, El, Env, Key, Mods, col, el, row, text};

/// Which side copies, as a diff's code cells track it: rows on the old side and the new.
#[derive(Clone, Copy, PartialEq, Debug)]
enum Side { Old, New }

struct Rows {
    copy: Side,
    hovered: Vec<usize>,
    changes: usize,
    /// `on_selection_change` calls, which the view shows.
    selections: usize,
}

const ROW_H: f32 = 20.0;

fn side(i: usize) -> Side { if i % 4 == 3 { Side::Old } else { Side::New } }

/// Rows with hover paint whose code cell tracks the hovered side: it calls `Tx::live_only` on
/// the branch that changes nothing, and the copy side picks which rows' text is selectable.
fn rows_view(s: &Rows, _: &mut Cx<Rows>) -> El {
    let rows = (0..24).map(|i| {
        let side = side(i);
        let copy = s.copy == side;
        let mut t = text(format!("let value_{i} = compute({i});")).key("text");
        if copy { t = t.selectable(true).selection_color(Color::WHITE); }
        let code = col().key("code").grow(1.0).min_h(ROW_H).child(t).on_hover_change(move |s: &mut Rows, inside, tx: &mut Tx| {
            if inside { s.hovered.push(i) } else { s.hovered.retain(|&h| h != i) }
            if inside && s.copy != side { s.copy = side; s.changes += 1; } else { tx.live_only(); }
        });
        row().key(format!("r{i}")).w_full().min_h(ROW_H)
            .fill(if copy { Color::BLACK } else { Color::TRANSPARENT })
            .hover(Color::WHITE.alpha(0.06)).hover_group()
            .child(el().key("gutter").w(40.0).h(ROW_H).child(text(i.to_string()).key("n").group_color(Color::WHITE)))
            .child(code)
    });
    col().w_full().h_full().scroll(ScrollSpec { stick_bottom: false })
        .child(text(format!("{} selections", s.selections)).key("selections"))
        .child(col().key("rows").w_full().selection_group(true).children(rows)
            .on_selection_change(|s: &mut Rows, _, _| s.selections += 1))
}

fn rows_app() -> Runtime<Rows> {
    let mut rt = Runtime::new(Rows { copy: Side::New, hovered: Vec::new(), changes: 0, selections: 0 }, rows_view, (400.0, 600.0), Env::new(true, 2.0));
    for _ in 0..60 { rt.frame(1.0 / 60.0); }
    rt
}

/// Below the "selections" line.
fn row_y(i: usize) -> f32 { (i + 1) as f32 * ROW_H + ROW_H / 2.0 }

#[test]
fn hover_rows_at_rest_are_not_a_view_change() {
    let mut rt = rows_app();
    // The new-side rows one after another, each move a quarter second after the last commit:
    // checked, with hover tracks fading in and out. Then the same a frame apart.
    for (n, i) in [0, 1, 2, 4, 5, 6, 8, 9, 10, 12, 13, 14].into_iter().enumerate() {
        rt.frame(if n < 6 { 0.3 } else { 1.0 / 60.0 });
        rt.pointer_move(200.0, row_y(i));
        for _ in 0..3 { rt.frame(1.0 / 60.0); }
    }
    assert!(rt.frame.live_checks() >= 6, "the moves were checked: {}", rt.frame.live_checks());
    assert_eq!(rt.state.changes, 0);
    assert!(rt.frame.live_only_warnings().is_empty(), "{:#?}", rt.frame.live_only_warnings());
}

#[test]
fn a_leave_and_an_enter_in_one_frame_blame_neither_when_the_enter_changes_state() {
    let mut rt = rows_app();
    rt.frame(0.3);
    rt.pointer_move(200.0, row_y(2));
    for _ in 0..30 { rt.frame(1.0 / 60.0); }
    // To an old-side row a quarter second on: the leave is live-only and checked, the enter
    // in the same frame changes the copy side, and the commit is the enter's.
    rt.frame(0.3);
    let checks = rt.frame.live_checks();
    rt.pointer_move(200.0, row_y(3));
    rt.frame(1.0 / 60.0);
    assert_eq!((rt.state.copy, rt.state.changes, rt.frame.live_checks() - checks), (Side::Old, 1, 1));
    assert!(rt.frame.live_only_warnings().is_empty(), "{:#?}", rt.frame.live_only_warnings());
    let fill = |rt: &Runtime<Rows>, key: &str| rt.tree.iter_nodes().find(|n| n.key.as_deref() == Some(key)).unwrap().vis.fill;
    assert_eq!(fill(&rt, "r3"), Color::BLACK, "the commit built the new copy side");

    // The other order: the changing enter first, then a checked live-only leave.
    rt.frame(0.3);
    let code = |rt: &Runtime<Rows>, row: &str| rt.tree.iter_nodes()
        .find(|n| n.key.as_deref() == Some("code") && n.parent().is_some_and(|p| rt.tree.node(p).key.as_deref() == Some(row)))
        .unwrap().path.clone();
    let (enter, leave) = (code(&rt, "r4"), code(&rt, "r3"));
    rt.frame.queue.push(Action::HoverChange(enter, true));
    rt.frame.queue.push(Action::HoverChange(leave, false));
    rt.frame(1.0 / 60.0);
    assert_eq!((rt.state.copy, rt.state.changes), (Side::New, 2));
    assert!(rt.frame.live_only_warnings().is_empty(), "{:#?}", rt.frame.live_only_warnings());
    assert_eq!(fill(&rt, "r4"), Color::BLACK);
}

#[test]
fn dragging_a_text_selection_across_hover_rows_blames_no_hover_handler() {
    let mut rt = rows_app();
    rt.pointer_move(60.0, row_y(0));
    rt.pointer_down(60.0, row_y(0));
    for _ in 0..30 { rt.frame(1.0 / 60.0); }
    assert_eq!(rt.state.hovered, [0]);
    let checks_before_drag = rt.frame.live_checks();
    // 1. Active selection drag holds captured hover, suppresses mid-drag hover changes, and syncs on pointer_up.
    for i in [1, 2, 4, 5] {
        rt.frame(0.3);
        rt.pointer_move(200.0, row_y(i));
        rt.frame(1.0 / 60.0);
        assert_eq!(rt.state.hovered, [0], "row {i} hover suppressed during drag: {:?}", rt.state.hovered);
    }
    assert_eq!(rt.frame.live_checks(), checks_before_drag, "no mid-drag hover callbacks fired");
    rt.pointer_up(200.0, row_y(5));
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.hovered, [5], "hover syncs cleanly on pointer_up");
    assert!(rt.state.selections > 1, "expected selection growth during drag, got {}", rt.state.selections);
    assert!(rt.frame.live_only_warnings().is_empty(), "{:#?}", rt.frame.live_only_warnings());

    // 2. Co-queuing a live-only HoverChange alongside a view-mutating selection drag still runs
    //    the debug live_only check and blames no hover handler.
    let code = |rt: &Runtime<Rows>, row: &str| rt.tree.iter_nodes()
        .find(|n| n.key.as_deref() == Some("code") && n.parent().is_some_and(|p| rt.tree.node(p).key.as_deref() == Some(row)))
        .unwrap().path.clone();
    rt.update(|_, tx| tx.clear_text_selection());
    rt.frame(1.0 / 60.0);
    rt.pointer_move(60.0, row_y(0));
    rt.pointer_down(60.0, row_y(0));
    for _ in 0..30 { rt.frame(1.0 / 60.0); }
    let checks_before = rt.frame.live_checks();
    let mut prev_sel = rt.state.selections;
    for i in [1, 2, 4, 5] {
        rt.frame(0.3);
        let enter = code(&rt, &format!("r{i}"));
        rt.frame.queue.push(Action::HoverChange(enter, true));
        rt.pointer_move(200.0, row_y(i));
        rt.frame(1.0 / 60.0);
        assert!(rt.state.selections > prev_sel, "row {i} drag mutated selection");
        prev_sel = rt.state.selections;
    }
    rt.pointer_up(200.0, row_y(5));
    rt.frame(1.0 / 60.0);
    assert!(rt.frame.live_checks() - checks_before >= 4, "co-queued checks: {}", rt.frame.live_checks() - checks_before);
    assert!(rt.frame.live_checks() >= 4, "total checks: {}", rt.frame.live_checks());
    assert!(rt.frame.live_only_warnings().is_empty(), "{:#?}", rt.frame.live_only_warnings());
}

/// A view that builds one thing differently once a live-only key handler (wrongly) flips
/// `changed`.
struct Case {
    case: u8,
    changed: bool,
}

fn case_view(s: &Case, _: &mut Cx<Case>) -> El {
    let on = s.changed;
    let mut c = col().key("list").w(200.0)
        .child(el().key("box").w(if on && s.case == 0 { 60.0 } else { 40.0 }).h(20.0)
            .fill(if on && s.case == 1 { Color::WHITE } else { Color::BLACK }))
        .child(text(if on && s.case == 2 { "a much longer label than the one before it, cut short" } else { "label" }).key("label").w(200.0).h(20.0));
    if on && s.case == 3 { c = c.child(el().key("extra").size(10.0, 10.0)); }
    if !(on && s.case == 4) { c = c.child(el().key("tail").size(10.0, 10.0)); }
    c
}

fn case_app(case: u8) -> Runtime<Case> {
    let mut rt = Runtime::new(Case { case, changed: false }, case_view, (400.0, 400.0), Env::new(true, 1.0));
    rt.on_key = Some(|s, _, tx| { s.changed = !s.changed; tx.live_only(); true });
    rt.frame(0.0);
    rt
}

fn list_path(rt: &Runtime<Case>) -> String {
    rt.tree.iter_nodes().find(|n| n.key.as_deref() == Some("list")).unwrap().path.to_string()
}

#[test]
fn the_warning_names_the_element_and_property_that_differed() {
    let want = [
        r#"layout rect of "{list}/box" went from [0.0, 0.0, 40.0, 20.0] to [0.0, 0.0, 60.0, 20.0]"#,
        r##"fill of "{list}/box" went from #000000ff to #ffffffff"##,
        r#"text of "{list}/label" went from "label" to "a much longer label than the one before …""#,
        r#"added element of "{list}/extra""#,
        r#"removed element of "{list}/tail""#,
    ];
    for (case, want) in want.into_iter().enumerate() {
        let mut rt = case_app(case as u8);
        let want = want.replace("{list}", &list_path(&rt));
        rt.frame(0.5);
        rt.key(KeyEvent { key: Key::Right, mods: Mods::default() });
        rt.frame(1.0 / 60.0);
        assert_eq!(rt.frame.live_only_warnings().len(), 1, "case {case}: {:?}", rt.frame.live_only_warnings());
        let w = &rt.frame.live_only_warnings()[0];
        assert!(w.starts_with("rune: on_key called Tx::live_only, but the view built something else after it: "), "{w}");
        assert!(w.contains(&want), "case {case}: {w}\nwanted {want}");
    }
}

#[test]
fn the_warning_repeats_only_for_another_element_or_property() {
    let mut rt = case_app(1);
    for _ in 0..4 {
        rt.frame(0.5);
        rt.key(KeyEvent { key: Key::Right, mods: Mods::default() });
        rt.frame(1.0 / 60.0);
    }
    assert_eq!(rt.frame.live_checks(), 4);
    assert_eq!(rt.frame.live_only_warnings().len(), 1, "the same handler, element and property: {:#?}", rt.frame.live_only_warnings());
    rt.state.case = 0;
    rt.frame(0.5);
    rt.key(KeyEvent { key: Key::Right, mods: Mods::default() });
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.frame.live_only_warnings().len(), 2, "{:#?}", rt.frame.live_only_warnings());
    let head = format!("layout rect of \"{}/box\"", list_path(&rt));
    assert!(rt.frame.live_only_warnings()[1].contains(&head), "{}", rt.frame.live_only_warnings()[1]);
}

#[test]
fn a_selection_handler_after_a_checked_event_is_not_blamed_on_it() {
    struct Sel { heard: u32 }
    fn view(s: &Sel, _: &mut Cx<Sel>) -> El {
        col().w(400.0)
            .child(text("some selectable words to drag across").key("t").w(400.0).selectable(true)
                .on_selection_change(|s: &mut Sel, _, _| s.heard += 1))
            .child(text(s.heard.to_string()).key("heard"))
    }
    let mut rt = Runtime::new(Sel { heard: 0 }, view, (400.0, 200.0), Env::new(true, 1.0));
    rt.on_key = Some(|_, _, tx| { tx.live_only(); true });
    rt.frame(0.0);
    let (x, y) = rt.find("t").unwrap();
    rt.pointer_down(x - 150.0, y);
    rt.pointer_move(x - 100.0, y);
    for _ in 0..30 { rt.frame(1.0 / 60.0); }
    // Still dragging: a checked live-only key, and the drag grows the selection in one frame.
    rt.frame(0.5);
    let (heard, checks) = (rt.state.heard, rt.frame.live_checks());
    rt.key(KeyEvent { key: Key::Function(5), mods: Mods::default() });
    rt.pointer_move(x + 100.0, y);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.frame.live_checks() - checks, 1);
    assert!(rt.state.heard > heard, "the selection handler ran");
    assert!(rt.frame.live_only_warnings().is_empty(), "{:#?}", rt.frame.live_only_warnings());
}

/// 2,000 index-built rows whose cells call `Tx::live_only` on hover. Rows from `stale_from` on
/// show `s.hovers`, which the handler counts: state a live-only handler mustn't change.
struct Long { hovers: u32, stale_from: usize }

fn long_app(stale_from: usize) -> Runtime<Long> {
    fn view(_: &Long, _: &mut Cx<Long>) -> El {
        let list = col().key("rows").w_full().growth(crate::GrowthSpec::default())
            .virtual_rows(2000, ROW_H, |_: &Long, i| format!("r{i}").into(), |s: &Long, i| {
                let label = if i >= s.stale_from { format!("{i}: {}", s.hovers) } else { i.to_string() };
                col().w_full().h(ROW_H).child(text(label).key("cell").w_full().h(ROW_H)
                    .on_hover_change(|s: &mut Long, _, tx| { if s.stale_from < 2000 { s.hovers += 1; } tx.live_only(); }))
            });
        col().w_full().h_full()
            .child(col().key("scroll").w_full().grow(1.0).min_h(0.0).scroll(ScrollSpec { stick_bottom: false }).child(list))
    }
    let mut rt = Runtime::new(Long { hovers: 0, stale_from }, view, (400.0, 300.0), Env::new(true, 2.0));
    rt.frame(0.0);
    for _ in 0..60 { rt.frame(1.0 / 60.0); }
    rt
}

/// The viewport grows without the virtual window moving (its rows still cover it), then a
/// checked live-only hover: the check's commit must not re-pick the overscan and report the
/// rows it would add below the viewport.
#[test]
fn a_grown_viewport_does_not_make_the_overscan_a_view_change() {
    let mut rt = long_app(usize::MAX);
    // Each hover lands on another row.
    for (row, h) in [310.0, 330.0, 360.0, 400.0].into_iter().enumerate() {
        let checks = rt.frame.live_checks();
        rt.set_viewport((400.0, h), 2.0);
        for _ in 0..10 { rt.frame(1.0 / 60.0); }
        rt.frame(0.3);
        rt.pointer_move(200.0, (row as f32 + 0.5) * ROW_H);
        for _ in 0..3 { rt.frame(1.0 / 60.0); }
        assert!(rt.frame.live_checks() > checks, "viewport {h}: the hover was checked");
    }
    assert!(rt.frame.live_only_warnings().is_empty(), "{:#?}", rt.frame.live_only_warnings());
}

/// A row mounted below the viewport shows on screen when scrolled to without a commit, so a
/// live-only handler that changes it is still named after the viewport grows.
#[test]
fn a_stale_row_mounted_below_the_viewport_still_warns_after_the_viewport_grows() {
    // At the initial 300 pt viewport with 0.75 vp default overscan, rows r0..r26 (540 pt) are
    // mounted; after growing to 360 pt (r0..r17 visible), r22 sits mounted below the viewport.
    let mut rt = long_app(22);
    rt.set_viewport((400.0, 360.0), 2.0);
    for _ in 0..10 { rt.frame(1.0 / 60.0); }
    rt.frame(0.3);
    rt.pointer_move(200.0, 45.0);
    for _ in 0..3 { rt.frame(1.0 / 60.0); }
    assert_eq!(rt.frame.live_only_warnings().len(), 1, "{:#?}", rt.frame.live_only_warnings());
    let w = &rt.frame.live_only_warnings()[0];
    assert!(w.contains("text of") && w.contains("/rows/r22/cell"), "{w}");
}

/// A `Tx::live_only` handler that delegates its work to a same-frame follow-up `poll` via
/// `Tx::request_poll` must not warn when that poll returns `true` and commits in the same frame
/// (including when the poll also queues a routed key that triggers a mid-frame split commit).
#[test]
fn live_only_request_poll_commit_does_not_warn() {
    struct Model {
        queued: u32,
        displayed: u32,
        send_key: bool,
        keys_seen: u32,
    }
    fn view(s: &Model, _: &mut Cx<Model>) -> El {
        col().w(200.0)
            .child(text(s.displayed.to_string()).key("displayed").w(200.0).h(20.0))
            .child(text(s.keys_seen.to_string()).key("keys").w(200.0).h(20.0))
    }

    let mut rt = Runtime::new(
        Model { queued: 0, displayed: 0, send_key: false, keys_seen: 0 },
        view,
        (400.0, 400.0),
        Env::new(true, 1.0),
    );
    rt.on_key = Some(|s, e, tx| {
        if e.key == Key::Right {
            s.queued += 1;
            tx.live_only();
            tx.request_poll();
            true
        } else if e.key == Key::Left {
            s.keys_seen += 1;
            true
        } else {
            false
        }
    });
    rt.poll = Some(|s, _, tx| {
        if s.queued == 0 { return false; }
        s.displayed += std::mem::take(&mut s.queued);
        if s.send_key {
            s.send_key = false;
            tx.send_key(KeyEvent { key: Key::Left, mods: Mods::default() });
        }
        true
    });

    rt.frame(0.0);
    // Main commit path: checked live_only key requests a follow-up poll that commits.
    rt.frame(0.5);
    let checks = rt.frame.live_checks();
    rt.key(KeyEvent { key: Key::Right, mods: Mods::default() });
    rt.frame(1.0 / 60.0);
    assert!(rt.frame.live_checks() > checks, "the live_only key handler was checked");
    let shown = rt.tree.iter_nodes().find(|n| n.key.as_deref() == Some("displayed")).unwrap();
    assert_eq!(shown.text().unwrap().content, "1", "follow-up poll committed in the same frame");
    assert!(rt.frame.live_only_warnings().is_empty(), "{:#?}", rt.frame.live_only_warnings());

    // Split-commit path: follow-up poll commits and queues a routed key in the same frame.
    rt.state.send_key = true;
    rt.frame(0.5);
    let checks = rt.frame.live_checks();
    rt.key(KeyEvent { key: Key::Right, mods: Mods::default() });
    rt.frame(1.0 / 60.0);
    assert!(rt.frame.live_checks() > checks, "the second live_only key handler was checked");
    let shown = rt.tree.iter_nodes().find(|n| n.key.as_deref() == Some("displayed")).unwrap();
    let keys = rt.tree.iter_nodes().find(|n| n.key.as_deref() == Some("keys")).unwrap();
    assert_eq!(shown.text().unwrap().content, "2");
    assert_eq!(keys.text().unwrap().content, "1");
    assert!(rt.frame.live_only_warnings().is_empty(), "{:#?}", rt.frame.live_only_warnings());
}

/// Requesting a follow-up `poll` from a `Tx::live_only` handler does not silence the stale-view
/// warning when that poll returns `false` (so release builds would not commit the view change).
#[test]
fn live_only_request_poll_without_commit_still_warns() {
    struct Model {
        displayed: u32,
        polls: u32,
    }
    fn view(s: &Model, _: &mut Cx<Model>) -> El {
        col().w(200.0).child(text(s.displayed.to_string()).key("displayed").w(200.0).h(20.0))
    }

    let mut rt = Runtime::new(Model { displayed: 0, polls: 0 }, view, (400.0, 400.0), Env::new(true, 1.0));
    rt.on_key = Some(|s, _, tx| {
        s.displayed += 1;
        tx.live_only();
        tx.request_poll();
        true
    });
    rt.poll = Some(|s, _, _| {
        s.polls += 1;
        false
    });

    rt.frame(0.0);
    rt.frame(0.5);
    let polls_before = rt.state.polls;
    let checks = rt.frame.live_checks();
    rt.key(KeyEvent { key: Key::Right, mods: Mods::default() });
    rt.frame(1.0 / 60.0);
    assert!(rt.frame.live_checks() > checks, "the live_only key handler was checked");
    assert_eq!(rt.state.polls, polls_before + 2, "frame poll plus requested follow-up poll ran");
    assert_eq!(rt.frame.live_only_warnings().len(), 1, "{:#?}", rt.frame.live_only_warnings());
    let w = &rt.frame.live_only_warnings()[0];
    assert!(w.starts_with("rune: on_key called Tx::live_only, but the view built something else after it: "), "{w}");
    assert!(w.contains("text of") && w.contains("/displayed"), "{w}");
}

/// Regression test for #7871: scrolling a horizontal `scroll_xy()` viewport moves an anchored
/// overlay and its child without a commit, so a subsequent checked `Tx::live_only()` hover must
/// not falsely report a stale layout rect.
#[test]
fn scrolled_anchored_element_and_child_do_not_warn_on_live_only_hover() {
    fn view(_: &(), _: &mut Cx<()>) -> El {
        let thumb = el()
            .key("thumb")
            .pin(Some(200.0), Some(80.0), None, None)
            .size(24.0, 24.0);
        let bubble = col()
            .key("bubble")
            .w(48.0)
            .h(24.0)
            .anchored("thumb", crate::el::Side::Top, Align::Center, 4.0)
            .child(text("150").key("label").w(48.0).h(24.0));
        let scroll = col()
            .key("scroll")
            .w(400.0)
            .h(180.0)
            .scroll_xy()
            .child(el().key("track").w(900.0).h(180.0).child(thumb));
        let cell = el()
            .key("cell")
            .w(400.0)
            .h(60.0)
            .on_hover_change(|_: &mut (), _, tx: &mut Tx| { tx.live_only(); });
        col().size(400.0, 240.0).child(scroll).child(bubble).child(cell)
    }

    let mut rt = Runtime::new((), view, (400.0, 240.0), Env::new(true, 1.0));
    rt.frame(0.0);
    let (sx, sy) = rt.find("scroll").unwrap();
    rt.wheel_xy(sx, sy, -60.0, 0.0);
    for _ in 0..60 { rt.frame(1.0 / 60.0); }
    assert!(rt.scroll_offset_f64("scroll").unwrap().0 > 1.0, "expected horizontal scroll offset > 0");
    let (cx, cy) = rt.find("cell").unwrap();
    let checks = rt.frame.live_checks();
    rt.pointer_move(cx, cy);
    rt.frame(1.0 / 60.0);
    assert!(rt.frame.live_checks() > checks, "live-only hover must be checked");
    assert!(rt.frame.live_only_warnings().is_empty(), "{:#?}", rt.frame.live_only_warnings());
}

/// Boundary clamp/flip, deferred forward anchor, chained anchor, and `anchored_fit` clamping under
/// scroll must all produce zero false-positive `Tx::live_only()` warnings.
#[test]
fn scrolled_anchored_flip_deferred_chained_and_fit_do_not_warn() {
    fn fit_list(key_prefix: &str, rows: usize, width: f32) -> El {
        let items = col().key(format!("{key_prefix}_rows")).children(
            (0..rows).map(|k| el().key(format!("{key_prefix}_r{k}")).w(width).h(20.0)),
        );
        col()
            .key(format!("{key_prefix}_scroll"))
            .shrink()
            .min_h(0.0)
            .scroll(ScrollSpec { stick_bottom: false })
            .child(items)
    }
    fn view(_: &(), _: &mut Cx<()>) -> El {
        // Mounted before `scroll` so `deferred_pop` is a forward anchor and `chained_pop`
        // anchors to a descendant inside `deferred_pop`.
        let deferred_pop = col()
            .key("deferred_pop")
            .w(48.0)
            .h(24.0)
            .anchored("forward_target", crate::el::Side::Top, Align::Center, 4.0)
            .child(text("def").key("deferred_label").w(48.0).h(24.0));
        let chained_pop = col()
            .key("chained_pop")
            .w(48.0)
            .h(24.0)
            .anchored("deferred_label", crate::el::Side::Top, Align::Start, 4.0)
            .child(text("chain").key("chained_label").w(48.0).h(24.0));
        let canvas = el()
            .key("canvas")
            .size(900.0, 600.0)
            .child(el().key("flip_anchor").pin(Some(140.0), Some(200.0), None, None).size(60.0, 24.0))
            .child(el().key("clamp_anchor").pin(Some(60.0), Some(140.0), None, None).size(40.0, 24.0))
            .child(el().key("forward_target").pin(Some(220.0), Some(120.0), None, None).size(40.0, 24.0))
            .child(el().key("fit_clamped_anchor").pin(Some(20.0), Some(220.0), None, None).size(80.0, 24.0))
            .child(el().key("fit_newly_clamped_anchor").pin(Some(300.0), Some(240.0), None, None).size(60.0, 24.0));
        let scroll = col().key("scroll").size(400.0, 260.0).scroll_xy().child(canvas);
        let flip_pop = col()
            .key("flip_pop")
            .size(80.0, 100.0)
            .anchored("flip_anchor", crate::el::Side::Bottom, Align::Start, 4.0)
            .anchored_in("scroll")
            .child(text("flip").key("flip_label").size(80.0, 20.0));
        let clamp_pop = col()
            .key("clamp_pop")
            .size(80.0, 24.0)
            .anchored("clamp_anchor", crate::el::Side::Top, Align::Center, 4.0)
            .anchored_in("scroll");
        // Starts clamped (20 * 20 = 400pt > 208pt room above) and re-clamps after vertical scroll.
        let fit_clamped = col()
            .key("fit_clamped")
            .w(100.0)
            .child(fit_list("fc", 20, 100.0))
            .anchored_fit("fit_clamped_anchor", crate::el::Side::Bottom, Align::Start, 4.0);
        // Starts unclamped (9 * 20 = 180pt <= 228pt room above) and crosses into clamping after scroll.
        let fit_newly_clamped = col()
            .key("fit_newly_clamped")
            .w(60.0)
            .child(fit_list("fn", 9, 60.0))
            .anchored_fit("fit_newly_clamped_anchor", crate::el::Side::Bottom, Align::Start, 4.0);
        let cell = el()
            .key("cell")
            .w(400.0)
            .h(60.0)
            .on_hover_change(|_: &mut (), _, tx: &mut Tx| { tx.live_only(); });
        col()
            .size(400.0, 320.0)
            .child(deferred_pop)
            .child(chained_pop)
            .child(scroll)
            .child(flip_pop)
            .child(clamp_pop)
            .child(fit_clamped)
            .child(fit_newly_clamped)
            .child(cell)
    }

    let mut rt = Runtime::new((), view, (400.0, 320.0), Env::new(true, 1.0));
    rt.frame(0.0);
    rt.wheel_xy(380.0, 40.0, -80.0, 0.0);
    for _ in 0..30 { rt.frame(1.0 / 60.0); }
    rt.wheel_xy(380.0, 40.0, 0.0, -100.0);
    for _ in 0..60 { rt.frame(1.0 / 60.0); }
    let (ox, oy) = rt.scroll_offset_f64("scroll").unwrap();
    assert!(ox > 1.0 && oy > 1.0, "expected both scroll axes to move: ({ox}, {oy})");
    let (cx, cy) = rt.find("cell").unwrap();
    let checks = rt.frame.live_checks();
    rt.pointer_move(cx, cy);
    rt.frame(1.0 / 60.0);
    assert!(rt.frame.live_checks() > checks, "live-only hover must be checked");
    assert!(rt.frame.live_only_warnings().is_empty(), "{:#?}", rt.frame.live_only_warnings());
}

/// True-positive regression: a `Tx::live_only()` handler that mutates a scrolled anchored
/// element's width or its child's text must still emit a stale-view warning naming `"layout rect"`
/// and `"text"`.
#[test]
fn scrolled_anchored_live_only_mutation_still_warns() {
    struct State {
        wide: bool,
        label_changed: bool,
        mutate_width: bool,
    }
    fn view(s: &State, _: &mut Cx<State>) -> El {
        let thumb = el()
            .key("thumb")
            .pin(Some(200.0), Some(80.0), None, None)
            .size(24.0, 24.0);
        let bubble = col()
            .key("bubble")
            .w(if s.wide { 84.0 } else { 48.0 })
            .h(24.0)
            .anchored("thumb", crate::el::Side::Top, Align::Center, 4.0)
            .child(text(if s.label_changed { "250" } else { "150" }).key("label").w(48.0).h(24.0));
        let scroll = col()
            .key("scroll")
            .w(400.0)
            .h(180.0)
            .scroll_xy()
            .child(el().key("track").w(900.0).h(180.0).child(thumb));
        let cell = el()
            .key("cell")
            .w(400.0)
            .h(60.0)
            .on_hover_change(|s: &mut State, inside, tx: &mut Tx| {
                if inside {
                    if s.mutate_width { s.wide = true; } else { s.label_changed = true; }
                }
                tx.live_only();
            });
        col().size(400.0, 240.0).child(scroll).child(bubble).child(cell)
    }

    for (mutate_width, want_what, want_path) in [
        (true, "layout rect", "/bubble"),
        (false, "text of", "/bubble/label"),
    ] {
        let mut rt = Runtime::new(
            State { wide: false, label_changed: false, mutate_width },
            view,
            (400.0, 240.0),
            Env::new(true, 1.0),
        );
        rt.frame(0.0);
        let (sx, sy) = rt.find("scroll").unwrap();
        rt.wheel_xy(sx, sy, -60.0, 0.0);
        for _ in 0..60 { rt.frame(1.0 / 60.0); }
        assert!(rt.scroll_offset_f64("scroll").unwrap().0 > 1.0);
        let (cx, cy) = rt.find("cell").unwrap();
        let checks = rt.frame.live_checks();
        rt.pointer_move(cx, cy);
        rt.frame(1.0 / 60.0);
        assert!(rt.frame.live_checks() > checks, "mutate_width={mutate_width}: hover was checked");
        assert_eq!(
            rt.frame.live_only_warnings().len(),
            1,
            "mutate_width={mutate_width}: {:#?}",
            rt.frame.live_only_warnings()
        );
        let w = &rt.frame.live_only_warnings()[0];
        assert!(
            w.contains(want_what) && w.contains(want_path),
            "mutate_width={mutate_width}: expected {want_what:?} on {want_path:?}, got: {w}"
        );
    }
}

/// A non-fit sibling anchored to a reclamped `anchored_fit` overlay (`200 -> 140`, fitted height
/// `187 -> 127`) uses `SizeOnly` comparison: scrolling without mutations emits zero false-positive
/// warnings even as the sibling shifts with the reclamped height, while mutating the sibling's
/// width in a `Tx::live_only()` handler still emits a `"layout rect"` warning on that sibling.
#[test]
fn non_fit_sibling_anchored_to_clamped_fit_overlay_still_warns() {
    struct State {
        wide: bool,
        mutate: bool,
    }
    fn view(s: &State, _: &mut Cx<State>) -> El {
        let target = el()
            .key("target")
            .pin(Some(140.0), Some(200.0), None, None)
            .size(60.0, 24.0);
        let scroll = col()
            .key("scroll")
            .size(400.0, 240.0)
            .scroll_xy()
            .child(el().key("track").size(400.0, 800.0).child(target));
        let rows = col().key("rows").children((0..20).map(|k| el().key(format!("r{k}")).w(100.0).h(20.0)));
        let list = col().key("list").shrink().min_h(0.0).scroll(ScrollSpec { stick_bottom: false }).child(rows);
        let fit_pop = col()
            .key("fit_pop")
            .w(100.0)
            .child(list)
            .anchored_fit("target", crate::el::Side::Bottom, Align::Start, 4.0);
        // Anchored to `fit_pop`'s bottom so reclamping `fit_pop` (`187 -> 127`) shifts `badge` by 60pt.
        let badge = col()
            .key("badge")
            .w(if s.wide { 80.0 } else { 40.0 })
            .h(24.0)
            .anchored("fit_pop", crate::el::Side::Bottom, Align::Start, 4.0);
        let cell = el()
            .key("cell")
            .w(400.0)
            .h(60.0)
            .on_hover_change(|s: &mut State, inside, tx: &mut Tx| {
                if inside && s.mutate { s.wide = true; }
                tx.live_only();
            });
        col().size(400.0, 300.0).child(scroll).child(fit_pop).child(badge).child(cell)
    }

    for mutate in [false, true] {
        let mut rt = Runtime::new(State { wide: false, mutate }, view, (400.0, 300.0), Env::new(true, 1.0));
        rt.set_wheel_glide(false);
        rt.frame(0.0);
        assert!(!rt.commit.reuse.above_fit_styles.is_empty(), "fit_pop must be clamped");
        let fit_h = |rt: &Runtime<State>| rt.geom().h(rt.tree.iter_nodes().find(|n| n.key.as_deref() == Some("fit_pop")).unwrap());
        assert!((fit_h(&rt) - 187.0).abs() < 0.5, "expected initial clamped height 187, got {}", fit_h(&rt));
        rt.wheel_xy(360.0, 40.0, 0.0, -60.0);
        rt.frame(1.0 / 60.0);
        rt.frame(1.0);
        assert!((rt.scroll_offset_f64("scroll").unwrap().1 - 60.0).abs() < 1e-3);
        let (cx, cy) = rt.find("cell").unwrap();
        let checks = rt.frame.live_checks();
        rt.pointer_move(cx, cy);
        rt.frame(1.0 / 60.0);
        assert!(rt.frame.live_checks() > checks, "mutate={mutate}: hover was checked");
        assert!((fit_h(&rt) - 127.0).abs() < 0.5, "expected reclamped height 127, got {}", fit_h(&rt));
        if mutate {
            assert_eq!(rt.frame.live_only_warnings().len(), 1, "{:#?}", rt.frame.live_only_warnings());
            let w = &rt.frame.live_only_warnings()[0];
            assert!(w.contains("layout rect") && w.contains("/badge"), "{w}");
        } else {
            assert!(rt.frame.live_only_warnings().is_empty(), "{:#?}", rt.frame.live_only_warnings());
        }
    }
}

/// An explicit-rect overlay (`anchored_rect`) bounded by a moving anchored panel (`anchored_in`)
/// must resolve its boundary through the recomputed scroll-current rects to 0 ULP with zero
/// false-positive warnings.
#[test]
fn anchored_rect_with_moving_anchored_boundary_does_not_warn() {
    fn view(_: &(), _: &mut Cx<()>) -> El {
        let thumb = el()
            .key("thumb")
            .pin(Some(200.0), Some(20.0), None, None)
            .size(24.0, 24.0);
        let scroll = col()
            .key("scroll")
            .size(400.0, 200.0)
            .scroll_xy()
            .child(el().key("track").size(900.0, 200.0).child(thumb));
        let outer = col()
            .key("outer")
            .size(160.0, 120.0)
            .anchored("thumb", crate::el::Side::Bottom, Align::Start, 4.0)
            .child(el().key("panel").pin(Some(1.0), Some(1.0), None, None).size(150.0, 110.0));
        let rect_pop = col()
            .key("rect_pop")
            .size(48.0, 24.0)
            .anchored_rect([10.0, 70.0, 10.0, 10.0], crate::el::Side::Bottom, Align::Start, 4.0)
            .anchored_in("panel");
        let cell = el()
            .key("cell")
            .w(400.0)
            .h(60.0)
            .on_hover_change(|_: &mut (), _, tx: &mut Tx| { tx.live_only(); });
        col().size(400.0, 260.0).child(scroll).child(outer).child(rect_pop).child(cell)
    }

    let mut rt = Runtime::new((), view, (400.0, 260.0), Env::new(true, 1.0));
    rt.set_wheel_glide(false);
    rt.frame(0.0);
    rt.wheel_xy(40.0, 100.0, -139.9, 0.0);
    rt.frame(1.0 / 60.0);
    rt.frame(1.0);
    let ox = rt.scroll_offset_f64("scroll").unwrap().0;
    assert!((ox - 139.9).abs() < 1e-3, "expected exact fractional scroll offset, got {ox}");
    let (cx, cy) = rt.find("cell").unwrap();
    let checks = rt.frame.live_checks();
    rt.pointer_move(cx, cy);
    rt.frame(1.0 / 60.0);
    assert!(rt.frame.live_checks() > checks, "live-only hover must be checked");
    assert!(rt.frame.live_only_warnings().is_empty(), "{:#?}", rt.frame.live_only_warnings());
}

/// A `span_y_of` descendant (offset `1.0`) tracking an anchored overlay scrolled across a
/// fractional move (`200.0 -> 60.1`) must normalize bit-identically in both `before` and `after`
/// snapshots (for both `orig_y = 0.0` and non-zero `orig_y = 10.0`) with zero false warnings.
#[test]
fn span_y_of_child_under_fractional_anchor_scroll_does_not_warn() {
    fn view(orig_y: &f32, _: &mut Cx<f32>) -> El {
        let thumb = el()
            .key("thumb")
            .pin(Some(40.0), Some(200.0), None, None)
            .size(40.0, 24.0);
        let scroll = col()
            .key("scroll")
            .size(400.0, 260.0)
            .scroll_xy()
            .child(el().key("track").size(400.0, 800.0).child(thumb));
        let overlay = col()
            .key("overlay")
            .size(80.0, 40.0)
            .anchored("thumb", crate::el::Side::Right, Align::Start, 4.0);
        let span_bg = col()
            .key("span_bg")
            .pin(Some(200.0), Some(*orig_y), None, None)
            .w(60.0)
            .span_y_of("overlay")
            .child(el().key("span_child").pin(Some(0.0), Some(1.0), None, None).size(20.0, 10.0));
        let cell = el()
            .key("cell")
            .w(400.0)
            .h(60.0)
            .on_hover_change(|_: &mut f32, _, tx: &mut Tx| { tx.live_only(); });
        col().size(400.0, 320.0).child(scroll).child(overlay).child(span_bg).child(cell)
    }

    for orig_y in [0.0f32, 10.0] {
        let mut rt = Runtime::new(orig_y, view, (400.0, 320.0), Env::new(true, 1.0));
        rt.set_wheel_glide(false);
        rt.frame(0.0);
        rt.wheel_xy(320.0, 100.0, 0.0, -139.9);
        rt.frame(1.0 / 60.0);
        rt.frame(1.0);
        let oy = rt.scroll_offset_f64("scroll").unwrap().1;
        assert!((oy - 139.9).abs() < 1e-3, "orig_y={orig_y}: expected exact fractional scroll offset, got {oy}");
        let (cx, cy) = rt.find("cell").unwrap();
        let checks = rt.frame.live_checks();
        rt.pointer_move(cx, cy);
        rt.frame(1.0 / 60.0);
        assert!(rt.frame.live_checks() > checks, "orig_y={orig_y}: live-only hover must be checked");
        assert!(rt.frame.live_only_warnings().is_empty(), "orig_y={orig_y}: {:#?}", rt.frame.live_only_warnings());
    }
}
