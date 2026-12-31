use crate::color::Color;

const fn rgb(r: f32, g: f32, b: f32) -> Color {
    Color { r, g, b, a: 1.0 }
}
use crate::render::{KIND_GLYPH, KIND_GRADIENT};
use crate::runtime::P_BORDER;
use crate::{Cx, Env, Runtime, TextStyle, el, text};
use rune_motion::{Anim, Spring};

const DT: f64 = 1.0 / 120.0;

fn approx4(a: [f32; 4], b: [f32; 4], tol: f32) -> bool {
    (0..4).all(|k| (a[k] - b[k]).abs() <= tol)
}

fn border_of(rt: &Runtime<bool>) -> ([f32; 4], Option<[f32; 4]>) {
    let inst = rt
        .instances
        .iter()
        .find(|i| i.border[3] > 0.0)
        .expect("expected a bordered instance");
    let bottom = (inst.params[1] == KIND_GRADIENT).then_some(inst.uv);
    (inst.border, bottom)
}

fn glyph_red(rt: &Runtime<bool>) -> f32 {
    let mut found = false;
    let mut min_r = f32::INFINITY;
    for inst in &rt.instances {
        if inst.params[1] == KIND_GLYPH && inst.fill[3] > 0.0 {
            found = true;
            min_r = min_r.min(inst.fill[0]);
        }
    }
    assert!(found, "expected at least one painted glyph instance");
    min_r
}

