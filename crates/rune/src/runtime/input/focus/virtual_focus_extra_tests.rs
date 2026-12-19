//! Additional headless `Runtime` tests for offscreen `VirtualFocus`: `press_on_space_release`
//! arming/cancellation, same-row multi-item roving sibling navigation, and row-only keymaps.

use std::borrow::Cow;
use std::collections::HashSet;

use super::super::{ROW_H, VP_H, press, virtual_range};
use super::{click, focused_path, scroll_bottom, scroll_to_y, settle};
use crate::{
    Cx, El, Env, FocusGroupAxis, GrowthSpec, Key, KeyEvent, Keymap, Mods, Runtime, ScrollSpec, col,
    el, row,
};

fn space_ev() -> KeyEvent {
    KeyEvent {
        key: Key::Text(" ".into()),
        mods: Mods::default(),
    }
}

fn ctrl_ev(c: char) -> KeyEvent {
    KeyEvent {
        key: Key::Command(c),
        mods: Mods {
            ctrl: true,
            ..Mods::default()
        },
    }
}

#[test]
fn offscreen_space_release_arms_cancels_on_escape_and_disarms_on_delete() {
    struct S {
        ids: Vec<usize>,
        pressed: usize,
        pressing: Vec<bool>,
        sibling_ups: usize,
    }

    fn view(s: &S, _: &mut Cx<S>) -> El {
        col()
            .size(240.0, 140.0)
            .child(
                el().key("sib")
                    .size(240.0, 20.0)
                    .on_key_up(|s: &mut S, ev, _| {
                        if ev.key == Key::Text(" ".into()) {
                            s.sibling_ups += 1;
                            true
                        } else {
                            false
                        }
                    }),
            )
            .child(
                col()
                    .key("pane")
                    .size(240.0, 120.0)
                    .scroll(ScrollSpec {
                        stick_bottom: false,
                    })
                    .child(
                        col()
                            .key("rows")
                            .growth(GrowthSpec::default())
                            .virtual_rows(
                                s.ids.len(),
                                40.0,
                                |s: &S, i| Cow::Owned(format!("r{}", s.ids[i])),
                                |_: &S, _| {
                                    el().size(240.0, 40.0)
                                        .focusable(true)
                                        .press_on_space_release()
                                        .on_press(|s: &mut S| s.pressed += 1)
                                        .on_pressing_change(|s: &mut S, p, _| s.pressing.push(p))
                                },
                            ),
                    ),
            )
    }

    let mut rt = Runtime::new(
        S {
            ids: (0..64).collect(),
            pressed: 0,
            pressing: Vec::new(),
            sibling_ups: 0,
        },
        view,
        (240.0, 140.0),
        Env::new(true, 1.0),
    );
    rt.set_system_reduced_motion(true);
    settle(&mut rt);

    click(&mut rt, "r2");
    assert_eq!(rt.state.pressed, 1);
    rt.state.pressed = 0;
    rt.state.pressing.clear();

    scroll_bottom(&mut rt, "pane");
    assert!(rt.find("r2").is_none());
    assert!(focused_path(&rt).is_some_and(|p| p.ends_with("/r2")));

    // Space down arms without firing on_press; repeats stay ignored.
    rt.key(space_ev());
    rt.frame(0.0);
    assert_eq!(rt.state.pressed, 0);
    assert_eq!(rt.state.pressing, vec![true]);
    assert!(rt.core().kbd.armed_space.is_held() && rt.wants_key_up());

    rt.repeat_key(space_ev());
    rt.frame(0.0);
    assert_eq!(rt.state.pressed, 0);
    assert_eq!(rt.state.pressing, vec![true]);

    // Escape cancels the armed hold so a subsequent Space key-up does not fire on_press.
    rt.key(KeyEvent {
        key: Key::Escape,
        mods: Mods::default(),
    });
    rt.frame(0.0);
    assert_eq!(rt.state.pressed, 0);
    assert_eq!(rt.state.pressing, vec![true, false]);
    assert!(!rt.core().kbd.armed_space.is_held());
    rt.key_up(space_ev());
    rt.frame(0.0);
    assert_eq!(rt.state.pressed, 0);

    // Space down + Space up fires on_press exactly once and releases pressing state.
    rt.state.pressing.clear();
    rt.key(space_ev());
    rt.frame(0.0);
    assert_eq!(rt.state.pressed, 0);
    assert!(rt.key_up(space_ev()));
    rt.frame(0.0);
    assert_eq!(rt.state.pressed, 1);
    assert_eq!(
        rt.state.sibling_ups, 0,
        "sibling on_key_up must not steal offscreen Space release"
    );
    assert_eq!(rt.state.pressing, vec![true, false]);
    assert!(!rt.core().kbd.armed_space.is_held());

    // Armed offscreen with pruned path_ids (UNMAPPED_VIRTUAL_NODE) -> remount -> Space up activates once.
    rt.state.pressed = 0;
    rt.state.pressing.clear();
    let r2_path = focused_path(&rt).unwrap().to_owned();
    rt.core_mut().tree.path_ids.remove(r2_path.as_str());
    rt.key(space_ev());
    rt.frame(0.0);
    assert_eq!(rt.state.pressed, 0);
    assert!(rt.core().kbd.armed_space.is_held() && rt.wants_key_up());
    scroll_to_y(&mut rt, "pane", 0.0);
    assert!(rt.find("r2").is_some());
    assert!(rt.core().kbd.armed_space.is_held() && rt.wants_key_up());
    assert!(rt.key_up(space_ev()));
    rt.frame(0.0);
    assert_eq!(rt.state.pressed, 1);
    assert_eq!(rt.state.pressing, vec![true, false]);
    assert_eq!(rt.state.sibling_ups, 0);

    // Armed onscreen -> scrolled offscreen -> Space up activates once without sibling interference.
    rt.state.pressed = 0;
    rt.state.pressing.clear();
    rt.key(space_ev());
    rt.frame(0.0);
    assert_eq!(rt.state.pressed, 0);
    scroll_bottom(&mut rt, "pane");
    assert!(rt.find("r2").is_none());
    assert!(rt.core().kbd.armed_space.is_held() && rt.wants_key_up());
    assert!(rt.key_up(space_ev()));
    rt.frame(0.0);
    assert_eq!(rt.state.pressed, 1);
    assert_eq!(rt.state.sibling_ups, 0);

    // Deleting the armed offscreen row disarms it cleanly and suppresses later Space key-up.
    rt.state.pressed = 0;
    rt.state.pressing.clear();
    rt.key(space_ev());
    rt.frame(0.0);
    assert_eq!(rt.state.pressing, vec![true]);
    rt.update(|s, _| s.ids.retain(|&id| id != 2));
    settle(&mut rt);
    assert_eq!(rt.state.pressing, vec![true, false]);
    assert!(!rt.core().kbd.armed_space.is_held());
    rt.key_up(space_ev());
    rt.frame(0.0);
    assert_eq!(rt.state.pressed, 0);
}

