use rune::{TextEdit, col, row, text_input};

use super::*;

fn elem_by_key<S: 'static>(rt: &rune::Runtime<S>, key: &str) -> rune::runtime::ElementInfo {
    rt.elements()
        .into_iter()
        .find(|e| e.key.as_deref() == Some(key))
        .unwrap_or_else(|| panic!("missing element key {key:?}"))
}

fn child_by_suffix<S: 'static>(
    rt: &rune::Runtime<S>,
    parent_key: &str,
    suffix: &str,
) -> rune::runtime::ElementInfo {
    let needle = format!("/{parent_key}/");
    rt.elements()
        .into_iter()
        .find(|e| e.path.contains(&needle) && e.path.ends_with(suffix))
        .unwrap_or_else(|| panic!("missing child ending with {suffix:?} under {parent_key:?}"))
}

fn children_by_key<S: 'static>(
    rt: &rune::Runtime<S>,
    parent_key: &str,
    child_key: &str,
) -> Vec<rune::runtime::ElementInfo> {
    let needle = format!("/{parent_key}/");
    rt.elements()
        .into_iter()
        .filter(|e| e.key.as_deref() == Some(child_key) && e.path.contains(&needle))
        .collect()
}

fn center(r: [f32; 4]) -> (f32, f32) {
    (r[0] + r[2] * 0.5, r[1] + r[3] * 0.5)
}

fn hover_tip<S: 'static>(rt: &mut rune::Runtime<S>, x: f32, y: f32) -> Option<String> {
    rt.pointer_move(-10.0, -10.0);
    rt.frame(1.0 / 60.0);
    rt.pointer_move(x, y);
    rt.frame(1.0 / 60.0);
    rt.frame(1.0 / 60.0);
    rt.frame(rt.help_delay + 0.05);
    rt.help_tooltip().map(|(t, _)| t.to_owned())
}

fn borderline_title(k: &Kit, lo: f32, hi: f32) -> String {
    let font = tab::title_font(k);
    let mut s = String::from("tab");
    while rune::text::measure(&s, &[], font, None).0 <= lo {
        s.push('a');
    }
    let w = rune::text::measure(&s, &[], font, None).0;
    assert!(w > lo && w < hi, "expected borderline width in ({lo}, {hi}), got {w} for {s:?}");
    s
}

#[test]
fn horizontal_scroll_auto_help_only_when_truncated_or_hidden() {
    const LONG: &str = "Very Long Project Document Name That Definitely Overflows";
    const ACTIVE_LONG: &str = "Active Document Name That Also Overflows Its Max Width";

    #[derive(Default)]
    struct S {
        max_w: f32,
    }

    fn view(s: &S, _: &mut rune::Cx<S>) -> El {
        let k = Kit::neutral(true);
        let strip = TabStrip::new("strip", TabOrientation::Horizontal)
            .overflow(TabOverflow::Scroll { fade_width: 16.0 })
            .tab_max_width(s.max_w)
            .active(Some("active-long"))
            .on_close(|_: &mut S, _, _| {})
            .tabs([
                TabItem::new("short", "Proje1"),
                TabItem::new("tiny-plain", "Hi").closable(false),
                TabItem::new("long", LONG),
                TabItem::new("active-long", ACTIVE_LONG),
            ])
            .build(&k);
        row().w_full().h(40.0).child(strip)
    }

    let mut rt = rune::Runtime::new(
        S { max_w: 140.0 },
        view,
        (900.0, 60.0),
        rune::Env::new(true, 1.0),
    );
    rt.frame(0.0);
    rt.settle_all();
    rt.frame(1.0 / 60.0);

    // Fitting Full label does not show a redundant tooltip.
    let short_lbl = child_by_suffix(&rt, "t-short", "/label");
    assert!(!short_lbl.text_cut);
    assert_eq!(short_lbl.help, None);
    let (sx, sy) = center(short_lbl.rect);
    assert_eq!(hover_tip(&mut rt, sx, sy), None);

    // Short non-closable content-width tab in the Compact width band keeps a visible fitting label.
    let tiny_slot = elem_by_key(&rt, "t-tiny-plain");
    assert!(tiny_slot.rect[2] > 44.0 && tiny_slot.rect[2] <= 64.0, "got width {}", tiny_slot.rect[2]);
    let tiny_lbl = child_by_suffix(&rt, "t-tiny-plain", "/label");
    assert!(!tiny_lbl.text_cut);
    assert_eq!(tiny_slot.help, None);
    let (tx, ty) = center(tiny_lbl.rect);
    assert_eq!(hover_tip(&mut rt, tx, ty), None);

    // Capped long inactive & active labels surface their tooltip on the whole tab slot, not only the label node.
    let long_slot = elem_by_key(&rt, "t-long");
    let long_lbl = child_by_suffix(&rt, "t-long", "/label");
    assert!(long_lbl.text_cut);
    assert_eq!(long_lbl.help, None);
    assert_eq!(long_slot.help.as_deref(), Some(LONG));
    let (lx, ly) = center(long_lbl.rect);
    assert_eq!(hover_tip(&mut rt, lx, ly).as_deref(), Some(LONG));

    let active_lbl = child_by_suffix(&rt, "t-active-long", "/label");
    assert!(active_lbl.text_cut);
    let (ax, ay) = center(active_lbl.rect);
    assert_eq!(hover_tip(&mut rt, ax, ay).as_deref(), Some(ACTIVE_LONG));

    // When clamped tightly enough that a closable Scroll tab hides its title on hover, the slot carries El::help(title).
    rt.update(|s, _| s.max_w = 54.0);
    rt.frame(0.0);
    rt.settle_all();
    rt.frame(1.0 / 60.0);
    let clamped = elem_by_key(&rt, "t-long");
    assert_eq!(clamped.rect[2], 54.0);
    assert_eq!(clamped.help.as_deref(), Some(LONG));
    assert_eq!(hover_tip(&mut rt, clamped.rect[0] + 10.0, clamped.rect[1] + 14.0).as_deref(), Some(LONG));
}

