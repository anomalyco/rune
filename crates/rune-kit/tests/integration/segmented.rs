use rune::{Cx, El, Env, Runtime};
use rune_kit::{Kit, SegmentedControl, Select, SelectAppearance};

/// A kit that sizes segments to their labels (`Kit::segments_fit_labels`).
fn fitting() -> Kit {
    let mut k = Kit::neutral(true);
    k.segments_fit_labels = true;
    k
}

fn rect(rt: &Runtime<usize>, key: &str) -> [f32; 4] {
    rt.elements().into_iter().find(|e| e.key.as_deref() == Some(key)).unwrap_or_else(|| panic!("no {key}")).rect
}

fn fitted(selected: &usize, _: &mut Cx<usize>) -> El {
    rune::row().child(SegmentedControl::new(&["A", "Much longer label", "日本語"], Some(*selected)).fit().build(&Kit::neutral(true)).key("seg"))
}

#[test]
fn fitted_segments_share_the_widest_labels_width_and_the_indicator_slides_between_them() {
    let mut rt = Runtime::new(0usize, fitted, (600.0, 100.0), Env::new(true, 1.0));
    rt.frame(0.0);
    let widths: Vec<f32> = (0..3).map(|i| rect(&rt, &format!("segment{i}"))[2]).collect();
    assert!(widths.iter().all(|w| (w - widths[0]).abs() < 0.01), "equal segments: {widths:?}");
    let label = rt.elements().into_iter().filter(|e| e.text.as_deref() == Some("Much longer label")).map(|e| e.rect[2]).next().unwrap();
    assert!(widths[1] >= label + 24.0 - 0.01, "the widest label fits with its padding: {widths:?} vs {label}");
    assert!((rect(&rt, "seg")[2] - widths.iter().sum::<f32>()).abs() < 0.01);
    assert_eq!(rect(&rt, "indicator")[0], rect(&rt, "segment0")[0]);
    rt.state = 2;
    rt.invalidate();
    for _ in 0..120 { rt.frame(1.0 / 60.0); }
    let (indicator, target) = (rect(&rt, "indicator"), rect(&rt, "segment2"));
    assert!((indicator[0] - target[0]).abs() < 0.01 && (indicator[2] - target[2]).abs() < 0.01);
}

fn translated(selected: &usize, _: &mut Cx<usize>) -> El {
    // One long word beside short ones, as a translation makes them: "Balanced" in Russian.
    rune::row().child(
        SegmentedControl::new(&["Без потерь", "Сбалансированное", "Максимум"], Some(*selected))
            .width(Some(392.0))
            .build(&fitting())
            .key("seg"),
    )
}

#[test]
fn a_long_label_takes_the_room_short_ones_leave_and_the_indicator_follows() {
    let k = fitting();
    let labels = ["Без потерь", "Сбалансированное", "Максимум"];
    assert!(SegmentedControl::new(&labels, None).width(Some(392.0)).labels_fit(&k));
    assert!(!SegmentedControl::new(&labels, None).width(Some(240.0)).labels_fit(&k), "too narrow for all three");
    let mut rt = Runtime::new(1usize, translated, (600.0, 100.0), Env::new(true, 1.0));
    for _ in 0..60 { rt.frame(1.0 / 60.0); }
    let els = rt.elements();
    for l in labels {
        let label = els.iter().find(|e| e.text.as_deref() == Some(l)).unwrap();
        assert!(!label.text_cut, "{l} reads whole: {:?}", label.rect);
    }
    let widths: Vec<f32> = (0..3).map(|i| rect(&rt, &format!("segment{i}"))[2]).collect();
    assert!(widths[1] > widths[0] && widths[1] > widths[2], "the long label's segment is the widest: {widths:?}");
    assert!((widths.iter().sum::<f32>() - 392.0).abs() < 0.05, "they fill the width: {widths:?}");
    let (indicator, target) = (rect(&rt, "indicator"), rect(&rt, "segment1"));
    assert!((indicator[0] - target[0]).abs() < 0.05 && (indicator[2] - target[2]).abs() < 0.05, "{indicator:?} vs {target:?}");
}

#[test]
fn labels_that_fit_equal_shares_keep_equal_segments() {
    fn view(_: &usize, _: &mut Cx<usize>) -> El {
        rune::row().child(SegmentedControl::new(&["A", "Longer", "C"], Some(0)).width(Some(300.0)).build(&Kit::neutral(true)).key("seg"))
    }
    let mut rt = Runtime::new(0usize, view, (600.0, 100.0), Env::new(true, 1.0));
    rt.frame(0.0);
    let widths: Vec<f32> = (0..3).map(|i| rect(&rt, &format!("segment{i}"))[2]).collect();
    assert!(widths.iter().all(|w| (w - 100.0).abs() < 0.01), "equal: {widths:?}");
}

fn pickable(selected: &usize, _: &mut Cx<usize>) -> El {
    rune::row().child(
        SegmentedControl::new(&["Left", "Either", "Right"], Some(*selected))
            .fit()
            .on_pick(|s: &mut usize, i, _: &mut rune::Tx| *s = i)
            .build(&Kit::neutral(true))
            .key("seg"),
    )
}

fn hover(rt: &Runtime<usize>, key: &str) -> f32 {
    rt.elements().into_iter().find(|e| e.key.as_deref() == Some(key)).unwrap().hover
}

#[test]
fn an_unselected_segment_hovers_on_the_first_frame_and_fades_as_the_pointer_leaves() {
    let mut rt = Runtime::new(1usize, pickable, (600.0, 100.0), Env::new(true, 1.0));
    rt.frame(0.0);
    let (x, y) = rt.find("segment0").unwrap();
    rt.pointer_move(x, y);
    rt.frame(1.0 / 120.0);
    assert_eq!(hover(&rt, "segment0"), 1.0, "the first frame under the pointer is fully hovered");
    let (x, y) = rt.find("segment1").unwrap();
    rt.pointer_move(x, y);
    rt.frame(1.0 / 120.0);
    let leaving = hover(&rt, "segment0");
    assert!(leaving > 0.0 && leaving < 1.0, "leaving fades: {leaving}");
    assert_eq!(hover(&rt, "segment1"), 0.0, "the selected segment stays as it is");
    rt.frame(0.5);
    assert_eq!(hover(&rt, "segment0"), 0.0);
}

