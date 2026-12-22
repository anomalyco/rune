//! Comprehensive unit, hit-geometry, fail-closed, and headless GPU pixel-parity tests for
//! declarative vertical native `ScrollBarStyle::native` inside `PoseOnly` retained scrolling.

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use rune::present::{PopulatedRange, PoseRejectReason, RetainedLayerId, RetainedLayerSpec, ScrollConfig};
use rune::{
    Color, Cx, Direction, El, Env, GesturePhase, Pick, Runtime, ScrollPos, ScrollSource, ScrollSpec, TextStyle,
    WheelEvent, col, el, row, text,
};

use super::*;
use crate::Kit;

const WINDOW_BG: Color = Color { r: 0.07, g: 0.09, b: 0.12, a: 1.0 };
const VIEWPORT_BG: Color = Color { r: 0.12, g: 0.15, b: 0.20, a: 1.0 };
const VIEWPORT_BORDER: Color = Color { r: 0.28, g: 0.34, b: 0.44, a: 1.0 };
const ROW_EVEN: Color = Color { r: 0.17, g: 0.22, b: 0.30, a: 1.0 };
const ROW_ODD: Color = Color { r: 0.14, g: 0.18, b: 0.25, a: 1.0 };
const THUMB_REST: Color = Color { r: 0.58, g: 0.66, b: 0.78, a: 0.85 };
const THUMB_HOVER: Color = Color { r: 0.86, g: 0.91, b: 0.98, a: 0.95 };

fn long_html_paragraph() -> String {
    (0..55)
        .map(|i| {
            format!(
                "Section {i:02}: Declarative vertical native scrollbar keeps 16B pose projection and thumb pixels locked."
            )
        })
        .collect::<Vec<_>>()
        .join(" ")
}

#[derive(Clone)]
struct NativeHtmlState {
    views: Rc<Cell<u64>>,
    bar: Rc<RefCell<Option<Rc<Bar>>>>,
    clicks: Vec<usize>,
    paragraph: String,
    style: ScrollBarStyle,
    dir: Direction,
    retained: bool,
}

impl NativeHtmlState {
    fn new(style: ScrollBarStyle, dir: Direction, retained: bool) -> Self {
        Self {
            views: Rc::new(Cell::new(0)),
            bar: Rc::new(RefCell::new(None)),
            clicks: Vec::new(),
            paragraph: long_html_paragraph(),
            style,
            dir,
            retained,
        }
    }
}

fn native_html_view(s: &NativeHtmlState, _: &mut Cx<NativeHtmlState>) -> El {
    s.views.set(s.views.get() + 1);
    *s.bar.borrow_mut() = Some(kept("#0/html-scroller-scroll-area"));
    let rows = (0..28usize).map(|i| {
        let bg = if i % 2 == 0 { ROW_EVEN } else { ROW_ODD };
        row()
            .key(format!("html-row-{i}"))
            .w_full()
            .h(28.0)
            .fill(bg)
            .items_center()
            .child(text(format!("Block #{i:02}")).font(TextStyle::new(12.0, 400.0)).color(Color::WHITE).grow(1.0))
            .child(
                el().key(format!("edge-btn-{i}"))
                    .size(20.0, 20.0)
                    .fill(VIEWPORT_BORDER)
                    .on_press(move |st: &mut NativeHtmlState| st.clicks.push(i)),
            )
    });

    let mut scroller = col()
        .key("html-scroller")
        .absolute(20.0, 20.0)
        .size(240.0, 160.0)
        .fill(VIEWPORT_BG)
        .border(2.0, VIEWPORT_BORDER)
        .padding(6.0)
        .scroll(ScrollSpec { stick_bottom: false })
        .child(
            col()
                .w_full()
                .gap(4.0)
                .child(
                    text(s.paragraph.clone())
                        .key("html-body")
                        .font(TextStyle::new(12.0, 400.0))
                        .color(Color::WHITE)
                        .w_full()
                        .wrap(),
                )
                .children(rows),
        );

    if s.retained {
        let spec = RetainedLayerSpec::new(RetainedLayerId(1))
            .with_scroll(ScrollConfig::vertical(PopulatedRange::vertical(0.0, 4_000.0), 0.0));
        scroller = scroller.retained_layer(spec);
    }

    el().w_full().h_full().dir(s.dir).fill(WINDOW_BG).child(scroller.scroll_bar_styled(s.style))
}

fn find_rect<S>(rt: &Runtime<S>, key: &str) -> [f32; 4] {
    rt.elements()
        .into_iter()
        .find(|e| e.key.as_deref() == Some(key))
        .unwrap_or_else(|| panic!("missing element {key:?}"))
        .rect
}

fn scrolled_y<S>(rt: &Runtime<S>) -> f32 {
    let es = rt.elements();
    let vp = es.iter().position(|e| e.key.as_deref() == Some("html-scroller")).expect("html-scroller");
    es.iter().find(|c| c.parent == Some(vp)).expect("scroller child").scrolled[1]
}