#[test]
fn horizontal_shrink_then_scroll_full_borderline_compact_icon_only_and_pinned() {
    const LONG: &str = "Long Inactive ShrinkThenScroll Tab Title";
    const ACTIVE_LONG: &str = "Long Active ShrinkThenScroll Tab Title";
    const PIN_TITLE: &str = "Pinned Workspace";

    struct S {
        tab_w: f32,
        borderline: String,
    }

    fn view(s: &S, _: &mut rune::Cx<S>) -> El {
        let k = Kit::neutral(true);
        let strip = TabStrip::new("strip", TabOrientation::Horizontal)
            .overflow(TabOverflow::ShrinkThenScroll {
                min_width: s.tab_w,
                max_width: s.tab_w,
                pinned_width: 36.0,
                fade_width: 16.0,
            })
            .active(Some("active-long"))
            .on_close(|_: &mut S, _, _| {})
            .tabs([
                TabItem::new("pin", PIN_TITLE).pinned(true),
                TabItem::new("short", "Home"),
                TabItem::new("border", s.borderline.as_str()),
                TabItem::new("long", LONG),
                TabItem::new("active-long", ACTIVE_LONG),
            ])
            .build(&k);
        row().w_full().h(40.0).child(strip)
    }

    let k = Kit::neutral(true);
    // At tab_w = 140 pt: title wrap = 140 - 34 = 106 pt; rest = 102 pt; hovered = 82 pt.
    let borderline = borderline_title(&k, 85.0, 99.0);
    let mut rt = rune::Runtime::new(
        S { tab_w: 140.0, borderline: borderline.clone() },
        view,
        (900.0, 60.0),
        rune::Env::new(true, 1.0),
    );
    rt.frame(0.0);
    rt.settle_all();
    rt.frame(1.0 / 60.0);

    // Pinned tab always gets slot-level El::help(title).
    let pin = elem_by_key(&rt, "t-pin");
    assert_eq!(pin.help.as_deref(), Some(PIN_TITLE));
    let (px, py) = center(pin.rect);
    assert_eq!(hover_tip(&mut rt, px, py).as_deref(), Some(PIN_TITLE));

    // Short inactive tab stays silent on hover.
    let short_hovered = child_by_suffix(&rt, "t-short", "/hovered/label");
    let (sx, sy) = center(short_hovered.rect);
    assert_eq!(hover_tip(&mut rt, sx, sy), None);

    // Long inactive tab swaps to hovered/label on hover and surfaces its tooltip.
    let long_hovered = child_by_suffix(&rt, "t-long", "/hovered/label");
    assert!(long_hovered.text_cut);
    let (lx, ly) = center(long_hovered.rect);
    assert_eq!(hover_tip(&mut rt, lx, ly).as_deref(), Some(LONG));

    // Borderline inactive tab fits at rest but truncates in hovered/label under hover.
    rt.pointer_move(-10.0, -10.0);
    rt.frame(1.0 / 60.0);
    let border_rest = child_by_suffix(&rt, "t-border", "/rest/label");
    let border_hov = child_by_suffix(&rt, "t-border", "/hovered/label");
    assert!(!border_rest.text_cut, "borderline title should fit at rest");
    assert_eq!(border_rest.help, None);
    assert!(border_hov.text_cut, "borderline title should truncate when hovered slot opens");
    let (bx, by) = center(border_hov.rect);
    assert_eq!(hover_tip(&mut rt, bx, by).as_deref(), Some(borderline.as_str()));

    // Long active tab shows tooltip over its label.
    let active_lbl = child_by_suffix(&rt, "t-active-long", "/label");
    let (ax, ay) = center(active_lbl.rect);
    assert_eq!(hover_tip(&mut rt, ax, ay).as_deref(), Some(ACTIVE_LONG));

    // Compact density (56 pt): title hides on hover, so slot carries El::help(title) with no duplicate label help.
    rt.update(|s, _| s.tab_w = 56.0);
    rt.frame(0.0);
    rt.settle_all();
    rt.frame(1.0 / 60.0);
    let compact_inactive = elem_by_key(&rt, "t-short");
    assert_eq!(compact_inactive.help.as_deref(), Some("Home"));
    assert!(children_by_key(&rt, "t-short", "label").iter().all(|e| e.help.is_none()));
    assert_eq!(
        hover_tip(&mut rt, compact_inactive.rect[0] + 10.0, compact_inactive.rect[1] + 14.0).as_deref(),
        Some("Home")
    );
    let compact_active = elem_by_key(&rt, "t-active-long");
    assert_eq!(compact_active.help.as_deref(), Some(ACTIVE_LONG));
    assert_eq!(
        hover_tip(&mut rt, compact_active.rect[0] + 10.0, compact_active.rect[1] + 14.0).as_deref(),
        Some(ACTIVE_LONG)
    );

    // IconOnly density (36 pt): label is omitted, slot carries El::help(title).
    rt.update(|s, _| s.tab_w = 36.0);
    rt.frame(0.0);
    rt.settle_all();
    rt.frame(1.0 / 60.0);
    let icon_tab = elem_by_key(&rt, "t-short");
    assert!(children_by_key(&rt, "t-short", "label").is_empty());
    assert_eq!(icon_tab.help.as_deref(), Some("Home"));
    let (ix, iy) = center(icon_tab.rect);
    assert_eq!(hover_tip(&mut rt, ix, iy).as_deref(), Some("Home"));
}

