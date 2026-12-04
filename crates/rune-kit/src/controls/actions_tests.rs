use rune::{Color, Cx, El, Env, Runtime, col};

use super::*;
use crate::{PaletteSeed, over};

const fn rgb(r: f32, g: f32, b: f32) -> Color {
    Color { r, g, b, a: 1.0 }
}

const DANGER_BG: Color = rgb(0.45, 0.12, 0.14);
const DANGER_FG: Color = rgb(0.92, 0.25, 0.28);
const DANGER_BORDER: Color = rgb(0.75, 0.22, 0.24);
const BORDER_BASE: Color = rgb(0.25, 0.35, 0.45);
const TEXT_BASE: Color = rgb(0.85, 0.88, 0.90);

fn distinct_kit() -> Kit {
    let mut k = Kit::neutral(true);
    k.c.danger.bg = DANGER_BG;
    k.c.danger.fg = DANGER_FG;
    k.c.danger.border = DANGER_BORDER;
    k.c.border_base = BORDER_BASE;
    k.c.text_base = TEXT_BASE;
    k
}

#[derive(Default)]
struct Counter {
    rest_presses: usize,
    disabled_presses: usize,
}

fn view(_: &Counter, _: &mut Cx<Counter>) -> El {
    let k = distinct_kit();
    let pal = Kit::from_palette(PaletteSeed {
        bg: rgb(0.08, 0.09, 0.10),
        fg: rgb(0.95, 0.95, 0.96),
        accent: rgb(0.20, 0.50, 0.90),
    });
    col()
        .gap(8.0)
        .child(
            IconButton::new(k.glyph.close)
                .variant(IconButtonVariant::Danger)
                .label("Close")
                .on_press(|s: &mut Counter| s.rest_presses += 1)
                .build(&k)
                .key("danger-rest"),
        )
        .child(
            IconButton::new(k.glyph.close)
                .variant(IconButtonVariant::Danger)
                .state(State::Hover)
                .label("Close hover")
                .build(&k)
                .key("danger-hover"),
        )
        .child(
            IconButton::new(k.glyph.close)
                .variant(IconButtonVariant::Danger)
                .state(State::Pressed)
                .label("Close pressed")
                .build(&k)
                .key("danger-pressed"),
        )
        .child(
            IconButton::new(k.glyph.close)
                .variant(IconButtonVariant::Danger)
                .disabled(true)
                .label("Close disabled")
                .on_press(|s: &mut Counter| s.disabled_presses += 1)
                .build(&k)
                .key("danger-disabled"),
        )
        .child(
            IconButton::new(k.glyph.close)
                .variant(IconButtonVariant::Ghost)
                .label("Ghost")
                .build(&k)
                .key("ghost-rest"),
        )
        .child(
            IconButton::new(pal.glyph.close)
                .variant(IconButtonVariant::Danger)
                .label("Palette danger")
                .build(&pal)
                .key("palette-danger"),
        )
}

#[test]
fn danger_icon_button_paints_danger_tokens_and_ghost_states() {
    let k = distinct_kit();
    let pal = Kit::from_palette(PaletteSeed {
        bg: rgb(0.08, 0.09, 0.10),
        fg: rgb(0.95, 0.95, 0.96),
        accent: rgb(0.20, 0.50, 0.90),
    });

    let mut rt = Runtime::new(Counter::default(), view, (200.0, 300.0), Env::new(true, 1.0));
    rt.frame(0.0);
    rt.settle_all();
    rt.frame(0.0);

    let els = rt.elements();
    let find = |key: &str| els.iter().find(|e| e.key.as_deref() == Some(key)).unwrap_or_else(|| panic!("missing {key}"));
    let icon_color = |key: &str| {
        let path = format!("{}/icon", find(key).path);
        els.iter().find(|e| e.path == path).unwrap_or_else(|| panic!("missing {path}")).text_color
    };
    let assert_danger_ring = |key: &str, expected: Color| {
        let pose = rt.presented_pose(key).unwrap_or_else(|| panic!("missing pose {key}"));
        let shadows = pose.shadows();
        assert_eq!(shadows.len(), 1, "{key}: expected single inset ring, got {shadows:?}");
        assert!(shadows[0].inset && shadows[0].spread == 1.0 && shadows[0].blur == 0.0, "{key}: {shadows:?}");
        assert_eq!(shadows[0].color, expected, "{key}: ring color");
    };

    // Rest: danger fill, danger.fg glyph, 1 pt inset danger.border ring, unfaded, focusable.
    let rest = find("danger-rest");
    assert_eq!(rest.fill, DANGER_BG);
    assert_eq!(icon_color("danger-rest"), Some(DANGER_FG));
    assert_eq!(rest.layer_opacity, 1.0);
    assert!(rest.focusable);
    assert_danger_ring("danger-rest", DANGER_BORDER);

    // Hover and Pressed composite the ghost hover/press overlays over danger.bg.
    assert_eq!(find("danger-hover").fill, over(k.c.hover, DANGER_BG));
    assert_eq!(icon_color("danger-hover"), Some(DANGER_FG));
    assert_danger_ring("danger-hover", DANGER_BORDER);

    assert_eq!(find("danger-pressed").fill, over(k.c.pressed, DANGER_BG));
    assert_eq!(icon_color("danger-pressed"), Some(DANGER_FG));
    assert_danger_ring("danger-pressed", DANGER_BORDER);

    // Disabled keeps the danger surface and ring, dims to ghost's 0.5 opacity, drops focus and press.
    let dis = find("danger-disabled");
    assert_eq!(dis.fill, DANGER_BG);
    assert_eq!(icon_color("danger-disabled"), Some(DANGER_FG));
    assert_eq!(dis.layer_opacity, 0.5);
    assert!(!dis.focusable);
    assert_danger_ring("danger-disabled", DANGER_BORDER);

    // Ghost default stays transparent with no shadows and text_base glyph.
    let ghost = find("ghost-rest");
    assert_eq!(ghost.fill, Color::TRANSPARENT);
    assert_eq!(icon_color("ghost-rest"), Some(TEXT_BASE));
    assert!(rt.presented_pose("ghost-rest").unwrap().shadows().is_empty());

    // Kit::from_palette sets `kit.ring`, which must not overwrite the danger inset ring.
    assert_eq!(find("palette-danger").fill, pal.c.danger.bg);
    assert_eq!(icon_color("palette-danger"), Some(pal.c.danger.fg));
    assert_danger_ring("palette-danger", pal.c.danger.border);

    // Clicking rest fires on_press; clicking disabled does not.
    let (rx, ry) = rt.find("danger-rest").unwrap();
    rt.pointer_down(rx, ry);
    rt.pointer_up(rx, ry);
    let (dx, dy) = rt.find("danger-disabled").unwrap();
    rt.pointer_down(dx, dy);
    rt.pointer_up(dx, dy);
    rt.frame(0.016);
    assert_eq!(rt.state.rest_presses, 1);
    assert_eq!(rt.state.disabled_presses, 0);
}