#[test] #[ignore = "PoseOnly subsystem removed in EG1-PR8a-1; follow-up cleanup in PR 8a-2"]
fn pose_only_scroll_updates_same_frame_thumb_press_track_page_and_thumb_only_hit_targets() {
    let (vp_w, vp_h) = (280.0f32, 200.0f32);
    let target_px = [280u32, 200u32];

    // 1. Standard `ScrollBarStyle::native(...).inside()` in both LTR and RTL:
    //    - Scroll deep via `PoseOnly` without view rebuilds.
    //    - Pressing old top-of-track coordinates pages upward instead of grabbing a stale thumb.
    //    - Pressing the new visual thumb coordinates immediately grabs and drags with zero jump.
    for dir in [Direction::Ltr, Direction::Rtl] {
        let style = ScrollBarStyle::native(THUMB_REST, THUMB_HOVER).inside().device_pixels(1.0);
        let mut rt =
            Runtime::new(NativeHtmlState::new(style, dir, true), native_html_view, (vp_w, vp_h), Env::new(true, 1.0));
        rt.check_live_only(false);
        let _ = rt.frame(0.0);

        let mut ref_rt =
            Runtime::new(NativeHtmlState::new(style, dir, false), native_html_view, (vp_w, vp_h), Env::new(true, 1.0));
        ref_rt.check_live_only(false);
        let _ = ref_rt.frame(0.0);

        // Reveal area-hovered native overlay bar on both runtimes.
        rt.pointer_move(120.0, 100.0);
        let _ = rt.frame(1.0 / 60.0);
        ref_rt.pointer_move(120.0, 100.0);
        let _ = ref_rt.frame(1.0 / 60.0);

        let initial_thumb = find_rect(&rt, "thumb");
        assert!(initial_thumb[3] > 10.0, "thumb visible once pointer enters area");

        let _ = rt.present_arm_pose_headless(target_px).expect("revealed vertical native bar must arm PoseOnly");
        let views_before = rt.state.views.get();

        for (step, dy) in [-260.0f32, -340.0].into_iter().enumerate() {
            let phase = if step == 0 { GesturePhase::Began } else { GesturePhase::Moved };
            rt.wheel_event(WheelEvent::new(0.0, dy).at(120.0, 100.0).phase(phase).precise(true).notch(false));
            let plan = rt.present_step_pose_headless(target_px).expect("wheel inside coverage must step PoseOnly");
            assert_eq!(plan.chrome_count, 1);

            ref_rt.wheel_event(WheelEvent::new(0.0, dy).at(120.0, 100.0).phase(phase).precise(true).notch(false));
            let _ = ref_rt.frame(1.0 / 60.0);
        }
        assert_eq!(rt.state.views.get(), views_before, "0 view rebuilds");

        let moved_thumb = find_rect(&rt, "thumb");
        let ref_thumb = find_rect(&ref_rt, "thumb");
        for axis in 0..4 {
            assert!(
                (moved_thumb[axis] - ref_thumb[axis]).abs() < 0.05,
                "dir={dir:?} axis={axis}: PoseOnly thumb rect {moved_thumb:?} != ref {ref_thumb:?}"
            );
        }
        assert!(
            moved_thumb[1] > initial_thumb[1] + 20.0,
            "thumb moved down past initial slot ({initial_thumb:?} -> {moved_thumb:?})"
        );

        // Immediately grab the thumb at its NEW visual centre without an intervening full frame,
        // drag +28 pt downward, and compare against `ref_rt` doing the identical gesture!
        let grab_x = moved_thumb[0] + moved_thumb[2] * 0.5;
        let grab_y = moved_thumb[1] + moved_thumb[3] * 0.5;
        rt.pointer_move(grab_x, grab_y);
        rt.pointer_down(grab_x, grab_y);
        let _ = rt.frame(1.0 / 60.0);
        assert!(
            (scrolled_y(&rt) - 600.0).abs() < 0.5,
            "grabbing thumb at its visual centre must not jump or page (got {})",
            scrolled_y(&rt)
        );
        rt.pointer_move(grab_x, grab_y + 28.0);
        let _ = rt.frame(1.0 / 60.0);
        rt.pointer_up(grab_x, grab_y + 28.0);
        let _ = rt.frame(1.0 / 60.0);

        ref_rt.pointer_move(grab_x, grab_y);
        ref_rt.pointer_down(grab_x, grab_y);
        let _ = ref_rt.frame(1.0 / 60.0);
        ref_rt.pointer_move(grab_x, grab_y + 28.0);
        let _ = ref_rt.frame(1.0 / 60.0);
        ref_rt.pointer_up(grab_x, grab_y + 28.0);
        let _ = ref_rt.frame(1.0 / 60.0);

        assert!(
            (scrolled_y(&rt) - scrolled_y(&ref_rt)).abs() < 0.05,
            "dir={dir:?}: post-PoseOnly thumb drag offset {} must match plain reference {}",
            scrolled_y(&rt),
            scrolled_y(&ref_rt)
        );
        assert!(scrolled_y(&rt) > 660.0, "dragging thumb scrolled content further down");

        // Re-arm at current scrolled offset, scroll further in PoseOnly, then click the OLD
        // top-of-track coordinate (`initial_thumb` centre): must PAGE UPWARD, never grab a ghost!
        let _ = rt.present_arm_pose_headless(target_px).expect("re-arm mid-document");
        rt.wheel_event(
            WheelEvent::new(0.0, -60.0).at(120.0, 100.0).phase(GesturePhase::Began).precise(true).notch(false),
        );
        let _ = rt.present_step_pose_headless(target_px).unwrap();
        let before_page = rt.present_latest_frame().unwrap().layer(RetainedLayerId(1)).unwrap().scroll_offset.y;
        let old_top_y = initial_thumb[1] + 4.0;
        rt.pointer_move(grab_x, old_top_y);
        rt.pointer_down(grab_x, old_top_y);
        rt.pointer_up(grab_x, old_top_y);
        let _ = rt.frame(1.0 / 60.0);
        assert!(
            scrolled_y(&rt) < before_page - 100.0,
            "dir={dir:?}: clicking old top-of-track position must page upward ({before_page} -> {})",
            scrolled_y(&rt)
        );
    }

    // 2. `.thumb_only()` native overlay bar: moving hit target & `overlay_occluders` follow
    //    `PoseOnly` synchronously so old thumb space passes clicks through while new thumb grabs!
    let thumb_only_style = ScrollBarStyle::native(THUMB_REST, THUMB_HOVER).inside().thumb_only();
    let mut rt_to = Runtime::new(
        NativeHtmlState::new(thumb_only_style, Direction::Ltr, true),
        native_html_view,
        (vp_w, vp_h),
        Env::new(true, 1.0),
    );
    rt_to.check_live_only(false);
    let _ = rt_to.frame(0.0);
    rt_to.pointer_move(120.0, 100.0);
    let _ = rt_to.frame(1.0 / 60.0);

    let thumb0 = find_rect(&rt_to, "thumb");
    let tx = thumb0[0] + thumb0[2] * 0.5;
    let old_y = thumb0[1] + 4.0;
    assert_eq!(
        rt_to
            .element_at_with(tx, old_y, Pick::new().interactive(true))
            .and_then(|p| p.key().map(str::to_owned))
            .as_deref(),
        Some("press-strip"),
        "before scroll, old_y hits thumb_only press-strip"
    );

    let _ = rt_to.present_arm_pose_headless(target_px).unwrap();
    let max_scroll = rt_to.state.bar.borrow().as_ref().expect("bar").pos.get().max[1];
    let travel = (find_rect(&rt_to, "scroll-bar")[3] - thumb0[3]).max(1.0);
    let need_scroll = ((thumb0[3] + 12.0) / travel * max_scroll).ceil().min(max_scroll);
    let steps = ((need_scroll / 400.0).ceil() as usize).max(1);
    let step_dy = need_scroll / steps as f32;
    for step in 0..steps {
        let phase = if step == 0 { GesturePhase::Began } else { GesturePhase::Moved };
        rt_to.wheel_event(
            WheelEvent::new(0.0, -step_dy).at(120.0, 100.0).phase(phase).precise(true).notch(false),
        );
        let _ = rt_to.present_step_pose_headless(target_px).unwrap();
    }

    let thumb1 = find_rect(&rt_to, "thumb");
    assert!(thumb1[1] > thumb0[1] + thumb0[3] + 8.0);
    assert_ne!(
        rt_to
            .element_at_with(tx, old_y, Pick::new().interactive(true))
            .and_then(|p| p.key().map(str::to_owned))
            .as_deref(),
        Some("press-strip"),
        "after PoseOnly scroll, old thumb position must no longer hit press-strip"
    );
    let new_y = thumb1[1] + thumb1[3] * 0.5;
    assert_eq!(
        rt_to
            .element_at_with(tx, new_y, Pick::new().interactive(true))
            .and_then(|p| p.key().map(str::to_owned))
            .as_deref(),
        Some("press-strip"),
        "after PoseOnly scroll, new visual thumb position hits press-strip immediately"
    );
}

