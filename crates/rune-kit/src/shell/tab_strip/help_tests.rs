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

    // Capped long inactive & active labels show their full title tooltip over the label rect.
    let long_lbl = child_by_suffix(&rt, "t-long", "/label");
    assert!(long_lbl.text_cut);
    assert_eq!(long_lbl.help.as_deref(), Some(LONG));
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
