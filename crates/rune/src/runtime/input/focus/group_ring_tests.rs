//! Tests for input-group focus ring controls (`#4249`):
//! - [`El::focus_within_ring_except`]: descendant-scoped child exclusion from `focus_within_ring`
//!   and `focus_visible_within_ring`.
//! - [`El::focus_ring_always`]: modality-agnostic display for explicit `focus_ring`,
//!   `focus_ring_for`, and `focus_visible_within_ring`.
//! - Unchanged keyboard-only / non-excluding defaults, `PaintKeep` parity, `El::cache` scoping,
//!   and `El`/`Tx` size invariants.

#[allow(unused_imports)]
use rune_runtime_paint::paint_ext::*;
#[allow(unused_imports)]
use crate::runtime::paint::PaintSlotExt as _;
use crate::edit::TextEdit;
use crate::render::Instance;
use crate::runtime::paint::cache_layer::RasterPhase;
use crate::{Color, Cx, El, Env, Key, KeyEvent, Mods, Runtime, TextStyle, Tx, col, el, row, text_input};

const GROUP_RING: Color = Color { r: 0.1, g: 0.55, b: 0.98, a: 1.0 };
const BTN_RING: Color = Color { r: 0.95, g: 0.35, b: 0.15, a: 1.0 };
const CARD_RING: Color = Color { r: 0.2, g: 0.8, b: 0.35, a: 1.0 };
const OTHER_RING: Color = Color { r: 0.85, g: 0.2, b: 0.85, a: 1.0 };
const FILL: Color = Color { r: 0.2, g: 0.2, b: 0.24, a: 1.0 };
const REST_BORDER: Color = Color { r: 0.4, g: 0.4, b: 0.45, a: 1.0 };

fn approx4(a: [f32; 4], b: [f32; 4]) -> bool {
    a.iter().zip(b).all(|(x, y)| (x - y).abs() < 1e-4)
}

fn ring_colors<S: 'static>(rt: &Runtime<S>) -> Vec<[f32; 4]> {
    rt.instances
        .iter()
        .filter(|i| i.fill == [0.0; 4] && i.border[3] > 0.0 && i.kind() == Some(crate::render::Kind::Rect))
        .map(|i| i.border)
        .collect()
}

fn count_ring<S: 'static>(rt: &Runtime<S>, color: Color) -> usize {
    let want = color.premul(1.0);
    ring_colors(rt).into_iter().filter(|&b| approx4(b, want)).count()
}

fn click<S: 'static>(rt: &mut Runtime<S>, key: &str) {
    let (x, y) = rt.find(key).unwrap_or_else(|| panic!("missing element keyed {key:?}"));
    rt.pointer_down(x, y);
    rt.pointer_up(x, y);
    rt.frame(0.0);
}

fn tab<S: 'static>(rt: &mut Runtime<S>) {
    rt.key(KeyEvent { key: Key::Tab, mods: Mods::default() });
    rt.frame(0.0);
}

fn focused_key<S: 'static>(rt: &Runtime<S>) -> Option<String> {
    rt.core().focused_key()
}

fn focus_path<S: 'static>(rt: &mut Runtime<S>, path: Option<String>, keyboard: bool) {
    rt.set_focus(path.clone(), keyboard);
    assert_eq!(rt.core().kbd.focus.path(), path.as_deref(), "focus path mismatch");
    assert_eq!(rt.core().kbd.focus.keyboard(), keyboard, "focus modality mismatch");
}

fn paint_frame<S: 'static>(rt: &mut Runtime<S>, dt: f64, label: &str) {
    let before = rt.core().paint_count();
    if let Some(fast) = rt.core_mut().paint.fast.get_mut() { fast.idle_stamp = None; }
    rt.frame(dt);
    assert!(rt.core().paint_count() > before, "{label}: expected paint pass to run");
}

