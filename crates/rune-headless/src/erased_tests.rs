//! Deterministic tests for `#3991`: type-erased `*_handler` / `*_lens` setters across every
//! `rune-headless` widget family, non-generic helpers mounted under two unrelated `Runtime<S>`
//! state types, and all four silent `bind_key`/disabled/overwrite/loss traps.

use std::cell::Cell;
use std::rc::Rc;

use rune::{
    BoolHandler, Cx, EditLens, El, Env, Key, KeyEvent, KeyHandler, Mods, Orientation,
    PhysicalInput, PhysicalKeyCode, Runtime, Shortcut, ShortcutError, StateAccess, TextEdit,
    TextStyle, Tx, TxHandler, col, el, row, text,
};

use crate::{
    Acts, AlertDialog, Button, Checkbox, ColorPicker, ComboboxOption, ComboboxState, DateField,
    DateFieldState, DatePicker, DatePickerState, DateTimeField, DateTimeFieldState, DateTimeValue,
    DateValue, Dialog, Disclosure, Dismiss, EditActs, ErasedCombobox, ErasedShortcutRecorder,
    HoverCard, Hsv, ItemHandler, Lens, Listbox, ListboxItem, Menu, MenuItem, Notify, NumberField,
    NumberFieldLens, NumberFieldScrubHandler, NumberFieldState, NumberFieldValueHandler,
    OptionalLens, Popover, RadioGroup, RadioItem, RangeSliderChangeHandler, Segmented,
    SegmentedItem, Select, SelectOption, ShortcutChangeHandler, ShortcutRecorderState,
    SliderChangeHandler, StrHandler, Switch, TabActivation, TabItem, Tabs, TextField, TimeField,
    TimeFieldState, TimeValue, Toast, ToastRegion, Toggle, Tooltip, ZoomPan, ZoomPanGeom,
    dismissal_handler, escape_dismiss_handler, modal_dismiss_handler, outside_dismiss_handler,
    root, scrim_handler, zoom_pan,
};

fn settle<S: 'static>(rt: &mut Runtime<S>) {
    rt.frame(0.0);
    rt.settle_all();
    rt.frame(1.0 / 60.0);
}

fn press_key<S: 'static>(rt: &mut Runtime<S>, key: Key) {
    rt.key(KeyEvent { key, mods: Mods::default() });
    rt.frame(1.0 / 60.0);
}

fn click_key<S: 'static>(rt: &mut Runtime<S>, key: &str) {
    let rect = rt
        .elements()
        .into_iter()
        .find(|e| e.key.as_deref() == Some(key))
        .unwrap_or_else(|| panic!("missing element key {key}"))
        .rect;
    let cx = rect[0] + rect[2] * 0.5;
    let cy = rect[1] + rect[3] * 0.5;
    rt.pointer_move(cx, cy);
    rt.pointer_down(cx, cy);
    rt.pointer_up(cx, cy);
    rt.frame(1.0 / 60.0);
}

fn focused_key<S: 'static>(rt: &Runtime<S>) -> Option<String> {
    rt.elements().into_iter().find(|e| e.focused).and_then(|e| e.key)
}

fn pin_l<T, F: for<'a> Fn(StateAccess<'a>) -> &'a mut T + 'static>(f: F) -> Lens<T> {
    Rc::new(f)
}

fn pin_ol<T, F: for<'a> Fn(StateAccess<'a>) -> Option<&'a mut T> + 'static>(
    f: F,
) -> OptionalLens<T> {
    Rc::new(f)
}

#[derive(Default)]
struct AppA {
    hits: Vec<String>,
    edit: TextEdit,
    combo: ComboboxState,
    shortcut: ShortcutRecorderState,
    zoom: ZoomPan,
    nf: NumberFieldState,
    date: DateFieldState,
    time: TimeFieldState,
    dt: DateTimeFieldState,
    picker: DatePickerState,
}

#[derive(Default)]
struct AppB {
    hits: Vec<String>,
    edit: TextEdit,
    combo: ComboboxState,
    shortcut: ShortcutRecorderState,
    zoom: ZoomPan,
    nf: NumberFieldState,
    date: DateFieldState,
    time: TimeFieldState,
    dt: DateTimeFieldState,
    picker: DatePickerState,
}

struct SuiteHooks {
    log: Rc<dyn Fn(StateAccess<'_>, String)>,
    edit_lens: EditLens,
    combo_lens: Lens<ComboboxState>,
    shortcut_lens: Lens<ShortcutRecorderState>,
    zoom_lens: Lens<ZoomPan>,
    nf_lens: NumberFieldLens,
    date_lens: Lens<DateFieldState>,
    time_lens: Lens<TimeFieldState>,
    dt_lens: Lens<DateTimeFieldState>,
    picker_lens: Lens<DatePickerState>,
}

struct SuiteRefs<'a> {
    edit: &'a TextEdit,
    combo: &'a ComboboxState,
    shortcut: &'a ShortcutRecorderState,
    nf: &'a NumberFieldState,
    date: &'a DateFieldState,
    time: &'a TimeFieldState,
    dt: &'a DateTimeFieldState,
    picker: &'a DatePickerState,
}

