use super::*;
use crate::Align;
use crate::el::{col, row};

#[test]
fn text_align_ignored_warns_once_per_site_for_align_and_align_y() {
    let _clock = FakeStallClock::new();
    take_log();

    let edit = crate::TextEdit::new("hello");
    let style = crate::TextStyle::new(14.0, 400.0);
    // Valid text elements stay silent, including setting Align::Start when cold is unallocated.
    let _ = crate::text("plain").align(Align::Center).align_y(Align::Center);
    let _ = crate::text("default-y").align_y(Align::Start);
    let mut t = crate::text("inplace");
    t.set_align(Align::End).set_align_y(Align::Start).set_align_y(Align::End);
    let _ = crate::rich("styled", vec![]).align(Align::Center).align_y(Align::Center);
    let _ = crate::text_input(&edit, style).align(Align::End).align_y(Align::Center);
    assert_eq!(take_log(), Vec::<String>::new(), "text elements must not warn");

    // Non-text elements (including containers wrapping text) warn once per call site with exact
    // caller file:line, method name, and flex-alignment hint.
    let base = line!();
    for _ in 0..3 {
        let _ = row().child(crate::text("child")).align(Align::Center);
        let mut r = row();
        r.set_align(Align::End);
        let _ = col().align_y(Align::Center);
        let mut c = crate::el();
        c.set_align_y(Align::End);
    }
    let log = take_log();
    let expected: &[(u32, &str)] = &[
        (base + 2, "`.align(..)`"),
        (base + 4, "`.set_align(..)`"),
        (base + 5, "`.align_y(..)`"),
        (base + 7, "`.set_align_y(..)`"),
    ];
    assert_eq!(log.len(), expected.len(), "expected 4 deduplicated warnings, got {log:?}");
    for &(line, method) in expected {
        let loc = format!("{}:{line}:", file!());
        assert!(
            log.iter().any(|entry| {
                entry.contains(&loc)
                    && entry.contains(method)
                    && entry.contains(".items_center()")
                    && entry.contains(".justify_center()")
                    && !entry.contains("text.rs")
            }),
            "missing warning for {loc} ({method}) in {log:?}"
        );
    }

    // Setting align_y(Align::Start) on a container is still a no-op and warns once.
    let start_line = line!() + 1;
    let _ = crate::el().align_y(Align::Start);
    let log = take_log();
    let loc = format!("{}:{start_line}:", file!());
    assert_eq!(log.len(), 1, "expected 1 warning for Align::Start on container, got {log:?}");
    assert!(log[0].contains(&loc) && log[0].contains("`.align_y(..)`"), "{}", log[0]);

    // RUNE_PERF_WARN=0 (FakeEnabled(false)) silences fresh call sites.
    let _off = FakeEnabled::new(false);
    let _ = row().align(Align::Center);
    let mut b = col();
    b.set_align(Align::Center);
    let _ = crate::el().align_y(Align::Center);
    let mut d = row();
    d.set_align_y(Align::Center);
    assert_eq!(take_log(), Vec::<String>::new(), "FakeEnabled(false) must silence warnings");
}
