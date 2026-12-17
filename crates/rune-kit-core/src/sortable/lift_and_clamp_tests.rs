//! Tests for [`SortableLiftStyle`], [`SortableKeyboardMode::DirectArrows`], and
//! [`SortableList::clamp_drag_to_viewport`].

use std::borrow::Cow;

use rune::{Cx, El, Env, Key, KeyEvent, Mods, PaintCommand, Runtime, ScrollSpec, col, el, row, text};

use super::ghost::{GhostOptions, clamp_ghost_window_pos_with_grab, clamp_lift_shift};
use super::*;
use crate::Kit;

fn settle<S: 'static>(rt: &mut Runtime<S>) {
    for _ in 0..60 {
        if !rt.frame(1.0 / 60.0) && rt.wake_deadline().is_none() {
            break;
        }
    }
}

fn find_el<S: 'static>(rt: &Runtime<S>, key: &str) -> Option<rune::ElementInfo> {
    rt.elements().into_iter().find(|e| e.key.as_deref() == Some(key))
}

fn rect_of<S: 'static>(rt: &Runtime<S>, key: &str) -> [f32; 4] {
    find_el(rt, key).unwrap_or_else(|| panic!("missing element {key:?}")).rect
}

#[test]
fn sortable_lift_style_flat_omits_fill_and_applies_layer_opacity_eager_and_virtual() {
    assert_eq!(SortableLiftStyle::default(), SortableLiftStyle::Elevated);
    assert_eq!(SortableLiftStyle::flat(), SortableLiftStyle::Flat { opacity: DEFAULT_FLAT_LIFT_OPACITY });
    assert_eq!(SortableLiftStyle::flat_with(2.0), SortableLiftStyle::Flat { opacity: 1.0 });
    assert_eq!(SortableLiftStyle::flat_with(-1.0), SortableLiftStyle::Flat { opacity: 0.0 });
    assert_eq!(SortableLiftStyle::flat_with(f32::NAN), SortableLiftStyle::Flat { opacity: DEFAULT_FLAT_LIFT_OPACITY });

    struct App {
        items: Vec<&'static str>,
        drag: SortableState,
        lift_style: SortableLiftStyle,
    }

    fn view(s: &App, _: &mut Cx<App>) -> El {
        let k = Kit::neutral(true);
        let list = SortableList::new("flat")
            .items(
                s.items
                    .iter()
                    .map(|&id| SortableItem::new(id, id, el().size(200.0, 40.0).child(text(id)))),
            )
            .lift_style(s.lift_style)
            .state(&s.drag, |a: &mut App| &mut a.drag)
            .build(&k);
        col().size(240.0, 200.0).child(list)
    }

    let run = |lift_style: SortableLiftStyle| -> (bool, bool) {
        let mut rt = Runtime::new(
            App { items: vec!["a", "b", "c"], drag: SortableState::new(), lift_style },
            view,
            (240.0, 200.0),
            Env::new(true, 1.0),
        );
        settle(&mut rt);
        let r = rect_of(&rt, &item_key("flat", "a"));
        let (cx, cy) = (r[0] + r[2] * 0.5, r[1] + r[3] * 0.5);
        rt.pointer_move(cx, cy);
        rt.pointer_down(cx, cy);
        rt.pointer_move(cx, cy + 20.0);
        let snap = rt.frame_snapshot(1.0 / 60.0);
        let inner_idx = rt
            .elements()
            .iter()
            .position(|e| e.path.ends_with("/flat-item-a/inner"))
            .expect("inner element");
        let has_inner_fill = snap.snapshot.commands.iter().any(|cmd| {
            matches!(cmd, PaintCommand::Fill { element_index: Some(ei), .. } if *ei == inner_idx)
        });
        let has_flat_opacity = snap.snapshot.commands.iter().any(|cmd| {
            matches!(cmd, PaintCommand::PushOpacityGroup(a) if (*a - DEFAULT_FLAT_LIFT_OPACITY).abs() < 1e-2)
        });
        (has_inner_fill, has_flat_opacity)
    };

    let (elev_fill, elev_flat_op) = run(SortableLiftStyle::Elevated);
    assert!(elev_fill, "Elevated lift style paints surface fill");
    assert!(!elev_flat_op, "Elevated lift style does not apply flat opacity");

    let (flat_fill, flat_op) = run(SortableLiftStyle::flat());
    assert!(!flat_fill, "Flat lift style omits over(layer_02, bg_base) surface fill");
    assert!(flat_op, "Flat lift style applies layer_opacity(0.72)");

    // Virtual offscreen_lift also honours SortableLiftStyle::Flat.
    struct VApp {
        items: Vec<String>,
        drag: SortableState,
    }
    fn vview(s: &VApp, _: &mut Cx<VApp>) -> El {
        let k = Kit::neutral(true);
        let list = SortableList::new("vflat")
            .virtual_rows(
                s.items.len(),
                40.0,
                |a: &VApp, i| Cow::Owned(a.items[i].clone()),
                |a: &VApp, i| {
                    let id = a.items[i].clone();
                    SortableItem::new(id.clone(), id.clone(), el().size(200.0, 40.0).child(text(id)))
                },
            )
            .lift_style(SortableLiftStyle::flat_with(0.6))
            .state(&s.drag, |a: &mut VApp| &mut a.drag)
            .build(&k);
        col().w_full().h_full().child(col().w_full().grow(1.0).min_h(0.0).child(list))
    }
    let mut vrt = Runtime::new(
        VApp { items: (0..200).map(|i| format!("r{i}")).collect(), drag: SortableState::new() },
        vview,
        (240.0, 160.0),
        Env::new(true, 1.0),
    );
    settle(&mut vrt);
    let r0 = rect_of(&vrt, &item_key("vflat", "r0"));
    let (cx, cy) = (r0[0] + r0[2] * 0.5, r0[1] + r0[3] * 0.5);
    vrt.pointer_move(cx, cy);
    vrt.pointer_down(cx, cy);
    vrt.pointer_move(cx, cy + 16.0);
    settle(&mut vrt);
    // Scroll far down so row 0 leaves the virtual window and mounts the offscreen flat-lift copy.
    vrt.update(|_, tx| tx.scroll_to_y(scroll_viewport_key("vflat"), 100.0 * 44.0));
    settle(&mut vrt);
    assert!(find_el(&vrt, &item_key("vflat", "r0")).is_none(), "r0 must unmount after scrolling offscreen");
    let r100 = rect_of(&vrt, &item_key("vflat", "r100"));
    vrt.pointer_move(cx, r100[1] + 4.0);
    settle(&mut vrt);
    let vsnap = vrt.frame_snapshot(1.0 / 60.0);
    let ghost_idx = vrt
        .elements()
        .iter()
        .position(|e| e.key.as_deref() == Some("vflat-ghost"))
        .expect("offscreen flat-lift ghost must mount");
    let ghost_fill = vsnap.snapshot.commands.iter().any(|cmd| {
        matches!(cmd, PaintCommand::Fill { element_index: Some(ei), .. } if *ei == ghost_idx)
    });
    let ghost_op = vsnap.snapshot.commands.iter().any(|cmd| {
        matches!(cmd, PaintCommand::PushOpacityGroup(a) if (*a - 0.6).abs() < 1e-2)
    });
    assert!(!ghost_fill, "Flat offscreen_lift must omit surface fill");
    assert!(ghost_op, "Flat offscreen_lift must apply layer_opacity(0.6)");
}

