//! Theme parity tests (#5814): verifies that default kits keep bit-exact radii, borders, focus
//! rings, and surface roles while square-cornered (`Radius::square()`) and custom themes can
//! override every control directly through `Kit::radius`, `Kit::metrics`, and builders.

use rune::render::KIND_RECT;
use rune::runtime::ElementInfo;
use rune::{Color, Cx, El, Env, Runtime, TextEdit, col, el, text};
use rune_kit::{
    Badge, BadgeMetrics, Button, BySize, Callout, CalloutMetrics, Checkbox, CheckboxColors,
    CodeEditor, ControlSize, Dialog, DialogMetrics, FocusRingMetrics, FoldRange, IconButton, IconButtonMetrics,
    ImageZoom, ImageZoomMetrics, Keybind, KeybindMetrics, KeybindVariant, Kit, Menu, MenuItem, MenuMetrics,
    Popover, PopoverMetrics, Preview, Progress, ProgressMetrics, RadioGroup, RadioItem, RadioLook, Radius,
    SortableDragPresentation, SortableItem, SortableList, SortableState, Stage, StageZoom, State, root,
};

const fn rgb(r: f32, g: f32, b: f32) -> Color {
    Color { r, g, b, a: 1.0 }
}

const CUSTOM_BG: Color = rgb(0.11, 0.13, 0.17);
const CUSTOM_SURFACE: Color = rgb(0.17, 0.21, 0.27);
const CUSTOM_ACCENT: Color = rgb(0.25, 0.55, 0.92);
const CUSTOM_BORDER: Color = rgb(0.75, 0.35, 0.20);
const CUSTOM_INK: Color = rgb(0.94, 0.88, 0.62);
const CUSTOM_DOT: Color = rgb(0.98, 0.96, 0.90);
const CUSTOM_UNCHECKED_FILL: Color = rgb(0.14, 0.16, 0.20);
const CUSTOM_UNCHECKED_BORDER: Color = rgb(0.45, 0.52, 0.60);
const CUSTOM_BADGE_FILL: Color = rgb(0.22, 0.14, 0.32);
const CUSTOM_BADGE_FG: Color = rgb(0.92, 0.78, 1.0);
const CUSTOM_BADGE_BORDER: Color = rgb(0.55, 0.32, 0.80);

fn by_key<'a>(els: &'a [ElementInfo], key: &str) -> &'a ElementInfo {
    els.iter()
        .find(|e| e.key.as_deref() == Some(key))
        .unwrap_or_else(|| panic!("missing element with key {key:?}"))
}

fn under<'a>(els: &'a [ElementInfo], root_key: &str, key: &str) -> &'a ElementInfo {
    let prefix = format!("{}/", by_key(els, root_key).path);
    els.iter()
        .find(|e| e.key.as_deref() == Some(key) && e.path.starts_with(&prefix))
        .unwrap_or_else(|| panic!("missing element {key:?} under {root_key:?}"))
}

fn has_outline_ring<S: 'static>(rt: &Runtime<S>, rect: [f32; 4], width: f32, grow: f32) -> bool {
    rt.instances.iter().any(|i| {
        i.params[1] == KIND_RECT
            && (i.params[0] - width).abs() < 0.01
            && i.fill == [0.0; 4]
            && i.border[3] > 0.0
            && (i.rect[0] - (rect[0] - grow)).abs() < 0.5
            && (i.rect[1] - (rect[1] - grow)).abs() < 0.5
            && (i.rect[2] - (rect[2] + 2.0 * grow)).abs() < 0.5
            && (i.rect[3] - (rect[3] + 2.0 * grow)).abs() < 0.5
    })
}

fn has_border_rect<S: 'static>(rt: &Runtime<S>, rect: [f32; 4], width: f32) -> bool {
    rt.instances.iter().any(|i| {
        i.params[1] == KIND_RECT
            && (i.params[0] - width).abs() < 0.05
            && i.border[3] > 0.0
            && (i.rect[0] - rect[0]).abs() < 0.5
            && (i.rect[1] - rect[1]).abs() < 0.5
            && (i.rect[2] - rect[2]).abs() < 0.5
            && (i.rect[3] - rect[3]).abs() < 0.5
    })
}