fn build_non_generic_suite(r: &SuiteRefs<'_>, h: &SuiteHooks) -> El {
    let (edit, combo, shortcut, nf, date, time, dt, picker) =
        (r.edit, r.combo, r.shortcut, r.nf, r.date, r.time, r.dt, r.picker);
    // Compile-time check that all root re-exported handler aliases are accessible.
    let _slider_cb: Option<SliderChangeHandler> = None;
    let _range_cb: Option<RangeSliderChangeHandler> = None;
    let _nf_val: NumberFieldValueHandler = NumberFieldValueHandler::from_erased(|_, _, _| {});
    let _nf_scrub: NumberFieldScrubHandler = NumberFieldScrubHandler::from_erased(|_, _, _, _| {});

    let log_tx = |tag: &'static str| {
        let log = Rc::clone(&h.log);
        TxHandler::from_erased(move |s, _tx| log(s, tag.to_owned()))
    };
    let log_bool = |tag: &'static str| {
        let log = Rc::clone(&h.log);
        BoolHandler::from_erased(move |s, v, _tx| log(s, format!("{tag}:{v}")))
    };
    let log_str = |tag: &'static str| -> StrHandler {
        let log = Rc::clone(&h.log);
        Rc::new(move |s, v, _tx| log(s, format!("{tag}:{v}")))
    };
    let log_item = |tag: &'static str| -> ItemHandler {
        let log = Rc::clone(&h.log);
        Rc::new(move |s, i, id, _tx| log(s, format!("{tag}:{i}:{id}")))
    };

    let mut acts = Acts::new();
    acts.press_handler(log_tx("acts"));

    let mut overlays = Vec::new();
    let _scrim = scrim_handler("s-scrim", log_tx("scrim"));
    let _outside = outside_dismiss_handler("o-scrim", log_tx("outside"));
    let _esc = escape_dismiss_handler(el().size(10.0, 10.0), log_tx("esc"));
    let (_d_scrim, _d_modal) = dismissal_handler("d-scrim".into(), log_tx("dismissal"));
    let _m_dismiss = modal_dismiss_handler("m-scrim", log_tx("mdismiss"));
    let _d_nm = Dismiss::non_modal_handler("nm-scrim", log_tx("nm"));
    let _d_oo = Dismiss::outside_only_handler("oo-scrim", log_tx("oo"));
    let _d_eo = Dismiss::escape_only_handler(log_tx("eo"));

    Dialog::new("dlg")
        .open(false)
        .on_close_handler(log_tx("dlg-close"))
        .build(&mut overlays);
    AlertDialog::new("adlg")
        .open(false)
        .on_close_handler(log_tx("adlg-close"))
        .build(&mut overlays);
    let pop_trigger = Popover::new("pop")
        .open(false)
        .trigger(el().key("pop-t").size(20.0, 20.0))
        .on_close_handler(log_tx("pop-close"))
        .build(&mut overlays);
    let tip_trigger = Tooltip::new("tip")
        .open(false)
        .trigger(el().key("tip-t").size(20.0, 20.0))
        .on_trigger_hover_handler(log_bool("tip-th"))
        .on_trigger_focus_handler(log_bool("tip-tf"))
        .on_content_hover_handler(log_bool("tip-ch"))
        .on_escape_handler(log_tx("tip-esc"))
        .build(&mut overlays);
    let hc_trigger = HoverCard::new("hc")
        .open(false)
        .trigger(el().key("hc-t").size(20.0, 20.0))
        .on_hover_handler(log_bool("hc-h"))
        .on_trigger_hover_handler(log_bool("hc-th"))
        .on_escape_handler(log_tx("hc-esc"))
        .build(&mut overlays);
    let toast_el = Toast::new("toast-1")
        .on_hover_change_handler(log_bool("toast-h"))
        .on_focus_within_change_handler(log_bool("toast-f"))
        .on_escape_handler(log_tx("toast-esc"))
        .build();
    let toast_region = ToastRegion::new()
        .on_hover_change_handler(log_bool("tr-h"))
        .on_focus_within_change_handler(log_bool("tr-f"))
        .toast(toast_el)
        .build();

    let mut edits = EditActs::new();
    edits.edit_lens(h.edit_lens.clone());
    edits.change_handler(log_tx("ea-chg"));
    edits.submit_handler(log_tx("ea-sub"));
    edits.key_handler(KeyHandler::from_erased(|_, _, _| false));
    edits.blur_handler(log_tx("ea-blur"));
    edits.focus_change_handler(log_bool("ea-foc"));
    edits.selection_handler(log_tx("ea-sel"));

    let tf_el = TextField::input(edit, TextStyle::new(12.0, 400.0))
        .key("tf")
        .with_edits(edits)
        .on_edit_lens(h.edit_lens.clone())
        .on_change_handler(log_tx("tf-chg"))
        .on_submit_handler(log_tx("tf-sub"))
        .on_key_handler(KeyHandler::from_erased(|_, _, _| false))
        .on_blur_handler(log_tx("tf-blur"))
        .on_focus_change_handler(log_bool("tf-foc"))
        .on_selection_handler(log_tx("tf-sel"))
        .build();

    let hsv_cb = |tag: &'static str| -> Notify<Hsv> {
        let log = Rc::clone(&h.log);
        Rc::new(move |s, v, _tx| log(s, format!("{tag}:{}", v.hex())))
    };
    let alpha_cb = |tag: &'static str| -> Notify<f32> {
        let log = Rc::clone(&h.log);
        Rc::new(move |s, v, _tx| log(s, format!("{tag}:{v:.2}")))
    };
    let cp = ColorPicker::new(Hsv { h: 0.0, s: 1.0, v: 1.0 })
        .on_change_handler(hsv_cb("cp-chg"))
        .on_commit_handler(hsv_cb("cp-com"))
        .on_cancel_handler(hsv_cb("cp-can"))
        .on_alpha_change_handler(alpha_cb("cp-achg"))
        .on_alpha_commit_handler(alpha_cb("cp-acom"))
        .on_alpha_cancel_handler(alpha_cb("cp-acan"));
    let swatch = cp.wire_swatch(el().key("swatch").size(20.0, 20.0), Hsv { h: 120.0, s: 1.0, v: 1.0 }, 0, 1);

    let sc_change: ShortcutChangeHandler = {
        let log = Rc::clone(&h.log);
        Rc::new(move |s, sc, _tx| -> Result<(), ShortcutError> {
            log(s, format!("sc:{}", sc.map(Shortcut::to_string).unwrap_or_default()));
            Ok(())
        })
    };
    let rec = ErasedShortcutRecorder::new(
        "rec",
        shortcut,
        el().size(40.0, 20.0),
        Rc::clone(&h.shortcut_lens),
    )
    .on_change_handler(sc_change)
    .build();

    let combo_opts = [
        ComboboxOption::new("alpha", "Alpha"),
        ComboboxOption::new("beta", "Beta"),
    ];
    let combo_el = ErasedCombobox::new("cb", combo, &combo_opts, Rc::clone(&h.combo_lens))
        .trigger(el().key("cb-btn").size(40.0, 20.0))
        .on_choose_handler(log_str("cb-choose"))
        .on_search_change_handler(log_str("cb-search"))
        .build(&mut overlays);

    let canvas = zoom_pan::bind_canvas_lens(
        el().key("canvas").focusable(true).size(40.0, 40.0),
        Rc::clone(&h.zoom_lens),
        "canvas".to_owned(),
    );

    let nf_el = NumberField::new(nf)
        .on_edit_lens(h.nf_lens.clone())
        .on_change_handler(_nf_val)
        .on_scrub_handler(_nf_scrub)
        .build();

    let df_el = DateField::new(date)
        .key("df")
        .on_edit_lens(Rc::clone(&h.date_lens))
        .on_change_handler(Rc::new(|_, _, _| {}))
        .on_commit_handler(Rc::new(|_, _, _| {}))
        .on_focus_change_handler(log_bool("df-f"))
        .on_key_handler(KeyHandler::from_erased(|_, _, _| false))
        .build(&mut overlays);
    let time_el = TimeField::new(time)
        .key("tm")
        .on_edit_lens(Rc::clone(&h.time_lens))
        .on_change_handler(Rc::new(|_, _, _| {}))
        .on_commit_handler(Rc::new(|_, _, _| {}))
        .on_focus_change_handler(log_bool("tm-f"))
        .on_key_handler(KeyHandler::from_erased(|_, _, _| false))
        .build();
    let dt_el = DateTimeField::new(dt)
        .key("dt")
        .on_edit_lens(Rc::clone(&h.dt_lens))
        .on_change_handler(Rc::new(|_, _, _| {}))
        .on_commit_handler(Rc::new(|_, _, _| {}))
        .on_focus_change_handler(log_bool("dt-f"))
        .on_key_handler(KeyHandler::from_erased(|_, _, _| false))
        .on_date_picker_toggle_handler(log_tx("dt-tog"))
        .build();
    let dp_el = DatePicker::new(picker)
        .key("dp")
        .on_edit_lens(Rc::clone(&h.picker_lens))
        .on_select_handler(Rc::new(|_, _, _| {}))
        .on_escape_handler(log_tx("dp-esc"))
        .build();

    let sel_el = Select::new("sel")
        .option(SelectOption::new("a", "A"))
        .on_toggle_handler(log_tx("sel-tog"))
        .on_close_handler(log_tx("sel-cls"))
        .on_choose_handler(log_str("sel-ch"))
        .build(&mut overlays);

    let menu_el = Menu::new("mn")
        .item(MenuItem::new("x", "X"))
        .on_active_handler(Rc::new(|_, _, _| {}))
        .on_active_id_handler(log_str("mn-aid"))
        .on_choose_handler(log_item("mn-ch"))
        .on_escape_handler(log_tx("mn-esc"))
        .on_close_handler(log_tx("mn-cls"))
        .build_anchored(&mut overlays);

    let base = col()
        .child(Button::new(el().key("btn").size(30.0, 20.0)).on_press(log_tx("btn")).build())
        .child(Button::new(el().key("btn-acts").size(30.0, 20.0)).with_acts(acts).build())
        .child(Toggle::new(false, el().key("tog").size(30.0, 20.0)).on_toggle_handler(log_tx("tog")).build())
        .child(Switch::new(false, el().key("sw").size(30.0, 20.0)).on_toggle_handler(log_tx("sw")).build())
        .child(Checkbox::new(false, el().key("chk").size(30.0, 20.0)).on_toggle_handler(log_tx("chk")).build())
        .child(Disclosure::new("disc", false).trigger(el().size(30.0, 20.0)).on_toggle_handler(log_tx("disc")).build())
        .child(swatch)
        .child(rec)
        .child(combo_el)
        .child(canvas)
        .child(tf_el)
        .child(nf_el)
        .child(df_el)
        .child(time_el)
        .child(dt_el)
        .child(dp_el)
        .child(sel_el)
        .child(menu_el)
        .child(pop_trigger)
        .child(tip_trigger)
        .child(hc_trigger)
        .child(toast_region);

    root(base, overlays)
}

