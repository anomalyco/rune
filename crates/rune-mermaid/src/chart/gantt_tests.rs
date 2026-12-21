use super::*;
use crate::MAX_ITEMS;
use super::super::date::days_from_civil;

fn gantt(src: &str) -> Gantt {
    match crate::parse(src).map(|p| p.diagram) {
        Some(crate::Diagram::Gantt(g)) => g,
        _ => panic!("not a gantt chart: {src:?}"),
    }
}

fn day(y: i64, m: u32, d: u32) -> f64 {
    days_from_civil(y, m, d) as f64 * DAY
}

fn span_of<'a>(g: &'a Gantt, name: &str) -> (f64, f64, &'a Task) {
    let t = g.tasks.iter().find(|t| t.name == name).unwrap_or_else(|| panic!("no task {name}"));
    (t.start, t.end, t)
}

#[test]
fn tasks_links_tags_and_sections() {
    let g = gantt(
        "gantt\n\
         title Release\n\
         dateFormat YYYY-MM-DD\n\
         axisFormat %b %d\n\
         section Build\n\
         Design :done, des, 2024-01-01, 2024-01-05\n\
         Code :active, code, after des, 5d\n\
         Test :crit, 3d\n\
         section Ship\n\
         Review :rev, after code test2, 2d\n\
         Launch :milestone, after des, until rev\n\
         Freeze :vert, 2024-01-08, 0d",
    );
    assert_eq!(g.title.as_deref(), Some("Release"));
    assert_eq!(g.sections, ["Build", "Ship"]);
    assert_eq!(g.axis, "%b %d");
    let (s, e, t) = span_of(&g, "Design");
    assert_eq!((s, e, t.tags.done, t.section), (day(2024, 1, 1), day(2024, 1, 5), true, Some(0)));
    let (s, e, t) = span_of(&g, "Code");
    assert_eq!((s, e, t.tags.active), (day(2024, 1, 5), day(2024, 1, 10), true));
    let (s, e, t) = span_of(&g, "Test");
    assert_eq!((s, e, t.tags.crit), (day(2024, 1, 10), day(2024, 1, 13), true), "follows the task before it");
    // `test2` names nothing, so `after` reads only `code`.
    assert_eq!(span_of(&g, "Review").0, day(2024, 1, 10));
    assert_eq!(span_of(&g, "Review").2.section, Some(1));
    let (s, e, t) = span_of(&g, "Launch");
    assert_eq!((s, e, t.tags.milestone), (day(2024, 1, 5), day(2024, 1, 10), true));
    assert!(span_of(&g, "Freeze").2.tags.vert);
}

#[test]
fn forward_links_resolve_and_loops_drop() {
    let g = gantt("gantt\nB :b, after a, 1d\nA :a, 2024-03-01, 2d\nC :c, after d, 1d\nD :d, after c, 1d");
    assert_eq!(span_of(&g, "B").0, day(2024, 3, 3));
    assert_eq!(g.tasks.len(), 2, "c and d wait on each other");
}

#[test]
fn excludes_push_durations_past_weekends_and_dates() {
    // 2024-01-05 is a Friday.
    let g = gantt("gantt\nexcludes weekends, 2024-01-09\nA :2024-01-05, 3d\nB :2024-01-05, 2024-01-08");
    assert_eq!(span_of(&g, "A").1, day(2024, 1, 11), "Fri, (Sat, Sun skipped), Mon, (Tue skipped), Wed");
    assert_eq!(span_of(&g, "B").1, day(2024, 1, 8), "a fixed end stays put");
    assert!(g.excludes.weekdays[0] && g.excludes.weekdays[6]);
    let g = gantt("gantt\nweekend friday\nexcludes weekends\nA :2024-01-04, 2d");
    assert_eq!(span_of(&g, "A").1, day(2024, 1, 8), "Thu, (Fri, Sat skipped), Sun");
}

