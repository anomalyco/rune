//! Headless tests for configurable [`El::focus_group`] axis ([`El::focus_group_axis`]), wrap
//! behavior ([`El::focus_group_wrap`]), and move callbacks ([`El::on_focus_group_move`] and
//! [`El::on_focus_group_move_handler`]) across both eager and virtual focus groups.

use std::borrow::Cow;
use std::cell::Cell;
use std::rc::Rc;

use crate::{
    App, AppSpec, Color, Cx, Direction, El, Env, FocusGroupAxis, FocusGroupMove, GrowthSpec, Key,
    KeyEvent, Live, Mods, Runtime, ScrollSpec, SharedWindowSpec, StateAccess, Tx, col, el, row,
    text,
};

fn focused_key<S: 'static>(rt: &Runtime<S>) -> Option<String> {
    rt.elements().into_iter().find(|e| e.focused).and_then(|e| e.key)
}

fn press<S: 'static>(rt: &mut Runtime<S>, key: Key) {
    rt.key(KeyEvent { key, mods: Mods::default() });
    rt.frame(0.0);
}

#[test]
fn focus_spec_empty_and_auto_axis_avoid_cold_allocation() {
    let empty = <crate::el::FocusSpec as crate::cold::Empty>::EMPTY;
    assert_eq!(empty.group_axis, FocusGroupAxis::Auto);
    assert_eq!(empty.group_wrap, None);
    assert!(empty.on_group_move.is_none());

    let bare = el().focus_group_axis(FocusGroupAxis::Auto);
    assert!(
        bare.cold.focus.is_empty(),
        "focus_group_axis(Auto) on bare El must not allocate Cold<FocusSpec>"
    );

    // Resetting an already-allocated FocusSpec back to Auto still writes Auto.
    let reset = el()
        .focus_group_axis(FocusGroupAxis::Horizontal)
        .focus_group_axis(FocusGroupAxis::Auto);
    assert_eq!(reset.cold.focus.group_axis, FocusGroupAxis::Auto);
}

#[test]
fn eager_axis_modes_rtl_mirroring_and_perpendicular_passthrough() {
    struct State {
        role: &'static str,
        axis: FocusGroupAxis,
        rtl: bool,
        unhandled: Vec<Key>,
    }

    fn view(s: &State, _: &mut Cx<State>) -> El {
        let mut grp = row()
            .key("grp")
            .role(s.role)
            .focus_group()
            .focus_group_axis(s.axis)
            .children(["a", "b", "c"].into_iter().map(|k| {
                el().key(k)
                    .role("button")
                    .size(40.0, 28.0)
                    .focusable(true)
            }));
        if s.rtl {
            grp = grp.dir(Direction::Rtl);
        }
        col().size(240.0, 80.0).child(grp)
    }

    let make = |role: &'static str, axis: FocusGroupAxis, rtl: bool| {
        let mut rt = Runtime::new(
            State { role, axis, rtl, unhandled: Vec::new() },
            view,
            (240.0, 80.0),
            Env::new(true, 1.0),
        );
        rt.on_key = Some(|s, ev, _| {
            s.unhandled.push(ev.key.clone());
            true
        });
        rt.frame(0.0);
        rt.update(|_, tx| tx.focus("a", true));
        rt.frame(0.0);
        rt
    };

    // 1. Horizontal on a vertical-default role (`listbox`): Left/Right navigate, Up/Down pass through.
    let mut rt = make("listbox", FocusGroupAxis::Horizontal, false);
    press(&mut rt, Key::Down);
    press(&mut rt, Key::Up);
    assert_eq!(focused_key(&rt).as_deref(), Some("a"));
    assert_eq!(rt.state.unhandled, [Key::Down, Key::Up]);
    press(&mut rt, Key::Right);
    assert_eq!(focused_key(&rt).as_deref(), Some("b"));
    press(&mut rt, Key::Left);
    assert_eq!(focused_key(&rt).as_deref(), Some("a"));
    assert_eq!(rt.state.unhandled.len(), 2, "horizontal arrows must be consumed");

    // 2. Horizontal + Flow::Rtl: Left advances forward, Right goes backward, Up/Down pass through.
    let mut rt = make("listbox", FocusGroupAxis::Horizontal, true);
    press(&mut rt, Key::Up);
    press(&mut rt, Key::Down);
    assert_eq!(focused_key(&rt).as_deref(), Some("a"));
    assert_eq!(rt.state.unhandled, [Key::Up, Key::Down]);
    press(&mut rt, Key::Left);
    assert_eq!(focused_key(&rt).as_deref(), Some("b"));
    press(&mut rt, Key::Left);
    assert_eq!(focused_key(&rt).as_deref(), Some("c"));
    press(&mut rt, Key::Right);
    assert_eq!(focused_key(&rt).as_deref(), Some("b"));

    // 3. Vertical on a horizontal-default role (`tablist`): Up/Down navigate, Left/Right pass through.
    let mut rt = make("tablist", FocusGroupAxis::Vertical, false);
    press(&mut rt, Key::Right);
    press(&mut rt, Key::Left);
    assert_eq!(focused_key(&rt).as_deref(), Some("a"));
    assert_eq!(rt.state.unhandled, [Key::Right, Key::Left]);
    press(&mut rt, Key::Down);
    assert_eq!(focused_key(&rt).as_deref(), Some("b"));
    press(&mut rt, Key::Up);
    assert_eq!(focused_key(&rt).as_deref(), Some("a"));

    // 4. Both on a vertical-default role (`listbox`) with RTL: both axes navigate, horizontal mirrored.
    let mut rt = make("listbox", FocusGroupAxis::Both, true);
    press(&mut rt, Key::Down);
    assert_eq!(focused_key(&rt).as_deref(), Some("b"));
    press(&mut rt, Key::Left);
    assert_eq!(focused_key(&rt).as_deref(), Some("c"));
    press(&mut rt, Key::Up);
    assert_eq!(focused_key(&rt).as_deref(), Some("b"));
    press(&mut rt, Key::Right);
    assert_eq!(focused_key(&rt).as_deref(), Some("a"));
    assert!(rt.state.unhandled.is_empty());

    // 5. Auto preserves role defaults: `listbox` is vertical-only, `tablist` uses both axes.
    let mut rt = make("listbox", FocusGroupAxis::Auto, false);
    press(&mut rt, Key::Right);
    assert_eq!(focused_key(&rt).as_deref(), Some("a"));
    assert_eq!(rt.state.unhandled, [Key::Right]);
    press(&mut rt, Key::Down);
    assert_eq!(focused_key(&rt).as_deref(), Some("b"));

    let mut rt = make("tablist", FocusGroupAxis::Auto, true);
    press(&mut rt, Key::Left);
    assert_eq!(focused_key(&rt).as_deref(), Some("b"));
    press(&mut rt, Key::Down);
    assert_eq!(focused_key(&rt).as_deref(), Some("c"));
    assert!(rt.state.unhandled.is_empty());
}

