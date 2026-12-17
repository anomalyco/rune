use rune::{Cx, El, Env, Runtime, col, el, row, text};

use super::*;
use crate::{Button, DialogMetrics};

fn elem<S: 'static>(rt: &Runtime<S>, key: &str) -> rune::ElementInfo {
    rt.elements()
        .into_iter()
        .find(|e| e.key.as_deref() == Some(key))
        .unwrap_or_else(|| panic!("missing element key {key:?}"))
}

fn assert_near(actual: f32, expected: f32, msg: &str) {
    assert!(
        (actual - expected).abs() < 0.5,
        "{msg}: expected {expected}, got {actual}"
    );
}

#[test]
fn defaults_leave_layer_margin_and_body_padding_and_scroll_unchanged() {
    fn view(_: &(), _: &mut Cx<()>) -> El {
        let k = Kit::neutral(true);
        let mut layer = Vec::new();
        let rows = (0..40)
            .map(|i| el().key(format!("row-{i}")).w_full().h(20.0).child(text(format!("Row {i}"))));
        Dialog::new("def", "Default")
            .open(true)
            .width(600.0)
            .height(500.0)
            .child(col().key("stack").w_full().children(rows))
            .build(&k, &mut layer);
        crate::root(col().w_full().h_full(), layer)
    }

    let mut rt = Runtime::new((), view, (400.0, 320.0), Env::new(true, 1.0));
    rt.frame(0.0);
    rt.settle_all();
    rt.frame(0.0);

    let layer_box = elem(&rt, "def-layer");
    let panel = elem(&rt, "def-dialog");
    let body = elem(&rt, "body");
    let stack = elem(&rt, "stack");

    assert_eq!(layer_box.inset, [16.0; 4], "default layer margin is 16 pt");
    assert_near(panel.rect[2], 400.0 - 32.0, "panel width clamped by 16 pt margin");
    assert_near(panel.rect[3], 320.0 - 32.0, "panel height clamped by 16 pt margin");
    assert_near(panel.rect[0], 16.0, "panel left edge sits at 16 pt");
    assert_near(panel.rect[1], 16.0, "panel top edge sits at 16 pt");

    assert_eq!(body.inset, [0.0; 4], "default body has no padding");
    assert_near(stack.rect[0], panel.rect[0], "body child starts at panel left edge");
    assert_near(stack.rect[2], panel.rect[2], "body child spans full panel width");

    let row0_before = elem(&rt, "row-0").rect[1];
    rt.wheel(body.rect[0] + body.rect[2] * 0.5, body.rect[1] + body.rect[3] * 0.5, -180.0);
    for _ in 0..20 {
        rt.frame(1.0 / 60.0);
    }
    assert_near(elem(&rt, "row-0").rect[1], row0_before, "default body does not scroll");
}

