use rune::{Cx, El, Env, Key, KeyEvent, Mods, Runtime, col};

use super::{TabDensity, TabItem, TabOrientation, TabOverflow, TabStrip};
use crate::Kit;

const TITLE: &str = "Release notes draft";

struct Strip {
    scale: f32,
    viewport: f32,
    tabs: usize,
    floor: Option<Option<f32>>,
    chevrons: bool,
    selected: String,
}

impl Strip {
    fn new(scale: f32, viewport: f32, tabs: usize) -> Self {
        Self { scale, viewport, tabs, floor: None, chevrons: true, selected: "a".into() }
    }
}

fn view(s: &Strip, _: &mut Cx<Strip>) -> El {
    let k = Kit::neutral(true).with_text_scale(s.scale);
    let tabs = (0..s.tabs).map(|i| {
        if i == 0 {
            TabItem::new("a", TITLE)
        } else {
            TabItem::new(format!("t{i}"), TITLE)
        }
    });
    let mut strip = TabStrip::<Strip>::new("strip", TabOrientation::Horizontal)
        .tabs(tabs)
        .active(Some(&s.selected))
        .viewport_width(Some(s.viewport))
        .overflow_chevrons(s.chevrons)
        .on_select(|s: &mut Strip, id, _| s.selected = id.to_owned());
    if let Some(floor) = s.floor {
        strip = strip.title_floor(floor);
    }
    col().w(s.viewport).child(strip.build(&k))
}

fn mount(strip: Strip) -> Runtime<Strip> {
    let viewport = strip.viewport;
    let mut rt = Runtime::new(strip, view, (viewport, 200.0), Env::new(true, 1.0));
    settle(&mut rt);
    rt
}

fn settle(rt: &mut Runtime<Strip>) {
    for _ in 0..90 {
        rt.frame(1.0 / 60.0);
    }
}

fn rect(rt: &Runtime<Strip>, key: &str) -> [f32; 4] {
    rt.elements()
        .into_iter()
        .find(|e| e.key.as_deref() == Some(key))
        .unwrap_or_else(|| panic!("no {key}"))
        .rect
}

fn opacity(rt: &Runtime<Strip>, key: &str) -> f32 {
    rt.presented(key).unwrap_or_else(|| panic!("no {key}")).1
}

fn press_presented(rt: &mut Runtime<Strip>, key: &str) {
    let r = rt.presented(key).unwrap_or_else(|| panic!("no {key}")).0;
    let (x, y) = (r[0] + r[2] / 2.0, r[1] + r[3] / 2.0);
    rt.pointer_move(x, y);
    rt.pointer_down(x, y);
    rt.pointer_up(x, y);
    rt.frame(1.0 / 60.0);
}

#[test]
fn overflowing_strip_shows_trailing_chevron_and_pages_on_press() {
    let mut rt = mount(Strip::new(1.0, 300.0, 14));
    assert_eq!(opacity(&rt, "overflow-start"), 0.0);
    assert!(opacity(&rt, "overflow-end") > 0.99);

    let before = rect(&rt, "strip-scroll")[0] - rect(&rt, "strip-list")[0];
    assert_eq!(before, 0.0);
    press_presented(&mut rt, "overflow-end");
    settle(&mut rt);
    let after = rect(&rt, "strip-scroll")[0] - rect(&rt, "strip-list")[0];
    assert!(after > 100.0, "pressing trailing chevron should page strip forward: got {after}");
    assert!(opacity(&rt, "overflow-start") > 0.99, "leading chevron appears once scrolled");
}

#[test]
fn fitting_strip_hides_chevrons_and_opt_out_omits_them() {
    let rt = mount(Strip::new(1.0, 400.0, 3));
    assert_eq!(opacity(&rt, "overflow-start"), 0.0);
    assert_eq!(opacity(&rt, "overflow-end"), 0.0);

    let off = mount(Strip { chevrons: false, ..Strip::new(1.0, 300.0, 14) });
    assert!(off.presented("overflow-start").is_none());
    assert!(off.presented("overflow-end").is_none());
}