fn path_of<S: 'static>(rt: &Runtime<S>, key: &str) -> String {
    rt.core()
        .tree
        .nodes
        .iter()
        .find(|n| n.key.as_deref() == Some(key))
        .unwrap_or_else(|| panic!("missing node keyed {key:?}"))
        .path
        .to_string()
}

fn id_of<S: 'static>(rt: &Runtime<S>, key: &str) -> crate::runtime::NodeId {
    rt.core()
        .tree
        .nodes
        .iter()
        .find(|n| n.key.as_deref() == Some(key))
        .unwrap_or_else(|| panic!("missing node keyed {key:?}"))
        .id
}

#[test]
fn focus_within_ring_except_excludes_inline_action_button_on_pointer_and_keyboard() {
    #[derive(Default)]
    struct State {
        field: TextEdit,
        custom_btn_ring: bool,
    }

    fn view(s: &State, _: &mut Cx<State>) -> El {
        let mut action = el()
            .key("field-action")
            .role("button")
            .label("Clear")
            .size(28.0, 28.0)
            .fill(FILL)
            .focusable(true)
            .focus_on_press();
        if s.custom_btn_ring {
            action = action.focus_ring(2.0, 1.0, BTN_RING);
        }
        let group = row()
            .key("group")
            .size(180.0, 36.0)
            .padding(4.0)
            .gap(4.0)
            .fill(FILL)
            .focus_within_ring(2.0, 1.0, GROUP_RING)
            .focus_within_ring_except("field-action")
            .child(
                text_input(&s.field, TextStyle::new(14.0, 400.0))
                    .key("field-input")
                    .size(120.0, 28.0)
                    .no_focus_ring()
                    .on_edit(|s: &mut State| &mut s.field),
            )
            .child(action);
        col()
            .key("root")
            .size(240.0, 140.0)
            .padding(16.0)
            .gap(12.0)
            .child(group)
            .child(el().key("outside").size(60.0, 24.0).fill(FILL).focusable(true).no_focus_ring())
    }

    for custom_btn_ring in [true, false] {
        let mut rt = Runtime::new(
            State { field: TextEdit::new("hi"), custom_btn_ring },
            view,
            (240.0, 140.0),
            Env::new(true, 1.0),
        );
        rt.set_srgb_blend(false);
        rt.set_tab_visits_controls(true);
        rt.frame(0.0);
        assert!(ring_colors(&rt).is_empty(), "custom={custom_btn_ring}: no ring initially");

        // 1. Pointer click in text input -> group ring shows in pointer modality.
        click(&mut rt, "field-input");
        assert_eq!(focused_key(&rt).as_deref(), Some("field-input"));
        assert!(!rt.core().kbd.focus.keyboard());
        assert_eq!(count_ring(&rt, GROUP_RING), 1, "custom={custom_btn_ring}: pointer click lights group ring");
        assert_eq!(ring_colors(&rt).len(), 1, "custom={custom_btn_ring}: no extra ring on input");

        // 2. Tab to inline action button -> group ring hides, ONLY button ring paints.
        tab(&mut rt);
        assert_eq!(focused_key(&rt).as_deref(), Some("field-action"));
        assert!(rt.core().kbd.focus.keyboard());
        assert_eq!(count_ring(&rt, GROUP_RING), 0, "custom={custom_btn_ring}: group ring hidden on excluded button");
        if custom_btn_ring {
            assert_eq!(count_ring(&rt, BTN_RING), 1, "button draws its custom focus ring");
        } else {
            let default_ring = crate::SystemAccent::DEFAULT.focus(true);
            assert_eq!(count_ring(&rt, default_ring), 1, "button draws default focus ring");
        }
        assert_eq!(ring_colors(&rt).len(), 1, "custom={custom_btn_ring}: no double ring");

        // `focus_within_ring_except` is paint-only: Tx::focus_within stays true.
        let mut within_group = false;
        rt.update(|_, tx| within_group = tx.focus_within("group"));
        assert!(within_group, "custom={custom_btn_ring}: Tx::focus_within remains true");

        // 3. Pointer click on excluded button -> group ring stays off.
        click(&mut rt, "field-action");
        assert_eq!(focused_key(&rt).as_deref(), Some("field-action"));
        assert!(ring_colors(&rt).is_empty(), "custom={custom_btn_ring}: no ring on clicked excluded button");

        // 4. Tab away outside -> no rings; Tab wraps back to field-input -> group ring returns.
        tab(&mut rt);
        assert_eq!(focused_key(&rt).as_deref(), Some("outside"));
        assert!(ring_colors(&rt).is_empty());
        tab(&mut rt);
        assert_eq!(focused_key(&rt).as_deref(), Some("field-input"));
        assert_eq!(count_ring(&rt, GROUP_RING), 1, "custom={custom_btn_ring}: keyboard focus lights group ring");
    }
}