#[test]
fn formats_inclusive_ends_and_bad_lines() {
    let g = gantt("gantt\ndateFormat DD/MM/YYYY\ninclusiveEndDates\nnot a task\nA :01/02/2024, 03/02/2024\nB :what, ever\nC :after nobody, 1d");
    assert_eq!(g.tasks.len(), 1);
    assert_eq!(span_of(&g, "A").1, day(2024, 2, 4), "the end date is the task's last day");
    assert!(crate::parse("gantt\ntitle Nothing\nsection Empty").is_none());
}

#[test]
fn draws_bars_labels_and_an_axis() {
    let paint = DiagramStyle::neutral(true);
    let s = crate::scene("gantt\ntitle Plan\nsection Work\nShort :2024-01-01, 1d\nA much longer task name :2024-01-02, 20d", &paint, None).unwrap();
    assert_eq!(s.title.as_deref(), Some("Plan"));
    let texts: Vec<&str> = s.labels.iter().map(|l| l.text.as_str()).collect();
    assert!(texts.contains(&"Work") && texts.contains(&"Short") && texts.contains(&"A much longer task name"), "{texts:?}");
    assert!(texts.iter().any(|t| t.starts_with("2024-01-")), "axis ticks: {texts:?}");
    let late = crate::scene("gantt\nA :a, 2024-01-01, 20d\nA long milestone name at the very end :milestone, after a, 0d", &paint, None).unwrap();
    assert!(late.size[0] <= crate::canvas::room(&paint) + 2.01, "a milestone at the end keeps its label inside: {}", late.size[0]);
    let budget = format!("gantt\n{}", (0..=MAX_ITEMS).map(|i| format!("T{i} :2024-01-01, 1d")).collect::<Vec<_>>().join("\n"));
    assert!(crate::parse(&budget).is_none());
}

#[test]
fn draws_finite_scene_for_infinite_narrow_and_year_9999() {
    let src = "gantt\nsection Long Section Title\nA :9999-11-15, 1y";
    for max_width in [f32::INFINITY, 48.0, 680.0] {
        let paint = DiagramStyle { max_width, ..DiagramStyle::neutral(true) };
        let s = crate::scene(src, &paint, None).unwrap();
        assert!(s.size.iter().all(|v| v.is_finite() && *v > 0.0), "max_width={max_width}: {:?}", s.size);
        assert!(s.labels.iter().all(|l| l.at[0].is_finite() && l.at[1].is_finite()));
        assert!(
            s.labels.iter().any(|l| l.text.starts_with("10000-")),
            "max_width={max_width}: {:?}",
            s.labels.iter().map(|l| &l.text).collect::<Vec<_>>(),
        );
    }
    for max_width in [f32::NAN, f32::NEG_INFINITY, 34.0, f32::MAX] {
        let paint = DiagramStyle { max_width, ..DiagramStyle::neutral(true) }.min_scale(0.0);
        let s = crate::scene(src, &paint, None).unwrap();
        super::super::tests::assert_finite_scene(&s, &format!("gantt max_width={max_width}"));
    }
}

