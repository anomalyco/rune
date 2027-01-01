use std::cell::Cell;

use crate::Direction;
use crate::el::{col, rich, text};
use crate::text::Span;

use super::derived_tests::scope;
use super::{Built, MemoCache, MemoVerifyMode, print_el, region, region_warnings};

fn warned(id: &str) -> bool {
    let needle = format!("rune: region {id:?} ");
    region_warnings().iter().any(|w| w.starts_with(&needle))
}

fn snapshot(el: &crate::El) -> Vec<String> {
    let mut out = Vec::new();
    print_el(el, "", &mut out);
    out
}

#[test]
fn region_verify_accepts_unchanged_isolated_plain_and_rich_text() {
    let _verify = super::verify::guard_region_verify(MemoVerifyMode::WARN);
    let mut cache = MemoCache::default();

    for _ in 0..3 {
        let guard = scope(cache);
        let plain = region("reg-iso-plain", || {
            text("Run npm now").isolate(4..7, Direction::Ltr)
        });
        let spec = plain.text.as_deref().unwrap();
        assert!(spec.flags.has_sealed_isolates(), "cached text stays sealed");
        assert_eq!(spec.content.as_str().matches('\u{2066}').count(), 1);
        assert_eq!(spec.content.as_str().matches('\u{2069}').count(), 1);

        let _rich = region("reg-iso-rich", || {
            col().dir(Direction::Ltr).child(
                rich(
                    "Run npm now",
                    vec![
                        Span::new(0, 4),
                        Span::new(4, 7).bold(),
                        Span::new(7, 11).italic(),
                    ],
                )
                .isolate(4..7, Direction::Ltr)
                .isolate(7..11, Direction::Auto)
                .key("cmd"),
            )
        });

        let _rtl = region("reg-iso-rtl", || {
            text("ab cd").isolate(0..2, Direction::Rtl)
        });

        cache = guard.finish().0;
    }

    assert!(!warned("reg-iso-plain"), "{:?}", region_warnings());
    assert!(!warned("reg-iso-rich"), "{:?}", region_warnings());
    assert!(!warned("reg-iso-rtl"), "{:?}", region_warnings());
}

#[test]
fn region_verify_reports_changed_isolate_span_and_literal_marks() {
    let _verify = super::verify::guard_region_verify(MemoVerifyMode::WARN);
    let step = Cell::new(0u8);

    let cases: &[(&str, fn(u8) -> crate::El)] = &[
        ("reg-iso-diff-range", |s| {
            let r = if s == 0 { 4..7 } else { 0..3 };
            text("Run npm now").isolate(r, Direction::Ltr)
        }),
        ("reg-iso-diff-dir", |s| {
            let d = if s == 0 { Direction::Ltr } else { Direction::Rtl };
            text("Run npm now").isolate(4..7, d)
        }),
        ("reg-iso-diff-dir-auto", |s| {
            let d = if s == 0 { Direction::Ltr } else { Direction::Auto };
            text("Run npm now").isolate(4..7, d)
        }),
        ("reg-iso-diff-removed", |s| {
            if s == 0 {
                text("Run npm now").isolate(4..7, Direction::Ltr)
            } else {
                text("Run npm now")
            }
        }),
        ("reg-iso-diff-added", |s| {
            if s == 0 {
                text("Run npm now")
            } else {
                text("Run npm now").isolate(4..7, Direction::Ltr)
            }
        }),
        ("reg-iso-diff-text", |s| {
            let body = if s == 0 { "Run npm now" } else { "Run npx now" };
            text(body).isolate(4..7, Direction::Ltr)
        }),
        ("reg-iso-diff-span-range", |s| {
            let sp = if s == 0 { Span::new(4, 7).bold() } else { Span::new(0, 3).bold() };
            rich("Run npm now", vec![sp]).isolate(4..7, Direction::Ltr)
        }),
        ("reg-iso-diff-span-style", |s| {
            let sp = if s == 0 { Span::new(4, 7).bold() } else { Span::new(4, 7).italic() };
            rich("Run npm now", vec![sp]).isolate(4..7, Direction::Ltr)
        }),
        ("reg-iso-diff-literal", |s| {
            if s == 0 {
                text("Run npm now").isolate(4..7, Direction::Ltr)
            } else {
                text("Run \u{2066}npm\u{2069} now").uncopied(4..7).uncopied(10..13)
            }
        }),
    ];

    for &(id, build) in cases {
        let mut cache = MemoCache::default();
        step.set(0);
        let guard = scope(cache);
        let _ = region(id, || build(step.get()));
        cache = guard.finish().0;

        step.set(1);
        let guard = scope(cache);
        let _ = region(id, || build(step.get()));
        let _ = guard.finish();

        assert!(warned(id), "expected stale-region warning for {id}");
    }
}

#[test]
fn print_el_handles_secure_redacted_and_oob_isolates() {
    // Unsealed isolate inside `.secure()` matches itself and rejects direction drift.
    let sec_fresh = || col().secure().child(text("Run npm now").isolate(4..7, Direction::Ltr));
    let (sec_built, _) = Built::new(sec_fresh(), 1.0, false, None);
    assert_eq!(snapshot(&sec_built.placeholder(None)), snapshot(&sec_fresh()));
    let sec_rtl = col().secure().child(text("Run npm now").isolate(4..7, Direction::Rtl));
    assert_ne!(snapshot(&sec_built.placeholder(None)), snapshot(&sec_rtl));

    // Nested memo sealed outside `.secure()` matches a fresh unsealed isolate inside `.secure()`.
    let (inner_built, _) = Built::new(text("Run npm now").isolate(4..7, Direction::Ltr), 1.0, false, None);
    let wrapped = col().secure().child(inner_built.placeholder(None));
    assert_eq!(snapshot(&wrapped), snapshot(&sec_fresh()));

    // Redacted text omits secret content and span/isolate byte ranges.
    let secret = rich("top-secret-value", vec![Span::new(4, 10).bold()])
        .isolate(4..10, Direction::Ltr)
        .secure();
    let lines = snapshot(&secret);
    assert_eq!(lines.len(), 1);
    assert!(!lines[0].contains("top-secret-value"), "{lines:?}");
    assert!(!lines[0].contains("Ltr"), "{lines:?}");
    assert!(!lines[0].contains("start: 4"), "{lines:?}");
    assert!(lines[0].contains("[redacted]"), "{lines:?}");

    // OOB-only `cold.isolates` stays unsealed and does not false-positive.
    let make_oob = || {
        let mut e = text("hi");
        e.text.as_mut().unwrap().cold.isolates = Some(Box::new(vec![(0, 99, Direction::Ltr)]));
        e
    };
    let (oob_built, _) = Built::new(make_oob(), 1.0, false, None);
    assert_eq!(snapshot(&oob_built.placeholder(None)), snapshot(&make_oob()));
}
