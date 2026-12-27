#[allow(unused_imports)]
use crate::runtime::paint::PaintSlotExt as _;
use super::*;
use crate::text::LinkPaint;
use crate::{
    Align, Color, Cx, Env, Key, KeyEvent, Link, LoopSpec, Mods, Runtime, ScrollSpec, Side, TextStyle,
    col, el, row, text,
};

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
    fresh.core_mut().paint.keep.or_insert().off_once = true;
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
fn idle_links_keep_and_active_link_hover_press_focus_blur_unmount_repaint_cleanly() {
    struct State {
        show_card0: bool,
    }

    let view = |s: &State, _: &mut Cx<State>| {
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
        let mut root = col().w_full().h_full().gap(6.0).padding(8.0).child(spinner);
        if s.show_card0 {
            root = root.child(card(0));
        }
        root.child(card(1)).child(card(2))
    };

    let dt = 1.0 / 60.0;
    let init = || State { show_card0: true };
    let mut strict = Runtime::new(init(), view, (320.0, 200.0), Env::new(true, 1.0));
    #[cfg(debug_assertions)]
    strict.set_paint_keep_strict(true);
    let mut copy = Runtime::new(init(), view, (320.0, 200.0), Env::new(true, 1.0));
    let mut fresh = Runtime::new(init(), view, (320.0, 200.0), Env::new(true, 1.0));

    for r in [&mut strict, &mut copy, &mut fresh] {
        r.frame(0.0);
        r.frame(dt);
    }
    copy.core_mut().paint.keep.or_insert().force_copy = true;

    // 1. Idle frame: all three link-bearing cards pass static_ok and keep cleanly.
    assert_copy_matches_fresh(&mut strict, &mut copy, &mut fresh, dt, "idle");
    let idx_of = |rt: &Runtime<State>, k: &str| {
        rt.core().tree.find_slot(|n| n.key.as_deref() == Some(k)).unwrap()
    };
    for k in ["card-0", "link-text-0", "card-1", "link-text-1", "card-2", "link-text-2"] {
        let i = idx_of(&copy, k);
        assert!(copy.core().paint.keep.or_init().scan_flag(i, SCAN_FITS), "{k} must pass static_ok");
        assert!(copy.core().paint.keep.or_init().scan_flag(i, SCAN_CLEAN), "{k} must be clean while idle");
    }
    let idle_kept = copy.core().paint.keep.or_init().last_kept;
    assert!(idle_kept >= 6, "expected all 3 link cards kept while idle, got {idle_kept}");
    let idle_instances = copy.core().instances.clone();
    let assert_matches_idle_except_spinner = |cur: &[Instance], label: &str| {
        assert_eq!(cur.len(), idle_instances.len(), "{label}: instance count mismatch");
        assert_eq!(
            bytemuck::cast_slice::<Instance, u8>(&cur[1..]),
            bytemuck::cast_slice::<Instance, u8>(&idle_instances[1..]),
            "{label}: non-spinner instances must restore idle paint",
        );
        let (c, idl) = (cur[0], idle_instances[0]);
        assert_eq!(c.kind(), Some(crate::render::Kind::Segment), "{label}: instances[0] must be rotated spinner");
        let seg_center = |r: [f32; 4]| [(r[0] + r[2]) * 0.5, (r[1] + r[3]) * 0.5];
        let seg_len = |r: [f32; 4]| (r[2] - r[0]).hypot(r[3] - r[1]);
        let seg_angle = |r: [f32; 4]| (r[3] - r[1]).atan2(r[2] - r[0]);
        let (cc, ic) = (seg_center(c.radii), seg_center(idl.radii));
        assert!(
            (cc[0] - ic[0]).abs() < 1e-4 && (cc[1] - ic[1]).abs() < 1e-4,
            "{label}: spinner center drifted: cur={cc:?} idle={ic:?}",
        );
        assert!(
            (seg_len(c.radii) - seg_len(idl.radii)).abs() < 1e-4,
            "{label}: spinner segment length drifted: cur={} idle={}",
            seg_len(c.radii),
            seg_len(idl.radii),
        );
        let expected_span = (c.radii[2] - c.radii[0]).abs() + (c.radii[3] - c.radii[1]).abs() + 2.0;
        let expected_rect = [cc[0] - expected_span * 0.5, cc[1] - expected_span * 0.5, expected_span, expected_span];
        for k in 0..4 {
            assert!(
                (c.rect[k] - expected_rect[k]).abs() < 1e-4,
                "{label}: spinner rotated bounds[{k}] mismatch: cur={:?} expected={expected_rect:?}",
                c.rect,
            );
        }
        let delta_angle = (seg_angle(c.radii) - seg_angle(idl.radii)).abs();
        assert!(
            c.radii.map(f32::to_bits) != idl.radii.map(f32::to_bits) && delta_angle > 1e-3,
            "{label}: spinner rotation angle must advance (delta={delta_angle})",
        );
        let mut cur_spin = c;
        let mut idle_spin = idl;
        cur_spin.rect = [0.0; 4];
        cur_spin.radii = [0.0; 4];
        idle_spin.rect = [0.0; 4];
        idle_spin.radii = [0.0; 4];
        assert_eq!(
            bytemuck::bytes_of(&cur_spin),
            bytemuck::bytes_of(&idle_spin),
            "{label}: non-geometry spinner fields must match idle",
        );
    };

    // 2. Hover link a-0: card-0 repaints with hover paint while card-1 & card-2 stay kept.
    let (lx0, ly0) = copy.core().find_link("a-0").expect("a-0 link rect");
    let (lx1, ly1) = copy.core().find_link("b-0").expect("b-0 link rect");
    for r in [&mut strict, &mut copy, &mut fresh] {
        r.pointer_move(lx0, ly0);
    }
    assert_copy_matches_fresh(&mut strict, &mut copy, &mut fresh, dt, "hover a-0");
    assert_ne!(
        bytemuck::cast_slice::<Instance, u8>(&copy.core().instances[1..]),
        bytemuck::cast_slice::<Instance, u8>(&idle_instances[1..]),
        "hover must change painted output",
    );
    assert!(copy.core().paint.keep.or_init().last_kept >= 4, "sibling link cards must stay kept while hovering a-0");

    // 3. Press link a-0, release, move hover to link b-0 on the same text node.
    for r in [&mut strict, &mut copy, &mut fresh] {
        r.pointer_down(lx0, ly0);
    }
    assert_copy_matches_fresh(&mut strict, &mut copy, &mut fresh, dt, "press a-0");
    assert!(copy.core().paint.keep.or_init().last_kept >= 4, "sibling link cards must stay kept while pressing a-0");

    for r in [&mut strict, &mut copy, &mut fresh] {
        r.pointer_up(lx0, ly0);
        r.pointer_move(lx1, ly1);
    }
    assert_copy_matches_fresh(&mut strict, &mut copy, &mut fresh, dt, "hover b-0");

    // 4. Pointer leaves window (`pointer.pos = None`): restores idle paint, then keeps again.
    for r in [&mut strict, &mut copy, &mut fresh] {
        r.pointer_leave();
    }
    assert_copy_matches_fresh(&mut strict, &mut copy, &mut fresh, dt, "pointer_leave");
    assert_matches_idle_except_spinner(&copy.core().instances, "pointer_leave");
    assert_copy_matches_fresh(&mut strict, &mut copy, &mut fresh, dt, "idle after pointer_leave");
    assert_eq!(copy.core().paint.keep.or_init().last_kept, idle_kept, "card-0 must keep again after pointer_leave");

    // 5. Keyboard focus via Tab, advance to next link, then blur: restores idle paint and keeps.
    let tab = || KeyEvent { key: Key::Tab, mods: Mods::default() };
    for r in [&mut strict, &mut copy, &mut fresh] {
        r.key(tab());
    }
    assert_copy_matches_fresh(&mut strict, &mut copy, &mut fresh, dt, "kbd focus link 0");
    assert!(copy.core().paint.keep.or_init().last_kept >= 4, "unfocused link cards must keep during link focus");
    for r in [&mut strict, &mut copy, &mut fresh] {
        r.key(tab());
    }
    assert_copy_matches_fresh(&mut strict, &mut copy, &mut fresh, dt, "kbd focus link 1");
    for r in [&mut strict, &mut copy, &mut fresh] {
        r.update(|_, tx| tx.blur());
    }
    assert_copy_matches_fresh(&mut strict, &mut copy, &mut fresh, dt, "kbd blur");
    assert_matches_idle_except_spinner(&copy.core().instances, "blur");
    assert_copy_matches_fresh(&mut strict, &mut copy, &mut fresh, dt, "idle after blur");
    assert_eq!(copy.core().paint.keep.or_init().last_kept, idle_kept, "all link cards must keep after blur");

    // 6. Focus link on card-0 while hovering card-1, then unmount card-0 while card-1 stays hovered.
    let (c1x, c1y) = copy.core().find_link("a-1").expect("a-1 link rect");
    for r in [&mut strict, &mut copy, &mut fresh] {
        r.key(tab());
        r.pointer_move(c1x, c1y);
    }
    assert_copy_matches_fresh(&mut strict, &mut copy, &mut fresh, dt, "focus card-0 + hover card-1");
    for r in [&mut strict, &mut copy, &mut fresh] {
        r.update(|s, _| s.show_card0 = false);
    }
    assert_copy_matches_fresh(&mut strict, &mut copy, &mut fresh, dt, "unmount focused card-0 while card-1 hovered");
    assert_copy_matches_fresh(&mut strict, &mut copy, &mut fresh, dt, "steady after unmount card-0");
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
    copy.core_mut().paint.keep.or_insert().force_copy = true;

    assert!(copy.core().tree.has_raise);
    assert_copy_matches_fresh(&mut strict, &mut copy, &mut fresh, dt, "raise plain");
    assert!(copy.core().paint.keep.or_init().last_kept >= 5, "non-raised siblings must keep when .raise() is mounted, got {}", copy.core().paint.keep.or_init().last_kept);

    for r in [&mut strict, &mut copy, &mut fresh] {
        r.update(|s, _| s.layer_on_last = true);
    }
    let panel_c_id = copy.core().tree.iter_nodes().find(|n| n.key.as_deref() == Some("panel-c")).unwrap().id;
    assert_copy_matches_fresh(&mut strict, &mut copy, &mut fresh, dt, "raise layer on last frame 1");
    assert!(copy.core().scene.store().is_animating(panel_c_id, rune_motion::prop::OPACITY), "panel-c opacity should animate");
    assert_copy_matches_fresh(&mut strict, &mut copy, &mut fresh, dt, "raise layer on last frame 2");
    assert!(copy.core().paint.keep.or_init().last_kept >= 3, "siblings keep while rightmost Pass-0 layer animates opacity");
    for _ in 0..120 {
        if !copy.core().scene.store().is_animating(panel_c_id, rune_motion::prop::OPACITY) { break; }
        assert_copy_matches_fresh(&mut strict, &mut copy, &mut fresh, dt, "raise layer on last animating");
    }
    assert!(!copy.core().scene.store().is_animating(panel_c_id, rune_motion::prop::OPACITY), "panel-c opacity must settle");
    assert_copy_matches_fresh(&mut strict, &mut copy, &mut fresh, dt, "raise layer on last settled");
    assert_copy_matches_fresh(&mut strict, &mut copy, &mut fresh, dt, "raise layer on last steady");
    assert!(copy.core().paint.keep.or_init().last_kept >= 5, "rightmost Pass-0 layer subtree itself should also keep cleanly");

    for r in [&mut strict, &mut copy, &mut fresh] {
        r.update(|s, _| s.show_extra_child = false);
    }
    assert_copy_matches_fresh(&mut strict, &mut copy, &mut fresh, dt, "raise layer last child unmounted");
    assert!(!copy.core().scene.exiting().is_empty(), "label-c2 should animate its exit");
    assert!(copy.core().paint.keep.or_init().last_kept >= 3, "siblings keep while rightmost Pass-0 child exits");
    for _ in 0..120 {
        if copy.core().scene.exiting().is_empty() { break; }
        assert_copy_matches_fresh(&mut strict, &mut copy, &mut fresh, dt, "raise layer last child exiting");
    }
    assert!(copy.core().scene.exiting().is_empty(), "label-c2 exit must complete");
    assert_copy_matches_fresh(&mut strict, &mut copy, &mut fresh, dt, "raise layer last child settled");
    assert_copy_matches_fresh(&mut strict, &mut copy, &mut fresh, dt, "raise layer last child steady");
    assert!(copy.core().paint.keep.or_init().last_kept >= 5, "siblings stay kept after rightmost spine shrinks");
}