#[test]
fn sortable_direct_arrows_mode_reorders_on_bare_arrows_and_leaves_space_enter_and_child_inputs() {
    struct App {
        items: Vec<&'static str>,
        drag: SortableState,
        activations: u32,
        child_arrows: u32,
    }

    fn view(s: &App, _: &mut Cx<App>) -> El {
        let k = Kit::neutral(true);
        let accent = k.c.bg_accent;
        let list = SortableList::new("da")
            .keyboard_mode(SortableKeyboardMode::DirectArrows)
            .items(s.items.iter().map(|&id| {
                SortableItem::with_handle(id, id, move |h| {
                    row()
                        .size(220.0, 32.0)
                        .gap(8.0)
                        .child(h.bind(el().key(format!("grip-{id}")).size(24.0, 24.0).fill(accent)))
                        .child(
                            el().key(format!("child-in-{id}"))
                                .size(120.0, 24.0)
                                .focusable(true)
                                .on_key(|a: &mut App, ev: &KeyEvent, _| {
                                    if matches!(ev.key, Key::Up | Key::Down) {
                                        a.child_arrows += 1;
                                        return true;
                                    }
                                    false
                                }),
                        )
                })
                .on_press(|a: &mut App| a.activations += 1)
            }))
            .state(&s.drag, |a: &mut App| &mut a.drag)
            .on_move(|a: &mut App, mv| {
                let it = a.items.remove(mv.from_index);
                a.items.insert(mv.to_index, it);
            })
            .build(&k);
        col().size(240.0, 160.0).child(list)
    }

    let mut rt = Runtime::new(
        App { items: vec!["a", "b", "c"], drag: SortableState::new(), activations: 0, child_arrows: 0 },
        view,
        (240.0, 160.0),
        Env::new(true, 1.0),
    );
    settle(&mut rt);

    // Focus handle `grip-a` and press bare ArrowDown -> immediately moves a below b.
    rt.update(|_, tx| tx.focus("grip-a", true));
    settle(&mut rt);
    rt.key(KeyEvent { key: Key::Down, mods: Mods::default() });
    settle(&mut rt);
    assert_eq!(rt.state.items, vec!["b", "a", "c"]);
    assert!(!rt.state.drag.keyboard_lifted_id().is_some(), "DirectArrows commits immediately without lifting");

    // Space and Enter do NOT enter keyboard lift mode.
    rt.key(KeyEvent { key: Key::Enter, mods: Mods::default() });
    rt.key(KeyEvent { key: Key::Text(" ".into()), mods: Mods::default() });
    settle(&mut rt);
    assert!(!rt.state.drag.keyboard_lifted_id().is_some());

    // Bare ArrowUp moves a back to index 0.
    rt.key(KeyEvent { key: Key::Up, mods: Mods::default() });
    settle(&mut rt);
    assert_eq!(rt.state.items, vec!["a", "b", "c"]);

    // Focusing a non-handle child input leaves ArrowDown untouched for the child.
    rt.update(|_, tx| tx.focus("child-in-a", true));
    settle(&mut rt);
    rt.key(KeyEvent { key: Key::Down, mods: Mods::default() });
    settle(&mut rt);
    assert_eq!(rt.state.child_arrows, 1);
    assert_eq!(rt.state.items, vec!["a", "b", "c"]);
}

