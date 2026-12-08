//! Tab into a scrolled view: the run of stops Tab reaches, and every scrolled view around them.

use super::*;
use crate::{Mods, col, el};

fn focused_key<S: 'static>(rt: &Runtime<S>) -> Option<String> {
    rt.elements().into_iter().find(|e| e.focused).and_then(|e| e.key)
}

fn send<S: 'static>(rt: &mut Runtime<S>, key: Key, shift: bool) {
    rt.key(KeyEvent { key, mods: Mods { shift, ..Mods::default() } });
    rt.frame(0.0);
}

struct Ordered;

/// The view's first stop comes first in the order (`tab_index(1)`), its other after a stop
/// outside it (`tab_index(2)`).
fn ordered_view(_: &Ordered, cx: &mut Cx<Ordered>) -> El {
    cx.tab_into_view();
    col().size(300.0, 200.0)
        .child(col().key("view").w_full().h(100.0).scroll(crate::ScrollSpec { stick_bottom: false })
            .child(el().key("in_first").tab_index(1).focusable(true).w_full().h(40.0))
            .child(el().key("in_default").focusable(true).w_full().h(40.0)))
        .child(el().key("outside").tab_index(2).focusable(true).size(80.0, 20.0))
}

#[test]
fn tab_into_a_view_never_jumps_back_to_a_stop_of_it_earlier_in_the_order() {
    let mut rt = Runtime::new(Ordered, ordered_view, (300.0, 200.0), Env::new(false, 1.0));
    rt.frame(0.0);
    let mut seen = Vec::new();
    for _ in 0..3 {
        send(&mut rt, Key::Tab, false);
        seen.push(focused_key(&rt).unwrap_or_default());
    }
    assert_eq!(seen, ["in_first", "outside", "in_default"], "Tab reaches every stop");
    rt.update(|_, tx| tx.focus("outside", true));
    rt.frame(0.0);
    send(&mut rt, Key::Tab, true);
    assert_eq!(focused_key(&rt).as_deref(), Some("in_first"), "and so does Shift+Tab");
}

struct Nested;

/// A list scrolled inside a page that can't scroll: rows above the list are inside the page.
fn nested_view(_: &Nested, cx: &mut Cx<Nested>) -> El {
    cx.tab_into_view();
    nested_layout()
}

fn nested_layout() -> El {
    col().size(300.0, 460.0)
        .child(el().key("before").focusable(true).size(80.0, 20.0))
        .child(col().key("page").w_full().h(400.0).scroll(crate::ScrollSpec { stick_bottom: false })
            .child(el().w_full().h(150.0))
            .child(col().key("list").w_full().h(100.0).scroll(crate::ScrollSpec { stick_bottom: false })
                .children((0..10).map(|i| el().key(format!("row{i}")).focusable(true).w_full().h(40.0)))))
        .child(el().key("after").focusable(true).size(80.0, 20.0))
}

#[test]
fn tab_into_a_nested_scrolled_view_starts_at_a_stop_the_inner_view_shows() {
    let mut rt = Runtime::new(Nested, nested_view, (300.0, 460.0), Env::new(false, 1.0));
    rt.frame(0.0);
    // Rows 3 and 4 in the list, 5 half.
    rt.update(|_, tx| tx.scroll_key_to("row3", 0.0));
    for _ in 0..3 { rt.frame(0.0); }
    rt.update(|_, tx| tx.focus("before", true));
    rt.frame(0.0);
    send(&mut rt, Key::Tab, false);
    assert_eq!(focused_key(&rt).as_deref(), Some("row3"), "not row0, inside the page but above the list");
    rt.update(|_, tx| tx.focus("after", true));
    rt.frame(0.0);
    send(&mut rt, Key::Tab, true);
    assert_eq!(focused_key(&rt).as_deref(), Some("row5"), "not row9, inside the page but below the list");
}

fn plain_view(_: &Nested, _: &mut Cx<Nested>) -> El {
    nested_layout()
}

/// Without `Cx::tab_into_view`, Tab follows the order alone: into the list at its first row,
/// however far above what the list shows.
#[test]
fn by_default_tab_into_a_scrolled_view_takes_its_first_stop() {
    let mut rt = Runtime::new(Nested, plain_view, (300.0, 460.0), Env::new(false, 1.0));
    rt.frame(0.0);
    rt.update(|_, tx| tx.scroll_key_to("row3", 0.0));
    for _ in 0..3 { rt.frame(0.0); }
    rt.update(|_, tx| tx.focus("before", true));
    rt.frame(0.0);
    send(&mut rt, Key::Tab, false);
    assert_eq!(focused_key(&rt).as_deref(), Some("row0"));
}

