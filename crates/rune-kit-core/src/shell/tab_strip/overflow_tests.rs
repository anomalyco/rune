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

#[test]
fn nested_full_height_vertical_tab_strip_mounts_bounded_band_and_zero_fade_layers() {
    use rune::{Color, ScrollSpec};

    struct Nested {
        count: usize,
        fill: Option<Color>,
    }

    fn nested_view(s: &Nested, _: &mut Cx<Nested>) -> El {
        let k = Kit::neutral(true);
        let tabs = (0..s.count).map(|i| TabItem::new(format!("s{i}"), format!("Session {i}")));
        let mut strip = TabStrip::<Nested>::new("sessions", TabOrientation::Vertical)
            .tabs(tabs)
            .row_height(28.0)
            .active(Some("s0"));
        if let Some(fill) = s.fill {
            strip = strip.fill(fill);
        }
        col()
            .key("outer-scroll")
            .w(260.0)
            .h(1040.0)
            .scroll(ScrollSpec { stick_bottom: false })
            .child(col().key("outer-content").w_full().child(strip.build(&k)))
    }

    let mut rt = Runtime::new(
        Nested { count: 232, fill: None },
        nested_view,
        (260.0, 1040.0),
        Env::new(true, 1.0),
    );
    for _ in 0..10 {
        rt.frame(1.0 / 60.0);
    }

    let mounted_tabs = |rt: &Runtime<Nested>| -> usize {
        rt.elements()
            .into_iter()
            .filter(|e| {
                e.key
                    .as_deref()
                    .and_then(|k| k.strip_prefix("t-s"))
                    .is_some_and(|rest| !rest.is_empty() && rest.bytes().all(|b| b.is_ascii_digit()))
            })
            .count()
    };
    let fade_layers = |rt: &Runtime<Nested>| -> usize {
        rt.instances
            .iter()
            .filter(|i| i.params[1] == rune::render::KIND_LAYER)
            .count()
    };

    let list_h = rt
        .elements()
        .into_iter()
        .find(|e| e.key.as_deref() == Some("sessions-list"))
        .expect("sessions-list")
        .rect[3];
    assert!(list_h > 6500.0, "nested full-height strip preserves full content height: {list_h}");

    let count_top = mounted_tabs(&rt);
    assert!(
        count_top <= 64,
        "nested full-height 232-tab strip inside 1040pt window must mount bounded band, got {count_top}"
    );
    assert_eq!(
        fade_layers(&rt),
        0,
        "opaque vertical TabStrip must emit zero Kind::Layer fade passes"
    );

    // Scrolling the outer scroller advances the mounted band to mid-list tabs while staying bounded.
    rt.update(|_, tx| {
        tx.instant();
        tx.scroll_to_y("outer-scroll", 3000.0);
    });
    for _ in 0..10 {
        rt.frame(1.0 / 60.0);
    }
    let count_mid = mounted_tabs(&rt);
    assert!(
        count_mid <= 64,
        "scrolled nested 232-tab strip must stay bounded, got {count_mid}"
    );
    assert!(
        rt.elements().iter().any(|e| e.key.as_deref() == Some("t-s100")),
        "mid-list tab near y=3000 must mount after outer scroll"
    );
    assert_eq!(fade_layers(&rt), 0, "scrolled opaque vertical TabStrip emits zero Kind::Layer");
}