fn square_custom_kit() -> Kit {
    let mut k = Kit::neutral(true);
    k.radius = Radius::square();
    k.metrics.progress = Some(ProgressMetrics {
        height: 4.0,
        border_width: 0.0,
        track_radius: 0.0,
        fill_radius: 0.0,
    });
    k.metrics.image_zoom = Some(ImageZoomMetrics {
        bar_radius: k.radius.lg,
        preview_bar_fill: Some(CUSTOM_SURFACE),
        stage_backdrop_fill: Some(CUSTOM_BG),
        stage_bar_fill: Some(CUSTOM_SURFACE),
        stage_bar_border_width: 1.0,
        stage_bar_border_color: Some(CUSTOM_BORDER),
    });
    k.metrics.menu = Some(MenuMetrics {
        border_width: 1.0,
        border_color: Some(CUSTOM_BORDER),
        fill: Some(CUSTOM_SURFACE),
        ..MenuMetrics::kit(&k)
    });
    k.metrics.focus_ring = Some(FocusRingMetrics::inset(1.0));
    k.metrics.keybind = Some(KeybindMetrics {
        fill: Some(CUSTOM_SURFACE),
        text_color: Some(CUSTOM_INK),
        ..KeybindMetrics::kit(&k)
    });
    k.metrics.checkbox = Some(CheckboxColors {
        fill: CUSTOM_ACCENT,
        border: CUSTOM_BORDER,
        mark: CUSTOM_DOT,
        unchecked_fill: Some(CUSTOM_UNCHECKED_FILL),
        unchecked_border: Some(CUSTOM_UNCHECKED_BORDER),
        size: 14.0,
        radius: 0.0,
        border_width: 1.5,
    });
    k.metrics.radio_look = Some(RadioLook {
        size: 14.0,
        dot_size: 6.0,
        border_width: 1.0,
        unchecked_fill: Some(CUSTOM_UNCHECKED_FILL),
        unchecked_border: Some(CUSTOM_UNCHECKED_BORDER),
        checked_fill: Some(CUSTOM_ACCENT),
        checked_border: Some(CUSTOM_BORDER),
        dot_fill: Some(CUSTOM_DOT),
        ..RadioLook::flat(&k)
    });
    let ib = |size, icon| IconButtonMetrics { size, radius: 0.0, icon };
    k.metrics.icon_button = Some(BySize {
        mini: ib(20.0, 12.0),
        small: ib(24.0, 14.0),
        regular: ib(28.0, 16.0),
        large: ib(32.0, 18.0),
        extra_large: ib(36.0, 20.0),
    });
    k.metrics.dialog = Some(DialogMetrics {
        radius: 0.0,
        padding: 14.0,
        title: None,
        fill: Some(CUSTOM_SURFACE),
        border_width: 1.0,
        border_color: Some(CUSTOM_BORDER),
        close_button_size: Some(ControlSize::Regular),
    });
    k.metrics.popover = Some(PopoverMetrics {
        border_width: 2.0,
        border_color: Some(CUSTOM_BORDER),
        ..PopoverMetrics::kit(&k)
    });
    k.metrics.badge = Some(BadgeMetrics {
        height: 20.0,
        padding_x: 6.0,
        radius: 0.0,
        border_width: 1.0,
    });
    k.metrics.callout = Some(CalloutMetrics {
        padding_x: 16.0,
        padding_y: 8.0,
        gap: 12.0,
        radius: 0.0,
        border_width: 1.0,
        neutral_fill: Some(CUSTOM_SURFACE),
        neutral_border: Some(CUSTOM_BORDER),
    });
    k
}