#[test] #[ignore = "PoseOnly subsystem removed in EG1-PR8a-1; follow-up cleanup in PR 8a-2"]
fn fail_closed_rejection_for_hidden_overlay_custom_observer_and_non_native_styles() {
    let (vp_w, vp_h) = (280.0f32, 200.0f32);
    let target_px = [280u32, 200u32];
    let k = Kit::neutral(true);

    // 1. Unrevealed native overlay bar (`Phase::Hidden`, 0 painted thumb slots) rejects fail-closed!
    let native_inside = ScrollBarStyle::native(THUMB_REST, THUMB_HOVER).inside();
    let mut hidden_rt = Runtime::new(
        NativeHtmlState::new(native_inside, Direction::Ltr, true),
        native_html_view,
        (vp_w, vp_h),
        Env::new(true, 1.0),
    );
    let _ = hidden_rt.frame(0.0);
    assert_eq!(
        hidden_rt.present_arm_pose_headless(target_px),
        Err(PoseRejectReason::UnsupportedSubtree),
        "hidden overlay bar with no painted thumb slot must reject PoseOnly fail-closed"
    );

    // 2. Non-native styles (arrows, springs, timed holds, animated fades, track fill/border,
    //    horizontal, 2-axis) all reject fail-closed!
    let non_native_styles = [
        ("from_kit", ScrollBarStyle::from_kit(&k).always_visible()),
        ("menu_scroll", ScrollBarStyle::menu_scroll(THUMB_REST, THUMB_HOVER)),
        ("windows_arrows", ScrollBarStyle::windows(&k)),
        ("track_fill", ScrollBarStyle::native(THUMB_REST, THUMB_HOVER).inside().always_visible().track(ROW_EVEN)),
        (
            "track_border",
            ScrollBarStyle::native(THUMB_REST, THUMB_HOVER)
                .inside()
                .always_visible()
                .track_border(1.0, VIEWPORT_BORDER),
        ),
        ("unrevealed_hover_target", ScrollBarStyle::native(THUMB_REST, THUMB_HOVER).inside().hover_target()),
    ];
    for (label, style) in non_native_styles {
        let mut rt = Runtime::new(
            NativeHtmlState::new(style, Direction::Ltr, true),
            native_html_view,
            (vp_w, vp_h),
            Env::new(true, 1.0),
        );
        let _ = rt.frame(0.0);
        rt.pointer_move(120.0, 100.0);
        let _ = rt.frame(1.0 / 60.0);
        assert_eq!(
            rt.present_arm_pose_headless(target_px),
            Err(PoseRejectReason::UnsupportedSubtree),
            "non-native style {label:?} must reject PoseOnly fail-closed"
        );
    }

    // 3. Horizontal & 2-axis `scroll_bars_xy_styled` reject fail-closed!
    fn xy_view(_: &(), _: &mut Cx<()>) -> El {
        let s = ScrollBarStyle::native(THUMB_REST, THUMB_HOVER).inside().always_visible();
        let spec = RetainedLayerSpec::new(RetainedLayerId(1))
            .with_scroll(ScrollConfig::vertical(PopulatedRange::vertical(0.0, 800.0), 0.0));
        el().w_full().h_full().child(
            col()
                .key("xy")
                .size(200.0, 150.0)
                .scroll_xy()
                .child(el().size(600.0, 800.0).fill(ROW_EVEN))
                .retained_layer(spec)
                .scroll_bars_xy_styled(s, s.horizontal()),
        )
    }
    let mut rt_xy = Runtime::new((), xy_view, (240.0, 180.0), Env::new(true, 1.0));
    let _ = rt_xy.frame(0.0);
    assert_eq!(rt_xy.present_arm_pose_headless([240, 180]), Err(PoseRejectReason::UnsupportedSubtree));

    // 4. Arbitrary user `on_scroll_offset` composed with `ScrollBarStyle::native` rejects `PoseOnly`
    //    AND preserves canonical delivery order (user observer BEFORE scrollbar follow) + source!
    #[derive(Clone)]
    struct ObsState {
        log: Rc<RefCell<Vec<(f32, ScrollSource, f32)>>>,
        bar: Rc<RefCell<Option<Rc<Bar>>>>,
    }
    fn obs_view(s: &ObsState, _: &mut Cx<ObsState>) -> El {
        let log = s.log.clone();
        let bar = kept("#0/obs-scroll-scroll-area");
        *s.bar.borrow_mut() = Some(bar.clone());
        let spec = RetainedLayerSpec::new(RetainedLayerId(1))
            .with_scroll(ScrollConfig::vertical(PopulatedRange::vertical(0.0, 800.0), 0.0));
        let style = ScrollBarStyle::native(THUMB_REST, THUMB_HOVER).inside().always_visible();
        el().w_full().h_full().child(
            col()
                .key("obs-scroll")
                .size(200.0, 120.0)
                .scroll(ScrollSpec { stick_bottom: false })
                .on_scroll_offset(move |pos: ScrollPos| {
                    // Snapshot the bar's `slot` live Y *inside* the user callback: because user
                    // `on_scroll_offset` runs BEFORE kit scroll chrome, `slot_y` still holds the
                    // previous frame's thumb top!
                    let bar_y = bar.slot.get()[1];
                    log.borrow_mut().push((pos.offset[1], pos.source, bar_y));
                })
                .child(el().size(180.0, 600.0).fill(ROW_EVEN))
                .retained_layer(spec)
                .scroll_bar_styled(style),
        )
    }
    let log = Rc::new(RefCell::new(Vec::new()));
    let bar_cell = Rc::new(RefCell::new(None));
    let mut rt_obs = Runtime::new(
        ObsState { log: log.clone(), bar: bar_cell.clone() },
        obs_view,
        (220.0, 140.0),
        Env::new(true, 1.0),
    );
    let _ = rt_obs.frame(0.0);
    assert_eq!(
        rt_obs.present_arm_pose_headless([220, 140]),
        Err(PoseRejectReason::UnsupportedSubtree),
        "user on_scroll_offset must veto PoseOnly even when paired with a certified native bar"
    );
    let bar = bar_cell.borrow().clone().expect("obs bar");
    let slot_before = bar.slot.get()[1];
    rt_obs.wheel(80.0, 60.0, -60.0);
    let _ = rt_obs.frame(1.0 / 60.0);
    let slot_after = bar.slot.get()[1];
    let entries = log.borrow();
    let &(off_y, src, seen_bar_y) = entries.last().expect("observer fired");
    assert_eq!(off_y, 60.0);
    assert_eq!(src, ScrollSource::Direct);
    assert_eq!(seen_bar_y, slot_before, "user observer must run strictly BEFORE kit chrome updates bar.slot");
    assert!(slot_after > slot_before, "kit chrome updated bar.slot right after user observer");
}