#[test]
fn opaque_vertical_tab_strip_drives_stationary_scrims_without_kind_layer() {
    use rune::Color;

    struct Vert {
        fill: Option<Color>,
    }

    fn vert_view(s: &Vert, _: &mut Cx<Vert>) -> El {
        let k = Kit::neutral(true);
        let tabs = (0..40).map(|i| TabItem::new(format!("v{i}"), format!("Tab {i}")));
        let mut strip = TabStrip::<Vert>::new("vstrip", TabOrientation::Vertical)
            .tabs(tabs)
            .row_height(28.0)
            .active(Some("v0"));
        if let Some(fill) = s.fill {
            strip = strip.fill(fill);
        }
        col().w(240.0).h(240.0).child(strip.build(&k))
    }

    let mut rt = Runtime::new(Vert { fill: None }, vert_view, (240.0, 240.0), Env::new(true, 1.0));
    for _ in 0..10 {
        rt.frame(1.0 / 60.0);
    }
    assert_eq!(
        rt.instances.iter().filter(|i| i.params[1] == rune::render::KIND_LAYER).count(),
        0,
        "opaque vertical TabStrip must not allocate Kind::Layer for scroll fade"
    );
    let top_h_at_zero = rt.presented("vstrip-scroll-fade-top").expect("top scrim").0[3];
    let bot_h_at_zero = rt.presented("vstrip-scroll-fade-bottom").expect("bottom scrim").0[3];
    assert!(top_h_at_zero < 0.5, "top scrim collapsed at scroll y=0, got {top_h_at_zero}");
    assert!(bot_h_at_zero > 10.0, "bottom scrim active while overflowing, got {bot_h_at_zero}");

    rt.update(|_, tx| {
        tx.instant();
        tx.scroll_to_y("vstrip-scroll", 120.0);
    });
    for _ in 0..10 {
        rt.frame(1.0 / 60.0);
    }
    let top_h_mid = rt.presented("vstrip-scroll-fade-top").expect("top scrim").0[3];
    assert!(top_h_mid > 10.0, "top scrim expands after scrolling down, got {top_h_mid}");
    assert_eq!(
        rt.instances.iter().filter(|i| i.params[1] == rune::render::KIND_LAYER).count(),
        0,
        "scrolling opaque vertical TabStrip keeps zero Kind::Layer"
    );

    // Translucent fill falls back to ScrollFade::feather (omits opaque scrim wrappers).
    let mut translucent = Runtime::new(
        Vert { fill: Some(Color::srgba(0x14151880)) },
        vert_view,
        (240.0, 240.0),
        Env::new(true, 1.0),
    );
    for _ in 0..10 {
        translucent.frame(1.0 / 60.0);
    }
    assert!(translucent.presented("vstrip-scroll-fade-top").is_none());
    assert!(translucent.presented("vstrip-scroll-fade-bottom").is_none());
}

#[test]
fn rtl_horizontal_tab_strip_virtualizes_from_right_edge_across_scroll() {
    struct RtlStrip;

    fn rtl_view(_: &RtlStrip, _: &mut Cx<RtlStrip>) -> El {
        let k = Kit::neutral(true);
        let tabs = (0..120).map(|i| TabItem::new(format!("r{i}"), format!("Tab {i}")));
        let strip = TabStrip::<RtlStrip>::new("rstrip", TabOrientation::Horizontal)
            .tabs(tabs)
            .viewport_width(Some(320.0))
            .active(Some("r0"));
        col().size(320.0, 60.0).dir(rune::Direction::Rtl).child(strip.build(&k))
    }

    let mounted_rtl_tabs = |rt: &Runtime<RtlStrip>| -> usize {
        rt.elements()
            .into_iter()
            .filter(|e| {
                e.key
                    .as_deref()
                    .and_then(|k| k.strip_prefix("t-r"))
                    .is_some_and(|rest| !rest.is_empty() && rest.bytes().all(|b| b.is_ascii_digit()))
            })
            .count()
    };

    // Initial mount (single frame, zero scroll callbacks yet) must already infer RTL from layout
    // and keep right-edge leading tabs mounted rather than jumping to the far trailing end.
    let mut rt = Runtime::new(RtlStrip, rtl_view, (320.0, 60.0), Env::new(true, 1.0));
    rt.frame(0.0);
    let count_initial = mounted_rtl_tabs(&rt);
    assert!(
        count_initial > 0 && count_initial <= 40,
        "initial-mount RTL strip must mount bounded start band, got {count_initial}"
    );
    assert!(
        rt.elements().iter().any(|e| e.key.as_deref() == Some("t-r1")),
        "initial-mount RTL strip must keep leading right-edge tab t-r1 mounted"
    );
    assert!(
        !rt.elements().iter().any(|e| e.key.as_deref() == Some("t-r110")),
        "initial-mount RTL strip must not mistakenly mount far trailing tab t-r110 as if LTR"
    );

    for _ in 0..10 {
        rt.frame(1.0 / 60.0);
    }
    let count_start = mounted_rtl_tabs(&rt);
    assert!(count_start > 0 && count_start <= 40, "settled RTL strip must stay bounded, got {count_start}");
    assert!(
        rt.elements().iter().any(|e| e.key.as_deref() == Some("t-r1")),
        "RTL strip at scroll 0 must mount leading tabs near the right edge"
    );
    assert!(
        !rt.elements().iter().any(|e| e.key.as_deref() == Some("t-r60")),
        "RTL strip at scroll 0 must not mount far mid-list tab t-r60"
    );

    // Reveal a far mid-list tab in RTL: band advances from the right edge so t-r60 mounts while
    // total mounted tabs remain bounded.
    rt.update(|_, tx| {
        tx.instant();
        tx.scroll_to("rstrip-scroll", 2400.0, 0.0);
    });
    for _ in 0..10 {
        rt.frame(1.0 / 60.0);
    }
    let count_mid = mounted_rtl_tabs(&rt);
    assert!(count_mid > 0 && count_mid <= 40, "scrolled RTL strip must stay bounded, got {count_mid}");
    assert!(
        !rt.elements().iter().any(|e| e.key.as_deref() == Some("t-r5")),
        "early non-pinned tab t-r5 must unmount after scrolling far into RTL strip"
    );
    assert!(
        rt.elements().iter().any(|e| {
            e.key
                .as_deref()
                .and_then(|k| k.strip_prefix("t-r"))
                .and_then(|rest| rest.parse::<usize>().ok())
                .is_some_and(|idx| (20..=90).contains(&idx))
        }),
        "scrolled RTL strip must mount mid-list tabs visible from the right edge"
    );
}