#[test]
fn layer_margin_customizes_and_sanitizes_viewport_edge_margin() {
    #[derive(Clone)]
    struct MarginState {
        margins: Vec<f32>,
        modal: bool,
    }

    fn view(s: &MarginState, _: &mut Cx<MarginState>) -> El {
        let k = Kit::neutral(true);
        let mut layer = Vec::new();
        let mut dlg = Dialog::new("m", "Margins")
            .open(true)
            .modal(s.modal)
            .width(600.0)
            .height(500.0)
            .child(el().w_full().h(40.0));
        for &m in &s.margins {
            dlg = dlg.layer_margin(m);
        }
        dlg.build(&k, &mut layer);
        crate::root(col().w_full().h_full(), layer)
    }

    let mount = |margins: Vec<f32>, modal: bool, size: (f32, f32)| {
        let mut rt = Runtime::new(MarginState { margins, modal }, view, size, Env::new(true, 1.0));
        rt.frame(0.0);
        rt.settle_all();
        rt.frame(0.0);
        rt
    };

    // Tighter, looser, and zero margins clamp panel width & height symmetrically.
    for (margin, modal) in [(0.0, true), (6.0, true), (40.0, true), (28.0, false)] {
        let rt = mount(vec![margin], modal, (400.0, 320.0));
        let layer_box = elem(&rt, "m-layer");
        let panel = elem(&rt, "m-dialog");
        assert_eq!(layer_box.inset, [margin; 4], "margin={margin} modal={modal}");
        assert_near(panel.rect[0], margin, "panel left");
        assert_near(panel.rect[1], margin, "panel top");
        assert_near(panel.rect[2], 400.0 - 2.0 * margin, "panel width");
        assert_near(panel.rect[3], 320.0 - 2.0 * margin, "panel height");
    }

    // Negative values and -0.0 clamp to +0.0.
    for neg in [-24.0, -0.5, -0.0] {
        let rt = mount(vec![neg], true, (400.0, 320.0));
        let layer_box = elem(&rt, "m-layer");
        for side in layer_box.inset {
            assert_eq!(side.to_bits(), 0.0_f32.to_bits(), "neg={neg} clamps to +0.0");
        }
        let panel = elem(&rt, "m-dialog");
        assert_near(panel.rect[2], 400.0, "clamped margin spans full width");
        assert_near(panel.rect[3], 320.0, "clamped margin spans full height");
    }

    // Non-finite values are ignored from default (16.0) and after a prior valid call (24.0).
    for bad in [f32::NAN, f32::INFINITY, f32::NEG_INFINITY] {
        let rt_default = mount(vec![bad], true, (400.0, 320.0));
        assert_eq!(elem(&rt_default, "m-layer").inset, [16.0; 4], "bad={bad} keeps default");

        let rt_prior = mount(vec![24.0, bad], true, (400.0, 320.0));
        assert_eq!(elem(&rt_prior, "m-layer").inset, [24.0; 4], "bad={bad} keeps prior 24 pt");
    }

    // Margin exceeding half the viewport yields finite non-negative panel dimensions.
    let rt_huge = mount(vec![300.0], true, (400.0, 320.0));
    let panel_huge = elem(&rt_huge, "m-dialog");
    assert!(panel_huge.rect.iter().all(|v| v.is_finite()), "finite panel rect: {:?}", panel_huge.rect);
    assert!(panel_huge.rect[2] >= 0.0 && panel_huge.rect[3] >= 0.0);
}

#[test]
fn body_padded_aligns_with_header_and_metrics_for_header_and_footer_modes() {
    struct PadState {
        header: bool,
        footer: bool,
        padded: bool,
        toggle_off: bool,
        custom_padding: Option<f32>,
    }

    fn view(s: &PadState, _: &mut Cx<PadState>) -> El {
        let mut k = Kit::neutral(true);
        if let Some(p) = s.custom_padding {
            k.metrics.dialog = Some(DialogMetrics { padding: p, ..DialogMetrics::kit(&k) });
        }
        let mut layer = Vec::new();
        let mut dlg = Dialog::new("p", "Settings")
            .open(true)
            .width(420.0)
            .fit()
            .header(s.header)
            .body_padded(s.padded)
            .child(el().key("content").w_full().h(60.0));
        if s.toggle_off {
            dlg = dlg.body_padded(false);
        }
        if s.footer {
            dlg = dlg.footer(
                row().child(Button::new("OK").on_press(|_: &mut PadState| {}).build(&k).key("ok")),
            );
        }
        dlg.build(&k, &mut layer);
        crate::root(col().w_full().h_full(), layer)
    }

    let mount = |state: PadState| {
        let mut rt = Runtime::new(state, view, (800.0, 600.0), Env::new(true, 1.0));
        rt.frame(0.0);
        rt.settle_all();
        rt.frame(0.0);
        rt
    };

    // Header shown + default metrics (16 pt): px + pb, pt = 0 so gap beneath header is not doubled.
    let rt = mount(PadState {
        header: true,
        footer: false,
        padded: true,
        toggle_off: false,
        custom_padding: None,
    });
    let panel = elem(&rt, "p-dialog");
    let header = elem(&rt, "header");
    let body = elem(&rt, "body");
    let content = elem(&rt, "content");
    assert_eq!(body.inset, [16.0, 0.0, 16.0, 16.0], "header-aligned body omits top pad [l, t, r, b]");
    assert_near(content.rect[0], panel.rect[0] + 16.0, "left edge aligned with header");
    assert_near(content.rect[2], panel.rect[2] - 32.0, "right edge aligned with header");
    assert_near(content.rect[1], header.rect[1] + header.rect[3], "no doubled gap under header");
    assert_near(
        panel.rect[1] + panel.rect[3] - (content.rect[1] + content.rect[3]),
        16.0,
        "bottom padding inside panel",
    );

    // Custom DialogMetrics::padding + footer: pb separates body content from footer divider.
    let rt_footer = mount(PadState {
        header: true,
        footer: true,
        padded: true,
        toggle_off: false,
        custom_padding: Some(22.0),
    });
    let f_panel = elem(&rt_footer, "p-dialog");
    let f_body = elem(&rt_footer, "body");
    let f_content = elem(&rt_footer, "content");
    let footer = elem(&rt_footer, "footer");
    assert_eq!(f_body.inset, [22.0, 0.0, 22.0, 22.0], "follows custom DialogMetrics::padding [l, t, r, b]");
    assert_near(f_content.rect[0], f_panel.rect[0] + 22.0, "left aligns with custom header pad");
    assert_near(footer.rect[1] - (f_content.rect[1] + f_content.rect[3]), 22.0, "bottom pad above footer");

    // Header hidden: all four sides padded with DialogMetrics::padding.
    let rt_no_hdr = mount(PadState {
        header: false,
        footer: false,
        padded: true,
        toggle_off: false,
        custom_padding: Some(20.0),
    });
    let nh_panel = elem(&rt_no_hdr, "p-dialog");
    let nh_body = elem(&rt_no_hdr, "body");
    let nh_content = elem(&rt_no_hdr, "content");
    assert_eq!(nh_body.inset, [20.0; 4], "header(false) pads all four sides");
    assert_near(nh_content.rect[1], nh_panel.rect[1] + 20.0, "top padded when header omitted");
    assert_near(nh_panel.rect[3], 60.0 + 40.0, "fit panel height includes top + bottom padding");

    // Calling body_padded(false) after body_padded(true) restores zero padding.
    let rt_off = mount(PadState {
        header: true,
        footer: false,
        padded: true,
        toggle_off: true,
        custom_padding: None,
    });
    assert_eq!(elem(&rt_off, "body").inset, [0.0; 4], "body_padded(false) clears padding");
}