#[test]
fn non_generic_suite_runs_under_two_unrelated_state_types() {
    fn view_a(s: &AppA, _: &mut Cx<AppA>) -> El {
        let h = SuiteHooks {
            log: Rc::new(|sa, msg| sa.downcast::<AppA>().hits.push(msg)),
            edit_lens: EditLens::from_erased(|sa| &mut sa.downcast::<AppA>().edit),
            combo_lens: pin_l(|sa| &mut sa.downcast::<AppA>().combo),
            shortcut_lens: pin_l(|sa| &mut sa.downcast::<AppA>().shortcut),
            zoom_lens: pin_l(|sa| &mut sa.downcast::<AppA>().zoom),
            nf_lens: NumberFieldLens::from_erased(|sa| &mut sa.downcast::<AppA>().nf),
            date_lens: pin_l(|sa| &mut sa.downcast::<AppA>().date),
            time_lens: pin_l(|sa| &mut sa.downcast::<AppA>().time),
            dt_lens: pin_l(|sa| &mut sa.downcast::<AppA>().dt),
            picker_lens: pin_l(|sa| &mut sa.downcast::<AppA>().picker),
        };
        build_non_generic_suite(
            &SuiteRefs {
                edit: &s.edit,
                combo: &s.combo,
                shortcut: &s.shortcut,
                nf: &s.nf,
                date: &s.date,
                time: &s.time,
                dt: &s.dt,
                picker: &s.picker,
            },
            &h,
        )
    }

    fn view_b(s: &AppB, _: &mut Cx<AppB>) -> El {
        let h = SuiteHooks {
            log: Rc::new(|sa, msg| sa.downcast::<AppB>().hits.push(msg)),
            edit_lens: EditLens::from_erased(|sa| &mut sa.downcast::<AppB>().edit),
            combo_lens: pin_l(|sa| &mut sa.downcast::<AppB>().combo),
            shortcut_lens: pin_l(|sa| &mut sa.downcast::<AppB>().shortcut),
            zoom_lens: pin_l(|sa| &mut sa.downcast::<AppB>().zoom),
            nf_lens: NumberFieldLens::from_erased(|sa| &mut sa.downcast::<AppB>().nf),
            date_lens: pin_l(|sa| &mut sa.downcast::<AppB>().date),
            time_lens: pin_l(|sa| &mut sa.downcast::<AppB>().time),
            dt_lens: pin_l(|sa| &mut sa.downcast::<AppB>().dt),
            picker_lens: pin_l(|sa| &mut sa.downcast::<AppB>().picker),
        };
        build_non_generic_suite(
            &SuiteRefs {
                edit: &s.edit,
                combo: &s.combo,
                shortcut: &s.shortcut,
                nf: &s.nf,
                date: &s.date,
                time: &s.time,
                dt: &s.dt,
                picker: &s.picker,
            },
            &h,
        )
    }

    let mut rta = Runtime::new(AppA::default(), view_a, (600.0, 900.0), Env::new(true, 1.0));
    let mut rtb = Runtime::new(AppB::default(), view_b, (600.0, 900.0), Env::new(true, 1.0));
    settle(&mut rta);
    settle(&mut rtb);

    click_key(&mut rta, "btn");
    click_key(&mut rta, "btn-acts");
    click_key(&mut rta, "swatch");
    click_key(&mut rtb, "btn");
    click_key(&mut rtb, "tog");
    click_key(&mut rtb, "sw");
    click_key(&mut rtb, "chk");
    click_key(&mut rtb, "disc-trigger");

    assert!(rta.state.hits.contains(&"btn".to_owned()));
    assert!(rta.state.hits.contains(&"acts".to_owned()));
    assert!(rta.state.hits.iter().any(|m| m.starts_with("cp-com:")));
    assert_eq!(rtb.state.hits, vec!["btn", "tog", "sw", "chk", "disc"]);

    // Verify ErasedCombobox toggles open & chooses under AppA.
    click_key(&mut rta, "cb-btn");
    assert!(rta.state.combo.is_open());
    click_key(&mut rta, "cb-option-beta");
    assert!(!rta.state.combo.is_open());
    assert!(rta.state.hits.contains(&"cb-choose:beta".to_owned()));

    // Verify ErasedShortcutRecorder records & validates under AppB.
    click_key(&mut rtb, "rec");
    assert!(rtb.state.shortcut.is_recording());
    let chord_mods = Mods { ctrl: true, ..Mods::default() };
    rtb.physical_input(PhysicalInput::Key {
        key: PhysicalKeyCode::KeyK,
        mods: chord_mods,
        pressed: true,
        repeat: false,
        text: None,
        consumed_mods: Mods::default(),
    });
    rtb.frame(1.0 / 60.0);
    assert_eq!(rtb.state.shortcut.shortcut().unwrap().to_string(), "ctrl+k");
    assert!(rtb.state.hits.contains(&"sc:ctrl+k".to_owned()));

    // Verify zoom_pan::bind_canvas_lens zooms via wheel under AppA and key under AppB.
    rta.state.zoom = ZoomPan::new_unbounded();
    rta.state.zoom.measure(ZoomPanGeom::unbounded([400.0, 400.0]));
    rtb.state.zoom = ZoomPan::new_unbounded();
    rtb.state.zoom.measure(ZoomPanGeom::unbounded([400.0, 400.0]));
    rtb.update(|_, tx| tx.focus("canvas", true));
    settle(&mut rtb);
    press_key(&mut rtb, Key::Text("+".into()));
    assert!(rtb.state.zoom.scale() > 1.0);
    rta.update(|_, tx| tx.focus("canvas", true));
    settle(&mut rta);
    press_key(&mut rta, Key::Text("+".into()));
    assert!(rta.state.zoom.scale() > 1.0);
}