#[test]
fn folded_layer_before_raised_overlay_backpatches_and_never_copies_raised_or_panics() {
    #[derive(Clone, Copy)]
    struct State {
        /// 0 = non-ancestor opacity container [rect, empty] + raised rect;
        /// 1 = ancestor opacity container [rect, empty, raised rect];
        /// 2 = empty opacity container [empty] + 0-instance raised overlay.
        mode: u8,
        tick: u32,
    }

    let view = |s: &State, _: &mut Cx<State>| {
        let spinner = el().key("spin").size(16.0, 16.0).fill(Color::WHITE).looping(LoopSpec::rotation(1.0));
        let clean = col()
            .key("clean-sib")
            .size(80.0, 32.0)
            .fill(rgb(0.15, 0.2, 0.3))
            .child(text("Keep me").key("clean-label").color(Color::WHITE));
        let child_a = el().key("fold-rect").size(40.0, 20.0).fill(rgb(0.2, 0.7, 0.4));
        let child_b = el().key("fold-empty").size(10.0, 10.0);
        let toast_rect = el()
            .key("toast-rect")
            .absolute(100.0, 20.0)
            .size(50.0, 24.0)
            .fill(rgb(0.95, 0.2, 0.2))
            .raise();
        let toast_empty = el().key("toast-empty").absolute(100.0, 20.0).size(50.0, 24.0).raise();

        let mut root = col().w_full().h_full().gap(4.0).padding(8.0).child(spinner).child(clean);
        match s.mode {
            0 => {
                // Non-ancestor Pass-0 opacity container whose 1-primitive layer folds on Pass-0 -> Pass-1.
                // Toggle label on `L` so `L` repaints while `fold-rect` stays clean (would copy stale if not unmarked).
                let mut layer = col()
                    .key("fold-host")
                    .size(60.0, 40.0)
                    .opacity(0.6)
                    .child(child_a)
                    .child(child_b);
                if s.tick % 2 == 1 {
                    layer = layer.label("odd");
                }
                root = root.child(layer).child(toast_rect);
            }
            1 => {
                // Ancestor Pass-0 opacity container holding [rect, empty, raised rect].
                let layer = col()
                    .key("fold-ancestor")
                    .size(60.0, 40.0)
                    .opacity(0.6)
                    .child(child_a)
                    .child(child_b)
                    .child(toast_rect);
                root = root.child(layer);
            }
            _ => {
                // 0-primitive opacity container followed by a 0-instance raised node (guards against OOB).
                let mut layer = col().key("empty-layer").size(60.0, 40.0).opacity(0.6).child(child_b);
                if s.tick % 2 == 1 {
                    layer = layer.label("odd");
                }
                root = root.child(layer).child(toast_empty);
            }
        }
        root
    };

    let dt = 1.0 / 60.0;
    for mode in [0u8, 1, 2] {
        let init = || State { mode, tick: 0 };
        let mut strict = Runtime::new(init(), view, (240.0, 140.0), Env::new(true, 1.0));
        #[cfg(debug_assertions)]
        strict.set_paint_keep_strict(true);
        let mut copy = Runtime::new(init(), view, (240.0, 140.0), Env::new(true, 1.0));
        let mut fresh = Runtime::new(init(), view, (240.0, 140.0), Env::new(true, 1.0));

        for r in [&mut strict, &mut copy, &mut fresh] {
            r.frame(0.0);
            r.frame(dt);
        }
        copy.core_mut().paint.keep.or_insert().force_copy = true;

        for step in 1..=4u32 {
            for r in [&mut strict, &mut copy, &mut fresh] {
                r.update(|s, _| s.tick = step);
            }
            assert_copy_matches_fresh(&mut strict, &mut copy, &mut fresh, dt, &format!("mode={mode} step={step}"));
            assert!(copy.core().paint.keep.or_init().last_kept >= 2, "mode={mode} step={step}: clean-sib must keep");
        }
    }
}