// --- #4548: Tab / Shift+Tab into a scrolled virtual list with one roving stop ---

const BANDS: usize = 20;
const LINES: usize = 128;
const LINE_H: f32 = 24.0;
const BAND_H: f32 = LINES as f32 * LINE_H; // 3072.0 pt
const VP_H: f32 = 350.0;
const BAND10_Y: f32 = 10.0 * BAND_H; // 30720.0 pt
const ALIGNED_Y: f32 = BAND10_Y + 62.0 * LINE_H; // 32208.0 pt (b10-l62 flush at top)
const ISSUE_Y: f32 = BAND10_Y + 1500.0; // 32220.0 pt (1500 pt into band 10)

fn scroll_offset<S: 'static>(rt: &Runtime<S>, key: &str) -> f64 {
    let id = rt.tree.nodes.iter()
        .find(|n| n.named(key))
        .unwrap_or_else(|| panic!("missing scroll viewport {key:?}"))
        .id;
    rt.scroll.scrolls[&id].offset
}

fn scroll_vp_to<S: 'static>(rt: &mut Runtime<S>, y: f32) {
    rt.update(move |_, tx| tx.scroll_to_instant("vp", 0.0, y));
    for _ in 0..3 { rt.frame(0.0); }
    assert!(
        (scroll_offset(rt, "vp") - f64::from(y)).abs() < 0.5,
        "expected vp at {y}, got {}",
        scroll_offset(rt, "vp"),
    );
}

struct VirtualGroup {
    tab_into_view: bool,
    negative_others: bool,
    cursor_band: usize,
    cursor_line: usize,
}

fn virtual_group_view(s: &VirtualGroup, cx: &mut Cx<VirtualGroup>) -> El {
    if s.tab_into_view { cx.tab_into_view(); }
    col().size(300.0, 420.0)
        .child(el().key("before").focusable(true).size(80.0, 20.0))
        .child(
            col().key("vp").w_full().h(VP_H).scroll(crate::ScrollSpec { stick_bottom: false })
                .child(
                    col().key("rows").w_full().role("list").focus_group().growth(crate::GrowthSpec::default()).virtual_rows(
                        BANDS,
                        BAND_H,
                        |_: &VirtualGroup, b| std::borrow::Cow::Owned(format!("band-{b}")),
                        |s: &VirtualGroup, b| {
                            col().w_full().children((0..LINES).map(|l| {
                                let is_cursor = b == s.cursor_band && l == s.cursor_line;
                                let mut row = el()
                                    .key(format!("b{b}-l{l}"))
                                    .focusable(true)
                                    .w_full()
                                    .h(LINE_H);
                                if s.negative_others {
                                    row = row.tab_index(if is_cursor { 0 } else { -1 });
                                } else {
                                    row = row.focus_selected(is_cursor);
                                }
                                row
                            }))
                        },
                    ),
                ),
        )
        .child(el().key("after").focusable(true).size(80.0, 20.0))
}