#[test]
fn eager_wrap_override_and_on_focus_group_move_and_handler() {
    struct State {
        role: &'static str,
        wrap: Option<bool>,
        use_handler: bool,
        moves: Vec<FocusGroupMove>,
    }

    fn view(s: &State, _: &mut Cx<State>) -> El {
        let mut grp = col()
            .key("grp")
            .role(s.role)
            .focusable(true)
            .focus_group()
            .child(el().key("first").role("option").size(80.0, 24.0).focusable(true))
            // Unkeyed middle item verifies `key: None`.
            .child(el().role("option").size(80.0, 24.0).focusable(true))
            .child(el().key("last").role("option").size(80.0, 24.0).focusable(true));
        if let Some(w) = s.wrap {
            grp = grp.focus_group_wrap(w);
        }
        grp = if s.use_handler {
            grp.on_focus_group_move_handler(|state: StateAccess<'_>, mv, _| {
                if let Some(s) = state.cast::<State>() {
                    s.moves.push(mv);
                }
            })
        } else {
            grp.on_focus_group_move(|s: &mut State, mv, _| {
                s.moves.push(mv);
            })
        };
        col().size(120.0, 120.0).child(grp)
    }

    fn build_rt(role: &'static str, wrap: Option<bool>, use_handler: bool) -> Runtime<State> {
        let mut rt = Runtime::new(
            State { role, wrap, use_handler, moves: Vec::new() },
            view,
            (120.0, 120.0),
            Env::new(true, 1.0),
        );
        rt.frame(0.0);
        rt
    }

    // 1. Clamped role (`list`) overridden with `focus_group_wrap(true)` wraps both ends and fires exact moves.
    let mut rt = build_rt("list", Some(true), false);
    rt.update(|_, tx| tx.focus("grp", true));
    rt.frame(0.0);
    // Enter group from container -> index 0 ("first").
    press(&mut rt, Key::Down);
    // Move to unkeyed middle item -> index 1 (None).
    press(&mut rt, Key::Down);
    // Move to last -> index 2 ("last").
    press(&mut rt, Key::Down);
    // Wrap past end -> index 0 ("first").
    press(&mut rt, Key::Down);
    // Wrap before start -> index 2 ("last").
    press(&mut rt, Key::Up);
    assert_eq!(focused_key(&rt).as_deref(), Some("last"));
    assert_eq!(
        rt.state.moves,
        vec![
            FocusGroupMove::from_parts(0, Some("first".into())),
            FocusGroupMove::from_parts(1, None),
            FocusGroupMove::from_parts(2, Some("last".into())),
            FocusGroupMove::from_parts(0, Some("first".into())),
            FocusGroupMove::from_parts(2, Some("last".into())),
        ]
    );

    // 2. Wrapping role (`menu`) overridden with `focus_group_wrap(false)` clamps and stays silent at ends,
    //    exercising `on_focus_group_move_handler` with `StateAccess`.
    let mut rt = build_rt("menu", Some(false), true);
    rt.update(|_, tx| tx.focus("first", true));
    rt.frame(0.0);
    // Clamped at start: Up stays on "first" and does not fire on_focus_group_move.
    press(&mut rt, Key::Up);
    assert_eq!(focused_key(&rt).as_deref(), Some("first"));
    assert!(rt.state.moves.is_empty(), "clamped edge must not fire on_focus_group_move");

    // End jumps to "last"; Down stays clamped at "last" without firing again.
    press(&mut rt, Key::End);
    press(&mut rt, Key::Down);
    press(&mut rt, Key::Home);
    assert_eq!(focused_key(&rt).as_deref(), Some("first"));
    assert_eq!(
        rt.state.moves,
        vec![
            FocusGroupMove::from_parts(2, Some("last".into())),
            FocusGroupMove::from_parts(0, Some("first".into())),
        ]
    );
}