#[test]
fn focus_within_ring_except_supports_multiple_keys_wrappers_siblings_outer_cards_and_escapes() {
    fn view(_: &(), _: &mut Cx<()>) -> El {
        // Builder-order independent (except before focus_within_ring), multi-key, duplicate, empty.
        let group_a = row()
            .key("group-a")
            .size(200.0, 32.0)
            .fill(FILL)
            .focus_within_ring_except("")
            .focus_within_ring_except("clear")
            .focus_within_ring_except("clear")
            .focus_within_ring_except("action/submit")
            .focus_within_ring_except("actions")
            .focus_within_ring(2.0, 1.0, GROUP_RING)
            .child(el().key("input").size(40.0, 24.0).focusable(true).no_focus_ring())
            .child(el().key("clear").size(24.0, 24.0).focusable(true).no_focus_ring())
            .child(el().key("action/submit").size(24.0, 24.0).focusable(true).no_focus_ring())
            .child(
                row()
                    .key("actions")
                    .size(48.0, 24.0)
                    .child(el().key("nested-copy").size(24.0, 24.0).focusable(true).no_focus_ring()),
            );

        // Outer card does NOT exclude "clear" -> its ring stays lit while group-a's clear is focused.
        let card = col()
            .key("card")
            .size(220.0, 48.0)
            .padding(4.0)
            .fill(FILL)
            .focus_within_ring(2.0, 1.0, CARD_RING)
            .child(group_a);

        // Sibling group reuses the same inner keys ("input", "clear") without colliding.
        let group_b = row()
            .key("group-b")
            .size(200.0, 32.0)
            .fill(FILL)
            .focus_within_ring(2.0, 1.0, OTHER_RING)
            .focus_within_ring_except("clear")
            .child(el().key("input").size(40.0, 24.0).focusable(true).no_focus_ring())
            .child(el().key("clear").size(24.0, 24.0).focusable(true).no_focus_ring());

        // Container whose own key matches an excluded descendant key still rings when focused itself.
        let self_named = col()
            .key("self-key")
            .size(80.0, 32.0)
            .fill(FILL)
            .focusable(true)
            .focus_within_ring(2.0, 1.0, BTN_RING)
            .focus_within_ring_except("self-key")
            .child(el().key("self-key").size(24.0, 24.0).focusable(true).no_focus_ring());

        col()
            .key("root")
            .size(260.0, 200.0)
            .padding(8.0)
            .gap(8.0)
            .child(card)
            .child(group_b)
            .child(self_named)
    }

    let mut rt = Runtime::new((), view, (260.0, 200.0), Env::new(true, 1.0));
    rt.set_srgb_blend(false);
    rt.frame(0.0);

    // Focus group-a/input -> both card and group-a ring, group-b does not.
    focus_path(&mut rt, Some("root/card/group-a/input".into()), false);
    rt.frame(0.0);
    assert_eq!(count_ring(&rt, CARD_RING), 1);
    assert_eq!(count_ring(&rt, GROUP_RING), 1);
    assert_eq!(count_ring(&rt, OTHER_RING), 0);

    // Focus group-a/clear -> group-a hides, outer card stays lit.
    focus_path(&mut rt, Some("root/card/group-a/clear".into()), true);
    rt.frame(0.0);
    assert_eq!(count_ring(&rt, GROUP_RING), 0, "first excluded key suppressed");
    assert_eq!(count_ring(&rt, CARD_RING), 1, "outer card within-ring stays unaffected");

    // Focus escaped key "action/submit" -> group-a hides, outer card stays lit.
    let submit_path = path_of(&rt, "action/submit");
    focus_path(&mut rt, Some(submit_path), true);
    rt.frame(0.0);
    assert_eq!(count_ring(&rt, GROUP_RING), 0, "escaped excluded key suppressed");
    assert_eq!(count_ring(&rt, CARD_RING), 1);

    // Focus inside wrapper "actions" -> nested descendant excluded.
    focus_path(&mut rt, Some("root/card/group-a/actions/nested-copy".into()), true);
    rt.frame(0.0);
    assert_eq!(count_ring(&rt, GROUP_RING), 0, "descendant inside excluded wrapper suppressed");
    assert_eq!(count_ring(&rt, CARD_RING), 1);

    // Sibling group-b/input -> ONLY group-b rings.
    focus_path(&mut rt, Some("root/group-b/input".into()), false);
    rt.frame(0.0);
    assert_eq!(count_ring(&rt, OTHER_RING), 1);
    assert_eq!(count_ring(&rt, GROUP_RING), 0);
    assert_eq!(count_ring(&rt, CARD_RING), 0);

    // Sibling group-b/clear -> group-b hides.
    focus_path(&mut rt, Some("root/group-b/clear".into()), false);
    rt.frame(0.0);
    assert!(ring_colors(&rt).is_empty());

    // Self-named container: focusing itself still rings; focusing child with same key excludes.
    focus_path(&mut rt, Some("root/self-key".into()), false);
    rt.frame(0.0);
    assert_eq!(count_ring(&rt, BTN_RING), 1, "container itself is never excluded");
    focus_path(&mut rt, Some("root/self-key/self-key".into()), false);
    rt.frame(0.0);
    assert_eq!(count_ring(&rt, BTN_RING), 0, "descendant with same key is excluded");

    // Verify deduplication and zero cold allocation for empty key.
    let ga_idx = rt.core().tree.nodes.iter().position(|n| n.key.as_deref() == Some("group-a")).unwrap();
    assert_eq!(rt.core().tree.nodes[ga_idx].focus.ring_except.len(), 3, "duplicates & empty ignored");
    let bare = el().focus_within_ring_except("");
    assert!(bare.cold.focus.is_empty(), "empty key must not allocate FocusSpec");
}

