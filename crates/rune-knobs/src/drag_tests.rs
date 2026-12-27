use super::*;
use crate::Knob;
use crate::drag::clamp_panel_offset;
use rune::{
    Cursor, Cx, Direction, Env, Ime, Key, KeyEvent, KeyModifierState, KeyPlatform, Mods,
    PhysicalKeyCode, Runtime, TextEdit, edit_access, text_input,
};

#[derive(Default)]
struct D {
    knobs: Knobs,
    host_edit: TextEdit,
}

const L: Knob = Knob::new("Left size", 0.0, 10.0, 5.0);
const I: Knob = Knob::new("Inner gap", 0.0, 1.0, 0.5);
const R: Knob = Knob::new("Right pad", 0.0, 40.0, 20.0);
const CHOICES: Knob = Knob::choice(
    "Surface",
    &["Flat", "Soft", "Tonal", "Hairline", "Minimal", "Card"],
    1,
);
const DRAG_GROUPS: &[Group] = &[
    Group::new("Left", "left", &[L, CHOICES]),
    Group::new("Inner", "inner", &[I]),
    Group::new("Right", "right", &[R]),
];

fn drag_view(s: &D, _: &mut Cx<D>) -> El {
    el().key("root")
        .w_full()
        .h_full()
        .child(
            row()
                .key("cols")
                .w_full()
                .h_full()
                .child(
                    col()
                        .key("left")
                        .w(400.0)
                        .h_full()
                        .child(el().key("inner").w(200.0).h(200.0)),
                )
                .child(col().key("right").grow(1.0).h_full()),
        )
        .child(layer(&s.knobs, DRAG_GROUPS, Style::dark(), |s: &mut D| &mut s.knobs))
}

fn settle(rt: &mut Runtime<D>) {
    for _ in 0..4 {
        rt.frame(1.0 / 60.0);
    }
}

fn click(rt: &mut Runtime<D>, key: &str) {
    let (x, y) = rt.find(key).unwrap_or_else(|| panic!("no {key}"));
    rt.pointer_move(x, y);
    settle(rt);
    rt.pointer_down(x, y);
    rt.pointer_up(x, y);
    settle(rt);
}

fn key_rect(rt: &Runtime<D>, key: &str) -> [f32; 4] {
    rt.elements()
        .into_iter()
        .find(|e| e.key.as_deref() == Some(key))
        .unwrap_or_else(|| panic!("no {key}"))
        .rect
}

fn focused_key<S: 'static>(rt: &Runtime<S>) -> Option<String> {
    rt.elements().into_iter().find(|e| e.focused).and_then(|e| e.key)
}

fn head_grab_point(rt: &Runtime<D>) -> (f32, f32) {
    let head = key_rect(rt, "knobs-head");
    // Over the title / empty area on the left side of the header, clear of the tool buttons.
    (head[0] + 24.0, head[1] + head[3] * 0.5)
}

fn group_chord(ch: char) -> KeyEvent {
    let mac = KeyPlatform::current() == KeyPlatform::Mac;
    let mods = Mods {
        alt: true,
        ctrl: true,
        cmd: !mac,
        shift: !mac,
        ..Default::default()
    };
    KeyEvent {
        key: Key::Text(ch.to_string()),
        mods,
    }
}

#[test]
fn clamp_panel_offset_keeps_panel_in_margins_and_header_reachable() {
    let layer = (1000.0, 700.0);
    let panel = (300.0, 200.0);
    assert_eq!(clamp_panel_offset([0.0, 0.0], layer, panel), [0.0, 0.0]);
    assert_eq!(clamp_panel_offset([-200.0, 150.0], layer, panel), [-200.0, 150.0]);
    // Left edge clamps to x = MARGIN (default_x = 1000 - 12 - 300 = 688, min_dx = 12 - 688 = -676).
    assert_eq!(clamp_panel_offset([-9999.0, 0.0], layer, panel), [-676.0, 0.0]);
    // Right and top edges clamp to default top-right dock (0, 0).
    assert_eq!(clamp_panel_offset([500.0, -500.0], layer, panel), [0.0, 0.0]);
    // Bottom edge clamps to y = 700 - 12 - 200 = 488 (max_dy = 476).
    assert_eq!(clamp_panel_offset([0.0, 9999.0], layer, panel), [0.0, 476.0]);
    // Non-finite values sanitize to 0.
    assert_eq!(clamp_panel_offset([f32::NAN, f32::INFINITY], layer, panel), [0.0, 0.0]);

    // Slightly narrower than panel + 2*MARGIN centers horizontally (310 -> x = 5, default_x = -2).
    let narrow = clamp_panel_offset([-80.0, 0.0], (310.0, 700.0), panel);
    assert!((narrow[0] - 7.0).abs() < 1e-3, "{narrow:?}");

    // Ultra-narrow window pins left edge to x = 0 so title/drag strip stays reachable (default_x = -112).
    let tiny_w = clamp_panel_offset([-80.0, 0.0], (200.0, 700.0), panel);
    assert!((tiny_w[0] - 112.0).abs() < 1e-3, "{tiny_w:?}");

    // Short window taller than header keeps header at y = MARGIN (dy = 0).
    let short = clamp_panel_offset([0.0, 300.0], (1000.0, 150.0), panel);
    assert_eq!(short, [0.0, 0.0]);

    // Ultra-short window pins header to y = 0 (dy = -MARGIN).
    let tiny_h = clamp_panel_offset([0.0, 300.0], (1000.0, 24.0), panel);
    assert_eq!(tiny_h, [0.0, -MARGIN]);
}

