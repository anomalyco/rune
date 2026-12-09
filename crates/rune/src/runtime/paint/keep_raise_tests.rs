use super::*;
use crate::text::LinkPaint;
use crate::{Align, Color, Cx, Env, Key, KeyEvent, Link, LoopSpec, Mods, Runtime, Side, col, el, row, text};

const fn rgb(r: f32, g: f32, b: f32) -> Color { Color { r, g, b, a: 1.0 } }
const fn rgba(r: f32, g: f32, b: f32, a: f32) -> Color { Color { r, g, b, a } }

fn assert_copy_matches_fresh<S: 'static>(
    strict: &mut Runtime<S>,
    copy: &mut Runtime<S>,
    fresh: &mut Runtime<S>,
    dt: f64,
    label: &str,
) {
    strict.frame(dt);
    copy.frame(dt);
    fresh.core_mut().paint.keep.off_once = true;
    fresh.frame(dt);
    assert_eq!(
        bytemuck::cast_slice::<Instance, u8>(&copy.core().instances),
        bytemuck::cast_slice::<Instance, u8>(&fresh.core().instances),
        "{label}: copied instances differ from fresh paint",
    );
    assert_eq!(copy.core().hit.hits, fresh.core().hit.hits, "{label}: copied hits differ from fresh paint");
    #[cfg(debug_assertions)]
    assert_eq!(strict.paint_keep_mismatches(), 0, "{label}: strict keep_check mismatches");
}

#[test]
fn idle_links_keep_and_active_link_hover_press_focus_repaint_cleanly() {
    let view = |_: &(), _: &mut Cx<()>| {
        let hover = LinkPaint::new().color(rgb(0.2, 0.6, 1.0)).underline(rgb(0.2, 0.6, 1.0));
        let pressed = LinkPaint::new().color(rgb(1.0, 0.3, 0.2)).bg(rgba(1.0, 0.3, 0.2, 0.2));
        let focused = LinkPaint::new().color(rgb(0.9, 0.8, 0.1)).underline(rgb(0.9, 0.8, 0.1));
        let spinner = el().key("spin").size(16.0, 16.0).fill(Color::WHITE).looping(LoopSpec::rotation(1.0));
        let card = |i: usize| {
            let link_a = Link::new(5..10, format!("a-{i}")).hover(hover).pressed(pressed).focused(focused);
            let link_b = Link::new(15..20, format!("b-{i}")).hover(hover).pressed(pressed).focused(focused);
            col()
                .key(format!("card-{i}"))
                .w(260.0)
                .h(32.0)
                .fill(rgb(0.12, 0.12, 0.14))
                .child(
                    text("Read alpha and beta today")
                        .key(format!("link-text-{i}"))
                        .size(240.0, 24.0)
                        .color(Color::WHITE)
                        .link(link_a)
                        .link(link_b),
                )
        };
        col()
            .w_full()
            .h_full()
            .gap(6.0)
            .padding(8.0)
            .child(spinner)
            .child(card(0))
            .child(card(1))
            .child(card(2))
    };

    let dt = 1.0 / 60.0;
    let mut strict = Runtime::new((), view, (320.0, 200.0), Env::new(true, 1.0));
    #[cfg(debug_assertions)]
    strict.set_paint_keep_strict(true);
    let mut copy = Runtime::new((), view, (320.0, 200.0), Env::new(true, 1.0));
    let mut fresh = Runtime::new((), view, (320.0, 200.0), Env::new(true, 1.0));

    for r in [&mut strict, &mut copy, &mut fresh] {
        r.frame(0.0);
        r.frame(dt);
    }
    copy.core_mut().paint.keep.force_copy = true;

    // 1. Idle frame: all three link-bearing cards pass static_ok and keep cleanly.
    assert_copy_matches_fresh(&mut strict, &mut copy, &mut fresh, dt, "idle");
    let idx_of = |rt: &Runtime<()>, k: &str| {
        rt.core().tree.nodes.iter().position(|n| n.key.as_deref() == Some(k)).unwrap()
    };
    for k in ["card-0", "link-text-0", "card-1", "link-text-1", "card-2", "link-text-2"] {
        let i = idx_of(&copy, k);
        assert!(copy.core().paint.keep.fits[i], "{k} must pass static_ok");
        assert!(copy.core().paint.keep.clean[i], "{k} must be clean while idle");
    }
    let idle_kept = copy.core().paint.keep.last_kept;
    assert!(idle_kept >= 6, "expected all 3 link cards kept while idle, got {idle_kept}");
    let idle_bytes = bytemuck::cast_slice::<Instance, u8>(&copy.core().instances).to_vec();

    // 2. Hover link a-0: card-0 repaints with hover paint while card-1 & card-2 stay kept.
    let (lx0, ly0) = copy.core().find_link("a-0").expect("a-0 link rect");
    let (lx1, ly1) = copy.core().find_link("b-0").expect("b-0 link rect");
    for r in [&mut strict, &mut copy, &mut fresh] {
        r.pointer_move(lx0, ly0);
    }
    assert_copy_matches_fresh(&mut strict, &mut copy, &mut fresh, dt, "hover a-0");
    assert_ne!(bytemuck::cast_slice::<Instance, u8>(&copy.core().instances), idle_bytes.as_slice(), "hover must change painted output");
    assert!(copy.core().paint.keep.last_kept >= 4, "sibling link cards must stay kept while hovering a-0");

    // 3. Press link a-0, then move hover to link b-0 on the same text node.
    for r in [&mut strict, &mut copy, &mut fresh] {
        r.pointer_down(lx0, ly0);
    }
    assert_copy_matches_fresh(&mut strict, &mut copy, &mut fresh, dt, "press a-0");
    assert!(copy.core().paint.keep.last_kept >= 4, "sibling link cards must stay kept while pressing a-0");

    for r in [&mut strict, &mut copy, &mut fresh] {
        r.pointer_up(lx0, ly0);
        r.pointer_move(lx1, ly1);
    }
    assert_copy_matches_fresh(&mut strict, &mut copy, &mut fresh, dt, "hover b-0");

    // 4. Move pointer away: card-0 repaints back to idle, then keeps again on the following frame.
    for r in [&mut strict, &mut copy, &mut fresh] {
        r.pointer_move(300.0, 190.0);
    }
    assert_copy_matches_fresh(&mut strict, &mut copy, &mut fresh, dt, "leave card-0");
    assert_eq!(bytemuck::cast_slice::<Instance, u8>(&copy.core().instances), idle_bytes.as_slice(), "leaving link must restore idle paint");
    assert_copy_matches_fresh(&mut strict, &mut copy, &mut fresh, dt, "idle after leave");
    assert_eq!(copy.core().paint.keep.last_kept, idle_kept, "card-0 must keep again after hover leaves");

    // 5. Keyboard focus a link via Tab, move to next link, and leave: always bit-exact.
    let tab = || KeyEvent { key: Key::Tab, mods: Mods::default() };
    for r in [&mut strict, &mut copy, &mut fresh] {
        r.key(tab());
    }
    assert_copy_matches_fresh(&mut strict, &mut copy, &mut fresh, dt, "kbd focus link 0");
    assert!(copy.core().paint.keep.last_kept >= 4, "unfocused link cards must keep during link focus");
    for r in [&mut strict, &mut copy, &mut fresh] {
        r.key(tab());
    }
    assert_copy_matches_fresh(&mut strict, &mut copy, &mut fresh, dt, "kbd focus link 1");
}

