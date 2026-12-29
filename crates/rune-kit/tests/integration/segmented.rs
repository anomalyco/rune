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

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn scrolling_segmented_control_preserves_selected_ring_top_and_bottom() {
    use rune::render::cpu_boot::{self, Scene, Target};

    #[derive(Clone, Copy)]
    struct Case {
        dark: bool,
        scrolls: bool,
    }

    fn view(c: &Case, _: &mut Cx<Case>) -> El {
        let k = Kit::neutral(c.dark);
        let mut seg = SegmentedControl::new(&["General", "Network", "Security"], Some(1))
            .as_tabs()
            .fit()
            .label("Sections");
        if !c.scrolls {
            seg = seg.scrolls(false);
        }
        rune::col().w_full().h_full().center().fill(k.c.page).child(seg.build(&k).key("seg"))
    }

    fn render_cpu(rt: &Runtime<Case>, w: u32, h: u32) -> Vec<u8> {
        let mut px = vec![0u8; (w * h * 4) as usize];
        let core = rt.core();
        let mut scene = Scene::new(&core.instances, &core.text.atlas, &core.images, (w, h), [0.0; 4])
            .srgb_blend(core.srgb_blend())
            .fade_stops(core.fade_stops());
        let sn = core.spatial_nodes();
        if !sn.is_empty() {
            scene = scene.spatial_nodes(sn);
        }
        cpu_boot::paint(&scene, &mut Target::new(&mut px, w, h), 1).expect("cpu_boot paints");
        px
    }

    fn px_at(buf: &[u8], w: u32, x: u32, y: u32) -> [u8; 4] {
        let i = ((y * w + x) * 4) as usize;
        [buf[i], buf[i + 1], buf[i + 2], buf[i + 3]]
    }

    fn find_el(rt: &Runtime<Case>, key: &str) -> rune::ElementInfo {
        rt.elements().into_iter().find(|e| e.key.as_deref() == Some(key)).unwrap_or_else(|| panic!("no {key}"))
    }

    for scale in [1.0_f32, 2.0] {
        for dark in [false, true] {
            let (lw, lh) = (360.0_f32, 120.0_f32);
            let (pw, ph) = ((lw * scale) as u32, (lh * scale) as u32);

            let mut scroll_rt = Runtime::new(Case { dark, scrolls: true }, view, (lw, lh), Env::new(dark, scale));
            let mut plain_rt = Runtime::new(Case { dark, scrolls: false }, view, (lw, lh), Env::new(dark, scale));
            scroll_rt.frame(0.0);
            plain_rt.frame(0.0);

            let scroll_seg = find_el(&scroll_rt, "seg");
            let plain_seg = find_el(&plain_rt, "seg");
            assert_eq!(scroll_seg.rect, plain_seg.rect, "outer groove rect (scale={scale}, dark={dark})");
            assert!((scroll_seg.rect[3] - 28.0).abs() < 0.01);
            assert!(!scroll_seg.clips, "outer groove must not clip viewport's vertical ring headroom");

            let scroll_ind = find_el(&scroll_rt, "indicator");
            let plain_ind = find_el(&plain_rt, "indicator");
            assert_eq!(scroll_ind.rect, plain_ind.rect, "indicator rect (scale={scale}, dark={dark})");

            let vp = find_el(&scroll_rt, "segments");
            assert!(vp.rect[1] <= scroll_ind.rect[1] - 0.5, "top headroom: vp={:?} ind={:?}", vp.rect, scroll_ind.rect);
            assert!(
                vp.rect[1] + vp.rect[3] >= scroll_ind.rect[1] + scroll_ind.rect[3] + 0.5,
                "bottom headroom: vp={:?} ind={:?}",
                vp.rect,
                scroll_ind.rect,
            );
            assert_eq!(vp.rect[2], scroll_seg.rect[2], "viewport width matches groove");

            let scroll_px = render_cpu(&scroll_rt, pw, ph);
            let plain_px = render_cpu(&plain_rt, pw, ph);

            let mid_x = ((scroll_ind.rect[0] + scroll_ind.rect[2] * 0.5) * scale).round() as u32;
            let top_ring_y = (scroll_ind.rect[1] * scale).round() as u32 - 1;
            let bot_ring_y = ((scroll_ind.rect[1] + scroll_ind.rect[3]) * scale).round() as u32;
            let bg = px_at(&plain_px, pw, 4, 4);

            let plain_top = px_at(&plain_px, pw, mid_x, top_ring_y);
            let plain_bot = px_at(&plain_px, pw, mid_x, bot_ring_y);
            let scroll_top = px_at(&scroll_px, pw, mid_x, top_ring_y);
            let scroll_bot = px_at(&scroll_px, pw, mid_x, bot_ring_y);

            assert_ne!(plain_top, bg, "reference top ring is painted (scale={scale}, dark={dark})");
            assert_ne!(plain_bot, bg, "reference bottom ring is painted (scale={scale}, dark={dark})");
            assert_eq!(scroll_top, plain_top, "top ring matches non-scrolling (scale={scale}, dark={dark})");
            assert_eq!(scroll_bot, plain_bot, "bottom ring matches non-scrolling (scale={scale}, dark={dark})");
        }
    }
}