#[test]
fn virtual_focus_group_axis_rtl_wrap_and_move_callbacks() {
    const COUNT: usize = 80;
    const ROW_H: f32 = 24.0;
    const VP_H: f32 = 120.0;

    struct VState {
        role: &'static str,
        axis: FocusGroupAxis,
        wrap: Option<bool>,
        rtl: bool,
        use_handler: bool,
        labels: Vec<String>,
        moves: Vec<FocusGroupMove>,
        unhandled: Vec<Key>,
    }

    impl VState {
        fn new(
            role: &'static str,
            axis: FocusGroupAxis,
            wrap: Option<bool>,
            rtl: bool,
            use_handler: bool,
        ) -> Self {
            let mut labels: Vec<String> = (0..COUNT).map(|i| format!("Row {i:03}")).collect();
            labels[60] = "Zephyr".into();
            Self {
                role,
                axis,
                wrap,
                rtl,
                use_handler,
                labels,
                moves: Vec::new(),
                unhandled: Vec::new(),
            }
        }
    }

    fn vview(s: &VState, _: &mut Cx<VState>) -> El {
        let mut list = col()
            .key("vlist")
            .w_full()
            .role(s.role)
            .focus_group()
            .focus_group_axis(s.axis)
            .growth(GrowthSpec::default())
            .virtual_rows(
                s.labels.len(),
                ROW_H,
                |_: &VState, i| Cow::Owned(format!("row-{i}")),
                |s: &VState, i| {
                    el().w_full()
                        .h(ROW_H)
                        .role("option")
                        .label(&s.labels[i])
                        .focusable(true)
                },
            )
            .virtual_row_labels(|s: &VState, i| Cow::Borrowed(s.labels[i].as_str()))
            .virtual_overscan(0.0, 0.0);
        if let Some(w) = s.wrap {
            list = list.focus_group_wrap(w);
        }
        if s.rtl {
            list = list.dir(Direction::Rtl);
        }
        list = if s.use_handler {
            list.on_focus_group_move_handler(|state: StateAccess<'_>, mv, _| {
                if let Some(s) = state.cast::<VState>() {
                    s.moves.push(mv);
                }
            })
        } else {
            list.on_focus_group_move(|s: &mut VState, mv, _| {
                s.moves.push(mv);
            })
        };
        col().size(240.0, VP_H).child(
            col()
                .key("vp")
                .w_full()
                .h(VP_H)
                .scroll(ScrollSpec { stick_bottom: false })
                .child(list),
        )
    }

    let make = |st: VState| {
        let mut rt = Runtime::new(st, vview, (240.0, VP_H), Env::new(true, 1.0));
        rt.on_key = Some(|s, ev, _| {
            s.unhandled.push(ev.key.clone());
            true
        });
        rt.frame(0.0);
        rt.update(|_, tx| tx.focus("row-0", true));
        rt.frame(0.0);
        rt
    };

    // 1. Clamped role (`list`) with `focus_group_wrap(true)` wraps across unmounted real ends (0 <-> 79)
    //    and reports exact logical indices & keys for arrows, End, Home, and type-select.
    let mut rt = make(VState::new("list", FocusGroupAxis::Auto, Some(true), false, false));
    press(&mut rt, Key::Up);
    assert_eq!(rt.presented_focus_key(), Some("row-79"));
    press(&mut rt, Key::Down);
    assert_eq!(rt.presented_focus_key(), Some("row-0"));
    press(&mut rt, Key::Down);
    assert_eq!(rt.presented_focus_key(), Some("row-1"));
    press(&mut rt, Key::Text("z".into()));
    assert_eq!(rt.presented_focus_key(), Some("row-60"));
    assert_eq!(
        rt.state.moves,
        vec![
            FocusGroupMove::from_parts(79, Some("row-79".into())),
            FocusGroupMove::from_parts(0, Some("row-0".into())),
            FocusGroupMove::from_parts(1, Some("row-1".into())),
            FocusGroupMove::from_parts(60, Some("row-60".into())),
        ]
    );

    // 2. Wrapping role (`listbox`) with `focus_group_wrap(false)` clamps at real ends without firing moves.
    let mut rt = make(VState::new("listbox", FocusGroupAxis::Auto, Some(false), false, true));
    press(&mut rt, Key::Up);
    assert_eq!(rt.presented_focus_key(), Some("row-0"));
    assert!(rt.state.moves.is_empty(), "clamped virtual start must not fire on_focus_group_move");
    press(&mut rt, Key::End);
    press(&mut rt, Key::Down);
    assert_eq!(rt.presented_focus_key(), Some("row-79"));
    assert_eq!(rt.state.moves, vec![FocusGroupMove::from_parts(79, Some("row-79".into()))]);

    // 3. Horizontal + RTL on virtual `listbox`: Left advances, Right retreats, Up/Down pass through unconsumed.
    let mut rt = make(VState::new("listbox", FocusGroupAxis::Horizontal, Some(false), true, false));
    press(&mut rt, Key::Down);
    press(&mut rt, Key::Up);
    assert_eq!(rt.presented_focus_key(), Some("row-0"));
    assert_eq!(rt.state.unhandled, [Key::Down, Key::Up]);
    press(&mut rt, Key::Left);
    assert_eq!(rt.presented_focus_key(), Some("row-1"));
    press(&mut rt, Key::Right);
    assert_eq!(rt.presented_focus_key(), Some("row-0"));
    assert_eq!(
        rt.state.moves,
        vec![
            FocusGroupMove::from_parts(1, Some("row-1".into())),
            FocusGroupMove::from_parts(0, Some("row-0".into())),
        ]
    );
}