#[test]
fn vertical_strip_supports_title_subtitle_and_pinned_auto_help() {
    const LONG_TITLE: &str = "Long Vertical Session Title That Overflows";
    const LONG_SUB: &str = "workspace/packages/very-long-project-directory-name";

    struct S;
    fn view(_: &S, _: &mut rune::Cx<S>) -> El {
        let k = Kit::neutral(true);
        let strip = TabStrip::new("side", TabOrientation::Vertical)
            .active(Some("active"))
            .on_close(|_: &mut S, _, _| {})
            .tabs([
                TabItem::new("pin", "Pinned Vertical").pinned(true),
                TabItem::new("short", "App").subtitle("core"),
                TabItem::new("long", LONG_TITLE).subtitle(LONG_SUB),
                TabItem::new("active", LONG_TITLE).subtitle(LONG_SUB),
            ])
            .build(&k);
        col().w(150.0).h(260.0).child(strip)
    }

    let mut rt = rune::Runtime::new(S, view, (150.0, 260.0), rune::Env::new(true, 1.0));
    rt.frame(0.0);
    rt.settle_all();
    rt.frame(1.0 / 60.0);

    let pin = elem_by_key(&rt, "t-pin");
    let (px, py) = center(pin.rect);
    assert_eq!(hover_tip(&mut rt, px, py).as_deref(), Some("Pinned Vertical"));

    let short_title = child_by_suffix(&rt, "t-short", "/hovered/label");
    let short_sub = child_by_suffix(&rt, "t-short", "/subtitle");
    assert_eq!(hover_tip(&mut rt, center(short_title.rect).0, center(short_title.rect).1), None);
    assert_eq!(hover_tip(&mut rt, center(short_sub.rect).0, center(short_sub.rect).1), None);

    let long_title = child_by_suffix(&rt, "t-long", "/hovered/label");
    let long_sub = child_by_suffix(&rt, "t-long", "/subtitle");
    assert!(long_title.text_cut);
    assert!(long_sub.text_cut);
    assert_eq!(hover_tip(&mut rt, center(long_title.rect).0, center(long_title.rect).1).as_deref(), Some(LONG_TITLE));
    assert_eq!(hover_tip(&mut rt, center(long_sub.rect).0, center(long_sub.rect).1).as_deref(), Some(LONG_SUB));

    let active_title = child_by_suffix(&rt, "t-active", "/label");
    let active_sub = child_by_suffix(&rt, "t-active", "/subtitle");
    assert_eq!(hover_tip(&mut rt, center(active_title.rect).0, center(active_title.rect).1).as_deref(), Some(LONG_TITLE));
    assert_eq!(hover_tip(&mut rt, center(active_sub.rect).0, center(active_sub.rect).1).as_deref(), Some(LONG_SUB));
}