#[test]
fn offscreen_roving_navigates_same_row_siblings_before_adjacent_rows() {
    struct S {
        role: &'static str,
        disabled: HashSet<usize>,
    }

    fn view(s: &S, _: &mut Cx<S>) -> El {
        col().size(240.0, VP_H).child(
            col()
                .key("vp")
                .w_full()
                .h(VP_H)
                .scroll(ScrollSpec {
                    stick_bottom: false,
                })
                .child(
                    col()
                        .key("list")
                        .w_full()
                        .role(s.role)
                        .focus_group()
                        .focus_group_axis(FocusGroupAxis::Both)
                        .growth(GrowthSpec::default())
                        .virtual_rows(
                            64,
                            ROW_H,
                            |_: &S, i| Cow::Owned(format!("row-{i}")),
                            |s: &S, i| {
                                let dis = s.disabled.contains(&i);
                                row()
                                    .size(240.0, ROW_H)
                                    .child(
                                        el().key(format!("a-{i}"))
                                            .size(100.0, ROW_H)
                                            .role("option")
                                            .focusable(true)
                                            .disabled(dis),
                                    )
                                    .child(
                                        el().key(format!("b-{i}"))
                                            .size(100.0, ROW_H)
                                            .role("option")
                                            .focusable(true)
                                            .disabled(dis),
                                    )
                            },
                        )
                        .virtual_overscan(0.0, 0.0),
                ),
        )
    }

    let make = |role: &'static str| {
        let mut rt = Runtime::new(
            S {
                role,
                disabled: HashSet::new(),
            },
            view,
            (240.0, VP_H),
            Env::new(true, 1.0),
        );
        rt.set_system_reduced_motion(true);
        settle(&mut rt);
        rt
    };

    let mut rt = make("listbox");
    rt.update(|_, tx| tx.focus("a-2", true));
    settle(&mut rt);

    // ArrowRight moves to same-row sibling b-2 instead of jumping to row-3.
    scroll_bottom(&mut rt, "vp");
    assert!(!virtual_range(&rt).contains(&2));
    press(&mut rt, Key::Right);
    settle(&mut rt);
    assert_eq!(rt.presented_focus_key(), Some("b-2"));

    // ArrowLeft moves back to same-row sibling a-2 instead of jumping to row-1.
    scroll_bottom(&mut rt, "vp");
    press(&mut rt, Key::Left);
    settle(&mut rt);
    assert_eq!(rt.presented_focus_key(), Some("a-2"));

    // ArrowDown also respects same-row sibling order, then advances to row-3.
    scroll_bottom(&mut rt, "vp");
    press(&mut rt, Key::Down);
    settle(&mut rt);
    assert_eq!(rt.presented_focus_key(), Some("b-2"));

    scroll_bottom(&mut rt, "vp");
    press(&mut rt, Key::Down);
    settle(&mut rt);
    assert_eq!(rt.presented_focus_key(), Some("a-3"));

    // Clamped `list`: ArrowLeft from b-0 moves to a-0 while unmounted; from a-0 remounts a-0.
    let mut clamped = make("list");
    clamped.update(|_, tx| tx.focus("b-0", true));
    settle(&mut clamped);
    scroll_bottom(&mut clamped, "vp");
    press(&mut clamped, Key::Left);
    settle(&mut clamped);
    assert_eq!(clamped.presented_focus_key(), Some("a-0"));

    scroll_bottom(&mut clamped, "vp");
    press(&mut clamped, Key::Left);
    settle(&mut clamped);
    assert_eq!(clamped.presented_focus_key(), Some("a-0"));
}