fn field(_: &usize, _: &mut Cx<usize>) -> El {
    rune::row().child(Select::new::<&str>("model", &[]).appearance(SelectAppearance::Field).width(200.0).current(Some("Parakeet")).open(true).trigger(&Kit::neutral(true)))
}

#[test]
fn a_select_trigger_is_the_closed_field_without_a_listbox() {
    let mut rt = Runtime::new(0usize, field, (400.0, 300.0), Env::new(true, 1.0));
    rt.frame(0.0);
    assert_eq!(rect(&rt, "model-trigger")[2], 200.0);
    assert!(rt.elements().iter().all(|e| e.role != "listbox"), "open turns the chevron but builds no listbox");
}

#[test]
fn segments_render_icons_trailing_elements_and_tooltips_with_shortcuts() {
    use rune::el;
    use rune_kit::{Badge, glyphs};

    fn view(selected: &usize, _: &mut Cx<usize>) -> El {
        let k = Kit::neutral(true);
        rune::col()
            .gap(8.0)
            .child(
                SegmentedControl::new(&["Comments", "Checks", ""], Some(*selected))
                    .icons(&[Some(&glyphs::CHECK), None, Some(&glyphs::STAR)])
                    .icon(1, &glyphs::SPARKLE)
                    .trailing(0, Badge::new("3").build(&k).key("count"))
                    .trailing(1, el().key("dot").size(6.0, 6.0).radius(3.0).fill(k.c.danger.fg))
                    .help(0, "Review comments")
                    .shortcut(0, "cmd+1")
                    .shortcut(1, "F2")
                    .help(2, "Starred")
                    .shortcut(2, "cmd+3")
                    .fit()
                    .on_pick(|s: &mut usize, i, _| *s = i)
                    .build(&k)
                    .key("rich"),
            )
            .child(
                SegmentedControl::new(&["Plain", "Default"], Some(0))
                    .build(&k)
                    .key("plain"),
            )
    }

    let mut rt = Runtime::new(0usize, view, (640.0, 160.0), Env::new(true, 1.0));
    rt.frame(0.0);
    let els = rt.elements();
    let find = |suffix: &str| els.iter().find(|e| e.path.ends_with(suffix)).unwrap_or_else(|| panic!("no {suffix}"));
    let has = |suffix: &str| els.iter().any(|e| e.path.ends_with(suffix));

    // Icons rendered at 14pt on all three segments (via icons() and icon() override).
    for seg in ["rich/segment0/icon", "rich/segment1/icon", "rich/segment2/icon"] {
        let ic = find(seg);
        assert!((ic.rect[2] - 14.0).abs() < 0.01 && (ic.rect[3] - 14.0).abs() < 0.01, "{seg}: {:?}", ic.rect);
    }
    // Labels present for non-empty segments and omitted for icon-only segment.
    assert_eq!(find("rich/segment0/label").text.as_deref(), Some("Comments"));
    assert_eq!(find("rich/segment1/label").text.as_deref(), Some("Checks"));
    assert!(!has("rich/segment2/label"), "empty label omits text child for icon-only segment");
    // LTR child order inside segment 0: icon -> label -> trailing badge.
    let icon0 = find("rich/segment0/icon").rect;
    let label0 = find("rich/segment0/label").rect;
    let count0 = find("rich/segment0/count").rect;
    assert!(icon0[0] + icon0[2] < label0[0], "icon before label: {icon0:?} {label0:?}");
    assert!(label0[0] + label0[2] < count0[0], "label before trailing: {label0:?} {count0:?}");
    assert!((label0[0] - (icon0[0] + icon0[2]) - 6.0).abs() < 0.5, "6pt gap after icon");
    assert!((count0[0] - (label0[0] + label0[2]) - 6.0).abs() < 0.5, "6pt gap before trailing");
    assert!(has("rich/segment1/dot"), "trailing dot rendered on segment 1");

    // Tooltip text uses Button/IconButton compose_help formatting.
    let cmd1 = if cfg!(target_os = "macos") { "⌘1" } else { "Super+1" };
    let cmd3 = if cfg!(target_os = "macos") { "⌘3" } else { "Super+3" };
    assert_eq!(find("rich/segment0").help.as_deref(), Some(format!("Review comments  {cmd1}").as_str()));
    assert_eq!(find("rich/segment1").help.as_deref(), Some("Checks  F2"));
    assert_eq!(find("rich/segment2").help.as_deref(), Some(format!("Starred  {cmd3}").as_str()));

    // Default SegmentedControl without new builders stays unchanged.
    assert!(!has("plain/segment0/icon"));
    assert_eq!(find("plain/segment0").help, None);
    assert_eq!(find("plain/segment0").role, "radio");
    assert_eq!(find("plain").role, "radiogroup");
}