#[test]
fn ltr_horizontal_tab_strip_nested_in_overflowing_rtl_parent_mounts_ltr_start_tabs() {
    use rune::row;

    struct MixedDir;

    fn mixed_view(_: &MixedDir, _: &mut Cx<MixedDir>) -> El {
        let k = Kit::neutral(true);
        let tabs = (0..120).map(|i| TabItem::new(format!("m{i}"), format!("Item {i}")));
        let strip = TabStrip::<MixedDir>::new("mstrip", TabOrientation::Horizontal)
            .tabs(tabs)
            .overflow_chevrons(false)
            .active(Some("m0"));
        // Outer overflowing RTL scroller shifts the equal-width inner LTR strip to negative window x;
        // ambiguous equal-width geometry must preserve the strip's own LTR direction instead of
        // misclassifying it as RTL from negative x coordinates.
        row()
            .key("outer-rtl")
            .size(320.0, 60.0)
            .dir(rune::Direction::Rtl)
            .scroll_x()
            .child(row().key("inner-ltr").dir(rune::Direction::Ltr).child(strip.build(&k)))
    }

    let mounted_mixed_tabs = |rt: &Runtime<MixedDir>| -> Vec<usize> {
        let mut indices: Vec<usize> = rt
            .elements()
            .into_iter()
            .filter_map(|e| {
                e.key
                    .as_deref()
                    .and_then(|k| k.strip_prefix("t-m"))
                    .and_then(|rest| rest.parse::<usize>().ok())
            })
            .collect();
        indices.sort_unstable();
        indices
    };

    let mut rt = Runtime::new(MixedDir, mixed_view, (320.0, 60.0), Env::new(true, 1.0));
    for _ in 0..10 {
        rt.frame(1.0 / 60.0);
    }

    // Scroll the outer RTL container to bring the inner LTR strip's physical left edge (its LTR
    // leading start tabs t-m0, t-m1, ...) into the visible window.
    let list_w = rt
        .elements()
        .into_iter()
        .find(|e| e.key.as_deref() == Some("mstrip-list"))
        .expect("mstrip-list")
        .rect[2];
    rt.update(move |_, tx| {
        tx.instant();
        tx.scroll_to("outer-rtl", (list_w - 320.0).max(0.0), 0.0);
    });
    for _ in 0..10 {
        rt.frame(1.0 / 60.0);
    }

    let mounted = mounted_mixed_tabs(&rt);
    assert!(
        mounted.len() <= 40,
        "nested LTR strip inside overflowing RTL parent must stay bounded, got {}",
        mounted.len()
    );
    assert!(
        mounted.contains(&1) && mounted.contains(&2),
        "LTR strip scrolled to its left edge must mount LTR leading tabs t-m1/t-m2, got {mounted:?}"
    );
    assert!(
        !mounted.contains(&110),
        "LTR strip scrolled to its left edge must not mount far trailing tab t-m110 as if RTL: {mounted:?}"
    );
}