#[test]
fn focus_visible_within_ring_honors_except_and_focus_ring_always() {
    fn view(always: &bool, _: &mut Cx<bool>) -> El {
        let mut group = row()
            .key("group")
            .size(160.0, 32.0)
            .fill(FILL)
            .focus_visible_within_ring(2.0, 1.0, GROUP_RING)
            .focus_within_ring_except("action")
            .child(el().key("input").size(80.0, 24.0).fill(FILL).focusable(true).no_focus_ring())
            .child(el().key("action").size(40.0, 24.0).fill(FILL).focusable(true).no_focus_ring());
        if *always {
            group = group.focus_ring_always();
        }
        col().key("root").size(200.0, 80.0).padding(10.0).child(group)
    }

    // Without focus_ring_always: pointer focus hidden, keyboard entry lit, excluded child hidden.
    let mut rt = Runtime::new(false, view, (200.0, 80.0), Env::new(true, 1.0));
    rt.set_srgb_blend(false);
    rt.set_tab_visits_controls(true);
    rt.frame(0.0);
    click(&mut rt, "input");
    assert_eq!(count_ring(&rt, GROUP_RING), 0, "focus_visible_within_ring stays hidden on click");
    rt.update(|_, tx| tx.focus("input", true));
    rt.frame(0.0);
    assert_eq!(count_ring(&rt, GROUP_RING), 1, "focus_visible_within_ring shows on keyboard entry");
    tab(&mut rt);
    assert_eq!(focused_key(&rt).as_deref(), Some("action"));
    assert_eq!(count_ring(&rt, GROUP_RING), 0, "excluded child suppresses focus_visible_within_ring");

    // With focus_ring_always: pointer focus shows, excluded child still hidden.
    let mut rt_always = Runtime::new(true, view, (200.0, 80.0), Env::new(true, 1.0));
    rt_always.set_srgb_blend(false);
    rt_always.set_tab_visits_controls(true);
    rt_always.frame(0.0);
    click(&mut rt_always, "input");
    assert_eq!(count_ring(&rt_always, GROUP_RING), 1, "focus_ring_always overrides keyboard-entry gate");
    tab(&mut rt_always);
    assert_eq!(count_ring(&rt_always, GROUP_RING), 0, "excluded child stays suppressed with focus_ring_always");
}