#[test]
fn sortable_clamp_drag_to_viewport_math_and_runtime_ghost_and_lift() {
    // Unit check: custom compact ghost (40 pt) grabbed near bottom of a 200 pt item (grab_y = 160)
    // clamps grab_offset[1] into 0..=40 so gy tracks the pointer across [by, by + bh - 40] instead
    // of freezing at `by`.
    let bounds = Some([10.0, 50.0, 200.0, 120.0]);
    let opts = GhostOptions { lock_x: false, clamp_to_viewport: true };
    let p_mid = clamp_ghost_window_pos_with_grab(
        [20.0, 130.0 - 160.0],
        Some([20.0, 130.0]),
        Some([0.0, 160.0]),
        None,
        bounds,
        [180.0, 40.0],
        opts,
    );
    assert!((p_mid[1] - 90.0).abs() < 1e-3, "clamped grab_y=40 lets gy move to 90 (not frozen at 50): {p_mid:?}");

    // Unit check: Lift clamping keeps inner window y inside [vy, (vy + vh - card_h).max(vy)].
    let (shift_hi, vh) = clamp_lift_shift(-200.0, Some([0.0, 100.0, 200.0, 40.0]), 0.0, Some([0.0, 50.0, 200.0, 120.0]));
    assert_eq!(vh, Some(120.0));
    assert!((100.0 + shift_hi - 50.0).abs() < 1e-3, "clamped to top edge vy=50: {shift_hi}");

    let (shift_lo, _) = clamp_lift_shift(300.0, Some([0.0, 100.0, 200.0, 40.0]), 0.0, Some([0.0, 50.0, 200.0, 120.0]));
    assert!((100.0 + shift_lo - 130.0).abs() < 1e-3, "clamped to bottom edge vy+vh-card_h=130: {shift_lo}");

    // Runtime check: Lift mode with tall item (180 pt) inside 100 pt viewport keeps outer slot at
    // min_h(180) while capping inner to max_h(100) and keeping inner inside [vy, vy + vh].
    struct LiftApp {
        drag: SortableState,
    }
    fn lift_view(s: &LiftApp, _: &mut Cx<LiftApp>) -> El {
        let k = Kit::neutral(true);
        let list = SortableList::new("clift")
            .scroll(ScrollSpec::default())
            .clamp_drag_to_viewport(true)
            .items([
                SortableItem::new("tall", "Tall", el().size(180.0, 180.0).child(text("Tall"))),
                SortableItem::new("next", "Next", el().size(180.0, 40.0).child(text("Next"))),
            ])
            .state(&s.drag, |a: &mut LiftApp| &mut a.drag)
            .build(&k);
        col().size(220.0, 100.0).child(list)
    }

    let mut lrt = Runtime::new(LiftApp { drag: SortableState::new() }, lift_view, (220.0, 100.0), Env::new(true, 1.0));
    settle(&mut lrt);
    let slot_before = rect_of(&lrt, &item_key("clift", "tall"));
    assert!((slot_before[3] - 180.0).abs() < 1.0);
    lrt.pointer_move(90.0, 20.0);
    lrt.pointer_down(90.0, 20.0);
    lrt.pointer_move(90.0, 90.0);
    settle(&mut lrt);
    let slot_during = rect_of(&lrt, &item_key("clift", "tall"));
    let inner_during = lrt
        .elements()
        .into_iter()
        .find(|e| e.path.ends_with("/clift-item-tall/inner"))
        .expect("tall inner")
        .rect;
    assert!((slot_during[3] - 180.0).abs() < 1.0, "outer slot preserves min_h(180): {slot_during:?}");
    assert!(inner_during[3] <= 100.5, "inner capped to vh=100: {inner_during:?}");
    assert!(inner_during[1] >= -0.5 && inner_during[1] + inner_during[3] <= 100.5, "inner stays in viewport: {inner_during:?}");

    // Runtime check: Ghost mode with tall item (180 pt) inside 100 pt viewport caps ghost height to 100.
    struct GhostApp {
        drag: SortableState,
    }
    fn ghost_view(s: &GhostApp, _: &mut Cx<GhostApp>) -> El {
        let k = Kit::neutral(true);
        let list = SortableList::new("cghost")
            .scroll(ScrollSpec::default())
            .drag_presentation(SortableDragPresentation::ghost())
            .clamp_drag_to_viewport(true)
            .items([
                SortableItem::new("tall", "Tall", el().size(180.0, 180.0).child(text("Tall"))),
                SortableItem::new("next", "Next", el().size(180.0, 40.0).child(text("Next"))),
            ])
            .state(&s.drag, |a: &mut GhostApp| &mut a.drag)
            .build(&k);
        col().size(220.0, 100.0).child(list)
    }

    let mut grt = Runtime::new(GhostApp { drag: SortableState::new() }, ghost_view, (220.0, 100.0), Env::new(true, 1.0));
    settle(&mut grt);
    grt.pointer_move(90.0, 20.0);
    grt.pointer_down(90.0, 20.0);
    grt.pointer_move(90.0, 80.0);
    settle(&mut grt);
    let ghost_rect = rect_of(&grt, &drag_ghost_key("cghost"));
    assert!(ghost_rect[3] <= 100.5, "ghost height capped to vh=100: {ghost_rect:?}");
    assert!(ghost_rect[1] >= -0.5 && ghost_rect[1] + ghost_rect[3] <= 100.5, "ghost clamped inside viewport: {ghost_rect:?}");
}