#[test]
fn body_scrollable_scrolls_overflow_while_pinning_header_and_footer_and_composes_with_padding() {
    struct ScrollState {
        fit: bool,
        padded: bool,
        scrollable: bool,
        toggle_off: bool,
        margin: f32,
        row_count: usize,
    }

    fn view(s: &ScrollState, _: &mut Cx<ScrollState>) -> El {
        let k = Kit::neutral(true);
        let mut layer = Vec::new();
        let mut dlg = Dialog::new("sc", "Release notes")
            .open(true)
            .width(440.0)
            .layer_margin(s.margin)
            .body_padded(s.padded)
            .body_scrollable(s.scrollable)
            .footer(
                row().child(Button::new("Close").on_press(|_: &mut ScrollState| {}).build(&k).key("ok")),
            );
        if s.toggle_off {
            dlg = dlg.body_scrollable(false);
        }
        dlg = if s.fit { dlg.fit() } else { dlg.height(320.0) };
        for i in 0..s.row_count {
            dlg = dlg.child(
                el().key(format!("row-{i}"))
                    .w_full()
                    .h(24.0)
                    .child(text(format!("Line {i}"))),
            );
        }
        dlg.build(&k, &mut layer);
        crate::root(col().w_full().h_full(), layer)
    }

    let mount = |state: ScrollState, size: (f32, f32)| {
        let mut rt = Runtime::new(state, view, size, Env::new(true, 1.0));
        rt.frame(0.0);
        rt.settle_all();
        rt.frame(0.0);
        rt
    };

    // Short fit() dialog fits naturally without collapsing when content fits inside the window.
    let rt_short_fit = mount(
        ScrollState { fit: true, padded: true, scrollable: true, toggle_off: false, margin: 12.0, row_count: 3 },
        (800.0, 600.0),
    );
    let hdr_h = elem(&rt_short_fit, "header").rect[3];
    let ftr_h = elem(&rt_short_fit, "footer").rect[3];
    let expected_fit = hdr_h + (3.0 * 24.0 + 16.0) + ftr_h;
    assert_near(elem(&rt_short_fit, "sc-dialog").rect[3], expected_fit, "fit dialog sizes to short scrollable body + pb");

    // Tall fit() dialog constrained by short viewport + custom layer_margin(10.0):
    // header and footer stay pinned at full height while body shrinks and scrolls.
    let mut rt_fit = mount(
        ScrollState { fit: true, padded: true, scrollable: true, toggle_off: false, margin: 10.0, row_count: 40 },
        (800.0, 300.0),
    );
    let p_fit = elem(&rt_fit, "sc-dialog");
    let h_fit = elem(&rt_fit, "header");
    let b_fit = elem(&rt_fit, "body");
    let f_fit = elem(&rt_fit, "footer");
    let r0_fit = elem(&rt_fit, "row-0");

    assert_near(p_fit.rect[1], 10.0, "custom layer_margin top");
    assert_near(p_fit.rect[3], 300.0 - 20.0, "fit panel clamped to viewport minus 2*margin");
    assert_near(h_fit.rect[3], hdr_h, "header does not shrink");
    assert_near(f_fit.rect[3], ftr_h, "footer does not shrink");
    assert_near(b_fit.rect[3], p_fit.rect[3] - hdr_h - ftr_h, "body takes remaining height");
    assert_near(r0_fit.rect[0], p_fit.rect[0] + 16.0, "padded scrollable row aligns with header");
    assert_near(r0_fit.rect[2], p_fit.rect[2] - 32.0, "padded scrollable row inset horizontally");

    // Wheeling inside the left horizontal padding gutter still scrolls the body viewport.
    let row0_before = r0_fit.rect[1];
    rt_fit.wheel(b_fit.rect[0] + 4.0, b_fit.rect[1] + b_fit.rect[3] * 0.5, -180.0);
    for _ in 0..30 {
        rt_fit.frame(1.0 / 60.0);
    }
    assert!(
        elem(&rt_fit, "row-0").rect[1] < row0_before - 10.0,
        "fit() body_scrollable(true) scrolls on wheel"
    );
    assert_near(elem(&rt_fit, "header").rect[1], h_fit.rect[1], "header stays pinned while scrolling");
    assert_near(elem(&rt_fit, "footer").rect[1], f_fit.rect[1], "footer stays pinned while scrolling");

    // Scroll all the way to the bottom: last row clears the viewport bottom by body's bottom padding.
    for _ in 0..15 {
        rt_fit.wheel(b_fit.rect[0] + b_fit.rect[2] * 0.5, b_fit.rect[1] + b_fit.rect[3] * 0.5, -400.0);
        rt_fit.frame(1.0 / 60.0);
    }
    for _ in 0..60 {
        rt_fit.frame(1.0 / 60.0);
    }
    let last_row = elem(&rt_fit, "row-39");
    let body_bottom = b_fit.rect[1] + b_fit.rect[3];
    assert_near(
        body_bottom - (last_row.rect[1] + last_row.rect[3]),
        16.0,
        "bottom padding remains reachable at max scroll",
    );

    // Fixed-height dialog with body_scrollable(true) scrolls while keeping header and footer pinned.
    let mut rt_fixed = mount(
        ScrollState { fit: false, padded: true, scrollable: true, toggle_off: false, margin: 16.0, row_count: 40 },
        (800.0, 600.0),
    );
    let b_fixed = elem(&rt_fixed, "body");
    let f_fixed = elem(&rt_fixed, "footer");
    let fixed_before = elem(&rt_fixed, "row-0").rect[1];
    rt_fixed.wheel(b_fixed.rect[0] + b_fixed.rect[2] * 0.5, b_fixed.rect[1] + b_fixed.rect[3] * 0.5, -180.0);
    for _ in 0..30 {
        rt_fixed.frame(1.0 / 60.0);
    }
    assert!(
        elem(&rt_fixed, "row-0").rect[1] < fixed_before - 10.0,
        "fixed-height body_scrollable(true) scrolls on wheel"
    );
    assert_near(elem(&rt_fixed, "footer").rect[1], f_fixed.rect[1], "footer stays pinned in fixed height");

    // Calling body_scrollable(false) after body_scrollable(true) disables scrolling.
    let mut rt_off = mount(
        ScrollState { fit: false, padded: false, scrollable: true, toggle_off: true, margin: 16.0, row_count: 40 },
        (800.0, 600.0),
    );
    let b_off = elem(&rt_off, "body");
    let off_before = elem(&rt_off, "row-0").rect[1];
    rt_off.wheel(b_off.rect[0] + b_off.rect[2] * 0.5, b_off.rect[1] + b_off.rect[3] * 0.5, -180.0);
    for _ in 0..20 {
        rt_off.frame(1.0 / 60.0);
    }
    assert_near(elem(&rt_off, "row-0").rect[1], off_before, "body_scrollable(false) disables scroll");
}

