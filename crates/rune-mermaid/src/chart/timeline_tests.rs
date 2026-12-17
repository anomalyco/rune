use super::*;
use crate::MAX_ITEMS;

fn timeline(src: &str) -> Timeline {
    match crate::parse(src).map(|p| p.diagram) {
        Some(crate::Diagram::Timeline(t)) => t,
        _ => panic!("not a timeline: {src:?}"),
    }
}

#[test]
fn periods_events_and_sections() {
    let t = timeline(
        "timeline\n    title History of Social Media\n    2002 : LinkedIn\n    2004 : Facebook : Google\n         : MySpace\n    section Later\n    2010 : Instagram\n    2012\n    accTitle: skipped",
    );
    assert_eq!(t.title.as_deref(), Some("History of Social Media"));
    assert_eq!(t.sections, ["Later"]);
    let got: Vec<(&str, Vec<&str>, Option<usize>)> =
        t.periods.iter().map(|p| (p.time.as_str(), p.events.iter().map(String::as_str).collect(), p.section)).collect();
    assert_eq!(
        got,
        [
            ("2002", vec!["LinkedIn"], None),
            ("2004", vec!["Facebook", "Google", "MySpace"], None),
            ("2010", vec!["Instagram"], Some(0)),
            ("2012", vec![], Some(0)),
        ]
    );
    assert!(!t.down);
    assert!(timeline("timeline TD\n2020 : a").down);
    assert!(crate::parse("timeline\n    title Nothing").is_none());
    let budget = format!("timeline\n{}", (0..=MAX_ITEMS).map(|i| format!("{i} : e")).collect::<Vec<_>>().join("\n"));
    assert!(crate::parse(&budget).is_none());
}

#[test]
fn runs_across_until_it_would_not_fit() {
    let paint = DiagramStyle::neutral(false);
    let across = crate::scene("timeline\n2001 : a\n2002 : b\n2003 : c", &paint, None).unwrap();
    let ys: Vec<f32> = ["2001", "2002", "2003"].iter().map(|t| across.labels.iter().find(|l| l.text == *t).unwrap().at[1]).collect();
    assert!(ys.windows(2).all(|w| (w[0] - w[1]).abs() < 0.5), "one row: {ys:?}");
    let many = format!("timeline\n{}", (2000..2012).map(|y| format!("{y} : event")).collect::<Vec<_>>().join("\n"));
    let down = crate::scene(&many, &paint, None).unwrap();
    let y = |t: &str| down.labels.iter().find(|l| l.text == t).unwrap().at[1];
    assert!(y("2001") > y("2000") && y("2011") > y("2010"), "top to bottom");
    assert!(down.size[0] <= crate::canvas::room(&paint) + 2.01);
}

#[test]
fn caps_trailing_sections_and_handles_infinite_width() {
    let sections = format!(
        "timeline\n2024 : Launch\n{}",
        (0..MAX_ITEMS).map(|i| format!("section S{i}")).collect::<Vec<_>>().join("\n"),
    );
    assert_eq!(
        crate::try_parse_with(&sections, MAX_ITEMS).err(),
        Some(crate::MermaidError::ItemLimitExceeded { diagram: "timeline".into(), limit: MAX_ITEMS, kind: "items" }),
    );
    assert!(crate::try_parse_with("timeline\n2024 : Launch\nsection S0", 3).is_ok());
    assert_eq!(
        crate::try_parse_with("timeline\n2024 : Launch\nsection S0\nsection S1", 3).err(),
        Some(crate::MermaidError::ItemLimitExceeded { diagram: "timeline".into(), limit: 3, kind: "items" }),
    );
    let base = DiagramStyle::neutral(false);
    for src in ["timeline\n2020 : A\n2021 : B", "timeline TD\nsection S\n2020 : A long event description"] {
        let inf = DiagramStyle { max_width: f32::INFINITY, ..base };
        super::super::tests::assert_finite_scene(&crate::scene(src, &inf, None).unwrap(), "timeline inf");
        for max_width in [f32::NAN, f32::NEG_INFINITY, 34.0, f32::MAX] {
            let paint = DiagramStyle { max_width, ..base }.min_scale(0.0);
            let s = crate::scene(src, &paint, None).unwrap();
            super::super::tests::assert_finite_scene(&s, &format!("timeline max_width={max_width}"));
        }
    }
}