#[test]
fn trap1_roving_focus_activation_and_closed_select_with_only_erased_handlers() {
    #[derive(Default)]
    struct App {
        radio: usize,
        seg_radio: usize,
        seg_tabs: usize,
        seg_toggle: Vec<usize>,
        tab_auto: usize,
        tab_manual: usize,
        lb_active: Vec<(usize, String)>,
        lb_chosen: Vec<String>,
        lb_escaped: usize,
        menu_escaped: usize,
        menu_closed: usize,
        menu_open: bool,
        sel_current: Option<String>,
        sel_toggles: usize,
        sel_closed: usize,
    }

    fn view(s: &App, _: &mut Cx<App>) -> El {
        let mut layer = Vec::new();
        let radio = RadioGroup::new("rg")
            .selected(s.radio)
            .item(RadioItem::new("r0", "Zero").visual(el().size(40.0, 20.0)))
            .item(RadioItem::new("r1", "One").disabled(true).visual(el().size(40.0, 20.0)))
            .item(RadioItem::new("r2", "Two").visual(el().size(40.0, 20.0)))
            .on_select_handler(Rc::new(|sa, i, _, _| sa.downcast::<App>().radio = i))
            .build();

        let seg_r = Segmented::new("sr")
            .selected(s.seg_radio)
            .item(SegmentedItem::new("a", "A").visual(el().size(30.0, 20.0)))
            .item(SegmentedItem::new("b", "B").disabled(true).visual(el().size(30.0, 20.0)))
            .item(SegmentedItem::new("c", "C").visual(el().size(30.0, 20.0)))
            .on_select_handler(Rc::new(|sa, i, _, _| sa.downcast::<App>().seg_radio = i))
            .build();

        let seg_t = Segmented::new("st")
            .as_tabs()
            .selected(s.seg_tabs)
            .item(SegmentedItem::new("a", "A").visual(el().size(30.0, 20.0)))
            .item(SegmentedItem::new("b", "B").disabled(true).visual(el().size(30.0, 20.0)))
            .item(SegmentedItem::new("c", "C").visual(el().size(30.0, 20.0)))
            .on_select_handler(Rc::new(|sa, i, _, _| sa.downcast::<App>().seg_tabs = i))
            .build();

        let seg_g = Segmented::new("sg")
            .as_toggle()
            .item(SegmentedItem::new("a", "A").visual(el().size(30.0, 20.0)))
            .item(SegmentedItem::new("b", "B").disabled(true).visual(el().size(30.0, 20.0)))
            .item(SegmentedItem::new("c", "C").visual(el().size(30.0, 20.0)))
            .on_select_handler(Rc::new(|sa, i, _, _| sa.downcast::<App>().seg_toggle.push(i)))
            .build();

        let tabs_auto = Tabs::new("ta")
            .selected(s.tab_auto)
            .tab(TabItem::new("t0", "T0").trigger(el().size(30.0, 20.0)))
            .tab(TabItem::new("t1", "T1").disabled(true).trigger(el().size(30.0, 20.0)))
            .tab(TabItem::new("t2", "T2").trigger(el().size(30.0, 20.0)))
            .on_select_handler(Rc::new(|sa, i, _, _| sa.downcast::<App>().tab_auto = i))
            .build_tablist();

        let tabs_man = Tabs::new("tm")
            .activation(TabActivation::Manual)
            .orientation(Orientation::Vertical)
            .selected(s.tab_manual)
            .tab(TabItem::new("m0", "M0").trigger(el().size(30.0, 20.0)))
            .tab(TabItem::new("m1", "M1").trigger(el().size(30.0, 20.0)))
            .on_select_handler(Rc::new(|sa, i, _, _| sa.downcast::<App>().tab_manual = i))
            .build_tablist();

        let lb = Listbox::new("lb")
            .item(ListboxItem::new("apple", "Apple").visual(el().size(50.0, 20.0)))
            .item(ListboxItem::new("banana", "Banana").disabled(true).visual(el().size(50.0, 20.0)))
            .item(ListboxItem::new("cherry", "Cherry").visual(el().size(50.0, 20.0)))
            .on_active_handler(Rc::new(|sa, i, _| sa.downcast::<App>().lb_active.push((i, String::new()))))
            .on_active_id_handler(Rc::new(|sa, id, _| {
                if let Some(last) = sa.downcast::<App>().lb_active.last_mut() {
                    last.1 = id.to_owned();
                }
            }))
            .on_choose_handler(Rc::new(|sa, _, id, _| sa.downcast::<App>().lb_chosen.push(id.to_owned())))
            .on_escape_handler(TxHandler::from_erased(|sa, _| sa.downcast::<App>().lb_escaped += 1))
            .build();

        // Bare Listbox with ZERO callbacks still roves and skips disabled items.
        let lb_bare = Listbox::new("lbb")
            .wrap(false)
            .item(ListboxItem::new("one", "One").visual(el().size(40.0, 20.0)))
            .item(ListboxItem::new("two", "Two").disabled(true).visual(el().size(40.0, 20.0)))
            .item(ListboxItem::new("three", "Three").visual(el().size(40.0, 20.0)))
            .build();

        let menu_inline = Menu::new("mi")
            .item(MenuItem::new("save", "Save").visual(el().size(40.0, 20.0)))
            .on_escape_handler(TxHandler::from_erased(|sa, _| sa.downcast::<App>().menu_escaped += 1))
            .build();

        let menu_anc = Menu::new("ma")
            .open(s.menu_open)
            .trigger(el().key("ma-trig").size(40.0, 20.0))
            .item(MenuItem::new("open", "Open").visual(el().size(40.0, 20.0)))
            .on_close_handler(TxHandler::from_erased(|sa, _| {
                let a = sa.downcast::<App>();
                a.menu_closed += 1;
                a.menu_open = false;
            }))
            .build_anchored(&mut layer);

        let sel = Select::new("sel")
            .step_closed(true)
            .current(s.sel_current.as_deref())
            .option(SelectOption::new("s0", "S0"))
            .option(SelectOption::new("s1", "S1").disabled(true))
            .option(SelectOption::new("s2", "S2"))
            .trigger(row().size(50.0, 20.0).child(text("sel")))
            .on_toggle_handler(TxHandler::from_erased(|sa, _| sa.downcast::<App>().sel_toggles += 1))
            .on_close_handler(TxHandler::from_erased(|sa, _| sa.downcast::<App>().sel_closed += 1))
            .on_choose_handler(Rc::new(|sa, id, _| sa.downcast::<App>().sel_current = Some(id.to_owned())))
            .build(&mut layer);

        root(
            col()
                .child(radio)
                .child(seg_r)
                .child(seg_t)
                .child(seg_g)
                .child(tabs_auto)
                .child(tabs_man)
                .child(lb)
                .child(lb_bare)
                .child(menu_inline)
                .child(menu_anc)
                .child(sel),
            layer,
        )
    }

    let mut rt = Runtime::new(
        App { sel_current: Some("s0".into()), ..Default::default() },
        view,
        (400.0, 600.0),
        Env::new(true, 1.0),
    );
    settle(&mut rt);

    // RadioGroup
    rt.update(|_, tx| tx.focus("rg-item-0", true));
    settle(&mut rt);
    press_key(&mut rt, Key::Down);
    assert_eq!(rt.state.radio, 2, "RadioGroup skips disabled item");

    // Segmented Radio / Tabs / Toggle
    rt.update(|_, tx| tx.focus("sr-item-0", true));
    settle(&mut rt);
    press_key(&mut rt, Key::Right);
    assert_eq!(rt.state.seg_radio, 2);

    rt.update(|_, tx| tx.focus("st-item-0", true));
    settle(&mut rt);
    press_key(&mut rt, Key::Right);
    assert_eq!(rt.state.seg_tabs, 2);

    rt.update(|_, tx| tx.focus("sg-item-0", true));
    settle(&mut rt);
    press_key(&mut rt, Key::Right);
    assert_eq!(focused_key(&rt).as_deref(), Some("sg-item-2"));
    assert!(rt.state.seg_toggle.is_empty(), "toggle roving does not activate on arrow");
    press_key(&mut rt, Key::Text(" ".into()));
    assert_eq!(rt.state.seg_toggle, vec![2]);

    // Tabs Automatic & Manual
    rt.update(|_, tx| tx.focus("ta-tab-0", true));
    settle(&mut rt);
    press_key(&mut rt, Key::Right);
    assert_eq!(rt.state.tab_auto, 2);

    rt.update(|_, tx| tx.focus("tm-tab-0", true));
    settle(&mut rt);
    press_key(&mut rt, Key::Down);
    assert_eq!(focused_key(&rt).as_deref(), Some("tm-tab-1"));
    assert_eq!(rt.state.tab_manual, 0);
    press_key(&mut rt, Key::Enter);
    assert_eq!(rt.state.tab_manual, 1);

    // Listbox roving + disabled skipping + Enter + Escape
    rt.update(|_, tx| tx.focus("lb-item-apple", true));
    settle(&mut rt);
    press_key(&mut rt, Key::Down);
    assert_eq!(focused_key(&rt).as_deref(), Some("lb-item-cherry"));
    assert_eq!(rt.state.lb_active, vec![(2, "cherry".to_owned())]);
    press_key(&mut rt, Key::Enter);
    assert_eq!(rt.state.lb_chosen, vec!["cherry"]);
    press_key(&mut rt, Key::Escape);
    assert_eq!(rt.state.lb_escaped, 1);

    // Bare Listbox with zero callbacks still roves & respects wrap(false)
    rt.update(|_, tx| tx.focus("lbb-item-one", true));
    settle(&mut rt);
    press_key(&mut rt, Key::Down);
    assert_eq!(focused_key(&rt).as_deref(), Some("lbb-item-three"));
    press_key(&mut rt, Key::Down);
    assert_eq!(focused_key(&rt).as_deref(), Some("lbb-item-three"));

    // Menu inline Escape + anchored Escape close
    rt.update(|_, tx| tx.focus("mi-menu-item-save", true));
    settle(&mut rt);
    press_key(&mut rt, Key::Escape);
    assert_eq!(rt.state.menu_escaped, 1);

    rt.update(|s, _| s.menu_open = true);
    settle(&mut rt);
    press_key(&mut rt, Key::Escape);
    assert_eq!(rt.state.menu_closed, 1);

    // Select closed arrow stepping skips disabled option s1
    rt.update(|_, tx| tx.focus("sel-trigger", true));
    settle(&mut rt);
    press_key(&mut rt, Key::Down);
    assert_eq!(rt.state.sel_current.as_deref(), Some("s2"));
    press_key(&mut rt, Key::Up);
    assert_eq!(rt.state.sel_current.as_deref(), Some("s0"));
}