#[test]
fn raised_overlay_preserves_paint_keep_for_sibling_subtrees() {
    struct State {
        layer_on_last: bool,
        show_extra_child: bool,
    }

    let view = |s: &State, _: &mut Cx<State>| {
        let spinner = el().key("spin").size(16.0, 16.0).fill(Color::WHITE).looping(LoopSpec::rotation(1.0));
        let panel_a = col()
            .key("panel-a")
            .size(120.0, 48.0)
            .fill(rgb(0.15, 0.2, 0.3))
            .child(text("Left panel").key("label-a").color(Color::WHITE));
        let toast_host = col()
            .key("toast-host")
            .size(120.0, 48.0)
            .fill(rgb(0.2, 0.15, 0.15))
            .child(text("Host sibling").key("host-sib").color(Color::WHITE))
            .child(
                el().key("toast")
                    .absolute(40.0, 12.0)
                    .size(90.0, 28.0)
                    .fill(rgb(0.9, 0.3, 0.2))
                    .raise()
                    .child(text("Raised toast").key("toast-text").color(Color::WHITE)),
            );
        let mut panel_c = col()
            .key("panel-c")
            .size(120.0, 48.0)
            .fill(rgb(0.15, 0.28, 0.2))
            .paint_order(10)
            .child(text("Right panel A").key("label-c1").color(Color::WHITE));
        if s.show_extra_child {
            panel_c = panel_c.child(text("Right panel B").key("label-c2").color(Color::WHITE));
        }
        if s.layer_on_last {
            panel_c = panel_c.opacity(0.6);
        }
        col()
            .w_full()
            .h_full()
            .gap(6.0)
            .padding(8.0)
            .child(spinner)
            .child(row().key("body").gap(6.0).child(panel_c).child(panel_a).child(toast_host))
    };

    let dt = 1.0 / 60.0;
    let init = || State { layer_on_last: false, show_extra_child: true };
    let mut strict = Runtime::new(init(), view, (420.0, 160.0), Env::new(true, 1.0));
    #[cfg(debug_assertions)]
    strict.set_paint_keep_strict(true);
    let mut copy = Runtime::new(init(), view, (420.0, 160.0), Env::new(true, 1.0));
    let mut fresh = Runtime::new(init(), view, (420.0, 160.0), Env::new(true, 1.0));

    for r in [&mut strict, &mut copy, &mut fresh] {
        r.frame(0.0);
        r.frame(dt);
    }
    copy.core_mut().paint.keep.force_copy = true;

    // 1. Plain Pass-0 siblings (including paint_order-reordered panel-c and host-sib) keep.
    assert!(copy.core().tree.has_raise);
    assert_copy_matches_fresh(&mut strict, &mut copy, &mut fresh, dt, "raise plain");
    assert!(copy.core().paint.keep.last_kept >= 5, "non-raised siblings must keep when .raise() is mounted, got {}", copy.core().paint.keep.last_kept);

    // 2. Enable opacity layer on last Pass-0 panel-c (closed early by close_layers(None) before Pass 1).
    for r in [&mut strict, &mut copy, &mut fresh] {
        r.update(|s, _| s.layer_on_last = true);
    }
    assert_copy_matches_fresh(&mut strict, &mut copy, &mut fresh, dt, "raise layer on last frame 1");
    assert_copy_matches_fresh(&mut strict, &mut copy, &mut fresh, dt, "raise layer on last frame 2");
    assert!(copy.core().paint.keep.last_kept >= 3, "earlier siblings must keep even when rightmost Pass-0 node opens a layer");

    // 3. Unmount panel-c's last child so label-c1 becomes last_pass0 inside panel-c's open layer.
    for r in [&mut strict, &mut copy, &mut fresh] {
        r.update(|s, _| s.show_extra_child = false);
    }
    assert_copy_matches_fresh(&mut strict, &mut copy, &mut fresh, dt, "raise layer last child unmounted");
    assert_copy_matches_fresh(&mut strict, &mut copy, &mut fresh, dt, "raise layer last child steady");
    assert!(copy.core().paint.keep.last_kept >= 3, "non-raised siblings stay kept after rightmost spine shrinks");
}