#[test]
fn promoting_hover_press_and_group_border_to_base_border_does_not_flash() {
    let white = Color::WHITE.premul(1.0);

    // 1. hover_border(WHITE) on BLACK -> border(WHITE), including deselect and re-select.
    let hover_view = |selected: &bool, _: &mut Cx<bool>| {
        let item = el().key("item").size(80.0, 40.0);
        if *selected {
            item.border(2.0, Color::WHITE)
        } else {
            item.border(2.0, Color::BLACK).hover_border(Color::WHITE)
        }
    };
    let mut rt = Runtime::new(false, hover_view, (80.0, 40.0), Env::new(true, 1.0));
    rt.frame(0.0);
    rt.pointer_move(40.0, 20.0);
    rt.frame(DT);
    assert!(approx4(border_of(&rt).0, white, 1e-4));
    rt.update(|s, _| *s = true);
    for frame in 0..60 {
        rt.frame(DT);
        let (b, _) = border_of(&rt);
        assert!(approx4(b, white, 1e-4), "hover_border select flashed on frame {frame}: {b:?}");
    }
    rt.update(|s, _| *s = false);
    for _ in 0..120 {
        rt.frame(DT);
    }
    assert!(approx4(border_of(&rt).0, white, 1e-4));
    rt.update(|s, _| *s = true);
    for frame in 0..60 {
        rt.frame(DT);
        let (b, _) = border_of(&rt);
        assert!(approx4(b, white, 1e-4), "hover_border re-select flashed on frame {frame}: {b:?}");
    }

    // 2. Distinct hover_border (0.4) and press_border (0.7) -> border(WHITE) on pointer release.
    let press_view = |selected: &bool, _: &mut Cx<bool>| {
        let item = el().key("item").size(80.0, 40.0).on_press(|s: &mut bool| *s = true);
        if *selected {
            item.border(2.0, Color::WHITE)
        } else {
            item.border(2.0, Color::BLACK)
                .hover_border(rgb(0.4, 0.4, 0.4))
                .press_border(rgb(0.7, 0.7, 0.7))
        }
    };
    let mut rt = Runtime::new(false, press_view, (80.0, 40.0), Env::new(true, 1.0));
    rt.frame(0.0);
    rt.pointer_move(40.0, 20.0);
    rt.frame(DT);
    rt.pointer_down(40.0, 20.0);
    for _ in 0..60 {
        rt.frame(DT);
    }
    let start = border_of(&rt).0[0];
    let press_c = rgb(0.7, 0.7, 0.7);
    let want_press = if rt.srgb_blend() { press_c.premul_srgb(1.0)[0] } else { press_c.premul(1.0)[0] };
    assert!((start - want_press).abs() < 1e-3, "expected pressed border {want_press}, got {start}");
    rt.pointer_up(40.0, 20.0);
    let mut prev = start;
    let mut saw_mid = false;
    for frame in 0..120 {
        rt.frame(DT);
        let cur = border_of(&rt).0[0];
        assert!(cur >= prev - 1e-4, "press_border dipped on frame {frame}: {prev} -> {cur}");
        saw_mid |= cur > start + 1e-4 && cur < 1.0 - 1e-4;
        prev = cur;
    }
    assert!(saw_mid, "expected smooth transition from press_border to WHITE");
    assert!((border_of(&rt).0[0] - 1.0).abs() < 1e-4);

    // 3. group_border(WHITE) on child -> border(WHITE) across select, deselect, and rapid re-select.
    let group_view = |selected: &bool, _: &mut Cx<bool>| {
        let child = el().key("ring").size(80.0, 40.0);
        let child = if *selected {
            child.border(2.0, Color::WHITE)
        } else {
            child.border(2.0, Color::BLACK).group_border(Color::WHITE)
        };
        el().key("btn").size(80.0, 40.0).hover_group_pointer().child(child)
    };
    let mut rt = Runtime::new(false, group_view, (80.0, 40.0), Env::new(true, 1.0));
    rt.frame(0.0);
    rt.pointer_move(40.0, 20.0);
    rt.frame(DT);
    assert!(approx4(border_of(&rt).0, white, 1e-4));
    rt.update(|s, _| *s = true);
    for frame in 0..60 {
        rt.frame(DT);
        assert!(approx4(border_of(&rt).0, white, 1e-4), "group_border select frame {frame}");
    }
    rt.update(|s, _| *s = false);
    for _ in 0..3 {
        rt.frame(DT);
        assert!(approx4(border_of(&rt).0, white, 1e-4));
    }
    rt.update(|s, _| *s = true);
    for frame in 0..60 {
        rt.frame(DT);
        assert!(approx4(border_of(&rt).0, white, 1e-4), "group_border re-select frame {frame}");
    }

    // 4. Gradient border (P_BORDER + P_BORDER_BOTTOM) promoted from hover_border(WHITE).
    let grad_view = |selected: &bool, _: &mut Cx<bool>| {
        let item = el().key("item").size(80.0, 40.0);
        if *selected {
            item.border_gradient(2.0, Color::WHITE, Color::WHITE)
        } else {
            item.border_gradient(2.0, Color::BLACK, Color::BLACK).hover_border(Color::WHITE)
        }
    };
    let mut rt = Runtime::new(false, grad_view, (80.0, 40.0), Env::new(true, 1.0));
    rt.frame(0.0);
    rt.pointer_move(40.0, 20.0);
    rt.frame(DT);
    rt.update(|s, _| *s = true);
    for frame in 0..60 {
        rt.frame(DT);
        let (top, bot) = border_of(&rt);
        assert!(approx4(top, white, 1e-4), "gradient border top flashed on frame {frame}: {top:?}");
        if let Some(bot) = bot {
            assert!(approx4(bot, white, 1e-4), "gradient border bottom flashed on frame {frame}: {bot:?}");
        }
    }

    // 5. Keeping hover_border while changing base border mid-hover does not double-blend.
    let keep_view = |selected: &bool, _: &mut Cx<bool>| {
        let slow = Anim::from(Spring::new(0.4, 0.0));
        let base = if *selected { rgb(0.2, 0.2, 0.2) } else { Color::BLACK };
        el().key("item")
            .size(80.0, 40.0)
            .border(2.0, base)
            .hover_border(Color::WHITE)
            .hover_motion(slow, slow)
    };
    let mut rt = Runtime::new(false, keep_view, (80.0, 40.0), Env::new(true, 1.0));
    rt.frame(0.0);
    rt.pointer_move(40.0, 20.0);
    for _ in 0..10 {
        rt.frame(DT);
    }
    let painted = border_of(&rt).0[0];
    assert!(painted > 0.05 && painted < 0.95, "expected mid-hover border, got {painted}");
    rt.update(|s, _| *s = true);
    rt.frame(DT);
    let slot = rt.tree.find_slot(|n| n.key.as_deref() == Some("item")).expect("item mounted");
    let id = rt.tree.node(slot).id;
    let base_r = rt.scene.store().get(id, P_BORDER).expect("P_BORDER track started").r;
    assert!(base_r < 0.05, "kept hover_border must not seed P_BORDER (got {base_r}, painted {painted})");
}