#[test]
fn tab_and_shift_tab_into_scrolled_virtual_focus_group_land_in_view_for_focus_selected() {
    let mut rt = Runtime::new(
        VirtualGroup { tab_into_view: true, negative_others: false, cursor_band: 10, cursor_line: 0 },
        virtual_group_view,
        (300.0, 420.0),
        Env::new(false, 1.0),
    );
    rt.frame(0.0);
    scroll_vp_to(&mut rt, ALIGNED_Y);

    // 1. Roving stop off-screen above (b10-l0): Tab lands on first visible line (b10-l62) with 0 scroll.
    rt.update(|_, tx| tx.focus("before", true));
    rt.frame(0.0);
    send(&mut rt, Key::Tab, false);
    assert_eq!(focused_key(&rt).as_deref(), Some("b10-l62"));
    assert!((scroll_offset(&rt, "vp") - f64::from(ALIGNED_Y)).abs() < 0.5);

    // Shift+Tab from after lands on last visible line (b10-l76), nudging only 10 pt instead of 1488 pt.
    rt.update(|_, tx| tx.focus("after", true));
    rt.frame(0.0);
    send(&mut rt, Key::Tab, true);
    assert_eq!(focused_key(&rt).as_deref(), Some("b10-l76"));
    assert!((scroll_offset(&rt, "vp") - f64::from(ALIGNED_Y + 10.0)).abs() < 0.5);

    // 2. Roving stop off-screen below (b10-l120): both Tab and Shift+Tab still land in view.
    rt.update(|s, _| s.cursor_line = 120);
    rt.frame(0.0);
    scroll_vp_to(&mut rt, ALIGNED_Y);
    rt.update(|_, tx| tx.focus("before", true));
    rt.frame(0.0);
    send(&mut rt, Key::Tab, false);
    assert_eq!(focused_key(&rt).as_deref(), Some("b10-l62"));
    assert!((scroll_offset(&rt, "vp") - f64::from(ALIGNED_Y)).abs() < 0.5);

    rt.update(|_, tx| tx.focus("after", true));
    rt.frame(0.0);
    send(&mut rt, Key::Tab, true);
    assert_eq!(focused_key(&rt).as_deref(), Some("b10-l76"));
    assert!((scroll_offset(&rt, "vp") - f64::from(ALIGNED_Y + 10.0)).abs() < 0.5);

    // 3. Roving stop still in view (b10-l66): both Tab and Shift+Tab preserve it with 0 scroll.
    rt.update(|s, _| s.cursor_line = 66);
    rt.frame(0.0);
    scroll_vp_to(&mut rt, ALIGNED_Y);
    rt.update(|_, tx| tx.focus("before", true));
    rt.frame(0.0);
    send(&mut rt, Key::Tab, false);
    assert_eq!(focused_key(&rt).as_deref(), Some("b10-l66"));
    assert!((scroll_offset(&rt, "vp") - f64::from(ALIGNED_Y)).abs() < 0.5);

    rt.update(|_, tx| tx.focus("after", true));
    rt.frame(0.0);
    send(&mut rt, Key::Tab, true);
    assert_eq!(focused_key(&rt).as_deref(), Some("b10-l66"));
    assert!((scroll_offset(&rt, "vp") - f64::from(ALIGNED_Y)).abs() < 0.5);

    // 4. Without Cx::tab_into_view, Tab preserves opt-in default and visits b10-l0.
    rt.update(|s, _| {
        s.tab_into_view = false;
        s.cursor_line = 0;
    });
    rt.frame(0.0);
    scroll_vp_to(&mut rt, ALIGNED_Y);
    rt.update(|_, tx| tx.focus("before", true));
    rt.frame(0.0);
    send(&mut rt, Key::Tab, false);
    assert_eq!(focused_key(&rt).as_deref(), Some("b10-l0"));
    assert!((scroll_offset(&rt, "vp") - f64::from(BAND10_Y)).abs() < 0.5);
}

#[test]
fn tab_and_shift_tab_into_scrolled_virtual_focus_group_with_negative_tab_index_roving() {
    let mut rt = Runtime::new(
        VirtualGroup { tab_into_view: true, negative_others: true, cursor_band: 10, cursor_line: 0 },
        virtual_group_view,
        (300.0, 420.0),
        Env::new(false, 1.0),
    );
    rt.frame(0.0);
    scroll_vp_to(&mut rt, ISSUE_Y);

    // Tab enters on b10-l62 (12 pt nudge to flush top, not 1500 pt back to b10-l0).
    rt.update(|_, tx| tx.focus("before", true));
    rt.frame(0.0);
    send(&mut rt, Key::Tab, false);
    assert_eq!(focused_key(&rt).as_deref(), Some("b10-l62"));
    assert!((scroll_offset(&rt, "vp") - f64::from(ALIGNED_Y)).abs() < 0.5);

    // Even when the app leaves tab_index(0) on b10-l0, Shift+Tab exits the group to "before".
    send(&mut rt, Key::Tab, true);
    assert_eq!(focused_key(&rt).as_deref(), Some("before"));
    assert!((scroll_offset(&rt, "vp") - f64::from(ALIGNED_Y)).abs() < 0.5);

    // Forward Tab re-enters at b10-l62, then exits forward to "after".
    send(&mut rt, Key::Tab, false);
    assert_eq!(focused_key(&rt).as_deref(), Some("b10-l62"));
    send(&mut rt, Key::Tab, false);
    assert_eq!(focused_key(&rt).as_deref(), Some("after"));

    // Shift+Tab from "after" enters at b10-l76 (last line in view), then Shift+Tab exits to "before".
    send(&mut rt, Key::Tab, true);
    assert_eq!(focused_key(&rt).as_deref(), Some("b10-l76"));
    assert!((scroll_offset(&rt, "vp") - f64::from(ALIGNED_Y + 10.0)).abs() < 0.5);
    send(&mut rt, Key::Tab, true);
    assert_eq!(focused_key(&rt).as_deref(), Some("before"));
}