#[test]
fn at_large_text_crowded_tabs_keep_title_floor_and_scroll() {
    let rt = mount(Strip::new(1.0, 400.0, 8));
    let tab = rect(&rt, "t-a");
    assert!((tab[2] - (400.0 - 7.0 * 6.0) / 8.0).abs() < 0.5, "at text scale 1 tabs share strip: {}", tab[2]);
    assert_eq!(TabOverflow::density_for(tab[2]), TabDensity::Compact);

    for scale in [1.6, 2.0, 2.5] {
        let rt = mount(Strip::new(scale, 400.0, 8));
        let (tab, viewport, list) = (rect(&rt, "t-a"), rect(&rt, "strip-scroll"), rect(&rt, "strip-list"));
        assert!((tab[2] - TabOverflow::TITLE_FLOOR * scale).abs() < 0.5, "{scale}: got {} pt", tab[2]);
        assert_eq!(TabOverflow::density_for(tab[2] / scale), TabDensity::Full, "{scale}");
        assert!(rt.elements().into_iter().any(|e| e.key.as_deref() == Some("label")), "{scale}: titles show");
        assert!(viewport[2] <= 400.5, "{scale}: viewport {} exceeds 400", viewport[2]);
        assert!(list[2] > viewport[2] * 2.0, "{scale}: list {} does not overflow {}", list[2], viewport[2]);
        assert!(opacity(&rt, "overflow-end") > 0.99, "{scale}: trailing chevron visible");
    }
}

#[test]
fn title_floor_policy_ramp_opt_out_and_edge_cases() {
    let base = TabOverflow::HORIZONTAL_DEFAULT;
    assert_eq!(base.with_title_floor(TabOverflow::TITLE_FLOOR, 1.0), base);
    assert_eq!(base.with_title_floor(TabOverflow::TITLE_FLOOR, 0.8), base);
    assert_eq!(base.with_title_floor(f32::NAN, 1.6), base);
    assert_eq!(base.with_title_floor(TabOverflow::TITLE_FLOOR, f32::INFINITY), base);
    assert_eq!(TabOverflow::VERTICAL_DEFAULT.with_title_floor(TabOverflow::TITLE_FLOOR, 2.0), TabOverflow::VERTICAL_DEFAULT);

    let nan_min = TabOverflow::ShrinkThenScroll { min_width: f32::NAN, max_width: 224.0, pinned_width: 36.0, fade_width: 24.0 };
    assert!(matches!(nan_min.with_title_floor(TabOverflow::TITLE_FLOOR, 2.0), TabOverflow::ShrinkThenScroll { min_width, .. } if min_width.is_nan()));

    let scaled_mid = TabOverflow::ShrinkThenScroll {
        min_width: 28.0 * 1.15,
        max_width: 224.0 * 1.15,
        pinned_width: 36.0 * 1.15,
        fade_width: 24.0 * 1.15,
    };
    let TabOverflow::ShrinkThenScroll { min_width: mid_w, .. } = scaled_mid.with_title_floor(TabOverflow::TITLE_FLOOR, 1.15) else {
        unreachable!()
    };
    let expected_mid = 28.0 * 1.15 + (TabOverflow::TITLE_FLOOR * 1.15 - 28.0 * 1.15) * 0.5;
    assert!((mid_w - expected_mid).abs() < 1e-2, "mid ramp: {mid_w} vs {expected_mid}");

    let rt = mount(Strip { floor: Some(None), ..Strip::new(1.6, 400.0, 8) });
    assert!(rect(&rt, "t-a")[2] < 60.0, "title_floor(None) lets tabs share strip");
}

#[test]
fn end_key_reaches_last_tab_at_large_text_and_scrolls_it_into_view() {
    let mut rt = mount(Strip::new(2.5, 400.0, 8));
    let first = rect(&rt, "t-a");
    let (x, y) = (first[0] + first[2] / 2.0, first[1] + first[3] / 2.0);
    rt.pointer_move(x, y);
    rt.pointer_down(x, y);
    rt.pointer_up(x, y);
    rt.frame(1.0 / 60.0);
    rt.key(KeyEvent { key: Key::End, mods: Mods::default() });
    settle(&mut rt);
    assert_eq!(rt.state.selected, "t7");
    let (last, viewport) = (rect(&rt, "t-t7"), rect(&rt, "strip-scroll"));
    assert!(
        last[0] >= viewport[0] - 0.5 && last[0] + last[2] <= viewport[0] + viewport[2] + 0.5,
        "last tab {last:?} visible inside {viewport:?}"
    );
}
