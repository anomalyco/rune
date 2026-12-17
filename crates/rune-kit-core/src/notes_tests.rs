use rune::{Cx, Env, Runtime, col};

use super::{Note, Piece, cut};
use crate::Kit;

const SAMPLE_NOTE: &str = "\
Lead summary line.

> [!note]
> Attention callout paragraph.

```facts
Latency: {verified} 11.9 ms
Mode: `Rgba16Float`
```

```compare
Before: Software rasterized overlay loop.
After: Single-pass GPU uber-quad exposure.
```

```steps
{built} Shared shutter pass · verified
{proposed} Live preview window
```

```size
app +120 −30 · tests +45 −0 · 4 files
```

```rust title=\"shutter.rs\" {2-3}
fn add_sample(c: Vec4, w: f32) -> Vec4 {
+   c * w
}
```";

#[test]
fn cut_extracts_all_structured_note_blocks() {
    let pieces = cut(SAMPLE_NOTE);
    assert_eq!(pieces.len(), 7);
    assert!(matches!(&pieces[0], Piece::Markdown(s) if s.contains("Lead summary")));
    assert!(matches!(&pieces[1], Piece::Callout { label: None, body } if body.contains("Attention")));
    assert!(matches!(&pieces[2], Piece::Facts(rows) if rows.len() == 2));
    assert!(matches!(&pieces[3], Piece::Compare(sides) if sides.len() == 2));
    assert!(matches!(&pieces[4], Piece::Steps(steps) if steps.len() == 2 && steps[0].status == "built"));
    assert!(matches!(&pieces[5], Piece::Size(sz) if sz.parts.len() == 2 && sz.files.as_deref() == Some("4 files")));
    assert!(matches!(
        &pieces[6],
        Piece::CodeFence { title: Some(t), marks, .. } if t == "shutter.rs" && marks.len() == 1 && marks[0] == (2..=3)
    ));
}

#[test]
fn note_mounts_and_lays_out_all_primitives_headlessly() {
    let mut rt = Runtime::new(
        SAMPLE_NOTE,
        |src: &&str, _: &mut Cx<&str>| {
            let k = Kit::neutral(true);
            col().w(600.0).padding(16.0).child(Note::new(src).key("doc").build(&k))
        },
        (640.0, 900.0),
        Env::new(true, 2.0),
    );
    rt.frame(0.0);
    for idx in 0..7 {
        let key = format!("doc/p{idx}");
        let ([_, _, w, h], opacity) = rt.presented(&key).unwrap_or_else(|| panic!("missing piece {key}"));
        assert!(w > 100.0 && h > 10.0, "{key} has empty bounds {w}x{h}");
        assert_eq!(opacity, 1.0);
    }
}

#[test]
fn note_gap_parse_grouped_and_draw_size_guard_invalid_and_extreme_values() {
    use super::{SizeBar, draw_size, parse_grouped};

    for bad in [f32::NAN, f32::INFINITY, f32::NEG_INFINITY] {
        assert_eq!(Note::new("").gap(bad).gap, 12.0);
    }
    assert_eq!(Note::new("").gap(-8.0).gap, 0.0);
    assert_eq!(Note::new("").gap(20.0).gap, 20.0);

    assert_eq!(parse_grouped("0"), 0);
    assert_eq!(parse_grouped("1,234,567"), 1_234_567);
    for invalid in ["+5", "-5", ",+5", ",-5", "", ",", "abc"] {
        assert_eq!(parse_grouped(invalid), 0, "expected 0 for {invalid:?}");
    }
    assert_eq!(parse_grouped("9,223,372,036,854,775,808"), i64::MAX);
    assert_eq!(parse_grouped("18,446,744,073,709,551,615"), i64::MAX);
    assert_eq!(parse_grouped("99,999,999,999,999,999,999"), i64::MAX);

    let pieces = cut("```size\napp +-5 −-3 · tests ++9 −+2 · 1 file\n```");
    assert_eq!(
        pieces,
        vec![Piece::Size(SizeBar {
            parts: vec![("app".to_owned(), 0, 0), ("tests".to_owned(), 0, 0)],
            files: Some("1 file".to_owned()),
        })]
    );

    let mut rt = Runtime::new(
        (),
        |_: &(), _: &mut Cx<()>| {
            let k = Kit::neutral(true);
            let extreme = SizeBar {
                parts: vec![
                    ("app".to_owned(), i64::MAX, i64::MAX),
                    ("tests".to_owned(), i64::MIN, i64::MIN),
                    ("docs".to_owned(), i64::MAX, 0),
                ],
                files: None,
            };
            let many = SizeBar {
                parts: (0..12).map(|i| (format!("p{i}"), 1, 0)).collect(),
                files: None,
            };
            col().w(400.0).child(draw_size("sz", &extreme, &k)).child(draw_size("many", &many, &k))
        },
        (400.0, 240.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    let blocks: Vec<_> =
        rt.elements().into_iter().filter(|e| e.key.as_deref().is_some_and(|k| k.starts_with("b-"))).collect();
    assert!(!blocks.is_empty());
    assert!(blocks.iter().all(|b| b.rect.iter().all(|x| x.is_finite())));
}