#[test]
fn ghost_and_lift_clamp_sanitize_non_finite_inputs_and_avoid_f32_overflow() {
    let unclamped = GhostOptions { lock_x: false, clamp_to_viewport: false };
    let clamped = GhostOptions { lock_x: false, clamp_to_viewport: true };
    let locked = GhostOptions { lock_x: true, clamp_to_viewport: true };

    // 1. Non-finite raw coordinates sanitize to 0.0 before optional clamping / locking.
    assert_eq!(
        clamp_ghost_window_pos_with_grab([f32::NAN, f32::INFINITY], None, None, None, None, [50.0, 20.0], unclamped),
        [0.0, 0.0],
    );
    assert_eq!(
        clamp_ghost_window_pos_with_grab(
            [f32::NEG_INFINITY, f32::NAN],
            None,
            None,
            Some(f32::NAN),
            Some([10.0, 20.0, 200.0, 100.0]),
            [50.0, 20.0],
            locked,
        ),
        [10.0, 20.0],
    );

    // 2. Extreme finite bounds where `bx + bw` overflows f32 still clamp accurately in f64.
    let overflow_pos = clamp_ghost_window_pos_with_grab(
        [2.0e38, 2.0e38],
        None,
        None,
        None,
        Some([1.0e38, 1.0e38, 3.0e38, 3.0e38]),
        [3.0e38, 3.0e38],
        clamped,
    );
    assert_eq!(overflow_pos, [1.0e38, 1.0e38]);

    let max_pos = clamp_ghost_window_pos_with_grab(
        [f32::MAX, f32::MAX],
        Some([f32::MAX, f32::MAX]),
        Some([0.0, 0.0]),
        None,
        Some([2.0e38, 2.0e38, 2.0e38, 2.0e38]),
        [0.0, 0.0],
        clamped,
    );
    assert!(max_pos[0].is_finite() && max_pos[1].is_finite());

    // 3. `clamp_lift_shift` sanitizes non-finite raw_shift on early return and clamps in f64.
    for bad in [f32::NAN, f32::INFINITY, f32::NEG_INFINITY] {
        assert_eq!(clamp_lift_shift(bad, None, 0.0, None), (0.0, None));
        assert_eq!(
            clamp_lift_shift(bad, Some([0.0, f32::NAN, 100.0, 40.0]), 0.0, Some([0.0, 0.0, 100.0, 100.0])),
            (0.0, None),
        );
        let (shift, vh) = clamp_lift_shift(bad, Some([0.0, 10.0, 100.0, 40.0]), 0.0, Some([0.0, 50.0, 100.0, 120.0]));
        assert_eq!((shift, vh), (40.0, Some(120.0)));
    }
    let (ov_shift, ov_vh) = clamp_lift_shift(
        1.0e38,
        Some([0.0, 1.0e38, 100.0, 3.0e38]),
        0.0,
        Some([0.0, 1.0e38, 100.0, 3.0e38]),
    );
    assert_eq!((ov_shift, ov_vh), (0.0, Some(3.0e38)));

    let (huge_delta_shift, _) = clamp_lift_shift(
        0.0,
        Some([0.0, f32::MAX, 100.0, 40.0]),
        -f32::MAX,
        Some([0.0, 0.0, 100.0, 100.0]),
    );
    assert_eq!(huge_delta_shift, f32::MIN);
}