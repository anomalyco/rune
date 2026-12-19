//! End-to-end tests for demand-driven `PrefixBootstrap` hydration (`#10224`).

use std::borrow::Cow;
use std::cell::{Cell, RefCell};
use std::cmp::Ordering;
use std::rc::Rc;

use crate::el::virtual_list::VirtualListUndo;
use crate::runtime::ViewDriver as _;
use crate::runtime::virtual_list::fill::IDLE_FILL_DELAY;
use crate::{
    Color, Cx, El, Env, GrowthSpec, Key, KeyEvent, Mods, Runtime, ScrollSpec, TextEdit, TextStyle,
    col, el, text, text_input,
};

fn doc_end_key(extend: bool) -> KeyEvent {
    if cfg!(target_os = "macos") {
        KeyEvent {
            key: Key::Down,
            mods: Mods {
                cmd: true,
                shift: extend,
                ..Mods::default()
            },
        }
    } else {
        KeyEvent {
            key: Key::End,
            mods: Mods {
                ctrl: true,
                shift: extend,
                ..Mods::default()
            },
        }
    }
}

#[test]
fn repro_10224_demand_driven_prefix_avoids_frame2_full_key_scan() {
    const VIEW_H: f32 = 560.0;
    const ROW_H: f32 = 40.0;

    struct List {
        count: usize,
        version: bool,
        reads: Rc<RefCell<Vec<usize>>>,
        keys: Cell<usize>,
        rows: Cell<usize>,
    }

    fn view(s: &List, _: &mut Cx<List>) -> El {
        let mut list = col()
            .key("rows")
            .w_full()
            .growth(GrowthSpec::default())
            .virtual_rows(
                s.count,
                ROW_H,
                |s: &List, i| {
                    s.keys.set(s.keys.get() + 1);
                    let mut reads = s.reads.borrow_mut();
                    if reads.len() < 128 {
                        reads.push(i);
                    }
                    Cow::Owned(format!("record-{i}"))
                },
                |s: &List, _| {
                    s.rows.set(s.rows.get() + 1);
                    el().w_full().h(ROW_H).fill(Color::WHITE)
                },
            );
        if s.version {
            list = list.virtual_rows_version(1u32);
        }
        col()
            .key("vp")
            .size(512.0, VIEW_H)
            .scroll(ScrollSpec {
                stick_bottom: false,
            })
            .child(list)
    }

    for count in [65_536usize, 262_144usize] {
        let expected_max = count as f64 * f64::from(ROW_H) - f64::from(VIEW_H);
        for version in [false, true] {
            let reads = Rc::new(RefCell::new(Vec::new()));
            let state = List {
                count,
                version,
                reads: Rc::clone(&reads),
                keys: Cell::new(0),
                rows: Cell::new(0),
            };
            let mut rt = Runtime::new(state, view, (512.0, VIEW_H), Env::new(true, 1.333));
            rt.set_system_reduced_motion(true);

            // Frame 0: viewport + guard only (17 keys, 15 rows).
            let more0 = rt.frame(0.0);
            let keys0 = rt.state.keys.replace(0);
            let rows0 = rt.state.rows.replace(0);
            reads.borrow_mut().clear();
            let max0 = rt.scroll_max_f64("vp").expect("scroll max f0").1;
            assert_eq!(keys0, 17, "n={count} version={version} frame 0 keys");
            assert_eq!(rows0, 15, "n={count} version={version} frame 0 rows");
            assert!(more0, "n={count} version={version} frame 0 wakes fill");
            assert!((max0 - expected_max).abs() < 1.0);

            // Frame 1: Remount extends prefix minimally (0 re-reads of 0..17), builds 7 rows,
            // and defers the remaining 0.5..0.75 vp overscan tail behind IDLE_FILL_DELAY.
            let more1 = rt.frame(1.0 / 120.0);
            let keys1 = rt.state.keys.replace(0);
            let rows1 = rt.state.rows.replace(0);
            let reread_prefix = reads.borrow().iter().any(|&i| i < 17);
            reads.borrow_mut().clear();
            let kind1 = rt.core().stats.layout_commit_kind;
            assert!(
                keys1 <= 12 && !reread_prefix,
                "n={count} version={version} frame 1 keys={keys1} reread_prefix={reread_prefix}"
            );
            assert_eq!(rows1, 7, "n={count} version={version} frame 1 rows");
            assert!(
                kind1.is_some_and(|k| k.starts_with("remount")),
                "n={count} version={version} frame 1 expected remount, got {kind1:?}"
            );
            assert!(
                !more1,
                "n={count} version={version} frame 1 should pause for IDLE_FILL_DELAY"
            );

            // Frame 2 (before IDLE_FILL_DELAY): zero keys, zero rows.
            let _ = rt.frame(1.0 / 120.0);
            assert_eq!(rt.state.keys.replace(0), 0, "frame 2 keys");
            assert_eq!(rt.state.rows.replace(0), 0, "frame 2 rows");

            // Drain past IDLE_FILL_DELAY: prefix stays unhydrated with < 32 cumulative keys.
            let mut extra_keys = 0usize;
            for step in 0..16 {
                let dt = if step == 0 {
                    IDLE_FILL_DELAY + 0.02
                } else {
                    1.0 / 120.0
                };
                let more = rt.frame(dt);
                extra_keys += rt.state.keys.replace(0);
                if !more && rt.wake_deadline().is_none() {
                    break;
                }
            }
            let total_keys = keys0 + keys1 + extra_keys;
            let v = &rt.core().commit.virtuals["vp/rows"];
            let max_end = rt.scroll_max_f64("vp").expect("scroll max end").1;
            assert!(
                total_keys < 32,
                "n={count} version={version} cumulative keys={total_keys}"
            );
            assert!(v.has_unhydrated_prefix());
            assert_eq!(v.logical_item_count(), count);
            assert!((max_end - expected_max).abs() < 1.0);
        }
    }
}

