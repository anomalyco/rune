use std::cell::Cell;

use rune::{Color, Cursor, Cx, El, Env, Key, KeyEvent, Mods, Runtime, WheelEvent, el, row};

use super::{CLOSE_KEY, ImagePane, ImageZoom, Preview};
use crate::Kit;

fn find_el<S: 'static>(rt: &Runtime<S>, key: &str) -> Option<rune::ElementInfo> {
    rt.elements().into_iter().find(|e| !e.exiting && e.key.as_deref() == Some(key))
}

fn rect_of<S: 'static>(rt: &Runtime<S>, key: &str) -> [f32; 4] {
    find_el(rt, key).unwrap_or_else(|| panic!("missing element {key}")).rect
}

fn focused_key<S: 'static>(rt: &Runtime<S>) -> Option<String> {
    rt.elements().into_iter().find(|e| !e.exiting && e.focused).and_then(|e| e.key)
}

fn approx4(a: [f32; 4], b: [f32; 4]) -> bool {
    (0..4).all(|i| (a[i] - b[i]).abs() < 0.75)
}

fn find_a11y<'a>(node: &'a rune::rune_json::Value, key: &str) -> Option<&'a rune::rune_json::Value> {
    if node.get("key").and_then(|k| k.as_str()) == Some(key) {
        return Some(node);
    }
    node.get("children")
        .and_then(|c| c.as_array())
        .and_then(|cs| cs.iter().find_map(|child| find_a11y(child, key)))
}