#[test]
fn width_sanitizes_negative_and_ignores_non_finite_values() {
    for neg in [-120.0, -0.5, -0.0] {
        assert_eq!(Dialog::new("w", "W").width(neg).width.to_bits(), 0.0_f32.to_bits());
    }
    for bad in [f32::NAN, f32::INFINITY, f32::NEG_INFINITY] {
        assert_eq!(Dialog::new("w", "W").width(bad).width, DEFAULT_WIDTH);
        assert_eq!(Dialog::new("w", "W").width(320.0).width(bad).width, 320.0);
    }

    struct WidthState {
        widths: Vec<f32>,
        raw_width: Option<f32>,
    }

    fn view(s: &WidthState, _: &mut Cx<WidthState>) -> El {
        let k = Kit::neutral(true);
        let mut layer = Vec::new();
        let mut dlg = Dialog::new("w", "Width").open(true).child(el().w_full().h(24.0));
        for &w in &s.widths {
            dlg = dlg.width(w);
        }
        if let Some(raw) = s.raw_width {
            dlg.width = raw;
        }
        dlg.build(&k, &mut layer);
        crate::root(col().w_full().h_full(), layer)
    }

    let mount = |widths: Vec<f32>, raw_width: Option<f32>| {
        let mut rt = Runtime::new(WidthState { widths, raw_width }, view, (800.0, 600.0), Env::new(true, 1.0));
        rt.frame(0.0);
        rt.settle_all();
        rt.frame(0.0);
        rt
    };

    assert_near(elem(&mount(vec![320.0, f32::NAN], None), "w-dialog").rect[2], 320.0, "NaN preserves prior width");
    assert_near(elem(&mount(vec![f32::INFINITY], None), "w-dialog").rect[2], DEFAULT_WIDTH, "inf keeps default");
    let neg_w = elem(&mount(vec![-40.0], None), "w-dialog").rect[2];
    assert!(neg_w.is_finite() && neg_w <= 4.0, "negative width clamps to 0.0 (got {neg_w})");
    assert_near(elem(&mount(vec![], Some(f32::NAN)), "w-dialog").rect[2], DEFAULT_WIDTH, "build falls back on NaN");
    let raw_neg_w = elem(&mount(vec![], Some(-12.0)), "w-dialog").rect[2];
    assert!(raw_neg_w.is_finite() && raw_neg_w <= 4.0, "raw negative width clamps to 0.0 (got {raw_neg_w})");
}

