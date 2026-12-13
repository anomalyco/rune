use rune::{Cx, El, Env, Runtime, TextEdit, col, el, text};

use crate::{
    Combobox, ComboboxEvent, ComboboxOption, ComboboxState, DateField, DateFieldState,
    DateTimeField, DateTimeFieldState, Field, HourCycle, Kit, NumberField, NumberFieldState,
    Select, SelectAppearance, TimeField, TimeFieldState, root,
};

use super::{TextArea, TextInput};

fn find<S>(rt: &Runtime<S>, key: &str) -> rune::ElementInfo {
    rt.elements()
        .into_iter()
        .find(|e| e.key.as_deref() == Some(key) && !e.exiting)
        .unwrap_or_else(|| panic!("missing element {key:?}"))
}

fn find_path<S>(rt: &Runtime<S>, suffix: &str) -> rune::ElementInfo {
    rt.elements()
        .into_iter()
        .find(|e| e.path.ends_with(suffix) && !e.exiting)
        .unwrap_or_else(|| panic!("missing element ending with {suffix:?}"))
}

#[test]
fn text_area_wraps_long_unbreakable_tokens_by_default_without_affecting_prose_or_code_editor() {
    const TOKEN: &str = "search_messages_by_category_and_folder_including_subfolders_recursively";
    const PROSE: &str = "alpha beta gamma delta epsilon zeta eta theta iota kappa lambda";

    struct State {
        token: TextEdit,
        prose: TextEdit,
    }

    fn view(s: &State, _: &mut Cx<State>) -> El {
        let k = Kit::neutral(true);
        let style = k.text_area_metrics().style;
        let root_col = col()
            .padding(12.0)
            .gap(12.0)
            .child(TextArea::new(&s.token).width(Some(220.0)).rows(1).build(&k).key("ta-default"))
            .child(
                TextArea::new(&s.token)
                    .width(Some(220.0))
                    .rows(1)
                    .wrap_anywhere()
                    .build(&k)
                    .key("ta-explicit"),
            )
            .child(TextArea::new(&s.prose).width(Some(220.0)).rows(1).build(&k).key("ta-prose"))
            .child(text(PROSE).font(style).wrap().w(204.0).key("ref-prose"));
        #[cfg(feature = "code-editor")]
        let root_col = root_col.child(
            crate::CodeEditor::new(&s.token)
                .width(Some(220.0))
                .rows(1)
                .line_numbers(false)
                .build(&k)
                .key("ce"),
        );
        root_col
    }

    let mut rt = Runtime::new(
        State { token: TextEdit::new(TOKEN), prose: TextEdit::new(PROSE) },
        view,
        (360.0, 640.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);

    let k = Kit::neutral(true);
    let line = k.text_area_metrics().style.line_px();

    // Default TextArea wraps the long unbroken token onto multiple lines with zero right overflow.
    let ta_box = find(&rt, "ta-default").rect;
    let ta_in = find_path(&rt, "ta-default/input").rect;
    let ta_explicit_in = find_path(&rt, "ta-explicit/input").rect;
    assert!(
        ta_in[3] >= 2.5 * line,
        "default TextArea must wrap long unbroken token across multiple lines: {ta_in:?} (line={line})"
    );
    assert_eq!(
        ta_in[3], ta_explicit_in[3],
        "explicit TextArea::wrap_anywhere() stays a backward-compatible no-op"
    );

    let mut glyph_count = 0usize;
    for inst in &rt.instances {
        if inst.params[1] != rune::render::KIND_GLYPH {
            continue;
        }
        let cy = inst.rect[1] + inst.rect[3] * 0.5;
        if cy >= ta_box[1] && cy <= ta_box[1] + ta_box[3] {
            glyph_count += 1;
            assert!(
                inst.rect[0] + inst.rect[2] <= ta_box[0] + ta_box[2] + 0.5,
                "TextArea glyph {inst:?} overflowed right border of {ta_box:?}"
            );
        }
    }
    assert!(glyph_count > 20, "expected painted glyphs inside default TextArea, got {glyph_count}");

    // Ordinary prose still wraps at word boundaries and matches plain word-wrapped height.
    let prose_info = find_path(&rt, "ta-prose/input");
    let prose_in = prose_info.rect;
    let ref_prose = find(&rt, "ref-prose").rect;
    assert!(prose_in[3] >= 2.0 * line, "prose should wrap onto multiple lines: {prose_in:?}");
    assert!(
        (prose_in[3] - ref_prose[3]).abs() < 1.0,
        "prose height should match plain word wrap: ta={prose_in:?} ref={ref_prose:?}"
    );
    let hit = rt
        .text_offset_at(&prose_info.path, prose_in[0] + prose_in[2] - 2.0, prose_in[1] + 6.0)
        .expect("line 0 offset");
    let at_space =
        hit > 0 && hit < PROSE.len() && (PROSE.as_bytes()[hit] == b' ' || PROSE.as_bytes()[hit - 1] == b' ');
    assert!(at_space, "prose line 0 should break at a word boundary, got offset {hit}");

    // CodeEditor stays unchanged (no default wrap_anywhere).
    #[cfg(feature = "code-editor")]
    {
        let ce_in = find_path(&rt, "/ce/body/scroll-x/code-pane/input").rect;
        assert!(
            ce_in[3] < 1.5 * k.ty.mono.line_px(),
            "CodeEditor must stay unwrapped by default: {ce_in:?}"
        );
    }
}

#[test]
fn kit_with_fill_fields_defaults_flag_and_preserves_across_derivations() {
    let base = Kit::neutral(true);
    assert!(!base.fill_fields(), "Kit::neutral defaults fill_fields to false");

    let filled = base.with_fill_fields(true);
    assert!(filled.fill_fields());
    assert!(!base.fill_fields(), "with_fill_fields does not mutate original kit");
    assert!(!filled.with_fill_fields(false).fill_fields());

    // Derived kits preserve fill_fields across text scale, contrast, and hour-cycle builders.
    assert!(filled.with_text_scale(1.25).fill_fields());
    assert!(filled.increased_contrast().fill_fields());
    assert!(filled.with_hour_cycle(HourCycle::H12).fill_fields());
}

#[test]
fn kit_fill_fields_expands_the_four_280pt_controls_and_preserves_overrides_and_compact_fields() {
    struct State {
        fill_fields: bool,
        edit: TextEdit,
        cb_single: ComboboxState,
        cb_single_w200: ComboboxState,
        cb_single_w280: ComboboxState,
        cb_single_fill: ComboboxState,
        cb_custom: ComboboxState,
        cb_multi: ComboboxState,
        cb_multi_w210: ComboboxState,
        num: NumberFieldState,
        date: DateFieldState,
        time: TimeFieldState,
        dt: DateTimeFieldState,
    }

    fn view(s: &State, _: &mut Cx<State>) -> El {
        let base = Kit::neutral(true);
        let k = base.with_fill_fields(s.fill_fields);
        let opts = [ComboboxOption::new("a", "Alpha"), ComboboxOption::new("b", "Beta")];
        let mut layer = Vec::new();
        let body = col()
            .w(480.0)
            .items_start()
            .gap(4.0)
            // TextInput
            .child(TextInput::new(&s.edit).build(&k).key("ti-default"))
            .child(TextInput::new(&s.edit).width(Some(200.0)).build(&k).key("ti-w200"))
            .child(TextInput::new(&s.edit).width(Some(280.0)).build(&k).key("ti-w280"))
            .child(TextInput::new(&s.edit).width(None).build(&k).key("ti-none"))
            // TextArea
            .child(TextArea::new(&s.edit).rows(1).build(&k).key("ta-default"))
            .child(TextArea::new(&s.edit).rows(1).width(Some(200.0)).build(&k).key("ta-w200"))
            .child(TextArea::new(&s.edit).rows(1).width(Some(280.0)).build(&k).key("ta-w280"))
            .child(TextArea::new(&s.edit).rows(1).width(None).build(&k).key("ta-none"))
            // Select (Field vs Inline)
            .child(
                Select::new("sel-field", &["Alpha", "Beta"])
                    .appearance(SelectAppearance::Field)
                    .current(Some("Alpha"))
                    .build(&k, &mut layer),
            )
            .child(
                Select::new("sel-w200", &["Alpha", "Beta"])
                    .appearance(SelectAppearance::Field)
                    .width(200.0)
                    .current(Some("Alpha"))
                    .build(&k, &mut layer),
            )
            .child(
                Select::new("sel-w280", &["Alpha", "Beta"])
                    .appearance(SelectAppearance::Field)
                    .width(280.0)
                    .current(Some("Alpha"))
                    .build(&k, &mut layer),
            )
            .child(
                Select::new("sel-fill-first", &["Alpha", "Beta"])
                    .appearance(SelectAppearance::Field)
                    .fill()
                    .width(200.0)
                    .current(Some("Alpha"))
                    .build(&k, &mut layer),
            )
            .child(
                Select::new("sel-fill-last", &["Alpha", "Beta"])
                    .appearance(SelectAppearance::Field)
                    .width(200.0)
                    .fill()
                    .current(Some("Alpha"))
                    .build(&k, &mut layer),
            )
            .child(
                Select::new("sel-inline", &["Alpha", "Beta"])
                    .appearance(SelectAppearance::Inline)
                    .current(Some("Alpha"))
                    .build(&k, &mut layer),
            )
            // Combobox (single, multi, explicit width, fill override, custom trigger)
            .child(
                Combobox::new("cb-single", &s.cb_single, &opts, |s: &mut State| &mut s.cb_single)
                    .placeholder("Pick")
                    .build(&k, &mut layer),
            )
            .child(
                Combobox::new("cb-w200", &s.cb_single_w200, &opts, |s: &mut State| &mut s.cb_single_w200)
                    .width(200.0)
                    .build(&k, &mut layer),
            )
            .child(
                Combobox::new("cb-w280", &s.cb_single_w280, &opts, |s: &mut State| &mut s.cb_single_w280)
                    .width(280.0)
                    .build(&k, &mut layer),
            )
            .child(
                Combobox::new("cb-fill", &s.cb_single_fill, &opts, |s: &mut State| &mut s.cb_single_fill)
                    .fill()
                    .width(200.0)
                    .build(&k, &mut layer),
            )
            .child(
                Combobox::new("cb-custom", &s.cb_custom, &opts, |s: &mut State| &mut s.cb_custom)
                    .trigger(el().key("cb-custom-btn").w(120.0).h(28.0))
                    .build(&k, &mut layer),
            )
            .child(
                Combobox::new("cb-multi", &s.cb_multi, &opts, |s: &mut State| &mut s.cb_multi)
                    .multiple(true)
                    .placeholder("Tags")
                    .build(&k, &mut layer),
            )
            .child(
                Combobox::new("cb-multi-w210", &s.cb_multi_w210, &opts, |s: &mut State| &mut s.cb_multi_w210)
                    .multiple(true)
                    .width(210.0)
                    .build(&k, &mut layer),
            )
            // Compact typed fields keep their own default widths
            .child(NumberField::new(&s.num).build(&k).key("nf"))
            .child(DateField::new(&s.date).key("df").build(&k, &mut layer))
            .child(TimeField::new(&s.time).build(&k).key("tf"))
            .child(DateTimeField::new(&s.dt).build(&k).key("dtf"))
            // Field::control stays unchanged (does not silently stretch a control built with fill_fields = false)
            .child(
                Field::new()
                    .label("Standalone")
                    .control(TextInput::new(&s.edit).build(&base).key("field-ctrl-base"))
                    .build(&k),
            )
            .child(
                Field::new()
                    .label("Form")
                    .control(TextInput::new(&s.edit).build(&k).key("field-ctrl-kit"))
                    .build(&k),
            );
        root(col().w_full().h_full().items_start().child(body), layer)
    }

    let run = |fill_fields: bool| {
        let mut rt = Runtime::new(
            State {
                fill_fields,
                edit: TextEdit::default(),
                cb_single: ComboboxState::default(),
                cb_single_w200: ComboboxState::default(),
                cb_single_w280: ComboboxState::default(),
                cb_single_fill: ComboboxState::default(),
                cb_custom: ComboboxState::default(),
                cb_multi: ComboboxState::default(),
                cb_multi_w210: ComboboxState::default(),
                num: NumberFieldState::new(None),
                date: DateFieldState::new(None),
                time: TimeFieldState::new(None),
                dt: DateTimeFieldState::new(None),
            },
            view,
            (800.0, 2200.0),
            Env::new(true, 1.0),
        );
        rt.frame(0.0);
        rt
    };

    let off = run(false);
    let on = run(true);
    let w = |rt: &Runtime<State>, key: &str| find(rt, key).rect[2];

    // Baseline (fill_fields = false): the 4 controls default to 280 pt; explicit .width(None) / .fill() fill 480 pt.
    assert_eq!(w(&off, "ti-default"), 280.0);
    assert_eq!(w(&off, "ti-none"), 480.0);
    assert_eq!(w(&off, "ta-default"), 280.0);
    assert_eq!(w(&off, "ta-none"), 480.0);
    assert_eq!(w(&off, "sel-field-trigger"), 280.0);
    assert_eq!(w(&off, "sel-fill-first-trigger"), 480.0);
    assert_eq!(w(&off, "sel-fill-last-trigger"), 480.0);
    assert_eq!(w(&off, "cb-single-value-trigger"), 280.0);
    assert_eq!(w(&off, "cb-fill-value-trigger"), 480.0);
    assert_eq!(w(&off, "cb-multi-value-trigger"), 280.0);
    assert_eq!(w(&off, "field-ctrl-kit"), 280.0);

    // Enabled (fill_fields = true): the 4 default controls fill 480 pt.
    assert_eq!(w(&on, "ti-default"), 480.0);
    assert_eq!(w(&on, "ta-default"), 480.0);
    assert_eq!(w(&on, "sel-field-trigger"), 480.0);
    assert_eq!(w(&on, "cb-single-value-trigger"), 480.0);
    assert_eq!(w(&on, "cb-multi-value-trigger"), 480.0);
    assert_eq!(w(&on, "field-ctrl-kit"), 480.0);

    // Explicit per-control .width(...) wins over fill_fields(true), even when equal to 280 pt.
    assert_eq!(w(&on, "ti-w200"), 200.0);
    assert_eq!(w(&on, "ti-w280"), 280.0);
    assert_eq!(w(&on, "ta-w200"), 200.0);
    assert_eq!(w(&on, "ta-w280"), 280.0);
    assert_eq!(w(&on, "sel-w200-trigger"), 200.0);
    assert_eq!(w(&on, "sel-w280-trigger"), 280.0);
    assert_eq!(w(&on, "cb-w200-value-trigger"), 200.0);
    assert_eq!(w(&on, "cb-w280-value-trigger"), 280.0);
    assert_eq!(w(&on, "cb-multi-w210-value-trigger"), 210.0);

    // Explicit .fill() keeps overriding .width(...) regardless of call order.
    assert_eq!(w(&on, "sel-fill-first-trigger"), 480.0);
    assert_eq!(w(&on, "sel-fill-last-trigger"), 480.0);
    assert_eq!(w(&on, "cb-fill-value-trigger"), 480.0);

    // SelectAppearance::Inline and custom Combobox triggers stay fit-content / custom-sized.
    assert_eq!(w(&on, "sel-inline-trigger"), w(&off, "sel-inline-trigger"));
    assert!(w(&on, "sel-inline-trigger") < 200.0);
    assert_eq!(w(&on, "cb-custom-trigger"), 120.0);
    assert_eq!(w(&on, "cb-custom-btn"), 120.0);

    // Compact typed fields and Field::control stay unchanged.
    assert_eq!(w(&on, "nf"), 160.0);
    assert_eq!(w(&on, "df"), 164.0);
    assert_eq!(w(&on, "tf"), 140.0);
    assert_eq!(w(&on, "dtf"), 260.0);
    assert_eq!(w(&on, "field-ctrl-base"), 280.0);
}

#[test]
fn kit_fill_fields_resolves_combobox_matching_trigger_menu_width() {
    struct Spec {
        combo: ComboboxState,
        fill_fields: bool,
        multiple: bool,
        width: Option<f32>,
        menu_width: Option<f32>,
        custom_trigger_w: Option<f32>,
    }

    fn run(
        fill_fields: bool,
        multiple: bool,
        width: Option<f32>,
        menu_width: Option<f32>,
        custom_trigger_w: Option<f32>,
    ) -> Runtime<Spec> {
        fn view(s: &Spec, _: &mut Cx<Spec>) -> El {
            let k = Kit::neutral(true).with_fill_fields(s.fill_fields);
            let opts = [ComboboxOption::new("a", "Alpha"), ComboboxOption::new("b", "Beta")];
            let mut layer = Vec::new();
            let mut cb = Combobox::new("pick", &s.combo, &opts, |s: &mut Spec| &mut s.combo)
                .placeholder("Pick")
                .multiple(s.multiple);
            if let Some(w) = s.width {
                cb = cb.width(w);
            }
            if let Some(mw) = s.menu_width {
                cb = cb.menu_width(mw);
            }
            if let Some(cw) = s.custom_trigger_w {
                cb = cb.trigger(el().key("custom-btn").w(cw).h(28.0));
            }
            let trigger = cb.build(&k, &mut layer);
            root(col().w_full().h_full().items_start().child(col().w(460.0).items_start().child(trigger)), layer)
        }

        let mut combo = ComboboxState::default();
        combo.step(ComboboxEvent::Toggle { current: None });
        let mut rt = Runtime::new(
            Spec { combo, fill_fields, multiple, width, menu_width, custom_trigger_w },
            view,
            (800.0, 400.0),
            Env::new(true, 1.0),
        );
        rt.frame(0.0);
        rt
    }

    // Default single and multi Combobox under fill_fields(true) fill to 460 pt and match menu width.
    for multiple in [false, true] {
        let rt = run(true, multiple, None, None, None);
        assert_eq!(find(&rt, "pick-value-trigger").target[2], 460.0);
        assert_eq!(find(&rt, "pick-content").target[2], 460.0);
    }

    // Explicit .menu_width(...) still overrides the matched menu width while the trigger fills.
    let explicit_menu = run(true, false, None, Some(220.0), None);
    assert_eq!(find(&explicit_menu, "pick-value-trigger").target[2], 460.0);
    assert_eq!(find(&explicit_menu, "pick-content").target[2], 220.0);

    // Explicit .width(...) (including 280 pt) pins both trigger and menu width.
    for explicit_w in [200.0, 280.0] {
        let rt = run(true, false, Some(explicit_w), None, None);
        assert_eq!(find(&rt, "pick-value-trigger").target[2], explicit_w);
        assert_eq!(find(&rt, "pick-content").target[2], explicit_w);
    }

    // Custom trigger keeps its own width and default 280 pt menu width.
    let custom = run(true, false, None, None, Some(120.0));
    assert_eq!(find(&custom, "pick-trigger").target[2], 120.0);
    assert_eq!(find(&custom, "pick-content").target[2], 280.0);

    // Baseline fill_fields(false) keeps 280 pt trigger and menu width.
    let off = run(false, false, None, None, None);
    assert_eq!(find(&off, "pick-value-trigger").target[2], 280.0);
    assert_eq!(find(&off, "pick-content").target[2], 280.0);
}