#[test]
fn default_and_custom_controls_and_overlays_honor_theme_parity() {
    struct App {
        kit: Kit,
        override_stage_builders: bool,
    }

    fn view(s: &App, _: &mut Cx<App>) -> El {
        let k = &s.kit;
        let mut layer = Vec::new();

        let menu = Menu::new("menu")
            .trigger(Button::new("Menu").build(k))
            .item(MenuItem::new("Open").key("open"))
            .open(true)
            .build(k, &mut layer);

        let popover = Popover::new("pop")
            .trigger(Button::new("Pop").build(k))
            .arrow(true)
            .open(true)
            .child(text("Popover body"))
            .build(k, &mut layer);

        Dialog::new("dlg", "Settings")
            .open(true)
            .fit()
            .on_close(|_: &mut App| {})
            .child(text("Body"))
            .build(k, &mut layer);

        let mut badge = Badge::new("v2")
            .trailing(el().key("trail").size(6.0, 6.0).fill(CUSTOM_INK));
        if s.override_stage_builders {
            badge = badge.colors(CUSTOM_BADGE_FILL, CUSTOM_BADGE_FG, Some(CUSTOM_BADGE_BORDER));
        }

        let body = col()
            .w(360.0)
            .padding(16.0)
            .gap(10.0)
            .items_start()
            .child(Progress::new(Some(0.5)).build(k).key("prog"))
            .child(Button::new("Save").state(State::Focus).build(k).key("btn-focus"))
            .child(IconButton::new(k.glyph.close).label("Close").state(State::Focus).build(k).key("ib-focus"))
            .child(Keybind::new(&["K"]).build(k).key("kb-neutral"))
            .child(Keybind::new(&["K"]).variant(KeybindVariant::Ghost).build(k).key("kb-ghost"))
            .child(Checkbox::new(false).label("Off").build(k).key("cb-off"))
            .child(Checkbox::new(true).label("On").build(k).key("cb-on"))
            .child(
                RadioGroup::new()
                    .item(RadioItem::new("A", false))
                    .item(RadioItem::new("B", true))
                    .build(k)
                    .key("radio"),
            )
            .child(badge.build(k).key("badge"))
            .child(Callout::neutral().title("Card").description("Body").build(k).key("callout-card"))
            .child(Callout::warning().banner().title("Banner").build(k).key("callout-banner"))
            .child(menu)
            .child(popover);

        root(body, layer)
    }

    // 1. Default Kit::neutral(true): exact legacy radii, borders, focus rings, and surface fills.
    let base = Kit::neutral(true);
    let mut rt_def = Runtime::new(
        App { kit: base.clone(), override_stage_builders: false },
        view,
        (600.0, 900.0),
        Env::new(true, 1.0),
    );
    rt_def.frame(0.0);
    rt_def.settle_all();
    rt_def.frame(0.0);
    let els = rt_def.elements();

    let track = under(&els, "prog", "track");
    let fill = under(&els, "prog", "fill");
    assert_eq!((track.radius, fill.radius), (999.0, 999.0));
    assert_eq!(track.border_color, Some(base.c.border_weak));

    let btn_r = by_key(&els, "btn-focus").rect;
    let ib_r = by_key(&els, "ib-focus").rect;
    assert!(has_outline_ring(&rt_def, btn_r, 2.0, 4.0), "default Button keeps (2.0, 2.0) focus ring");
    assert!(has_outline_ring(&rt_def, ib_r, 2.0, 4.0), "default IconButton keeps (2.0, 2.0) focus ring");

    let kb = under(&els, "kb-neutral", "key0");
    assert_eq!(kb.fill, base.c.layer_03);

    let cb_off = under(&els, "cb-off", "control");
    assert_eq!((cb_off.rect[2], cb_off.rect[3], cb_off.radius), (16.0, 16.0, base.radius.sm));
    assert_eq!((cb_off.fill, cb_off.border_color), (Color::TRANSPARENT, Some(base.c.border_weak)));

    let radio_on = under(&els, "radio", "dot");
    assert_eq!((radio_on.rect[2], radio_on.rect[3]), (6.0, 6.0));
    let dot_pose = rt_def.presented_pose(&radio_on.path).expect("default radio dot pose");
    assert!(!dot_pose.shadows().is_empty(), "default radio dot keeps depth/elevation shadows");

    let dlg_close = under(&els, "dlg-dialog", "close");
    assert_eq!((dlg_close.rect[2], dlg_close.rect[3]), (20.0, 20.0), "default dialog keeps 20x20 close");
    let dlg_panel = by_key(&els, "dlg-dialog");
    assert_eq!((dlg_panel.fill, dlg_panel.border_color), (base.c.layer_01, None));

    let menu_surface = by_key(&els, "menu-menu");
    assert_eq!((menu_surface.fill, menu_surface.border_color), (base.c.layer_01, None));

    let pop_surface = by_key(&els, "pop-content");
    assert_eq!(pop_surface.border_color, Some(base.alpha(base.c.std_border, 0.5)));

    let badge = by_key(&els, "badge");
    assert_eq!((badge.rect[3], badge.radius), (16.0, 2.0));
    assert_eq!(badge.border_color, Some(base.c.border_base));
    assert_eq!(under(&els, "badge", "trail").rect[2], 6.0);

    let callout_card = by_key(&els, "callout-card");
    assert_eq!((callout_card.radius, callout_card.fill, callout_card.border_color), (base.radius.md, base.c.layer_02, Some(base.c.border_base)));
    assert_eq!(by_key(&els, "callout-banner").radius, 0.0);

    // 2. Square-cornered custom Kit: zero radii and exact custom surfaces/borders/focus rings.
    let custom = square_custom_kit();
    let mut rt_sq = Runtime::new(
        App { kit: custom.clone(), override_stage_builders: true },
        view,
        (600.0, 900.0),
        Env::new(true, 1.0),
    );
    rt_sq.frame(0.0);
    rt_sq.settle_all();
    rt_sq.frame(0.0);
    let els = rt_sq.elements();

    let track = under(&els, "prog", "track");
    let fill = under(&els, "prog", "fill");
    assert_eq!((track.rect[3], track.radius, fill.radius, track.border_color), (4.0, 0.0, 0.0, None));

    let btn_r = by_key(&els, "btn-focus").rect;
    let ib_r = by_key(&els, "ib-focus").rect;
    assert!(has_outline_ring(&rt_sq, btn_r, 1.0, 0.0), "custom Button draws 1px inset focus ring");
    assert!(has_outline_ring(&rt_sq, ib_r, 1.0, 0.0), "custom IconButton draws 1px inset focus ring");
    assert!(!has_outline_ring(&rt_sq, btn_r, 2.0, 4.0), "legacy outward button ring replaced");

    let kb = under(&els, "kb-neutral", "key0");
    assert_eq!((kb.radius, kb.fill), (0.0, CUSTOM_SURFACE));
    let kb_text = els.iter().find(|e| e.path.starts_with(&format!("{}/", kb.path))).unwrap();
    assert_eq!(kb_text.text_color, Some(CUSTOM_INK));
    assert_eq!(under(&els, "kb-ghost", "key0").fill, Color::TRANSPARENT);

    let cb_off = under(&els, "cb-off", "control");
    assert_eq!((cb_off.rect[2], cb_off.rect[3], cb_off.radius), (14.0, 14.0, 0.0));
    assert_eq!((cb_off.fill, cb_off.border_color), (CUSTOM_UNCHECKED_FILL, Some(CUSTOM_UNCHECKED_BORDER)));
    let cb_on = under(&els, "cb-on", "control");
    assert_eq!((cb_on.fill, cb_on.border_color, cb_on.radius), (CUSTOM_ACCENT, Some(CUSTOM_BORDER), 0.0));

    let radio_prefix = format!("{}/", by_key(&els, "radio").path);
    let radio_items: Vec<&ElementInfo> = els
        .iter()
        .filter(|e| e.key.as_deref() == Some("control") && e.path.starts_with(&radio_prefix))
        .collect();
    assert_eq!(radio_items.len(), 2);
    assert_eq!((radio_items[0].rect[2], radio_items[0].fill), (14.0, CUSTOM_UNCHECKED_FILL));
    assert_eq!((radio_items[1].rect[2], radio_items[1].fill), (14.0, CUSTOM_ACCENT));
    let flat_dot = under(&els, "radio", "dot");
    assert_eq!(flat_dot.fill, CUSTOM_DOT);
    let flat_pose = rt_sq.presented_pose(&flat_dot.path).expect("flat radio dot pose");
    assert!(flat_pose.shadows().is_empty(), "RadioLook::flat removes dot rim/elevation shadows");

    let dlg_close = under(&els, "dlg-dialog", "close");
    assert_eq!((dlg_close.rect[2], dlg_close.rect[3], dlg_close.radius), (28.0, 28.0, 0.0), "Dialog close honours IconButtonMetrics");
    let dlg_panel = by_key(&els, "dlg-dialog");
    assert_eq!((dlg_panel.radius, dlg_panel.fill, dlg_panel.border_color), (0.0, CUSTOM_SURFACE, Some(CUSTOM_BORDER)));

    let menu_surface = by_key(&els, "menu-menu");
    assert_eq!((menu_surface.radius, menu_surface.fill, menu_surface.border_color), (0.0, CUSTOM_SURFACE, Some(CUSTOM_BORDER)));

    let pop_surface = by_key(&els, "pop-content");
    assert_eq!((pop_surface.radius, pop_surface.border_color), (0.0, Some(CUSTOM_BORDER)));
    assert!(has_border_rect(&rt_sq, pop_surface.rect, 2.0), "Popover honours PopoverMetrics::border_width");

    let badge = by_key(&els, "badge");
    assert_eq!((badge.rect[3], badge.radius, badge.fill, badge.border_color), (20.0, 0.0, CUSTOM_BADGE_FILL, Some(CUSTOM_BADGE_BORDER)));
    assert_eq!(under(&els, "badge", "label").text_color, Some(CUSTOM_BADGE_FG));
    assert_eq!(under(&els, "badge", "trail").rect[2], 6.0);

    let callout_card = by_key(&els, "callout-card");
    assert_eq!((callout_card.radius, callout_card.fill, callout_card.border_color), (0.0, CUSTOM_SURFACE, Some(CUSTOM_BORDER)));
    assert_eq!(callout_card.inset, [17.0, 9.0, 17.0, 9.0], "CalloutMetrics padding + 1pt all-around border");

    let callout_banner = by_key(&els, "callout-banner");
    assert_eq!(callout_banner.radius, 0.0);
    assert_eq!(callout_banner.border_color, Some(custom.c.warning.border));
    // Banner puts border_layout on bottom edge only (left/top/right stay at pure padding).
    assert_eq!(callout_banner.inset, [16.0, 8.0, 16.0, 9.0], "Banner Callout draws bottom rule only");
}