#[test]
fn vertical_tab_strip_preserves_sibling_share_in_bounded_column_and_row() {
    use rune::{el, row};

    fn make_strip() -> El {
        let k = Kit::neutral(true);
        let tabs = (0..40).map(|i| TabItem::new(format!("t{i}"), format!("Tab {i}")));
        TabStrip::<()>::new("vstrip", TabOrientation::Vertical)
            .tabs(tabs)
            .row_height(28.0)
            .active(Some("t0"))
            .build(&k)
    }

    let rect_of = |rt: &Runtime<()>, key: &str| -> [f32; 4] {
        rt.elements()
            .into_iter()
            .find(|e| e.key.as_deref() == Some(key))
            .unwrap_or_else(|| panic!("no {key}"))
            .rect
    };

    // Bounded column: shares height equally with a growing sibling instead of starving it.
    let mut col_rt = Runtime::new(
        (),
        |_, _| {
            col()
                .size(240.0, 400.0)
                .child(make_strip())
                .child(el().key("sibling").w_full().grow(1.0).min_h(0.0))
        },
        (240.0, 400.0),
        Env::new(true, 1.0),
    );
    col_rt.frame(0.0);
    let strip_h = rect_of(&col_rt, "vstrip")[3];
    let scroll_h = rect_of(&col_rt, "vstrip-scroll")[3];
    let sib_h = rect_of(&col_rt, "sibling")[3];
    assert!((strip_h - 200.0).abs() <= 1.0, "strip shares bounded column: {strip_h}");
    assert!((scroll_h - 200.0).abs() <= 1.0, "inner scroll shrinks to bounded share: {scroll_h}");
    assert!((sib_h - 200.0).abs() <= 1.0, "growing sibling is not starved: {sib_h}");

    // Horizontal row: content height must not turn into horizontal flex-basis width.
    let mut row_rt = Runtime::new(
        (),
        |_, _| {
            row()
                .size(600.0, 300.0)
                .child(make_strip())
                .child(el().key("sibling").h_full().grow(1.0).min_w(0.0))
        },
        (600.0, 300.0),
        Env::new(true, 1.0),
    );
    row_rt.frame(0.0);
    let strip_r = rect_of(&row_rt, "vstrip");
    let sib_r = rect_of(&row_rt, "sibling");
    assert!((strip_r[2] - 300.0).abs() <= 1.0, "strip width shares bounded row: {strip_r:?}");
    assert!((sib_r[2] - 300.0).abs() <= 1.0, "row sibling width is not starved: {sib_r:?}");
    assert!((strip_r[3] - 300.0).abs() <= 1.0, "strip stretches to bounded row height: {strip_r:?}");
}
#[test]
fn tab_slot_and_item_explicit_width_defaults_and_clamps_invalid_values() {
    use super::TabSlot;

    let slot = TabSlot::new("a");
    assert_eq!(slot.id.as_ref(), "a");
    assert!(!slot.pinned && !slot.two_line && !slot.keep);
    assert_eq!(slot.width, None);

    let configured = TabSlot::new("b").pinned(true).two_line(true).keep(true).width(180.0);
    assert!(configured.pinned && configured.two_line && configured.keep);
    assert_eq!(configured.width, Some(180.0));

    let item = TabItem::<()>::new("i", "");
    assert_eq!(item.core.width, None);
    assert_eq!(TabItem::<()>::new("i", "").width(180.0).core.width, Some(180.0));

    for bad in [-0.0, -1.0, -250.0, f32::NAN, f32::INFINITY, f32::NEG_INFINITY] {
        assert_eq!(TabSlot::new("x").width(bad).width, Some(0.0), "slot bad={bad:?}");
        assert_eq!(TabItem::<()>::new("x", "").width(bad).core.width, Some(0.0), "item bad={bad:?}");
    }
}

