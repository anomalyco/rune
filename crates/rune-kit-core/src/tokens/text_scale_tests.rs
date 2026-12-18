use rune::runtime::ElementInfo;
use rune::{Cx, El, Env, Runtime, TextEdit, TextStyle, col, row};

use crate::shell::{TabItem, TabOrientation};
#[cfg(feature = "shell-layout")]
use crate::shell::{RowStatus, TOOLBAR_HEIGHT, toolbar_height};
#[cfg(feature = "menu")]
use crate::{Menu, MenuItem};
#[cfg(feature = "shell-layout")]
use crate::{BySize, IconButtonMetrics, SidebarRow, Toolbar};
use crate::{
    Badge, Button, ButtonMetrics, Checkbox, Collapsible, ControlSize, Dialog, DialogMetrics, Field,
    FieldMetrics, IconButton, Keybind, Kit, KitCx, KitEnv, KitTheme, ListRow, Loader, Metrics,
    ProgressCircle, RadioGroup, RadioItem, SegmentedControl, Select, Spinner, Switch, TEXT_SCALES,
    TabStrip, TableStyle, TextInput, TooltipAppearance, TooltipStyle, TreeStyle, root,
};

fn all_type_numbers(k: &Kit) -> Vec<f32> {
    let t = &k.ty;
    [
        t.ui,
        t.ui_medium,
        t.ui_compact,
        t.small,
        t.small_medium,
        t.body,
        t.body_medium,
        t.text_small,
        t.text_small_medium,
        t.text_xsmall,
        t.text_xsmall_medium,
        t.mono,
    ]
    .iter()
    .flat_map(|s| [s.size, s.line_height, s.tracking])
    .collect()
}

fn close(a: f32, b: f32) -> bool {
    (a - b).abs() < 1e-4
}

fn find<'a>(els: &'a [ElementInfo], key: &str) -> &'a ElementInfo {
    els.iter().find(|e| e.key.as_deref() == Some(key)).unwrap_or_else(|| panic!("missing element {key}"))
}

fn under<'a>(els: &'a [ElementInfo], parent: &str, key: &str) -> &'a ElementInfo {
    let prefix = format!("{}/", find(els, parent).path);
    els.iter()
        .find(|e| e.key.as_deref() == Some(key) && e.path.starts_with(&prefix))
        .unwrap_or_else(|| panic!("missing element {key} under {parent}"))
}

fn fits_vertically(inner: &ElementInfo, outer: &ElementInfo) -> bool {
    inner.rect[1] >= outer.rect[1] - 0.5
        && inner.rect[1] + inner.rect[3] <= outer.rect[1] + outer.rect[3] + 0.5
}

#[test]
fn scale_one_is_exact_identity() {
    let base = Kit::neutral(true);
    let same = base.with_text_scale(1.0);
    assert_eq!(base.text_scale(), 1.0);
    assert_eq!(same.text_scale(), 1.0);
    assert_eq!(same.metrics, base.metrics);
    assert_eq!(all_type_numbers(&same), all_type_numbers(&base));
    assert_eq!(same.caption(), base.ty.caption());
    assert_eq!(same.text_size(28.0), 28.0);
    let own = TextStyle::new(13.0, 500.0).lh(19.5).tracking(-0.04);
    assert_eq!(same.text(own), own);
}

#[test]
fn every_type_style_scales_proportionally() {
    let base = Kit::neutral(true);
    for s in [0.5, 0.85, 1.5, 2.0, 3.0] {
        let k = base.with_text_scale(s);
        assert_eq!(k.text_scale(), s);
        for (a, b) in all_type_numbers(&base).iter().zip(all_type_numbers(&k)) {
            assert!(close(a * s, b), "{a} * {s} != {b}");
        }
        assert_eq!(k.ty.ui.weight, base.ty.ui.weight);
        assert_eq!(k.ty.ui.family, base.ty.ui.family);
    }
}