#[test]
fn sibling_focus_preserves_prefix_and_duplicate_tail_rolls_back() {
    const COUNT: usize = 4_000;
    const VIEW_H: f32 = 560.0;
    const ROW_H: f32 = 40.0;

    struct App {
        edit: TextEdit,
        version: bool,
        keys: Cell<usize>,
    }

    fn view(s: &App, _: &mut Cx<App>) -> El {
        let style = TextStyle::new(14.0, 400.0).lh(20.0);
        let mut list = col()
            .key("rows")
            .w_full()
            .growth(GrowthSpec::default())
            .virtual_rows(
                COUNT,
                ROW_H,
                |s: &App, i| {
                    s.keys.set(s.keys.get() + 1);
                    Cow::Owned(format!("r-{i}"))
                },
                |_: &App, _| el().w_full().h(ROW_H).fill(Color::WHITE),
            );
        if s.version {
            list = list.virtual_rows_version(1u32);
        }
        col()
            .key("root")
            .size(512.0, VIEW_H + 40.0)
            .child(
                text_input(&s.edit, style)
                    .key("input")
                    .label("input")
                    .size(240.0, 24.0)
                    .on_edit(|s: &mut App| &mut s.edit),
            )
            .child(
                col()
                    .key("vp")
                    .size(512.0, VIEW_H)
                    .scroll(ScrollSpec {
                        stick_bottom: false,
                    })
                    .child(list),
            )
    }

    // 1. Versioned list stays unhydrated while typing into a focused sibling input.
    let mut rt_ver = Runtime::new(
        App {
            edit: TextEdit::default(),
            version: true,
            keys: Cell::new(0),
        },
        view,
        (512.0, VIEW_H + 40.0),
        Env::new(true, 1.0),
    );
    rt_ver.frame(0.0);
    assert_eq!(rt_ver.presented_focus_key(), None);
    rt_ver.key(KeyEvent {
        key: Key::Tab,
        mods: Mods::default(),
    });
    rt_ver.frame(1.0 / 120.0);
    assert_eq!(rt_ver.presented_focus_key(), Some("input"));
    let list_path = "root/vp/rows";
    assert!(rt_ver.core().commit.virtuals[list_path].has_unhydrated_prefix());
    rt_ver.state.keys.set(0);
    rt_ver.key(KeyEvent {
        key: Key::Text("q".into()),
        mods: Mods::default(),
    });
    rt_ver.frame(1.0 / 120.0);
    assert_eq!(rt_ver.state.edit.text, "q");
    assert_eq!(rt_ver.state.keys.get(), 0);
    assert!(rt_ver.core().commit.virtuals[list_path].has_unhydrated_prefix());
    assert!(rt_ver.core().commit.virtuals[list_path].keys.len() < 64);

    // 2. Unversioned list stays unhydrated while a sibling input is focused without state edits,
    //    then hydrates the tail once on state-dirty typing without re-reading the prefix twice.
    let mut edit = TextEdit::default();
    edit.focused = true;
    let mut rt_unver = Runtime::new(
        App {
            edit,
            version: false,
            keys: Cell::new(0),
        },
        view,
        (512.0, VIEW_H + 40.0),
        Env::new(true, 1.0),
    );
    rt_unver.frame(0.0);
    rt_unver.frame(1.0 / 120.0);
    assert_eq!(rt_unver.presented_focus_key(), Some("input"));
    assert!(rt_unver.core().commit.virtuals[list_path].has_unhydrated_prefix());
    assert!(rt_unver.core().commit.virtuals[list_path].keys.len() < 64);
    rt_unver.state.keys.set(0);
    rt_unver.key(KeyEvent {
        key: Key::Text("q".into()),
        mods: Mods::default(),
    });
    rt_unver.frame(1.0 / 120.0);
    assert_eq!(rt_unver.state.edit.text, "q");
    assert_eq!(rt_unver.state.keys.get(), COUNT);
    assert!(!rt_unver.core().commit.virtuals[list_path].has_unhydrated_prefix());
    assert_eq!(rt_unver.core().commit.virtuals[list_path].keys.len(), COUNT);

    // 3. Duplicate key encountered during incremental extension rolls back and runs full dedup.
    fn dup_view(_: &(), _: &mut Cx<()>) -> El {
        col()
            .key("vp")
            .size(512.0, VIEW_H)
            .scroll(ScrollSpec {
                stick_bottom: false,
            })
            .child(
                col()
                    .key("rows")
                    .w_full()
                    .growth(GrowthSpec::default())
                    .virtual_rows(
                        512,
                        ROW_H,
                        |_: &(), i| {
                            if i == 20 {
                                Cow::Borrowed("r-0")
                            } else {
                                Cow::Owned(format!("r-{i}"))
                            }
                        },
                        |_: &(), _| el().w_full().h(ROW_H).fill(Color::WHITE),
                    ),
            )
    }
    let mut rt_dup = Runtime::new((), dup_view, (512.0, VIEW_H), Env::new(true, 1.0));
    rt_dup.core_mut().commit.set_strict_keys(Some(false));
    rt_dup.frame(0.0);
    assert!(rt_dup.core().commit.virtuals["vp/rows"].has_unhydrated_prefix());
    rt_dup.frame(1.0 / 120.0);
    let vd = &rt_dup.core().commit.virtuals["vp/rows"];
    assert!(!vd.has_unhydrated_prefix());
    assert_eq!(vd.keys.len(), 512);
    assert_eq!(vd.keys[0].as_str(), "r-0");
    assert!(vd.keys[20].as_str().starts_with("r-0#dup"));
    assert!(!rt_dup.take_duplicate_keys().is_empty());
}