#[test]
fn scrolling_segmented_control_bleed_follows_look_inset_and_focus_ring() {
    use rune_kit::{FocusRingMetrics, SegmentedLook, SegmentedMetrics};

    fn view(_: &(), _: &mut Cx<()>) -> El {
        let base = Kit::neutral(false);
        let mut inset_k = Kit::neutral(false);
        inset_k.metrics.segmented = Some(SegmentedMetrics { inset: 2.0, ..SegmentedMetrics::kit(&inset_k) });
        let mut focus_k = Kit::neutral(false);
        focus_k.metrics.focus_ring = Some(FocusRingMetrics { width: 2.0, offset: 2.0 });
        let recessed = SegmentedLook::recessed(&base);

        rune::col().size(400.0, 300.0).child(
            rune::col()
                .w(240.0)
                .gap(12.0)
                .child(SegmentedControl::new(&["A", "B"], Some(0)).key("flat").as_tabs().fit().flat().build(&base))
                .child(SegmentedControl::new(&["A", "B"], Some(0)).key("inset").as_tabs().fit().build(&inset_k))
                .child(SegmentedControl::new(&["A", "B"], Some(0)).key("recessed").as_tabs().fit().look(recessed).build(&base))
                .child(SegmentedControl::new(&["A", "B"], Some(0)).key("focus").as_tabs().fit().build(&focus_k))
                .child(SegmentedControl::new(&SECTIONS, Some(1)).key("wide").as_tabs().fit().build(&base)),
        )
    }

    let mut rt = Runtime::new((), view, (400.0, 300.0), Env::new(false, 1.0));
    rt.frame(0.0);
    let els = rt.elements();
    let by_key = |k: &str| els.iter().find(|e| e.key.as_deref() == Some(k)).unwrap_or_else(|| panic!("no {k}"));
    let under = |root: &str, child: &str| {
        let rp = &by_key(root).path;
        els.iter()
            .find(|e| e.key.as_deref() == Some(child) && e.path.starts_with(rp) && e.path.as_bytes().get(rp.len()) == Some(&b'/'))
            .unwrap_or_else(|| panic!("no {root}/{child}"))
    };

    for root in ["flat", "inset", "recessed", "focus", "wide"] {
        assert!((by_key(root).rect[3] - 28.0).abs() < 0.01, "{root} groove stays 28 pt tall: {:?}", by_key(root).rect);
    }
    assert!((under("flat", "segments").rect[3] - 28.0).abs() < 0.01, "flat needs no extra bleed");
    assert!((under("inset", "segments").rect[3] - 28.0).abs() < 0.01, "2 pt inset already encloses 0.5 pt ring");
    assert!(under("recessed", "segments").rect[3] > 28.0, "recessed elevation gets vertical headroom");

    let focus_vp = under("focus", "segments").rect;
    let focus_ind = under("focus", "indicator").rect;
    assert!(focus_vp[1] <= focus_ind[1] - 4.0 + 0.01, "focus top headroom: vp={focus_vp:?} ind={focus_ind:?}");
    assert!(
        focus_vp[1] + focus_vp[3] >= focus_ind[1] + focus_ind[3] + 4.0 - 0.01,
        "focus bottom headroom: vp={focus_vp:?} ind={focus_ind:?}",
    );

    let wide = by_key("wide").rect;
    let chevron = under("wide", "overflow-end").rect;
    assert!((chevron[1] - wide[1]).abs() < 0.01 && (chevron[3] - wide[3]).abs() < 0.01, "chevron matches groove: {chevron:?} vs {wide:?}");
    assert!(under("wide", "segments").rect[2] <= 240.5, "overflowing viewport stays within 240 pt pane");
}