#[test]
fn image_pane_build_asymmetric_inset_pans_edge_to_edge_and_omits_modal_chrome() {
    struct App {
        zoom: ImageZoom,
        pan_cursors: bool,
    }

    fn view(s: &App, _: &mut Cx<App>) -> El {
        let k = Kit::neutral(true);
        el().size(600.0, 480.0).child(
            Preview::pane(|a: &mut App| &mut a.zoom, [1600.0, 1200.0], el().key("pane-pic").fill(Color::WHITE))
                .key("detail-pane")
                .inset([12.0, 12.0, 72.0, 12.0])
                .radius(6.0)
                .backdrop_fill(k.c.layer_01)
                .pan_cursors(s.pan_cursors)
                .label("Asset preview")
                .build(&s.zoom, &k, [600.0, 480.0], true),
        )
    }

    let mut rt = Runtime::new(
        App { zoom: ImageZoom::new(), pan_cursors: true },
        view,
        (600.0, 480.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);

    // No modal preview chrome or close button.
    assert!(find_el(&rt, "image-preview-controls").is_none());
    assert!(find_el(&rt, CLOSE_KEY).is_none());

    // Accessibility role is "group" (never "dialog") with the requested label.
    let tree = rt.accessibility_json();
    let pane_a11y = find_a11y(&tree, "detail-pane").expect("detail-pane a11y node");
    assert_eq!(pane_a11y["role"], "group");
    assert_eq!(pane_a11y["name"], "Asset preview");

    // Fitted rect sits inside [top=12, right=12, bottom=72, left=12] -> avail 576x396 -> 528x396.
    let pic = rect_of(&rt, "pane-pic");
    assert!(approx4(pic, [36.0, 12.0, 528.0, 396.0]), "fitted pic rect: {pic:?}");

    // Clicking outside the image focuses the pane without closing or changing zoom.
    rt.pointer_move(10.0, 460.0);
    rt.pointer_down(10.0, 460.0);
    rt.frame(0.02);
    rt.pointer_up(10.0, 460.0);
    rt.frame(1.0);
    assert_eq!(focused_key(&rt).as_deref(), Some("detail-pane"));
    assert!(!rt.state.zoom.zoomed());

    // Double-click zooms in (to 100%) and shows Grab cursor when pan_cursors is true.
    rt.pointer_move(300.0, 210.0);
    rt.pointer_down(300.0, 210.0);
    rt.frame(0.02);
    rt.pointer_up(300.0, 210.0);
    rt.frame(0.02);
    rt.pointer_down(300.0, 210.0);
    rt.frame(0.02);
    rt.pointer_up(300.0, 210.0);
    rt.frame(0.02);
    assert!(rt.state.zoom.zoomed());
    rt.pointer_move(300.0, 210.0);
    assert_eq!(rt.cursor(), Cursor::Grab);

    // Pointer drag pans while zoomed (showing Grabbing while held).
    rt.frame(1.0);
    let before_drag = rect_of(&rt, "pane-pic");
    rt.pointer_down(300.0, 210.0);
    rt.frame(0.02);
    rt.pointer_move(340.0, 190.0);
    rt.frame(0.02);
    assert_eq!(rt.cursor(), Cursor::Grabbing);
    rt.pointer_up(340.0, 190.0);
    rt.frame(0.02);
    let after_drag = rect_of(&rt, "pane-pic");
    assert!(
        (after_drag[0] - (before_drag[0] + 40.0)).abs() < 1.0
            && (after_drag[1] - (before_drag[1] - 20.0)).abs() < 1.0,
        "pointer drag must pan zoomed image: {before_drag:?} -> {after_drag:?}",
    );

    // Panning reaches edge-to-edge across the full 600x480 pane (reaching y = 0 and y+h = 480).
    rt.update(|s, tx| s.zoom.pan_by([10_000.0, 10_000.0], tx));
    rt.frame(0.02);
    let tl = rect_of(&rt, "pane-pic");
    assert!(tl[0].abs() < 0.75 && tl[1].abs() < 0.75, "zoomed top-left must reach (0,0): {tl:?}");

    rt.update(|s, tx| s.zoom.pan_by([-20_000.0, -20_000.0], tx));
    rt.frame(0.02);
    let br = rect_of(&rt, "pane-pic");
    assert!((br[0] + br[2] - 600.0).abs() < 0.75 && (br[1] + br[3] - 480.0).abs() < 0.75, "zoomed bottom-right must reach (600,480): {br:?}");

    // Disabling pan_cursors reverts cursor to Default while still zoomed.
    rt.update(|s, _| s.pan_cursors = false);
    rt.frame(1.0);
    rt.pointer_move(300.0, 210.0);
    assert_eq!(rt.cursor(), Cursor::Default);

    // Second double-click returns to fit inside the asymmetric inset.
    rt.pointer_down(300.0, 210.0);
    rt.frame(0.02);
    rt.pointer_up(300.0, 210.0);
    rt.frame(0.02);
    rt.pointer_down(300.0, 210.0);
    rt.frame(0.02);
    rt.pointer_up(300.0, 210.0);
    rt.frame(0.02);
    assert!(!rt.state.zoom.zoomed());
    assert!(approx4(rect_of(&rt, "pane-pic"), [36.0, 12.0, 528.0, 396.0]));
}

#[test]
fn image_pane_build_auto_measures_flex_pane_resizes_and_settles() {
    struct App {
        zoom: ImageZoom,
        sidebar_w: f32,
        builds: Cell<u32>,
    }

    fn view(s: &App, _: &mut Cx<App>) -> El {
        s.builds.set(s.builds.get() + 1);
        let k = Kit::neutral(true);
        let pane = ImagePane::new(
            |a: &mut App| &mut a.zoom,
            [1600.0, 1200.0],
            el().key("auto-pic").fill(Color::WHITE),
        )
        .padding(16.0)
        .build_auto(&s.zoom, &k, true);
        row()
            .w_full()
            .h_full()
            .child(el().key("sidebar").w(s.sidebar_w).h_full())
            .child(pane)
    }

    let mut rt = Runtime::new(
        App { zoom: ImageZoom::new(), sidebar_w: 200.0, builds: Cell::new(0) },
        view,
        (600.0, 300.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    rt.frame(1.0 / 60.0);

    assert_eq!(rt.state.zoom.measured_size(), Some([400.0, 300.0]));
    let pane_r = rect_of(&rt, "image-zoom-pane");
    assert!(approx4(pane_r, [200.0, 0.0, 400.0, 300.0]), "pane rect: {pane_r:?}");
    // 400x300 minus 16pt padding each side => 368x268; 4:3 fit => 357.33x268 centred inside pane.
    let pic_r = rect_of(&rt, "auto-pic");
    assert!(approx4(pic_r, [200.0 + (400.0 - 357.333) / 2.0, 16.0, 357.333, 268.0]), "auto pic: {pic_r:?}");

    // Settled frames perform zero extra builds.
    let settled = rt.state.builds.get();
    for _ in 0..3 {
        rt.frame(1.0 / 60.0);
    }
    assert_eq!(rt.state.builds.get(), settled, "ImagePane::build_auto must not loop");

    // Resizing sidebar re-measures once and settles cleanly.
    rt.update(|s, tx| {
        s.sidebar_w = 300.0;
        tx.instant();
    });
    rt.frame(1.0 / 60.0);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.zoom.measured_size(), Some([300.0, 300.0]));
    let resized = rect_of(&rt, "auto-pic");
    assert!(resized[2] < pic_r[2] - 50.0, "image must shrink on resize: {pic_r:?} -> {resized:?}");
    let settled2 = rt.state.builds.get();
    for _ in 0..3 {
        rt.frame(1.0 / 60.0);
    }
    assert_eq!(rt.state.builds.get(), settled2);

    // Wheel pan while zoomed skips view rebuilds via live_only.
    rt.update(|s, tx| s.zoom.zoom_at(2.0, [150.0, 150.0], tx));
    rt.frame(1.0 / 60.0);
    let before_pan_builds = rt.state.builds.get();
    rt.wheel_event(WheelEvent::new(20.0, -10.0).at(450.0, 150.0));
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.builds.get(), before_pan_builds);
}

#[test]
fn image_pane_escape_fits_first_then_bubbles_and_on_key_runs_first() {
    struct App {
        zoom: ImageZoom,
        parent_escapes: u32,
        custom_right: u32,
    }

    fn view(s: &App, _: &mut Cx<App>) -> El {
        let k = Kit::neutral(true);
        el().w_full()
            .h_full()
            .on_key(|a: &mut App, ev: &KeyEvent, _| {
                if ev.key == Key::Escape {
                    a.parent_escapes += 1;
                    return true;
                }
                false
            })
            .child(
                Preview::pane(|a: &mut App| &mut a.zoom, [1600.0, 1200.0], el().key("img"))
                    .key("embed-pane")
                    .on_key(|a: &mut App, ev: &KeyEvent, _| {
                        if ev.key == Key::Right {
                            a.custom_right += 1;
                            return true;
                        }
                        false
                    })
                    .build(&s.zoom, &k, [600.0, 400.0], true),
            )
    }

    let mut rt = Runtime::new(
        App { zoom: ImageZoom::new(), parent_escapes: 0, custom_right: 0 },
        view,
        (600.0, 400.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);

    // Click to focus the pane.
    rt.pointer_move(300.0, 200.0);
    rt.pointer_down(300.0, 200.0);
    rt.frame(0.05);
    rt.pointer_up(300.0, 200.0);
    rt.frame(0.1);
    assert_eq!(focused_key(&rt).as_deref(), Some("embed-pane"));

    // Custom on_key runs before pane_key.
    rt.key(KeyEvent { key: Key::Right, mods: Mods::default() });
    rt.frame(0.12);
    assert_eq!(rt.state.custom_right, 1);

    // At fit: Escape bubbles to enclosing container (dialog/popover).
    rt.key(KeyEvent { key: Key::Escape, mods: Mods::default() });
    rt.frame(0.15);
    assert_eq!(rt.state.parent_escapes, 1);

    // Zoom in via Cmd+=, then Escape fits back and is consumed (parent does NOT receive it).
    let cmd = Mods { cmd: true, ..Mods::default() };
    rt.key(KeyEvent { key: Key::Command('='), mods: cmd });
    rt.frame(0.2);
    assert!(rt.state.zoom.zoomed());

    rt.key(KeyEvent { key: Key::Escape, mods: Mods::default() });
    rt.frame(0.25);
    assert!(!rt.state.zoom.zoomed());
    assert_eq!(rt.state.parent_escapes, 1, "first Escape while zoomed must not bubble");

    // Second Escape when fitted bubbles again.
    rt.key(KeyEvent { key: Key::Escape, mods: Mods::default() });
    rt.frame(0.3);
    assert_eq!(rt.state.parent_escapes, 2, "Escape while fitted must bubble to enclosing container");
}

#[test]
fn image_pane_declines_plain_wheel_when_fitted_so_parent_scrolls() {
    struct App {
        zoom: ImageZoom,
        parent_dy: f32,
    }

    fn view(s: &App, _: &mut Cx<App>) -> El {
        let k = Kit::neutral(true);
        el().size(600.0, 400.0)
            .on_wheel(|a: &mut App, ev: WheelEvent, _| {
                a.parent_dy += ev.dy;
                true
            })
            .child(
                Preview::pane(|a: &mut App| &mut a.zoom, [1600.0, 1200.0], el().key("img"))
                    .build(&s.zoom, &k, [600.0, 400.0], true),
            )
    }

    let mut rt = Runtime::new(
        App { zoom: ImageZoom::new(), parent_dy: 0.0 },
        view,
        (600.0, 400.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    assert!(!rt.state.zoom.zoomed());

    // Plain mouse wheel and Ctrl+Option+wheel bubble to the enclosing scroll container when fitted.
    rt.wheel_event(WheelEvent::new(0.0, 40.0).at(300.0, 200.0));
    rt.frame(0.02);
    assert!((rt.state.parent_dy - 40.0).abs() < 1e-3, "plain wheel must bubble: {}", rt.state.parent_dy);

    let ctrl_alt = Mods { ctrl: true, alt: true, ..Mods::default() };
    rt.wheel_event(WheelEvent::new(0.0, 20.0).at(300.0, 200.0).mods(ctrl_alt));
    rt.frame(0.02);
    assert!((rt.state.parent_dy - 60.0).abs() < 1e-3);

    // Two-finger touch wheel stays claimed while fitted (matching Stage).
    rt.wheel_event(WheelEvent::new(0.0, 25.0).at(300.0, 200.0).touch(true));
    rt.frame(0.02);
    assert!((rt.state.parent_dy - 60.0).abs() < 1e-3);

    // Cmd+wheel zooms the pane and consumes the event without bubbling.
    let cmd = Mods { cmd: true, ..Mods::default() };
    rt.wheel_event(WheelEvent::new(0.0, 20.0).at(300.0, 200.0).mods(cmd));
    rt.frame(0.02);
    assert!(rt.state.zoom.zoomed());
    assert!((rt.state.parent_dy - 60.0).abs() < 1e-3);

    // While zoomed, plain wheel pans the pane and does not scroll the parent.
    let off_before = rt.state.zoom.offset();
    rt.wheel_event(WheelEvent::new(25.0, -15.0).at(300.0, 200.0));
    rt.frame(0.02);
    assert!((rt.state.parent_dy - 60.0).abs() < 1e-3);
    assert_ne!(rt.state.zoom.offset(), off_before);

    // Returning to fit restores parent scrolling for plain mouse wheel.
    rt.update(|s, tx| s.zoom.fit(tx));
    rt.frame(0.02);
    assert!(!rt.state.zoom.zoomed());
    rt.wheel_event(WheelEvent::new(0.0, 30.0).at(300.0, 200.0));
    rt.frame(0.02);
    assert!((rt.state.parent_dy - 90.0).abs() < 1e-3);
}