#[test]
fn fitted_segments_size_to_widest_icon_label_and_trailing_and_follow_rtl() {
    use rune::{Direction, el};
    use rune_kit::glyphs;

    fn view(rtl: &bool, _: &mut Cx<bool>) -> El {
        let k = Kit::neutral(true);
        rune::row()
            .dir(if *rtl { Direction::Rtl } else { Direction::Ltr })
            .child(
                SegmentedControl::new(&["A", "Comments", ""], Some(0))
                    .icons(&[None, Some(&glyphs::CHECK), Some(&glyphs::STAR)])
                    .trailing(1, el().key("badge").size(22.0, 16.0).fill(k.c.layer_02))
                    .fit()
                    .build(&k)
                    .key("seg"),
            )
    }

    let mut rt = Runtime::new(false, view, (640.0, 100.0), Env::new(true, 1.0));
    rt.frame(0.0);
    let els = rt.elements();
    let find = |suffix: &str| els.iter().find(|e| e.path.ends_with(suffix)).unwrap_or_else(|| panic!("no {suffix}"));
    let widths: Vec<f32> = (0..3).map(|i| find(&format!("seg/segment{i}")).rect[2]).collect();
    assert!(widths.iter().all(|w| (w - widths[0]).abs() < 0.01), "equal fit widths: {widths:?}");
    let icon1 = find("seg/segment1/icon").rect;
    let label1 = find("seg/segment1/label").rect;
    let badge1 = find("seg/segment1/badge").rect;
    let needed = 24.0 + icon1[2] + 6.0 + label1[2] + 6.0 + badge1[2];
    assert!(widths[1] >= needed - 0.5, "widest segment fits icon + label + trailing + gaps + padding: {widths:?} vs {needed}");

    // RTL flips inline order: trailing on the left, label in the middle, icon on the right.
    let mut rtl_rt = Runtime::new(true, view, (640.0, 100.0), Env::new(true, 1.0));
    rtl_rt.frame(0.0);
    let rtl_els = rtl_rt.elements();
    let rtl_find = |suffix: &str| rtl_els.iter().find(|e| e.path.ends_with(suffix)).unwrap_or_else(|| panic!("no {suffix}"));
    let r_icon = rtl_find("seg/segment1/icon").rect;
    let r_label = rtl_find("seg/segment1/label").rect;
    let r_badge = rtl_find("seg/segment1/badge").rect;
    assert!(r_badge[0] + r_badge[2] < r_label[0], "RTL: trailing before label: {r_badge:?} {r_label:?}");
    assert!(r_label[0] + r_label[2] < r_icon[0], "RTL: label before icon: {r_label:?} {r_icon:?}");
}

#[test]
fn segmented_control_handles_empty_out_of_bounds_disabled_and_huge_labels() {
    use rune::el;
    use rune_kit::{State, glyphs};

    #[derive(Default)]
    struct PickState {
        picked: usize,
        disabled_hits: usize,
    }

    fn view(s: &PickState, _: &mut Cx<PickState>) -> El {
        let k = Kit::neutral(true);
        let huge = "Very long segment label that must truncate cleanly inside a fixed control ".repeat(6);
        rune::col()
            .gap(8.0)
            .child(
                SegmentedControl::new::<&str>(&[], None)
                    .icons(&[Some(&glyphs::CHECK)])
                    .icon(0, &glyphs::STAR)
                    .trailing(0, el().size(6.0, 6.0))
                    .help(0, "Empty")
                    .shortcut(0, "F1")
                    .description(0, "Ignored")
                    .controls(0, "panel")
                    .as_tabs()
                    .build(&k)
                    .key("empty"),
            )
            .child(
                SegmentedControl::new(&[huge.as_str(), "Disabled"], Some(s.picked))
                    .width(Some(220.0))
                    .icons(&[Some(&glyphs::CHECK), Some(&glyphs::STAR), Some(&glyphs::SPARKLE)])
                    .icon(usize::MAX, &glyphs::STAR)
                    .trailing(0, el().key("dot").size(6.0, 6.0).fill(k.c.danger.fg))
                    .trailing(usize::MAX, el().size(6.0, 6.0))
                    .help(1, "Unavailable")
                    .help(usize::MAX, "Ignored")
                    .shortcut(usize::MAX, "F9")
                    .description(usize::MAX, "Ignored")
                    .controls(usize::MAX, "missing")
                    .segment_state(1, State::Disabled)
                    .on_pick(|s: &mut PickState, i, _| {
                        if i == 1 {
                            s.disabled_hits += 1;
                        }
                        s.picked = i;
                    })
                    .build(&k)
                    .key("bounded"),
            )
    }

    let mut rt = Runtime::new(PickState::default(), view, (400.0, 140.0), Env::new(true, 1.0));
    rt.frame(0.0);
    let els = rt.elements();
    let find = |suffix: &str| els.iter().find(|e| e.path.ends_with(suffix)).unwrap_or_else(|| panic!("no {suffix}"));
    assert_eq!(find("empty").role, "tablist");
    let seg0 = find("bounded/segment0").rect;
    let lbl0 = find("bounded/segment0/label").rect;
    assert!(lbl0[2] <= seg0[2], "huge label truncates within fixed segment: {lbl0:?} in {seg0:?}");
    assert_eq!(find("bounded/segment1").help.as_deref(), Some("Unavailable"));

    // Clicking a disabled segment fires no pick handler.
    let seg1 = find("bounded/segment1").rect;
    let (x, y) = (seg1[0] + seg1[2] * 0.5, seg1[1] + seg1[3] * 0.5);
    rt.pointer_down(x, y);
    rt.pointer_up(x, y);
    rt.frame(0.0);
    assert_eq!(rt.state.disabled_hits, 0);
    assert_eq!(rt.state.picked, 0);
}

fn grooved(selected: &usize, _: &mut Cx<usize>) -> El {
    let mut k = Kit::neutral(true);
    k.metrics.segmented = Some(rune_kit::SegmentedMetrics { height: 24.0, inset: 2.0, gap: 2.0, ..rune_kit::SegmentedMetrics::kit(&k) });
    let labels = ["Edit", "Color", "Export"];
    rune::col()
        .child(rune::row().child(SegmentedControl::new(&labels, Some(*selected)).fit().build(&k).key("fit")))
        .child(rune::row().child(SegmentedControl::new(&labels, Some(*selected)).width(Some(300.0)).build(&k).key("points")))
}