#[test]
fn trap1_date_time_erased_lenses_step_pick_and_close_tx_handler() {
    struct App {
        date: DateFieldState,
        time: TimeFieldState,
        dt: DateTimeFieldState,
        picker: DatePickerState,
        date_commits: Vec<Option<DateValue>>,
        time_commits: Vec<Option<TimeValue>>,
        dt_commits: Vec<Option<DateTimeValue>>,
        picked: Vec<DateValue>,
        escaped: usize,
    }

    let d0 = DateValue::new(2026, 6, 15).unwrap();
    let t0 = TimeValue::new(10, 30, 0).unwrap();
    let dt0 = DateTimeValue::new(d0, t0);

    // Verify DatePickerPopover::close_tx_handler works for on_edit_lens while legacy close_handler
    // stays populated for generic on_edit<S>.
    let (_e_erased, pop_erased) = DateField::new(&DateFieldState::new(Some(d0)))
        .key("chk-e")
        .on_edit_lens(pin_l(|sa| &mut sa.downcast::<App>().date))
        .build_parts();
    let pop_erased = pop_erased.unwrap();
    assert!(pop_erased.close_tx_handler().is_some());
    assert!(pop_erased.dismiss("sc", true).is_some());
    assert!(pop_erased.close_handler().is_none());

    let (_e_typed, pop_typed) = DateField::new(&DateFieldState::new(Some(d0)))
        .key("chk-t")
        .on_edit(|s: &mut App| &mut s.date)
        .build_parts();
    let pop_typed = pop_typed.unwrap();
    assert!(pop_typed.close_tx_handler().is_some());
    assert!(pop_typed.close_handler().is_some());

    fn view(s: &App, _: &mut Cx<App>) -> El {
        let mut layer = Vec::new();
        let df = DateField::new(&s.date)
            .key("df")
            .on_edit_lens(pin_l(|sa| &mut sa.downcast::<App>().date))
            .on_commit_handler(Rc::new(|sa, v, _| sa.downcast::<App>().date_commits.push(v)))
            .build(&mut layer);
        let tf = TimeField::new(&s.time)
            .key("tf")
            .on_edit_lens(pin_l(|sa| &mut sa.downcast::<App>().time))
            .on_commit_handler(Rc::new(|sa, v, _| sa.downcast::<App>().time_commits.push(v)))
            .build();
        let dtf = DateTimeField::new(&s.dt)
            .key("dtf")
            .on_edit_lens(pin_l(|sa| &mut sa.downcast::<App>().dt))
            .on_commit_handler(Rc::new(|sa, v, _| sa.downcast::<App>().dt_commits.push(v)))
            .build();
        let dp = DatePicker::new(&s.picker)
            .key("dp")
            .on_edit_opt_lens(pin_ol(|sa| Some(&mut sa.downcast::<App>().picker)))
            .on_select_handler(Rc::new(|sa, v, _| sa.downcast::<App>().picked.push(v)))
            .on_escape_handler(TxHandler::from_erased(|sa, _| sa.downcast::<App>().escaped += 1))
            .build();
        root(col().child(df).child(tf).child(dtf).child(dp), layer)
    }

    let app = App {
        date: DateFieldState::new(Some(d0)),
        time: TimeFieldState::new(Some(t0)),
        dt: DateTimeFieldState::new(Some(dt0)),
        picker: DatePickerState::new(Some(d0)),
        date_commits: Vec::new(),
        time_commits: Vec::new(),
        dt_commits: Vec::new(),
        picked: Vec::new(),
        escaped: 0,
    };
    let mut rt = Runtime::new(app, view, (500.0, 600.0), Env::new(true, 1.0));
    settle(&mut rt);

    rt.update(|_, tx| tx.focus("df-day", true));
    settle(&mut rt);
    press_key(&mut rt, Key::Up);
    assert_eq!(rt.state.date.value(), Some(DateValue::new(2026, 6, 16).unwrap()));
    assert_eq!(rt.state.date_commits.len(), 1);

    rt.update(|_, tx| tx.focus("tf-minute", true));
    settle(&mut rt);
    press_key(&mut rt, Key::Up);
    assert_eq!(rt.state.time.value(), Some(TimeValue::new(10, 31, 0).unwrap()));
    assert_eq!(rt.state.time_commits.len(), 1);

    rt.update(|_, tx| tx.focus("dtf-hour", true));
    settle(&mut rt);
    press_key(&mut rt, Key::Up);
    assert_eq!(
        rt.state.dt.value(),
        Some(DateTimeValue::new(d0, TimeValue::new(11, 30, 0).unwrap()))
    );
    assert_eq!(rt.state.dt_commits.len(), 1);

    rt.update(|_, tx| tx.focus("dp-day-2026-06-15", true));
    settle(&mut rt);
    press_key(&mut rt, Key::Right);
    press_key(&mut rt, Key::Enter);
    assert_eq!(rt.state.picked, vec![DateValue::new(2026, 6, 16).unwrap()]);
    press_key(&mut rt, Key::Escape);
    assert_eq!(rt.state.escaped, 1);
}