#[test]
fn lifted_anchor_preserves_paint_keep_for_non_lifted_siblings() {
    let view = |_: &(), _: &mut Cx<()>| {
        let spinner = el().key("spin").size(16.0, 16.0).fill(Color::WHITE).looping(LoopSpec::rotation(1.0));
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
    copy.core_mut().paint.keep.or_insert().force_copy = true;

    assert!(copy.core().paint.has_lifted_anchors(), "popover must be lifted after its anchor");
    assert_copy_matches_fresh(&mut strict, &mut copy, &mut fresh, dt, "lifted anchor");
    assert!(copy.core().paint.keep.or_init().last_kept >= 4, "clean-card and anchor-target must keep when a lifted anchor is mounted, got {}", copy.core().paint.keep.or_init().last_kept);
}

#[test]
fn edge_scroll_same_frame_repaint_preserves_paint_keep() {
    let view = |_: &(), _: &mut Cx<()>| {
        let style = TextStyle::new(14.0, 400.0);
        let list = col().key("list").w_full().selection_group(true).children(
            (0..30).map(|i| {
                text(format!("selectable row {i:02}"))
                    .key(format!("r{i}"))
                    .font(style)
                    .w_full()
                    .h(28.0)
                    .color(Color::WHITE)
                    .selectable(true)
            }),
        );
        let scroller = col().key("scroll").size(200.0, 120.0).scroll(ScrollSpec::default()).child(list);
        let sidebar = col()
            .key("sidebar")
            .size(120.0, 120.0)
            .fill(rgb(0.12, 0.14, 0.18))
            .child(text("Static A").key("s-a").color(Color::WHITE))
            .child(text("Static B").key("s-b").color(Color::WHITE))
            .child(text("Static C").key("s-c").color(Color::WHITE));
        row().w_full().h_full().child(scroller).child(sidebar)
    };

    let dt = 1.0 / 60.0;
    let mut strict = Runtime::new((), view, (320.0, 120.0), Env::new(true, 1.0));
    #[cfg(debug_assertions)]
    strict.set_paint_keep_strict(true);
    let mut copy = Runtime::new((), view, (320.0, 120.0), Env::new(true, 1.0));
    let mut fresh = Runtime::new((), view, (320.0, 120.0), Env::new(true, 1.0));

    for r in [&mut strict, &mut copy, &mut fresh] {
        r.frame(0.0);
        r.frame(dt);
    }
    copy.core_mut().paint.keep.or_insert().force_copy = true;

    // Start dragging selection on row 0 and hold pointer below the bottom edge to drive edge_scroll.
    for r in [&mut strict, &mut copy, &mut fresh] {
        r.pointer_down(24.0, 14.0);
        r.pointer_move(24.0, 130.0);
    }

    let mut saw_edge_repaint_kept = false;
    for step in 0..16 {
        let frame_before = copy.core().paint.keep.or_init().frame;
        assert_copy_matches_fresh(&mut strict, &mut copy, &mut fresh, dt, &format!("edge_scroll step={step}"));
        let frame_delta = copy.core().paint.keep.or_init().frame - frame_before;
        if frame_delta >= 2 && copy.core().paint.keep.or_init().last_kept >= 4 {
            saw_edge_repaint_kept = true;
        }
    }
    let scrolled = copy.core().scroll.scrolls.values().next().unwrap().offset;
    assert!(scrolled > 0.0, "holding drag below bottom edge must scroll (got {scrolled})");
    assert!(saw_edge_repaint_kept, "expected PaintKeep reuse across same-frame edge.repaint builds");
}
#[test]
fn opening_and_closing_raised_popover_keeps_background_and_matches_fresh() {
    struct State {
        open: bool,
    }

    fn make_bg(prefix: &'static str) -> El {
        col().key(prefix).w(180.0).children((0..4).map(move |i| {
            row()
                .key(format!("{prefix}-row-{i}"))
                .size(180.0, 18.0)
                .fill(rgb(0.12, 0.14, 0.18))
                .child(text(format!("{prefix} {i}")).key(format!("{prefix}-lbl-{i}")).color(Color::WHITE))
                .child(el().key(format!("{prefix}-dot-{i}")).size(8.0, 8.0).fill(Color::WHITE))
        }))
    }

    let view = |s: &State, _: &mut Cx<State>| {
        let mut host = col()
            .key("host")
            .size(180.0, 24.0)
            .child(el().key("trigger").size(48.0, 20.0).fill(rgb(0.2, 0.3, 0.5)));
        if s.open {
            host = host.child(
                col()
                    .key("popover")
                    .absolute(10.0, 24.0)
                    .size(120.0, 72.0)
                    .fill(rgb(0.2, 0.22, 0.26))
                    .transition(crate::Transition::none())
                    .raise()
                    .children((0..4).map(|i| {
                        row()
                            .key(format!("pop-item-{i}"))
                            .size(120.0, 18.0)
                            .fill(rgb(0.24, 0.26, 0.3))
                            .child(text(format!("Item {i}")).key(format!("pop-lbl-{i}")).color(Color::WHITE))
                    })),
            );
        }
        col()
            .key("root")
            .w_full()
            .h_full()
            .child(crate::memo("bg-before", 0u32, || make_bg("bg-before")))
            .child(host)
            .child(crate::memo("bg-after", 0u32, || make_bg("bg-after")))
    };

    let dt = 1.0 / 60.0;
    let init = || State { open: false };
    let mut strict = Runtime::new(init(), view, (240.0, 220.0), Env::new(true, 1.0));
    #[cfg(debug_assertions)]
    strict.set_paint_keep_strict(true);
    let mut copy = Runtime::new(init(), view, (240.0, 220.0), Env::new(true, 1.0));
    let mut fresh = Runtime::new(init(), view, (240.0, 220.0), Env::new(true, 1.0));
    let idx_of = |rt: &Runtime<State>, k: &str| {
        rt.core().tree.find_slot(|n| n.key.as_deref() == Some(k)).unwrap()
    };

    for r in [&mut strict, &mut copy, &mut fresh] {
        r.frame(0.0);
        r.frame(dt);
    }
    copy.core_mut().paint.keep.or_insert().force_copy = true;
    assert!(copy.core().paint.layer_paint_order().is_empty(), "closed popover must use tree order");

    for (open, label) in [(true, "popover-open"), (false, "popover-close")] {
        for r in [&mut strict, &mut copy, &mut fresh] {
            r.update(|s, tx| {
                s.open = open;
                tx.instant();
            });
        }
        assert_copy_matches_fresh(&mut strict, &mut copy, &mut fresh, dt, label);
        assert_eq!(copy.core().paint.drawn, fresh.core().paint.drawn, "{label}: drawn differ");
        assert_eq!(copy.core().paint.seen, fresh.core().paint.seen, "{label}: seen differ");
        assert_eq!(
            !copy.core().paint.layer_paint_order().is_empty(),
            open,
            "{label}: unexpected layer_paint_order state",
        );
        let k = copy.core().paint.keep.or_init();
        assert!(k.on, "{label}: PaintKeep must stay on across tree_order flip");
        assert!(k.scan_flag(idx_of(&copy, "bg-before"), SCAN_CLEAN), "{label}: bg-before must stay clean");
        assert!(k.scan_flag(idx_of(&copy, "bg-after"), SCAN_CLEAN), "{label}: bg-after must stay clean");
        assert!(k.last_kept >= 26, "{label}: expected both 13-node backgrounds kept, got {}", k.last_kept);
    }
}

#[test]
fn mounting_and_unmounting_sticky_keeps_unbounded_background_and_reorders_modal() {
    struct State {
        sticky: bool,
    }

    let view = |s: &State, _: &mut Cx<State>| {
        let bg_static = crate::memo("bg-static", 0u32, || {
            col().key("bg-static").w(160.0).children((0..4).map(|i| {
                row()
                    .key(format!("bg-s-{i}"))
                    .size(160.0, 12.0)
                    .fill(rgb(0.12, 0.14, 0.18))
                    .child(el().key(format!("bg-d-{i}")).size(8.0, 8.0).fill(Color::WHITE))
            }))
        });
        let mut scroller = col()
            .key("scroll-pane")
            .size(160.0, 80.0)
            .scroll(ScrollSpec { stick_bottom: false });
        if s.sticky {
            scroller = scroller.child(
                el().key("hdr")
                    .w_full()
                    .h(20.0)
                    .fill(rgb(0.3, 0.4, 0.6))
                    .transition(crate::Transition::none())
                    .sticky_top(0.0),
            );
        }
        scroller = scroller.child(crate::memo("scroll-rows", 0u32, || {
            col().key("scroll-rows").w_full().children((0..6).map(|i| {
                row()
                    .key(format!("sr-{i}"))
                    .size(160.0, 20.0)
                    .fill(rgb(0.16, 0.18, 0.22))
                    .child(el().key(format!("sr-c-{i}")).size(10.0, 10.0).fill(Color::WHITE))
            }))
        }));
        // Modal sits before `plain-sib` in storage order inside a separate parent without a sticky
        // sibling, so its paint order stays unchanged across `has_sticky` flips while `PaintKeep`
        // matches a fresh paint.
        let modal_host = crate::memo("modal-host", 0u32, || {
            col()
                .key("modal-host")
                .size(120.0, 48.0)
                .child(
                    el().key("modal-box")
                        .size(80.0, 40.0)
                        .fill(rgb(0.9, 0.2, 0.2))
                        .focusable(false)
                        .modal(true, |_: &mut State| {}),
                )
                .child(el().key("plain-sib").absolute(0.0, 0.0).size(80.0, 40.0).fill(rgb(0.2, 0.2, 0.9)))
        });
        col().key("root").w_full().h_full().child(bg_static).child(scroller).child(modal_host)
    };

    let dt = 1.0 / 60.0;
    let init = || State { sticky: false };
    let mut strict = Runtime::new(init(), view, (200.0, 200.0), Env::new(true, 1.0));
    #[cfg(debug_assertions)]
    strict.set_paint_keep_strict(true);
    let mut copy = Runtime::new(init(), view, (200.0, 200.0), Env::new(true, 1.0));
    let mut fresh = Runtime::new(init(), view, (200.0, 200.0), Env::new(true, 1.0));
    let idx_of = |rt: &Runtime<State>, k: &str| {
        rt.core().tree.find_slot(|n| n.key.as_deref() == Some(k)).unwrap()
    };

    for r in [&mut strict, &mut copy, &mut fresh] {
        r.frame(0.0);
        r.frame(dt);
    }
    copy.core_mut().paint.keep.or_insert().force_copy = true;
    assert!(!copy.core().tree.has_sticky);

    for (sticky, scroll_y, label) in [
        (true, None, "sticky-mount"),
        (true, Some(30.0), "sticky-scroll"),
        (false, None, "sticky-unmount"),
    ] {
        for r in [&mut strict, &mut copy, &mut fresh] {
            r.update(|s, tx| {
                s.sticky = sticky;
                if let Some(y) = scroll_y {
                    tx.scroll_to_instant("scroll-pane", 0.0, y);
                }
                tx.instant();
            });
        }
        assert_copy_matches_fresh(&mut strict, &mut copy, &mut fresh, dt, label);
        assert_eq!(copy.core().hit.wheel_hits, fresh.core().hit.wheel_hits, "{label}: wheel_hits differ");
        assert_eq!(copy.core().paint.drawn, fresh.core().paint.drawn, "{label}: drawn differ");
        assert_eq!(copy.core().paint.seen, fresh.core().paint.seen, "{label}: seen differ");
        assert_eq!(copy.core().tree.has_sticky, sticky, "{label}: unexpected has_sticky");
        let k = copy.core().paint.keep.or_init();
        assert!(k.on, "{label}: PaintKeep must stay on across has_sticky transition");
        assert!(k.scan_flag(idx_of(&copy, "bg-static"), SCAN_CLEAN), "{label}: bg-static must stay clean");
        assert!(k.last_kept >= 9, "{label}: expected 9-node bg-static kept, got {}", k.last_kept);
    }

    for r in [&mut strict, &mut copy, &mut fresh] {
        r.core_mut().clear_idle_stamp_for_test();
    }
    assert_copy_matches_fresh(&mut strict, &mut copy, &mut fresh, dt, "sticky-unmount-steady");
}

#[test]
fn sparse_slot_churn_with_raised_overlay_and_folded_layer_matches_fresh() {
    struct State {
        extra_a: bool,
        extra_b: bool,
        epoch: u32,
        show_overlay: bool,
        show_popover: bool,
        fold_opacity: bool,
    }

    let view = |s: &State, _: &mut Cx<State>| {
        let mut root = col().key("root").w_full().h_full().gap(2.0).padding(4.0);
        if s.show_popover {
            root = root.child(
                el().key(format!("pop-{}", s.epoch))
                    .size(72.0, 20.0)
                    .fill(rgb(0.2, 0.5, 0.9))
                    .anchored("anchor-btn", Side::Bottom, Align::Start, 2.0)
                    .child(el().key("pop-dot").size(6.0, 6.0).fill(Color::WHITE)),
            );
        }
        let mut folded = col()
            .key("folded-wrap")
            .size(120.0, 24.0)
            .child(el().key("folded-leaf").size(80.0, 16.0).fill(rgb(0.7, 0.3, 0.2)));
        if s.show_overlay {
            folded = folded.child(
                el().key(format!("ov-{}", s.epoch))
                    .absolute(40.0, 12.0)
                    .size(64.0, 24.0)
                    .fill(rgb(0.15, 0.7, 0.4))
                    .raise()
                    .child(el().key("ov-inner").size(10.0, 10.0).fill(Color::WHITE)),
            );
        }
        if s.fold_opacity {
            folded = folded.opacity(0.6);
        }
        root = root.child(folded);
        if s.extra_a {
            root = root.children((0..24).map(|i| {
                el().key(format!("acc-a-{}-{i}", s.epoch)).size(100.0, 8.0).fill(rgb(0.2, 0.2, 0.24))
            }));
        }
        root = root.children((0..32).map(|i| {
            el().key(format!("base-{i}")).size(100.0, 8.0).fill(rgb(0.14, 0.16, 0.2))
        }));
        if s.extra_b {
            root = root.children((0..16).map(|i| {
                el().key(format!("acc-b-{}-{i}", s.epoch)).size(100.0, 8.0).fill(rgb(0.24, 0.2, 0.2))
            }));
        }
        root.child(el().key("anchor-btn").size(60.0, 20.0).fill(rgb(0.3, 0.3, 0.35)))
    };

    let dt = 1.0 / 60.0;
    let init = || State {
        extra_a: true, extra_b: true, epoch: 0, show_overlay: true, show_popover: true, fold_opacity: true,
    };
    let mut strict = Runtime::new(init(), view, (240.0, 600.0), Env::new(true, 1.0));
    #[cfg(debug_assertions)]
    strict.set_paint_keep_strict(true);
    let mut copy = Runtime::new(init(), view, (240.0, 600.0), Env::new(true, 1.0));
    let mut fresh = Runtime::new(init(), view, (240.0, 600.0), Env::new(true, 1.0));

    for r in [&mut strict, &mut copy, &mut fresh] {
        r.frame(0.0);
        r.frame(dt);
    }
    copy.core_mut().paint.keep.or_insert().force_copy = true;

    let steps = [
        (false, true, 0, true, true, true, "drop-a"),
        (true, false, 1, false, true, true, "recycle-a-drop-b"),
        (false, false, 1, true, false, true, "sparse-overlay"),
        (true, true, 2, true, true, false, "refill-no-opacity"),
        (false, true, 2, true, true, true, "sparse-folded-both"),
    ];
    let (mut saw_sparse, mut saw_tree_order) = (false, false);
    for (extra_a, extra_b, epoch, show_overlay, show_popover, fold_opacity, label) in steps {
        for r in [&mut strict, &mut copy, &mut fresh] {
            r.update(|s, tx| {
                *s = State { extra_a, extra_b, epoch, show_overlay, show_popover, fold_opacity };
                tx.instant();
            });
        }
        assert_copy_matches_fresh(&mut strict, &mut copy, &mut fresh, dt, label);
        let core = copy.core();
        assert_eq!(core.paint.keep.or_init().recs_len(), core.tree.slot_cap(), "{label}: recs_len vs slot_cap");
        saw_sparse |= core.tree.live_len() < core.tree.slot_cap();
        saw_tree_order |= core.paint.needs_tree_order();
    }
    assert!(saw_sparse, "expected at least one sparse live_len < slot_cap frame");
    assert!(saw_tree_order, "expected layer_paint_order to engage for raised/anchored nodes");
}

#[test]
fn stale_oob_layer_paint_order_recovers_in_keep_begin_without_panicking() {
    let dt = 1.0 / 60.0;

    // Case A: stale out-of-bounds slots with active raised/anchored nodes rebuild to a valid non-empty order.
    let lifted_view = |_: &(), _: &mut Cx<()>| {
        col()
            .key("root")
            .w_full()
            .h_full()
            .gap(4.0)
            .child(
                el().key("pop")
                    .size(60.0, 20.0)
                    .fill(rgb(0.2, 0.5, 0.9))
                    .anchored("btn", Side::Bottom, Align::Start, 2.0),
            )
            .child(
                col().key("wrap").size(100.0, 24.0).opacity(0.6).child(
                    el().key("leaf").size(80.0, 16.0).fill(rgb(0.7, 0.3, 0.2)),
                ).child(
                    el().key("ov").absolute(10.0, 10.0).size(40.0, 20.0).fill(rgb(0.1, 0.7, 0.3)).raise(),
                ),
            )
            .child(el().key("btn").size(60.0, 20.0).fill(rgb(0.3, 0.3, 0.35)))
    };
    let mut rt = Runtime::new((), lifted_view, (200.0, 200.0), Env::new(true, 1.0));
    let mut fresh = Runtime::new((), lifted_view, (200.0, 200.0), Env::new(true, 1.0));
    for r in [&mut rt, &mut fresh] { r.frame(0.0); r.frame(dt); }
    let live = rt.core().tree.live_len();
    assert!(rt.core().tree.slot_cap() < 268 && rt.core().paint.needs_tree_order());
    let before = rt.core().paint.keep.or_init().keep_begin_count;
    rt.core_mut().paint.layer_paint_order = vec![268; live];
    rt.core_mut().paint.keep.or_insert().invalidate();
    rt.core_mut().clear_idle_stamp_for_test();
    rt.frame(dt);
    fresh.core_mut().paint.keep.or_insert().off_once = true;
    fresh.core_mut().clear_idle_stamp_for_test();
    fresh.frame(dt);
    assert!(rt.core().paint.keep.or_init().keep_begin_count > before);
    assert!(rt.core().paint.needs_tree_order());
    assert!(rt.core().paint.layer_paint_order.iter().all(|&s| (s as usize) < rt.core().tree.slot_cap()));
    assert_eq!(
        bytemuck::cast_slice::<Instance, u8>(&rt.core().instances),
        bytemuck::cast_slice::<Instance, u8>(&fresh.core().instances),
    );
    assert_eq!(rt.core().hit.hits, fresh.core().hit.hits);

    // Case B: stale out-of-bounds slots on a plain tree rebuild to an empty order (tree_order flips true -> false)
    // and still paint all nodes rather than producing a blank frame.
    let plain_view = |_: &(), _: &mut Cx<()>| {
        col()
            .key("root")
            .w_full()
            .h_full()
            .child(el().key("a").size(80.0, 24.0).fill(rgb(0.4, 0.2, 0.6)))
            .child(el().key("b").size(80.0, 24.0).fill(rgb(0.2, 0.6, 0.4)))
    };
    let mut rt_p = Runtime::new((), plain_view, (200.0, 200.0), Env::new(true, 1.0));
    let mut fresh_p = Runtime::new((), plain_view, (200.0, 200.0), Env::new(true, 1.0));
    for r in [&mut rt_p, &mut fresh_p] { r.frame(0.0); r.frame(dt); }
    assert!(!rt_p.core().paint.needs_tree_order());
    let live_p = rt_p.core().tree.live_len();
    let before_p = rt_p.core().paint.keep.or_init().keep_begin_count;
    rt_p.core_mut().paint.layer_paint_order = vec![268; live_p];
    rt_p.core_mut().clear_idle_stamp_for_test();
    rt_p.frame(dt);
    fresh_p.core_mut().paint.keep.or_insert().off_once = true;
    fresh_p.core_mut().clear_idle_stamp_for_test();
    fresh_p.frame(dt);
    assert!(rt_p.core().paint.keep.or_init().keep_begin_count > before_p);
    assert!(!rt_p.core().paint.needs_tree_order());
    assert!(rt_p.core().paint.fast.get().is_some_and(|f| !f.last_build_tree_order));
    assert!(!rt_p.core().instances.is_empty(), "cleared stale order must fall back to tree walk");
    assert_eq!(
        bytemuck::cast_slice::<Instance, u8>(&rt_p.core().instances),
        bytemuck::cast_slice::<Instance, u8>(&fresh_p.core().instances),
    );
}