#[test]
fn on_focus_group_move_honors_live_only_on_eager_and_virtual_groups() {
    // 1. Eager focus group with `tx.live_only()` skips view rebuild while updating live state.
    struct EagerLive {
        moves: Vec<FocusGroupMove>,
        active: Live<[f32; 2]>,
    }

    let mut eager_rt = Runtime::new(
        EagerLive { moves: Vec::new(), active: Live::new([0.0, 0.0]) },
        |s: &EagerLive, _: &mut Cx<EagerLive>| {
            col()
                .size(200.0, 100.0)
                .child(el().key("indicator").size(10.0, 10.0).live_offset(&s.active))
                .child(
                    col()
                        .key("grp")
                        .role("listbox")
                        .focus_group()
                        .on_focus_group_move(|s: &mut EagerLive, mv, tx| {
                            s.active.set([mv.index as f32 * 10.0, 0.0]);
                            s.moves.push(mv);
                            tx.live_only();
                        })
                        .child(el().key("a").role("option").size(80.0, 24.0).focusable(true))
                        .child(el().key("b").role("option").size(80.0, 24.0).focusable(true)),
                )
        },
        (200.0, 100.0),
        Env::new(true, 1.0),
    );
    eager_rt.check_live_only(false);
    eager_rt.frame(0.0);
    eager_rt.update(|_, tx| tx.focus("a", true));
    eager_rt.frame(0.0);

    let commits_before = eager_rt.stats.commits;
    let skips_before = eager_rt.frame.live_only_skips;
    press(&mut eager_rt, Key::Down);
    assert_eq!(focused_key(&eager_rt).as_deref(), Some("b"));
    assert_eq!(eager_rt.state.moves, vec![FocusGroupMove::from_parts(1, Some("b".into()))]);
    assert_eq!(eager_rt.stats.commits, commits_before, "live_only move must skip view commit");
    assert_eq!(eager_rt.frame.live_only_skips, skips_before + 1);
    assert_eq!(eager_rt.state.active.get(), [10.0, 0.0]);

    // 2. Virtual focus group with `tx.live_only()` on mounted rows also skips view commit.
    struct VirtLive {
        moves: Vec<FocusGroupMove>,
        active: Live<[f32; 2]>,
    }

    let mut virt_rt = Runtime::new(
        VirtLive { moves: Vec::new(), active: Live::new([0.0, 0.0]) },
        |s: &VirtLive, _: &mut Cx<VirtLive>| {
            col()
                .size(200.0, 120.0)
                .child(el().key("indicator").size(10.0, 10.0).live_offset(&s.active))
                .child(
                    col()
                        .key("vp")
                        .w_full()
                        .h(100.0)
                        .scroll(ScrollSpec { stick_bottom: false })
                        .child(
                            col()
                                .key("vlist")
                                .w_full()
                                .role("listbox")
                                .focus_group()
                                .on_focus_group_move(|s: &mut VirtLive, mv, tx| {
                                    s.active.set([mv.index as f32 * 10.0, 0.0]);
                                    s.moves.push(mv);
                                    tx.live_only();
                                })
                                .growth(GrowthSpec::default())
                                .virtual_rows(
                                    10,
                                    24.0,
                                    |_: &VirtLive, i| Cow::Owned(format!("r-{i}")),
                                    |_: &VirtLive, _| {
                                        el().w_full().h(24.0).role("option").focusable(true)
                                    },
                                ),
                        ),
                )
        },
        (200.0, 120.0),
        Env::new(true, 1.0),
    );
    virt_rt.check_live_only(false);
    virt_rt.frame(0.0);
    virt_rt.update(|_, tx| tx.focus("r-0", true));
    virt_rt.frame(0.0);
    for _ in 0..16 {
        if !virt_rt.core().virtual_window_changed() {
            break;
        }
        virt_rt.frame(1.0 / 60.0);
    }
    assert!(!virt_rt.core().virtual_window_changed(), "initial virtual overscan fill must settle");

    let commits_before = virt_rt.stats.commits;
    let skips_before = virt_rt.frame.live_only_skips;
    press(&mut virt_rt, Key::Down);
    assert_eq!(virt_rt.presented_focus_key(), Some("r-1"));
    assert_eq!(virt_rt.state.moves, vec![FocusGroupMove::from_parts(1, Some("r-1".into()))]);
    assert_eq!(virt_rt.stats.commits, commits_before, "virtual live_only move must skip view commit");
    assert_eq!(virt_rt.frame.live_only_skips, skips_before + 1);
    assert_eq!(virt_rt.state.active.get(), [10.0, 0.0]);
}