#[test]
fn explicit_help_overrides_without_shadowing_and_empty_suppresses() {
    const LONG: &str = "Very Long File Name That Definitely Truncates In Narrow Tabs";
    const SUB: &str = "very/deeply/nested/workspace/subdirectory/path";

    struct S;
    fn view(_: &S, _: &mut rune::Cx<S>) -> El {
        let k = Kit::neutral(true);
        let horiz = TabStrip::new("h", TabOrientation::Horizontal)
            .overflow(TabOverflow::ShrinkThenScroll {
                min_width: 120.0,
                max_width: 120.0,
                pinned_width: 36.0,
                fade_width: 16.0,
            })
            .on_close(|_: &mut S, _, _| {})
            .tabs([
                TabItem::new("pin-custom", "Pinned").pinned(true).help("Custom pinned tip"),
                TabItem::new("pin-muted", "Pinned").pinned(true).help(""),
                TabItem::new("custom", LONG).help("/src/main.rs").status(Some(TabItemStatus::Unread)),
                TabItem::new("muted", LONG).help(""),
                TabItem::new("decorated", LONG).help("").decorate(|e, _| e.help("From decorate")),
            ])
            .build(&k);
        let compact = TabStrip::<S>::new("c", TabOrientation::Horizontal)
            .overflow(TabOverflow::ShrinkThenScroll {
                min_width: 54.0,
                max_width: 54.0,
                pinned_width: 36.0,
                fade_width: 16.0,
            })
            .tabs([
                TabItem::new("c-custom", "Alpha").help("Custom compact"),
                TabItem::new("c-muted", "Beta").help(""),
            ])
            .build(&k);
        let vert = TabStrip::<S>::new("v", TabOrientation::Vertical)
            .tabs([
                TabItem::new("v-custom", LONG).subtitle(SUB).help("/abs/file.rs"),
                TabItem::new("v-muted", LONG).subtitle(SUB).help(""),
            ])
            .build(&k);
        col().w(620.0).h(220.0).gap(8.0)
            .child(row().w_full().h(32.0).child(horiz))
            .child(row().w(200.0).h(32.0).child(compact))
            .child(col().w(140.0).h(120.0).child(vert))
    }

    let mut rt = rune::Runtime::new(S, view, (620.0, 220.0), rune::Env::new(true, 1.0));
    rt.frame(0.0);
    rt.settle_all();
    rt.frame(1.0 / 60.0);

    // Pinned custom vs suppressed.
    let (px, py) = center(elem_by_key(&rt, "t-pin-custom").rect);
    assert_eq!(hover_tip(&mut rt, px, py).as_deref(), Some("Custom pinned tip"));
    let (mx, my) = center(elem_by_key(&rt, "t-pin-muted").rect);
    assert_eq!(hover_tip(&mut rt, mx, my), None);

    // Explicit help on truncated horizontal tab is not shadowed by the inner label, and preserves status description.
    let custom_slot = elem_by_key(&rt, "t-custom");
    assert_eq!(custom_slot.description.as_deref(), Some("Unread"));
    let custom_lbl = child_by_suffix(&rt, "t-custom", "/label");
    assert!(custom_lbl.text_cut);
    assert_eq!(custom_lbl.help, None);
    assert_eq!(hover_tip(&mut rt, center(custom_lbl.rect).0, center(custom_lbl.rect).1).as_deref(), Some("/src/main.rs"));
    assert_eq!(hover_tip(&mut rt, custom_slot.rect[0] + 10.0, custom_slot.rect[1] + 14.0).as_deref(), Some("/src/main.rs"));

    // `.help("")` suppresses automatic tooltip, and lets `decorate(|e, _| e.help(...))` work unshadowed.
    let muted_lbl = child_by_suffix(&rt, "t-muted", "/hovered/label");
    assert!(muted_lbl.text_cut);
    assert_eq!(hover_tip(&mut rt, center(muted_lbl.rect).0, center(muted_lbl.rect).1), None);

    let dec_lbl = child_by_suffix(&rt, "t-decorated", "/hovered/label");
    assert!(dec_lbl.text_cut);
    assert_eq!(hover_tip(&mut rt, center(dec_lbl.rect).0, center(dec_lbl.rect).1).as_deref(), Some("From decorate"));

    // Compact custom vs suppressed.
    let (ccx, ccy) = center(elem_by_key(&rt, "t-c-custom").rect);
    assert_eq!(hover_tip(&mut rt, ccx, ccy).as_deref(), Some("Custom compact"));
    let (cmx, cmy) = center(elem_by_key(&rt, "t-c-muted").rect);
    assert_eq!(hover_tip(&mut rt, cmx, cmy), None);

    // Vertical two-line explicit help skips both title and subtitle automatic help.
    let vc_title = child_by_suffix(&rt, "t-v-custom", "/hovered/label");
    let vc_sub = child_by_suffix(&rt, "t-v-custom", "/subtitle");
    assert!(vc_title.text_cut && vc_sub.text_cut);
    assert_eq!(vc_title.help, None);
    assert_eq!(vc_sub.help, None);
    assert_eq!(hover_tip(&mut rt, center(vc_title.rect).0, center(vc_title.rect).1).as_deref(), Some("/abs/file.rs"));
    assert_eq!(hover_tip(&mut rt, center(vc_sub.rect).0, center(vc_sub.rect).1).as_deref(), Some("/abs/file.rs"));

    let vm_title = child_by_suffix(&rt, "t-v-muted", "/hovered/label");
    let vm_sub = child_by_suffix(&rt, "t-v-muted", "/subtitle");
    assert_eq!(hover_tip(&mut rt, center(vm_title.rect).0, center(vm_title.rect).1), None);
    assert_eq!(hover_tip(&mut rt, center(vm_sub.rect).0, center(vm_sub.rect).1), None);
}