#[test]
fn an_inset_leaves_a_groove_around_the_pill_and_a_gap_between_segments() {
    let mut rt = Runtime::new(0usize, grooved, (600.0, 200.0), Env::new(true, 1.0));
    let by_path = |rt: &Runtime<usize>, suffix: &str| {
        let e = rt.elements().into_iter().find(|e| e.path.ends_with(suffix)).unwrap_or_else(|| panic!("no {suffix}"));
        (e.rect, e.radius)
    };
    for sel in [0usize, 2] {
        rt.state = sel;
        rt.invalidate();
        for _ in 0..120 { rt.frame(1.0 / 60.0); }
        for ctl in ["fit", "points"] {
            let (root, _) = by_path(&rt, &format!("/{ctl}"));
            let (pill, pill_r) = by_path(&rt, &format!("/{ctl}/indicator"));
            let (s0, _) = by_path(&rt, &format!("/{ctl}/segment0"));
            let (s1, _) = by_path(&rt, &format!("/{ctl}/segment1"));
            let (s2, _) = by_path(&rt, &format!("/{ctl}/segment2"));
            let target = [s0, s1, s2][sel];
            assert_eq!(root[3], 24.0, "{ctl}");
            assert_eq!((pill[3], pill_r), (20.0, 4.0), "{ctl}: 20pt pill with radius.md - inset corners");
            assert!((pill[1] - root[1] - 2.0).abs() < 0.01, "{ctl}: 2pt groove above the pill");
            assert!((s0[0] - root[0] - 2.0).abs() < 0.01, "{ctl}: 2pt groove before the first segment");
            assert!((root[0] + root[2] - s2[0] - s2[2] - 2.0).abs() < 0.01, "{ctl}: 2pt groove after the last");
            assert!((s1[0] - s0[0] - s0[2] - 2.0).abs() < 0.01, "{ctl}: 2pt gap between segments");
            assert!((0..4).all(|i| (pill[i] - target[i]).abs() < 0.01), "{ctl}: pill {pill:?} sits on segment {target:?}");
        }
    }
}
fn out_of_range(_: &usize, _: &mut Cx<usize>) -> El {
    // A selection past the last segment (a list that shrank before its selection did).
    rune::row().child(
        SegmentedControl::new(&["Без потерь", "Сбалансированное", "Максимум"], Some(3))
            .width(Some(392.0))
            .build(&fitting())
            .key("seg"),
    )
}

#[test]
fn a_selection_past_the_last_label_sized_segment_builds() {
    let mut rt = Runtime::new(0usize, out_of_range, (600.0, 100.0), Env::new(true, 1.0));
    rt.frame(0.0);
    assert!(rect(&rt, "segment1")[2] > rect(&rt, "segment0")[2], "label-sized segments still");
}

fn translated_default(selected: &usize, _: &mut Cx<usize>) -> El {
    rune::row().child(
        SegmentedControl::new(&["Без потерь", "Сбалансированное", "Максимум"], Some(*selected))
            .width(Some(392.0))
            .build(&Kit::neutral(true))
            .key("seg"),
    )
}

/// By default a long label takes no room from the others: the segments stay equal, as they
/// always were, and `labels_fit` says the long one is cut.
#[test]
fn by_default_segments_stay_equal_and_a_long_label_is_cut() {
    let labels = ["Без потерь", "Сбалансированное", "Максимум"];
    assert!(!SegmentedControl::new(&labels, None).width(Some(392.0)).labels_fit(&Kit::neutral(true)));
    let mut rt = Runtime::new(1usize, translated_default, (600.0, 100.0), Env::new(true, 1.0));
    for _ in 0..60 { rt.frame(1.0 / 60.0); }
    let widths: Vec<f32> = (0..3).map(|i| rect(&rt, &format!("segment{i}"))[2]).collect();
    assert!(widths.iter().all(|w| (w - widths[0]).abs() < 0.01), "equal segments: {widths:?}");
}