#[test]
fn sortable_code_editor_and_image_zoom_respect_default_and_square_radii_and_surfaces() {
    // 1. SortableList drop indicator bar: 1.0 default vs 0.0 under Radius::square().
    struct SortApp {
        kit: Kit,
        state: SortableState,
    }
    fn sort_view(s: &SortApp, _: &mut Cx<SortApp>) -> El {
        let items = ["a", "b", "c"].into_iter().map(|id| {
            SortableItem::new(id, id, el().w_full().h(32.0).child(text(id)))
        });
        let list = SortableList::new("slist")
            .items(items)
            .gap(4.0)
            .drag_presentation(SortableDragPresentation::Indicator)
            .state(&s.state, |st: &mut SortApp| &mut st.state)
            .on_move(|_: &mut SortApp, _| {})
            .build(&s.kit);
        col().size(200.0, 200.0).child(list)
    }
    for (kit, expected_r) in [(Kit::neutral(true), 1.0), (square_custom_kit(), 0.0)] {
        let mut rt = Runtime::new(SortApp { kit, state: SortableState::default() }, sort_view, (240.0, 240.0), Env::new(true, 1.0));
        rt.frame(0.0);
        rt.frame(1.0 / 60.0);
        let els = rt.elements();
        let ra = by_key(&els, "slist-item-a").rect;
        let rb = by_key(&els, "slist-item-b").rect;
        rt.pointer_move(40.0, ra[1] + 16.0);
        rt.pointer_down(40.0, ra[1] + 16.0);
        rt.pointer_move(40.0, rb[1] + rb[3] * 0.5);
        rt.frame(1.0 / 60.0);
        let els = rt.elements();
        let bar = by_key(&els, "slist-drop-bar");
        assert_eq!(bar.radius, expected_r, "SortableList drop bar radius");
    }

    // 2. CodeEditor fold buttons & bracket highlights: 2.0 default vs 0.0 under Radius::square().
    struct CodeApp {
        kit: Kit,
        edit: TextEdit,
        folds: Vec<FoldRange>,
    }
    fn code_view(s: &CodeApp, _: &mut Cx<CodeApp>) -> El {
        CodeEditor::new(&s.edit)
            .line_numbers(true)
            .folds(&s.folds)
            .on_edit(|st: &mut CodeApp| &mut st.edit)
            .build(&s.kit)
            .key("editor")
    }
    for (kit, expected_r) in [(Kit::neutral(true), 2.0), (square_custom_kit(), 0.0)] {
        let mut edit = TextEdit::new("fn main() {\n    call();\n}");
        edit.set_caret(10); // right before '{'
        let mut rt = Runtime::new(
            CodeApp { kit, edit, folds: vec![FoldRange::expanded(0, 2)] },
            code_view,
            (320.0, 200.0),
            Env::new(true, 1.0),
        );
        rt.frame(0.0);
        rt.frame(0.0);
        let els = rt.elements();
        let fold = by_key(&els, "fold-0");
        assert_eq!(fold.radius, expected_r, "CodeEditor fold button radius");
        let bracket_insts: Vec<&rune::render::Instance> = rt
            .instances
            .iter()
            .filter(|i| {
                i.params[1] == KIND_RECT
                    && (i.params[0] - 1.0).abs() < 0.01
                    && (i.fill[3] - 0.24).abs() < 0.02
                    && (i.border[3] - 0.55).abs() < 0.02
            })
            .collect();
        assert_eq!(bracket_insts.len(), 2, "two matching bracket highlights painted");
        for inst in bracket_insts {
            assert_eq!(inst.radii, [expected_r; 4], "CodeEditor bracket highlight radius");
        }
    }

    // 3. ImageZoom Preview & Stage bars and Stage surfaces (default, kit metrics, per-instance builders).
    struct ZoomApp {
        kit: Kit,
        preview: ImageZoom,
        stage: StageZoom,
        override_builders: bool,
    }
    fn zoom_view(s: &ZoomApp, _: &mut Cx<ZoomApp>) -> El {
        let mut stage = Stage::new(|st: &mut ZoomApp| &mut st.stage, [200.0, 120.0], el().fill(Color::WHITE));
        if s.override_builders {
            stage = stage
                .backdrop_fill(CUSTOM_BADGE_FILL)
                .bar_fill(CUSTOM_ACCENT)
                .bar_border(0.0, Color::TRANSPARENT);
        }
        let stage_el = stage.build(&s.stage, &s.kit, [320.0, 200.0]);
        let preview_el = Preview::new(|st: &mut ZoomApp| &mut st.preview, [200.0, 120.0], el().fill(Color::WHITE))
            .build(&s.preview, &s.kit, [320.0, 200.0], true);
        col().size(320.0, 420.0).child(el().size(320.0, 200.0).child(stage_el)).child(el().size(320.0, 200.0).child(preview_el))
    }

    let base = Kit::neutral(true);
    let mut rt_def = Runtime::new(
        ZoomApp { kit: base.clone(), preview: ImageZoom::default(), stage: StageZoom::default(), override_builders: false },
        zoom_view,
        (320.0, 420.0),
        Env::new(true, 1.0),
    );
    rt_def.frame(0.0);
    let els = rt_def.elements();
    assert_eq!(by_key(&els, "image-preview-controls").radius, 8.0);
    assert_eq!(by_key(&els, "image-preview-controls").fill, base.c.layer_01);
    assert_eq!(by_key(&els, "artifact-stage").fill, base.c.layer_01);
    let stage_bar = by_key(&els, "preview-controls");
    assert_eq!((stage_bar.radius, stage_bar.fill, stage_bar.border_color), (8.0, base.c.bg_base, Some(base.c.border_base)));

    let custom = square_custom_kit();
    let mut rt_sq = Runtime::new(
        ZoomApp { kit: custom.clone(), preview: ImageZoom::default(), stage: StageZoom::default(), override_builders: false },
        zoom_view,
        (320.0, 420.0),
        Env::new(true, 1.0),
    );
    rt_sq.frame(0.0);
    let els = rt_sq.elements();
    assert_eq!((by_key(&els, "image-preview-controls").radius, by_key(&els, "image-preview-controls").fill), (0.0, CUSTOM_SURFACE));
    assert_eq!(by_key(&els, "artifact-stage").fill, CUSTOM_BG);
    let stage_bar = by_key(&els, "preview-controls");
    assert_eq!((stage_bar.radius, stage_bar.fill, stage_bar.border_color), (0.0, CUSTOM_SURFACE, Some(CUSTOM_BORDER)));

    let mut rt_bld = Runtime::new(
        ZoomApp { kit: custom, preview: ImageZoom::default(), stage: StageZoom::default(), override_builders: true },
        zoom_view,
        (320.0, 420.0),
        Env::new(true, 1.0),
    );
    rt_bld.frame(0.0);
    let els = rt_bld.elements();
    assert_eq!(by_key(&els, "artifact-stage").fill, CUSTOM_BADGE_FILL);
    let stage_bar = by_key(&els, "preview-controls");
    assert_eq!((stage_bar.fill, stage_bar.border_color), (CUSTOM_ACCENT, None));
}

