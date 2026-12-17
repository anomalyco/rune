use crate::text::TextHighlight;
use crate::{Color, Link, Span, TextEdit, TextStyle, col, el, rich, text, text_input};

fn matches(query: &'static str) -> impl FnMut(&str) -> Vec<TextHighlight> {
    move |s: &str| s.match_indices(query).map(|(at, m)| TextHighlight::new(at..at + m.len(), Color::WHITE)).collect()
}

fn ranges(e: &crate::El) -> Vec<(u32, u32)> {
    e.text.as_ref().map_or_else(Vec::new, |t| t.cold.highlights.iter().map(|h| (h.start, h.end)).collect())
}

#[test]
fn highlights_matches_in_nested_text_and_rich_runs() {
    let page = col()
        .child(text("dark mode"))
        .child(el().child(rich("follow the dark setting, dark", vec![Span::new(0, 6).weight(600.0)]).link(Link::new(11..15, "dark"))))
        .child(text("light"))
        .highlight_texts(matches("dark"));
    assert_eq!(ranges(&page.children[0]), vec![(0, 4)]);
    assert_eq!(ranges(&page.children[1].children[0]), vec![(11, 15), (25, 29)]);
    assert!(ranges(&page.children[2]).is_empty());
}

#[test]
fn skips_fields_secure_text_and_ranges_that_do_not_fit() {
    let mut seen = Vec::new();
    let page = col()
        .child(text("secret dark").secure())
        .child(text_input(&TextEdit::new("dark field"), TextStyle::new(14.0, 400.0)))
        .child(text("é dark"))
        .highlight_texts(|s| {
            seen.push(s.to_owned());
            [TextHighlight::new(1..2, Color::WHITE), TextHighlight::new(3..7, Color::WHITE), TextHighlight::new(3..99, Color::WHITE), TextHighlight::new(4..4, Color::WHITE)]
        });
    assert_eq!(seen, vec!["é dark".to_owned()]);
    assert!(ranges(&page.children[0]).is_empty());
    assert!(ranges(&page.children[1]).is_empty());
    assert_eq!(ranges(&page.children[2]), vec![(3, 7)]);
}

#[test]
fn caret_differs_from_empty_range_and_display_ranges_clamp_boundaries() {
    assert!(!TextHighlight::new(4..4, Color::WHITE).is_caret());
    assert!(TextHighlight::caret(4, Color::WHITE).is_caret());
    let moved = TextHighlight::new(1..2, Color::WHITE).with_range(3..7);
    assert_eq!((moved.range(), moved.authored_range()), (3..7, 3..7));

    let page = text("é dark").highlight_texts(|_| [
        TextHighlight::new(4..4, Color::WHITE),
        TextHighlight::caret(1, Color::WHITE),
        TextHighlight::caret(4, Color::WHITE),
        TextHighlight::caret(99, Color::WHITE),
    ]);
    assert_eq!(ranges(&page), vec![(4, 4)]);

    let collect = |edit: &TextEdit, start: usize, end: usize| {
        let map = edit.display_map();
        let mut streamed = Vec::new();
        edit.for_each_display_range_in(&map, start, end, |s, e| streamed.push((s, e)));
        assert_eq!(edit.map_range_to_display(start, end), streamed);
        streamed
    };
    let plain = TextEdit::new("é dark");
    assert!(collect(&plain, 0, 1).is_empty());
    assert_eq!(collect(&plain, 1, 99), vec![(0, 7)]);
    assert!(collect(&plain, 99, 120).is_empty());
    assert!(collect(&plain, 5, 2).is_empty());
    assert!(collect(&TextEdit::new("é dark").secure(), 0, 7).is_empty());
    assert_eq!(collect(&TextEdit::new("é dark").secure().revealed(true), 1, 99), vec![(0, 7)]);
}
