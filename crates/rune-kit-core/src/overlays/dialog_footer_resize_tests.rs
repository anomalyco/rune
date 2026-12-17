use rune::{
    Color, Cursor, Cx, Direction, El, Env, Key, KeyEvent, Mods, Runtime, ScrollSpec, TouchPhase,
    col, el, row, text,
};

use super::*;
use crate::{Button, DialogMetrics};

fn elem<S: 'static>(rt: &Runtime<S>, key: &str) -> rune::ElementInfo {
    rt.elements()
        .into_iter()
        .find(|e| e.key.as_deref() == Some(key))
        .unwrap_or_else(|| panic!("missing element key {key:?}"))
}

fn has_key<S: 'static>(rt: &Runtime<S>, key: &str) -> bool {
    rt.elements().into_iter().any(|e| e.key.as_deref() == Some(key))
}

fn find_a11y<'a>(tree: &'a rune::rune_json::Value, key: &str) -> Option<&'a rune::rune_json::Value> {
    if tree.get("key").and_then(|v| v.as_str()) == Some(key) {
        return Some(tree);
    }
    tree.get("children")
        .and_then(|v| v.as_array())
        .and_then(|children| children.iter().find_map(|c| find_a11y(c, key)))
}

fn assert_near(actual: f32, expected: f32, msg: &str) {
    assert!(
        (actual - expected).abs() < 0.5,
        "{msg}: expected {expected}, got {actual}"
    );
}

#[test]
fn default_dialog_omits_footer_and_resize_and_footer_fill_alone_is_noop() {
    fn view(fill_only: &bool, _: &mut Cx<bool>) -> El {
        let k = Kit::neutral(true);
        let mut layer = Vec::new();
        let mut dlg = Dialog::new("plain", "Plain")
            .open(true)
            .child(el().w(120.0).h(40.0));
        if *fill_only {
            dlg = dlg.footer_fill(k.c.layer_02);
        }
        dlg.build(&k, &mut layer);
        crate::root(col().w_full().h_full(), layer)
    }

    for fill_only in [false, true] {
        let mut rt = Runtime::new(fill_only, view, (600.0, 500.0), Env::new(true, 1.0));
        rt.frame(0.0);
        rt.settle_all();
        rt.frame(0.0);
        assert!(!has_key(&rt, "footer"), "fill_only={fill_only}: no footer band");
        assert!(!has_key(&rt, "resize"), "fill_only={fill_only}: no resize handle");
    }
}