#[test]
fn clamp_panel_offset_handles_binade_rounding_and_large_finite_bounds_without_panicking() {
    // Binade boundary where `layer >= panel + 2.0 * MARGIN` is true in f32,
    // while `layer - MARGIN - panel < MARGIN`.
    let panel_edge = f32::from_bits(0x436f_ff39);
    let layer_edge = f32::from_bits(0x4383_ff9c);
    assert!(layer_edge >= panel_edge + 2.0 * MARGIN);
    assert!(layer_edge - MARGIN - panel_edge < MARGIN);

    // Y axis binade witness falls back to the short-window branch (`y = MARGIN`, `dy = 0`).
    let y_edge = clamp_panel_offset([0.0, 40.0], (1000.0, layer_edge), (300.0, panel_edge));
    assert_eq!(y_edge, [0.0, 0.0]);

    // X axis binade witness falls back to horizontal centering (`x = (lw - pw) * 0.5`).
    let x_edge = clamp_panel_offset([-40.0, 0.0], (layer_edge, 700.0), (panel_edge, 200.0));
    let default_x = layer_edge - MARGIN - panel_edge;
    let expected_x = (layer_edge - panel_edge).max(0.0) * 0.5 - default_x;
    assert_eq!(x_edge, [expected_x, 0.0]);

    // Both axes simultaneously at the binade witness.
    let both_edge = clamp_panel_offset([-40.0, 40.0], (layer_edge, layer_edge), (panel_edge, panel_edge));
    assert_eq!(both_edge, [expected_x, 0.0]);

    // Large finite equal bounds where `dim + 2.0 * MARGIN == dim` and `dim - MARGIN - dim == 0.0`.
    for dim in [1e9_f32, f32::MAX] {
        let out = clamp_panel_offset([-50.0, 50.0], (dim, dim), (dim, dim));
        assert_eq!(out, [0.0, 0.0], "dim={dim}");
    }

    // Exact fit (`max_x == MARGIN`, `max_y == MARGIN`) stays pinned at `[0.0, 0.0]`.
    assert_eq!(clamp_panel_offset([-50.0, 50.0], (324.0, 224.0), (300.0, 200.0)), [0.0, 0.0]);
}

#[test]
fn header_drag_waits_for_4pt_slop_moves_panel_and_keeps_hit_targets_and_menus_aligned() {
    let mut s = D::default();
    s.knobs.show();
    let mut rt = Runtime::new(s, drag_view, (1000.0, 700.0), Env::new(true, 1.0));
    settle(&mut rt);

    let before = key_rect(&rt, "knobs-panel");
    assert!((before[0] - (1000.0 - MARGIN - W)).abs() < 0.5, "{before:?}");
    assert!((before[1] - MARGIN).abs() < 0.5, "{before:?}");

    let (gx, gy) = head_grab_point(&rt);
    rt.pointer_move(gx, gy);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.cursor(), Cursor::Grab);

    // Press and sub-4pt tremor stay in `Pending` (`Cursor::Grab`, zero offset jitter).
    rt.pointer_down(gx, gy);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.cursor(), Cursor::Grab);
    assert_eq!(rt.state.knobs.panel_offset(), [0.0, 0.0]);
    rt.pointer_move(gx - 4.0, gy); // hypot == 4.0 (on boundary, still Pending)
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.cursor(), Cursor::Grab);
    assert_eq!(rt.state.knobs.panel_offset(), [0.0, 0.0]);
    assert_eq!(key_rect(&rt, "knobs-panel"), before);

    // Past 4 pt, promotes to `Dragging` (`Cursor::Grabbing`) and moves 1:1.
    rt.pointer_move(gx - 5.0, gy);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.cursor(), Cursor::Grabbing);
    assert_eq!(rt.state.knobs.panel_offset(), [-5.0, 0.0]);

    rt.pointer_move(gx - 380.0, gy + 240.0);
    settle(&mut rt);
    assert_eq!(rt.cursor(), Cursor::Grabbing);
    rt.pointer_up(gx - 380.0, gy + 240.0);
    settle(&mut rt);
    assert_eq!(rt.cursor(), Cursor::Grab);

    let after = key_rect(&rt, "knobs-panel");
    assert!((after[0] - (before[0] - 380.0)).abs() < 0.5, "x: {after:?} vs {before:?}");
    assert!((after[1] - (before[1] + 240.0)).abs() < 0.5, "y: {after:?} vs {before:?}");
    assert_eq!(rt.state.knobs.panel_offset(), [-380.0, 240.0]);

    // Slider inside the moved panel hit-tests at its new position.
    let slider = key_rect(&rt, "knobs-knob-0");
    assert!(slider[0] >= after[0] && slider[0] < before[0]);
    let sy = slider[1] + slider[3] * 0.5;
    let sx = slider[0] + slider[2] * 0.8;
    rt.pointer_down(sx, sy);
    rt.pointer_up(sx, sy);
    settle(&mut rt);
    assert!(rt.state.knobs.get(&L) > 7.5, "slider hit at new rect: {}", rt.state.knobs.get(&L));

    // Choice dropdown anchors at the panel's new position and selects an option cleanly.
    let trigger = key_rect(&rt, "knobs-choice-0-1");
    click(&mut rt, "knobs-choice-0-1");
    let choice_menu = key_rect(&rt, "knobs-choice-menu");
    assert!(
        ((choice_menu[0] + choice_menu[2]) - (trigger[0] + trigger[2])).abs() <= 2.0,
        "choice menu aligns to moved trigger: menu={choice_menu:?} trigger={trigger:?}"
    );
    assert!(
        choice_menu[0] < before[0],
        "choice menu moved with panel instead of staying at top-right: {choice_menu:?}"
    );
    click(&mut rt, "knobs-opt-4");
    assert_eq!(rt.state.knobs.get(&CHOICES), 4.0);
    assert!(rt.find("knobs-choice-menu").is_none());

    // Group picker anchors at the moved trigger and switches groups cleanly.
    let picker = key_rect(&rt, "knobs-group");
    click(&mut rt, "knobs-group");
    let group_menu = key_rect(&rt, "knobs-group-menu");
    assert!(
        (group_menu[0] - picker[0]).abs() <= 2.0,
        "group menu aligns to moved picker: menu={group_menu:?} picker={picker:?}"
    );
    click(&mut rt, "knobs-group-hit-1");
    assert_eq!(rt.state.knobs.group.as_deref(), Some("Inner"));

    // Offset persists across close + reopen within the session.
    rt.state.knobs.close();
    settle(&mut rt);
    rt.state.knobs.show();
    settle(&mut rt);
    let reopened = key_rect(&rt, "knobs-panel");
    assert!((reopened[0] - after[0]).abs() < 0.5, "{reopened:?} vs {after:?}");
    assert!((reopened[1] - after[1]).abs() < 0.5, "{reopened:?} vs {after:?}");
}