#[test]
fn scale_is_absolute_and_round_trips_without_drift() {
    let base = Kit::neutral(false);
    let back = base
        .with_text_scale(2.0)
        .with_text_scale(1.5)
        .with_text_scale(0.85)
        .with_text_scale(3.0)
        .with_text_scale(1.0);
    assert_eq!(back.text_scale(), 1.0);
    for (a, b) in all_type_numbers(&base).iter().zip(all_type_numbers(&back)) {
        assert!(close(*a, b), "drift: {a} vs {b}");
    }
    assert!(close(back.field_metrics().height, base.field_metrics().height));
    assert!(close(
        back.button_metrics(ControlSize::Regular).height,
        base.button_metrics(ControlSize::Regular).height
    ));
    assert!(close(
        back.icon_button_metrics(ControlSize::Regular).size,
        base.icon_button_metrics(ControlSize::Regular).size
    ));
    assert_eq!(
        base.with_text_scale(2.0).with_text_scale(2.0).ty.ui.size,
        base.ty.ui.size * 2.0
    );
}

#[test]
fn scale_clamps_extremes_and_rejects_invalid_inputs() {
    let base = Kit::neutral(true);
    let scaled = base.with_text_scale(2.0);

    // Non-finite, zero, and negative inputs fall back to 1.0.
    for invalid in [
        f32::NAN,
        f32::INFINITY,
        f32::NEG_INFINITY,
        0.0,
        -0.0,
        -0.5,
        -100.0,
    ] {
        let from_base = base.with_text_scale(invalid);
        assert_eq!(from_base.text_scale(), 1.0, "base with {invalid:?}");
        assert_eq!(from_base.ty.ui.size, base.ty.ui.size, "base size with {invalid:?}");

        let from_scaled = scaled.with_text_scale(invalid);
        assert_eq!(from_scaled.text_scale(), 1.0, "scaled with {invalid:?}");
        assert!(close(from_scaled.ty.ui.size, base.ty.ui.size), "scaled size with {invalid:?}");
    }

    // Positive tiny values clamp to TEXT_SCALES.0 (0.5).
    for tiny in [f32::MIN_POSITIVE, 1e-6, 0.01, 0.1, 0.25, 0.49] {
        assert_eq!(base.with_text_scale(tiny).text_scale(), TEXT_SCALES.0, "tiny {tiny}");
    }

    // Positive huge values clamp to TEXT_SCALES.1 (3.0).
    for huge in [3.01, 3.12, 5.0, 10.0, f32::MAX] {
        assert_eq!(base.with_text_scale(huge).text_scale(), TEXT_SCALES.1, "huge {huge}");
    }
}