#[test]
fn explicit_tab_width_applies_bounds_and_mode_scoping() {
    fn rect_of<S: 'static>(rt: &Runtime<S>, key: &str) -> [f32; 4] {
        rt.elements()
            .into_iter()
            .find(|e| e.key.as_deref() == Some(key))
            .unwrap_or_else(|| panic!("missing {key}"))
            .rect
    }

    // 1. Horizontal TabOverflow::Scroll: explicit width overrides title measurement, clamps to
    //    [tab_min_width, tab_max_width], ignores pinned tabs, and treats non-finite/negative as 0.
    let mut scroll_rt = Runtime::new(
        (),
        |_, _| {
            let k = Kit::neutral(true);
            let tabs = vec![
                TabItem::new("pin", "").pinned(true).width(180.0),
                TabItem::new("custom", "").width(180.0),
                TabItem::new("over", "").width(500.0),
                TabItem::new("under", "").width(10.0),
                TabItem::new("neg", "").width(-50.0),
                TabItem::new("nan", "").width(f32::NAN),
                TabItem::new("inf", "").width(f32::INFINITY),
                TabItem::new("ninf", "").width(f32::NEG_INFINITY),
                TabItem::new("empty", ""),
                TabItem::new("long", "A Reasonably Long Tab Title"),
            ];
            let strip = TabStrip::<()>::new("sw", TabOrientation::Horizontal)
                .overflow(TabOverflow::Scroll { fade_width: 0.0 })
                .tab_min_width(40.0)
                .tab_max_width(220.0)
                .pinned_tab_width(36.0)
                .gap(6.0)
                .overflow_chevrons(false)
                .viewport_width(Some(2000.0))
                .tabs(tabs)
                .build(&k);
            col().size(2000.0, 80.0).child(strip)
        },
        (2000.0, 80.0),
        Env::new(true, 1.0),
    );
    scroll_rt.frame(0.0);
    for (key, expected) in [
        ("t-pin", 36.0),
        ("t-custom", 180.0),
        ("t-over", 220.0),
        ("t-under", 40.0),
        ("t-neg", 40.0),
        ("t-nan", 40.0),
        ("t-inf", 40.0),
        ("t-ninf", 40.0),
        ("t-empty", 40.0),
    ] {
        let w = rect_of(&scroll_rt, key)[2];
        assert!((w - expected).abs() <= 0.5, "{key}: expected {expected}, got {w}");
    }
    let long_w = rect_of(&scroll_rt, "t-long")[2];
    assert!(long_w > 40.0, "default None width still measures title: {long_w}");

    // 2. ShrinkThenScroll: ignored in equal-width mode, proportionally shrunk with intrinsic_widths.
    for (intrinsic, viewport, exp_a, exp_b) in [(false, 400.0, 200.0, 200.0), (true, 170.0, 100.0, 70.0)] {
        let mut rt = Runtime::new(
            (intrinsic, viewport),
            |&(intrinsic, viewport), _| {
                let k = Kit::neutral(true);
                let strip = TabStrip::<(bool, f32)>::new("sts", TabOrientation::Horizontal)
                    .overflow(TabOverflow::ShrinkThenScroll {
                        min_width: 40.0,
                        max_width: 240.0,
                        pinned_width: 36.0,
                        fade_width: 0.0,
                    })
                    .intrinsic_widths(intrinsic)
                    .title_floor(None)
                    .gap(0.0)
                    .overflow_chevrons(false)
                    .viewport_width(Some(viewport))
                    .tabs([TabItem::new("a", "").width(160.0), TabItem::new("b", "").width(100.0)])
                    .build(&k);
                col().size(viewport, 80.0).child(strip)
            },
            (viewport, 80.0),
            Env::new(true, 1.0),
        );
        rt.frame(0.0);
        let wa = rect_of(&rt, "t-a")[2];
        let wb = rect_of(&rt, "t-b")[2];
        assert!((wa - exp_a).abs() <= 0.5, "intrinsic={intrinsic}: a={wa}, expected {exp_a}");
        assert!((wb - exp_b).abs() <= 0.5, "intrinsic={intrinsic}: b={wb}, expected {exp_b}");
    }

    // 3. Vertical strip ignores explicit width and fills the column width.
    let mut vrt = Runtime::new(
        (),
        |_, _| {
            let k = Kit::neutral(true);
            let strip = TabStrip::<()>::new("vw", TabOrientation::Vertical)
                .tabs([TabItem::new("a", "").width(100.0)])
                .build(&k);
            col().size(240.0, 120.0).child(strip)
        },
        (240.0, 120.0),
        Env::new(true, 1.0),
    );
    vrt.frame(0.0);
    let vw = rect_of(&vrt, "t-a")[2];
    assert!((vw - 240.0).abs() <= 0.5, "vertical tab fills container width: {vw}");
}