#[test]
fn header_controls_never_start_drag_backdrop_dismisses_on_press_down_and_cancel_restores() {
    let mut s = D::default();
    s.knobs.show();
    let mut rt = Runtime::new(s, drag_view, (1000.0, 700.0), Env::new(true, 1.0));
    settle(&mut rt);

    let before = key_rect(&rt, "knobs-panel");

    // Disabled tool button (knobs-undo) neither shows Grab nor starts dragging.
    let (ux, uy) = rt.find("knobs-undo").unwrap();
    rt.pointer_move(ux, uy);
    rt.frame(1.0 / 60.0);
    assert_ne!(rt.cursor(), Cursor::Grab, "disabled undo must not show Grab");
    rt.pointer_down(ux, uy);
    rt.pointer_move(ux - 100.0, uy + 80.0);
    rt.pointer_up(ux - 100.0, uy + 80.0);
    settle(&mut rt);
    assert_eq!(rt.state.knobs.panel_offset(), [0.0, 0.0]);
    assert_eq!(key_rect(&rt, "knobs-panel"), before);

    // Enabled tool button (knobs-random) neither shows Grab nor drags, and still runs its click.
    let (rx, ry) = rt.find("knobs-random").unwrap();
    rt.pointer_move(rx, ry);
    rt.frame(1.0 / 60.0);
    assert_ne!(rt.cursor(), Cursor::Grab, "enabled random must not show Grab");
    click(&mut rt, "knobs-random");
    assert!(rt.state.knobs.can_undo());
    assert_eq!(rt.state.knobs.panel_offset(), [0.0, 0.0]);

    // Pressing anywhere outside an open menu (including on the header) dismisses immediately on
    // press-down (`press_on_down`) without requiring mouse-up.
    click(&mut rt, "knobs-group");
    assert!(rt.find("knobs-group-menu").is_some());
    let (gx, gy) = head_grab_point(&rt);
    rt.pointer_down(gx, gy);
    rt.frame(1.0 / 60.0);
    assert!(rt.find("knobs-group-menu").is_none(), "menu dismisses on press-down before release");
    assert!(!rt.state.knobs.menu_open());
    rt.pointer_up(gx, gy);
    settle(&mut rt);
    assert_eq!(rt.state.knobs.panel_offset(), [0.0, 0.0]);

    // Real pointer drag + `cancel_pointer` restores the pre-drag offset.
    rt.pointer_down(gx, gy);
    rt.pointer_move(gx - 120.0, gy + 60.0);
    settle(&mut rt);
    assert_eq!(rt.state.knobs.panel_offset(), [-120.0, 60.0]);
    assert!(rt.state.knobs.is_dragging_panel());
    rt.cancel_pointer();
    settle(&mut rt);
    assert_eq!(rt.state.knobs.panel_offset(), [0.0, 0.0]);
    assert!(!rt.state.knobs.is_dragging_panel());
    assert_eq!(key_rect(&rt, "knobs-panel"), before);
}

#[test]
fn shrinking_window_clamps_panel_preserves_offset_on_click_and_drags_without_jump() {
    let mut s = D::default();
    s.knobs.show();
    let mut rt = Runtime::new(s, drag_view, (1000.0, 700.0), Env::new(true, 1.0));
    settle(&mut rt);

    let (gx, gy) = head_grab_point(&rt);
    rt.pointer_down(gx, gy);
    rt.pointer_move(gx - 500.0, gy + 360.0);
    rt.pointer_up(gx - 500.0, gy + 360.0);
    settle(&mut rt);
    assert_eq!(rt.state.knobs.panel_offset(), [-500.0, 360.0]);

    // Shrink window smaller than the dragged offset: panel clamps inside 12 pt margins.
    rt.set_viewport((460.0, 340.0), 1.0);
    settle(&mut rt);
    let shrunk = key_rect(&rt, "knobs-panel");
    assert!(shrunk[0] >= MARGIN - 0.5, "clamped left: {shrunk:?}");
    assert!(shrunk[0] + shrunk[2] <= 460.0 - MARGIN + 0.5, "clamped right: {shrunk:?}");
    assert!(shrunk[1] >= MARGIN - 0.5, "clamped top: {shrunk:?}");
    assert!(shrunk[1] + shrunk[3] <= 340.0 - MARGIN + 0.5, "clamped bottom: {shrunk:?}");

    // Clicking the header while shrunk (even with sub-4pt tremor) never overwrites `[-500, 360]`.
    let (sgx, sgy) = head_grab_point(&rt);
    rt.pointer_down(sgx, sgy);
    rt.pointer_move(sgx + 2.0, sgy - 2.0);
    rt.pointer_up(sgx + 2.0, sgy - 2.0);
    settle(&mut rt);
    assert_eq!(rt.state.knobs.panel_offset(), [-500.0, 360.0]);

    // Expanding back restores the un-clamped position, then shrinking re-clamps.
    rt.set_viewport((1000.0, 700.0), 1.0);
    settle(&mut rt);
    assert!((key_rect(&rt, "knobs-panel")[0] - (1000.0 - MARGIN - W - 500.0)).abs() < 0.5);
    rt.set_viewport((460.0, 340.0), 1.0);
    settle(&mut rt);

    // Dragging right by 40 pt from the clamped left edge moves right immediately (zero dead-zone).
    let (sgx, sgy) = head_grab_point(&rt);
    rt.pointer_down(sgx, sgy);
    rt.pointer_move(sgx + 40.0, sgy);
    rt.pointer_up(sgx + 40.0, sgy);
    settle(&mut rt);
    let nudged = key_rect(&rt, "knobs-panel");
    assert!((nudged[0] - (shrunk[0] + 40.0)).abs() < 0.5, "{nudged:?} vs {shrunk:?}");

    // Ultra-narrow window pins left edge to 0 so header stays reachable.
    rt.set_viewport((220.0, 340.0), 1.0);
    settle(&mut rt);
    let tiny = key_rect(&rt, "knobs-panel");
    assert!(tiny[0].abs() < 0.5, "header left stays at 0 in tiny window: {tiny:?}");
}

