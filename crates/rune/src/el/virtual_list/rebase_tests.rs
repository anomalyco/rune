//! Regression tests for camera-relative virtual-list rebasing past `2^17` / `2^24` pt:
//! - Non-sole-child layouts (trailing footer, second sibling list, enclosing wrapper / growth
//!   wrapper) stay non-rebased so siblings and wrappers never collapse or overlap.
//! - Coordinate readers (`placed(..., true)`, `anchored_target_inner` / `El::anchored`,
//!   `TextInput` caret rect and `follow_caret`, `stick_bottom_stop_at`, `caret_browsing`
//!   `PageDown`/`PageUp`, `unseen_presence`, `scroll_snap_type`, and AccessKit `f64`
//!   bounds/transforms) remain accurate at `320,000,000` pt.
//! - Bulk height/estimate rebuilds match point updates, and `splice_keys` remaps `sticky_headers`
//!   and shrinks sparse buffers on large deletions.

use std::borrow::Cow;
use std::rc::Rc;

use super::*;
use crate::{
    Align, Color, Cx, El, Env, GrowthSpec, Key, KeyEvent, Mods, PresencePhase, Runtime,
    ScrollSnapAlign, ScrollSnapType, ScrollSpec, Side, Spring, TextEdit, TextStyle, Transition,
    WheelEvent, col, el, text, text_input,
};

const LEAD_ROWS: usize = 10_000;
const LEAD_H: f32 = 32_000.0;
const BASE_Y: f64 = (LEAD_ROWS as f64) * (LEAD_H as f64); // 320,000,000.0

fn settle<S: 'static>(rt: &mut Runtime<S>) {
    rt.frame(0.0);
    for _ in 0..32 {
        if !rt.frame(1.0 / 60.0) {
            break;
        }
    }
}

fn elem<S: 'static>(rt: &Runtime<S>, key: &str) -> crate::ElementInfo {
    rt.elements()
        .into_iter()
        .find(|e| !e.exiting && e.key.as_deref() == Some(key))
        .unwrap_or_else(|| panic!("expected live element keyed {key:?}"))
}