#[test] #[ignore = "PoseOnly subsystem removed in EG1-PR8a-1; follow-up cleanup in PR 8a-2"]
fn scroll_view_and_hover_target_certify_once_settled_advance_hold_and_fade_out_at_deadline() {
    #[derive(Clone)]
    struct TimelineState {
        views: Rc<Cell<u64>>,
        targeted: bool,
        fill_vp: bool,
    }

    fn timeline_view(s: &TimelineState, _: &mut Cx<TimelineState>) -> El {
        s.views.set(s.views.get() + 1);
        let k = Kit::neutral(true);
        let mut style = ScrollBarStyle::scroll_view(&k);
        if s.targeted {
            style = style.hover_target();
        }
        let rows = (0..32usize).map(|i| {
            el().key(format!("tl-row-{i}")).w_full().h(28.0).fill(if i % 2 == 0 { ROW_EVEN } else { ROW_ODD })
        });
        let spec = RetainedLayerSpec::new(RetainedLayerId(1))
            .with_scroll(ScrollConfig::vertical(PopulatedRange::vertical(0.0, 960.0), 0.0));
        let scroller = col()
            .key("tl-scroll")
            .w_full()
            .h_full()
            .scroll(ScrollSpec { stick_bottom: false })
            .children(rows)
            .retained_layer(spec);
        let scroller = if s.fill_vp { style.fill_viewport(scroller) } else { scroller.scroll_bar_styled(style) };

        let mut pane = col().key("tl-pane").absolute(20.0, 20.0).size(220.0, 160.0).fill(VIEWPORT_BG).child(scroller);
        if s.targeted {
            pane = pane.scroll_bar_hover("tl-scroll");
        }
        el().w_full().h_full().fill(WINDOW_BG).child(pane)
    }

    let bar_opacity = |rt: &Runtime<TimelineState>| {
        rt.elements().into_iter().find(|e| e.key.as_deref() == Some("scroll-bar")).expect("scroll-bar").opacity
    };

    for (targeted, fill_vp) in [(false, false), (true, false), (true, true)] {
        let mut rt = Runtime::new(
            TimelineState { views: Rc::new(Cell::new(0)), targeted, fill_vp },
            timeline_view,
            (280.0, 220.0),
            Env::new(true, 1.0),
        );
        rt.check_live_only(false);
        let _ = rt.frame(0.0);
        let _ = rt.frame(1.0 / 60.0);
        assert_eq!(bar_opacity(&rt), 0.0, "targeted={targeted}: hidden at rest");
        assert_eq!(
            rt.present_arm_pose_headless([280, 220]),
            Err(PoseRejectReason::UnsupportedSubtree),
            "targeted={targeted}: unrevealed scroll_view bar must reject PoseOnly"
        );

        rt.pointer_move(100.0, 100.0);
        let _ = rt.frame(1.0 / 60.0);
        let mid_op = bar_opacity(&rt);
        assert!(mid_op > 0.001 && mid_op < 0.999, "targeted={targeted}: mid-CSS_FADE opacity {mid_op}");
        let mid_arm = rt
            .present_arm_pose_headless([280, 220])
            .expect("mid-CSS_FADE scroll_view bar must admit PoseOnly without veto");
        assert_eq!(mid_arm.chrome_count, 1);
        assert!((mid_arm.chrome[0].instance.params[3] - mid_op).abs() < 1e-3);
        rt.wheel_event(WheelEvent::new(0.0, -20.0).at(100.0, 100.0).precise(true).notch(false));
        let mid_step = rt
            .present_step_pose_headless([280, 220])
            .expect("mid-CSS_FADE scroll_view bar must step PoseOnly with thumb alpha + rect parity");
        assert_eq!(mid_step.chrome_count, 1);
        assert!(mid_step.chrome[0].instance.rect[1] > mid_arm.chrome[0].instance.rect[1]);
        assert!(mid_step.chrome[0].instance.params[3] > mid_op);
        assert!((mid_step.chrome[0].instance.params[3] - bar_opacity(&rt)).abs() < 1e-3);
        assert!(mid_step.chrome[0].instance.fill[3] > mid_arm.chrome[0].instance.fill[3]);

        for _ in 0..24 {
            let _ = rt.frame(1.0 / 60.0);
        }
        assert!(bar_opacity(&rt) > 0.999);

        let arm_plan = rt
            .present_arm_pose_headless([280, 220])
            .expect("settled scroll_view bar (including hover_target) must arm PoseOnly");
        assert_eq!(arm_plan.chrome_count, 1);

        let thumb0 = find_rect(&rt, "thumb");
        let views0 = rt.state.views.get();
        let mut cur_clock = 26.0 / 60.0 + 1.0 / 120.0;

        rt.wheel_event(
            WheelEvent::new(0.0, -90.0).at(100.0, 100.0).phase(GesturePhase::Began).precise(true).notch(false),
        );
        let _ = rt.present_step_pose_headless([280, 220]).unwrap();
        cur_clock += 1.0 / 120.0;
        rt.wheel_event(
            WheelEvent::new(0.0, 0.0).at(100.0, 100.0).phase(GesturePhase::Ended).precise(true).notch(false),
        );
        match rt.present_step_pose_headless([280, 220]) {
            Ok(_) => cur_clock += 1.0 / 120.0,
            Err(PoseRejectReason::NoArmedLayer) => {}
            Err(reason) => panic!("unexpected PoseOnly rejection on 0-delta GesturePhase::Ended: {reason:?}"),
        }
        rt.wheel_event(WheelEvent::new(0.0, -110.0).at(100.0, 100.0).precise(false).notch(true));
        let mut last_changed_clock = cur_clock;
        let mut prev_thumb_y = find_rect(&rt, "thumb")[1];
        for _ in 0..30 {
            let Ok(plan_n) = rt.present_step_pose_headless([280, 220]) else {
                break;
            };
            cur_clock += 1.0 / 120.0;
            assert_eq!(plan_n.chrome_count, 1);
            let ty = find_rect(&rt, "thumb")[1];
            if (ty - prev_thumb_y).abs() > 1e-5 {
                prev_thumb_y = ty;
                last_changed_clock = cur_clock;
            }
        }
        assert_eq!(rt.state.views.get(), views0, "0 view rebuilds");

        let thumb1 = find_rect(&rt, "thumb");
        assert!(
            thumb1[1] > thumb0[1] + 20.0,
            "targeted={targeted}: thumb moved down in PoseOnly ({thumb0:?} -> {thumb1:?})"
        );
        let hit_key = rt
            .element_at_with(thumb1[0] + thumb1[2] * 0.5, thumb1[1] + thumb1[3] * 0.5, Pick::new().interactive(true))
            .and_then(|p| p.key().map(str::to_owned));
        assert!(
            matches!(hit_key.as_deref(), Some("press-hover" | "press-strip")),
            "targeted={targeted}: moved thumb must hit overlay drag target, got {hit_key:?}"
        );

        rt.pointer_move(5.0, 5.0);
        let _ = rt.frame(0.20);
        assert!(
            bar_opacity(&rt) > 0.99,
            "targeted={targeted}: thumb must remain held at opacity 1.0 during remaining 800 ms post-PoseOnly hold"
        );
        let wake = rt.wake_deadline().expect("fade-out wake must be scheduled at hold_until");
        assert!(
            (wake - (last_changed_clock + 0.80)).abs() < 0.05,
            "targeted={targeted}: wake deadline {wake} must target hold_until {}",
            last_changed_clock + 0.80
        );

        for _ in 0..60 {
            let _ = rt.frame(1.0 / 60.0);
        }
        assert_eq!(bar_opacity(&rt), 0.0, "targeted={targeted}: scroll_view bar must fade out to 0.0 after hold_until");
    }
}