#[test]
fn active_drags_rest_prunes_stale_entries_and_isolates_runtimes() {
    use std::cell::{OnceCell, RefCell};
    use std::rc::Rc;

    struct DragState {
        mount: bool,
        tick: u32,
        drags: OnceCell<Rc<RefCell<ActiveDrags>>>,
    }

    fn view(s: &DragState, _: &mut Cx<DragState>) -> El {
        let _ = s.tick;
        s.drags.get_or_init(active_drags);
        let k = Kit::neutral(true);
        let mut layer = Vec::new();
        if s.mount {
            Dialog::new("d", "Drag").open(true).movable([0.0, 0.0], |_: &mut DragState, _| {}).build(&k, &mut layer);
        }
        crate::root(col().w_full().h_full(), layer)
    }

    let make = || {
        let mut rt = Runtime::new(
            DragState { mount: true, tick: 0, drags: OnceCell::new() },
            view,
            (400.0, 300.0),
            Env::new(true, 1.0),
        );
        rt.frame(0.0);
        let drags = rt.state.drags.get().expect("drags slot").clone();
        (rt, drags)
    };

    let (mut rt_a, drags_a) = make();
    let (mut rt_b, drags_b) = make();
    assert!(!Rc::ptr_eq(&drags_a, &drags_b));

    set_dragging(&drags_a, "d", true);
    rt_a.update(|s, _| s.tick += 1);
    rt_a.frame(0.0);
    set_dragging(&drags_b, "d", true);
    rt_b.update(|s, _| s.tick += 1);
    rt_b.frame(0.0);

    rt_a.rest();
    assert!(is_dragging(&drags_a, "d"), "active mounted drag survives rest");

    rt_a.update(|s, _| s.mount = false);
    rt_a.frame(0.0);
    rt_a.rest();
    assert!(!is_dragging(&drags_a, "d"), "unmounted drag entry must be pruned on rest");
    assert_eq!(drags_a.borrow().0.capacity(), 0);
    assert!(is_dragging(&drags_b, "d"), "resting rt_a must not clear sibling rt_b drags");

    rt_b.rest();
    assert!(is_dragging(&drags_b, "d"));
    rt_b.update(|s, _| s.mount = false);
    rt_b.frame(0.0);
    rt_b.rest();
    assert!(!is_dragging(&drags_b, "d"));
    assert_eq!(drags_b.borrow().0.capacity(), 0);
}