fn vlist<'a, S: 'static>(rt: &'a Runtime<S>, list_key: &str) -> &'a VirtualList {
    let suffix = format!("/{list_key}");
    rt.commit
        .virtuals()
        .iter()
        .find(|(path, _)| path.as_str() == list_key || path.ends_with(&suffix))
        .map(|(_, v)| v)
        .unwrap_or_else(|| panic!("expected virtual list keyed {list_key:?}"))
}

#[test]
fn trailing_footer_sibling_does_not_rebase_or_overlap() {
    // 500 * 400 = 200,000 pt > VIRTUAL_REBASE_THRESHOLD (131,072 pt).
    const ROWS: usize = 500;
    const ROW_H: f32 = 400.0;
    const FOOTER_H: f32 = 80.0;

    fn view(_: &(), _: &mut Cx<()>) -> El {
        col()
            .key("scroll")
            .size(240.0, 200.0)
            .scroll(ScrollSpec::default())
            .children([
                col()
                    .key("rows")
                    .w_full()
                    .growth(GrowthSpec::default())
                    .instant_changes()
                    .virtual_overscan(0.0, 0.0)
                    .virtual_rows_version(1u32)
                    .virtual_rows(
                        ROWS,
                        ROW_H,
                        |_: &(), i| format!("r{i}").into(),
                        |_: &(), _| el().w_full().h(ROW_H).fill(Color::WHITE),
                    ),
                el().key("footer").w_full().h(FOOTER_H).fill(Color::WHITE),
            ])
    }

    let mut rt = Runtime::new((), view, (240.0, 200.0), Env::new(true, 1.0));
    settle(&mut rt);

    let v = vlist(&rt, "rows");
    assert!(
        !v.sole_scroll_child,
        "list with trailing footer is not sole in-flow child"
    );
    assert!(!v.is_rebased(), "list with trailing footer must not rebase");
    assert_eq!(
        rt.scroll_max_f64("scroll"),
        Some((0.0, f64::from(ROWS as f32 * ROW_H + FOOTER_H - 200.0)))
    );

    // Scrolling to the very bottom reveals the footer immediately below row 499 (no overlap).
    rt.update(|_, tx| tx.scroll_to_bottom_instant("scroll"));
    settle(&mut rt);
    let last = elem(&rt, "r499");
    let footer = elem(&rt, "footer");
    assert!((footer.rect[1] - (last.rect[1] + last.rect[3])).abs() < 0.5);
    assert!((footer.rect[1] + footer.rect[3] - 200.0).abs() < 0.5);
}

#[test]
fn two_sibling_virtual_lists_do_not_rebase_or_overlap() {
    const ROWS: usize = 500;
    const ROW_H: f32 = 400.0;

    fn make_list(key: &'static str, prefix: &'static str) -> El {
        col()
            .key(key)
            .w_full()
            .growth(GrowthSpec::default())
            .instant_changes()
            .virtual_overscan(0.0, 0.0)
            .virtual_rows_version(1u32)
            .virtual_rows(
                ROWS,
                ROW_H,
                move |_: &(), i| format!("{prefix}{i}").into(),
                |_: &(), _| el().w_full().h(ROW_H),
            )
    }

    fn view(_: &(), _: &mut Cx<()>) -> El {
        col()
            .key("scroll")
            .size(240.0, 200.0)
            .scroll(ScrollSpec::default())
            .children([make_list("first", "a"), make_list("second", "b")])
    }

    let mut rt = Runtime::new((), view, (240.0, 200.0), Env::new(true, 1.0));
    settle(&mut rt);

    assert!(!vlist(&rt, "first").is_rebased());
    assert!(!vlist(&rt, "second").is_rebased());
    let expected_list_h = ROWS as f64 * f64::from(ROW_H);
    assert_eq!(
        rt.scroll_max_f64("scroll"),
        Some((0.0, 2.0 * expected_list_h - 200.0))
    );
    assert_eq!(vlist(&rt, "second").top, expected_list_h);
}

#[test]
fn wrapped_and_growth_wrapped_virtual_list_does_not_rebase() {
    const ROWS: usize = 500;
    const ROW_H: f32 = 400.0;

    fn view(&with_growth: &bool, _: &mut Cx<bool>) -> El {
        let list = col()
            .key("rows")
            .w_full()
            .growth(GrowthSpec::default())
            .instant_changes()
            .virtual_overscan(0.0, 0.0)
            .virtual_rows_version(1u32)
            .virtual_rows(
                ROWS,
                ROW_H,
                |_: &bool, i| format!("r{i}").into(),
                |_: &bool, _| el().w_full().h(ROW_H),
            );
        let mut wrap = col().key("wrap").w_full().pb(24.0).fill(Color::WHITE);
        if with_growth {
            wrap = wrap.growth(GrowthSpec::default());
        }
        col()
            .key("scroll")
            .size(240.0, 200.0)
            .scroll(ScrollSpec::default())
            .child(wrap.child(list))
    }

    for with_growth in [false, true] {
        let mut rt = Runtime::new(with_growth, view, (240.0, 200.0), Env::new(true, 1.0));
        settle(&mut rt);

        let v = vlist(&rt, "rows");
        assert!(
            !v.is_rebased(),
            "with_growth={with_growth}: wrapped list must not rebase"
        );
        let wrap = elem(&rt, "wrap");
        assert!(
            (wrap.rect[3] - (ROWS as f32 * ROW_H + 24.0)).abs() < 1.0,
            "with_growth={with_growth}: wrapper height must not collapse, got {}",
            wrap.rect[3]
        );
    }
}

#[test]
fn rebased_placed_scrolled_anchored_overlay_and_input_caret_follow_stay_viewport_local() {
    const TAIL_ROWS: usize = 20;
    const TAIL_H: f32 = 32.0;

    struct S {
        edit: TextEdit,
        read_row: Option<[f32; 4]>,
    }

    fn row_h(i: usize) -> f32 {
        if i < LEAD_ROWS { LEAD_H } else { TAIL_H }
    }

    fn view(_: &S, _: &mut Cx<S>) -> El {
        let list = col()
            .key("rows")
            .w_full()
            .growth(GrowthSpec::default())
            .instant_changes()
            .virtual_overscan(0.0, 0.0)
            .virtual_rows_version(1u32)
            .virtual_rows(
                LEAD_ROWS + TAIL_ROWS,
                TAIL_H,
                |_: &S, i| format!("r{i}").into(),
                |s: &S, i| {
                    let h = row_h(i);
                    if i == LEAD_ROWS + 1 {
                        col().w_full().h(h).child(
                            text_input(&s.edit, TextStyle::new(14.0, 400.0))
                                .key("field")
                                .w_full()
                                .h(24.0)
                                .on_edit(|s: &mut S| &mut s.edit),
                        )
                    } else {
                        el().w_full().h(h)
                    }
                },
            )
            .virtual_row_heights(|_: &S, i| row_h(i))
            .virtual_row_heights_version(1u32);

        col().size(240.0, 160.0).children([
            col()
                .key("scroll")
                .size(240.0, 160.0)
                .scroll(ScrollSpec::default())
                .child(list),
            el().key("tip")
                .size(40.0, 16.0)
                .fill(Color::WHITE)
                .anchored("r10001", Side::Bottom, Align::Start, 4.0),
        ])
    }

    let mut rt = Runtime::new(
        S {
            edit: TextEdit::new("hello"),
            read_row: None,
        },
        view,
        (240.0, 160.0),
        Env::new(true, 1.0),
    );
    settle(&mut rt);

    // Scroll 5 pt past BASE_Y: r10000 sits at -5..27, r10001 sits at 27..59.
    rt.update(|_, tx| tx.scroll_to_y_f64("scroll", BASE_Y + 5.0));
    settle(&mut rt);
    assert!(vlist(&rt, "rows").is_rebased());

    rt.update(|_, tx| {
        tx.focus("field", false);
        tx.read_layout("r10001", |s: &mut S, r, _| s.read_row = r);
    });
    settle(&mut rt);

    // Editing triggers `follow_caret`; uncompensated `anchored_target` would jump back to 0.0.
    rt.key(KeyEvent {
        key: Key::Backspace,
        mods: Mods::default(),
    });
    settle(&mut rt);
    assert_eq!(
        rt.scroll_offset_f64("scroll"),
        Some((0.0, BASE_Y + 5.0)),
        "follow_caret on a visible rebased TextInput must not jump scroll offset"
    );

    let read = rt.state.read_row.expect("read_layout returned r10001");
    assert!(
        (read[1] - 27.0).abs() < 0.5,
        "placed(..., true) y={}, expected 27.0",
        read[1]
    );

    let tip = elem(&rt, "tip");
    assert!(
        (tip.rect[1] - 63.0).abs() < 0.5,
        "anchored overlay y={}, expected 63.0",
        tip.rect[1]
    );

    let caret = elem(&rt, "field").caret.expect("focused input caret rect");
    assert!(
        caret[1] >= 25.0 && caret[1] <= 59.0,
        "caret rect y={} must remain inside viewport-local r10001 [27, 59]",
        caret[1]
    );
}

#[test]
fn rebased_stick_bottom_stop_at_stops_at_logical_row_offset() {
    const TAIL_H: f32 = 32.0;

    struct S {
        tail: usize,
        version: u64,
    }

    fn row_h(i: usize) -> f32 {
        if i < LEAD_ROWS { LEAD_H } else { TAIL_H }
    }

    fn view(s: &S, _: &mut Cx<S>) -> El {
        col()
            .key("scroll")
            .size(240.0, 120.0)
            .scroll(ScrollSpec { stick_bottom: true })
            .stick_bottom_stop_at("stop-row", 12.0)
            .child(
                col()
                    .key("rows")
                    .w_full()
                    .growth(GrowthSpec::default())
                    .instant_changes()
                    .virtual_overscan(0.0, 0.0)
                    .virtual_rows_version(s.version)
                    .virtual_rows(
                        LEAD_ROWS + s.tail,
                        TAIL_H,
                        |_: &S, i| {
                            if i == LEAD_ROWS + 2 {
                                Cow::Borrowed("stop-row")
                            } else {
                                format!("r{i}").into()
                            }
                        },
                        |_: &S, i| el().w_full().h(row_h(i)),
                    )
                    .virtual_row_heights(|_: &S, i| row_h(i))
                    .virtual_row_heights_version(s.version),
            )
    }

    // Start pinned with 5 tail rows (160 pt > 120 pt viewport): offset is BASE_Y + 40, and
    // stop-row (LEAD_ROWS + 2) sits at BASE_Y + 64 (24 pt below viewport top, strictly > 12 pt).
    let mut rt = Runtime::new(
        S {
            tail: 5,
            version: 0,
        },
        view,
        (240.0, 120.0),
        Env::new(true, 1.0),
    );
    settle(&mut rt);
    assert!(vlist(&rt, "rows").is_rebased());

    // Append 13 tail rows while pinned: stick_bottom_stop_at must clamp at BASE_Y + 64 - 12 = BASE_Y + 52.
    rt.update(|s, _| {
        s.tail = 18;
        s.version = 1;
    });
    settle(&mut rt);

    let (_, off_y) = rt.scroll_offset_f64("scroll").expect("offset");
    assert!(
        (off_y - (BASE_Y + 52.0)).abs() < 0.5,
        "stick_bottom_stop_at offset={off_y}, expected {}",
        BASE_Y + 52.0
    );
    let stop_el = elem(&rt, "stop-row");
    assert!(
        (stop_el.rect[1] - 12.0).abs() < 0.5,
        "stop-row y={}, expected 12.0",
        stop_el.rect[1]
    );
}

#[test]
fn rebased_caret_browsing_page_down_and_up_uses_wide_f64_list_y() {
    const TAIL_ROWS: usize = 30;
    const TAIL_H: f32 = 25.0;

    fn row_h(i: usize) -> f32 {
        if i < LEAD_ROWS { LEAD_H } else { TAIL_H }
    }

    fn view(_: &(), _: &mut Cx<()>) -> El {
        col()
            .key("scroll")
            .size(240.0, 100.0)
            .scroll(ScrollSpec::default())
            .selection_group(true)
            .caret_browsing(true)
            .child(
                col()
                    .key("rows")
                    .w_full()
                    .growth(GrowthSpec::default())
                    .instant_changes()
                    .virtual_overscan(0.0, 0.0)
                    .virtual_rows_version(1u32)
                    .virtual_rows(
                        LEAD_ROWS + TAIL_ROWS,
                        TAIL_H,
                        |_: &(), i| format!("r{i}").into(),
                        |_: &(), i| {
                            let h = row_h(i);
                            if i < LEAD_ROWS {
                                el().w_full().h(h)
                            } else {
                                col().w_full().h(h).child(
                                    text(format!("line {i} content"))
                                        .key(format!("t{i}"))
                                        .font(TextStyle::new(14.0, 400.0).lh(20.0))
                                        .color(Color::WHITE)
                                        .selectable(true),
                                )
                            }
                        },
                    )
                    .virtual_row_heights(|_: &(), i| row_h(i))
                    .virtual_row_heights_version(1u32),
            )
    }

    let mut rt = Runtime::new((), view, (240.0, 100.0), Env::new(true, 1.0));
    settle(&mut rt);

    rt.update(|_, tx| tx.scroll_to_y_f64("scroll", BASE_Y));
    settle(&mut rt);
    assert!(vlist(&rt, "rows").is_rebased());

    // Click row r10000's selectable text to focus the caret-browsing host at BASE_Y.
    rt.pointer_move(24.0, 10.0);
    rt.pointer_down(24.0, 10.0);
    rt.pointer_up(24.0, 10.0);
    settle(&mut rt);
    assert!(
        elem(&rt, "t10000").caret.is_some(),
        "caret must land on t10000 before paging"
    );

    rt.key(KeyEvent {
        key: Key::PageDown,
        mods: Mods::default(),
    });
    settle(&mut rt);
    let (_, after_down) = rt
        .scroll_offset_f64("scroll")
        .expect("offset after PageDown");
    assert!(
        after_down >= BASE_Y + 25.0 && after_down <= BASE_Y + 200.0,
        "PageDown at 320M pt drifted to {after_down}"
    );

    rt.key(KeyEvent {
        key: Key::PageUp,
        mods: Mods::default(),
    });
    settle(&mut rt);
    let (_, after_up) = rt.scroll_offset_f64("scroll").expect("offset after PageUp");
    assert!(
        (after_up - BASE_Y).abs() <= 25.0,
        "PageUp at 320M pt drifted to {after_up} (expected near {BASE_Y})"
    );
}

#[test]
fn rebased_unseen_presence_marks_entering_visible_row_as_seen() {
    const TAIL_H: f32 = 24.0;

    struct S {
        inserted: bool,
        version: u64,
    }

    fn count_of(s: &S) -> usize {
        LEAD_ROWS + 12 + usize::from(s.inserted)
    }

    fn row_h(i: usize) -> f32 {
        if i < LEAD_ROWS { LEAD_H } else { TAIL_H }
    }

    fn view(s: &S, _: &mut Cx<S>) -> El {
        let inserted = s.inserted;
        let slow_enter = Transition::opacity().springs(rune_motion::SpringPair {
            enter: Spring::new(0.6, 0.0),
            exit: Spring::new(0.6, 0.0),
        });
        col()
            .key("scroll")
            .size(240.0, 160.0)
            .scroll(ScrollSpec::default())
            .child(
                col()
                    .key("rows")
                    .w_full()
                    .growth(GrowthSpec::default())
                    .virtual_overscan(0.0, 0.0)
                    .virtual_rows_version(s.version)
                    .virtual_rows(
                        count_of(s),
                        TAIL_H,
                        move |_: &S, i| {
                            if inserted && i == LEAD_ROWS + 1 {
                                Cow::Borrowed("fresh")
                            } else if inserted && i > LEAD_ROWS + 1 {
                                format!("r{}", i - 1).into()
                            } else {
                                format!("r{i}").into()
                            }
                        },
                        move |_: &S, i| {
                            let base = el().w_full().h(row_h(i)).fill(Color::WHITE);
                            if inserted && i == LEAD_ROWS + 1 {
                                base.transition(slow_enter)
                            } else {
                                base
                            }
                        },
                    )
                    .virtual_row_heights(|_: &S, i| row_h(i))
                    .virtual_row_heights_version(s.version),
            )
    }

    let mut rt = Runtime::new(
        S {
            inserted: false,
            version: 0,
        },
        view,
        (240.0, 160.0),
        Env::new(true, 1.0),
    );
    settle(&mut rt);

    rt.update(|_, tx| tx.scroll_to_y_f64("scroll", BASE_Y));
    settle(&mut rt);
    assert!(vlist(&rt, "rows").is_rebased());

    // Insert "fresh" directly below anchored r10000 (landing visibly at y = 24..48).
    rt.update(|s, tx| {
        s.inserted = true;
        s.version = 1;
        tx.animated();
    });
    rt.frame(1.0 / 60.0);

    let fresh_node = rt
        .core()
        .tree
        .nodes
        .iter()
        .find(|n| n.key.as_deref() == Some("fresh"))
        .expect("fresh row mounted");
    assert_eq!(
        rt.core().scene.phase(fresh_node.id),
        Some(PresencePhase::Entering),
        "visible entering row at 320M pt must keep its entrance animation instead of being treated as unseen"
    );
}

#[test]
fn rebased_scroll_snap_snaps_to_local_row_past_320m_not_top() {
    const TAIL_ROWS: usize = 20;
    const TAIL_H: f32 = 40.0;

    fn row_h(i: usize) -> f32 {
        if i < LEAD_ROWS { LEAD_H } else { TAIL_H }
    }

    fn view(_: &(), _: &mut Cx<()>) -> El {
        col()
            .key("scroll")
            .size(240.0, 160.0)
            .scroll(ScrollSpec::default())
            .scroll_snap_type(ScrollSnapType::y_mandatory())
            .child(
                col()
                    .key("rows")
                    .w_full()
                    .growth(GrowthSpec::default())
                    .instant_changes()
                    .virtual_overscan(0.0, 0.0)
                    .virtual_rows_version(1u32)
                    .virtual_rows(
                        LEAD_ROWS + TAIL_ROWS,
                        TAIL_H,
                        |_: &(), i| format!("r{i}").into(),
                        |_: &(), i| {
                            let item = el().w_full().h(row_h(i));
                            if i >= LEAD_ROWS {
                                item.scroll_snap_align(ScrollSnapAlign::Start)
                            } else {
                                item
                            }
                        },
                    )
                    .virtual_row_heights(|_: &(), i| row_h(i))
                    .virtual_row_heights_version(1u32),
            )
    }

    let mut rt = Runtime::new((), view, (240.0, 160.0), Env::new(true, 1.0));
    settle(&mut rt);

    // Mount tail window at BASE_Y first, then scroll 8 pt past r10001 (BASE_Y + 40).
    rt.update(|_, tx| tx.scroll_to_y_f64("scroll", BASE_Y));
    settle(&mut rt);
    assert!(vlist(&rt, "rows").is_rebased());

    rt.update(|_, tx| tx.scroll_to_y_f64("scroll", BASE_Y + 48.0));
    settle(&mut rt);
    assert_eq!(rt.scroll_offset_f64("scroll"), Some((0.0, BASE_Y + 40.0)));
}

#[test]
fn rebased_accesskit_tree_keeps_distinct_one_pt_bounds_and_wide_transform_past_320m() {
    const ONE_PT: usize = 10;
    const TAIL_ROWS: usize = 20;

    fn row_h(i: usize) -> f32 {
        if i < LEAD_ROWS {
            LEAD_H
        } else if i < LEAD_ROWS + ONE_PT {
            1.0
        } else {
            32.0
        }
    }

    fn view(_: &(), _: &mut Cx<()>) -> El {
        col()
            .key("scroll")
            .role("region")
            .label("feed")
            .size(240.0, 120.0)
            .scroll(ScrollSpec::default())
            .child(
                col()
                    .key("rows")
                    .w_full()
                    .growth(GrowthSpec::default())
                    .instant_changes()
                    .virtual_overscan(0.0, 0.0)
                    .virtual_rows_version(1u32)
                    .virtual_rows(
                        LEAD_ROWS + ONE_PT + TAIL_ROWS,
                        32.0,
                        |_: &(), i| format!("r{i}").into(),
                        |_: &(), i| {
                            el().w_full()
                                .h(row_h(i))
                                .role("listitem")
                                .label(format!("item-{i}"))
                        },
                    )
                    .virtual_row_heights(|_: &(), i| row_h(i))
                    .virtual_row_heights_version(1u32),
            )
    }

    let mut rt = Runtime::new((), view, (240.0, 120.0), Env::new(true, 1.0));
    settle(&mut rt);
    rt.update(|_, tx| tx.scroll_to_y_f64("scroll", BASE_Y));
    settle(&mut rt);
    rt.wheel_event(WheelEvent::new(0.0, -1.0).at(40.0, 40.0).precise(true));
    settle(&mut rt);

    let update = rt.core().accessibility_tree();
    let find_label = |lbl: &str| {
        &update
            .nodes
            .iter()
            .find(|(_, n)| n.label() == Some(lbl))
            .unwrap_or_else(|| panic!("missing AccessKit node labeled {lbl:?}"))
            .1
    };

    let feed_tf = find_label("feed")
        .transform()
        .expect("scroller transform")
        .as_coeffs();
    assert_eq!(
        feed_tf,
        [1.0, 0.0, 0.0, 1.0, 0.0, -(BASE_Y + 1.0)],
        "scroller transform must be a pure translation with exact f64 -offset"
    );
    let rows_tf = update
        .nodes
        .iter()
        .find(|(_, n)| n.author_id() == Some("rows"))
        .expect("missing AccessKit rows container")
        .1
        .transform()
        .expect("rows container transform")
        .as_coeffs();
    assert_eq!(
        rows_tf,
        [1.0, 0.0, 0.0, 1.0, 0.0, BASE_Y],
        "rows container transform must be a pure translation with exact f64 BASE_Y origin"
    );

    let b1 = find_label("item-10001")
        .bounds()
        .expect("item-10001 bounds");
    let b2 = find_label("item-10002")
        .bounds()
        .expect("item-10002 bounds");
    let b3 = find_label("item-10003")
        .bounds()
        .expect("item-10003 bounds");
    assert_eq!((b1.y0, b2.y0, b3.y0), (1.0, 2.0, 3.0));
    assert_eq!(rows_tf[5] + b1.y0, BASE_Y + 1.0);
    assert_eq!(rows_tf[5] + b2.y0, BASE_Y + 2.0);
    assert_eq!(rows_tf[5] + b3.y0, BASE_Y + 3.0);
    assert_eq!(b2.y0 - b1.y0, 1.0);
    assert_eq!(b3.y0 - b2.y0, 1.0);
    assert_eq!(
        (
            feed_tf[5] + rows_tf[5] + b1.y0,
            feed_tf[5] + rows_tf[5] + b2.y0,
            feed_tf[5] + rows_tf[5] + b3.y0,
        ),
        (0.0, 1.0, 2.0),
    );
}

#[test]
fn bulk_height_and_estimate_sync_matches_exact_sums_and_splice_remaps_sticky_headers() {
    let n = 2_000usize;
    let mut v = VirtualList {
        viewport: 200.0,
        ..Default::default()
    };
    v.set_estimate(20.0);
    v.set_gap(2.0);
    v.set_keys((0..n).map(|i| format!("r{i}")).collect(), 0, None);

    // > 32.max(n / 8) estimates take the bottom-up rebuild path.
    assert!(v.set_row_estimates(false, |i| Some(16.0 + (i % 7) as f32 * 4.0)));
    assert!(!v.set_row_estimates(false, |i| Some(16.0 + (i % 7) as f32 * 4.0)));
    let expected_est: f64 =
        (0..n).map(|i| 16.0 + (i % 7) as f64 * 4.0).sum::<f64>() + (n - 1) as f64 * 2.0;
    assert_eq!(v.prefix(n), expected_est);

    // > 32.max(n / 8) known heights override estimates cleanly, and clearing restores them.
    assert!(v.set_known_heights(false, |i| (i % 2 == 0).then_some(50.0)));
    let expected_mix: f64 = (0..n)
        .map(|i| {
            if i % 2 == 0 {
                50.0
            } else {
                16.0 + (i % 7) as f64 * 4.0
            }
        })
        .sum::<f64>()
        + (n - 1) as f64 * 2.0;
    assert_eq!(v.prefix(n), expected_mix);
    assert!(v.clear_known_heights());
    assert_eq!(v.prefix(n), expected_est);
    assert!(v.clear_row_estimates());
    assert_eq!(v.prefix(n), n as f64 * 20.0 + (n - 1) as f64 * 2.0);
    assert_eq!(v.extent_index().heap_bytes(), 0);

    // splice_keys remaps sticky_headers (preserving depth) and shrinks oversized backing Vec capacity after deletion.
    v.set_sticky_headers(Some(Rc::from([(0, 0), (100, 1), (1_500, 2), (1_990, 1)])));
    let cap_before = v.keys.capacity();
    assert!(cap_before >= 2_000);
    // Delete rows 50..1_950 (1,900 rows removed, leaving 100 rows; headers 100 & 1500 dropped, 1990 -> 90).
    assert!(
        v.splice_keys(50..1_950, Vec::new(), None, 1, None)
            .is_some()
    );
    assert_eq!(v.keys.len(), 100);
    assert_eq!(v.sticky_headers.as_deref(), Some(&[(0, 0), (90, 1)][..]));
    assert!(
        v.keys.capacity() <= 512,
        "expected shrink_hysteresis after deleting 1900/2000 rows, got cap {}",
        v.keys.capacity()
    );
}

#[test]
fn nested_virtual_list_stays_mounted_when_outer_rebases() {
    const BANDS: usize = 128;
    const BAND_H: f32 = 32.0;
    const TAIL_H: f32 = 480.0;

    #[derive(Clone, Copy)]
    struct State {
        lead_count: usize,
        lead_h: f32,
        last_lead_h: f32,
    }

    fn view(s: &State, _: &mut Cx<State>) -> El {
        let total_rows = s.lead_count + 2;
        let mid_idx = s.lead_count;
        let tail_idx = s.lead_count + 1;
        let lead_h = s.lead_h;
        let last_lead_h = s.last_lead_h;
        let outer = col()
            .key("outer")
            .w_full()
            .growth(GrowthSpec::default())
            .instant_changes()
            .virtual_overscan(0.0, 0.0)
            .virtual_fill(VirtualFill::Eager)
            .virtual_rows_version(1u32)
            .virtual_row_heights_version(1u32)
            .virtual_row_heights(move |st: &State, i| {
                if i + 1 < st.lead_count {
                    Some(st.lead_h)
                } else if i + 1 == st.lead_count {
                    Some(st.last_lead_h)
                } else if i == st.lead_count {
                    Some(BANDS as f32 * BAND_H)
                } else {
                    Some(TAIL_H)
                }
            })
            .virtual_rows(
                total_rows,
                lead_h,
                move |_: &State, i| {
                    if i == mid_idx {
                        Cow::Borrowed("mid")
                    } else if i == tail_idx {
                        Cow::Borrowed("tail")
                    } else {
                        Cow::Owned(format!("lead-{i}"))
                    }
                },
                move |_: &State, i| {
                    if i == mid_idx {
                        col().key("mid").w_full().child(
                            col()
                                .key("inner")
                                .w_full()
                                .growth(GrowthSpec::default())
                                .instant_changes()
                                .virtual_overscan(0.0, 0.0)
                                .virtual_fill(VirtualFill::Eager)
                                .virtual_rows_version(1u32)
                                .virtual_rows(
                                    BANDS,
                                    BAND_H,
                                    |_: &State, b| Cow::Owned(format!("band-{b}")),
                                    |_: &State, _| el().w_full().h(BAND_H),
                                ),
                        )
                    } else if i == tail_idx {
                        el().key("tail").w_full().h(TAIL_H)
                    } else {
                        let h = if i + 1 == mid_idx { last_lead_h } else { lead_h };
                        el().w_full().h(h)
                    }
                },
            );
        col()
            .key("vp")
            .size(400.0, 480.0)
            .scroll(ScrollSpec::stick_bottom())
            .child(outer)
    }

    for (lead_count, lead_h, last_lead_h, expect_rebased) in [
        (1_024usize, 128.0f32, 128.0f32, false),       // 131_072.0 control
        (1_024usize, 128.0f32, 129.0f32, true),        // 131_073.0 threshold + 1
        (20_000usize, 1_000.0f32, 1_001.0f32, true),   // 20_000_001.0 > 2^24 pt
    ] {
        let expected_top =
            (lead_count - 1) as f64 * f64::from(lead_h) + f64::from(last_lead_h);
        let mut rt = Runtime::new(
            State { lead_count, lead_h, last_lead_h },
            view,
            (400.0, 480.0),
            Env::new(true, 1.0),
        );
        settle(&mut rt);
        rt.update(move |_, tx| tx.scroll_to_instant_f64("vp", 0.0, expected_top + 16.0));
        settle(&mut rt);

        let outer = vlist(&rt, "outer");
        assert_eq!(
            outer.is_rebased(),
            expect_rebased,
            "top={expected_top}: unexpected outer rebase state"
        );
        let inner = vlist(&rt, "inner");
        assert_eq!(
            inner.top, expected_top,
            "top={expected_top}: nested top must preserve exact f64 offset"
        );
        assert_eq!(
            inner.tail,
            f64::from(TAIL_H),
            "top={expected_top}: nested tail must match logical trailing scrollport extent"
        );
        assert!(
            !inner.passed() && inner.range.start == 0 && inner.range.end >= 16,
            "top={expected_top}: all 16 visible nested bands must stay mounted, got {:?}",
            inner.range
        );
    }
}