#[test] #[ignore = "PoseOnly subsystem removed in EG1-PR8a-1; follow-up cleanup in PR 8a-2"]
fn unrevealed_held_scrolled_scroll_view_bar_survives_hand_hold_frame_and_fades_at_800ms() {
    #[derive(Clone)]
    struct HoldState {
        views: Rc<Cell<u64>>,
        bar: Rc<RefCell<Option<Rc<Bar>>>>,
    }

    fn hold_view(s: &HoldState, _: &mut Cx<HoldState>) -> El {
        s.views.set(s.views.get() + 1);
        *s.bar.borrow_mut() = Some(kept("#0/hs-pane/hs-scroll-scroll-area"));
        let k = Kit::neutral(true);
        let style = ScrollBarStyle::scroll_view(&k).hover_target();
        let rows = (0..32usize).map(|i| {
            el().key(format!("hs-row-{i}")).w_full().h(28.0).fill(if i % 2 == 0 { ROW_EVEN } else { ROW_ODD })
        });
        let spec = RetainedLayerSpec::new(RetainedLayerId(1))
            .with_scroll(ScrollConfig::vertical(PopulatedRange::vertical(0.0, 960.0), 0.0));
        let scroller = style.fill_viewport(
            col()
                .key("hs-scroll")
                .w_full()
                .h_full()
                .scroll(ScrollSpec { stick_bottom: false })
                .children(rows)
                .retained_layer(spec),
        );
        el().w_full().h_full().fill(WINDOW_BG).child(
            col()
                .key("hs-pane")
                .absolute(20.0, 20.0)
                .size(220.0, 160.0)
                .fill(VIEWPORT_BG)
                .scroll_bar_hover("hs-scroll")
                .child(scroller),
        )
    }

    let bar_opacity = |rt: &Runtime<HoldState>| {
        rt.elements().into_iter().find(|e| e.key.as_deref() == Some("scroll-bar")).expect("scroll-bar").opacity
    };

    let bar_cell = Rc::new(RefCell::new(None));
    let mut rt = Runtime::new(
        HoldState { views: Rc::new(Cell::new(0)), bar: bar_cell.clone() },
        hold_view,
        (280.0, 220.0),
        Env::new(true, 1.0),
    );
    rt.check_live_only(false);
    let _ = rt.frame(0.0);
    rt.pointer_move(100.0, 100.0);
    for _ in 0..25 {
        let _ = rt.frame(1.0 / 60.0);
    }
    assert!(bar_opacity(&rt) > 0.999);

    let _ = rt.present_arm_pose_headless([280, 220]).expect("settled scroll_view bar must arm");
    rt.wheel_event(WheelEvent::new(0.0, -96.0).at(100.0, 100.0).precise(false).notch(true));
    let mut clock_s = 25.0 / 60.0;
    for _ in 0..10 {
        let _ = rt.present_step_pose_headless([280, 220]).expect("WheelEase step in PoseOnly");
        clock_s += 1.0 / 120.0;
    }

    // Simulate an unrevealed `Phase::HeldScrolled { hold_until: clock_s + 0.80 }` bar entering the
    // 100 ms `HAND_HOLD` Full frame without any new pointer-leave event on that frame (so
    // `try_skip_idle_build` / `step_motion` must preserve `post_pose_hold_wake_at`!).
    let bar = bar_cell.borrow().clone().expect("hold bar");
    bar.target.set(false);
    bar.inside.set(false);
    assert!(!bar.revealed(), "bar is now unrevealed while still in Phase::HeldScrolled");

    // Advance past remaining WheelEase (`0.14 s`, arming `HAND_HOLD`), fire the 100 ms `HAND_HOLD`
    // Full frame (`0.11 s`), then step an idle `0.05 s` frame hitting `try_skip_idle_build(true)`.
    let _ = rt.frame(0.14);
    clock_s += 0.14;
    let _ = rt.frame(0.11);
    clock_s += 0.11;
    let _ = rt.frame(0.05);
    clock_s += 0.05;
    assert!(
        bar_opacity(&rt) > 0.99,
        "thumb must stay visible at opacity 1.0 after the 100 ms HAND_HOLD frame while hold_until is pending"
    );
    let wake = rt
        .wake_deadline()
        .expect("100 ms HAND_HOLD and idle-skip frames must NOT drop the 800 ms post-PoseOnly hold_until wake");
    assert!(
        wake > clock_s + 0.45 && wake < clock_s + 0.85,
        "wake_deadline {wake} must target ~800 ms hold_until (now={clock_s})"
    );

    // Advance just past the reported `wake_deadline()` so `poll_expired_pose_hold` transitions
    // straight to `Phase::Hidden` + `Opacity::Set(0.0)` (`200 ms` `CSS_FADE`), NOT a second hold!
    let _ = rt.frame((wake - clock_s).max(0.0) + 0.02);
    let _ = rt.frame(0.08);
    let mid_opacity = bar_opacity(&rt);
    assert!(
        mid_opacity > 0.01 && mid_opacity < 0.99,
        "at +80 ms after hold_until, bar must be mid-200 ms CSS_FADE (not stuck in a second 800 ms pulse): {mid_opacity}"
    );
    for _ in 0..24 {
        let _ = rt.frame(1.0 / 60.0);
    }
    assert_eq!(bar_opacity(&rt), 0.0, "bar must complete fade-out to 0.0 after 200 ms CSS_FADE");
}