#[test]
fn double_click_header_resets_to_top_right_animating_unless_reduced_motion() {
    for reduced_motion in [false, true] {
        let mut s = D::default();
        s.knobs.show();
        let mut rt = Runtime::new(s, drag_view, (1000.0, 700.0), Env::new(true, 1.0));
        rt.set_system_reduced_motion(reduced_motion);
        settle(&mut rt);
        let home = key_rect(&rt, "knobs-panel");

        let (gx, gy) = head_grab_point(&rt);
        rt.pointer_down(gx, gy);
        rt.pointer_move(gx - 260.0, gy + 180.0);
        rt.pointer_up(gx - 260.0, gy + 180.0);
        settle(&mut rt);
        assert_eq!(rt.state.knobs.panel_offset(), [-260.0, 180.0]);
        let moved = key_rect(&rt, "knobs-panel");

        // Double-click inside the header grab area (with slight sub-4pt mouse tremor).
        let (hx, hy) = head_grab_point(&rt);
        rt.pointer_down(hx, hy);
        rt.pointer_move(hx + 1.0, hy);
        rt.pointer_up(hx + 1.0, hy);
        rt.frame(0.05);
        rt.pointer_down(hx + 1.0, hy);
        rt.pointer_move(hx, hy + 1.0);
        rt.pointer_up(hx, hy + 1.0);
        rt.frame(1.0 / 60.0);
        assert_eq!(rt.state.knobs.panel_offset(), [0.0, 0.0], "reduced={reduced_motion}");

        if reduced_motion {
            let snapped = key_rect(&rt, "knobs-panel");
            assert!((snapped[0] - home[0]).abs() < 0.5, "instant snap x: {snapped:?} vs {home:?}");
            assert!((snapped[1] - home[1]).abs() < 0.5, "instant snap y: {snapped:?} vs {home:?}");
        } else {
            let mid = key_rect(&rt, "knobs-panel");
            assert!(
                mid[0] > moved[0] + 1.0 && mid[0] < home[0] - 10.0,
                "mid-flight x should animate toward home: moved={moved:?} mid={mid:?} home={home:?}"
            );
            assert!(
                mid[1] < moved[1] - 1.0 && mid[1] > home[1] + 10.0,
                "mid-flight y should animate toward home: moved={moved:?} mid={mid:?} home={home:?}"
            );
            rt.settle_all();
            rt.frame(1.0 / 60.0);
            let landed = key_rect(&rt, "knobs-panel");
            assert!((landed[0] - home[0]).abs() < 0.5, "settled x: {landed:?} vs {home:?}");
            assert!((landed[1] - home[1]).abs() < 0.5, "settled y: {landed:?} vs {home:?}");
        }
    }
}

#[test]
fn rtl_ancestor_keeps_layer_and_outline_physical_and_drag_uninverted() {
    fn rtl_view(s: &D, cx: &mut Cx<D>) -> El {
        drag_view(s, cx).dir(Direction::Rtl)
    }

    let mut s = D::default();
    s.knobs.show();
    let mut rt = Runtime::new(s, rtl_view, (1000.0, 700.0), Env::new(true, 1.0));
    settle(&mut rt);

    // Floating panel still docks at physical top-right (not mirrored to top-left).
    let before = key_rect(&rt, "knobs-panel");
    assert!((before[0] - (1000.0 - MARGIN - W)).abs() < 0.5, "rtl dock x: {before:?}");
    assert!((before[1] - MARGIN).abs() < 0.5, "rtl dock y: {before:?}");

    // Under RTL, `left` (400 pt wide) lays out physically on the right at x = 600; hovering its
    // group row outlines that exact physical rect rather than mirroring twice.
    let left_region = key_rect(&rt, "left");
    assert!((left_region[0] - 600.0).abs() < 0.5, "rtl region x: {left_region:?}");
    click(&mut rt, "knobs-group");
    let (hx, hy) = rt.find("knobs-group-hit-0").unwrap();
    rt.pointer_move(hx, hy);
    settle(&mut rt);
    let outline = key_rect(&rt, "knobs-outline");
    assert!((outline[0] - left_region[0]).abs() < 0.5, "{outline:?} vs {left_region:?}");
    assert!((outline[1] - left_region[1]).abs() < 0.5, "{outline:?} vs {left_region:?}");

    // Dismiss picker on press-down, then drag left by -240 pt: movement is physical, not inverted.
    rt.pointer_down(40.0, 40.0);
    rt.pointer_up(40.0, 40.0);
    settle(&mut rt);
    let (gx, gy) = head_grab_point(&rt);
    rt.pointer_down(gx, gy);
    rt.pointer_move(gx - 240.0, gy + 110.0);
    rt.pointer_up(gx - 240.0, gy + 110.0);
    settle(&mut rt);

    let after = key_rect(&rt, "knobs-panel");
    assert_eq!(rt.state.knobs.panel_offset(), [-240.0, 110.0]);
    assert!((after[0] - (before[0] - 240.0)).abs() < 0.5, "{after:?} vs {before:?}");
    assert!((after[1] - (before[1] + 110.0)).abs() < 0.5, "{after:?} vs {before:?}");
}