#[test]
fn focus_group_in_nested_scrolled_view_respects_inner_viewport() {
    struct NestedGroup { selected: usize }
    fn view(s: &NestedGroup, cx: &mut Cx<NestedGroup>) -> El {
        cx.tab_into_view();
        col().size(300.0, 460.0)
            .child(el().key("before").focusable(true).size(80.0, 20.0))
            .child(col().key("page").w_full().h(400.0).scroll(crate::ScrollSpec { stick_bottom: false })
                .child(el().w_full().h(150.0))
                .child(col().key("list").w_full().h(100.0).scroll(crate::ScrollSpec { stick_bottom: false })
                    .role("list").focus_group()
                    .children((0..10).map(|i| {
                        el().key(format!("row{i}")).focusable(true).focus_selected(i == s.selected).w_full().h(40.0)
                    }))))
            .child(el().key("after").focusable(true).size(80.0, 20.0))
    }

    let mut rt = Runtime::new(NestedGroup { selected: 0 }, view, (300.0, 460.0), Env::new(false, 1.0));
    rt.frame(0.0);
    rt.update(|_, tx| tx.scroll_key_to("row3", 0.0));
    for _ in 0..3 { rt.frame(0.0); }

    rt.update(|_, tx| tx.focus("before", true));
    rt.frame(0.0);
    send(&mut rt, Key::Tab, false);
    assert_eq!(focused_key(&rt).as_deref(), Some("row3"), "off-screen row0 replaced by first row in inner list");

    rt.update(|_, tx| tx.focus("after", true));
    rt.frame(0.0);
    send(&mut rt, Key::Tab, true);
    assert_eq!(focused_key(&rt).as_deref(), Some("row5"), "Shift+Tab picks last row in inner list");

    rt.update(|s, _| s.selected = 4);
    rt.frame(0.0);
    rt.update(|_, tx| tx.scroll_key_to("row3", 0.0));
    for _ in 0..3 { rt.frame(0.0); }
    rt.update(|_, tx| tx.focus("before", true));
    rt.frame(0.0);
    send(&mut rt, Key::Tab, false);
    assert_eq!(focused_key(&rt).as_deref(), Some("row4"), "in-view selected row stays chosen on Tab");
    rt.update(|_, tx| tx.focus("after", true));
    rt.frame(0.0);
    send(&mut rt, Key::Tab, true);
    assert_eq!(focused_key(&rt).as_deref(), Some("row4"), "in-view selected row stays chosen on Shift+Tab");
}

#[derive(Clone, Copy)]
enum RedirectMode {
    RedirectFocus,
    RedirectAndRestoreScroll,
    KeepScrollOnly,
    Blur,
    ScrollUnrelated,
    StateOnly,
}

