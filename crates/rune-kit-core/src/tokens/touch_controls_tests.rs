use std::cell::Cell;
use std::rc::Rc;

use rune::runtime::ElementInfo;
use rune::{Cx, Direction, El, Env, Runtime, TextEdit, TouchPhase, col, el};

use crate::tokens::metrics::TOUCH_TARGET_MIN;
#[allow(deprecated)]
use crate::ButtonSize;
#[cfg(feature = "menu")]
use crate::{Menu, MenuItem};
#[cfg(feature = "shell-layout")]
use crate::{NavigationPage, NavigationStack, NavigationStackState};
use crate::{
    Button, ButtonMetrics, BySize, Checkbox, Combobox, ComboboxEvent, ComboboxOption,
    ComboboxState, ControlSize, DateField, DateFieldState, DateTimeField, DateTimeFieldState,
    DateTimeValue, DateValue, Dialog, DialogMetrics, FieldMetrics, IconButton, IconButtonMetrics,
    IconButtonVariant, Kit, KitCx, KitEnv, KitTheme, List, ListItem, ListRow, PopupItem, PopupList,
    PopupRowMetrics, RadioGroup, RadioItem, Select, SelectAppearance, Switch, TextField, TextInput,
    TimeValue, Toast, ToastRegion, root,
};

fn close(a: f32, b: f32) -> bool {
    (a - b).abs() < 0.5
}

fn close_f32(a: f32, b: f32) -> bool {
    (a - b).abs() < 1e-4
}

fn settle<S: 'static>(rt: &mut Runtime<S>) {
    rt.frame(0.0);
    rt.settle_all();
    rt.frame(1.0 / 60.0);
}

fn find_el<S: 'static>(rt: &Runtime<S>, key: &str) -> ElementInfo {
    rt.elements()
        .into_iter()
        .find(|e| e.key.as_deref() == Some(key) && !e.exiting)
        .unwrap_or_else(|| panic!("missing element {key:?}"))
}

fn has_el<S: 'static>(rt: &Runtime<S>, key: &str) -> bool {
    rt.elements().into_iter().any(|e| e.key.as_deref() == Some(key) && !e.exiting)
}

fn under_el<S: 'static>(rt: &Runtime<S>, parent: &str, key: &str) -> ElementInfo {
    let els = rt.elements();
    let prefix = format!(
        "{}/",
        els.iter()
            .find(|e| e.key.as_deref() == Some(parent) && !e.exiting)
            .unwrap_or_else(|| panic!("missing parent {parent:?}"))
            .path
    );
    els.into_iter()
        .find(|e| e.key.as_deref() == Some(key) && !e.exiting && e.path.starts_with(&prefix))
        .unwrap_or_else(|| panic!("missing element {key:?} under {parent:?}"))
}

fn tap_at<S: 'static>(rt: &mut Runtime<S>, id: u64, x: f32, y: f32, t: f64) {
    rt.touch(id, TouchPhase::Started, x, y, t);
    rt.touch(id, TouchPhase::Ended, x, y, t + 0.02);
    rt.frame(t + 0.03);
}