#[test]
fn lazy_tab_slot_explicit_width_sizes_unbuilt_tabs_and_overrides_cache() {
    use super::{BAND_PAST, TabSlot};

    const COUNT: usize = BAND_PAST + 10;
    const MID: usize = COUNT / 2;

    struct S {
        active: &'static str,
        mid_width: Option<f32>,
    }

    fn lazy_view(s: &S, _: &mut Cx<S>) -> El {
        let k = Kit::neutral(true);
        let slots: Vec<TabSlot<'static>> = (0..COUNT)
            .map(|i| {
                let mut slot = TabSlot::new(format!("t{i}"));
                if i == MID {
                    // Assign directly to verify layout-time sanitization of `pub width`.
                    slot.width = s.mid_width;
                } else {
                    slot = slot.width(150.0);
                }
                slot
            })
            .collect();
        let strip = TabStrip::<S>::new("lazy-w", TabOrientation::Horizontal)
            .overflow(TabOverflow::Scroll { fade_width: 0.0 })
            .tab_min_width(40.0)
            .tab_max_width(240.0)
            .gap(6.0)
            .overflow_chevrons(false)
            .viewport_width(Some(400.0))
            .active(Some(s.active))
            .lazy_tabs(slots, |i| TabItem::new(format!("t{i}"), ""))
            .build(&k);
        col().size(400.0, 80.0).child(strip)
    }

    let span_of = |rt: &Runtime<S>| -> (f32, f32, f32, bool, bool) {
        let els = rt.elements();
        let first = els.iter().find(|e| e.key.as_deref() == Some("t-t0")).expect("t-t0").rect;
        let last = els.iter().find(|e| e.key.as_deref() == Some("t-t49")).expect("t-t49").rect;
        let has_mid = els.iter().any(|e| e.key.as_deref() == Some("t-t25"));
        let has_spacer = els.iter().any(|e| e.key.as_deref().is_some_and(|k| k.starts_with("lazy-w-list-unbuilt-")));
        (first[2], last[2], last[0] + last[2] - first[0], has_mid, has_spacer)
    };

    // Frame 1: `t25` is active (built) at 100 pt so the natural-width cache records 100 pt.
    let mut rt = Runtime::new(S { active: "t25", mid_width: Some(100.0) }, lazy_view, (400.0, 80.0), Env::new(true, 1.0));
    rt.frame(0.0);
    let (w0, w49, span1, has_mid1, has_spacer1) = span_of(&rt);
    assert!((w0 - 150.0).abs() <= 0.5 && (w49 - 150.0).abs() <= 0.5, "w0={w0} w49={w49}");
    assert!(has_mid1 && has_spacer1, "mid built={has_mid1}, spacer={has_spacer1}");
    let expected_100 = 49.0 * 150.0 + 100.0 + 49.0 * 6.0;
    assert!((span1 - expected_100).abs() <= 1.0, "span1={span1}, expected {expected_100}");

    // Frame 2: `t25` retires (unbuilt) and raises explicit slot width to 200 pt, overriding cache.
    rt.update(|s, _| {
        s.active = "t0";
        s.mid_width = Some(200.0);
    });
    rt.frame(1.0 / 60.0);
    let (_, _, span2, has_mid2, has_spacer2) = span_of(&rt);
    assert!(!has_mid2 && has_spacer2, "mid unbuilt={}, spacer={has_spacer2}", !has_mid2);
    let expected_200 = 49.0 * 150.0 + 200.0 + 49.0 * 6.0;
    assert!((span2 - expected_200).abs() <= 1.0, "span2={span2}, expected {expected_200}");

    // Frame 3: direct non-finite `slot.width = Some(NaN)` clamps to `tab_min_width` (40 pt).
    rt.update(|s, _| s.mid_width = Some(f32::NAN));
    rt.frame(1.0 / 60.0);
    let (_, _, span3, _, _) = span_of(&rt);
    let expected_min = 49.0 * 150.0 + 40.0 + 49.0 * 6.0;
    assert!((span3 - expected_min).abs() <= 1.0, "span3={span3}, expected {expected_min}");

    // Frame 4: clearing `slot.width` to `None` falls back to the cached 100 pt natural width.
    rt.update(|s, _| s.mid_width = None);
    rt.frame(1.0 / 60.0);
    let (_, _, span4, _, _) = span_of(&rt);
    assert!((span4 - expected_100).abs() <= 1.0, "span4={span4}, expected {expected_100}");
}