#[test]
fn theme_parity_metrics_sanitize_bad_floats_without_panicking() {
    fn view(bad: &f32, _: &mut Cx<f32>) -> El {
        let v = *bad;
        let mut k = Kit::neutral(true);
        k.radius = Radius { xs: v, sm: v, md: v, lg: v, xl: v };
        k.metrics.focus_ring = Some(FocusRingMetrics { width: v, offset: v });
        k.metrics.radio_look = Some(RadioLook { size: v, dot_size: v, border_width: v, ..RadioLook::flat(&k) });
        k.metrics.badge = Some(BadgeMetrics { height: v, padding_x: v, radius: v, border_width: v });
        k.metrics.callout = Some(CalloutMetrics { padding_x: v, padding_y: v, gap: v, radius: v, border_width: v, ..CalloutMetrics::kit(&k) });
        k.metrics.image_zoom = Some(ImageZoomMetrics { bar_radius: v, stage_bar_border_width: v, ..ImageZoomMetrics::kit(&k) });
        k.metrics.checkbox = Some(CheckboxColors { size: v, radius: v, border_width: v, ..CheckboxColors::kit(&k) });
        k.metrics.progress = Some(ProgressMetrics { height: v, border_width: v, track_radius: v, fill_radius: v });
        col()
            .child(Button::new("Ok").state(State::Focus).build(&k))
            .child(Checkbox::new(false).label("Check").build(&k))
            .child(RadioGroup::new().item(RadioItem::new("Opt", true)).build(&k))
            .child(Badge::new("Tag").build(&k))
            .child(Callout::neutral().title("Note").build(&k))
            .child(Callout::warning().banner().title("Bar").build(&k))
            .child(Progress::new(Some(0.5)).build(&k))
    }

    for bad in [-8.0, f32::NAN, f32::INFINITY, f32::NEG_INFINITY] {
        let mut rt = Runtime::new(bad, view, (320.0, 480.0), Env::new(true, 1.0));
        rt.frame(0.0);
        for e in rt.elements() {
            assert!(e.rect.iter().all(|x| x.is_finite()), "bad={bad}: non-finite rect on {}", e.path);
            assert!(e.radius.is_finite() && e.radius >= 0.0, "bad={bad}: invalid radius on {}", e.path);
        }
    }
}