#[test]
fn group_steppers_preserve_host_focus_under_web_focus() {
    fn web_focus_view(s: &D, cx: &mut Cx<D>) -> El {
        cx.web_focus();
        el().key("root")
            .w_full()
            .h_full()
            .child(
                col()
                    .key("left")
                    .w(400.0)
                    .h_full()
                    .padding(16.0)
                    .child(
                        text_input(&s.host_edit, crate::rows::LABEL)
                            .key("host-input")
                            .w(200.0)
                            .h(28.0)
                            .on_edit(edit_access(|s: &mut D| &mut s.host_edit)),
                    )
                    .child(el().key("inner").w(200.0).h(200.0)),
            )
            .child(el().key("right").w(200.0).h(200.0))
            .child(layer(&s.knobs, DRAG_GROUPS, Style::dark(), |s: &mut D| &mut s.knobs))
    }

    let mut s = D::default();
    s.knobs.show();
    let mut rt = Runtime::new(s, web_focus_view, (1000.0, 700.0), Env::new(true, 1.0));
    settle(&mut rt);

    // With nothing focused, clicking `›` never focuses the stepper button itself.
    assert_eq!(focused_key(&rt), None);
    click(&mut rt, "knobs-group-next");
    assert_eq!(rt.state.knobs.group.as_deref(), Some("Inner"));
    assert_eq!(focused_key(&rt), None);

    // With a host text field focused, clicking `›` and `‹` keeps the field focused for typing.
    click(&mut rt, "host-input");
    assert_eq!(focused_key(&rt).as_deref(), Some("host-input"));
    rt.key(KeyEvent { key: Key::Text("a".into()), mods: Mods::default() });
    settle(&mut rt);
    assert_eq!(rt.state.host_edit.text, "a");

    click(&mut rt, "knobs-group-next");
    assert_eq!(rt.state.knobs.group.as_deref(), Some("Right"));
    assert_eq!(focused_key(&rt).as_deref(), Some("host-input"));

    click(&mut rt, "knobs-group-prev");
    assert_eq!(rt.state.knobs.group.as_deref(), Some("Inner"));
    assert_eq!(focused_key(&rt).as_deref(), Some("host-input"));

    rt.key(KeyEvent { key: Key::Text("b".into()), mods: Mods::default() });
    settle(&mut rt);
    assert_eq!(rt.state.host_edit.text, "ab");
}

#[test]
fn inline_panel_has_no_drag_handle_or_floating_steppers() {
    fn inline_only(s: &D, _: &mut Cx<D>) -> El {
        col().w(300.0).child(inline(&s.knobs, DRAG_GROUPS, Style::dark(), |s: &mut D| &mut s.knobs, false))
    }
    let mut rt = Runtime::new(D::default(), inline_only, (400.0, 500.0), Env::new(true, 1.0));
    settle(&mut rt);
    assert!(rt.find("knobs-head-drag").is_none());
    assert!(rt.find("knobs-group-prev").is_none());
    assert!(rt.find("knobs-group-next").is_none());
}