#[test] #[ignore = "PoseOnly subsystem removed in EG1-PR8a-1; follow-up cleanup in PR 8a-2"]
fn custom_hold_fade_and_min_thumb_ratio_certification_and_pose_parity() {
    use std::time::Duration;

    use rune::{Anim, AnimExt, Curve, Easing, Spring};

    let k = Kit::neutral(true);
    let native = ScrollBarStyle::native(THUMB_REST, THUMB_HOVER).inside();

    // Zero-delay instant curves stay certified for instant native PoseOnly; delayed leave or timed
    // curves reject fail-closed unless on a scroll_view pill.
    assert!(native.fade(Spring::NONE, Curve::tween(0.0, Easing::Linear)).is_certified_vertical_native());
    assert!(native.fade(Curve::tween(-0.1, Easing::EASE), Anim::INSTANT).is_certified_vertical_native());
    assert!(native.fade(Anim::INSTANT.delay(0.1), Anim::INSTANT).is_certified_vertical_native());
    assert!(!native.fade(Anim::INSTANT, Anim::INSTANT.delay(0.1)).is_certified_vertical_native());
    assert!(!native.fade(Curve::tween(0.2, Easing::EASE), Anim::INSTANT).is_certified_vertical_native());
    assert!(!native.hold(Duration::from_millis(300)).is_certified_vertical_native());
    assert!(
        ScrollBarStyle::scroll_view(&k)
            .hold(Duration::from_millis(300))
            .fade(Curve::tween(0.05, Easing::Linear), Curve::tween(0.10, Easing::Linear))
            .is_certified_vertical_native()
    );

    // 1. Native vertical PoseOnly + min_thumb_ratio(0.35): effective min_thumb matches full-frame
    //    bar geometry and vertical_thumb_metrics (captured inside the runtime's companion scope).
    let (vp_w, vp_h) = (280.0f32, 200.0f32);
    let target_px = [280u32, 200u32];
    let ratio_style = native.always_visible().min_thumb_ratio(0.35);
    let mut rt = Runtime::new(
        NativeHtmlState::new(ratio_style, Direction::Ltr, true),
        native_html_view,
        (vp_w, vp_h),
        Env::new(true, 1.0),
    );
    rt.check_live_only(false);
    let _ = rt.frame(0.0);

    let track_len = find_rect(&rt, "scroll-bar")[3];
    let expected_min_thumb = (track_len * 0.35).max(32.0);
    let expected_drawn_h = expected_min_thumb - 4.0; // NATIVE_TRACK clear border = 2.0 on each end
    assert!(
        (find_rect(&rt, "thumb")[3] - expected_drawn_h).abs() < 0.02,
        "ratio thumb height matches expected {expected_drawn_h}"
    );
    let bar = rt.state.bar.borrow().clone().expect("bar captured inside runtime companion scope");
    let driver = super::pose_chrome::driver(bar, false);
    let metrics = driver.vertical_thumb_metrics(0.0).expect("vertical_thumb_metrics");
    assert!((metrics.0 - expected_min_thumb).abs() < 1e-3, "vertical_thumb_metrics uses min_thumb_for(track_len)");
    let snap = driver.snapshot_vertical_native(0.0).expect("snapshot_vertical_native");
    assert!((snap.spec.min_thumb - expected_min_thumb).abs() < 1e-3, "snapshot uses min_thumb_for(track_len)");

    let mut ref_rt = Runtime::new(
        NativeHtmlState::new(ratio_style, Direction::Ltr, false),
        native_html_view,
        (vp_w, vp_h),
        Env::new(true, 1.0),
    );
    ref_rt.check_live_only(false);
    let _ = ref_rt.frame(0.0);

    let arm = rt.present_arm_pose_headless(target_px).expect("ratio native bar arms PoseOnly");
    assert_eq!(arm.chrome_count, 1);
    let wheel = WheelEvent::new(0.0, -180.0).at(110.0, 95.0).phase(GesturePhase::Began).precise(true).notch(false);
    rt.wheel_event(wheel);
    let _ = rt.present_step_pose_headless(target_px).expect("ratio bar steps PoseOnly");
    ref_rt.wheel_event(wheel);
    let _ = ref_rt.frame(1.0 / 60.0);
    let (pose_thumb, ref_thumb) = (find_rect(&rt, "thumb"), find_rect(&ref_rt, "thumb"));
    for i in 0..4 {
        assert!((pose_thumb[i] - ref_thumb[i]).abs() < 0.02, "thumb[{i}] diverged: {pose_thumb:?} vs {ref_thumb:?}");
    }

    // 2. Custom hold (300 ms) + fade on ScrollBarStyle::scroll_view advances PoseOnly hold_until by
    //    300 ms (not hardcoded 800 ms) and completes fade-out cleanly.
    let custom_sv = ScrollBarStyle::scroll_view(&k)
        .hold(Duration::from_millis(300))
        .fade(Curve::tween(0.05, Easing::Linear), Curve::tween(0.10, Easing::Linear));
    let mut sv_rt = Runtime::new(
        NativeHtmlState::new(custom_sv, Direction::Ltr, true),
        native_html_view,
        (vp_w, vp_h),
        Env::new(true, 1.0),
    );
    sv_rt.check_live_only(false);
    let _ = sv_rt.frame(0.0);
    sv_rt.pointer_move(110.0, 95.0);
    for _ in 0..8 {
        let _ = sv_rt.frame(1.0 / 60.0);
    }
    let _ = sv_rt.present_arm_pose_headless(target_px).expect("settled custom scroll_view arms PoseOnly");
    sv_rt.wheel_event(
        WheelEvent::new(0.0, -90.0).at(110.0, 95.0).phase(GesturePhase::Began).precise(true).notch(false),
    );
    let _ = sv_rt.present_step_pose_headless(target_px).expect("custom scroll_view steps PoseOnly");
    let step_clock = 8.0 / 60.0;
    sv_rt.pointer_move(2.0, 2.0);
    let _ = sv_rt.frame(0.10);
    let wake = sv_rt.wake_deadline().expect("custom 300 ms hold wake scheduled");
    assert!(
        (wake - (step_clock + 0.30)).abs() < 0.05,
        "wake deadline {wake} must target custom 300 ms hold ({})",
        step_clock + 0.30
    );
    for _ in 0..24 {
        let _ = sv_rt.frame(1.0 / 60.0);
    }
    let op = sv_rt.elements().into_iter().find(|e| e.key.as_deref() == Some("scroll-bar")).unwrap().opacity;
    assert_eq!(op, 0.0, "custom scroll_view bar fades to 0.0 after 300 ms hold + 100 ms leave");
}