#[test]
fn kit_env_theme_caching_opt_out_and_live_pointer_switching() {
    // Default KitEnv starts desktop; builder toggles touch_controls cleanly.
    let env_desk = KitEnv::new(true);
    let env_touch = env_desk.touch_controls(true);
    assert!(!env_desk.touch_controls);
    assert!(env_touch.touch_controls);

    // KitTheme::fixed stays pointer-identical across desktop and touch environments when unset.
    let fixed = KitTheme::fixed(Kit::neutral(true));
    assert!(Rc::ptr_eq(&fixed.kit(&env_desk), &fixed.kit(&env_touch)));
    assert!(!fixed.kit(&env_touch).touch_controls());

    // KitTheme::neutral caches Rc<Kit> per KitEnv and distinguishes touch vs desktop.
    let neutral = KitTheme::neutral();
    let d0 = neutral.kit(&env_desk);
    let d1 = neutral.kit(&env_desk);
    let t0 = neutral.kit(&env_touch);
    let t1 = neutral.kit(&env_touch);
    assert!(Rc::ptr_eq(&d0, &d1));
    assert!(Rc::ptr_eq(&t0, &t1));
    assert!(!Rc::ptr_eq(&d0, &t0));
    assert!(!d0.touch_controls());
    assert!(t0.touch_controls());

    // Explicit opt-out on KitTheme::with_touch_controls and inside KitTheme::new survives chaining.
    #[derive(Clone, Copy, PartialEq, Eq, Debug)]
    struct Tag(u8);
    let opt_out = neutral.with_touch_controls(false).with_text_scale(1.25).with_ext(Tag(7));
    assert!(!opt_out.kit(&env_touch).touch_controls());
    assert_eq!(opt_out.kit(&env_touch).text_scale(), 1.25);
    assert_eq!(opt_out.kit(&env_touch).ext_override::<Tag>(), Some(&Tag(7)));

    let opt_in = fixed.with_ext(Tag(3)).with_text_scale(1.25).with_touch_controls(true);
    assert!(opt_in.kit(&env_desk).touch_controls());
    assert_eq!(opt_in.kit(&env_desk).text_scale(), 1.25);
    assert_eq!(opt_in.kit(&env_desk).ext_override::<Tag>(), Some(&Tag(3)));

    let pinned_off = KitTheme::new(|env| Kit::neutral(env.dark).with_touch_controls(false));
    assert!(!pinned_off.kit(&env_touch).touch_controls());

    // Live Runtime pointer switching: touch -> mouse move -> touch -> wheel -> set_touch_controls.
    struct App {
        opt_out: KitTheme,
        seen_auto: Rc<Cell<bool>>,
        seen_opt_out: Rc<Cell<bool>>,
    }

    fn view(s: &App, cx: &mut Cx<App>) -> El {
        let k = cx.kit();
        s.seen_auto.set(k.touch_controls());
        let auto_btn = Button::new("Ok").build(&k).key("auto-btn");
        let opt_btn = cx.with_kit(&s.opt_out, |cx| {
            let ko = cx.kit();
            s.seen_opt_out.set(ko.touch_controls());
            Button::new("Ok").build(&ko).key("opt-btn")
        });
        col().padding(8.0).gap(8.0).child(auto_btn).child(opt_btn)
    }

    let seen_auto = Rc::new(Cell::new(false));
    let seen_opt_out = Rc::new(Cell::new(false));
    let mut rt = Runtime::new(
        App {
            opt_out: KitTheme::neutral().with_touch_controls(false),
            seen_auto: seen_auto.clone(),
            seen_opt_out: seen_opt_out.clone(),
        },
        view,
        (320.0, 200.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    assert!(!rt.touch_controls());
    assert!(!seen_auto.get());
    assert!(!seen_opt_out.get());
    assert!(close(find_el(&rt, "auto-btn").rect[3], 24.0));
    assert!(close(find_el(&rt, "opt-btn").rect[3], 24.0));

    // Touch input flips Cx::touch_controls -> KitCx::kit -> 44 pt buttons; opt-out stays 24 pt.
    tap_at(&mut rt, 1, 200.0, 150.0, 0.05);
    settle(&mut rt);
    assert!(rt.touch_controls());
    assert!(seen_auto.get());
    assert!(!seen_opt_out.get());
    assert!(close(find_el(&rt, "auto-btn").rect[3], TOUCH_TARGET_MIN));
    assert!(close(find_el(&rt, "opt-btn").rect[3], 24.0));

    // Mouse movement restores desktop sizing.
    rt.pointer_move(210.0, 150.0);
    rt.frame(0.15);
    settle(&mut rt);
    assert!(!rt.touch_controls());
    assert!(!seen_auto.get());
    assert!(close(find_el(&rt, "auto-btn").rect[3], 24.0));

    // Touch again, then mouse wheel restores desktop sizing.
    tap_at(&mut rt, 2, 200.0, 150.0, 0.2);
    settle(&mut rt);
    assert!(rt.touch_controls());
    assert!(close(find_el(&rt, "auto-btn").rect[3], TOUCH_TARGET_MIN));

    rt.wheel(200.0, 150.0, -24.0);
    rt.frame(0.3);
    settle(&mut rt);
    assert!(!rt.touch_controls());
    assert!(!seen_auto.get());
    assert!(close(find_el(&rt, "auto-btn").rect[3], 24.0));

    // Deterministic Runtime::set_touch_controls.
    rt.set_touch_controls(true);
    rt.frame(0.35);
    settle(&mut rt);
    assert!(seen_auto.get());
    assert!(!seen_opt_out.get());
    assert!(close(find_el(&rt, "auto-btn").rect[3], TOUCH_TARGET_MIN));
}

#[test]
fn custom_metrics_and_text_scale_commute_without_baking_floor() {
    let mut base = Kit::neutral(true);
    let bm = |h, r, ic| ButtonMetrics { height: h, padding_x: 10.0, radius: r, icon: ic };
    base.metrics.button = Some(BySize {
        mini: bm(18.0, 3.0, 10.0),
        small: bm(22.0, 4.0, 12.0),
        regular: bm(26.0, 5.0, 14.0),
        large: bm(32.0, 6.0, 16.0),
        extra_large: bm(48.0, 9.0, 18.0),
    });
    let ibm = |s, r, ic| IconButtonMetrics { size: s, radius: r, icon: ic };
    base.metrics.icon_button = Some(BySize {
        mini: ibm(20.0, 3.0, 11.0),
        small: ibm(24.0, 4.0, 13.0),
        regular: ibm(28.0, 5.0, 15.0),
        large: ibm(34.0, 7.0, 17.0),
        extra_large: ibm(50.0, 9.0, 19.0),
    });
    base.metrics.field = Some(FieldMetrics {
        height: 26.0,
        large_height: 34.0,
        radius: 7.0,
        ..FieldMetrics::kit(&base)
    });
    base.metrics.popup_row = Some(PopupRowMetrics {
        height: 24.0,
        radius: 5.0,
        ..PopupRowMetrics::kit(&base)
    });

    for scale in [0.5_f32, 1.0, 1.25, 2.0] {
        let desk = base.with_text_scale(scale);
        let a = desk.with_touch_controls(true);
        let b = base.with_touch_controls(true).with_text_scale(scale);
        assert_eq!(a.metrics, b.metrics, "metrics must commute at scale {scale}");

        for sz in [
            ControlSize::Mini,
            ControlSize::Small,
            ControlSize::Regular,
            ControlSize::Large,
            ControlSize::ExtraLarge,
        ] {
            let db = desk.button_metrics(sz);
            let ab = a.button_metrics(sz);
            let bb = b.button_metrics(sz);
            assert_eq!(ab, bb);
            assert!(close_f32(ab.height, db.height.max(TOUCH_TARGET_MIN)));
            assert_eq!(ab.icon, db.icon, "touch floor must not alter button icon");
            assert_eq!(ab.radius, db.radius, "touch floor must not alter button radius");

            let di = desk.icon_button_metrics(sz);
            let ai = a.icon_button_metrics(sz);
            let bi = b.icon_button_metrics(sz);
            assert_eq!(ai, bi);
            assert!(close_f32(ai.size, di.size.max(TOUCH_TARGET_MIN)));
            assert_eq!(ai.icon, di.icon, "touch floor must not alter icon_button icon");
            assert_eq!(ai.radius, di.radius, "touch floor must not alter icon_button radius");
        }

        let df = desk.field_metrics();
        let af = a.field_metrics();
        let bf = b.field_metrics();
        assert_eq!(af, bf);
        assert!(close_f32(af.height, df.height.max(TOUCH_TARGET_MIN)));
        assert!(close_f32(af.large_height, df.large_height.max(TOUCH_TARGET_MIN)));
        assert_eq!(af.radius, df.radius);

        let dp = desk.popup_row_metrics();
        let ap = a.popup_row_metrics();
        let bp = b.popup_row_metrics();
        assert_eq!(ap, bp);
        assert!(close_f32(ap.height, dp.height.max(TOUCH_TARGET_MIN)));
        assert_eq!(ap.radius, dp.radius);

        // Turning touch back off restores exact unfloored scaled metrics (44.0 was never baked).
        let back = b.with_touch_controls(false);
        assert_eq!(back.field_metrics(), df);
        assert_eq!(back.popup_row_metrics(), dp);
        assert_eq!(back.button_metrics(ControlSize::Regular), desk.button_metrics(ControlSize::Regular));
        assert_eq!(back.icon_button_metrics(ControlSize::Regular), desk.icon_button_metrics(ControlSize::Regular));
    }
}

#[test]
#[allow(deprecated)]
fn desktop_parity_and_row_box_controls_meet_touch_floor() {
    struct App {
        touch: bool,
        text_scale: f32,
        edit: TextEdit,
        list_search: TextEdit,
        date: DateFieldState,
        dt: DateTimeFieldState,
        combo_single: ComboboxState,
        combo_multi: ComboboxState,
        #[cfg(feature = "shell-layout")]
        nav: NavigationStackState<&'static str>,
    }

    fn view(s: &App, #[cfg_attr(not(feature = "shell-layout"), allow(unused_variables))] cx: &mut Cx<App>) -> El {
        let k = Kit::neutral(true).with_text_scale(s.text_scale).with_touch_controls(s.touch);
        let mut layer = Vec::new();
        let opts = [
            ComboboxOption::new("a", "Alpha"),
            ComboboxOption::new("b", "Beta"),
        ];

        #[cfg(feature = "shell-layout")]
        let nav_s = {
            let mut nav_s = NavigationStack::new("nav", &s.nav).with_cx(cx).page(|id| {
                NavigationPage::new(*id, *id, el().h(20.0))
            });
            if s.nav.depth() > 1 {
                nav_s = nav_s.on_back(|s: &mut App, _| { s.nav.pop(); });
            }
            nav_s
        };

        let content = col()
            .w(500.0)
            .gap(4.0)
            .child(Button::new("X").control_size(ControlSize::Mini).build(&k).key("btn-mini"))
            .child(Button::new("X").control_size(ControlSize::Regular).build(&k).key("btn-reg"))
            .child(Button::new("X").size(ButtonSize::Small).build(&k).key("btn-leg-sm"))
            .child(Button::new("X").size(ButtonSize::Normal).build(&k).key("btn-leg-nm"))
            .child(Button::new("X").size(ButtonSize::Large).build(&k).key("btn-leg-lg"))
            .child(IconButton::new(k.glyph.close).control_size(ControlSize::Mini).label("X").build(&k).key("ib-mini"))
            .child(IconButton::new(k.glyph.close).control_size(ControlSize::Regular).label("X").build(&k).key("ib-reg"))
            .child(TextInput::new(&s.edit).clear_button().build(&k).key("ti-clear"))
            .child(TextInput::new(&s.edit).large().copy_button().build(&k).key("ti-copy"))
            .child(TextField::new("Name", &s.edit).copyable().build(&k).key("tf"))
            .child(DateField::new(&s.date).key("df").build(&k, &mut layer))
            .child(DateTimeField::new(&s.dt).key("dtf").build_with_picker(&k, &mut layer))
            .child(Select::new("sel-in", &["A", "B"]).current(Some("A")).open(true).build(&k, &mut layer))
            .child(Select::new("sel-fd", &["A", "B"]).appearance(SelectAppearance::Field).current(Some("A")).build(&k, &mut layer))
            .child(Select::new("sel-sz", &["A", "B"]).control_size(ControlSize::Mini).current(Some("A")).build(&k, &mut layer))
            .child(
                Combobox::new("cb1", &s.combo_single, &opts, |s: &mut App| &mut s.combo_single)
                    .build(&k, &mut layer),
            )
            .child(
                Combobox::new("cbm", &s.combo_multi, &opts, |s: &mut App| &mut s.combo_multi)
                    .multiple(true)
                    .selected(["a"])
                    .build(&k, &mut layer),
            );
        #[cfg(feature = "menu")]
        let content = content
            .child(
                Menu::new("mc")
                    .open(true)
                    .trigger(el().size(20.0, 20.0))
                    .item(MenuItem::new("Cut").key("mc-item"))
                    .build(&k, &mut layer),
            )
            .child(
                Menu::new("ms")
                    .standard()
                    .open(true)
                    .trigger(el().size(20.0, 20.0))
                    .item(MenuItem::new("Copy").key("ms-item"))
                    .build(&k, &mut layer),
            );
        let content = content
            .child(
                PopupList::<App>::new("pl", "btn-reg")
                    .items([PopupItem::new("p0", "Row zero")])
                    .build_list(&k)
                    .key("pl-list"),
            )
            .child(ListRow::new("Row mini").control_size(ControlSize::Mini).build(&k).key("lr-mini"))
            .child(ListRow::new("Row reg").control_size(ControlSize::Regular).build(&k).key("lr-reg"))
            .child(
                List::new()
                    .search(&s.list_search, "Filter")
                    .item(ListItem::new("One").on_select(|_: &mut App, _| {}))
                    .build(&k)
                    .key("list"),
            );
        #[cfg(feature = "shell-layout")]
        let content = content.child(el().w(360.0).h(120.0).child(nav_s.build(&k)));
        root(content, layer)
    }

    let mut combo_single = ComboboxState::default();
    combo_single.step(ComboboxEvent::Toggle { current: None });
    #[cfg(feature = "shell-layout")]
    let nav = {
        let mut nav = NavigationStackState::new("Home");
        nav.push("Detail");
        nav
    };
    let date_val = DateValue::new(2026, 12, 16).unwrap();
    let time_val = TimeValue::hm(9, 30).unwrap();

    let make = |touch: bool, text_scale: f32| {
        let mut rt = Runtime::new(
            App {
                touch,
                text_scale,
                edit: TextEdit::new("hello"),
                list_search: TextEdit::new(""),
                date: DateFieldState::new(Some(date_val)),
                dt: DateTimeFieldState::new(Some(DateTimeValue::new(date_val, time_val))),
                combo_single: combo_single.clone(),
                combo_multi: ComboboxState::default(),
                #[cfg(feature = "shell-layout")]
                nav: nav.clone(),
            },
            view,
            (800.0, 1800.0),
            Env::new(true, 1.0),
        );
        settle(&mut rt);
        rt
    };

    // Desktop mode (touch == false): verify exact untouched desktop heights.
    let desk = make(false, 1.0);
    assert!(close(find_el(&desk, "btn-mini").rect[3], 16.0));
    assert!(close(find_el(&desk, "btn-reg").rect[3], 24.0));
    assert!(close(find_el(&desk, "btn-leg-sm").rect[3], 24.0));
    assert!(close(find_el(&desk, "btn-leg-nm").rect[3], 28.0));
    assert!(close(find_el(&desk, "btn-leg-lg").rect[3], 32.0));
    assert!(close(find_el(&desk, "ib-reg").rect[2], 24.0));
    assert!(close(find_el(&desk, "ti-clear").rect[3], 28.0));
    assert!(close(under_el(&desk, "tf", "wrapper").rect[3], 32.0));
    assert!(close(find_el(&desk, "sel-in-trigger").rect[3], 24.0));
    assert!(close(find_el(&desk, "sel-fd-trigger").rect[3], 28.0));
    assert!(close(find_el(&desk, "sel-sz-trigger").rect[3], 16.0));
    assert!(close(find_el(&desk, "cbm-value-trigger").rect[3], 28.0));
    assert!(close(find_el(&desk, "cbm-chip-remove-a").rect[2], 16.0));
    assert!(close(find_el(&desk, "cbm-chip-remove-a").rect[3], 16.0));
    assert!(close(under_el(&desk, "list", "input").rect[3], 20.0));
    #[cfg(feature = "menu")]
    assert!(close(find_el(&desk, "mc-item").rect[3], 28.0));
    assert!(close(find_el(&desk, "lr-mini").rect[3], 24.0));
    assert!(close(find_el(&desk, "lr-reg").rect[3], 36.0));

    // Touch mode (touch == true): every row/box control meets >= 44 pt.
    let touch = make(true, 1.0);
    for key in [
        "btn-mini",
        "btn-reg",
        "btn-leg-sm",
        "btn-leg-nm",
        "btn-leg-lg",
        "ib-mini",
        "ib-reg",
        "sel-in-trigger",
        "df-picker",
        "dtf-picker",
        #[cfg(feature = "shell-layout")]
        "nav-back",
    ] {
        let r = find_el(&touch, key).rect;
        assert!(r[2] >= TOUCH_TARGET_MIN - 0.5, "{key} width {} < 44", r[2]);
        assert!(r[3] >= TOUCH_TARGET_MIN - 0.5, "{key} height {} < 44", r[3]);
    }
    for key in [
        "ti-clear",
        "ti-copy",
        "sel-fd-trigger",
        "sel-sz-trigger",
        "cbm-value-trigger",
        "cb1-option-a",
        #[cfg(feature = "menu")]
        "mc-item",
        #[cfg(feature = "menu")]
        "ms-item",
        "pl-option-p0",
        "lr-mini",
        "lr-reg",
        #[cfg(feature = "shell-layout")]
        "nav-bar-row",
    ] {
        let r = find_el(&touch, key).rect;
        assert!(r[3] >= TOUCH_TARGET_MIN - 0.5, "{key} height {} < 44", r[3]);
    }
    assert!(under_el(&touch, "ti-clear", "action").rect[2] >= TOUCH_TARGET_MIN - 0.5);
    assert!(under_el(&touch, "ti-clear", "action").rect[3] >= TOUCH_TARGET_MIN - 0.5);
    assert!(under_el(&touch, "ti-copy", "action").rect[2] >= TOUCH_TARGET_MIN - 0.5);
    assert!(under_el(&touch, "tf", "wrapper").rect[3] >= TOUCH_TARGET_MIN - 0.5);
    assert!(under_el(&touch, "tf", "copy").rect[2] >= TOUCH_TARGET_MIN - 0.5);
    assert!(under_el(&touch, "sel-in-content", "option0").rect[3] >= TOUCH_TARGET_MIN - 0.5);
    assert!(under_el(&touch, "cb1-content", "search").rect[3] >= TOUCH_TARGET_MIN - 0.5);
    let chip_rm = find_el(&touch, "cbm-chip-remove-a").rect;
    let chip_vis = under_el(&touch, "cbm-chip-remove-a", "remove-visual").rect;
    assert!(chip_rm[2] >= TOUCH_TARGET_MIN - 0.5 && chip_rm[3] >= TOUCH_TARGET_MIN - 0.5);
    assert!(close(chip_vis[2], 16.0) && close(chip_vis[3], 16.0));
    assert!(under_el(&touch, "list", "search").rect[3] >= TOUCH_TARGET_MIN - 0.5);
    assert!(under_el(&touch, "list", "input").rect[3] >= TOUCH_TARGET_MIN - 0.5);
    assert!(under_el(&touch, "list", "item0").rect[3] >= TOUCH_TARGET_MIN - 0.5);

    // NavigationStack default bar_h stays >= 44 pt under touch even at 0.5x text scale.
    #[cfg(feature = "shell-layout")]
    {
        let small_touch = make(true, 0.5);
        assert!(find_el(&small_touch, "nav-bar-row").rect[3] >= TOUCH_TARGET_MIN - 0.5);
    }
}

#[test]
fn compact_chrome_hit_halos_preserve_visuals_and_fire_outside_taps() {
    struct App {
        touch: bool,
        cb_hits: usize,
        radio_hits: usize,
        radio_desc_hits: usize,
        sw_compact_hits: usize,
        sw_web_hits: usize,
        sw_std_hits: usize,
    }

    fn view(s: &App, _: &mut Cx<App>) -> El {
        let k = Kit::neutral(true).with_touch_controls(s.touch);
        col()
            .items_start()
            .padding(16.0)
            .gap(16.0)
            .child(
                Checkbox::new(false)
                    .label("Agree")
                    .hide_label()
                    .on_toggle(|s: &mut App| s.cb_hits += 1)
                    .build(&k)
                    .key("cb"),
            )
            .child(
                RadioGroup::new()
                    .item(RadioItem::new("A", false).on_select(|s: &mut App| s.radio_hits += 1))
                    .item(
                        RadioItem::new("B", true)
                            .description("Helper line")
                            .on_select(|s: &mut App| s.radio_desc_hits += 1),
                    )
                    .build(&k)
                    .key("rg"),
            )
            .child(
                Switch::new(false)
                    .label("Compact")
                    .hide_label()
                    .on_toggle(|s: &mut App| s.sw_compact_hits += 1)
                    .build(&k)
                    .key("sw-compact"),
            )
            .child(
                Switch::new(false)
                    .web()
                    .label("Web")
                    .hide_label()
                    .on_toggle(|s: &mut App| s.sw_web_hits += 1)
                    .build(&k)
                    .key("sw-web"),
            )
            .child(
                Switch::new(false)
                    .standard()
                    .label("Standard")
                    .hide_label()
                    .on_toggle(|s: &mut App| s.sw_std_hits += 1)
                    .build(&k)
                    .key("sw-std"),
            )
    }

    let make = |touch: bool| {
        let mut rt = Runtime::new(
            App {
                touch,
                cb_hits: 0,
                radio_hits: 0,
                radio_desc_hits: 0,
                sw_compact_hits: 0,
                sw_web_hits: 0,
                sw_std_hits: 0,
            },
            view,
            (400.0, 500.0),
            Env::new(true, 1.0),
        );
        settle(&mut rt);
        rt
    };

    // Desktop mode keeps compact outer boxes identical to their visuals.
    let desk = make(false);
    let desk_cb_ctrl = under_el(&desk, "cb", "control").rect;
    let desk_sw_c = under_el(&desk, "sw-compact", "control").rect;
    let desk_sw_w = under_el(&desk, "sw-web", "control").rect;
    let desk_sw_s = under_el(&desk, "sw-std", "control").rect;
    let desk_radio_ctrl = under_el(&desk, "item0", "control").rect;
    assert!(close(find_el(&desk, "cb").rect[2], desk_cb_ctrl[2]));
    assert!(close(find_el(&desk, "sw-compact").rect[3], desk_sw_c[3]));

    // Touch mode: 44x44 outer boxes with unchanged inner visuals, firing taps 10 pt outside visual.
    let mut touch = make(true);
    let cb = find_el(&touch, "cb").rect;
    let cb_ctrl = under_el(&touch, "cb", "control").rect;
    assert!(close(cb[2], TOUCH_TARGET_MIN) && close(cb[3], TOUCH_TARGET_MIN));
    assert!(close(cb_ctrl[2], desk_cb_ctrl[2]) && close(cb_ctrl[3], desk_cb_ctrl[3]));
    tap_at(&mut touch, 1, cb_ctrl[0] - 10.0, cb_ctrl[1] + cb_ctrl[3] * 0.5, 0.1);
    assert_eq!(touch.state.cb_hits, 1, "tap 10 pt outside checkbox visual must toggle");

    let r0 = find_el(&touch, "item0").rect;
    let r0_ctrl = under_el(&touch, "item0", "control").rect;
    assert!(r0[2] >= TOUCH_TARGET_MIN - 0.5 && r0[3] >= TOUCH_TARGET_MIN - 0.5);
    assert!(close(r0_ctrl[2], desk_radio_ctrl[2]) && close(r0_ctrl[3], desk_radio_ctrl[3]));
    tap_at(&mut touch, 2, r0_ctrl[0] + r0_ctrl[2] * 0.5, r0_ctrl[1] - 10.0, 0.2);
    assert_eq!(touch.state.radio_hits, 1, "tap 10 pt above radio visual must select");

    let r1 = find_el(&touch, "item1").rect;
    let r1_lbl = under_el(&touch, "item1", "label").rect;
    let r1_desc = under_el(&touch, "item1", "description").rect;
    assert!(r1[3] >= TOUCH_TARGET_MIN - 0.5);
    let top_pad = r1_lbl[1] - r1[1];
    let bot_pad = (r1[1] + r1[3]) - (r1_desc[1] + r1_desc[3]);
    assert!((top_pad - bot_pad).abs() < 1.0, "radio with description has symmetric py ({top_pad} vs {bot_pad})");

    for (key, desk_ctrl, tap_id, expected_count) in [
        ("sw-compact", desk_sw_c, 3_u64, 1_usize),
        ("sw-web", desk_sw_w, 4_u64, 1_usize),
        ("sw-std", desk_sw_s, 5_u64, 1_usize),
    ] {
        let outer = find_el(&touch, key).rect;
        let ctrl = under_el(&touch, key, "control").rect;
        assert!(outer[2] >= TOUCH_TARGET_MIN - 0.5 && outer[3] >= TOUCH_TARGET_MIN - 0.5, "{key} outer {outer:?}");
        assert!(close(ctrl[2], desk_ctrl[2]) && close(ctrl[3], desk_ctrl[3]), "{key} visual changed");
        tap_at(&mut touch, tap_id, ctrl[0] + ctrl[2] * 0.5, ctrl[1] - 10.0, 0.3 + tap_id as f64 * 0.05);
        let hits = match key {
            "sw-compact" => touch.state.sw_compact_hits,
            "sw-web" => touch.state.sw_web_hits,
            _ => touch.state.sw_std_hits,
        };
        assert_eq!(hits, expected_count, "tap 10 pt above {key} visual must toggle");
    }
}

#[test]
fn dialog_and_toast_touch_close_halos_preserve_chrome_and_avoid_header_overlap() {
    struct DlgApp {
        touch: bool,
        with_actions: bool,
        rtl: bool,
        action_hits: usize,
        close_hits: usize,
    }

    fn dlg_view(s: &DlgApp, _: &mut Cx<DlgApp>) -> El {
        let k = Kit::neutral(true).with_touch_controls(s.touch);
        let mut layer = Vec::new();
        let mut dlg = Dialog::new("dlg", "Settings")
            .description("Manage workspace options.")
            .open(true)
            .width(360.0)
            .fit()
            .on_close(|s: &mut DlgApp| s.close_hits += 1)
            .child(el().w_full().h(40.0));
        if s.with_actions {
            let act = IconButton::new(k.glyph.search)
                .variant(IconButtonVariant::Ghost)
                .label("Search")
                .on_press(|s: &mut DlgApp| s.action_hits += 1)
                .build(&k)
                .key("hdr-act");
            dlg = dlg.header_action(act);
        }
        dlg.build(&k, &mut layer);
        let r = root(col().w_full().h_full(), layer);
        if s.rtl { r.dir(Direction::Rtl) } else { r }
    }

    let mount_dlg = |touch: bool, with_actions: bool, rtl: bool| {
        let mut rt = Runtime::new(
            DlgApp { touch, with_actions, rtl, action_hits: 0, close_hits: 0 },
            dlg_view,
            (600.0, 400.0),
            Env::new(true, 1.0),
        );
        settle(&mut rt);
        rt
    };

    // Plain dialog: desktop 20x20 without wrapper; touch 44x44 halo centering 20x20 at same place.
    let d_desk = mount_dlg(false, false, false);
    assert!(!has_el(&d_desk, "close-visual"));
    let desk_close = find_el(&d_desk, "close").rect;
    assert!(close(desk_close[2], 20.0) && close(desk_close[3], 20.0));

    let mut d_touch = mount_dlg(true, false, false);
    let close_el = find_el(&d_touch, "close");
    let vis_el = find_el(&d_touch, "close-visual");
    assert_eq!(close_el.role, "button");
    assert!(close(close_el.rect[2], TOUCH_TARGET_MIN) && close(close_el.rect[3], TOUCH_TARGET_MIN));
    assert!(close(vis_el.rect[2], 20.0) && close(vis_el.rect[3], 20.0));
    assert!(close(vis_el.rect[0], desk_close[0]) && close(vis_el.rect[1], desk_close[1]));
    tap_at(&mut d_touch, 1, vis_el.rect[0] - 10.0, vis_el.rect[1] + 10.0, 0.1);
    assert_eq!(d_touch.state.close_hits, 1, "tap 10 pt left of dialog close visual must close");

    // Header actions + close in LTR and RTL: 44x44 boxes never overlap and fire independently.
    for rtl in [false, true] {
        let mut rt = mount_dlg(true, true, rtl);
        let act = find_el(&rt, "hdr-act").rect;
        let cls = find_el(&rt, "close").rect;
        assert!(close(act[2], TOUCH_TARGET_MIN) && close(act[3], TOUCH_TARGET_MIN));
        assert!(close(cls[2], TOUCH_TARGET_MIN) && close(cls[3], TOUCH_TARGET_MIN));
        if rtl {
            assert!(cls[0] + cls[2] <= act[0] + 0.5, "RTL overlap: close={cls:?} action={act:?}");
        } else {
            assert!(act[0] + act[2] <= cls[0] + 0.5, "LTR overlap: action={act:?} close={cls:?}");
        }
        tap_at(&mut rt, 2, act[0] + act[2] * 0.5, act[1] + act[3] * 0.5, 0.2);
        assert_eq!((rt.state.action_hits, rt.state.close_hits), (1, 0));
        tap_at(&mut rt, 3, cls[0] + cls[2] * 0.5, cls[1] + cls[3] * 0.5, 0.3);
        assert_eq!((rt.state.action_hits, rt.state.close_hits), (1, 1));
    }

    // Custom Dialog icon_button / close_button_size metrics (< 44 pt) keep custom visual size
    // centered inside a 44x44 outer touch hit target without visually bloating to 44 pt.
    struct CustomDlgApp {
        touch: bool,
        close_hits: usize,
    }
    fn custom_dlg_view(s: &CustomDlgApp, _: &mut Cx<CustomDlgApp>) -> El {
        let mut k = Kit::neutral(true).with_touch_controls(s.touch);
        let ib = |size| IconButtonMetrics { size, radius: 6.0, icon: 16.0 };
        k.metrics.icon_button = Some(BySize {
            mini: ib(20.0),
            small: ib(24.0),
            regular: ib(28.0),
            large: ib(32.0),
            extra_large: ib(36.0),
        });
        k.metrics.dialog = Some(DialogMetrics {
            close_button_size: Some(ControlSize::Regular),
            ..DialogMetrics::kit(&k)
        });
        let mut layer = Vec::new();
        Dialog::new("cdlg", "Custom Close")
            .open(true)
            .width(340.0)
            .fit()
            .on_close(|s: &mut CustomDlgApp| s.close_hits += 1)
            .child(el().w_full().h(40.0))
            .build(&k, &mut layer);
        root(col().w_full().h_full(), layer)
    }
    let mut cd_desk = Runtime::new(
        CustomDlgApp { touch: false, close_hits: 0 },
        custom_dlg_view,
        (600.0, 400.0),
        Env::new(true, 1.0),
    );
    settle(&mut cd_desk);
    let cd_desk_close = find_el(&cd_desk, "close").rect;
    assert!(close(cd_desk_close[2], 28.0) && close(cd_desk_close[3], 28.0));

    let mut cd_touch = Runtime::new(
        CustomDlgApp { touch: true, close_hits: 0 },
        custom_dlg_view,
        (600.0, 400.0),
        Env::new(true, 1.0),
    );
    settle(&mut cd_touch);
    let cd_outer = find_el(&cd_touch, "close");
    let cd_vis = find_el(&cd_touch, "close-visual");
    assert_eq!(cd_outer.role, "button");
    assert!(close(cd_outer.rect[2], TOUCH_TARGET_MIN) && close(cd_outer.rect[3], TOUCH_TARGET_MIN));
    assert!(close(cd_vis.rect[2], 28.0) && close(cd_vis.rect[3], 28.0));
    assert!(close(cd_vis.rect[0], cd_desk_close[0]) && close(cd_vis.rect[1], cd_desk_close[1]));
    tap_at(&mut cd_touch, 7, cd_vis.rect[0] - 6.0, cd_vis.rect[1] + 14.0, 0.35);
    assert_eq!(cd_touch.state.close_hits, 1, "tap 6 pt outside custom 28 pt close visual must close");

    // Toast: 44x44 close halo centering 20x20 visual, keeping card & progress-bar height invariant.
    struct ToastApp {
        touch: bool,
        closed: usize,
    }
    fn toast_view(s: &ToastApp, _: &mut Cx<ToastApp>) -> El {
        let k = Kit::neutral(true).with_touch_controls(s.touch);
        let t = Toast::new("job", "Saved")
            .width(300.0)
            .progress(0.5)
            .progress_height(3.0)
            .on_close(|s: &mut ToastApp| s.closed += 1)
            .build(&k);
        root(col(), [ToastRegion::new().toast(t).build(&k)])
    }
    let mount_toast = |touch: bool| {
        let mut rt = Runtime::new(
            ToastApp { touch, closed: 0 },
            toast_view,
            (600.0, 400.0),
            Env::new(true, 1.0),
        );
        settle(&mut rt);
        rt
    };

    let t_desk = mount_toast(false);
    assert!(!has_el(&t_desk, "close-visual"));
    let desk_card = find_el(&t_desk, "job").target;
    let desk_prog = find_el(&t_desk, "progress").target;

    let mut t_touch = mount_toast(true);
    let touch_card = find_el(&t_touch, "job").target;
    let touch_prog = find_el(&t_touch, "progress").target;
    let t_close = find_el(&t_touch, "close");
    let t_vis = find_el(&t_touch, "close-visual");
    assert_eq!(t_close.role, "button");
    assert!(close(t_close.rect[2], TOUCH_TARGET_MIN) && close(t_close.rect[3], TOUCH_TARGET_MIN));
    assert!(close(t_vis.rect[2], 20.0) && close(t_vis.rect[3], 20.0));
    assert!(close(touch_card[3], desk_card[3]), "toast height must stay invariant");
    assert!(close(touch_prog[3], desk_prog[3]), "toast progress height must stay invariant");
    tap_at(&mut t_touch, 4, t_vis.rect[0] - 10.0, t_vis.rect[1] + 10.0, 0.4);
    assert_eq!(t_touch.state.closed, 1, "tap 10 pt left of toast close visual must dismiss");
}