#[test]
fn offscreen_row_only_keymap_works_without_mounted_keymaps() {
    #[derive(Default)]
    struct S {
        fired: usize,
    }

    fn view(_: &S, _: &mut Cx<S>) -> El {
        col().size(240.0, 120.0).child(
            col()
                .key("pane")
                .size(240.0, 120.0)
                .scroll(ScrollSpec {
                    stick_bottom: false,
                })
                .child(
                    col()
                        .key("rows")
                        .growth(GrowthSpec::default())
                        .virtual_rows(
                            64,
                            40.0,
                            |_: &S, i| Cow::Owned(format!("r{i}")),
                            |_: &S, i| {
                                let item = el().size(240.0, 40.0).focusable(true);
                                if i == 2 {
                                    item.key_context("PinnedRow").on_action_id(
                                        "row.only",
                                        |s: &mut S, _| {
                                            s.fired += 1;
                                            true
                                        },
                                    )
                                } else {
                                    item
                                }
                            },
                        ),
                ),
        )
    }

    let km = Keymap::new().bind_when("ctrl+j", "PinnedRow", "row.only");
    let mut rt =
        Runtime::new(S::default(), view, (240.0, 120.0), Env::new(true, 1.0)).with_keymap(km);
    rt.set_system_reduced_motion(true);
    settle(&mut rt);

    click(&mut rt, "r2");
    scroll_bottom(&mut rt, "pane");
    assert!(rt.find("r2").is_none());
    assert!(rt.active_key_context().has_tag("PinnedRow"));
    assert!(rt.core().is_action_available("row.only"));

    rt.key(ctrl_ev('j'));
    settle(&mut rt);
    assert_eq!(rt.state.fired, 1);
}