#[test]
fn incremental_scroll_mid_jump_bottom_jump_and_pose_cert() {
    const COUNT: usize = 10_000;
    const VIEW_H: f32 = 400.0;
    const ROW_H: f32 = 40.0;

    fn view(_: &(), _: &mut Cx<()>) -> El {
        col()
            .key("vp")
            .size(400.0, VIEW_H)
            .scroll(ScrollSpec {
                stick_bottom: false,
            })
            .child(
                col()
                    .key("rows")
                    .w_full()
                    .growth(GrowthSpec::default())
                    .virtual_rows(
                        COUNT,
                        ROW_H,
                        |_: &(), i| Cow::Owned(format!("r-{i}")),
                        |_: &(), _| el().w_full().h(ROW_H).fill(Color::WHITE),
                    ),
            )
    }

    let mut rt = Runtime::new((), view, (400.0, VIEW_H), Env::new(true, 1.0));
    rt.frame(0.0);
    assert!(rt.core().commit.virtuals["vp/rows"].has_unhydrated_prefix());

    // Incremental scroll stays minimally hydrated.
    rt.update_if(|_, tx| {
        tx.scroll_to_instant("vp", 0.0, 200.0);
        false
    });
    rt.frame(1.0 / 120.0);
    let v_inc = &rt.core().commit.virtuals["vp/rows"];
    assert!(v_inc.has_unhydrated_prefix());
    assert!(v_inc.keys.len() < 80);

    // Mid-list jump (row 500 of 10,000) hydrates only through row 500 + overscan.
    let distant_unfilled =
        rt.core().commit.virtuals["vp/rows"].unfilled(5_000.0 * f64::from(ROW_H), false);
    assert!(
        distant_unfilled > 0 && distant_unfilled < 100,
        "distant-jump unfilled() must only count rows inside [lo, hi], got {distant_unfilled}"
    );
    rt.update_if(|_, tx| {
        tx.scroll_to_instant_f64("vp", 0.0, 500.0 * f64::from(ROW_H));
        false
    });
    rt.frame(1.0 / 120.0);
    let v_mid = &rt.core().commit.virtuals["vp/rows"];
    assert!(v_mid.range.contains(&500), "range={:?}", v_mid.range);
    assert!(v_mid.has_unhydrated_prefix());
    assert!(v_mid.keys.len() > 500 && v_mid.keys.len() < 600);

    // Bottom jump hydrates the full table.
    rt.update_if(|_, tx| {
        tx.scroll_to_instant_f64("vp", 0.0, COUNT as f64 * f64::from(ROW_H));
        false
    });
    rt.frame(1.0 / 120.0);
    let v_bot = &rt.core().commit.virtuals["vp/rows"];
    assert!(!v_bot.has_unhydrated_prefix());
    assert_eq!(v_bot.keys.len(), COUNT);
    assert!(v_bot.range.contains(&(COUNT - 1)));

    // Retained PoseOnly VirtualWindowCertificate certifies an unhydrated settled prefix with the
    // full logical row count.
    #[cfg(feature = "retained-paint")]
    {
        use crate::present::{PopulatedRange, RetainedLayerId, RetainedLayerSpec, ScrollConfig};
        const POSE_COUNT: usize = 5_000;
        fn pose_view(_: &(), _: &mut Cx<()>) -> El {
            let spec = RetainedLayerSpec::new(RetainedLayerId(1))
                .with_scroll(ScrollConfig::vertical(PopulatedRange::default(), 0.0));
            el().key("root").w_full().h_full().fill(Color::BLACK).child(
                col()
                    .key("vp")
                    .absolute(10.0, 10.0)
                    .size(200.0, 160.0)
                    .fill(Color::BLACK)
                    .scroll(ScrollSpec {
                        stick_bottom: false,
                    })
                    .child(
                        col()
                            .key("rows")
                            .w_full()
                            .growth(GrowthSpec::default())
                            .virtual_overscan(2.0, 1.5)
                            .virtual_rows(
                                POSE_COUNT,
                                32.0,
                                |_: &(), i| Cow::Owned(format!("p-{i}")),
                                |_: &(), _| el().size(200.0, 32.0).fill(Color::WHITE),
                            ),
                    )
                    .retained_layer(spec),
            )
        }
        let mut rt_pose = Runtime::new((), pose_view, (240.0, 200.0), Env::new(true, 1.0));
        rt_pose.set_paint_keep_strict(true);
        let _ = rt_pose.frame(0.0);
        for _ in 0..32 {
            if !rt_pose.frame(1.0 / 120.0) && rt_pose.wake_deadline().is_none() {
                break;
            }
        }
        assert!(rt_pose.core().commit.virtuals["root/vp/rows"].has_unhydrated_prefix());
        let cert = rt_pose
            .present_layer_content(RetainedLayerId(1))
            .expect("captured retained layer")
            .virtual_window
            .clone()
            .expect("virtual window certificate on unhydrated prefix");
        assert_eq!(cert.total_rows, POSE_COUNT);
        assert!(cert.mounted_end < 64);
        assert!(cert.admits_scroll_offset(0.0, 12.0, rune_motion::Vec2::new(200.0, 160.0)));
    }
}