#[test]
fn on_focus_change_redirect_and_scroll_override_suppress_stale_reveal() {
    struct RedirectState {
        mode: RedirectMode,
        cursor_line: usize,
        seen: usize,
    }

    fn view(_s: &RedirectState, _: &mut Cx<RedirectState>) -> El {
        col().size(300.0, 480.0)
            .child(el().key("before").focusable(true).size(80.0, 20.0))
            .child(
                col().key("vp").w_full().h(VP_H).scroll(crate::ScrollSpec { stick_bottom: false })
                    .child(col().key("rows").w_full().growth(crate::GrowthSpec::default()).virtual_rows(
                        BANDS,
                        BAND_H,
                        |_: &RedirectState, b| std::borrow::Cow::Owned(format!("band-{b}")),
                        |s: &RedirectState, b| {
                            col().w_full().children((0..LINES).map(|l| {
                                let is_cursor = b == 10 && l == s.cursor_line;
                                let mut row = el()
                                    .key(format!("b{b}-l{l}"))
                                    .focusable(true)
                                    .tab_index(if is_cursor { 0 } else { -1 })
                                    .w_full()
                                    .h(LINE_H);
                                if is_cursor {
                                    row = row.on_focus_change(|s: &mut RedirectState, focused, tx| {
                                        if !focused || !tx.focus_visible() { return; }
                                        s.seen += 1;
                                        match s.mode {
                                            RedirectMode::RedirectFocus => tx.focus("b10-l63", true),
                                            RedirectMode::RedirectAndRestoreScroll => {
                                                tx.focus("b10-l63", true);
                                                tx.scroll_to_y("vp", ISSUE_Y);
                                            }
                                            RedirectMode::KeepScrollOnly => tx.scroll_to_y("vp", ISSUE_Y),
                                            RedirectMode::Blur => tx.blur(),
                                            RedirectMode::ScrollUnrelated => tx.scroll_to_y("sidebar", 40.0),
                                            RedirectMode::StateOnly => {}
                                        }
                                    });
                                }
                                row
                            }))
                        },
                    )),
            )
            .child(el().key("after").focusable(true).size(80.0, 20.0))
            .child(
                col().key("sidebar").w_full().h(60.0).scroll(crate::ScrollSpec { stick_bottom: false })
                    .child(el().w_full().h(300.0)),
            )
    }

    let run = |mode: RedirectMode, cursor_line: usize, shift: bool| {
        let mut rt = Runtime::new(
            RedirectState { mode, cursor_line, seen: 0 },
            view,
            (300.0, 480.0),
            Env::new(false, 1.0),
        );
        rt.frame(0.0);
        scroll_vp_to(&mut rt, ISSUE_Y);
        let start = if shift { "after" } else { "before" };
        rt.update(move |_, tx| tx.focus(start, true));
        rt.frame(0.0);
        send(&mut rt, Key::Tab, shift);
        (focused_key(&rt), scroll_offset(&rt, "vp"), scroll_offset(&rt, "sidebar"), rt.state.seen)
    };

    // Redirecting focus via tx.focus alone skips the stale reveal of b10-l0 on both Tab and Shift+Tab.
    for shift in [false, true] {
        let (focus, vp_y, _, seen) = run(RedirectMode::RedirectFocus, 0, shift);
        assert_eq!(focus.as_deref(), Some("b10-l63"), "shift={shift}: redirected focus lands same frame");
        assert!((vp_y - f64::from(ISSUE_Y)).abs() < 0.5, "shift={shift}: vp stayed at {ISSUE_Y}, got {vp_y}");
        assert_eq!(seen, 1);
    }

    // Redirecting focus AND calling tx.scroll_to_y keeps the viewport fixed in the same frame.
    let (focus, vp_y, _, _) = run(RedirectMode::RedirectAndRestoreScroll, 0, false);
    assert_eq!(focus.as_deref(), Some("b10-l63"));
    assert!((vp_y - f64::from(ISSUE_Y)).abs() < 0.5);

    // Calling tx.scroll_to_y on the target's viewport overrides the default reveal without moving focus.
    let (focus, vp_y, _, _) = run(RedirectMode::KeepScrollOnly, 0, false);
    assert_eq!(focus.as_deref(), Some("b10-l0"));
    assert!((vp_y - f64::from(ISSUE_Y)).abs() < 0.5);

    // Calling tx.blur drops focus without scrolling to the blurred target.
    let (focus, vp_y, _, _) = run(RedirectMode::Blur, 0, false);
    assert_eq!(focus, None);
    assert!((vp_y - f64::from(ISSUE_Y)).abs() < 0.5);

    // Scrolling an unrelated sibling viewport still applies same-frame AND reveals b10-l0.
    let (focus, vp_y, side_y, _) = run(RedirectMode::ScrollUnrelated, 0, false);
    assert_eq!(focus.as_deref(), Some("b10-l0"));
    assert!((side_y - 40.0).abs() < 0.5, "unrelated sidebar scrolled same frame: {side_y}");
    assert!((vp_y - f64::from(BAND10_Y)).abs() < 0.5, "vp still revealed b10-l0: {vp_y}");

    // Plain state mutation in on_focus_change keeps revealing off-screen target.
    let (focus, vp_y, _, seen) = run(RedirectMode::StateOnly, 0, false);
    assert_eq!(focus.as_deref(), Some("b10-l0"));
    assert!((vp_y - f64::from(BAND10_Y)).abs() < 0.5);
    assert_eq!(seen, 1);

    // When the roving stop is already in view, Tab keeps it and does not scroll.
    let (focus, vp_y, _, seen) = run(RedirectMode::StateOnly, 66, false);
    assert_eq!(focus.as_deref(), Some("b10-l66"));
    assert!((vp_y - f64::from(ISSUE_Y)).abs() < 0.5);
    assert_eq!(seen, 1);
}