#[test]
fn text_scale_preserves_radio_offset_dialog_close_roundtrip_and_callout_border_inset() {
    fn view(k: &Kit, _: &mut Cx<Kit>) -> El {
        let mut layer = Vec::new();
        Dialog::new("dlg", "Settings")
            .open(true)
            .fit()
            .on_close(|_: &mut Kit| {})
            .child(text("Body"))
            .build(k, &mut layer);
        let body = col()
            .w(360.0)
            .padding(16.0)
            .gap(10.0)
            .items_start()
            .child(RadioGroup::new().item(RadioItem::new("Option", true)).build(k).key("radio"))
            .child(Callout::neutral().title("Notice").build(k).key("callout"));
        root(body, layer)
    }

    let render = |k: Kit| {
        let mut rt = Runtime::new(k, view, (600.0, 600.0), Env::new(true, 1.0));
        rt.frame(0.0);
        rt.settle_all();
        rt.frame(0.0);
        rt.elements()
    };

    let base = Kit::neutral(true);
    let els_1x = render(base.clone());
    let els_2x = render(base.with_text_scale(2.0));
    let els_rt = render(base.with_text_scale(2.0).with_text_scale(1.0));

    // 1. RadioGroup preserves legacy y = 2.0 vertical offset at 1x and 2x text scale.
    for (label, els, expected_stack_h) in [("1x", &els_1x, 20.0), ("2x", &els_2x, 40.0)] {
        let stack = under(els, "radio", "stack");
        let ctrl = under(els, "radio", "control");
        assert_eq!(stack.rect[3], expected_stack_h, "{label}: radio stack height");
        assert_eq!((ctrl.rect[2], ctrl.rect[3]), (16.0, 16.0), "{label}: radio circle size");
        assert!(
            (ctrl.rect[1] - stack.rect[1] - 2.0).abs() < 1e-3,
            "{label}: expected y=2.0 offset, got {}",
            ctrl.rect[1] - stack.rect[1]
        );
    }

    // 2. Dialog with_text_scale(2.0).with_text_scale(1.0) keeps compact 20x20 (-2, -2) close button.
    let close_1x = under(&els_1x, "dlg-dialog", "close");
    let header_1x = under(&els_1x, "dlg-dialog", "header");
    let close_rt = under(&els_rt, "dlg-dialog", "close");
    let close_2x = under(&els_2x, "dlg-dialog", "close");
    let header_2x = under(&els_2x, "dlg-dialog", "header");
    assert_eq!((close_1x.rect[2], close_1x.rect[3]), (20.0, 20.0), "1x dialog close is 20x20");
    assert_eq!((close_rt.rect[2], close_rt.rect[3]), (20.0, 20.0), "2x->1x dialog close stays 20x20");
    for (i, (got, want)) in close_rt.rect.into_iter().zip(close_1x.rect).enumerate() {
        assert!(
            (got - want).abs() < 1e-3,
            "2x->1x roundtrip changed dialog close rect[{i}]: {:?} vs {:?}",
            close_rt.rect,
            close_1x.rect
        );
    }
    assert!(
        (close_1x.rect[1] - header_1x.rect[1] - 14.0).abs() < 1e-3,
        "1x dialog close keeps -2pt top margin inside 16pt header padding"
    );
    assert_eq!((close_2x.rect[2], close_2x.rect[3]), (40.0, 40.0), "2x dialog close scales to 40x40");
    assert!(
        (close_2x.rect[1] - header_2x.rect[1] - 14.0).abs() < 1e-3,
        "2x dialog close keeps -2pt top margin inside 16pt header padding"
    );

    // 3. Callout preserves 1pt layout inset when border_width > 0 even with a transparent border,
    //    and omits the border inset only when border_width == 0.
    let mut transparent_border = base.clone();
    transparent_border.metrics.callout = Some(CalloutMetrics {
        neutral_border: Some(Color::TRANSPARENT),
        ..CalloutMetrics::kit(&base)
    });
    let els_tb = render(transparent_border);
    assert_eq!(
        by_key(&els_tb, "callout").inset,
        [13.0, 11.0, 13.0, 11.0],
        "transparent callout border still preserves 1pt layout inset"
    );

    let mut zero_border = base.clone();
    zero_border.metrics.callout = Some(CalloutMetrics { border_width: 0.0, ..CalloutMetrics::kit(&base) });
    let els_zb = render(zero_border);
    assert_eq!(
        by_key(&els_zb, "callout").inset,
        [12.0, 10.0, 12.0, 10.0],
        "border_width == 0.0 omits callout border inset"
    );
}