#[test]
fn key_groups_and_open_menus_cycle_groups_instantly_and_reject_alt_graph() {
    fn toggle_chord() -> KeyEvent {
        match KeyPlatform::current() {
            KeyPlatform::Mac => KeyEvent {
                key: Key::Command('k'),
                mods: Mods { ctrl: true, alt: true, logo: true, ..Mods::default() },
            },
            _ => KeyEvent {
                key: Key::Command('k'),
                mods: Mods { ctrl: true, alt: true, cmd: true, shift: true, ..Mods::default() },
            },
        }
    }

    let mut rt = Runtime::new(D::default(), drag_view, (1000.0, 700.0), Env::new(true, 1.0));
    rt.on_key = Some(|s, ev, tx| crate::key_groups(&mut s.knobs, DRAG_GROUPS, ev, tx));
    settle(&mut rt);

    // Ignored while closed.
    rt.key(group_chord(']'));
    settle(&mut rt);
    assert!(!rt.state.knobs.open);
    assert_eq!(rt.state.knobs.group, None);

    // In `side`, `key_groups` slides the drawer on toggle/close and snaps (`tx.instant()`) on group steps.
    fn side_drag_view(s: &D, _: &mut Cx<D>) -> El {
        crate::side(el().key("page").grow(1.0).h_full(), &s.knobs, DRAG_GROUPS, Style::dark(), |s: &mut D| &mut s.knobs)
    }
    let mut srt = Runtime::new(D::default(), side_drag_view, (820.0, 520.0), Env::new(true, 1.0));
    srt.on_key = Some(|s, ev, tx| crate::key_groups(&mut s.knobs, DRAG_GROUPS, ev, tx));
    settle(&mut srt);
    srt.key(toggle_chord());
    srt.frame(1.0 / 60.0);
    let mid_w = key_rect(&srt, "knobs-side")[2];
    assert!(mid_w > 1.0 && mid_w < crate::SIDE_W - 10.0, "toggle slides mid-flight: {mid_w}");
    srt.settle_all();
    srt.frame(1.0 / 60.0);
    assert!((key_rect(&srt, "knobs-side")[2] - crate::SIDE_W).abs() < 0.5);
    srt.key(group_chord(']'));
    srt.frame(1.0 / 60.0);
    assert_eq!(srt.state.knobs.group.as_deref(), Some("Inner"));
    assert!(!srt.frame(1.0 / 60.0), "group step commits with tx.instant() and leaves no running spring");

    // Toggle opens the panel; global `key_groups` cycles groups and ignores plain typing / Cmd+Shift+].
    rt.key(toggle_chord());
    settle(&mut rt);
    assert!(rt.state.knobs.open);

    rt.key(group_chord(']'));
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.knobs.group.as_deref(), Some("Inner"));

    // Layout-base matching via `matches_tx` handles macOS Option-modified characters (such as `“` for `[`).
    let prev_mods = group_chord('[').mods;
    rt.key_with(
        KeyEvent { key: Key::Text("\u{201c}".into()), mods: prev_mods },
        PhysicalKeyCode::BracketLeft,
        Some('['),
    );
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.knobs.group.as_deref(), Some("Left"));

    // `AltGr` (`KeyModifierState::alt_graph`) never triggers group cycling or toggling.
    rt.set_key_modifier_state(KeyModifierState::default().with_alt_graph(true));
    rt.key(group_chord(']'));
    rt.key(group_chord('['));
    rt.key(toggle_chord());
    settle(&mut rt);
    assert!(rt.state.knobs.open);
    assert_eq!(rt.state.knobs.group.as_deref(), Some("Left"));
    rt.set_key_modifier_state(KeyModifierState::default());

    let plain_bracket = KeyEvent { key: Key::Text("]".into()), mods: Mods::default() };
    rt.key(plain_bracket);
    let cmd_shift = KeyEvent {
        key: Key::Text("]".into()),
        mods: Mods { cmd: true, logo: true, shift: true, ..Mods::default() },
    };
    rt.key(cmd_shift);
    settle(&mut rt);
    assert_eq!(rt.state.knobs.group.as_deref(), Some("Left"));

    // Group cycling works while `Menu::Groups` (`knobs-group-input`) is open, except during IME composition.
    click(&mut rt, "knobs-group");
    assert_eq!(focused_key(&rt).as_deref(), Some("knobs-group-input"));
    rt.ime(Ime::Preedit("in".into(), Some((0, 2)), Vec::new()));
    rt.key(group_chord(']'));
    settle(&mut rt);
    assert!(rt.state.knobs.groups_open(), "IME composition blocks group chord");
    assert_eq!(rt.state.knobs.group, Some("Left".into()));

    rt.ime(Ime::Commit(String::new()));
    rt.key(group_chord(']'));
    settle(&mut rt);
    assert!(!rt.state.knobs.menu_open());
    assert_eq!(rt.state.knobs.group.as_deref(), Some("Inner"));

    // Group cycling also works while `Menu::Groups` is open inside Playground `side_key`.
    #[derive(Default)]
    struct P {
        knobs: Knobs,
    }
    fn stage(_: &P, _: &mut Cx<P>) -> El {
        el().key("stage").w(120.0).h(80.0)
    }
    fn side_col(s: &P, active: bool, _: &mut Cx<P>) -> El {
        inline(&s.knobs, DRAG_GROUPS, Style::dark(), |s: &mut P| &mut s.knobs, active)
    }
    let story = rune::Story::new("Demo/Side", P::default, stage)
        .side_keys(side_col, crate::side_key(DRAG_GROUPS, |s: &mut P| &mut s.knobs));
    let spec = rune::AppSpec::new("SideChordTest", (900.0, 640.0), P::default, stage);
    let mut prt = rune::App::new(spec)
        .playground(rune::Playground::new().story(story))
        .headless_runtime((900.0, 640.0), Env::new(true, 1.0));
    prt.open_playground("demo-side", None);
    for _ in 0..4 {
        prt.frame(1.0 / 60.0);
    }
    prt.key(KeyEvent { key: Key::Right, mods: Mods::default() });
    for _ in 0..4 {
        prt.frame(1.0 / 60.0);
    }
    prt.key(KeyEvent { key: Key::Text("/".into()), mods: Mods::default() });
    for _ in 0..4 {
        prt.frame(1.0 / 60.0);
    }
    assert_eq!(focused_key(&prt).as_deref(), Some("knobs-group-input"));
    prt.key(group_chord(']'));
    for _ in 0..4 {
        prt.frame(1.0 / 60.0);
    }
    assert_eq!(
        prt.playground_state::<P>().and_then(|s| s.knobs.group.clone()).as_deref(),
        Some("Inner")
    );
    assert_eq!(focused_key(&prt).as_deref(), Some("playground-slot-0"));
}

#[test]
fn knobs_is_send_sync_clones_independent_drag_handle_and_ignores_transient_drag_in_eq() {
    fn assert_send_sync<T: Send + Sync>() {}
    assert_send_sync::<Knobs>();

    let mut k1 = Knobs::default();
    k1.show();
    let k2 = k1.clone();
    assert!(!std::sync::Arc::ptr_eq(&k1.panel_drag.handle(), &k2.panel_drag.handle()));

    // Step `k1`'s interior drag state into active `Dragging` with a non-zero live offset.
    let h1 = k1.panel_drag.handle();
    h1.step(PanelDragEvent::Down {
        fallback_clamped: [0.0, 0.0],
        fallback_before: [0.0, 0.0],
        bounds: Some(((1000.0, 700.0), (300.0, 200.0))),
        menu_open: false,
    });
    let step = h1.step(PanelDragEvent::Move {
        dx: -120.0,
        dy: 60.0,
        pin: [0.0, 0.0],
        bounds: Some(((1000.0, 700.0), (300.0, 200.0))),
    });
    assert_eq!(step, PanelDragStep::Promote { live_delta: [-120.0, 60.0] });
    h1.snap_live([-120.0, 60.0]);

    assert!(k1.is_dragging_panel());
    assert_eq!(k1.panel_offset(), [-120.0, 60.0]);
    assert!(!k2.is_dragging_panel(), "cloned Knobs owns an independent drag handle");
    assert_eq!(k2.panel_offset(), [0.0, 0.0]);
    assert_eq!(k1, k2, "PartialEq ignores transient interior drag state");

    let k3 = k1.clone();
    assert!(!std::sync::Arc::ptr_eq(&k1.panel_drag.handle(), &k3.panel_drag.handle()));
    assert_eq!(k3.panel_offset(), [-120.0, 60.0]);
    k1.reset_panel_drag();
    assert_eq!(k3.panel_offset(), [-120.0, 60.0], "resetting k1 leaves clone k3 untouched");
}