#[test]
fn icons_only_supports_explicit_segment_size_and_compact_defaults() {
    use rune::{Direction, Key, KeyEvent, el};
    use rune_kit::glyphs;

    fn view(selected: &usize, _: &mut Cx<usize>) -> El {
        let k = Kit::neutral(true);
        rune::col()
            .gap(8.0)
            .items_start()
            .child(
                SegmentedControl::icons_only(&[("Preview", &glyphs::EYE), ("Code", &glyphs::STAR)], Some(*selected))
                    .label("View mode")
                    .segment_size(27.0, 28.0)
                    .shortcut(0, "cmd+1")
                    .on_pick(|s: &mut usize, i, _| *s = i)
                    .build(&k)
                    .key("exact"),
            )
            .child(
                SegmentedControl::new(&["Preview", "Code"], Some(*selected))
                    .icons(&[Some(&glyphs::EYE), Some(&glyphs::STAR)])
                    .icon_only(true)
                    .help(0, "Rendered preview")
                    .help(1, "")
                    .build(&k)
                    .key("default-square"),
            )
            .child(
                SegmentedControl::new(&["A", "Very long hidden label"], Some(0))
                    .icons(&[Some(&glyphs::EYE), Some(&glyphs::STAR)])
                    .icon_only(true)
                    .width(Some(54.0))
                    .icon_size(16.0)
                    .build(&fitting())
                    .key("fixed-width"),
            )
            .child(
                SegmentedControl::icons_only(&[("Preview", &glyphs::EYE), ("Code", &glyphs::STAR)], Some(0))
                    .fit()
                    .build(&k)
                    .key("fit-icons"),
            )
            .child(
                SegmentedControl::icons_only(&[("Preview", &glyphs::EYE), ("Code", &glyphs::STAR)], Some(0))
                    .trailing(0, el().key("dot").size(6.0, 6.0).fill(k.c.danger.fg))
                    .build(&k)
                    .key("with-trailing"),
            )
            .child(
                rune::row().w(120.0).child(
                    SegmentedControl::icons_only(&[("Preview", &glyphs::EYE), ("Code", &glyphs::STAR)], Some(0))
                        .width(None)
                        .build(&k)
                        .key("fill"),
                ),
            )
            .child(
                rune::row().dir(Direction::Rtl).child(
                    SegmentedControl::icons_only(&[("Preview", &glyphs::EYE), ("Code", &glyphs::STAR)], Some(*selected))
                        .segment_size(27.0, 28.0)
                        .build(&k)
                        .key("rtl"),
                ),
            )
            .child(
                rune::row().dir(Direction::Rtl).child(
                    SegmentedControl::icons_only(&[("Preview", &glyphs::EYE), ("Code", &glyphs::STAR)], Some(*selected))
                        .width(Some(54.0))
                        .build(&k)
                        .key("rtl-width"),
                ),
            )
            .child(
                SegmentedControl::new(&["Text", "Default"], Some(0))
                    .build(&k)
                    .key("text-default"),
            )
    }

    let mut rt = Runtime::new(0usize, view, (640.0, 320.0), Env::new(true, 1.0));
    rt.frame(0.0);
    let els = rt.elements();
    let find = |suffix: &str| els.iter().find(|e| e.path.ends_with(suffix)).unwrap_or_else(|| panic!("no {suffix}"));
    let has = |suffix: &str| els.iter().any(|e| e.path.ends_with(suffix));

    // Explicit segment_size(27, 28) yields an exact 54×28 pill with 27×28 segments and centred 14pt icons.
    let exact = find("/exact").rect;
    assert_eq!((exact[2], exact[3]), (54.0, 28.0), "exact pill size: {exact:?}");
    let s0 = find("/exact/segment0").rect;
    let s1 = find("/exact/segment1").rect;
    assert_eq!((s0[2], s0[3]), (27.0, 28.0), "segment0: {s0:?}");
    assert_eq!((s1[2], s1[3]), (27.0, 28.0), "segment1: {s1:?}");
    assert!(!has("/exact/segment0/label") && !has("/exact/segment1/label"), "no text label rendered");
    let ic0 = find("/exact/segment0/icon").rect;
    assert_eq!((ic0[2], ic0[3]), (14.0, 14.0));
    assert!(((ic0[0] + ic0[2] * 0.5) - (s0[0] + s0[2] * 0.5)).abs() < 0.05, "icon0 centred horizontally: {ic0:?} in {s0:?}");
    assert!(((ic0[1] + ic0[3] * 0.5) - (s0[1] + s0[3] * 0.5)).abs() < 0.05, "icon0 centred vertically: {ic0:?} in {s0:?}");

    // Default tooltips come from labels (with optional shortcut); explicit help overrides or suppresses.
    let cmd1 = if cfg!(target_os = "macos") { "⌘1" } else { "Super+1" };
    assert_eq!(find("/exact/segment0").help.as_deref(), Some(format!("Preview  {cmd1}").as_str()));
    assert_eq!(find("/exact/segment1").help.as_deref(), Some("Code"));
    assert_eq!(find("/default-square/segment0").help.as_deref(), Some("Rendered preview"));
    assert_eq!(find("/default-square/segment1").help, None);

    // Default width in icon-only mode is compact square segments (28×28 -> 56×28), not 232pt.
    let sq = find("/default-square").rect;
    assert_eq!((sq[2], sq[3]), (56.0, 28.0), "default square icon-only pill: {sq:?}");
    assert_eq!(find("/default-square/segment0").rect[2], 28.0);
    assert_eq!(find("/default-square/segment1").rect[2], 28.0);

    // Fixed width with segments_fit_labels enabled stays equal in icon-only mode, centred, with custom icon_size.
    let fw = find("/fixed-width").rect;
    assert_eq!((fw[2], fw[3]), (54.0, 28.0));
    let fw0 = find("/fixed-width/segment0").rect;
    let fw1 = find("/fixed-width/segment1").rect;
    assert!((fw0[2] - 27.0).abs() < 0.01 && (fw1[2] - 27.0).abs() < 0.01, "hidden labels do not skew icon widths: {fw0:?} {fw1:?}");
    let fw_ic = find("/fixed-width/segment0/icon").rect;
    assert_eq!((fw_ic[2], fw_ic[3]), (16.0, 16.0));
    assert!(((fw_ic[0] + fw_ic[2] * 0.5) - (fw0[0] + fw0[2] * 0.5)).abs() < 0.05, "16pt icon centred in 27pt segment: {fw_ic:?} in {fw0:?}");
    assert!(
        SegmentedControl::new(&["A", "Very long hidden label"], Some(0))
            .icons(&[Some(&glyphs::EYE), Some(&glyphs::STAR)])
            .icon_only(true)
            .width(Some(54.0))
            .labels_fit(&fitting()),
        "icon_only reports labels_fit == true"
    );

    // Fit mode on icon-only segments produces compact squares without 12pt text padding.
    assert_eq!((find("/fit-icons").rect[2], find("/fit-icons").rect[3]), (56.0, 28.0));
    assert_eq!(find("/fit-icons/segment0").rect[2], 28.0);

    // Trailing element inside default icon-only control fits icon + gap + trailing cleanly.
    let wt0 = find("/with-trailing/segment0").rect;
    let wt_ic = find("/with-trailing/segment0/icon").rect;
    let wt_dot = find("/with-trailing/segment0/dot").rect;
    assert!(wt0[2] >= wt_ic[2] + 6.0 + wt_dot[2], "trailing element fits: {wt0:?}");

    // Fill mode stretches to parent and centres icons.
    assert_eq!(find("/fill").rect[2], 120.0);
    assert_eq!(find("/fill/segment0").rect[2], 60.0);
    assert_eq!(find("/fill/segment1").rect[2], 60.0);

    // Default text SegmentedControl stays unchanged (232×28).
    let td = find("/text-default").rect;
    assert_eq!((td[2], td[3]), (232.0, 28.0));

    // Clicking or pressing Right arrow moves selection and slides the raised indicator onto segment1 (both LTR and RTL).
    let (x, y) = (s0[0] + s0[2] * 0.5, s0[1] + s0[3] * 0.5);
    rt.pointer_down(x, y);
    rt.pointer_up(x, y);
    rt.frame(0.0);
    rt.key(KeyEvent::from(Key::Right));
    for _ in 0..120 { rt.frame(1.0 / 60.0); }
    assert_eq!(rt.state, 1, "Right arrow selects segment1");
    let els = rt.elements();
    let find = |suffix: &str| els.iter().find(|e| e.path.ends_with(suffix)).unwrap_or_else(|| panic!("no {suffix}"));
    let pill = find("/exact/indicator").rect;
    let target = find("/exact/segment1").rect;
    assert!((0..4).all(|i| (pill[i] - target[i]).abs() < 0.05), "LTR indicator {pill:?} vs segment1 {target:?}");
    let rtl_pill = find("/rtl/indicator").rect;
    let rtl_target = find("/rtl/segment1").rect;
    assert!((0..4).all(|i| (rtl_pill[i] - rtl_target[i]).abs() < 0.05), "RTL indicator {rtl_pill:?} vs segment1 {rtl_target:?}");
    let rtl_w_pill = find("/rtl-width/indicator").rect;
    let rtl_w_target = find("/rtl-width/segment1").rect;
    assert!((0..4).all(|i| (rtl_w_pill[i] - rtl_w_target[i]).abs() < 0.05), "RTL fixed-width indicator {rtl_w_pill:?} vs segment1 {rtl_w_target:?}");
}