#[test]
fn lifted_anchor_preserves_paint_keep_for_non_lifted_siblings() {
    let view = |_: &(), _: &mut Cx<()>| {
        let spinner = el().key("spin").size(16.0, 16.0).fill(Color::WHITE).looping(LoopSpec::rotation(1.0));
        // Anchored popover declared before its target so update_layer_paint_order lifts it.
        let popover = el()
            .key("popover")
            .size(80.0, 24.0)
            .fill(rgb(0.2, 0.5, 0.9))
            .anchored("anchor-target", Side::Bottom, Align::Start, 4.0)
            .child(text("Menu").key("pop-text").color(Color::WHITE));
        let card = col()
            .key("clean-card")
            .size(160.0, 40.0)
            .fill(rgb(0.14, 0.14, 0.18))
            .child(text("Unrelated card").key("clean-text").color(Color::WHITE));
        let target = el()
            .key("anchor-target")
            .size(80.0, 24.0)
            .fill(rgb(0.3, 0.3, 0.35))
            .child(text("Anchor").key("target-text").color(Color::WHITE));
        col()
            .w_full()
            .h_full()
            .gap(6.0)
            .padding(8.0)
            .child(spinner)
            .child(popover)
            .child(card)
            .child(target)
    };

    let dt = 1.0 / 60.0;
    let mut strict = Runtime::new((), view, (320.0, 180.0), Env::new(true, 1.0));
    #[cfg(debug_assertions)]
    strict.set_paint_keep_strict(true);
    let mut copy = Runtime::new((), view, (320.0, 180.0), Env::new(true, 1.0));
    let mut fresh = Runtime::new((), view, (320.0, 180.0), Env::new(true, 1.0));

    for r in [&mut strict, &mut copy, &mut fresh] {
        r.frame(0.0);
        r.frame(dt);
    }
    copy.core_mut().paint.keep.force_copy = true;

    assert!(copy.core().paint.has_lifted_anchors(), "popover must be lifted after its anchor");
    assert_copy_matches_fresh(&mut strict, &mut copy, &mut fresh, dt, "lifted anchor");
    assert!(copy.core().paint.keep.last_kept >= 4, "clean-card and anchor-target must keep when a lifted anchor is mounted, got {}", copy.core().paint.keep.last_kept);
}