#[test]
fn strip_toggle_and_inline_editor_suppress_auto_help_and_lazy_tabs_match() {
    const LONG: &str = "Very Long Title That Truncates Everywhere In The Strip";
    const SUB: &str = "very/long/vertical/subtitle/that/truncates";

    struct S {
        edit_v: TextEdit,
        edit_c: TextEdit,
    }

    fn view(s: &S, _: &mut rune::Cx<S>) -> El {
        let k = Kit::neutral(true);
        let opt_out = TabStrip::<S>::new("off", TabOrientation::Horizontal)
            .help_when_truncated(false)
            .overflow(TabOverflow::ShrinkThenScroll {
                min_width: 120.0,
                max_width: 120.0,
                pinned_width: 36.0,
                fade_width: 16.0,
            })
            .tabs([
                TabItem::new("off-pin", "Pinned Off").pinned(true),
                TabItem::new("off-long", LONG),
                TabItem::new("off-explicit", LONG).help("Still shown"),
            ])
            .build(&k);
        let opt_out_compact = TabStrip::<S>::new("off-c", TabOrientation::Horizontal)
            .help_when_truncated(false)
            .overflow(TabOverflow::ShrinkThenScroll {
                min_width: 54.0,
                max_width: 54.0,
                pinned_width: 36.0,
                fade_width: 16.0,
            })
            .tabs([TabItem::new("off-compact", "Compact Off")])
            .build(&k);
        let editing_compact = TabStrip::<S>::new("ed-c", TabOrientation::Horizontal)
            .overflow(TabOverflow::ShrinkThenScroll {
                min_width: 54.0,
                max_width: 54.0,
                pinned_width: 36.0,
                fade_width: 16.0,
            })
            .tabs([TabItem::new("ed-compact", "Renaming Compact").editor(text_input(&s.edit_c, k.ty.ui_compact).key("ed-c-in"))])
            .build(&k);
        let editing_vert = TabStrip::<S>::new("ed-v", TabOrientation::Vertical)
            .tabs([TabItem::new("ed-vert", LONG).subtitle(SUB).editor(text_input(&s.edit_v, k.ty.ui_compact).key("ed-v-in"))])
            .build(&k);
        let lazy = TabStrip::<S>::new("lazy", TabOrientation::Horizontal)
            .overflow(TabOverflow::Scroll { fade_width: 16.0 })
            .tab_max_width(120.0)
            .lazy_tabs(
                vec![
                    TabSlot { id: "lz-pin".into(), pinned: true, two_line: false, keep: false },
                    TabSlot { id: "lz-long".into(), pinned: false, two_line: false, keep: false },
                    TabSlot { id: "lz-muted".into(), pinned: false, two_line: false, keep: false },
                ],
                |i| match i {
                    0 => TabItem::new("lz-pin", "Lazy Pinned").pinned(true),
                    1 => TabItem::new("lz-long", LONG),
                    _ => TabItem::new("lz-muted", LONG).help(""),
                },
            )
            .build(&k);
        col().w(500.0).h(260.0).gap(6.0)
            .child(row().w_full().h(32.0).child(opt_out))
            .child(row().w(120.0).h(32.0).child(opt_out_compact))
            .child(row().w(120.0).h(32.0).child(editing_compact))
            .child(col().w(140.0).h(70.0).child(editing_vert))
            .child(row().w_full().h(32.0).child(lazy))
    }

    let mut rt = rune::Runtime::new(
        S { edit_v: TextEdit::new("edit"), edit_c: TextEdit::new("edit") },
        view,
        (500.0, 260.0),
        rune::Env::new(true, 1.0),
    );
    rt.frame(0.0);
    rt.settle_all();
    rt.frame(1.0 / 60.0);

    // `help_when_truncated(false)` suppresses automatic tooltips across densities while preserving explicit `.help(...)`.
    let (opx, opy) = center(elem_by_key(&rt, "t-off-pin").rect);
    assert_eq!(hover_tip(&mut rt, opx, opy), None);
    let off_lbl = child_by_suffix(&rt, "t-off-long", "/hovered/label");
    assert_eq!(hover_tip(&mut rt, center(off_lbl.rect).0, center(off_lbl.rect).1), None);
    let (ocx, ocy) = center(elem_by_key(&rt, "t-off-compact").rect);
    assert_eq!(hover_tip(&mut rt, ocx, ocy), None);
    let exp_lbl = child_by_suffix(&rt, "t-off-explicit", "/hovered/label");
    assert_eq!(hover_tip(&mut rt, center(exp_lbl.rect).0, center(exp_lbl.rect).1).as_deref(), Some("Still shown"));

    // Inline editor suppresses automatic tooltips on Compact slot and vertical subtitle.
    assert_eq!(elem_by_key(&rt, "t-ed-compact").help, None);
    let ed_sub = child_by_suffix(&rt, "t-ed-vert", "/subtitle");
    assert!(ed_sub.text_cut);
    assert_eq!(ed_sub.help, None);
    assert_eq!(hover_tip(&mut rt, center(ed_sub.rect).0, center(ed_sub.rect).1), None);

    // `lazy_tabs` matches eager `tabs`.
    let lz_pin = elem_by_key(&rt, "t-lz-pin");
    assert_eq!(hover_tip(&mut rt, center(lz_pin.rect).0, center(lz_pin.rect).1).as_deref(), Some("Lazy Pinned"));
    let lz_lbl = child_by_suffix(&rt, "t-lz-long", "/label");
    assert!(lz_lbl.text_cut);
    assert_eq!(hover_tip(&mut rt, center(lz_lbl.rect).0, center(lz_lbl.rect).1).as_deref(), Some(LONG));
    let lz_muted = child_by_suffix(&rt, "t-lz-muted", "/label");
    assert!(lz_muted.text_cut);
    assert_eq!(hover_tip(&mut rt, center(lz_muted.rect).0, center(lz_muted.rect).1), None);
}