#[test]
fn on_focus_group_move_honors_local_only_in_shared_window_app() {
    struct Shared {
        active: usize,
        local_mode: bool,
        views_primary: Rc<Cell<usize>>,
        views_peer: Rc<Cell<usize>>,
    }

    fn main_view(s: &Shared, _: &mut Cx<Shared>) -> El {
        s.views_primary.set(s.views_primary.get() + 1);
        col()
            .size(200.0, 120.0)
            .child(text(format!("active:{}", s.active)).key("status"))
            .child(
                col()
                    .key("grp")
                    .role("listbox")
                    .focus_group()
                    .on_focus_group_move(|s: &mut Shared, mv, tx| {
                        s.active = mv.index;
                        if s.local_mode {
                            tx.local_only();
                        }
                    })
                    .child(el().key("a").role("option").size(80.0, 24.0).focusable(true))
                    .child(el().key("b").role("option").size(80.0, 24.0).focusable(true))
                    .child(el().key("c").role("option").size(80.0, 24.0).focusable(true)),
            )
    }

    fn peer_view(s: &Shared, _: &mut Cx<Shared>) -> El {
        s.views_peer.set(s.views_peer.get() + 1);
        col()
            .size(160.0, 80.0)
            .child(text(format!("peer:{}", s.active)).key("peer-status"))
    }

    let views_primary = Rc::new(Cell::new(0));
    let views_peer = Rc::new(Cell::new(0));
    let (vp, vpeer) = (Rc::clone(&views_primary), Rc::clone(&views_peer));

    let spec = AppSpec::new("Main", (200.0, 120.0), || unreachable!(), main_view);
    let mut app = App::new(spec).init(move || Shared {
        active: 0,
        local_mode: true,
        views_primary: vp,
        views_peer: vpeer,
    });
    let _peer = app.shared_window(SharedWindowSpec::new("peer", "Peer", (160.0, 80.0), peer_view));
    let mut rt = app.headless_runtime((200.0, 120.0), Env::new(true, 1.0));
    rt.frame(0.0);
    rt.with_window("peer", |w| w.frame(0.0)).unwrap();
    rt.update(|_, tx| {
        tx.focus("a", true);
        tx.local_only();
    });
    rt.frame(1.0 / 60.0);
    rt.with_window("peer", |w| w.frame(1.0 / 60.0)).unwrap();

    // 1. With `tx.local_only()`: primary rebuilds, peer does NOT rebuild.
    let (p0, peer0) = (views_primary.get(), views_peer.get());
    rt.key(KeyEvent { key: Key::Down, mods: Mods::default() });
    rt.frame(2.0 / 60.0);
    rt.with_window("peer", |w| w.frame(2.0 / 60.0)).unwrap();
    assert_eq!(rt.state.active, 1);
    assert!(views_primary.get() > p0, "primary must rebuild on local_only move");
    assert_eq!(views_peer.get(), peer0, "local_only on_focus_group_move must not rebuild peer");

    // 2. Without `tx.local_only()`: both primary AND peer rebuild.
    rt.update(|s, tx| {
        s.local_mode = false;
        tx.local_only();
    });
    rt.frame(3.0 / 60.0);
    rt.with_window("peer", |w| w.frame(3.0 / 60.0)).unwrap();
    let (p1, peer1) = (views_primary.get(), views_peer.get());
    rt.key(KeyEvent { key: Key::Down, mods: Mods::default() });
    rt.frame(4.0 / 60.0);
    rt.with_window("peer", |w| w.frame(4.0 / 60.0)).unwrap();
    assert_eq!(rt.state.active, 2);
    assert!(views_primary.get() > p1, "primary must rebuild on shared move");
    assert!(views_peer.get() > peer1, "shared on_focus_group_move must rebuild peer");
}

