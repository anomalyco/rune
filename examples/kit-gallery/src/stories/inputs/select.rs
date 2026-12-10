//! Select and number-field stories.

use super::*;

const FRUITS: [&str; 5] = ["Apple", "Banana", "Cherry", "Date", "Elderberry"];

fn fruit_select(s: &G, key: &'static str) -> Select {
    let current = s.pick.get(key).cloned();
    Select::new(key, &FRUITS)
        .label("Fruit")
        .placeholder("Pick a fruit")
        .current(current.as_deref())
        .open(is_open(s, key))
        .on_toggle(toggle(key))
        .on_close(close)
        .on_choose(move |s: &mut G, v: &str, _: &mut Tx| {
            s.pick.insert(key.to_owned(), v.to_owned());
            s.open = None;
        })
}

pub(in super::super) fn select_playground(s: &G, k: &Kit, layer: &mut Vec<El>) -> El {
    row().child(fruit_select(s, "select-playground").build(k, layer))
}

pub(in super::super) fn select_grouped(s: &G, k: &Kit, layer: &mut Vec<El>) -> El {
    let cities =
        [("North", "Boston"), ("South", "Miami"), ("South", "Atlanta"), ("West", "Seattle"), ("West", "Denver")];
    let current = s.pick.get("select-grouped").cloned();
    row().child(
        Select::grouped("select-grouped", &cities)
            .label("City")
            .placeholder("Pick a fruit")
            .current(current.as_deref())
            .open(is_open(s, "select-grouped"))
            .on_toggle(toggle("select-grouped"))
            .on_close(close)
            .on_choose(|s: &mut G, v: &str, _: &mut Tx| {
                s.pick.insert("select-grouped".into(), v.to_owned());
                s.open = None;
            })
            .build(k, layer),
    )
}

pub(in super::super) fn select_invalid(s: &G, k: &Kit, layer: &mut Vec<El>) -> El {
    row().child(fruit_select(s, "select-invalid").invalid(true).build(k, layer))
}

pub(in super::super) fn select_disabled(_: &G, k: &Kit, layer: &mut Vec<El>) -> El {
    row().child(Select::new("select-disabled", &FRUITS).current(Some("Cherry")).disabled(true).build(k, layer))
}

/// Both triggers in every state, forced, and an open field with its listbox: the inline trigger's
/// rest, hover, open and disabled; the 280 x 28 field's rest, hover, keyboard focus, open,
/// invalid and disabled.
pub(in super::super) fn select_states(s: &G, k: &Kit, layer: &mut Vec<El>) -> El {
    let pick = |key: &'static str, st: State| Select::new(key, &FRUITS).label("Fruit").placeholder("Pick a fruit").current(Some("Banana")).state(st);
    let line = |name: &str, e: El| row().gap(16.0).center_y().child(text(name.to_owned()).font(k.ty.small).color(k.c.text_faint).w(72.0)).child(e);
    let field = |key: &'static str, st: State| pick(key, st).appearance(SelectAppearance::Field);
    col().gap(10.0)
        .child(line("Inline", pick("i1", State::Rest).trigger(k)))
        .child(line("Hover", pick("i2", State::Hover).trigger(k)))
        .child(line("Open", pick("i3", State::Rest).open(true).trigger(k)))
        .child(line("Disabled", pick("i4", State::Rest).disabled(true).trigger(k)))
        .child(line("Field", field("f1", State::Rest).trigger(k)))
        .child(line("Hover", field("f2", State::Hover).trigger(k)))
        .child(line("Focus", field("f3", State::Focus).trigger(k)))
        .child(line("Invalid", field("f4", State::Rest).invalid(true).trigger(k)))
        .child(line("Disabled", field("f5", State::Rest).disabled(true).trigger(k)))
        .child(line("Open", fruit_select(s, "select-states").appearance(SelectAppearance::Field).build(k, layer)))
}

pub(in super::super) fn select_with_field(s: &G, k: &Kit, layer: &mut Vec<El>) -> El {
    grid(0.0, 280.0).child(
        Field::new()
            .label("Fruit")
            .info()
            .prefix("Optional helper")
            .control(
                fruit_select(s, "select-with-field")
                    .appearance(SelectAppearance::Field)
                    .fill()
                    .menu_width(280.0)
                    .build(k, layer),
            )
            .suffix("After selection")
            .build(k),
    )
}

/// A closed `Select` opted into `step_closed(true)`: Up and Down step through options without
/// opening the popup, while Alt+Down, Space and clicking still open it.
pub(in super::super) fn select_step_closed(s: &G, k: &Kit, layer: &mut Vec<El>) -> El {
    const THEMES: [&str; 3] = ["System", "Light", "Dark"];
    let current = s.picked("step-closed", "Light");
    let select = Select::new("step-closed", &THEMES)
        .label("Theme")
        .placeholder("Choose theme")
        .appearance(SelectAppearance::Field)
        .width(200.0)
        .current(Some(current))
        .open(is_open(s, "step-closed"))
        .step_closed(true)
        .on_toggle(toggle("step-closed"))
        .on_close(close)
        .on_choose(|s: &mut G, v: &str, _: &mut Tx| {
            s.pick.insert("step-closed".into(), v.to_owned());
            s.open = None;
        })
        .build(k, layer);
    col()
        .gap(10.0)
        .items_start()
        .child(select)
        .child(
            text(format!("Selected: {current} — Up/Down steps while closed; Alt+Down or Space opens."))
                .font(k.ty.small)
                .color(k.c.text_muted),
        )
}

/// Scrubbable X / Y / Z `NumberField` row: drag any axis prefix sideways (Shift = 10×, Alt = 0.1×,
/// Escape cancels) or click without moving to type.
pub(in super::super) fn number_field_scrub(s: &G, k: &Kit, _: &mut Vec<El>) -> El {
    let status = s.pick.get("nf-scrub-status").map_or(
        "Drag X, Y, or Z sideways (Shift 10×, Alt 0.1×, Escape cancels); click to focus and type.",
        String::as_str,
    );
    let axis = |idx: usize, name: &'static str, key: &'static str| {
        NumberField::new(&s.scrub_xyz[idx])
            .label(name)
            .prefix(name)
            .range(-100.0..=100.0)
            .step(0.1)
            .decimals(2)
            .width(Some(112.0))
            .scrub(true)
            .on_edit(move |s: &mut G| &mut s.scrub_xyz[idx])
            .on_scrub(move |s: &mut G, v, phase, _| {
                s.pick.insert("nf-scrub-status".into(), format!("{name}: {v:.2} ({phase:?})"));
            })
            .build(k)
            .key(key)
    };
    col()
        .gap(10.0)
        .items_start()
        .child(
            row()
                .gap(8.0)
                .center_y()
                .child(axis(0, "X", "scrub-x"))
                .child(axis(1, "Y", "scrub-y"))
                .child(axis(2, "Z", "scrub-z")),
        )
        .child(text(status).key("nf-scrub-status").font(k.ty.small).color(k.c.text_muted).wrap())
}