#[cfg(not(target_arch = "wasm32"))]
mod gpu_parity {
    use rune::present::{POSE_CHROME_QUAD_BYTES, POSE_PROJECTION_UNIFORM_BYTES};
    use rune::render::{Gpu, OFFSCREEN_FORMAT, Offscreen, Renderer};

    use super::*;

    fn diff_rgba(a: &[u8], b: &[u8]) -> (usize, u8) {
        assert_eq!(a.len(), b.len());
        let mut count = 0usize;
        let mut worst = 0u8;
        for (pa, pb) in a.chunks_exact(4).zip(b.chunks_exact(4)) {
            let d = (0..4).map(|c| pa[c].abs_diff(pb[c])).max().unwrap_or(0);
            if d > 0 {
                count += 1;
                worst = worst.max(d);
            }
        }
        (count, worst)
    }

    fn render_plain_reference(
        gpu: &Gpu,
        style: ScrollBarStyle,
        scale: f32,
        wheel_steps: &[f32],
    ) -> (Runtime<NativeHtmlState>, Vec<u8>) {
        let (vp_w, vp_h) = (280.0f32, 200.0f32);
        let (px_w, px_h) = ((vp_w * scale).round() as u32, (vp_h * scale).round() as u32);
        let mut ref_rt = Runtime::new(
            NativeHtmlState::new(style, Direction::Ltr, false),
            native_html_view,
            (vp_w, vp_h),
            Env::new(true, scale),
        );
        ref_rt.check_live_only(false);
        ref_rt.set_outline_gliding(false);
        let _ = ref_rt.frame(0.0);
        ref_rt.pointer_move(110.0, 95.0);
        let _ = ref_rt.frame(1.0 / 60.0);
        for (idx, &dy) in wheel_steps.iter().enumerate() {
            ref_rt.wheel_event(
                WheelEvent::new(0.0, dy)
                    .at(110.0, 95.0)
                    .phase(if idx == 0 { GesturePhase::Began } else { GesturePhase::Moved })
                    .precise(true)
                    .notch(false),
            );
            let _ = ref_rt.frame(1.0 / 60.0);
        }
        let mut ref_renderer = Renderer::new(&gpu.device, OFFSCREEN_FORMAT);
        let ref_target = Offscreen::new(&gpu.device, px_w, px_h);
        ref_renderer.render_runtime_to_offscreen(&gpu.device, &gpu.queue, &ref_target, &mut ref_rt);
        let pixels = ref_target.read(&gpu.device);
        (ref_rt, pixels)
    }