#[test]
fn promoting_group_and_press_text_color_to_base_color_does_not_flash() {
    // 1. group_color(WHITE) on BLACK text -> color(WHITE) across select, deselect, and re-select.
    let group_view = |selected: &bool, _: &mut Cx<bool>| {
        let lbl = text("Hi").key("lbl").font(TextStyle::new(14.0, 400.0));
        let lbl = if *selected {
            lbl.color(Color::WHITE)
        } else {
            lbl.color(Color::BLACK).group_color(Color::WHITE)
        };
        el().key("row").size(80.0, 40.0).hover_group_pointer().child(lbl)
    };
    let mut rt = Runtime::new(false, group_view, (80.0, 40.0), Env::new(true, 1.0));
    rt.frame(0.0);
    rt.pointer_move(40.0, 20.0);
    rt.frame(DT);
    assert!((glyph_red(&rt) - 1.0).abs() < 1e-3, "expected hovered glyph WHITE");

    rt.update(|s, _| *s = true);
    for frame in 0..60 {
        rt.frame(DT);
        let r = glyph_red(&rt);
        assert!((r - 1.0).abs() < 1e-3, "group_color select flashed on frame {frame}: {r}");
    }
    rt.update(|s, _| *s = false);
    for _ in 0..120 {
        rt.frame(DT);
    }
    rt.update(|s, _| *s = true);
    for frame in 0..60 {
        rt.frame(DT);
        let r = glyph_red(&rt);
        assert!((r - 1.0).abs() < 1e-3, "group_color re-select flashed on frame {frame}: {r}");
    }
    rt.update(|s, _| *s = false);
    for _ in 0..3 {
        rt.frame(DT);
    }
    rt.update(|s, _| *s = true);
    for frame in 0..60 {
        rt.frame(DT);
        let r = glyph_red(&rt);
        assert!((r - 1.0).abs() < 1e-3, "group_color mid-flight re-select flashed on frame {frame}: {r}");
    }

    // 2. Ancestor press_color(WHITE) with plain child text (no vis.cold on child).
    let ancestor_press_view = |selected: &bool, _: &mut Cx<bool>| {
        let lbl = text("Hi")
            .key("lbl")
            .font(TextStyle::new(14.0, 400.0))
            .color(if *selected { Color::WHITE } else { Color::BLACK });
        let btn = el().key("btn").size(80.0, 40.0).on_press(|s: &mut bool| *s = true);
        let btn = if *selected { btn } else { btn.press_color(Color::WHITE) };
        btn.child(lbl)
    };
    let mut rt = Runtime::new(false, ancestor_press_view, (80.0, 40.0), Env::new(true, 1.0));
    rt.frame(0.0);
    rt.pointer_move(40.0, 20.0);
    rt.frame(DT);
    rt.pointer_down(40.0, 20.0);
    for _ in 0..60 {
        rt.frame(DT);
    }
    assert!((glyph_red(&rt) - 1.0).abs() < 1e-3, "expected pressed ancestor glyph WHITE");
    rt.pointer_up(40.0, 20.0);
    for frame in 0..60 {
        rt.frame(DT);
        let r = glyph_red(&rt);
        assert!((r - 1.0).abs() < 1e-3, "ancestor press_color flashed on frame {frame}: {r}");
    }

    // 3. Direct press_color(WHITE) on the text node itself.
    let self_press_view = |selected: &bool, _: &mut Cx<bool>| {
        let lbl = text("Hi")
            .key("lbl")
            .size(80.0, 40.0)
            .font(TextStyle::new(14.0, 400.0))
            .on_press(|s: &mut bool| *s = true);
        if *selected {
            lbl.color(Color::WHITE)
        } else {
            lbl.color(Color::BLACK).press_color(Color::WHITE)
        }
    };
    let mut rt = Runtime::new(false, self_press_view, (80.0, 40.0), Env::new(true, 1.0));
    rt.frame(0.0);
    rt.pointer_move(40.0, 20.0);
    rt.frame(DT);
    rt.pointer_down(40.0, 20.0);
    for _ in 0..60 {
        rt.frame(DT);
    }
    assert!((glyph_red(&rt) - 1.0).abs() < 1e-3, "expected self-pressed glyph WHITE");
    rt.pointer_up(40.0, 20.0);
    for frame in 0..60 {
        rt.frame(DT);
        let r = glyph_red(&rt);
        assert!((r - 1.0).abs() < 1e-3, "self press_color flashed on frame {frame}: {r}");
    }

    // 4. Intermediate group_color (0.5) -> WHITE with custom text_color_motion rises monotonically.
    let mid_view = |selected: &bool, _: &mut Cx<bool>| {
        let lbl = text("Hi")
            .key("lbl")
            .font(TextStyle::new(14.0, 400.0))
            .text_color_motion(Spring::new(0.2, 0.0));
        let lbl = if *selected {
            lbl.color(Color::WHITE)
        } else {
            lbl.color(Color::BLACK).group_color(rgb(0.5, 0.5, 0.5))
        };
        el().key("row").size(80.0, 40.0).hover_group_pointer().child(lbl)
    };
    let mut rt = Runtime::new(false, mid_view, (80.0, 40.0), Env::new(true, 1.0));
    rt.frame(0.0);
    rt.pointer_move(40.0, 20.0);
    rt.frame(DT);
    let start = glyph_red(&rt);
    assert!(start > 0.1 && start < 0.9, "expected mid-grey glyph, got {start}");
    rt.update(|s, _| *s = true);
    let mut prev = start;
    let mut saw_mid = false;
    for frame in 0..120 {
        rt.frame(DT);
        let cur = glyph_red(&rt);
        assert!(cur >= prev - 1e-4, "group_color dipped on frame {frame}: {prev} -> {cur}");
        saw_mid |= cur > start + 1e-4 && cur < 1.0 - 1e-4;
        prev = cur;
    }
    assert!(saw_mid, "expected smooth transition from group_color to WHITE");
    assert!((glyph_red(&rt) - 1.0).abs() < 1e-3);
}

