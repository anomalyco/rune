use rune::{Cx, El, Env, Runtime, col};

use crate::{
    DateField, DateFieldFormat, DateFieldState, DateOrder, DatePicker, DatePickerState,
    DateTimeField, DateTimeFieldState, DateTimeValue, DateValue, HourCycle, KitCx, TimeField,
    TimeFieldState, TimeValue, Weekday, root,
};

fn find_a11y<'a>(node: &'a serde_json::Value, key: &str) -> Option<&'a serde_json::Value> {
    if node["key"] == key {
        return Some(node);
    }
    node["children"].as_array()?.iter().find_map(|c| find_a11y(c, key))
}

#[test]
fn kit_date_and_time_controls_honor_locale_and_explicit_precedence() {
    struct App {
        date: DateFieldState,
        time: TimeFieldState,
        dt: DateTimeFieldState,
        picker: DatePickerState,
    }

    fn view(s: &App, cx: &mut Cx<App>) -> El {
        let k = cx.kit();
        let mut layer = Vec::new();
        let df = DateField::new(&s.date)
            .key("df")
            .locale("cs-CZ")
            .on_edit(|s: &mut App| &mut s.date)
            .build(&k, &mut layer);
        let df_custom = DateField::new(&s.date)
            .key("dfc")
            .format(DateFieldFormat::custom(DateOrder::Ymd, "年", "月", "日", false, false))
            .build(&k, &mut layer);
        let tf_us = TimeField::new(&s.time)
            .key("tf-us")
            .locale("en-US")
            .build(&k);
        let tf_override = TimeField::new(&s.time)
            .key("tf-ov")
            .hour_cycle(HourCycle::H24)
            .locale("en-US")
            .build(&k);
        let dtf_de = DateTimeField::new(&s.dt)
            .key("dt-de")
            .locale("de-DE")
            .build(&k);
        let picker_de = DatePicker::new(&s.picker)
            .key("pk-de")
            .locale("de-DE")
            .build(&k);
        let picker_ov = DatePicker::new(&s.picker)
            .key("pk-ov")
            .first_day_of_week(Weekday::Friday)
            .locale("de-DE")
            .build(&k);
        root(
            col()
                .padding(8.0)
                .gap(6.0)
                .child(df)
                .child(df_custom)
                .child(tf_us)
                .child(tf_override)
                .child(dtf_de)
                .child(picker_de)
                .child(picker_ov),
            layer,
        )
    }

    let mut rt = Runtime::new(
        App {
            date: DateFieldState::new(DateValue::new(2026, 3, 9)),
            time: TimeFieldState::new(TimeValue::hm(15, 30)),
            dt: DateTimeFieldState::new(Some(DateTimeValue::new(
                DateValue::new(2026, 3, 9).unwrap(),
                TimeValue::hm(15, 30).unwrap(),
            ))),
            picker: DatePickerState::new(DateValue::new(2026, 3, 9).unwrap()),
        },
        view,
        (480.0, 640.0),
        Env::new(true, 1.0),
    );
    // System H24: `tf-us` with `.locale("en-US")` still uses H12, while `tf-ov` keeps explicit H24.
    rt.set_system_hour_cycle(HourCycle::H24);
    rt.frame(0.0);

    assert!(rt.find("tf-us-period").is_some());
    assert!(rt.find("tf-ov-period").is_none());
    assert!(rt.find("dt-de-period").is_none());

    // System H12: `dt-de` with `.locale("de-DE")` still stays H24.
    rt.set_system_hour_cycle(HourCycle::H12);
    rt.frame(1.0 / 60.0);
    assert!(rt.find("dt-de-period").is_none());

    let tree = rt.accessibility_tree();
    // cs-CZ unpadded day/month: "9" / "3".
    assert_eq!(find_a11y(&tree, "df-day").unwrap()["value"], "9");
    assert_eq!(find_a11y(&tree, "df-month").unwrap()["value"], "3");
    assert_eq!(find_a11y(&tree, "dfc-month").unwrap()["value"], "3");
    assert_eq!(find_a11y(&tree, "pk-de-wd-0").unwrap()["label"], "Monday");
    assert_eq!(find_a11y(&tree, "pk-ov-wd-0").unwrap()["label"], "Friday");
}