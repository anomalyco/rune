use std::cell::Cell;
use std::rc::Rc;

use super::*;
use crate::App;

fn size_rt(playground: Playground<Real>) -> Runtime<Real> {
    let mut spec = AppSpec::new("playground", (1200.0, 700.0), Real::default, view);
    spec.scenes = SCENES;
    let mut rt = App::new(spec).playground(playground).headless_runtime((1200.0, 700.0), Env::new(false, 1.0));
    rt.open_playground("Fade", None);
    rt.frame(DT);
    rt
}

#[test]
fn dragging_both_column_edges_resizes_them_and_double_click_restores_defaults() {
    let saved = Rc::new(Cell::new((0.0_f32, 0.0_f32)));
    let saved_out = saved.clone();
    let p = base().widths(|| (240.0, 310.0), move |a, b| saved_out.set((a, b)));
    let mut rt = size_rt(p);

    assert_eq!(find(&rt, "playground-list").unwrap().rect[2], 240.0, "loaded sidebar width");
    assert_eq!(find(&rt, "playground-side").unwrap().rect[2], 310.0, "loaded side width");

    let left = find(&rt, "playground-sidebar-edge").unwrap().rect;
    let (lx, ly) = (left[0] + left[2] * 0.5, left[1] + 200.0);
    rt.pointer_down(lx, ly);
    rt.pointer_move(lx + 60.0, ly);
    rt.frame(DT);
    assert_eq!(find(&rt, "playground-list").unwrap().rect[2], 300.0, "sidebar widened live");
    rt.pointer_up(lx + 60.0, ly);
    rt.frame(DT);
    assert_eq!(saved.get().0, 300.0, "saved on release");

    let right = find(&rt, "playground-side-edge").unwrap().rect;
    let (rx, ry) = (right[0] + right[2] * 0.5, right[1] + 200.0);
    rt.pointer_down(rx, ry);
    rt.pointer_move(rx - 50.0, ry);
    rt.frame(DT);
    assert_eq!(find(&rt, "playground-side").unwrap().rect[2], 360.0, "side column widened live");
    rt.pointer_up(rx - 50.0, ry);
    rt.frame(DT);
    assert_eq!(saved.get(), (300.0, 360.0));

    // Double-click each edge restores its default width.
    let left = find(&rt, "playground-sidebar-edge").unwrap().rect;
    let (lx, ly) = (left[0] + left[2] * 0.5, left[1] + 200.0);
    rt.pointer_down(lx, ly);
    rt.pointer_up(lx, ly);
    rt.pointer_down(lx, ly);
    rt.pointer_up(lx, ly);
    rt.frame(DT);
    assert_eq!(find(&rt, "playground-list").unwrap().rect[2], SIDEBAR);
    assert_eq!(saved.get(), (SIDEBAR, 360.0));

    let right = find(&rt, "playground-side-edge").unwrap().rect;
    let (rx, ry) = (right[0] + right[2] * 0.5, right[1] + 200.0);
    rt.pointer_down(rx, ry);
    rt.pointer_up(rx, ry);
    rt.pointer_down(rx, ry);
    rt.pointer_up(rx, ry);
    rt.frame(DT);
    assert_eq!(find(&rt, "playground-side").unwrap().rect[2], SIDE);
    assert_eq!(saved.get(), (SIDEBAR, SIDE));
}

#[test]
fn window_width_for_stage_inverts_clamp_pair_across_column_widths() {
    let pairs = [
        (SIDEBAR, SIDE),
        (widths::SIDEBAR_MIN, widths::SIDE_MIN),
        (widths::SIDEBAR_MAX, widths::SIDE_MAX),
        (240.0, 310.0),
        (150.0, 560.0),
        (520.0, 180.0),
    ];
    let stage_widths = [1.0, 50.0, 120.5, 199.5, widths::STAGE_MIN, 200.5, 420.0, 840.0, 840.5, 1340.0, 1920.0];
    for (sidebar, side) in pairs {
        for stage_w in stage_widths {
            let vw = widths::window_width_for_stage(sidebar, side, stage_w);
            let (csb, csd) = widths::clamp_pair(sidebar, side, vw);
            let area_w = (vw - csb - csd - 2.0).max(0.0);
            assert!(
                (area_w - stage_w).abs() < 1e-4,
                "sidebar={sidebar}, side={side}, stage_w={stage_w}: vw={vw}, clamped=({csb}, {csd}), area_w={area_w}",
            );
            if stage_w >= widths::STAGE_MIN {
                assert_eq!((csb, csd), (sidebar, side));
            } else {
                assert_eq!((csb, csd), (widths::SIDEBAR_MIN, widths::SIDE_MIN));
            }
        }
    }
}