#[test]
fn promoting_hover_and_press_brightness_to_base_brightness_does_not_flash() {
    let want_of = |rt: &Runtime<bool>| {
        let c = Color::WHITE.brightness(0.5);
        if rt.srgb_blend() { c.premul_srgb(1.0) } else { c.premul(1.0) }
    };
    let fill_of = |rt: &Runtime<bool>| {
        rt.instances
            .iter()
            .find(|i| i.fill[3] > 0.0)
            .expect("expected filled instance")
            .fill
    };

    // 1. hover_brightness(0.5) -> brightness(0.5).
    let hover_view = |selected: &bool, _: &mut Cx<bool>| {
        let item = el().key("item").size(80.0, 40.0).fill(Color::WHITE);
        if *selected {
            item.brightness(0.5)
        } else {
            item.brightness(1.0).hover_brightness(0.5)
        }
    };
    let mut rt = Runtime::new(false, hover_view, (80.0, 40.0), Env::new(true, 1.0));
    rt.frame(0.0);
    rt.pointer_move(40.0, 20.0);
    rt.frame(DT);
    let want = want_of(&rt);
    assert!(approx4(fill_of(&rt), want, 1e-4), "hovered {:?} != {want:?}", fill_of(&rt));
    rt.update(|s, _| *s = true);
    for frame in 0..60 {
        rt.frame(DT);
        let f = fill_of(&rt);
        assert!(approx4(f, want, 1e-4), "hover_brightness flashed on frame {frame}: {f:?}");
    }

    // 2. press_brightness(0.5) -> brightness(0.5) on pointer release.
    let press_view = |selected: &bool, _: &mut Cx<bool>| {
        let item = el()
            .key("item")
            .size(80.0, 40.0)
            .fill(Color::WHITE)
            .on_press(|s: &mut bool| *s = true);
        if *selected {
            item.brightness(0.5)
        } else {
            item.brightness(1.0).press_brightness(0.5)
        }
    };
    let mut rt = Runtime::new(false, press_view, (80.0, 40.0), Env::new(true, 1.0));
    rt.frame(0.0);
    rt.pointer_move(40.0, 20.0);
    rt.frame(DT);
    rt.pointer_down(40.0, 20.0);
    for _ in 0..60 {
        rt.frame(DT);
    }
    let want = want_of(&rt);
    assert!(approx4(fill_of(&rt), want, 1e-4), "pressed {:?} != {want:?}", fill_of(&rt));
    rt.pointer_up(40.0, 20.0);
    for frame in 0..60 {
        rt.frame(DT);
        let f = fill_of(&rt);
        assert!(approx4(f, want, 1e-4), "press_brightness flashed on frame {frame}: {f:?}");
    }
}