#[test]
fn focus_ring_always_enables_pointer_and_programmatic_rings_while_defaults_stay_keyboard_only() {
    #[derive(Default)]
    struct State {
        field: TextEdit,
        standalone: TextEdit,
    }

    fn view(s: &State, _: &mut Cx<State>) -> El {
        // Proposal 2 input group: focus_ring_for + focus_ring_always.
        let group_always = row()
            .key("group-always")
            .size(160.0, 32.0)
            .fill(FILL)
            .focus_ring_for("field-input", 2.0, 1.0, GROUP_RING)
            .focus_ring_always()
            .child(
                text_input(&s.field, TextStyle::new(14.0, 400.0))
                    .key("field-input")
                    .size(100.0, 24.0)
                    .no_focus_ring()
                    .on_edit(|s: &mut State| &mut s.field),
            )
            .child(
                el().key("field-action")
                    .size(32.0, 24.0)
                    .focusable(true)
                    .focus_ring(2.0, 1.0, BTN_RING),
            );

        // Unchanged default focus_ring_for: keyboard-only.
        let proxy_default = el()
            .key("proxy-default")
            .size(30.0, 16.0)
            .fill(FILL)
            .focus_ring_for("field-input", 2.0, 1.0, OTHER_RING);

        // Standalone text_input with builder-order-reversed focus_ring_always().focus_ring(...).
        let standalone_always = text_input(&s.standalone, TextStyle::new(14.0, 400.0))
            .key("standalone-always")
            .size(100.0, 24.0)
            .focus_ring_always()
            .focus_ring(2.0, 1.0, CARD_RING)
            .on_edit(|s: &mut State| &mut s.standalone);

        // Default focus_ring (no focus_ring_always): keyboard-only.
        let ctrl_default = el()
            .key("ctrl-default")
            .size(60.0, 24.0)
            .fill(FILL)
            .focusable(true)
            .focus_ring(2.0, 1.0, OTHER_RING);

        // Visual child with focus_ring_always + nested focusable that must NOT inherit outer focus.
        let owner = row()
            .key("owner")
            .size(100.0, 24.0)
            .fill(FILL)
            .focusable(true)
            .child(
                el().key("visual-child")
                    .size(20.0, 20.0)
                    .focus_ring(2.0, 1.0, CARD_RING)
                    .focus_ring_always(),
            )
            .child(
                el().key("nested-ctrl")
                    .size(20.0, 20.0)
                    .focusable(true)
                    .focus_ring(2.0, 1.0, OTHER_RING)
                    .focus_ring_always(),
            );

        // Unchanged default focus_within_ring (no except): rings for both children.
        let default_within = row()
            .key("default-within")
            .size(100.0, 24.0)
            .fill(FILL)
            .focus_within_ring(2.0, 1.0, GROUP_RING)
            .child(el().key("dw-a").size(40.0, 20.0).fill(FILL).focusable(true).no_focus_ring())
            .child(el().key("dw-b").size(40.0, 20.0).fill(FILL).focusable(true).no_focus_ring());

        // no_focus_ring suppresses even when focus_ring_always was set.
        let suppressed = el()
            .key("suppressed")
            .size(40.0, 20.0)
            .fill(FILL)
            .focusable(true)
            .focus_ring(2.0, 1.0, BTN_RING)
            .focus_ring_always()
            .no_focus_ring();

        col()
            .key("root")
            .size(240.0, 260.0)
            .padding(8.0)
            .gap(6.0)
            .child(group_always)
            .child(proxy_default)
            .child(standalone_always)
            .child(ctrl_default)
            .child(owner)
            .child(default_within)
            .child(suppressed)
    }

    let mut rt = Runtime::new(State::default(), view, (240.0, 260.0), Env::new(true, 1.0));
    rt.set_srgb_blend(false);
    rt.set_tab_visits_controls(true);
    rt.frame(0.0);

    // Click field-input: group_always paints, proxy_default (keyboard-only) does NOT.
    click(&mut rt, "field-input");
    assert_eq!(count_ring(&rt, GROUP_RING), 1, "focus_ring_for + focus_ring_always paints on click");
    assert_eq!(count_ring(&rt, OTHER_RING), 0, "default focus_ring_for stays keyboard-only");

    // Programmatic focus with ring=false still lights focus_ring_always.
    rt.update(|_, tx| tx.blur());
    rt.frame(0.0);
    assert!(ring_colors(&rt).is_empty());
    rt.update(|_, tx| tx.focus("field-input", false));
    rt.frame(0.0);
    assert_eq!(count_ring(&rt, GROUP_RING), 1, "Tx::focus(_, false) lights focus_ring_always");
    assert_eq!(count_ring(&rt, OTHER_RING), 0);

    // Programmatic keyboard focus lights both group_always and proxy_default.
    rt.update(|_, tx| tx.focus("field-input", true));
    rt.frame(0.0);
    assert_eq!(count_ring(&rt, GROUP_RING), 1);
    assert_eq!(count_ring(&rt, OTHER_RING), 1);

    // Tab to field-action: group ring disappears, only button's ring shows.
    tab(&mut rt);
    assert_eq!(focused_key(&rt).as_deref(), Some("field-action"));
    assert_eq!(count_ring(&rt, GROUP_RING), 0);
    assert_eq!(count_ring(&rt, BTN_RING), 1);

    // Standalone text_input with reversed builder order lights on click.
    click(&mut rt, "standalone-always");
    assert_eq!(count_ring(&rt, CARD_RING), 1, "standalone focus_ring_always lights on click");

    // Default focus_ring stays keyboard-only.
    click(&mut rt, "ctrl-default");
    assert_eq!(count_ring(&rt, OTHER_RING), 0, "default focus_ring hidden on click");
    rt.update(|_, tx| tx.focus("ctrl-default", true));
    rt.frame(0.0);
    assert_eq!(count_ring(&rt, OTHER_RING), 1, "default focus_ring visible on keyboard");

    // Visual child inherits owner pointer focus; nested focusable does not.
    let owner_path = path_of(&rt, "owner");
    focus_path(&mut rt, Some(owner_path), false);
    rt.frame(0.0);
    assert_eq!(count_ring(&rt, CARD_RING), 1, "visual child lights on owner pointer focus");
    assert_eq!(count_ring(&rt, OTHER_RING), 0, "nested focusable does not inherit owner focus");

    // Default focus_within_ring still lights on every child.
    click(&mut rt, "dw-a");
    assert_eq!(count_ring(&rt, GROUP_RING), 1);
    click(&mut rt, "dw-b");
    assert_eq!(count_ring(&rt, GROUP_RING), 1);

    // no_focus_ring suppresses focus_ring_always on both pointer and keyboard focus.
    click(&mut rt, "suppressed");
    assert!(ring_colors(&rt).is_empty());
    rt.update(|_, tx| tx.focus("suppressed", true));
    rt.frame(0.0);
    assert!(ring_colors(&rt).is_empty());
}