#[test]
fn resolve_preserves_order_links_duplicates_and_cycles() {
    let raw = |name: &str, id: Option<&str>, from: From, to: To| Raw {
        name: name.to_owned(),
        section: None,
        tags: Tags::default(),
        id: id.map(str::to_owned),
        from,
        to,
    };
    let names = |list: &[&str]| -> Vec<String> { list.iter().map(|s| (*s).to_owned()).collect() };
    let raws = [
        raw("first_prev", Some("p0"), From::Prev, To::At(DAY)),
        raw("after_dropped_prev", None, From::Prev, To::At(2.0 * DAY)),
        raw("rev_end", Some("b"), From::After(names(&["a", "a", "ghost"])), To::At(5.0 * DAY)),
        raw("fwd_until", None, From::At(0.0), To::Until(names(&["b", "ghost"]))),
        raw("root", Some("a"), From::At(DAY), To::At(2.0 * DAY)),
        raw("follows_root", None, From::Prev, To::At(4.0 * DAY)),
        raw("dup_old", Some("d"), From::At(DAY), To::At(2.0 * DAY)),
        raw("dup_new", Some("d"), From::At(3.0 * DAY), To::At(4.0 * DAY)),
        raw("after_dup", None, From::After(names(&["d"])), To::At(6.0 * DAY)),
        raw("self_loop", Some("s"), From::After(names(&["s"])), To::At(2.0 * DAY)),
        raw("cyc1", Some("x"), From::After(names(&["y"])), To::At(2.0 * DAY)),
        raw("cyc2", Some("y"), From::After(names(&["x"])), To::At(2.0 * DAY)),
        raw("after_cyc", None, From::After(names(&["a", "x"])), To::At(9.0 * DAY)),
        raw("bad_until", None, From::After(names(&["a"])), To::Until(names(&["nope"]))),
        raw("empty_after", None, From::After(Vec::new()), To::At(DAY)),
        raw("clamped_end", None, From::After(names(&["b"])), To::Until(names(&["a"]))),
    ];
    let tasks = resolve(&raws, &Excludes::default());
    let got: Vec<(&str, f64, f64)> = tasks.iter().map(|t| (t.name.as_str(), t.start, t.end)).collect();
    assert_eq!(
        got,
        [
            ("rev_end", 2.0 * DAY, 5.0 * DAY),
            ("fwd_until", 0.0, 2.0 * DAY),
            ("root", DAY, 2.0 * DAY),
            ("follows_root", 2.0 * DAY, 4.0 * DAY),
            ("dup_old", DAY, 2.0 * DAY),
            ("dup_new", 3.0 * DAY, 4.0 * DAY),
            ("after_dup", 4.0 * DAY, 6.0 * DAY),
            ("clamped_end", 5.0 * DAY, 5.0 * DAY),
        ]
    );
}

#[test]
fn skip_excluded_matches_cap_and_week_boundaries() {
    let all = Excludes { weekdays: [true; 7], days: HashSet::new() };
    assert_eq!(skip_excluded(0.0, 0.0, &all), 0.0);
    assert_eq!(skip_excluded(0.5 * DAY, 0.5 * DAY, &all), 3660.5 * DAY);
    assert_eq!(skip_excluded(0.0, 10.0 * DAY, &all), 3670.0 * DAY);

    // Crossing a power-of-two boundary with a 1-ULP sub-day tail rounds `end + DAY` onto the next
    // midnight and must stop after one day instead of jumping all 3,660 days (2^39 and 2^53).
    let g = gantt(
        "gantt\n\
         excludes Sunday Monday Tuesday Wednesday Thursday Friday Saturday\n\
         Task :1987-06-03, 0.00006103515625ms",
    );
    assert_eq!(span_of(&g, "Task").1, day(1987, 6, 4));
    let d53 = 104_249_991.0 * DAY;
    assert_eq!(skip_excluded(d53, d53 + 1.0, &all), d53 + DAY);
    assert_eq!(skip_excluded(d53, d53 + DAY, &all), d53 + 3661.0 * DAY);

    let mut weekdays = [false; 7];
    weekdays[0] = true;
    let sun = Excludes { weekdays, days: HashSet::new() };
    // Day 4 is Monday (1970-01-05); day 3 and day -4 are Sunday.
    assert_eq!(skip_excluded(4.0 * DAY, 10.0 * DAY, &sun), 10.0 * DAY);
    assert_eq!(skip_excluded(4.0 * DAY, 11.0 * DAY, &sun), 12.0 * DAY);
    assert_eq!(skip_excluded(4.0 * DAY, 10_000.0 * DAY, &sun), 10_522.0 * DAY);
    assert_eq!(skip_excluded(3.0 * DAY, 10_000.0 * DAY, &sun), 10_523.0 * DAY);
    assert_eq!(skip_excluded(-4.0 * DAY, 10_000.0 * DAY, &sun), 10_523.0 * DAY);
}