#[test]
fn text_bearing_metrics_scale_while_chrome_metrics_stay() {
    let mut base = Kit::neutral(true);
    base.metrics.dialog = Some(DialogMetrics {
        title: Some(TextStyle::new(18.0, 600.0).lh(24.0).tracking(-0.1)),
        ..DialogMetrics::kit(&base)
    });
    let k = base.with_text_scale(2.0);

    for size in [
        ControlSize::Mini,
        ControlSize::Small,
        ControlSize::Regular,
        ControlSize::Large,
        ControlSize::ExtraLarge,
    ] {
        let (a, b) = (base.button_metrics(size), k.button_metrics(size));
        assert!(close(b.height, a.height * 2.0));
        assert!(close(b.icon, a.icon * 2.0));
        assert_eq!((b.padding_x, b.radius), (a.padding_x, a.radius));

        let (a, b) = (base.icon_button_metrics(size), k.icon_button_metrics(size));
        assert!(close(b.icon, a.icon * 2.0));
        assert!(close(b.size - b.icon, a.size - a.icon));
        assert_eq!(b.radius, a.radius);
    }

    let (fa, fb) = (base.field_metrics(), k.field_metrics());
    assert!(close(fb.height, fa.height * 2.0) && close(fb.large_height, fa.large_height * 2.0));
    assert_eq!((fb.padding_x, fb.radius, fb.focus_width, fb.focus_offset), (fa.padding_x, fa.radius, fa.focus_width, fa.focus_offset));

    assert!(close(k.text_area_metrics().style.size, base.text_area_metrics().style.size * 2.0));
    assert_eq!(k.text_area_metrics().padding, base.text_area_metrics().padding);
    assert!(close(k.text_area_min_height(), base.text_area_min_height() * 2.0));
    assert!(close(k.segmented_metrics().height, base.segmented_metrics().height * 2.0));
    assert_eq!(k.segmented_metrics().padding_x, base.segmented_metrics().padding_x);
    assert!(close(k.disclosure_header_height(), base.disclosure_header_height() * 2.0));
    assert!(close(k.keybind_metrics().height, base.keybind_metrics().height * 2.0));
    assert!(close(k.keybind_metrics().label.size, base.keybind_metrics().label.size * 2.0));
    assert!(close(k.dialog_metrics().title.unwrap().size, 36.0));
    assert_eq!(k.dialog_metrics().padding, base.dialog_metrics().padding);
    assert!(close(k.popup_row_metrics().height, base.popup_row_metrics().height * 2.0));
    assert!(close(k.select_metrics().chevron, base.select_metrics().chevron * 2.0));
    assert!(close(k.select_metrics().chevron_box, base.select_metrics().chevron_box * 2.0));
    assert!(close(k.popover_metrics().min_width, base.popover_metrics().min_width * 2.0));
    assert!(close(k.popover_metrics().max_width, base.popover_metrics().max_width * 2.0));

    // Unscaled chrome metrics.
    assert_eq!(k.switch_metrics(ControlSize::Regular), base.switch_metrics(ControlSize::Regular));
    assert_eq!(k.standard_switch_metrics(), base.standard_switch_metrics());
    assert_eq!(k.progress_metrics(), base.progress_metrics());
    assert_eq!(k.divider_thickness(), base.divider_thickness());
    assert_eq!(k.menu_metrics(), base.menu_metrics());
    assert_eq!(k.radius.md, base.radius.md);

    // Table and tree style defaults follow scale.
    let (ts0, ts1) = (TableStyle::from_kit(&base), TableStyle::from_kit(&k));
    assert!(close(ts1.row_height, ts0.row_height * 2.0));
    assert!(close(ts1.header_height, ts0.header_height * 2.0));
    let (tr0, tr1) = (TreeStyle::from_kit(&base), TreeStyle::from_kit(&k));
    assert!(close(tr1.row_height, tr0.row_height * 2.0));
    assert!(close(tr1.indent, tr0.indent * 2.0));
}

#[test]
fn pre_existing_overrides_scale_and_contrast_preserves_scale() {
    let mut base = Kit::neutral(true);
    base.metrics = Metrics {
        field: Some(FieldMetrics { height: 40.0, ..FieldMetrics::kit(&base) }),
        ..Metrics::default()
    };
    let buttons = ButtonMetrics::kit(&base);
    let k = base.with_text_scale(1.5);
    assert!(close(k.field_metrics().height, 60.0));
    assert!(close(k.button_metrics(ControlSize::Large).height, buttons.large.height * 1.5));

    let hc = k.increased_contrast();
    assert_eq!(hc.text_scale(), 1.5);
    assert_eq!(hc.ty.ui.size, k.ty.ui.size);
    assert!(close(hc.field_metrics().height, 60.0));
}

#[test]
fn caption_text_and_text_size_follow_scale() {
    let base = Kit::neutral(true);
    let own = TextStyle::new(10.0, 600.0).lh(14.0).tracking(0.2);
    assert_eq!(base.text(own), own);
    assert_eq!(base.text_size(24.0), 24.0);
    for s in [0.5, 0.85, 1.5, 2.0, 3.0] {
        let k = base.with_text_scale(s);
        assert!(close(k.caption().line_height, 16.0 * s));
        assert!(close(k.caption().size, base.ty.small.size * s));
        let t = k.text(own);
        assert!(close(t.size, 10.0 * s) && close(t.line_height, 14.0 * s) && close(t.tracking, 0.2 * s));
        assert_eq!(t.weight, 600.0);
        assert!(close(k.text_size(24.0), 24.0 * s));
    }
}