#[test]
fn trap2_disabled_and_aria_disabled_drop_erased_handlers_across_all_7_controls() {
    #[derive(Default)]
    struct App {
        hits: usize,
    }

    fn bump() -> TxHandler {
        TxHandler::from_erased(|sa, _| sa.downcast::<App>().hits += 1)
    }

    fn view(_s: &App, _: &mut Cx<App>) -> El {
        col()
            .child(Button::new(el().key("b-dis").size(40.0, 20.0)).disabled(true).on_press(bump()).build())
            .child(Button::new(el().key("b-aria").size(40.0, 20.0)).aria_disabled(true).on_press(bump()).build())
            .child(Toggle::new(false, el().key("t-dis").size(40.0, 20.0)).disabled(true).on_toggle_handler(bump()).build())
            .child(Switch::new(false, el().key("s-dis").size(40.0, 20.0)).disabled(true).on_toggle_handler(bump()).build())
            .child(Checkbox::new(false, el().key("c-dis").size(40.0, 20.0)).disabled(true).on_toggle_handler(bump()).build())
            .child(Disclosure::new("d-dis", false).disabled(true).trigger(el().size(40.0, 20.0)).on_toggle_handler(bump()).build())
            .child(RadioItem::new("ri", "RI").disabled(true).visual(el().key("r-dis").size(40.0, 20.0)).on_select_handler(bump()).build())
            .child(
                Segmented::new("seg-dis")
                    .item(SegmentedItem::new("si", "SI").disabled(true).visual(el().key("si-dis").size(40.0, 20.0)).on_select_handler(bump()))
                    .build(),
            )
    }

    let mut rt = Runtime::new(App::default(), view, (200.0, 300.0), Env::new(true, 1.0));
    settle(&mut rt);

    for k in ["b-dis", "b-aria", "t-dis", "s-dis", "c-dis", "d-dis-trigger", "r-dis", "si-dis"] {
        click_key(&mut rt, k);
    }
    assert_eq!(rt.state.hits, 0, "disabled / aria_disabled must drop all erased handlers");
}