#[test]
fn footer_band_divider_padding_fill_corners_scrolling_and_rtl() {
    #[derive(Clone, Copy)]
    enum HeightMode {
        Default,
        Fixed(f32),
        Fit,
    }

    struct FooterApp {
        mode: HeightMode,
        header: bool,
        fill: Option<Color>,
        divider: Option<f32>,
        metrics: Option<DialogMetrics>,
        rtl: bool,
        clicks: usize,
    }

    fn view(s: &FooterApp, _: &mut Cx<FooterApp>) -> El {
        let mut k = Kit::neutral(true);
        k.metrics.divider_thickness = s.divider;
        k.metrics.dialog = s.metrics;
        let mut layer = Vec::new();
        let mut list = col()
            .key("list")
            .w_full()
            .shrink()
            .min_h(0.0)
            .scroll(ScrollSpec { stick_bottom: false })
            .children((0..50).map(|i| {
                el().key(format!("row-{i}"))
                    .w_full()
                    .h(20.0)
                    .child(text(format!("Row {i}")))
            }));
        if !matches!(s.mode, HeightMode::Fit) {
            list = list.grow(1.0);
        }
        let actions = row().key("actions").gap(8.0).child(
            Button::new("Save")
                .on_press(|s: &mut FooterApp| s.clicks += 1)
                .build(&k)
                .key("save"),
        );
        let mut dlg = Dialog::new("f", "Export")
            .open(true)
            .width(420.0)
            .header(s.header)
            .child(list)
            .footer(actions);
        dlg = match s.mode {
            HeightMode::Default => dlg,
            HeightMode::Fixed(h) => dlg.height(h),
            HeightMode::Fit => dlg.fit(),
        };
        if let Some(fill) = s.fill {
            dlg = dlg.footer_fill(fill);
        }
        dlg.build(&k, &mut layer);
        let root = crate::root(col().w_full().h_full(), layer);
        if s.rtl { root.dir(Direction::Rtl) } else { root }
    }

    let k = Kit::neutral(true);
    let dm = k.dialog_metrics();

    // Fixed height: footer sits at bottom with divider + padding, action aligned to end, body scrolls.
    let mut rt = Runtime::new(
        FooterApp {
            mode: HeightMode::Fixed(440.0),
            header: true,
            fill: None,
            divider: None,
            metrics: None,
            rtl: false,
            clicks: 0,
        },
        view,
        (800.0, 600.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    rt.settle_all();
    rt.frame(0.0);
    let panel = elem(&rt, "f-dialog");
    let header = elem(&rt, "header");
    let body = elem(&rt, "body");
    let footer = elem(&rt, "footer");
    let actions = elem(&rt, "actions");
    assert_near(panel.rect[3], 440.0, "fixed panel height");
    assert_near(body.rect[1], header.rect[1] + header.rect[3], "body starts below header");
    assert_near(footer.rect[1], body.rect[1] + body.rect[3], "footer starts below body");
    assert_near(
        footer.rect[1] + footer.rect[3],
        panel.rect[1] + panel.rect[3],
        "footer pinned to panel bottom",
    );
    assert_eq!(footer.inset, [dm.padding; 4], "footer uses DialogMetrics::padding");
    assert_eq!(footer.border_color, Some(k.c.border_base), "top divider uses border_base");
    assert_eq!(footer.fill, Color::TRANSPARENT, "unfilled footer stays transparent");
    assert_near(
        actions.rect[0] + actions.rect[2],
        footer.rect[0] + footer.rect[2] - dm.padding,
        "footer actions align to logical end in LTR",
    );
    let full_footer_h = footer.rect[3];

    // Clicking a footer button fires its handler.
    let (sx, sy) = rt.find("save").expect("save button");
    rt.pointer_down(sx, sy);
    rt.pointer_up(sx, sy);
    rt.frame(0.016);
    assert_eq!(rt.state.clicks, 1);

    // Body scrolls while footer stays pinned.
    let list = elem(&rt, "list");
    let row0_before = elem(&rt, "row-0").rect[1];
    rt.wheel(list.rect[0] + list.rect[2] * 0.5, list.rect[1] + list.rect[3] * 0.5, -120.0);
    for _ in 0..25 {
        rt.frame(1.0 / 60.0);
    }
    assert!(elem(&rt, "row-0").rect[1] < row0_before - 10.0, "body scrolls in fixed height");
    assert_near(elem(&rt, "footer").rect[1], footer.rect[1], "footer stays pinned while scrolling");

    // fit() in a short window: footer keeps full height while body shrinks and scrolls.
    let mut rt_fit = Runtime::new(
        FooterApp {
            mode: HeightMode::Fit,
            header: true,
            fill: None,
            divider: None,
            metrics: None,
            rtl: false,
            clicks: 0,
        },
        view,
        (800.0, 280.0),
        Env::new(true, 1.0),
    );
    rt_fit.frame(0.0);
    rt_fit.settle_all();
    rt_fit.frame(0.0);
    let p_fit = elem(&rt_fit, "f-dialog");
    let f_fit = elem(&rt_fit, "footer");
    let l_fit = elem(&rt_fit, "list");
    assert_near(p_fit.rect[3], 280.0 - 32.0, "fit clamped to short window");
    assert_near(f_fit.rect[3], full_footer_h, "footer does not shrink in short fit window");
    assert_near(
        f_fit.rect[1] + f_fit.rect[3],
        p_fit.rect[1] + p_fit.rect[3],
        "footer pinned to bottom in fit window",
    );
    let fit_row0_before = elem(&rt_fit, "row-0").rect[1];
    rt_fit.wheel(l_fit.rect[0] + l_fit.rect[2] * 0.5, l_fit.rect[1] + l_fit.rect[3] * 0.5, -120.0);
    for _ in 0..25 {
        rt_fit.frame(1.0 / 60.0);
    }
    assert!(elem(&rt_fit, "row-0").rect[1] < fit_row0_before - 10.0, "body scrolls in short fit dialog");

    // footer_fill paints bottom-only corner radii matching custom DialogMetrics and divider_thickness.
    let custom_fill = Color { r: 0.18, g: 0.22, b: 0.31, a: 1.0 };
    let custom_metrics = DialogMetrics { radius: 14.0, padding: 20.0, title: None, fill: None, border_width: 0.0, border_color: None, close_button_size: None };
    let mut rt_fill = Runtime::new(
        FooterApp {
            mode: HeightMode::Default,
            header: false,
            fill: Some(custom_fill),
            divider: Some(2.0),
            metrics: Some(custom_metrics),
            rtl: false,
            clicks: 0,
        },
        view,
        (800.0, 600.0),
        Env::new(true, 1.0),
    );
    rt_fill.frame(0.0);
    rt_fill.settle_all();
    rt_fill.frame(0.0);
    let f_filled = elem(&rt_fill, "footer");
    assert!(!has_key(&rt_fill, "header"), "header(false) still renders footer");
    assert_eq!(f_filled.fill, custom_fill);
    assert_eq!(f_filled.inset, [20.0; 4]);
    assert_eq!(f_filled.border_color, Some(k.c.border_base));
    let expected_fill = if rt_fill.srgb_blend() {
        custom_fill.premul_srgb(1.0)
    } else {
        custom_fill.premul(1.0)
    };
    let fill_inst = rt_fill
        .instances
        .iter()
        .find(|i| i.fill == expected_fill)
        .expect("filled footer quad instance");
    assert_eq!(
        fill_inst.radii,
        [0.0, 0.0, 14.0, 14.0],
        "filled footer rounds only bottom corners to dm.radius",
    );
    assert_near(fill_inst.params[0], 2.0, "footer top divider honours k.divider_thickness()");
    assert_eq!(
        fill_inst.uv,
        [2.0, 0.0, 0.0, 0.0],
        "footer divider draws only on the top edge",
    );

    // divider_thickness = 0.0 suppresses the top divider.
    let mut rt_nodiv = Runtime::new(
        FooterApp {
            mode: HeightMode::Default,
            header: true,
            fill: None,
            divider: Some(0.0),
            metrics: None,
            rtl: false,
            clicks: 0,
        },
        view,
        (800.0, 600.0),
        Env::new(true, 1.0),
    );
    rt_nodiv.frame(0.0);
    rt_nodiv.settle_all();
    rt_nodiv.frame(0.0);
    assert_eq!(elem(&rt_nodiv, "footer").border_color, None);

    // RTL places footer actions at the physical left (logical end).
    let mut rt_rtl = Runtime::new(
        FooterApp {
            mode: HeightMode::Default,
            header: true,
            fill: Some(custom_fill),
            divider: None,
            metrics: Some(custom_metrics),
            rtl: true,
            clicks: 0,
        },
        view,
        (800.0, 600.0),
        Env::new(true, 1.0),
    );
    rt_rtl.frame(0.0);
    rt_rtl.settle_all();
    rt_rtl.frame(0.0);
    let fr = elem(&rt_rtl, "footer");
    let ar = elem(&rt_rtl, "actions");
    assert_near(ar.rect[0], fr.rect[0] + 20.0, "RTL footer actions align to physical left");
    let rtl_expected_fill = if rt_rtl.srgb_blend() {
        custom_fill.premul_srgb(1.0)
    } else {
        custom_fill.premul(1.0)
    };
    let rtl_fill = rt_rtl
        .instances
        .iter()
        .find(|i| i.fill == rtl_expected_fill)
        .expect("RTL filled footer instance");
    assert_eq!(rtl_fill.radii, [0.0, 0.0, 14.0, 14.0], "RTL bottom corners stay rounded");
}

#[test]
fn resizable_without_movable_uses_symmetric_centred_resize_and_restores_on_cancel() {
    struct SymApp {
        open: bool,
        size: [f32; 2],
        rtl: bool,
        calls: Vec<[f32; 2]>,
    }

    fn view(s: &SymApp, _: &mut Cx<SymApp>) -> El {
        let k = Kit::neutral(true);
        let mut layer = Vec::new();
        Dialog::new("sym", "Inspector")
            .open(s.open)
            .modal(false)
            .width(300.0)
            .fit()
            .resizable(s.size, |s: &mut SymApp, proposed| {
                s.calls.push(proposed);
                let clamped = [proposed[0].clamp(240.0, 640.0), proposed[1].clamp(180.0, 520.0)];
                s.size = clamped;
                clamped
            })
            .on_close(|s: &mut SymApp| s.open = false)
            .child(el().key("inner").w_full().grow(1.0))
            .build(&k, &mut layer);
        let root = crate::root(col().w_full().h_full(), layer);
        if s.rtl { root.dir(Direction::Rtl) } else { root }
    }

    let k = Kit::neutral(true);
    let mut rt = Runtime::new(
        SymApp { open: true, size: [400.0, 300.0], rtl: false, calls: Vec::new() },
        view,
        (1000.0, 800.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    rt.settle_all();
    rt.frame(0.0);

    let panel = elem(&rt, "sym-dialog");
    assert_near(panel.rect[0], 300.0, "centred x");
    assert_near(panel.rect[1], 250.0, "centred y");
    assert_near(panel.rect[2], 400.0, "resizable sets width");
    assert_near(panel.rect[3], 300.0, "resizable sets height");

    let grip = elem(&rt, "resize");
    assert_near(grip.rect[0], panel.rect[0] + panel.rect[2] - 16.0, "LTR grip at right edge");
    assert_near(grip.rect[1], panel.rect[1] + panel.rect[3] - 16.0, "LTR grip at bottom edge");
    assert_near(grip.rect[2], 16.0, "grip width");
    assert_near(grip.rect[3], 16.0, "grip height");
    assert_eq!(grip.text_color, Some(k.c.icon_muted), "grip tinted with icon_muted");
    assert!(find_a11y(&rt.accessibility_json(), "resize").is_none(), "grip is a11y_hidden");

    let (gx, gy) = rt.find("resize").expect("resize handle");
    rt.pointer_move(gx, gy);
    assert_eq!(rt.cursor(), Cursor::ResizeNwse, "LTR grip shows ResizeNwse");

    // Press alone does not call on_resize.
    rt.pointer_down(gx, gy);
    rt.frame(0.016);
    assert!(rt.state.calls.is_empty());

    // Drag (+30, +20) reports start + 2*delta = [460, 340], keeping corner 1:1 with pointer.
    rt.pointer_move(gx + 30.0, gy + 20.0);
    rt.frame(0.032);
    assert_eq!(rt.state.size, [460.0, 340.0]);
    let (p1, _) = rt.presented("sym-dialog").expect("resized panel");
    assert_near(p1[0], 270.0, "symmetric left shifts -30 immediately");
    assert_near(p1[1], 230.0, "symmetric top shifts -20 immediately");
    assert_near(p1[2], 460.0, "symmetric width lands immediately");
    assert_near(p1[3], 340.0, "symmetric height lands immediately");
    assert_near(p1[0] + p1[2], 730.0, "right edge tracks pointer 1:1");
    assert_near(p1[1] + p1[3], 570.0, "bottom edge tracks pointer 1:1");

    // Escape mid-drag restores [400, 300] without closing.
    rt.key(KeyEvent { key: Key::Escape, mods: Mods::default() });
    rt.frame(0.048);
    assert_eq!(rt.state.size, [400.0, 300.0]);
    assert!(rt.state.open, "Escape cancelling resize keeps dialog open");

    // Window focus loss mid-drag restores [400, 300].
    let (gx, gy) = rt.find("resize").expect("grip after escape");
    rt.pointer_down(gx, gy);
    rt.frame(0.064);
    rt.pointer_move(gx + 25.0, gy - 15.0);
    rt.frame(0.080);
    assert_eq!(rt.state.size, [450.0, 270.0]);
    rt.window_focus(false);
    rt.frame(0.096);
    assert_eq!(rt.state.size, [400.0, 300.0]);
    rt.window_focus(true);
    rt.frame(0.112);

    // Touch drag commits on Ended and restores on Cancelled.
    let (gx, gy) = rt.find("resize").expect("grip for touch");
    rt.touch(1, TouchPhase::Started, gx, gy, 0.20);
    rt.frame(0.216);
    rt.touch(1, TouchPhase::Moved, gx + 20.0, gy + 10.0, 0.22);
    rt.frame(0.232);
    assert_eq!(rt.state.size, [440.0, 320.0]);
    rt.touch(1, TouchPhase::Ended, gx + 20.0, gy + 10.0, 0.24);
    rt.frame(0.248);
    assert_eq!(rt.state.size, [440.0, 320.0]);

    let (gx, gy) = rt.find("resize").expect("grip for cancelled touch");
    rt.touch(2, TouchPhase::Started, gx, gy, 0.30);
    rt.frame(0.316);
    rt.touch(2, TouchPhase::Moved, gx - 30.0, gy - 20.0, 0.32);
    rt.frame(0.332);
    assert_eq!(rt.state.size, [380.0, 280.0]);
    rt.touch(2, TouchPhase::Cancelled, gx - 30.0, gy - 20.0, 0.34);
    rt.frame(0.348);
    assert_eq!(rt.state.size, [440.0, 320.0]);

    // Dragging body does not resize.
    let calls_before = rt.state.calls.len();
    let (bx, by) = rt.find("inner").expect("body inner");
    rt.pointer_down(bx, by);
    rt.pointer_move(bx + 50.0, by + 40.0);
    rt.pointer_up(bx + 50.0, by + 40.0);
    rt.frame(0.364);
    assert_eq!(rt.state.calls.len(), calls_before);

    // RTL: bottom-left handle, ResizeNesw cursor, dragging left grows width symmetrically.
    rt.update(|s, _| {
        s.rtl = true;
        s.size = [400.0, 300.0];
    });
    rt.frame(0.40);
    rt.settle_all();
    rt.frame(0.40);
    let pr = elem(&rt, "sym-dialog");
    let gr = elem(&rt, "resize");
    assert_near(gr.rect[0], pr.rect[0], "RTL grip mirrored to physical left edge");
    assert_near(gr.rect[1], pr.rect[1] + pr.rect[3] - 16.0, "RTL grip at bottom edge");
    let (rgx, rgy) = rt.find("resize").expect("RTL resize handle");
    rt.pointer_move(rgx, rgy);
    assert_eq!(rt.cursor(), Cursor::ResizeNesw, "RTL grip shows ResizeNesw");
    rt.pointer_down(rgx, rgy);
    rt.frame(0.416);
    rt.pointer_move(rgx - 25.0, rgy + 15.0);
    rt.frame(0.432);
    assert_eq!(rt.state.size, [450.0, 330.0], "RTL dragging left grows width by 2*(-dx)");
    rt.pointer_up(rgx - 25.0, rgy + 15.0);
    rt.frame(0.448);

    // Escape with no active drag closes the dialog.
    rt.key(KeyEvent { key: Key::Escape, mods: Mods::default() });
    rt.frame(0.464);
    assert!(!rt.state.open);
}

#[test]
fn resizable_with_movable_pins_origin_avoids_clamp_drift_and_mirrors_in_rtl() {
    struct FloatApp {
        open: bool,
        modal: bool,
        header: bool,
        close_disabled: bool,
        resize_first: bool,
        rtl: bool,
        return_nan: bool,
        at: [f32; 2],
        size: [f32; 2],
        resize_calls: usize,
    }

    fn view(s: &FloatApp, _: &mut Cx<FloatApp>) -> El {
        let k = Kit::neutral(true);
        let mut layer = Vec::new();
        let list = col()
            .key("list")
            .w_full()
            .grow(1.0)
            .shrink()
            .min_h(0.0)
            .scroll(ScrollSpec { stick_bottom: false })
            .children((0..30).map(|i| el().key(format!("r-{i}")).w_full().h(20.0)));
        let mut dlg = Dialog::new("flt", "Import issues")
            .open(s.open)
            .modal(s.modal)
            .header(s.header)
            .close_disabled(s.close_disabled)
            .on_close(|s: &mut FloatApp| s.open = false)
            .child(list)
            .footer(Button::new("Done").build(&k).key("done"))
            .footer_fill(k.c.layer_02);
        let on_move = |s: &mut FloatApp, at: [f32; 2]| s.at = at;
        let on_resize = |s: &mut FloatApp, proposed: [f32; 2]| {
            s.resize_calls += 1;
            if s.return_nan {
                return [f32::NAN, f32::INFINITY];
            }
            let clamped = [proposed[0].clamp(280.0, 600.0), proposed[1].clamp(200.0, 500.0)];
            s.size = clamped;
            clamped
        };
        dlg = if s.resize_first {
            dlg.resizable(s.size, on_resize).movable(s.at, on_move)
        } else {
            dlg.movable(s.at, on_move).resizable(s.size, on_resize)
        };
        dlg.build(&k, &mut layer);
        let root = crate::root(col().w_full().h_full(), layer);
        if s.rtl { root.dir(Direction::Rtl) } else { root }
    }

    // Both builder orders pin top-left in LTR.
    for resize_first in [false, true] {
        let mut rt = Runtime::new(
            FloatApp {
                open: true,
                modal: false,
                header: true,
                close_disabled: false,
                resize_first,
                rtl: false,
                return_nan: false,
                at: [20.0, -10.0],
                size: [400.0, 300.0],
                resize_calls: 0,
            },
            view,
            (1000.0, 800.0),
            Env::new(true, 1.0),
        );
        rt.frame(0.0);
        rt.settle_all();
        rt.frame(0.0);

        let (p0, _) = rt.presented("flt-dialog").expect("initial panel");
        let left0 = p0[0];
        let top0 = p0[1];
        let right0 = p0[0] + p0[2];
        let bottom0 = p0[1] + p0[3];
        let footer_h0 = elem(&rt, "footer").rect[3];
        assert_near(left0, 320.0, "initial left");
        assert_near(top0, 240.0, "initial top");

        let (gx, gy) = rt.find("resize").expect("resize handle");
        rt.pointer_down(gx, gy);
        rt.frame(0.016);

        // Grow by (+60, +40): top-left stays pinned, bottom-right tracks pointer 1:1.
        rt.pointer_move(gx + 60.0, gy + 40.0);
        rt.frame(0.032);
        assert_eq!(rt.state.size, [460.0, 340.0]);
        assert_eq!(rt.state.at, [50.0, 10.0]);
        let (p1, _) = rt.presented("flt-dialog").expect("grown panel");
        assert_near(p1[0], left0, "top-left x pinned on grow");
        assert_near(p1[1], top0, "top-left y pinned on grow");
        assert_near(p1[0] + p1[2], right0 + 60.0, "right tracks pointer 1:1");
        assert_near(p1[1] + p1[3], bottom0 + 40.0, "bottom tracks pointer 1:1");

        // Drag far past min clamp [280, 200] repeatedly: ZERO drift!
        for extra in [0.0, -120.0, -400.0] {
            rt.pointer_move(gx - 300.0 + extra, gy - 250.0 + extra);
            rt.frame(0.048);
            assert_eq!(rt.state.size, [280.0, 200.0]);
            assert_eq!(rt.state.at, [-40.0, -60.0], "offset uses clamped delta, zero drift");
            let (pm, _) = rt.presented("flt-dialog").expect("min-clamped panel");
            assert_near(pm[0], left0, "top-left x stays pinned at min clamp");
            assert_near(pm[1], top0, "top-left y stays pinned at min clamp");
            assert_near(elem(&rt, "footer").rect[3], footer_h0, "footer keeps height when shrunk");
        }

        // Drag far past max clamp [600, 500]: ZERO drift!
        rt.pointer_move(gx + 500.0, gy + 450.0);
        rt.frame(0.064);
        assert_eq!(rt.state.size, [600.0, 500.0]);
        assert_eq!(rt.state.at, [120.0, 90.0]);
        let (px, _) = rt.presented("flt-dialog").expect("max-clamped panel");
        assert_near(px[0], left0, "top-left x stays pinned at max clamp");
        assert_near(px[1], top0, "top-left y stays pinned at max clamp");

        // Drag back inside bounds: anchored strictly to press origin with no slippage.
        rt.pointer_move(gx - 20.0, gy + 10.0);
        rt.frame(0.080);
        assert_eq!(rt.state.size, [380.0, 310.0]);
        assert_eq!(rt.state.at, [10.0, -5.0]);
        let (pb, _) = rt.presented("flt-dialog").expect("returned panel");
        assert_near(pb[0], left0, "top-left x stays pinned on return");
        assert_near(pb[1], top0, "top-left y stays pinned on return");

        // Escape cancels and restores BOTH size and offset without closing.
        rt.key(KeyEvent { key: Key::Escape, mods: Mods::default() });
        rt.frame(0.096);
        assert_eq!(rt.state.size, [400.0, 300.0]);
        assert_eq!(rt.state.at, [20.0, -10.0]);
        assert!(rt.state.open);

        // Header drag moves panel without firing on_resize.
        let calls_before = rt.state.resize_calls;
        let (hx, hy) = rt.find("header").expect("header");
        rt.pointer_down(hx, hy);
        rt.frame(0.112);
        rt.pointer_move(hx + 30.0, hy - 20.0);
        rt.frame(0.128);
        rt.pointer_up(hx + 30.0, hy - 20.0);
        rt.frame(0.144);
        assert_eq!(rt.state.at, [50.0, -30.0]);
        assert_eq!(rt.state.resize_calls, calls_before);
    }

    // RTL with movable: pins physical top-right edge and avoids drift past clamps.
    let mut rt_rtl = Runtime::new(
        FloatApp {
            open: true,
            modal: false,
            header: true,
            close_disabled: false,
            resize_first: false,
            rtl: true,
            return_nan: false,
            at: [20.0, -10.0],
            size: [400.0, 300.0],
            resize_calls: 0,
        },
        view,
        (1000.0, 800.0),
        Env::new(true, 1.0),
    );
    rt_rtl.frame(0.0);
    rt_rtl.settle_all();
    rt_rtl.frame(0.0);
    let (pr0, _) = rt_rtl.presented("flt-dialog").expect("RTL initial panel");
    let right0 = pr0[0] + pr0[2];
    let top0 = pr0[1];
    let (rgx, rgy) = rt_rtl.find("resize").expect("RTL handle");
    rt_rtl.pointer_move(rgx, rgy);
    assert_eq!(rt_rtl.cursor(), Cursor::ResizeNesw);
    rt_rtl.pointer_down(rgx, rgy);
    rt_rtl.frame(0.016);
    rt_rtl.pointer_move(rgx - 80.0, rgy + 50.0);
    rt_rtl.frame(0.032);
    assert_eq!(rt_rtl.state.size, [480.0, 350.0]);
    assert_eq!(rt_rtl.state.at, [-20.0, 15.0], "RTL shifts offset_x by -dw/2");
    let (pr1, _) = rt_rtl.presented("flt-dialog").expect("RTL grown panel");
    assert_near(pr1[0] + pr1[2], right0, "RTL top-right x stays pinned");
    assert_near(pr1[1], top0, "RTL top-right y stays pinned");
    assert_near(pr1[0], pr0[0] - 80.0, "RTL left edge tracks pointer 1:1");

    // Drag past min clamp in RTL (dragging right shrinks width).
    rt_rtl.pointer_move(rgx + 400.0, rgy - 300.0);
    rt_rtl.frame(0.048);
    assert_eq!(rt_rtl.state.size, [280.0, 200.0]);
    assert_eq!(rt_rtl.state.at, [80.0, -60.0]);
    let (prm, _) = rt_rtl.presented("flt-dialog").expect("RTL min panel");
    assert_near(prm[0] + prm[2], right0, "RTL top-right x pinned at min clamp");
    assert_near(prm[1], top0, "RTL top-right y pinned at min clamp");

    // Cancel in RTL restores both size and offset.
    rt_rtl.window_focus(false);
    rt_rtl.frame(0.064);
    assert_eq!(rt_rtl.state.size, [400.0, 300.0]);
    assert_eq!(rt_rtl.state.at, [20.0, -10.0]);

    // header(false) + modal(true) + close_disabled(true) still pins top-left and sanitizes NaN return.
    let mut rt_modal = Runtime::new(
        FloatApp {
            open: true,
            modal: true,
            header: false,
            close_disabled: true,
            resize_first: false,
            rtl: false,
            return_nan: false,
            at: [0.0, 0.0],
            size: [400.0, 300.0],
            resize_calls: 0,
        },
        view,
        (1000.0, 800.0),
        Env::new(true, 1.0),
    );
    rt_modal.frame(0.0);
    rt_modal.settle_all();
    rt_modal.frame(0.0);
    let (gx, gy) = rt_modal.find("resize").expect("modal headerless handle");
    rt_modal.pointer_down(gx, gy);
    rt_modal.frame(0.016);
    rt_modal.pointer_move(gx + 40.0, gy + 20.0);
    rt_modal.frame(0.032);
    assert_eq!(rt_modal.state.size, [440.0, 320.0]);
    assert_eq!(rt_modal.state.at, [20.0, 10.0], "header(false) still shifts offset");
    assert!(rt_modal.state.open, "resizing modal does not trigger outside click");

    // Non-finite return from on_resize does not poison offset with NaN.
    rt_modal.update(|s, _| s.return_nan = true);
    rt_modal.frame(0.048);
    rt_modal.pointer_move(gx + 60.0, gy + 30.0);
    rt_modal.frame(0.064);
    assert!(rt_modal.state.at[0].is_finite() && rt_modal.state.at[1].is_finite());
    assert_eq!(rt_modal.state.at, [0.0, 0.0], "non-finite clamped return falls back to drag start");

    rt_modal.key(KeyEvent { key: Key::Escape, mods: Mods::default() });
    rt_modal.frame(0.080);
    assert!(rt_modal.state.open, "close_disabled modal stays open on Escape");
}

#[test]
fn resizable_sanitizes_non_finite_and_negative_sizes() {
    fn view(size: &[f32; 2], _: &mut Cx<[f32; 2]>) -> El {
        let k = Kit::neutral(true);
        let mut layer = Vec::new();
        Dialog::new("san", "Sanitize")
            .open(true)
            .width(520.0)
            .height(410.0)
            .resizable(*size, |s: &mut [f32; 2], next| {
                *s = next;
                next
            })
            .build(&k, &mut layer);
        crate::root(col().w_full().h_full(), layer)
    }

    let mut rt_nan = Runtime::new(
        [f32::NAN, f32::INFINITY],
        view,
        (1000.0, 800.0),
        Env::new(true, 1.0),
    );
    rt_nan.frame(0.0);
    rt_nan.settle_all();
    rt_nan.frame(0.0);
    let p = elem(&rt_nan, "san-dialog");
    assert_near(p.rect[2], 520.0, "NaN width falls back to Dialog width");
    assert_near(p.rect[3], 410.0, "Inf height falls back to Dialog height");

    let mut rt_neg = Runtime::new([-40.0, -10.0], view, (1000.0, 800.0), Env::new(true, 1.0));
    rt_neg.frame(0.0);
    rt_neg.settle_all();
    rt_neg.frame(0.0);
    let pn = elem(&rt_neg, "san-dialog");
    assert_near(pn.rect[2], 0.0, "negative width clamps to 0");
    assert_near(pn.rect[3], 0.0, "negative height clamps to 0");
}