#[test]
fn truncated_title_tooltip_covers_whole_tab_pill_and_ignores_non_truncated() {
    const LONG: &str = "Very Long Tab Title That Truncates Across The Pill";
    const LONG_SUB: &str = "workspace/packages/very-long-vertical-subtitle-path";

    struct S {
        borderline: String,
    }

    fn view(s: &S, _: &mut rune::Cx<S>) -> El {
        let k = Kit::neutral(true);
        let scroll = TabStrip::new("scroll", TabOrientation::Horizontal)
            .overflow(TabOverflow::Scroll { fade_width: 16.0 })
            .tab_max_width(140.0)
            .on_close(|_: &mut S, _, _| {})
            .tabs([
                TabItem::new("s-short", "Home").avatar(
                    row()
                        .key("pill")
                        .w(16.0)
                        .child(rune::text("Avatar Text That Truncates").key("label").truncate().shrink()),
                ),
                TabItem::new("s-long", LONG).icon(k.glyph.check),
                TabItem::new("a/b%c", LONG).closable(false),
            ])
            .build(&k);
        let shrink = TabStrip::new("shrink", TabOrientation::Horizontal)
            .overflow(TabOverflow::ShrinkThenScroll {
                min_width: 140.0,
                max_width: 140.0,
                pinned_width: 36.0,
                fade_width: 16.0,
            })
            .active(Some("k-active"))
            .on_close(|_: &mut S, _, _| {})
            .tabs([
                TabItem::new("k-short", "Ok"),
                TabItem::new("k-border", s.borderline.as_str()).icon(k.glyph.check),
                TabItem::new("k-active", LONG).icon(k.glyph.check),
            ])
            .build(&k);
        let vert = TabStrip::new("vert", TabOrientation::Vertical)
            .on_close(|_: &mut S, _, _| {})
            .tabs([
                TabItem::new("v-title-only", LONG).subtitle("ok"),
                TabItem::new("v-sub-only", "Short").subtitle(LONG_SUB),
                TabItem::new("v-both", LONG).subtitle(LONG_SUB),
            ])
            .build(&k);
        col()
            .w(700.0)
            .h(280.0)
            .gap(8.0)
            .child(row().w_full().h(32.0).help("Parent strip tip").child(scroll))
            .child(row().w_full().h(32.0).child(shrink))
            .child(col().w(150.0).h(180.0).child(vert))
    }

    assert_eq!(std::mem::size_of::<El>(), 160);
    let k = Kit::neutral(true);
    let borderline = borderline_title(&k, 85.0, 99.0);
    let mut rt = rune::Runtime::new(
        S { borderline: borderline.clone() },
        view,
        (700.0, 280.0),
        rune::Env::new(true, 1.0),
    );
    rt.frame(0.0);
    rt.settle_all();
    rt.frame(1.0 / 60.0);

    let probe_points = |slot: [f32; 4], avatar: [f32; 4]| {
        [
            ("left padding", slot[0] + 2.0, slot[1] + slot[3] * 0.5),
            ("top padding", slot[0] + slot[2] * 0.5, slot[1] + 2.0),
            ("bottom padding", slot[0] + slot[2] * 0.5, slot[1] + slot[3] - 2.0),
            ("leading icon/avatar", center(avatar).0, center(avatar).1),
            ("trailing area", slot[0] + slot[2] - 3.0, slot[1] + slot[3] * 0.5),
        ]
    };

    // Truncated horizontal Scroll tab shows tooltip across the whole pill.
    let s_long = elem_by_key(&rt, "t-s-long");
    let s_long_av = child_by_suffix(&rt, "t-s-long", "/avatar");
    for (name, x, y) in probe_points(s_long.rect, s_long_av.rect) {
        assert_eq!(hover_tip(&mut rt, x, y).as_deref(), Some(LONG), "s-long over {name}");
    }

    // Escaped tab id containing `/` and `%` still resolves `pill/title` over its avatar.
    let escaped = elem_by_key(&rt, "t-a/b%c");
    assert_eq!(escaped.help.as_deref(), Some(LONG));
    assert_eq!(hover_tip(&mut rt, escaped.rect[0] + 2.0, escaped.rect[1] + 14.0).as_deref(), Some(LONG));
    assert_eq!(hover_tip(&mut rt, escaped.rect[0] + escaped.rect[2] - 2.0, escaped.rect[1] + 14.0).as_deref(), Some(LONG));

    // Short tab with a truncated text keyed `label` inside its custom avatar must NOT false-trigger,
    // and falls through to the parent container's tooltip.
    let s_short = elem_by_key(&rt, "t-s-short");
    assert_eq!(s_short.help, None);
    let s_short_av = child_by_suffix(&rt, "t-s-short", "/avatar");
    assert_eq!(
        hover_tip(&mut rt, center(s_short_av.rect).0, center(s_short_av.rect).1).as_deref(),
        Some("Parent strip tip")
    );

    // Non-truncated ShrinkThenScroll tab stays silent across the entire pill.
    let k_short = elem_by_key(&rt, "t-k-short");
    let k_short_av = child_by_suffix(&rt, "t-k-short", "/avatar");
    for (name, x, y) in probe_points(k_short.rect, k_short_av.rect) {
        assert_eq!(hover_tip(&mut rt, x, y), None, "k-short over {name}");
    }

    // Borderline inactive ShrinkThenScroll tab fits at rest (no slot help), then truncates in
    // hovered/label under hover — even when hovering only the padding, leading icon, or trailing area!
    rt.pointer_move(-10.0, -10.0);
    rt.frame(1.0 / 60.0);
    assert_eq!(elem_by_key(&rt, "t-k-border").help, None);
    let k_border = elem_by_key(&rt, "t-k-border");
    let k_border_av = child_by_suffix(&rt, "t-k-border", "/avatar");
    for (name, x, y) in probe_points(k_border.rect, k_border_av.rect) {
        assert_eq!(hover_tip(&mut rt, x, y).as_deref(), Some(borderline.as_str()), "k-border over {name}");
    }

    // Active truncated ShrinkThenScroll tab covers the whole pill too.
    let k_active = elem_by_key(&rt, "t-k-active");
    let k_active_av = child_by_suffix(&rt, "t-k-active", "/avatar");
    for (name, x, y) in probe_points(k_active.rect, k_active_av.rect) {
        assert_eq!(hover_tip(&mut rt, x, y).as_deref(), Some(LONG), "k-active over {name}");
    }

    // Vertical two-line tabs: pill outside subtitle checks ONLY title truncation; subtitle stays on subtitle row.
    let vt_av = child_by_suffix(&rt, "t-v-title-only", "/avatar");
    let vt_sub = child_by_suffix(&rt, "t-v-title-only", "/subtitle");
    assert_eq!(hover_tip(&mut rt, center(vt_av.rect).0, center(vt_av.rect).1).as_deref(), Some(LONG));
    assert_eq!(hover_tip(&mut rt, center(vt_sub.rect).0, center(vt_sub.rect).1).as_deref(), Some(LONG));

    let vs_av = child_by_suffix(&rt, "t-v-sub-only", "/avatar");
    let vs_sub = child_by_suffix(&rt, "t-v-sub-only", "/subtitle");
    assert!(vs_sub.text_cut);
    assert_eq!(hover_tip(&mut rt, center(vs_av.rect).0, center(vs_av.rect).1), None);
    assert_eq!(hover_tip(&mut rt, center(vs_sub.rect).0, center(vs_sub.rect).1).as_deref(), Some(LONG_SUB));

    let vb_av = child_by_suffix(&rt, "t-v-both", "/avatar");
    let vb_sub = child_by_suffix(&rt, "t-v-both", "/subtitle");
    assert_eq!(hover_tip(&mut rt, center(vb_av.rect).0, center(vb_av.rect).1).as_deref(), Some(LONG));
    assert_eq!(hover_tip(&mut rt, center(vb_sub.rect).0, center(vb_sub.rect).1).as_deref(), Some(LONG_SUB));
}