#[test]
fn trap3_number_field_without_lens_mixed_listbox_states_and_press_chaining() {
    struct OtherState;

    #[derive(Default)]
    struct App {
        nf: NumberFieldState,
        nf_focus: Vec<bool>,
        nf_keys: usize,
        order: Vec<&'static str>,
        mixed_chosen: Vec<String>,
    }

    fn view(s: &App, _: &mut Cx<App>) -> El {
        let nf_no_lens = NumberField::new(&s.nf)
            .label("Amount")
            .on_focus_change_handler(BoolHandler::from_erased(|sa, f, _| sa.downcast::<App>().nf_focus.push(f)))
            .on_key_handler(KeyHandler::from_erased(|sa, ev, _| {
                if ev.key == Key::Text("x".into()) {
                    sa.downcast::<App>().nf_keys += 1;
                    true
                } else {
                    false
                }
            }))
            .build()
            .focusable(true)
            .size(80.0, 24.0);

        let tabs = Tabs::new("tc")
            .tab(
                TabItem::new("a", "Alpha").trigger(
                    el().size(50.0, 20.0).on_press(TxHandler::from_erased(|sa, _| {
                        sa.downcast::<App>().order.push("tab-item");
                    })),
                ),
            )
            .on_select_handler(Rc::new(|sa, _, _, _| sa.downcast::<App>().order.push("tab-group")))
            .build_tablist();

        let lb = Listbox::new("lbc")
            .item(
                ListboxItem::new("a", "Alpha").visual(
                    el().size(50.0, 20.0).on_press(TxHandler::from_erased(|sa, _| {
                        sa.downcast::<App>().order.push("lb-item");
                    })),
                ),
            )
            .on_choose_handler(Rc::new(|sa, _, _, _| sa.downcast::<App>().order.push("lb-group")))
            .build();

        // Segmented in Tabs mode chains item before group.
        let seg_tabs = Segmented::new("stc")
            .as_tabs()
            .item(
                SegmentedItem::new("a", "A")
                    .visual(el().size(50.0, 20.0))
                    .on_select_handler(TxHandler::from_erased(|sa, _| sa.downcast::<App>().order.push("seg-item"))),
            )
            .on_select_handler(Rc::new(|sa, _, _, _| sa.downcast::<App>().order.push("seg-group")))
            .build();

        // Listbox mixing S1=OtherState first and S2=App second must NOT drop S2's callback!
        let lb_mixed = Listbox::new("lbm")
            .item(ListboxItem::new("ok", "Ok").visual(el().size(50.0, 20.0)))
            .on_active(|_: &mut OtherState, _| {})
            .on_choose(|s: &mut App, _, id| s.mixed_chosen.push(id.to_owned()))
            .build();

        col().child(nf_no_lens).child(tabs).child(lb).child(seg_tabs).child(lb_mixed)
    }

    let mut rt = Runtime::new(App::default(), view, (300.0, 300.0), Env::new(true, 1.0));
    settle(&mut rt);

    // NumberField without lens still invokes focus_change and key handlers.
    rt.update(|_, tx| tx.focus("input", true));
    settle(&mut rt);
    press_key(&mut rt, Key::Text("x".into()));
    assert_eq!(rt.state.nf_focus, vec![true]);
    assert_eq!(rt.state.nf_keys, 1);

    // Press chaining: caller/item handler fires BEFORE group handler.
    click_key(&mut rt, "tc-tab-0");
    click_key(&mut rt, "lbc-item-a");
    click_key(&mut rt, "stc-item-0");
    assert_eq!(
        rt.state.order,
        vec!["tab-item", "tab-group", "lb-item", "lb-group", "seg-item", "seg-group"]
    );

    // Listbox mixed state types does not drop second callback.
    click_key(&mut rt, "lbm-item-ok");
    assert_eq!(rt.state.mixed_chosen, vec!["ok"]);
}