#[test]
fn kit_env_and_kit_theme_integration() {
    use std::cell::Cell;
    use std::rc::Rc;

    let default_env = KitEnv::new(true);
    assert_eq!(default_env.text_scale, 1.0);
    assert_eq!(default_env.text_scale(f32::NAN).text_scale, 1.0);
    assert_eq!(default_env.text_scale(0.0).text_scale, 1.0);
    assert_eq!(default_env.text_scale(-2.0).text_scale, 1.0);
    assert_eq!(default_env.text_scale(f32::INFINITY).text_scale, 1.0);
    assert_eq!(default_env.text_scale(1.75).text_scale, 1.75);

    // Default neutral theme stays opt-in (unscaled) so existing apps have zero drift.
    let neutral = KitTheme::neutral();
    assert_eq!(neutral.kit(&default_env.text_scale(2.0)).text_scale(), 1.0);

    // A theme opting into env.text_scale caches separately per scale.
    let builds = Rc::new(Cell::new(0u32));
    let b = builds.clone();
    let dynamic = KitTheme::new(move |env| {
        b.set(b.get() + 1);
        Kit::neutral(env.dark).with_text_scale(env.text_scale)
    });
    let k1 = dynamic.kit(&default_env);
    let k2 = dynamic.kit(&default_env.text_scale(1.5));
    let k1_cached = dynamic.kit(&default_env);
    assert_eq!(builds.get(), 2);
    assert_eq!(k1.text_scale(), 1.0);
    assert_eq!(k2.text_scale(), 1.5);
    assert!(Rc::ptr_eq(&k1, &k1_cached));

    // KitTheme::with_text_scale creates a distinct theme identity and applies the scale inside with_kit.
    let scaled_theme = neutral.with_text_scale(1.5);
    assert_ne!(scaled_theme.id(), neutral.id());

    struct State {
        theme: KitTheme,
        seen_scale: Rc<Cell<f32>>,
    }
    let seen = Rc::new(Cell::new(0.0));
    let mut rt = Runtime::new(
        State { theme: scaled_theme, seen_scale: seen.clone() },
        |s: &State, cx: &mut Cx<State>| {
            cx.with_kit(&s.theme, |cx| {
                s.seen_scale.set(cx.kit().text_scale());
                Button::new("Ok").build(&cx.kit())
            })
        },
        (200.0, 100.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    assert_eq!(seen.get(), 1.5);
}

struct Gallery {
    kit: Kit,
    edit: TextEdit,
    open_select: bool,
    #[cfg_attr(not(feature = "menu"), allow(dead_code))]
    open_menu: bool,
    open_dialog: bool,
}

fn gallery_view(s: &Gallery, _: &mut Cx<Gallery>) -> El {
    let k = &s.kit;
    let mut layer = Vec::new();
    let tabs = TabStrip::<Gallery>::new("tabs", TabOrientation::Horizontal)
        .tabs([TabItem::new("t0", "Home"), TabItem::new("t1", "Settings")])
        .viewport_width(Some(900.0))
        .active(Some("t0"))
        .on_close(|_: &mut Gallery, _, _| {})
        .trailing_action(IconButton::new(k.glyph.copy).label("New tab").build(k))
        .build(k);
    let select = Select::new("sel", &["Alpha", "Beta"])
        .label("Choice")
        .open(s.open_select)
        .build(k, &mut layer);
    #[cfg(feature = "menu")]
    let menu = Menu::new("menu")
        .trigger(Button::new("Open").build(k))
        .item(MenuItem::new("Rename").key("menu-item"))
        .open(s.open_menu)
        .build(k, &mut layer)
        .key("menu-trigger");
    if s.open_dialog {
        Dialog::new("dialog", "Confirm")
            .open(true)
            .description("Save changes before leaving.")
            .on_close(|_: &mut Gallery| {})
            .build(k, &mut layer);
    }
    let body = col().w(900.0).items_start();
    #[cfg(feature = "shell-layout")]
    let body = body.child(Toolbar::new().title("Title").trailing(Button::new("Share").build(k).key("tool-btn")).build(k));
    let body = body
        .child(Button::new("Save").icon(k.glyph.check_small).build(k).key("button"))
        .child(TextInput::new(&s.edit).leading_icon(k.glyph.search).build(k).key("input"))
        .child(TextInput::new(&s.edit).leading_icon(k.glyph.search).leading_icon_size(14.0).build(k).key("input-fixed"))
        .child(Field::new().label("Name").control(TextInput::new(&s.edit).build(k)).error("Required").build(k).key("field"))
        .child(Checkbox::new(true).label("Agree").description("Terms apply").build(k).key("checkbox"))
        .child(Switch::new(true).label("Sync").description("Auto backup").build(k).key("switch"))
        .child(RadioGroup::new().label("Mode").item(RadioItem::new("Fast", true)).build(k).key("radio"))
        .child(select);
    #[cfg(feature = "menu")]
    let body = body.child(menu);
    #[cfg(feature = "shell-layout")]
    let body = body
        .child(row().w(260.0).child(SidebarRow::new("Inbox").icon(k.glyph.search).badge("3").build(k).key("sidebar-row")))
        .child(row().w(260.0).child(
            SidebarRow::new("Updates")
                .status(RowStatus::Unread)
                .on_close(|_: &mut Gallery, _| {})
                .build(k)
                .key("status-row"),
        ));
    let body = body
        .child(row().w(260.0).child(ListRow::new("Row title").description("Subtitle").build(k).key("list-row")))
        .child(row().w(900.0).child(tabs))
        .child(SegmentedControl::new(&["Day", "Week", "Month"], Some(1)).build(k).key("segmented"))
        .child(SegmentedControl::new(&["Day", "Week"], Some(0)).width(Some(300.0)).build(k).key("segmented-fixed"))
        .child(Badge::new("New").icon(k.glyph.check_small).build(k).key("standalone-badge"))
        .child(Badge::new("Tag").standard().build(k).key("standalone-badge-std"))
        .child(Keybind::new(&["⌘", "K"]).build(k).key("keybind"))
        .child(Collapsible::new("Details", false).build(k).key("collapsible"))
        .child(Spinner::new().build(k).key("spinner"))
        .child(Spinner::new().size(22.0).build(k).key("spinner-fixed"))
        .child(Loader::new().build(k).key("loader"))
        .child(ProgressCircle::new(0.5).build(k).key("circle"));
    root(body, layer)
}

fn run_gallery(kit: Kit, open_select: bool, open_menu: bool, open_dialog: bool) -> Vec<ElementInfo> {
    let mut rt = Runtime::new(
        Gallery { kit, edit: TextEdit::new("Hello"), open_select, open_menu, open_dialog },
        gallery_view,
        (1000.0, 1400.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    rt.elements().into_iter().filter(|e| !e.exiting).collect()
}

#[test]
fn component_heights_grow_with_scale_without_clipping() {
    let base = Kit::neutral(true);
    let one = run_gallery(base.clone(), false, false, false);
    #[cfg(feature = "shell-layout")]
    assert_eq!(find(&one, "toolbar").rect[3], TOOLBAR_HEIGHT);
    assert_eq!(find(&one, "segmented").rect[2], 232.0);
    assert_eq!(find(&one, "spinner").rect[3], 18.0);
    assert_eq!(find(&one, "loader").rect[3], 16.0);
    assert_eq!(find(&one, "circle").rect[3], 16.0);

    // Exact round-trip layout identity at 1.0.
    let rt_one = run_gallery(base.with_text_scale(2.0).with_text_scale(1.0), false, false, false);
    assert_eq!(one.len(), rt_one.len());
    for (a, b) in one.iter().zip(&rt_one) {
        assert_eq!(a.key, b.key);
        for i in 0..4 {
            assert!((a.rect[i] - b.rect[i]).abs() < 1e-3, "{:?}: {:?} vs {:?}", a.key, a.rect, b.rect);
        }
    }

    for s in [0.85, 1.5, 2.0] {
        let k = base.with_text_scale(s);
        let els = run_gallery(k.clone(), false, false, false);
        let h = |list: &[ElementInfo], key: &str| find(list, key).rect[3];

        for key in [
            "button",
            #[cfg(feature = "shell-layout")]
            "sidebar-row",
            "standalone-badge",
            "standalone-badge-std",
            "spinner",
            "loader",
            "circle",
        ] {
            assert!(
                (h(&els, key) - h(&one, key) * s).abs() < 0.75,
                "{key} at {s}: got {}, expected {}",
                h(&els, key),
                h(&one, key) * s
            );
        }
        // TextInput enforces an unscaled 12 pt vertical padding floor (`height.max(line_px + 12)`).
        let expected_input_h = (h(&one, "input") * s).max(k.ty.ui_compact.line_px() + 12.0);
        assert!(
            (h(&els, "input") - expected_input_h).abs() < 0.75,
            "input at {s}: got {}, expected {expected_input_h}",
            h(&els, "input")
        );
        // Toolbar band grows by delta of a 28 pt control.
        #[cfg(feature = "shell-layout")]
        {
            assert!((h(&els, "toolbar") - toolbar_height(&k)).abs() < 0.5);
            assert!(fits_vertically(find(&els, "tool-btn"), find(&els, "toolbar")), "toolbar btn at {s}");
        }

        // Labels sit inside their control boxes (no vertical clipping).
        assert!(fits_vertically(under(&els, "button", "label"), find(&els, "button")), "button label at {s}");
        #[cfg(feature = "shell-layout")]
        assert!(fits_vertically(under(&els, "sidebar-row", "label"), find(&els, "sidebar-row")), "sidebar label at {s}");
        assert!(fits_vertically(under(&els, "standalone-badge", "label"), find(&els, "standalone-badge")), "badge label at {s}");
        assert!(fits_vertically(under(&els, "checkbox", "label"), find(&els, "checkbox")), "checkbox label at {s}");
        assert!(fits_vertically(under(&els, "switch", "label"), find(&els, "switch")), "switch label at {s}");
        assert!(fits_vertically(under(&els, "list-row", "title"), find(&els, "list-row")), "list-row title at {s}");

        // Tab pill height scales.
        let pill = |list: &[ElementInfo]| list.iter().find(|e| e.key.as_deref() == Some("pill")).unwrap().rect[3];
        assert!((pill(&els) - pill(&one) * s).abs() < 0.75, "tab pill at {s}");

        // Collapsible trigger header grows with disclosure_header_height.
        let col_h = |list: &[ElementInfo]| under(list, "collapsible", "trigger").rect[3];
        assert!((col_h(&els) - col_h(&one) * s).abs() < 0.75, "collapsible at {s}");

        // Explicit app-provided sizes are kept verbatim.
        assert_eq!(find(&els, "spinner-fixed").rect[3], 22.0);
        assert_eq!(find(&els, "segmented-fixed").rect[2], 300.0);

        // Checkbox & switch grow vertically for larger labels without overflowing.
        if s > 1.0 {
            assert!(h(&els, "checkbox") > h(&one, "checkbox"), "checkbox grew at {s}");
            assert!(h(&els, "switch") > h(&one, "switch"), "switch grew at {s}");
            assert!(h(&els, "radio") > h(&one, "radio"), "radio grew at {s}");
            assert!(h(&els, "sel-trigger") > h(&one, "sel-trigger"), "select grew at {s}");
            assert!(h(&els, "field") > h(&one, "field"), "field grew at {s}");
            assert!(h(&els, "keybind") > h(&one, "keybind"), "keybind grew at {s}");
        }
    }

    // Open overlays (select, menu, dialog) grow cleanly at 2x.
    let sel_1 = run_gallery(base.clone(), true, false, false);
    let sel_2 = run_gallery(base.with_text_scale(2.0), true, false, false);
    assert!(find(&sel_2, "sel-trigger").rect[3] > find(&sel_1, "sel-trigger").rect[3] * 1.9);
    assert!(find(&sel_2, "sel-content").rect[3] > find(&sel_1, "sel-content").rect[3] * 1.7);

    #[cfg(feature = "menu")]
    {
        let menu_1 = run_gallery(base.clone(), false, true, false);
        let menu_2 = run_gallery(base.with_text_scale(2.0), false, true, false);
        assert!((find(&menu_2, "menu-item").rect[3] - find(&menu_1, "menu-item").rect[3] * 2.0).abs() < 1.0);
    }

    let dlg_1 = run_gallery(base.clone(), false, false, true);
    let dlg_2 = run_gallery(base.with_text_scale(2.0), false, false, true);
    assert!(find(&dlg_2, "header").rect[3] > find(&dlg_1, "header").rect[3]);

    // TooltipStyle scales its font & builds HelpLook cleanly.
    let tt1 = TooltipStyle::from_kit(&base, TooltipAppearance::Compact);
    let tt2 = TooltipStyle::from_kit(&base.with_text_scale(2.0), TooltipAppearance::Compact);
    assert!(close(tt2.text_style().size, tt1.text_style().size * 2.0));
    let _help = tt2.help_look();
}

#[test]
fn segmented_default_width_fits_labels_and_bounds() {
    let base = Kit::neutral(true);
    let half = run_gallery(base.with_text_scale(0.5), false, false, false);
    assert!((find(&half, "segmented").rect[2] - 116.0).abs() < 0.5);

    let double = run_gallery(base.with_text_scale(2.0), false, false, false);
    let w = find(&double, "segmented").rect[2];
    assert!(w >= 232.0 && w <= 464.0, "expected 232..=464, got {w}");
    assert!(SegmentedControl::new(&["Day", "Week", "Month"], Some(1)).labels_fit(&base.with_text_scale(2.0)));
}

#[cfg(feature = "shell-layout")]
#[test]
fn custom_icon_button_table_keeps_sidebar_slot_invariance() {
    let base = Kit::neutral(true);
    let mut themed = base.clone();
    let m = |size, icon| IconButtonMetrics { size, radius: 4.0, icon };
    themed.metrics.icon_button = Some(BySize {
        mini: m(20.0, 12.0),
        small: m(28.0, 16.0),
        regular: m(32.0, 16.0),
        large: m(36.0, 18.0),
        extra_large: m(44.0, 20.0),
    });
    let one = run_gallery(themed.clone(), false, false, false);
    assert_eq!(under(&one, "status-row", "status").rect[2], 20.0);
    let spare = |els: &[ElementInfo]| {
        under(els, "status-row", "status").rect[2] - under(els, "status-row", "close").rect[2]
    };
    for s in [0.5, 1.5, 2.0, 3.0] {
        let els = run_gallery(themed.with_text_scale(s), false, false, false);
        assert!((spare(&els) - spare(&one)).abs() < 0.05, "slot spare changed at {s}");
        assert!(fits_vertically(under(&els, "status-row", "status"), find(&els, "status-row")));
    }
}

#[test]
fn compact_unslotted_active_tab_keeps_title_room() {
    let k = Kit::neutral(true).with_text_scale(2.0);
    // At 2x scale, a 110 pt tab corresponds to 55 pt at 1x (TabDensity::Compact).
    let mut rt = Runtime::new(
        k,
        |k: &Kit, _: &mut Cx<Kit>| {
            row().w(230.0).child(
                TabStrip::<Kit>::new("t", TabOrientation::Horizontal)
                    .tabs([TabItem::new("a", "One"), TabItem::new("b", "Two")])
                    .viewport_width(Some(230.0))
                    .active(Some("a"))
                    .build(k),
            )
        },
        (300.0, 100.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    let els: Vec<_> = rt.elements().into_iter().filter(|e| !e.exiting).collect();
    let labels: Vec<_> = els.iter().filter(|e| e.key.as_deref() == Some("label")).collect();
    assert_eq!(labels.len(), 2);
    for l in labels {
        assert!(l.rect[2] > 0.0 && l.rect[3] > 0.0, "label had empty rect: {:?}", l.rect);
    }
}

#[test]
fn preview_band_grows_with_text_scale() {
    let base = Kit::neutral(true);
    let b1 = crate::image_zoom::controls::band(&base);
    assert_eq!(b1, 44.0);
    assert!(crate::image_zoom::controls::band(&base.with_text_scale(0.5)) < b1);
    assert!(crate::image_zoom::controls::band(&base.with_text_scale(2.0)) >= b1 + 24.0);
    assert!(crate::image_zoom::controls::band(&base.with_text_scale(3.0)) >= b1 + 48.0);
}