#[test]
fn off_prefix_focus_group_caret_selection_a11y_and_undo() {
    const COUNT: usize = 600;
    const ROW_H: f32 = 24.0;
    const VIEW_H: f32 = 120.0;

    // 1. focus_group ArrowDown, type-select (partial hydration), and End (full hydration).
    fn fg_view(labels: &Vec<String>, _: &mut Cx<Vec<String>>) -> El {
        col()
            .key("vp")
            .size(240.0, VIEW_H)
            .scroll(ScrollSpec {
                stick_bottom: false,
            })
            .child(
                col()
                    .key("list")
                    .w_full()
                    .role("listbox")
                    .focus_group()
                    .growth(GrowthSpec::default())
                    .virtual_rows(
                        labels.len(),
                        ROW_H,
                        |_: &Vec<String>, i| Cow::Owned(format!("row-{i}")),
                        |s: &Vec<String>, i| {
                            el().w_full()
                                .h(ROW_H)
                                .role("option")
                                .label(&s[i])
                                .focusable(true)
                        },
                    )
                    .virtual_row_labels(|s: &Vec<String>, i| Cow::Borrowed(s[i].as_str()))
                    .virtual_overscan(0.0, 0.0),
            )
    }
    let mut labels: Vec<String> = (0..COUNT).map(|i| format!("Item {i:03}")).collect();
    labels[300] = "Zephyr".into();
    let mut rt_fg = Runtime::new(labels, fg_view, (240.0, VIEW_H), Env::new(true, 1.0));
    rt_fg.frame(0.0);
    rt_fg.key(KeyEvent {
        key: Key::Tab,
        mods: Mods::default(),
    });
    rt_fg.frame(1.0 / 120.0);
    assert_eq!(rt_fg.presented_focus_key(), Some("row-0"));
    assert!(rt_fg.core().commit.virtuals["vp/list"].has_unhydrated_prefix());
    rt_fg.key(KeyEvent {
        key: Key::Down,
        mods: Mods::default(),
    });
    rt_fg.frame(1.0 / 120.0);
    assert_eq!(rt_fg.presented_focus_key(), Some("row-1"));
    assert!(rt_fg.core().commit.virtuals["vp/list"].has_unhydrated_prefix());

    rt_fg.key(KeyEvent {
        key: Key::Text("z".into()),
        mods: Mods::default(),
    });
    rt_fg.frame(1.0 / 120.0);
    assert_eq!(rt_fg.presented_focus_key(), Some("row-300"));
    assert!(rt_fg.core().commit.virtuals["vp/list"].has_unhydrated_prefix());
    assert!(rt_fg.core().commit.virtuals["vp/list"].keys.len() < COUNT);

    rt_fg.key(KeyEvent {
        key: Key::End,
        mods: Mods::default(),
    });
    rt_fg.frame(1.0 / 120.0);
    assert_eq!(rt_fg.presented_focus_key(), Some("row-599"));
    assert!(!rt_fg.core().commit.virtuals["vp/list"].has_unhydrated_prefix());
    assert_eq!(rt_fg.core().commit.virtuals["vp/list"].keys.len(), COUNT);

    // 2. caret_browsing DocEnd hydrates to the final row.
    fn cb_view(_: &(), _: &mut Cx<()>) -> El {
        let style = TextStyle::new(14.0, 400.0).lh(20.0);
        let list = col()
            .key("list")
            .w_full()
            .growth(GrowthSpec::default())
            .virtual_rows(
                COUNT,
                20.0,
                |_: &(), i| Cow::Owned(format!("r-{i}")),
                move |_: &(), i| {
                    text(format!("line {i}"))
                        .key(format!("t{i}"))
                        .font(style)
                        .h(20.0)
                        .selectable(true)
                },
            );
        col()
            .key("vp")
            .size(300.0, 140.0)
            .scroll(ScrollSpec {
                stick_bottom: false,
            })
            .child(
                col()
                    .key("doc")
                    .w_full()
                    .selection_group(true)
                    .caret_browsing(true)
                    .child(list),
            )
    }
    let mut rt_cb = Runtime::new((), cb_view, (300.0, 140.0), Env::new(true, 1.0));
    rt_cb.frame(0.0);
    assert!(rt_cb.core().commit.virtuals["vp/doc/list"].has_unhydrated_prefix());
    rt_cb.key(KeyEvent {
        key: Key::Tab,
        mods: Mods::default(),
    });
    rt_cb.frame(0.0);
    rt_cb.key(doc_end_key(false));
    rt_cb.frame(0.0);
    let v_cb = &rt_cb.core().commit.virtuals["vp/doc/list"];
    assert!(!v_cb.has_unhydrated_prefix());
    assert!(v_cb.range.contains(&(COUNT - 1)));

    // 3. Cmd+A select_all hydrates and spans through the final row.
    fn sel_view(_: &(), _: &mut Cx<()>) -> El {
        let style = TextStyle::new(14.0, 400.0).lh(20.0);
        col()
            .key("vp")
            .size(300.0, 140.0)
            .scroll(ScrollSpec {
                stick_bottom: false,
            })
            .child(
                col().key("grp").w_full().selection_group(true).child(
                    col()
                        .key("list")
                        .w_full()
                        .growth(GrowthSpec::default())
                        .virtual_rows(
                            COUNT,
                            20.0,
                            |_: &(), i| Cow::Owned(format!("s-{i}")),
                            move |_: &(), i| {
                                text(format!("row-{i}"))
                                    .key(format!("st-{i}"))
                                    .font(style)
                                    .h(20.0)
                                    .selectable(true)
                            },
                        ),
                ),
            )
    }
    let mut rt_sel = Runtime::new((), sel_view, (300.0, 140.0), Env::new(true, 1.0));
    rt_sel.frame(0.0);
    assert!(rt_sel.core().commit.virtuals["vp/grp/list"].has_unhydrated_prefix());
    rt_sel.key(KeyEvent {
        key: Key::Command('a'),
        mods: Mods {
            cmd: true,
            ..Mods::default()
        },
    });
    rt_sel.frame(0.0);
    let v_sel = &rt_sel.core().commit.virtuals["vp/grp/list"];
    assert!(!v_sel.has_unhydrated_prefix());
    assert_eq!(v_sel.keys.len(), COUNT);
    assert!(
        rt_sel
            .selected_text()
            .is_some_and(|s| s.ends_with("row-599"))
    );

    // 4. a11y Table logical row_count and ListBox size_of_set stay exact while unhydrated.
    fn a11y_view(_: &(), _: &mut Cx<()>) -> El {
        col()
            .size(300.0, 400.0)
            .child(
                col()
                    .key("vp-t")
                    .size(300.0, 180.0)
                    .scroll(ScrollSpec {
                        stick_bottom: false,
                    })
                    .child(
                        col()
                            .key("tbl")
                            .role("table")
                            .w_full()
                            .growth(GrowthSpec::default())
                            .virtual_rows(
                                COUNT,
                                24.0,
                                |_: &(), i| Cow::Owned(format!("r-{i}")),
                                |_: &(), _| el().role("row").w_full().h(24.0).fill(Color::WHITE),
                            ),
                    ),
            )
            .child(
                col()
                    .key("vp-l")
                    .size(300.0, 180.0)
                    .scroll(ScrollSpec {
                        stick_bottom: false,
                    })
                    .child(
                        col()
                            .key("lb")
                            .role("listbox")
                            .w_full()
                            .growth(GrowthSpec::default())
                            .virtual_rows(
                                COUNT,
                                24.0,
                                |_: &(), i| Cow::Owned(format!("o-{i}")),
                                |_: &(), _| el().role("option").w_full().h(24.0).fill(Color::WHITE),
                            ),
                    ),
            )
    }
    let mut rt_a11y = Runtime::new((), a11y_view, (300.0, 400.0), Env::new(true, 1.0));
    rt_a11y.frame(0.0);
    rt_a11y.a11y_activate("test");
    let upd = rt_a11y.a11y_update().expect("initial a11y update");
    let tbl_rows = upd
        .nodes
        .iter()
        .find_map(|(_, n)| (n.role() == rune_a11y::Role::Table).then(|| n.row_count()))
        .flatten();
    let lb_size = upd
        .nodes
        .iter()
        .find_map(|(_, n)| (n.role() == rune_a11y::Role::ListBox).then(|| n.size_of_set()))
        .flatten();
    assert_eq!(tbl_rows, Some(COUNT));
    assert_eq!(lb_size, Some(COUNT));
    assert!(
        rt_a11y
            .core()
            .commit
            .virtuals
            .values()
            .all(|v| v.has_unhydrated_prefix())
    );

    // 5. VirtualListUndo::Delta restores `prefix_bootstrap` and truncates appended prefix keys.
    let (core, app) = rt_a11y.split_mut();
    let v = core
        .commit
        .virtuals
        .values_mut()
        .next()
        .expect("virtual list");
    let undo = VirtualListUndo::capture(v);
    assert!(undo.is_delta());
    let prev_len = v.keys.len();
    let prev_pb = v.prefix_bootstrap.clone();
    let prev_extent = v.extent();
    let renamed = v.ensure_prefix_hydrated_to(prev_len + 40, app.states_ref());
    assert!(renamed.is_empty());
    assert_eq!(v.keys.len(), prev_len + 40);
    assert_ne!(v.prefix_bootstrap, prev_pb);
    undo.restore(v);
    assert_eq!(v.keys.len(), prev_len);
    assert_eq!(v.prefix_bootstrap, prev_pb);
    assert_eq!(v.extent().to_bits(), prev_extent.to_bits());
    assert!(v.index_of(&format!("r-{prev_len}")).is_none());
    assert!(v.index_of(&format!("o-{prev_len}")).is_none());
}