    #[test] #[ignore = "PoseOnly subsystem removed in EG1-PR8a-1; follow-up cleanup in PR 8a-2"]
    fn native_inside_scrollbar_pose_only_gpu_pixels_and_thumb_match_plain_reference_across_dpis() {
        let Some(gpu) = Gpu::test_headless() else {
            return;
        };
        let (vp_w, vp_h) = (280.0f32, 200.0f32);

        for scale in [1.0f32, 1.5, 2.0] {
            for snap_device_px in [true, false] {
                let mut style = ScrollBarStyle::native(THUMB_REST, THUMB_HOVER).inside();
                if snap_device_px {
                    style = style.device_pixels(scale);
                }
                let (px_w, px_h) = ((vp_w * scale).round() as u32, (vp_h * scale).round() as u32);

                let mut rt = Runtime::new(
                    NativeHtmlState::new(style, Direction::Ltr, true),
                    native_html_view,
                    (vp_w, vp_h),
                    Env::new(true, scale),
                );
                rt.check_live_only(false);
                let _ = rt.frame(0.0);
                // Pointer enters the scroll area, revealing the native overlay bar (`opacity = 1`).
                rt.pointer_move(110.0, 95.0);
                let _ = rt.frame(1.0 / 60.0);

                let mut renderer = Renderer::new(&gpu.device, OFFSCREEN_FORMAT);
                let target = Offscreen::new(&gpu.device, px_w, px_h);
                let arm_plan = renderer
                    .arm_retained_pose_to_offscreen(&gpu.device, &gpu.queue, &target, &mut rt)
                    .expect("native inside scrollbar must arm GPU pose");
                assert_eq!(arm_plan.chrome_count, 1);
                assert_eq!(
                    renderer.pose_chrome_bytes(),
                    0,
                    "arm draw must not duplicate-upload already resident suffix thumb"
                );
                let arm_px = target.read(&gpu.device);
                let (_, ref0_px) = render_plain_reference(&gpu, style, scale, &[]);
                assert_eq!(
                    diff_rgba(&arm_px, &ref0_px),
                    (0, 0),
                    "scale={scale} snap={snap_device_px}: armed frame 0 diverged from plain full render"
                );

                let views0 = rt.state.views.get();
                let pose_draws0 = renderer.pose_draws();
                let deltas = [-72.0f32, -148.5, -190.25, 125.75, -0.02];
                let mut history: Vec<f32> = Vec::new();
                let mut expected_chrome_writes = 0u64;

                for (step, &dy) in deltas.iter().enumerate() {
                    history.push(dy);
                    rt.wheel_event(
                        WheelEvent::new(0.0, dy)
                            .at(110.0, 95.0)
                            .phase(if step == 0 { GesturePhase::Began } else { GesturePhase::Moved })
                            .precise(true)
                            .notch(false),
                    );
                    let (_plan, submit) = renderer
                        .step_retained_pose_to_offscreen(&gpu.device, &gpu.queue, &target, &mut rt)
                        .expect("wheel inside coverage must step GPU PoseOnly");
                    assert!(submit.wrote_projection);
                    expected_chrome_writes += submit.chrome_quads_written as u64;
                    if snap_device_px && step == 4 {
                        assert_eq!(
                            submit.chrome_quads_written, 0,
                            "scale={scale}: sub-pixel 0.02 pt tick with unchanged truncated thumb must write 0 chrome bytes"
                        );
                    }

                    let pose_px = target.read(&gpu.device);
                    let (_, ref_px) = render_plain_reference(&gpu, style, scale, &history);
                    let (diff_count, max_ch) = diff_rgba(&pose_px, &ref_px);
                    assert_eq!(
                        diff_count, 0,
                        "scale={scale} snap={snap_device_px} step={step}: PoseOnly content+thumb pixels diverged ({diff_count} px, max_ch={max_ch})"
                    );
                }

                assert_eq!(rt.state.views.get(), views0, "0 view rebuilds across PoseOnly scroll");
                assert_eq!(
                    renderer.pose_draws() - pose_draws0,
                    deltas.len() as u64,
                    "every scroll frame executed on GPU PoseOnly draw path"
                );
                let tel = rt.present_pose_telemetry();
                assert_eq!(tel.pose_only_frames, deltas.len() as u64);
                assert_eq!(tel.pose_only_16b_writes, deltas.len() as u64);
                assert_eq!(tel.pose_only_bytes_written, (deltas.len() as u64) * POSE_PROJECTION_UNIFORM_BYTES);
                assert_eq!(tel.pose_chrome_frames, deltas.len() as u64);
                assert_eq!(tel.pose_chrome_quad_writes, expected_chrome_writes);
                assert_eq!(tel.pose_chrome_bytes_written, expected_chrome_writes * POSE_CHROME_QUAD_BYTES);
                assert_eq!(renderer.pose_chrome_quad_writes(), expected_chrome_writes);
                assert_eq!(renderer.pose_chrome_bytes(), expected_chrome_writes * POSE_CHROME_QUAD_BYTES);

                // Immediately grab and drag the thumb at its new visual location on `rt` and verify
                // full pixel + scroll parity against `ref_rt` after dragging!
                let (mut ref_rt, _) = render_plain_reference(&gpu, style, scale, &history);
                let tr = find_rect(&rt, "thumb");
                let (gx, gy) = (tr[0] + tr[2] * 0.5, tr[1] + tr[3] * 0.5);
                for target_rt in [&mut rt, &mut ref_rt] {
                    target_rt.pointer_move(gx, gy);
                    target_rt.pointer_down(gx, gy);
                    let _ = target_rt.frame(1.0 / 60.0);
                    target_rt.pointer_move(gx, gy + 24.0);
                    let _ = target_rt.frame(1.0 / 60.0);
                    target_rt.pointer_up(gx, gy + 24.0);
                    let _ = target_rt.frame(1.0 / 60.0);
                }
                assert!(
                    (scrolled_y(&rt) - scrolled_y(&ref_rt)).abs() < 0.05,
                    "scale={scale} snap={snap_device_px}: post-PoseOnly thumb drag diverged ({} vs {})",
                    scrolled_y(&rt),
                    scrolled_y(&ref_rt)
                );
            }
        }
    }
}

#[test]
fn held_overlay_bar_admits_mid_fade_opacity_when_thumb_settled_and_rejects_unsettled_thumb() {
    let style = ScrollBarStyle::scroll_view(&Kit::neutral(true)).hover_target();
    let mut rt = Runtime::new(NativeHtmlState::new(style, Direction::Ltr, true), |s, cx| native_html_view(s, cx).scroll_bar_hover("html-scroller"), (280.0, 200.0), Env::new(true, 1.0));
    let _ = rt.frame(0.0);
    rt.pointer_move(100.0, 80.0);
    let _ = rt.frame(1.0 / 60.0);
    let bar = rt.state.bar.borrow().clone().expect("bar");
    let drv = super::pose_chrome::driver(bar.clone(), true);
    bar.state.set(super::visibility::BarState::Overlay {
        phase: super::visibility::Phase::Held,
        glide: super::visibility::Glide::Idle,
    });
    bar.opacity.store_quiet(0.45);
    assert!(drv.snapshot_vertical_native(0.5).is_some(), "0 < opacity < 1 with settled thumb must admit PoseOnly");
    let mut bad = bar.thumb.get();
    bad[2] += 3.0;
    bar.thumb.store_quiet(bad);
    assert!(drv.snapshot_vertical_native(0.5).is_none(), "unsettled thumb width must still veto PoseOnly");
}