#[test]
fn virtual_type_select_fallback_without_row_labels_reports_logical_index() {
    const COUNT: usize = 60;
    const ROW_H: f32 = 24.0;
    const VP_H: f32 = 120.0;

    struct State {
        labels: Vec<String>,
        moves: Vec<FocusGroupMove>,
    }

    fn view(s: &State, _: &mut Cx<State>) -> El {
        col().size(240.0, VP_H).child(
            col()
                .key("vp")
                .w_full()
                .h(VP_H)
                .scroll(ScrollSpec { stick_bottom: false })
                .child(
                    col()
                        .key("vlist")
                        .w_full()
                        .role("listbox")
                        .focus_group()
                        .on_focus_group_move(|s: &mut State, mv, _| s.moves.push(mv))
                        .growth(GrowthSpec::default())
                        .virtual_rows(
                            s.labels.len(),
                            ROW_H,
                            |_: &State, i| Cow::Owned(format!("row-{i}")),
                            |s: &State, i| {
                                el().w_full()
                                    .h(ROW_H)
                                    .role("option")
                                    .label(&s.labels[i])
                                    .focusable(true)
                            },
                        )
                        .virtual_overscan(0.0, 0.0),
                ),
        )
    }

    let mut labels: Vec<String> = (0..COUNT).map(|i| format!("Item {i:03}")).collect();
    labels[57] = "Mango".into();
    let mut rt = Runtime::new(
        State { labels, moves: Vec::new() },
        view,
        (240.0, VP_H),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    rt.update(|_, tx| tx.focus("row-0", true));
    rt.frame(0.0);

    // Jump to the tail window (rows 55..60 mounted, row 57 mounted at offset 2 within the slice).
    press(&mut rt, Key::End);
    assert_eq!(rt.presented_focus_key(), Some("row-59"));
    rt.state.moves.clear();

    // Without `virtual_row_labels`, type-select falls back to mounted items and must still report
    // logical virtual row index 57 (not mounted-slice index 2).
    press(&mut rt, Key::Text("m".into()));
    assert_eq!(rt.presented_focus_key(), Some("row-57"));
    assert_eq!(
        rt.state.moves,
        vec![FocusGroupMove::from_parts(57, Some("row-57".into()))]
    );
}

#[test]
fn focus_group_wrap_false_blocks_hidden_highlight_backward_jump() {
    // 1. Eager group with hidden `focus_highlight` and explicit `focus_group_wrap(false)`.
    #[derive(Default)]
    struct Eager {
        moves: Vec<FocusGroupMove>,
    }

    fn eager_view(_: &Eager, _: &mut Cx<Eager>) -> El {
        col().size(160.0, 120.0).child(
            col()
                .key("menu")
                .role("menu")
                .focus_group()
                .focus_group_wrap(false)
                .on_focus_group_move(|s: &mut Eager, mv, _| s.moves.push(mv))
                .children(["first", "second", "last"].into_iter().map(|k| {
                    el().key(k)
                        .role("menuitem")
                        .size(120.0, 24.0)
                        .focusable(true)
                        .focus_highlight(Color::WHITE)
                })),
        )
    }

    let mut rt = Runtime::new(Eager::default(), eager_view, (160.0, 120.0), Env::new(true, 1.0));
    rt.frame(0.0);
    // Focus without keyboard highlight (`shown == false`) on the unselected first item.
    rt.update(|_, tx| tx.focus("first", false));
    rt.frame(0.0);
    press(&mut rt, Key::Up);
    assert_eq!(focused_key(&rt).as_deref(), Some("first"));
    assert!(
        rt.state.moves.is_empty(),
        "focus_group_wrap(false) must not jump backward to last on hidden highlight"
    );

    // 2. Virtual group with hidden `focus_highlight` and explicit `focus_group_wrap(false)`.
    #[derive(Default)]
    struct Virt {
        moves: Vec<FocusGroupMove>,
    }

    fn virt_view(_: &Virt, _: &mut Cx<Virt>) -> El {
        col().size(200.0, 120.0).child(
            col()
                .key("vp")
                .w_full()
                .h(120.0)
                .scroll(ScrollSpec { stick_bottom: false })
                .child(
                    col()
                        .key("vmenu")
                        .w_full()
                        .role("menu")
                        .focus_group()
                        .focus_group_wrap(false)
                        .on_focus_group_move(|s: &mut Virt, mv, _| s.moves.push(mv))
                        .growth(GrowthSpec::default())
                        .virtual_rows(
                            20,
                            24.0,
                            |_: &Virt, i| Cow::Owned(format!("row-{i}")),
                            |_: &Virt, _| {
                                el().w_full()
                                    .h(24.0)
                                    .role("menuitem")
                                    .focusable(true)
                                    .focus_highlight(Color::WHITE)
                            },
                        )
                        .virtual_overscan(0.0, 0.0),
                ),
        )
    }

    let mut vrt = Runtime::new(Virt::default(), virt_view, (200.0, 120.0), Env::new(true, 1.0));
    vrt.frame(0.0);
    vrt.update(|_, tx| tx.focus("row-0", false));
    vrt.frame(0.0);
    press(&mut vrt, Key::Up);
    assert_eq!(vrt.presented_focus_key(), Some("row-0"));
    assert!(
        vrt.state.moves.is_empty(),
        "virtual focus_group_wrap(false) must not jump backward to last on hidden highlight"
    );
}

#[test]
fn chained_auto_press_and_on_focus_group_move_isolate_local_only_flags() {
    struct ChainState {
        presses: usize,
        active: usize,
        move_local: bool,
        views_primary: Rc<Cell<usize>>,
        views_peer: Rc<Cell<usize>>,
    }

    fn main_view(s: &ChainState, _: &mut Cx<ChainState>) -> El {
        s.views_primary.set(s.views_primary.get() + 1);
        col()
            .size(240.0, 100.0)
            .child(text(format!("active:{}", s.active)).key("status"))
            .child(
                row()
                    .key("tabs")
                    .role("tablist")
                    .focus_group()
                    .on_focus_group_move(|s: &mut ChainState, mv, tx| {
                        s.active = mv.index;
                        if s.move_local {
                            tx.local_only();
                        }
                    })
                    .children(["a", "b", "c"].into_iter().map(|k| {
                        el().key(k)
                            .role("tab")
                            .size(60.0, 28.0)
                            .focusable(true)
                            // Sets BOTH `tx.live_only` and `tx.local_only` (via `El::local_only`).
                            .local_only(true)
                            .on_press(|s: &mut ChainState, tx: &mut Tx| {
                                s.presses += 1;
                                tx.live_only();
                            })
                    })),
            )
    }

    fn peer_view(s: &ChainState, _: &mut Cx<ChainState>) -> El {
        s.views_peer.set(s.views_peer.get() + 1);
        col()
            .size(160.0, 80.0)
            .child(text(format!("peer:{}", s.active)).key("peer-status"))
    }

    let views_primary = Rc::new(Cell::new(0));
    let views_peer = Rc::new(Cell::new(0));
    let (vp, vpeer) = (Rc::clone(&views_primary), Rc::clone(&views_peer));

    let spec = AppSpec::new("Main", (240.0, 100.0), || unreachable!(), main_view);
    let mut app = App::new(spec).init(move || ChainState {
        presses: 0,
        active: 0,
        move_local: false,
        views_primary: vp,
        views_peer: vpeer,
    });
    let _peer = app.shared_window(SharedWindowSpec::new("peer", "Peer", (160.0, 80.0), peer_view));
    let mut rt = app.headless_runtime((240.0, 100.0), Env::new(true, 1.0));
    rt.frame(0.0);
    rt.with_window("peer", |w| w.frame(0.0)).unwrap();
    rt.update(|_, tx| {
        tx.focus("a", true);
        tx.local_only();
    });
    rt.frame(1.0 / 60.0);
    rt.with_window("peer", |w| w.frame(1.0 / 60.0)).unwrap();

    // 1. Auto-press sets both `live_only` and `local_only`, while `on_focus_group_move` is shared:
    //    `take_chain_flags` must clear `local_only` so the shared move rebuilds both windows.
    let (p0, peer0) = (views_primary.get(), views_peer.get());
    rt.key(KeyEvent { key: Key::Right, mods: Mods::default() });
    rt.frame(2.0 / 60.0);
    rt.with_window("peer", |w| w.frame(2.0 / 60.0)).unwrap();
    assert_eq!((rt.state.presses, rt.state.active), (1, 1));
    assert!(views_primary.get() > p0, "primary must rebuild on shared chained move");
    assert!(
        views_peer.get() > peer0,
        "local_only from auto-press must not leak into shared on_focus_group_move"
    );

    // 2. When `on_focus_group_move` also calls `tx.local_only()`, primary rebuilds and peer does not.
    rt.update(|s, tx| {
        s.move_local = true;
        tx.local_only();
    });
    rt.frame(3.0 / 60.0);
    rt.with_window("peer", |w| w.frame(3.0 / 60.0)).unwrap();
    let (p1, peer1) = (views_primary.get(), views_peer.get());
    rt.key(KeyEvent { key: Key::Right, mods: Mods::default() });
    rt.frame(4.0 / 60.0);
    rt.with_window("peer", |w| w.frame(4.0 / 60.0)).unwrap();
    assert_eq!((rt.state.presses, rt.state.active), (2, 2));
    assert!(views_primary.get() > p1, "primary must rebuild on local_only chained move");
    assert_eq!(views_peer.get(), peer1, "peer must not rebuild when both handlers stay local");
}

#[test]
fn focus_group_memory_and_active_control_tab_entry_without_changing_aria() {
    #[derive(Default)]
    struct State {
        active: Option<&'static str>,
    }
    fn view(s: &State, _: &mut Cx<State>) -> El {
        let mut grp = row()
            .key("grp")
            .role("toolbar")
            .focus_group()
            .focus_group_memory(true)
            .child(el().key("a").role("button").label("A").focusable(true).size(30.0, 30.0))
            .child(el().key("b").role("button").label("B").focusable(true).size(30.0, 30.0))
            .child(el().key("c").role("button").label("C").focusable(true).size(30.0, 30.0));
        if let Some(k) = s.active {
            grp = grp.focus_group_active(k);
        }
        col().size(200.0, 100.0)
            .child(el().key("before").role("button").label("Before").focusable(true).size(30.0, 30.0))
            .child(grp)
            .child(el().key("after").role("button").label("After").focusable(true).size(30.0, 30.0))
    }
    let mut rt = Runtime::new(State::default(), view, (200.0, 100.0), Env::new(true, 1.0));
    rt.frame(0.0);
    let tab = |r: &mut Runtime<State>, shift: bool| {
        r.key(KeyEvent { key: Key::Tab, mods: Mods { shift, ..Mods::default() } });
        r.frame(1.0 / 60.0);
    };
    tab(&mut rt, false);
    assert_eq!(focused_key(&rt).as_deref(), Some("before"));
    tab(&mut rt, false);
    assert_eq!(focused_key(&rt).as_deref(), Some("a"));
    press(&mut rt, Key::Right);
    assert_eq!(focused_key(&rt).as_deref(), Some("b"));
    // Tab out, then Shift+Tab back in: remembers "b".
    tab(&mut rt, false);
    assert_eq!(focused_key(&rt).as_deref(), Some("after"));
    tab(&mut rt, true);
    assert_eq!(focused_key(&rt).as_deref(), Some("b"));

    // Explicit focus_group_active("c") overrides memory on entry without setting aria-selected.
    tab(&mut rt, false);
    rt.update(|s, _| s.active = Some("c"));
    rt.frame(1.0 / 60.0);
    let c_node = rt.tree.nodes.iter().find(|n| n.key.as_deref() == Some("c")).unwrap();
    assert!(!c_node.focus.selected);
    tab(&mut rt, true);
    assert_eq!(focused_key(&rt).as_deref(), Some("c"));
}