#[test]
fn segment_size_metrics_grooves_fallback_and_edge_cases_work_cleanly() {
    use rune_kit::{SegmentedMetrics, glyphs};

    fn view(_: &(), _: &mut Cx<()>) -> El {
        let base = Kit::neutral(true);
        let mut compact = base.clone();
        compact.metrics.segmented = Some(SegmentedMetrics { height: 24.0, radius: 5.0, ..SegmentedMetrics::kit(&base) });
        let mut grooved = base.clone();
        grooved.metrics.segmented = Some(SegmentedMetrics { inset: 2.0, gap: 2.0, ..SegmentedMetrics::kit(&base) });

        rune::col()
            .gap(6.0)
            .items_start()
            .child(
                SegmentedControl::icons_only(&[("A", &glyphs::EYE), ("B", &glyphs::STAR)], Some(0))
                    .build(&compact)
                    .key("metrics-square"),
            )
            .child(
                SegmentedControl::icons_only(&[("Preview", &glyphs::EYE), ("Code", &glyphs::STAR)], Some(0))
                    .segment_size(24.0, 22.0)
                    .icon_size(12.0)
                    .build(&compact)
                    .key("compact-explicit"),
            )
            .child(
                SegmentedControl::icons_only(&[("Preview", &glyphs::EYE), ("Code", &glyphs::STAR)], Some(1))
                    .segment_size(25.0, 28.0)
                    .build(&grooved)
                    .key("grooved-seg"),
            )
            .child(
                SegmentedControl::new(&["Preview", "Fallback"], Some(0))
                    .icon(0, &glyphs::EYE)
                    .icon_only(true)
                    .build(&base)
                    .key("missing-icon-fallback"),
            )
            .child(
                SegmentedControl::icons_only::<&str>(&[], Some(0))
                    .segment_size(27.0, 28.0)
                    .build(&base)
                    .key("empty-icons"),
            )
            .child(
                SegmentedControl::icons_only(&[("A", &glyphs::EYE)], Some(5))
                    .segment_size(f32::NAN, -10.0)
                    .icon_size(f32::INFINITY)
                    .build(&base)
                    .key("sanitized"),
            )
    }

    let mut rt = Runtime::new((), view, (400.0, 400.0), Env::new(true, 1.0));
    rt.frame(0.0);
    let els = rt.elements();
    let find = |suffix: &str| els.iter().find(|e| e.path.ends_with(suffix)).unwrap_or_else(|| panic!("no {suffix}"));
    let has = |suffix: &str| els.iter().any(|e| e.path.ends_with(suffix));

    // Default icon-only sizing follows Kit::metrics.segmented (24pt height -> 24×24 squares, 5pt radius).
    let ms = find("/metrics-square");
    assert_eq!((ms.rect[2], ms.rect[3], ms.radius), (48.0, 24.0, 5.0));
    assert_eq!((find("/metrics-square/segment0").rect[2], find("/metrics-square/segment0").rect[3]), (24.0, 24.0));

    // Explicit segment_size overrides width/height while keeping theme radius; icon_size scales the glyph.
    let ce = find("/compact-explicit");
    assert_eq!((ce.rect[2], ce.rect[3], ce.radius), (48.0, 22.0, 5.0));
    let ce_ic = find("/compact-explicit/segment0/icon").rect;
    assert_eq!((ce_ic[2], ce_ic[3]), (12.0, 12.0));

    // Grooved segment_size(25, 28) with inset=2, gap=2 -> width = 2*25 + 4 + 2 = 56, height = 28, inner_h = 24.
    let g_root = find("/grooved-seg").rect;
    let g_s1 = find("/grooved-seg/segment1").rect;
    let g_pill = find("/grooved-seg/indicator").rect;
    assert_eq!((g_root[2], g_root[3]), (56.0, 28.0));
    assert_eq!((g_s1[2], g_s1[3]), (25.0, 24.0));
    assert!((0..4).all(|i| (g_pill[i] - g_s1[i]).abs() < 0.05), "grooved pill {g_pill:?} vs {g_s1:?}");

    // In icon_only(true), segments with an icon hide text and default their tooltip, while a
    // segment missing an icon falls back to rendering its text label so it is never blank.
    assert!(!has("/missing-icon-fallback/segment0/label"));
    assert_eq!(find("/missing-icon-fallback/segment0").help.as_deref(), Some("Preview"));
    assert_eq!(find("/missing-icon-fallback/segment1/label").text.as_deref(), Some("Fallback"));
    assert_eq!(find("/missing-icon-fallback/segment1").help, None);

    // Empty and sanitized inputs build cleanly with finite rects and no out-of-range indicator.
    assert_eq!(find("/empty-icons").rect[3], 28.0);
    assert!(!has("/empty-icons/indicator"));
    let san = find("/sanitized").rect;
    assert!(san.iter().all(|v| v.is_finite()) && san[2] >= 1.0 && san[3] >= 1.0, "sanitized: {san:?}");
    assert!(!has("/sanitized/indicator"), "out-of-range selection omits grid indicator");
}

const SECTIONS: [&str; 6] = ["General", "Appearance", "Notifications", "Privacy", "Accounts", "Advanced"];

#[derive(Clone, Copy)]
struct ScrollCfg {
    tabs: bool,
    scrolls: Option<bool>,
}

fn sections(cfg: &ScrollCfg, _: &mut Cx<ScrollCfg>) -> El {
    let k = Kit::neutral(true).with_text_scale(2.5);
    let mut control = SegmentedControl::new(&SECTIONS, Some(0)).fit();
    if cfg.tabs {
        control = control.as_tabs();
    }
    if let Some(on) = cfg.scrolls {
        control = control.scrolls(on);
    }
    rune::col().size(600.0, 200.0).child(rune::col().w(400.0).child(control.build(&k)))
}