#[test]
fn cross_list_selection_host_selection_key_precedence_and_padded_paging() {
    use crate::{
        SelectionCopyBudget, SelectionCopyStep, VirtualEndpointState, VirtualSelectionAffinity,
        VirtualSelectionEndpoint, VirtualSelectionQuery,
    };
    const COUNT: usize = 400;
    fn sel_view(_: &(), _: &mut Cx<()>) -> El {
        let style = TextStyle::new(14.0, 400.0).lh(20.0);
        col()
            .key("grp")
            .size(300.0, 160.0)
            .selection_group(true)
            .child(text("HDR").key("hdr").font(style).h(20.0).selectable(true))
            .child(
                col()
                    .key("vp")
                    .size(300.0, 100.0)
                    .scroll(ScrollSpec {
                        stick_bottom: false,
                    })
                    .child(
                        col()
                            .key("list")
                            .w_full()
                            .growth(GrowthSpec::default())
                            .virtual_rows(
                                COUNT,
                                20.0,
                                |_: &(), i| Cow::Owned(format!("r-{i}")),
                                move |_: &(), i| {
                                    text(format!("row-{i}"))
                                        .key(format!("t-{i}"))
                                        .font(style)
                                        .h(20.0)
                                        .selectable(true)
                                },
                            ),
                    ),
            )
            .child(text("FTR").key("ftr").font(style).h(20.0).selectable(true))
    }
    let mut rt_sel = Runtime::new((), sel_view, (300.0, 160.0), Env::new(true, 1.0));
    rt_sel.frame(0.0);
    assert!(rt_sel.core().commit.virtuals["grp/vp/list"].has_unhydrated_prefix());
    let hdr = rt_sel.core().live("grp/hdr").expect("hdr");
    let ftr = rt_sel.core().live("grp/ftr").expect("ftr");
    rt_sel.core_mut().select_span(hdr, ftr);
    let txt_pre = rt_sel.selected_text().expect("pre-frame selected_text");
    assert!(txt_pre.starts_with("HDR") && txt_pre.contains("row-350") && txt_pre.ends_with("FTR"));
    let budget = SelectionCopyBudget {
        max_rows: 1000,
        max_bytes: 1_000_000,
    };
    let run_copy = |rt: &Runtime<()>| {
        let mut job = rt.begin_selection_copy().expect("copy job");
        loop {
            match rt.step_selection_copy(&mut job, budget) {
                SelectionCopyStep::Pending(_) => {}
                SelectionCopyStep::Complete(r) => return r.into_parts().0,
                SelectionCopyStep::Invalidated(w) => panic!("unexpected invalidation: {w:?}"),
            }
        }
    };
    // Verify budgeted stepping and distinct row/byte caps inside the unhydrated tail.
    let mut step_job = rt_sel.begin_selection_copy().expect("step job");
    assert!(matches!(
        rt_sel.step_selection_copy(
            &mut step_job,
            SelectionCopyBudget {
                max_rows: 10,
                max_bytes: 1_000_000
            }
        ),
        SelectionCopyStep::Pending(_)
    ));
    let mut row_job = rt_sel
        .begin_selection_copy()
        .expect("row job")
        .with_max_unbuilt_rows(25);
    let SelectionCopyStep::Complete(row_res) = rt_sel.step_selection_copy(&mut row_job, budget)
    else {
        panic!("expected row-capped completion");
    };
    assert!(row_res.row_limit_reached() && !row_res.byte_limit_reached());
    let mut byte_job = rt_sel
        .begin_selection_copy()
        .expect("byte job")
        .with_max_bytes(200);
    let SelectionCopyStep::Complete(byte_res) = rt_sel.step_selection_copy(&mut byte_job, budget)
    else {
        panic!("expected byte-capped completion");
    };
    assert!(byte_res.byte_limit_reached() && !byte_res.row_limit_reached());
    assert_eq!(run_copy(&rt_sel), txt_pre);
    rt_sel.frame(0.0);
    assert!(!rt_sel.core().commit.virtuals["grp/vp/list"].has_unhydrated_prefix());
    assert_eq!(run_copy(&rt_sel), txt_pre);

    // 2. Host-driven selection queries and set_virtual_selection resolve off-prefix rows.
    fn host_view(built: &Rc<Cell<usize>>, _: &mut Cx<Rc<Cell<usize>>>) -> El {
        let style = TextStyle::new(14.0, 400.0).lh(20.0);
        let built_v = Rc::clone(built);
        col()
            .key("vp")
            .size(300.0, 120.0)
            .scroll(ScrollSpec {
                stick_bottom: false,
            })
            .child(
                col()
                    .key("list")
                    .w_full()
                    .growth(GrowthSpec::default())
                    .selection_group(true)
                    .virtual_rows(
                        500,
                        24.0,
                        |_: &Rc<Cell<usize>>, i| Cow::Owned(format!("msg-{i:03}")),
                        move |_: &Rc<Cell<usize>>, i| {
                            built_v.set(built_v.get() + 1);
                            text(format!("Line {i:03}"))
                                .font(style)
                                .w_full()
                                .h(24.0)
                                .selectable(true)
                        },
                    ),
            )
    }
    let built = Rc::new(Cell::new(0usize));
    let mut rt_host = Runtime::new(
        Rc::clone(&built),
        host_view,
        (300.0, 120.0),
        Env::new(true, 1.0),
    );
    rt_host.frame(0.0);
    assert!(rt_host.core().commit.virtuals["vp/list"].has_unhydrated_prefix());
    let ep_1 = VirtualSelectionEndpoint::new("vp/list", "msg-001", "", 0);
    let ep_400 = VirtualSelectionEndpoint::new("vp/list", "msg-400", "", 0);
    let ep_401 = VirtualSelectionEndpoint::new("vp/list", "msg-401", "", 8);
    let ep_bad = VirtualSelectionEndpoint::new("vp/list", "msg-999", "", 0);
    assert_eq!(
        rt_host.virtual_selection_endpoint_geometry(&ep_400, VirtualSelectionAffinity::Downstream),
        VirtualSelectionQuery::Unmounted
    );
    assert_eq!(
        rt_host.virtual_selection_endpoint_geometry(&ep_bad, VirtualSelectionAffinity::Downstream),
        VirtualSelectionQuery::Missing
    );
    assert_eq!(
        rt_host.compare_virtual_endpoints(&ep_400, &ep_401),
        VirtualSelectionQuery::Ready(Ordering::Less)
    );
    let rg = rt_host.virtual_selection_range_geometry(&ep_1, &ep_400);
    assert_eq!(
        (rg.start_state, rg.end_state),
        (
            VirtualEndpointState::Mounted,
            VirtualEndpointState::Unmounted
        )
    );
    assert!(!rg.rects.is_empty());
    let host_txt = rt_host
        .virtual_selection_text(&ep_400, &ep_401)
        .expect("off-prefix text");
    assert!(host_txt.contains("Line 400") && host_txt.contains("Line 401"));
    built.set(0);
    assert!(rt_host.set_virtual_selection(ep_1, ep_400));
    assert_eq!(
        built.get(),
        0,
        "set_virtual_selection must not build unmounted rows"
    );
    assert!(!rt_host.core().commit.virtuals["vp/list"].has_unhydrated_prefix());

    // 3. Keyed scrolling prefers exact off-prefix "a/b" over loaded "a" or scoped "a"/"b".
    for (list_key, first_key) in [("rows", "a"), ("a", "b")] {
        for use_reveal in [false, true] {
            let mut rt_k = Runtime::new(
                (list_key, first_key),
                |s: &(&'static str, &'static str), _: &mut Cx<(&'static str, &'static str)>| {
                    col()
                        .key("vp")
                        .size(300.0, 200.0)
                        .scroll(ScrollSpec {
                            stick_bottom: false,
                        })
                        .child(
                            col()
                                .key(s.0)
                                .w_full()
                                .growth(GrowthSpec::default())
                                .virtual_rows(
                                    500,
                                    40.0,
                                    |s: &(&'static str, &'static str), i| match i {
                                        7 => Cow::Borrowed(s.1),
                                        400 => Cow::Borrowed("a/b"),
                                        _ => Cow::Owned(format!("k-{i}")),
                                    },
                                    |_: &(&'static str, &'static str), _| {
                                        el().w_full().h(40.0).fill(Color::WHITE)
                                    },
                                ),
                        )
                },
                (300.0, 200.0),
                Env::new(true, 1.0),
            );
            rt_k.frame(0.0);
            rt_k.update_if(|_, tx| {
                if use_reveal {
                    tx.scroll_into_view("a/b");
                } else {
                    tx.scroll_key_to("a/b", 0.0);
                }
                false
            });
            rt_k.frame(1.0 / 120.0);
            let vk = &rt_k.core().commit.virtuals[format!("vp/{list_key}").as_str()];
            assert!(!vk.has_unhydrated_prefix());
            assert!(
                vk.range.contains(&400),
                "list={list_key} use_reveal={use_reveal} range={:?}",
                vk.range
            );
        }
    }

    // 4. Zero-overscan PageDown on a padded list accounts for pad_start_f64().
    let mut rt_pad = Runtime::new(
        (),
        |_: &(), _: &mut Cx<()>| {
            col()
                .key("vp")
                .size(240.0, 120.0)
                .scroll(ScrollSpec {
                    stick_bottom: false,
                })
                .child(
                    col()
                        .key("list")
                        .w_full()
                        .pt(60.0)
                        .role("listbox")
                        .focus_group()
                        .growth(GrowthSpec::default())
                        .virtual_overscan(0.0, 0.0)
                        .virtual_rows(
                            500,
                            24.0,
                            |_: &(), i| Cow::Owned(format!("p-{i}")),
                            |_: &(), _| el().w_full().h(24.0).role("option").focusable(true),
                        ),
                )
        },
        (240.0, 120.0),
        Env::new(true, 1.0),
    );
    rt_pad.frame(0.0);
    rt_pad.key(KeyEvent {
        key: Key::Tab,
        mods: Mods::default(),
    });
    rt_pad.frame(1.0 / 120.0);
    assert_eq!(rt_pad.presented_focus_key(), Some("p-0"));
    let keys_before = rt_pad.core().commit.virtuals["vp/list"].keys.len();
    assert!(rt_pad.core().commit.virtuals["vp/list"].has_unhydrated_prefix());
    for _ in 0..2 {
        rt_pad.key(KeyEvent {
            key: Key::PageDown,
            mods: Mods::default(),
        });
        rt_pad.frame(1.0 / 120.0);
    }
    let vp = &rt_pad.core().commit.virtuals["vp/list"];
    assert!(
        vp.keys.len() > keys_before && vp.has_unhydrated_prefix(),
        "padded PageDown must extend past {keys_before} without full hydration"
    );
    assert_eq!(rt_pad.presented_focus_key(), Some("p-8"));
}