#[test]
fn mid_drag_set_viewport_reclamps_on_resize_frame_subsequent_moves_and_release() {
    let assert_in_viewport = |rt: &Runtime<D>, vw: f32, vh: f32, label: &str| {
        let r = key_rect(rt, "knobs-panel");
        if vw >= W + 2.0 * MARGIN {
            assert!(r[0] >= MARGIN - 0.5, "{label}: left {r:?} in {vw}x{vh}");
            assert!(r[0] + r[2] <= vw - MARGIN + 0.5, "{label}: right {r:?} in {vw}x{vh}");
        } else if vw >= W {
            let want_x = (vw - W) * 0.5;
            assert!((r[0] - want_x).abs() < 0.5, "{label}: centered x={want_x}, got {r:?}");
        } else {
            assert!(r[0].abs() < 0.5, "{label}: tiny window pins x=0, got {r:?}");
        }
        if vh >= r[3] + 2.0 * MARGIN {
            assert!(r[1] >= MARGIN - 0.5, "{label}: top {r:?} in {vw}x{vh}");
            assert!(r[1] + r[3] <= vh - MARGIN + 0.5, "{label}: bottom {r:?} in {vw}x{vh}");
        } else {
            let want_y = (vh - HEADER_STRIP_H).clamp(0.0, MARGIN);
            assert!((r[1] - want_y).abs() < 0.5, "{label}: short window y={want_y}, got {r:?}");
        }
        assert!(
            rt.live_only_warnings().is_empty(),
            "{label}: live_only warnings: {:?}",
            rt.live_only_warnings()
        );
    };

    // Exercise both starting from default `[0, 0]` and starting from an already-displaced offset
    // `[-500, 360]` where shrinking changes layout `pin` away from `anchor` mid-drag.
    for initial_drag in [None, Some((-500.0_f32, 360.0_f32))] {
        let mut s = D::default();
        s.knobs.show();
        let mut rt = Runtime::new(s, drag_view, (1000.0, 700.0), Env::new(true, 1.0));
        settle(&mut rt);

        if let Some((dx0, dy0)) = initial_drag {
            let (gx, gy) = head_grab_point(&rt);
            rt.pointer_down(gx, gy);
            rt.pointer_move(gx + dx0, gy + dy0);
            rt.pointer_up(gx + dx0, gy + dy0);
            settle(&mut rt);
            assert_eq!(rt.state.knobs.panel_offset(), [dx0, dy0]);
        }

        // Start a held drag in 1000x700, confirm promotion to Grabbing, then pull toward bottom-left.
        let (gx, gy) = head_grab_point(&rt);
        rt.pointer_down(gx, gy);
        rt.frame(1.0 / 60.0);
        rt.pointer_move(gx - 20.0, gy - 10.0);
        rt.frame(1.0 / 60.0);
        assert!(rt.state.knobs.is_dragging_panel());
        assert_eq!(rt.cursor(), Cursor::Grabbing);
        let (mut px, mut py) = (gx - 520.0, gy + 380.0);
        rt.pointer_move(px, py);
        settle(&mut rt);
        assert!(rt.state.knobs.is_dragging_panel());
        assert_in_viewport(&rt, 1000.0, 700.0, "1000x700 active drag");

        // 1. Shrink to 460x340 while still holding drag: resize frame itself must clamp immediately.
        rt.set_viewport((460.0, 340.0), 1.0);
        settle(&mut rt);
        assert!(rt.state.knobs.is_dragging_panel());
        assert_in_viewport(&rt, 460.0, 340.0, "460x340 resize frame before move");

        // Move pointer in both directions while held in 460x340.
        for (dx, dy) in [(-600.0, 420.0), (450.0, -350.0), (-80.0, 40.0)] {
            px = gx + dx;
            py = gy + dy;
            rt.pointer_move(px, py);
            rt.frame(1.0 / 60.0);
            assert_in_viewport(&rt, 460.0, 340.0, "460x340 subsequent Phase::Move");
        }

        // 2. Shrink to 310x340 (< 324 pt width, >= 300 pt panel width) while still holding drag.
        rt.set_viewport((310.0, 340.0), 1.0);
        settle(&mut rt);
        assert!(rt.state.knobs.is_dragging_panel());
        assert_in_viewport(&rt, 310.0, 340.0, "310x340 (<324pt) resize frame");

        px = gx - 250.0;
        py = gy + 300.0;
        rt.pointer_move(px, py);
        rt.frame(1.0 / 60.0);
        assert_in_viewport(&rt, 310.0, 340.0, "310x340 (<324pt) subsequent Phase::Move");

        // 3. Shrink to 220x340 (< 300 pt panel width) while still holding drag.
        rt.set_viewport((220.0, 340.0), 1.0);
        settle(&mut rt);
        assert!(rt.state.knobs.is_dragging_panel());
        assert_in_viewport(&rt, 220.0, 340.0, "220x340 (<300pt) resize frame");

        for (dx, dy) in [(-400.0, 500.0), (400.0, -500.0), (0.0, 60.0)] {
            px = gx + dx;
            py = gy + dy;
            rt.pointer_move(px, py);
            rt.frame(1.0 / 60.0);
            assert_in_viewport(&rt, 220.0, 340.0, "220x340 (<300pt) subsequent Phase::Move");
        }

        // Release drag in the narrow window: no jump, live delta resets to [0, 0], panel stays in bounds.
        let before_up = key_rect(&rt, "knobs-panel");
        rt.pointer_up(px, py);
        settle(&mut rt);
        assert!(!rt.state.knobs.is_dragging_panel());
        assert_eq!(rt.state.knobs.panel_drag.live().get(), [0.0, 0.0]);
        assert_in_viewport(&rt, 220.0, 340.0, "220x340 after release");
        let after_up = key_rect(&rt, "knobs-panel");
        assert!((after_up[0] - before_up[0]).abs() < 0.5, "{after_up:?} vs {before_up:?}");
        assert!((after_up[1] - before_up[1]).abs() < 0.5, "{after_up:?} vs {before_up:?}");
    }
}