fn at(rt: &Runtime<ScrollCfg>, key: &str) -> [f32; 4] {
    rt.elements()
        .into_iter()
        .find(|e| e.key.as_deref() == Some(key))
        .unwrap_or_else(|| panic!("no {key}"))
        .rect
}

#[test]
fn tabs_that_overflow_at_large_text_scroll_with_their_titles_whole() {
    let mut rt = Runtime::new(ScrollCfg { tabs: true, scrolls: None }, sections, (600.0, 200.0), Env::new(true, 1.0));
    for _ in 0..90 {
        rt.frame(1.0 / 60.0);
    }
    let viewport = at(&rt, "segments");
    assert!(viewport[2] <= 400.5, "tab row stays inside 400 pt pane: {viewport:?}");
    let label = rt
        .elements()
        .into_iter()
        .filter(|e| e.text.as_deref() == Some("Notifications"))
        .map(|e| e.rect[2])
        .next()
        .unwrap();
    assert!(at(&rt, "segment2")[2] >= label, "segment title shows whole");
    assert_eq!(rt.presented("overflow-start").unwrap().1, 0.0);
    assert!(rt.presented("overflow-end").unwrap().1 > 0.99, "trailing chevron visible");
    let before = at(&rt, "segment5")[0];
    let (x, y) = rt.find("overflow-end").unwrap();
    rt.pointer_move(x, y);
    rt.pointer_down(x, y);
    rt.pointer_up(x, y);
    for _ in 0..90 {
        rt.frame(1.0 / 60.0);
    }
    assert!(at(&rt, "segment5")[0] < before - 100.0, "pressing chevron pages the row");
}

#[test]
fn segmented_scrolls_defaults_and_overrides() {
    // Radio groups stay unscrolled unless explicitly opted in.
    let mut radio = Runtime::new(ScrollCfg { tabs: false, scrolls: None }, sections, (600.0, 200.0), Env::new(true, 1.0));
    radio.frame(0.0);
    assert!(radio.elements().into_iter().all(|e| e.key.as_deref() != Some("segments")));

    let mut radio_on = Runtime::new(ScrollCfg { tabs: false, scrolls: Some(true) }, sections, (600.0, 200.0), Env::new(true, 1.0));
    for _ in 0..90 {
        radio_on.frame(1.0 / 60.0);
    }
    assert!(at(&radio_on, "segments")[2] <= 400.5);
    assert!(radio_on.presented("overflow-end").unwrap().1 > 0.99);

    // Tab rows can opt out via scrolls(false).
    let mut tabs_off = Runtime::new(ScrollCfg { tabs: true, scrolls: Some(false) }, sections, (600.0, 200.0), Env::new(true, 1.0));
    tabs_off.frame(0.0);
    assert!(tabs_off.elements().into_iter().all(|e| e.key.as_deref() != Some("segments")));
}