#[test]
fn help_detail_composes_with_truncation_and_help_stays_full_override() {
    const LONG: &str = "Very Long Drawing Document Title That Truncates";
    const SUB: &str = "very/deeply/nested/workspace/project/directory";
    const PATH: &str = "/docs/architecture/diagram.excalidraw";

    struct S {
        tab_w: f32,
        borderline: String,
        edit: TextEdit,
    }

    fn view(s: &S, _: &mut rune::Cx<S>) -> El {
        let k = Kit::neutral(true);
        let strip = TabStrip::new("main", TabOrientation::Horizontal)
            .overflow(TabOverflow::ShrinkThenScroll {
                min_width: s.tab_w,
                max_width: s.tab_w,
                pinned_width: 36.0,
                fade_width: 16.0,
            })
            .on_close(|_: &mut S, _, _| {})
            .tabs([
                TabItem::new("pin", "Pinned Sketch").pinned(true).help_detail(PATH),
                TabItem::new("short", "Plan").help_detail(PATH),
                TabItem::new("border", s.borderline.as_str()).help_detail(PATH),
                TabItem::new("long", LONG).help_detail(PATH),
                TabItem::new("empty-detail", LONG).help_detail(""),
                TabItem::new("empty-title", "").help_detail(PATH),
                TabItem::new("override-1", LONG).help("Full override").help_detail(PATH),
                TabItem::new("override-2", LONG).help_detail(PATH).help("Full override"),
                TabItem::new("suppressed", LONG).help_detail(PATH).help(""),
                TabItem::new("decorated", LONG).help_detail(PATH).decorate(|e, _| e.help("Decorate wins")),
                TabItem::new("editing", LONG)
                    .help_detail(PATH)
                    .editor(text_input(&s.edit, k.ty.ui_compact).key("ed-in")),
            ])
            .build(&k);
        let opt_out = TabStrip::<S>::new("off", TabOrientation::Horizontal)
            .help_when_truncated(false)
            .overflow(TabOverflow::ShrinkThenScroll {
                min_width: 140.0,
                max_width: 140.0,
                pinned_width: 36.0,
                fade_width: 16.0,
            })
            .tabs([
                TabItem::new("off-pin", "Pinned Off").pinned(true).help_detail(PATH),
                TabItem::new("off-long", LONG).help_detail(PATH),
            ])
            .build(&k);
        let vert = TabStrip::<S>::new("vert", TabOrientation::Vertical)
            .tabs([
                TabItem::new("v-short", "Short").subtitle(SUB).help_detail(PATH),
                TabItem::new("v-long", LONG).subtitle(SUB).help_detail(PATH),
            ])
            .build(&k);
        col()
            .w(1800.0)
            .h(260.0)
            .gap(8.0)
            .child(row().w_full().h(32.0).child(strip))
            .child(row().w(400.0).h(32.0).child(opt_out))
            .child(col().w(150.0).h(120.0).child(vert))
    }

    let k = Kit::neutral(true);
    let borderline = borderline_title(&k, 85.0, 99.0);
    let mut rt = rune::Runtime::new(
        S { tab_w: 140.0, borderline: borderline.clone(), edit: TextEdit::new("rename") },
        view,
        (1800.0, 260.0),
        rune::Env::new(true, 1.0),
    );
    rt.frame(0.0);
    rt.settle_all();
    rt.frame(1.0 / 60.0);

    // Pinned (hidden title): always prepends full title row above detail.
    let pin = elem_by_key(&rt, "t-pin");
    assert_eq!(pin.help.as_deref(), Some("Pinned Sketch\n/docs/architecture/diagram.excalidraw"));
    assert_eq!(
        hover_tip(&mut rt, center(pin.rect).0, center(pin.rect).1).as_deref(),
        Some("Pinned Sketch\n/docs/architecture/diagram.excalidraw")
    );

    // Non-truncated Full tab: shows only detail across the whole pill.
    let short_slot = elem_by_key(&rt, "t-short");
    assert_eq!(short_slot.help.as_deref(), Some(PATH));
    assert_eq!(hover_tip(&mut rt, short_slot.rect[0] + 2.0, short_slot.rect[1] + 14.0).as_deref(), Some(PATH));
    let short_lbl = child_by_suffix(&rt, "t-short", "/hovered/label");
    assert_eq!(hover_tip(&mut rt, center(short_lbl.rect).0, center(short_lbl.rect).1).as_deref(), Some(PATH));

    // Borderline tab: at rest shows only detail; while hovered (even over padding/avatar), prepends title!
    rt.pointer_move(-10.0, -10.0);
    rt.frame(1.0 / 60.0);
    assert_eq!(elem_by_key(&rt, "t-border").help.as_deref(), Some(PATH));
    let border_slot = elem_by_key(&rt, "t-border");
    let expected_border = format!("{borderline}\n{PATH}");
    assert_eq!(
        hover_tip(&mut rt, border_slot.rect[0] + 2.0, border_slot.rect[1] + 14.0).as_deref(),
        Some(expected_border.as_str())
    );
    assert_eq!(elem_by_key(&rt, "t-border").help.as_deref(), Some(expected_border.as_str()));

    // Truncated Full tab: prepends full title row above detail across whole pill.
    let long_slot = elem_by_key(&rt, "t-long");
    let expected_long = format!("{LONG}\n{PATH}");
    assert_eq!(long_slot.help.as_deref(), Some(expected_long.as_str()));
    assert_eq!(hover_tip(&mut rt, long_slot.rect[0] + 2.0, long_slot.rect[1] + 14.0).as_deref(), Some(expected_long.as_str()));
    assert_eq!(hover_tip(&mut rt, long_slot.rect[0] + long_slot.rect[2] - 3.0, long_slot.rect[1] + 14.0).as_deref(), Some(expected_long.as_str()));

    // Empty detail `""` does NOT suppress auto-help or append a blank row.
    let empty_det = elem_by_key(&rt, "t-empty-detail");
    assert_eq!(empty_det.help.as_deref(), Some(LONG));
    assert_eq!(hover_tip(&mut rt, center(empty_det.rect).0, center(empty_det.rect).1).as_deref(), Some(LONG));

    // Empty title `""` does NOT prepend a blank row above detail.
    let empty_title = elem_by_key(&rt, "t-empty-title");
    assert_eq!(empty_title.help.as_deref(), Some(PATH));
    assert_eq!(hover_tip(&mut rt, center(empty_title.rect).0, center(empty_title.rect).1).as_deref(), Some(PATH));

    // `TabItem::help(...)` remains a full override (#3932), independent of builder order, and `""` suppresses both.
    for key in ["t-override-1", "t-override-2"] {
        let r = elem_by_key(&rt, key).rect;
        assert_eq!(hover_tip(&mut rt, center(r).0, center(r).1).as_deref(), Some("Full override"), "{key}");
    }
    let sup = elem_by_key(&rt, "t-suppressed");
    assert_eq!(sup.help, None);
    assert_eq!(hover_tip(&mut rt, center(sup.rect).0, center(sup.rect).1), None);

    // `decorate(|e, _| e.help(...))` cleanly replaces `help_detail` + truncation gating.
    let dec = elem_by_key(&rt, "t-decorated");
    assert_eq!(hover_tip(&mut rt, center(dec.rect).0, center(dec.rect).1).as_deref(), Some("Decorate wins"));

    // Inline editor suppresses auto-title prepending while keeping detail.
    let ed = elem_by_key(&rt, "t-editing");
    assert_eq!(ed.help.as_deref(), Some(PATH));

    // `help_when_truncated(false)` keeps detail without prepending title on pinned or truncated tabs.
    let off_pin = elem_by_key(&rt, "t-off-pin");
    assert_eq!(hover_tip(&mut rt, center(off_pin.rect).0, center(off_pin.rect).1).as_deref(), Some(PATH));
    let off_long = elem_by_key(&rt, "t-off-long");
    assert_eq!(hover_tip(&mut rt, center(off_long.rect).0, center(off_long.rect).1).as_deref(), Some(PATH));

    // Vertical two-line tabs: detail composes with title outside subtitle; truncated subtitle stays on subtitle row.
    let vs_av = child_by_suffix(&rt, "t-v-short", "/avatar");
    let vs_sub = child_by_suffix(&rt, "t-v-short", "/subtitle");
    assert_eq!(hover_tip(&mut rt, center(vs_av.rect).0, center(vs_av.rect).1).as_deref(), Some(PATH));
    assert_eq!(hover_tip(&mut rt, center(vs_sub.rect).0, center(vs_sub.rect).1).as_deref(), Some(SUB));

    let vl_av = child_by_suffix(&rt, "t-v-long", "/avatar");
    let vl_sub = child_by_suffix(&rt, "t-v-long", "/subtitle");
    assert_eq!(hover_tip(&mut rt, center(vl_av.rect).0, center(vl_av.rect).1).as_deref(), Some(expected_long.as_str()));
    assert_eq!(hover_tip(&mut rt, center(vl_sub.rect).0, center(vl_sub.rect).1).as_deref(), Some(SUB));

    // Compact (56 pt) and IconOnly (36 pt): hidden title prepends title row above detail even on short titles.
    for w in [56.0_f32, 36.0] {
        rt.update(|s, _| s.tab_w = w);
        rt.frame(0.0);
        rt.settle_all();
        rt.frame(1.0 / 60.0);
        let short_c = elem_by_key(&rt, "t-short");
        assert_eq!(
            hover_tip(&mut rt, short_c.rect[0] + 10.0, short_c.rect[1] + 14.0).as_deref(),
            Some("Plan\n/docs/architecture/diagram.excalidraw"),
            "width={w}"
        );
    }
}