#[test]
fn window_size_for_stage_sizes_stage_box_across_widths_and_layouts() {
    let cases = [
        ("default-fill", None, Stage::Fill, (840.0, 900.0), (SIDEBAR, SIDE)),
        ("wide-fill", None, Stage::Fill, (1340.0, 1520.0), (SIDEBAR, SIDE)),
        ("custom-fill", Some((240.0, 310.0)), Stage::Fill, (840.0, 900.0), (240.0, 310.0)),
        ("clamped-high", Some((900.0, 999.0)), Stage::Fill, (320.0, 240.0), (widths::SIDEBAR_MAX, widths::SIDE_MAX)),
        ("clamped-low", Some((50.0, 40.0)), Stage::Fill, (320.0, 240.0), (widths::SIDEBAR_MIN, widths::SIDE_MIN)),
        ("narrow-below-min", Some((240.0, 310.0)), Stage::Fill, (120.0, 160.0), (widths::SIDEBAR_MIN, widths::SIDE_MIN)),
        ("center-layout", Some((220.0, 280.0)), Stage::Center, (420.0, 310.0), (220.0, 280.0)),
        ("scroll-layout", Some((220.0, 280.0)), Stage::Scroll, (500.0, 400.0), (220.0, 280.0)),
    ];
    for (label, custom_widths, layout, stage, expected_cols) in cases {
        let seen = Rc::new(Cell::new((0.0_f32, 0.0_f32)));
        let seen_view = seen.clone();
        let story = Story::new("Sheet/Pane", || (), move |_, cx| {
            seen_view.set(cx.window_size());
            el().key("pane").w_full().h_full()
        })
        .stage(layout);
        let mut pg = Playground::<Real>::new().enabled(true).story(story);
        if let Some((sb, sd)) = custom_widths {
            pg = pg.widths(move || (sb, sd), |_, _| {});
        }
        let spec = AppSpec::new("playground", (640.0, 480.0), Real::default, view);
        let mut rt = App::new(spec).playground(pg).headless_runtime((640.0, 480.0), Env::new(false, 1.0));
        let win = window_size_for_stage(&rt, stage).expect(label);
        assert_eq!(win, (expected_cols.0 + expected_cols.1 + 2.0 + stage.0, stage.1), "{label} window size");
        rt.set_viewport(win, 1.0);
        rt.open_playground("Sheet/Pane", None);
        rt.frame(DT);
        let box_rect = rt.elements().into_iter()
            .find(|e| e.key.as_deref().is_some_and(is_stage))
            .unwrap_or_else(|| panic!("{label}: missing stage element"))
            .rect;
        assert_eq!(box_rect, [expected_cols.0 + 1.0, 0.0, stage.0, stage.1], "{label} stage rect");
        let expected_cx = if layout == Stage::Scroll {
            ((stage.0 - 2.0 * SCROLL_MARGIN).max(0.0), stage.1)
        } else {
            stage
        };
        assert_eq!(seen.get(), expected_cx, "{label} cx.window_size()");
    }

    // Absent and disabled playgrounds report None so window sizing is left untouched.
    let absent = App::new(AppSpec::new("no-pg", (640.0, 480.0), Real::default, view))
        .headless_runtime((640.0, 480.0), Env::new(false, 1.0));
    assert_eq!(window_size_for_stage(&absent, (840.0, 900.0)), None);

    let disabled = App::new(AppSpec::new("off-pg", (640.0, 480.0), Real::default, view))
        .playground(Playground::new().enabled(false))
        .headless_runtime((640.0, 480.0), Env::new(false, 1.0));
    assert_eq!(window_size_for_stage(&disabled, (840.0, 900.0)), None);
}