#[test]
fn scrolling_segmented_control_keeps_groove_and_selected_rings_unclipped() {
    use rune::render::cpu_boot::{self, Scene, Target};
    use rune_kit::SegmentedMetrics;

    fn render_2x<S: 'static>(rt: &Runtime<S>, w: u32, h: u32) -> Vec<u8> {
        let mut px = vec![0u8; (w * h * 4) as usize];
        let core = rt.core();
        let mut scene = Scene::new(&core.instances, &core.text.atlas, &core.images, (w, h), [1.0; 4])
            .srgb_blend(core.srgb_blend())
            .fade_stops(core.fade_stops());
        let sn = core.spatial_nodes();
        if !sn.is_empty() {
            scene = scene.spatial_nodes(sn);
        }
        cpu_boot::paint(&scene, &mut Target::new(&mut px, w, h), 1).expect("cpu_boot paints");
        px
    }

    fn pixel_at(px: &[u8], stride_w: u32, x: u32, y: u32) -> [u8; 4] {
        let i = ((y * stride_w + x) * 4) as usize;
        [px[i], px[i + 1], px[i + 2], px[i + 3]]
    }

    fn view(sel: &usize, _: &mut Cx<usize>) -> El {
        let k = Kit::neutral(false);
        let seg = SegmentedControl::new(&["General", "Network", "Security"], Some(*sel))
            .as_tabs()
            .fit()
            .label("Sections")
            .build(&k)
            .key("seg");
        rune::col().w_full().h_full().center().fill(k.c.page).child(seg)
    }

    // Issue repro at 2x scale: check first, middle, and last segment.
    let (lw, lh) = (360.0f32, 120.0f32);
    let (pw, ph) = ((lw * 2.0) as u32, (lh * 2.0) as u32);
    for sel in 0..3usize {
        let mut rt = Runtime::new(sel, view, (lw, lh), Env::new(false, 2.0));
        rt.frame(0.0);
        rt.settle_all();
        rt.frame(1.0 / 60.0);

        let els = rt.elements();
        let find = |key: &str| els.iter().find(|e| e.key.as_deref() == Some(key)).unwrap_or_else(|| panic!("no {key}"));
        let groove = find("seg");
        let segments = find("segments");
        let ov_start = find("overflow-start");
        let ov_end = find("overflow-end");
        let ind = find("indicator");
        assert_eq!(segments.path, format!("{}/segments", groove.path), "sel={sel}: tree keeps seg/segments directly");
        assert_eq!(ov_start.path, format!("{}/overflow-start", groove.path), "sel={sel}: tree keeps seg/overflow-start directly");
        assert_eq!(ov_end.path, format!("{}/overflow-end", groove.path), "sel={sel}: tree keeps seg/overflow-end directly");
        assert_eq!(groove.rect[3], 28.0, "sel={sel}: groove keeps 28pt height");
        assert_eq!(ind.rect[3], 28.0, "sel={sel}: indicator keeps 28pt height");

        let px = render_2x(&rt, pw, ph);
        let bg = pixel_at(&px, pw, 4, 4);
        let cx = ((ind.rect[0] + ind.rect[2] * 0.5) * 2.0).round() as u32;
        let cy = ((ind.rect[1] + ind.rect[3] * 0.5) * 2.0).round() as u32;
        let x0 = (ind.rect[0] * 2.0).round() as u32;
        let x1 = ((ind.rect[0] + ind.rect[2]) * 2.0).round() as u32;
        let y0 = (ind.rect[1] * 2.0).round() as u32;
        let y1 = ((ind.rect[1] + ind.rect[3]) * 2.0).round() as u32;
        let fill = pixel_at(&px, pw, cx, y0 + 6);

        // Groove's outer 0.5pt ring (1 device px outside the 28pt box) is not clipped off.
        let above = pixel_at(&px, pw, cx, y0 - 1);
        let below = pixel_at(&px, pw, cx, y1);
        assert!(above[0] + 10 < bg[0], "sel={sel}: groove top ring visible (above={above:?}, bg={bg:?})");
        assert!(below[0] + 10 < bg[0], "sel={sel}: groove bottom ring visible (below={below:?}, bg={bg:?})");

        // Selected indicator's 0.5pt inset ring is visible on all four edges (including start of seg 0 / end of seg 2).
        let top_ring = pixel_at(&px, pw, cx, y0);
        let bot_ring = pixel_at(&px, pw, cx, y1 - 1);
        let left_ring = pixel_at(&px, pw, x0, cy);
        let right_ring = pixel_at(&px, pw, x1 - 1, cy);
        for (edge, p) in [("top", top_ring), ("bottom", bot_ring), ("left", left_ring), ("right", right_ring)] {
            assert!(p[0] + 10 < fill[0], "sel={sel}: indicator {edge} ring visible ({p:?} vs fill {fill:?})");
        }

        let groove_shadows = rt.presented_pose(&groove.path).unwrap().shadows().to_vec();
        assert_eq!(groove_shadows.len(), 1);
        assert!(!groove_shadows[0].inset && (groove_shadows[0].spread - 0.5).abs() < 1e-4);

        let ind_shadows = rt.presented_pose(&ind.path).unwrap().shadows().to_vec();
        assert_eq!(ind_shadows.len(), 1);
        assert!(ind_shadows[0].inset && (ind_shadows[0].spread - 0.5).abs() < 1e-4, "sel={sel}: indicator ring is inset when scrolling");
    }

    // Sibling paths: scrolling fill mode (column and row parents), grooved inset >= bw, and non-scrolling default.
    fn siblings(_: &(), _: &mut Cx<()>) -> El {
        let k = Kit::neutral(false);
        let mut grooved_k = k.clone();
        grooved_k.metrics.segmented = Some(SegmentedMetrics { inset: 2.0, gap: 2.0, ..SegmentedMetrics::kit(&k) });
        rune::col().w_full().h_full().items_start().child(
            rune::col()
                .w(300.0)
                .gap(8.0)
                .child(
                    SegmentedControl::new(&["One", "Two"], Some(0))
                        .width(None)
                        .scrolls(true)
                        .key("scroll-fill")
                        .build(&k),
                )
                .child(
                    rune::row().w(300.0).child(
                        SegmentedControl::new(&["One", "Two"], Some(0))
                            .width(None)
                            .scrolls(true)
                            .key("scroll-fill-row")
                            .build(&k),
                    ),
                )
                .child(
                    SegmentedControl::new(&["One", "Two"], Some(0))
                        .as_tabs()
                        .fit()
                        .key("scroll-grooved")
                        .build(&grooved_k),
                )
                .child(
                    SegmentedControl::new(&["One", "Two"], Some(0))
                        .as_tabs()
                        .fit()
                        .scrolls(false)
                        .key("no-scroll")
                        .build(&k),
                ),
        )
    }

    let mut rt = Runtime::new((), siblings, (360.0, 240.0), Env::new(false, 2.0));
    rt.frame(0.0);
    rt.settle_all();
    rt.frame(1.0 / 60.0);
    let els = rt.elements();
    let by_key = |key: &str| els.iter().find(|e| e.key.as_deref() == Some(key)).unwrap_or_else(|| panic!("no {key}"));
    let child_under = |root_key: &str, child_key: &str| {
        let p = &by_key(root_key).path;
        els.iter()
            .find(|e| e.key.as_deref() == Some(child_key) && e.path.starts_with(p) && e.path.as_bytes().get(p.len()) == Some(&b'/'))
            .unwrap_or_else(|| panic!("no {root_key}/{child_key}"))
    };

    // Scrolling fill mode fills parent width (column and row) for groove, segments viewport, and equal segments.
    for key in ["scroll-fill", "scroll-fill-row"] {
        assert_eq!(by_key(key).rect[2], 300.0, "{key}: groove fills 300pt");
        assert_eq!(child_under(key, "segments").rect[2], 300.0, "{key}: viewport fills 300pt");
        assert_eq!(child_under(key, "segment0").rect[2], 150.0, "{key}: segment0 gets half width");
        assert_eq!(child_under(key, "segment1").rect[2], 150.0, "{key}: segment1 gets half width");
    }
    let fill_seg0 = child_under("scroll-fill", "segment0");
    let fill_shadows = rt.presented_pose(&fill_seg0.path).unwrap().shadows().to_vec();
    assert!(fill_shadows.len() == 1 && fill_shadows[0].inset, "scroll-fill active ring is inset: {fill_shadows:?}");

    // Grooved scrolling control (inset 2.0 >= 0.5) keeps outer ring since it fits inside the viewport.
    let grooved_ind = child_under("scroll-grooved", "indicator");
    let grooved_shadows = rt.presented_pose(&grooved_ind.path).unwrap().shadows().to_vec();
    assert!(grooved_shadows.len() == 1 && !grooved_shadows[0].inset, "grooved indicator keeps outer ring: {grooved_shadows:?}");

    // Non-scrolling control keeps single-element outer ring unchanged.
    let plain_ind = child_under("no-scroll", "indicator");
    let plain_shadows = rt.presented_pose(&plain_ind.path).unwrap().shadows().to_vec();
    assert!(plain_shadows.len() == 1 && !plain_shadows[0].inset, "non-scrolling indicator keeps outer ring: {plain_shadows:?}");
}