#[test]
fn narrow_window_double_press_at_origin_makes_zero_lens_calls_and_does_not_dirty_tracked() {
    use rune::Tracked;

    struct NarrowTracked {
        knobs: Tracked<Box<Knobs>>,
        lens_calls: usize,
    }

    fn narrow_lens(s: &mut NarrowTracked) -> &mut Knobs {
        s.lens_calls += 1;
        &mut s.knobs
    }

    fn narrow_view(s: &NarrowTracked, _: &mut Cx<NarrowTracked>) -> El {
        el().key("root")
            .w_full()
            .h_full()
            .child(el().key("left").w(120.0).h(120.0))
            .child(layer(&s.knobs, DRAG_GROUPS, Style::dark(), narrow_lens))
    }

    for vw in [310.0_f32, 220.0_f32] {
        let mut k = Knobs::default();
        k.show();
        let host = NarrowTracked {
            knobs: Tracked::new(Box::new(k)),
            lens_calls: 0,
        };
        let mut rt = Runtime::new(host, narrow_view, (vw, 340.0), Env::new(true, 1.0));
        for _ in 0..4 {
            rt.frame(1.0 / 60.0);
        }

        // In narrow (< 324 pt) windows, `clamped[0] != 0.0` even though `panel_offset == [0.0, 0.0]`.
        let panel = rt
            .elements()
            .into_iter()
            .find(|e| e.key.as_deref() == Some("knobs-panel"))
            .unwrap()
            .rect;
        let head = rt
            .elements()
            .into_iter()
            .find(|e| e.key.as_deref() == Some("knobs-head"))
            .unwrap()
            .rect;
        assert_eq!(rt.state.knobs.panel_offset(), [0.0, 0.0]);
        if vw < W {
            assert!(panel[0].abs() < 0.5, "vw={vw}: {panel:?}");
        } else {
            assert!((panel[0] - (vw - W) * 0.5).abs() < 0.5, "vw={vw}: {panel:?}");
        }

        let (hx, hy) = (head[0] + 24.0, head[1] + head[3] * 0.5);
        rt.state.lens_calls = 0;
        let v_before = Tracked::version(&rt.state.knobs);

        // Double-click at origin in `< 324 pt` window: 0 `lens` calls and 0 `Tracked::version` bumps.
        rt.pointer_down(hx, hy);
        rt.pointer_move(hx + 1.0, hy);
        rt.pointer_up(hx + 1.0, hy);
        rt.frame(0.05);
        rt.pointer_down(hx + 1.0, hy);
        rt.pointer_move(hx, hy + 1.0);
        rt.pointer_up(hx, hy + 1.0);
        rt.frame(1.0 / 60.0);

        assert_eq!(rt.state.lens_calls, 0, "vw={vw}: double-click at origin must not call lens");
        assert_eq!(Tracked::version(&rt.state.knobs), v_before, "vw={vw}: Tracked must stay clean");
        assert!(rt.live_only_warnings().is_empty(), "vw={vw}: {:?}", rt.live_only_warnings());

        // Dragging vertically away from `[0, 0]`, then double-clicking, resets back to `[0, 0]`
        // with 1 `lens` call, and a subsequent double-click is back to 0 `lens` calls.
        rt.pointer_down(hx, hy);
        rt.pointer_move(hx, hy + 70.0);
        rt.pointer_up(hx, hy + 70.0);
        for _ in 0..4 {
            rt.frame(1.0 / 60.0);
        }
        assert_ne!(rt.state.knobs.panel_offset(), [0.0, 0.0]);

        let moved_head = rt
            .elements()
            .into_iter()
            .find(|e| e.key.as_deref() == Some("knobs-head"))
            .unwrap()
            .rect;
        let (mx, my) = (moved_head[0] + 24.0, moved_head[1] + moved_head[3] * 0.5);
        rt.state.lens_calls = 0;
        rt.pointer_down(mx, my);
        rt.pointer_up(mx, my);
        rt.frame(0.05);
        rt.pointer_down(mx, my);
        rt.pointer_up(mx, my);
        rt.frame(1.0 / 60.0);
        assert_eq!(rt.state.lens_calls, 1, "vw={vw}: non-zero offset resets with 1 lens call");
        assert_eq!(rt.state.knobs.panel_offset(), [0.0, 0.0]);
        rt.settle_all();
        for _ in 0..4 {
            rt.frame(1.0 / 60.0);
        }

        rt.state.lens_calls = 0;
        let v_after_reset = Tracked::version(&rt.state.knobs);
        rt.pointer_down(hx, hy);
        rt.pointer_up(hx, hy);
        rt.frame(0.05);
        rt.pointer_down(hx, hy);
        rt.pointer_up(hx, hy);
        rt.frame(1.0 / 60.0);
        assert_eq!(rt.state.lens_calls, 0, "vw={vw}: second double-click at origin makes 0 lens calls");
        assert_eq!(Tracked::version(&rt.state.knobs), v_after_reset);
    }
}