#[test]
fn button_on_press_accepts_all_into_press_handler_forms_without_reboxing() {
    struct App {
        log: Vec<&'static str>,
        any_hits: Rc<Cell<usize>>,
        prebuilt: TxHandler,
    }

    let any_hits = Rc::new(Cell::new(0usize));
    let prebuilt = TxHandler::from_erased(|sa, _| sa.downcast::<App>().log.push("erased"));
    let mut acts = Acts::new();
    acts.press_handler(prebuilt.clone());
    assert!(acts.0[0].ptr_eq(&prebuilt), "Acts forwards TxHandler without extra Rc allocation");

    fn view(s: &App, _: &mut Cx<App>) -> El {
        let any_cb = Rc::clone(&s.any_hits);
        col()
            .child(Button::new(el().key("b-s").size(40.0, 20.0)).on_press(|s: &mut App| s.log.push("state")).build())
            .child(
                Button::new(el().key("b-tx").size(40.0, 20.0))
                    .on_press(|s: &mut App, tx: &mut Tx| {
                        s.log.push("state-tx");
                        let _ = tx.press_point();
                    })
                    .build(),
            )
            .child(
                Button::new(el().key("b-any").size(40.0, 20.0))
                    .on_press(TxHandler::any(move |tx| {
                        any_cb.set(any_cb.get() + 1);
                        tx.live_only();
                    }))
                    .build(),
            )
            .child(Button::new(el().key("b-h").size(40.0, 20.0)).on_press(s.prebuilt.clone()).build())
    }

    let state = App { log: Vec::new(), any_hits: Rc::clone(&any_hits), prebuilt };
    let mut rt = Runtime::new(state, view, (120.0, 120.0), Env::new(true, 1.0));
    settle(&mut rt);
    click_key(&mut rt, "b-s");
    click_key(&mut rt, "b-tx");
    click_key(&mut rt, "b-any");
    click_key(&mut rt, "b-h");
    assert_eq!(rt.state.log, vec!["state", "state-tx", "erased"]);
    assert_eq!(any_hits.get(), 1);
}