#[test]
fn paint_keep_and_cache_layer_track_pointer_ring_always_and_within_except_accurately() {
    fn view(cached: &bool, _: &mut Cx<bool>) -> El {
        let sidebar = col()
            .key("sidebar")
            .size(60.0, 140.0)
            .fill(FILL)
            .child(el().key("side-item").size(40.0, 20.0).fill(REST_BORDER));
        let mut panel = col()
            .key("panel")
            .size(160.0, 140.0)
            .padding(6.0)
            .gap(6.0)
            .fill(FILL)
            .focus_within_ring(2.0, 0.0, GROUP_RING)
            .focus_within_ring_except("act")
            .child(
                el().key("in")
                    .size(80.0, 22.0)
                    .fill(FILL)
                    .border(1.0, REST_BORDER)
                    .focusable(true)
                    .focus_ring(2.0, 0.0, CARD_RING)
                    .focus_ring_always()
                    .focus_border(BTN_RING),
            )
            .child(el().key("act").size(80.0, 22.0).fill(FILL).focusable(true).no_focus_ring())
            .child(
                el().key("remote")
                    .size(80.0, 22.0)
                    .fill(FILL)
                    .focus_ring_for("ext", 2.0, 0.0, OTHER_RING)
                    .focus_ring_always(),
            );
        if *cached {
            panel = panel.cache();
        }
        let outside = col()
            .key("outside")
            .size(80.0, 140.0)
            .gap(6.0)
            .child(el().key("ext").size(60.0, 22.0).fill(FILL).focusable(true).no_focus_ring())
            .child(el().key("other-a").size(60.0, 22.0).fill(FILL).focusable(true).no_focus_ring())
            .child(el().key("other-b").size(60.0, 22.0).fill(FILL).focusable(true).no_focus_ring());
        row().key("root").size(320.0, 160.0).child(sidebar).child(panel).child(outside)
    }

    // 1. PaintKeep parity across pointer-only focus changes on remote focus_ring_for + focus_ring_always.
    let dt = 1.0 / 60.0;
    let mut strict = Runtime::new(false, view, (320.0, 160.0), Env::new(true, 1.0));
    let mut copy = Runtime::new(false, view, (320.0, 160.0), Env::new(true, 1.0));
    let mut fresh = Runtime::new(false, view, (320.0, 160.0), Env::new(true, 1.0));
    copy.core_mut().paint.keep_mut().force_copy = true;
    for rt in [&mut strict, &mut copy, &mut fresh] {
        rt.set_srgb_blend(false);
        rt.frame(0.0);
        rt.frame(dt);
    }

    for (target, kb, expect_remote, label) in [
        (Some("ext"), false, 1usize, "pointer focus ext lights remote overlay"),
        (Some("other-a"), false, 0, "pointer focus other-a clears remote overlay"),
        (Some("in"), false, 0, "pointer focus in lights group + self ring"),
        (Some("in"), true, 0, "keyboard focus in adds keyboard-only focus_border"),
        (Some("act"), true, 0, "keyboard focus act suppresses excluded within-ring"),
        (None, false, 0, "blur clears all rings"),
    ] {
        for rt in [&mut strict, &mut copy, &mut fresh] {
            let p = target.map(|k| path_of(rt, k));
            focus_path(rt, p, kb);
        }
        paint_frame(&mut strict, dt, label);
        paint_frame(&mut copy, dt, label);
        fresh.core_mut().paint.keep_mut().off_once = true;
        paint_frame(&mut fresh, dt, label);
        assert!(copy.core_mut().paint.keep_mut().last_kept > 0, "{label}: PaintKeep reused clean subtrees");
        #[cfg(debug_assertions)]
        assert_eq!(strict.core_mut().paint.keep_mut().check_mismatches, 0, "{label}: strict keep mismatch");
        assert_eq!(
            bytemuck::cast_slice::<Instance, u8>(&copy.core().instances),
            bytemuck::cast_slice::<Instance, u8>(&fresh.core().instances),
            "{label}: PaintKeep copy matches fresh paint",
        );
        assert_eq!(count_ring(&fresh, OTHER_RING), expect_remote, "{label}: remote ring count");
    }

    // 2. El::cache paint hash invalidation for within_except, pointer ring_for, and ring_always + focus_border.
    let mut rtc = Runtime::new(true, view, (320.0, 160.0), Env::new(true, 1.0));
    rtc.set_srgb_blend(false);
    rtc.frame(0.0);
    let panel_id = id_of(&rtc, "panel");
    let hash_of = |rt: &Runtime<bool>| match rt.core().paint.node_caches.or_init().get(&panel_id).expect("cached panel").phase {
        RasterPhase::Raster { paint_hash } => paint_hash,
        RasterPhase::Live => panic!("expected RasterPhase::Raster"),
    };

    let h_blur = hash_of(&rtc);
    // Pointer focus on `in` -> activates ring_always (bit 7) + within ring (bit 2).
    let in_path = path_of(&rtc, "in");
    focus_path(&mut rtc, Some(in_path.clone()), false);
    paint_frame(&mut rtc, dt, "pointer focus in");
    let h_in_ptr = hash_of(&rtc);
    assert_ne!(h_in_ptr, h_blur, "pointer focus on ring_always invalidates cache");

    // Keyboard focus on `in` -> ALSO activates keyboard-only focus_border (bit 4).
    focus_path(&mut rtc, Some(in_path), true);
    paint_frame(&mut rtc, dt, "keyboard focus in");
    let h_in_kbd = hash_of(&rtc);
    assert_ne!(h_in_kbd, h_in_ptr, "pointer->keyboard transition with focus_border invalidates cache");

    // Move to excluded `act` -> within ring turns off.
    let act_path = path_of(&rtc, "act");
    focus_path(&mut rtc, Some(act_path), true);
    paint_frame(&mut rtc, dt, "keyboard focus excluded act");
    let h_act = hash_of(&rtc);
    assert_ne!(h_act, h_in_kbd, "excluded child clears within-ring bit in cache hash");

    // Pointer focus on outside `ext` -> lights `remote` via focus_ring_for + focus_ring_always.
    let ext_path = path_of(&rtc, "ext");
    focus_path(&mut rtc, Some(ext_path), false);
    paint_frame(&mut rtc, dt, "pointer focus ext");
    let h_ext_ptr = hash_of(&rtc);
    assert_ne!(h_ext_ptr, h_act, "pointer focus on external ring_for target invalidates cache");

    // Pointer focus moves to unrelated `other-a`, then `other-b`: first clears remote, second elides.
    let other_a_path = path_of(&rtc, "other-a");
    focus_path(&mut rtc, Some(other_a_path), false);
    paint_frame(&mut rtc, dt, "pointer focus other-a");
    let h_other_a = hash_of(&rtc);
    assert_ne!(h_other_a, h_ext_ptr, "leaving external ring_for target invalidates cache");

    let other_b_path = path_of(&rtc, "other-b");
    focus_path(&mut rtc, Some(other_b_path), false);
    paint_frame(&mut rtc, dt, "pointer focus other-b");
    let h_other_b = hash_of(&rtc);
    assert_eq!(h_other_b, h_other_a, "moving between unrelated outside nodes keeps cache hash identical");

    // Size invariants.
    assert_eq!(std::mem::size_of::<El>(), 160);
    assert!(std::mem::size_of::<Tx>() <= 400);
}
