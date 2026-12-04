use parley::PositionedLayoutItem;

use crate::layout::rich::TextInput;
use crate::{Alignment, Flow, TextDir, TextStyle, TextSystem};

const PROSE: &str = "Locking lines while text streams in loses most of total-fit's advantage. Justification needs the whole paragraph, so finished text sets each paragraph with total-fit, and streaming text holds each paragraph until it ends, then reveals it line by line in its final positions. Nothing ever moves; the cost is a second or so of delay per paragraph.";

fn body() -> TextStyle {
    TextStyle::new(14.5, 400.0).lh(22.0)
}

fn input<'a>(text: &'a str, no_wrap: &'a [(u32, u32)], total_fit: bool) -> TextInput<'a> {
    TextInput { no_wrap_ranges: no_wrap, total_fit, dir: TextDir::Fixed(Flow::Ltr), ..TextInput::plain(text, &[], body()) }
}

/// Each line's text, where its ink ends (x past its last non-space cluster) and its spaces'
/// advances, as drawn.
fn lines(layout: &parley::Layout<crate::Ink>, text: &str) -> Vec<(String, f32, Vec<f32>)> {
    layout
        .lines()
        .map(|line| {
            let (mut end, mut spaces, mut read) = (0.0f32, Vec::new(), None);
            for item in line.items() {
                if let PositionedLayoutItem::GlyphRun(g) = item {
                    // Each piece of a run split by style hands back the whole run.
                    let range = g.run().text_range();
                    if read.replace(range.clone()) == Some(range) {
                        continue;
                    }
                    let mut x = g.offset();
                    for c in g.run().visual_clusters() {
                        if c.is_space_or_nbsp() {
                            spaces.push(c.advance());
                        } else {
                            end = x + c.advance();
                        }
                        x += c.advance();
                    }
                }
            }
            (text[line.text_range()].trim_end().to_owned(), end, spaces)
        })
        .collect()
}

fn natural_space(ts: &mut TextSystem) -> f32 {
    let l = ts.layout_for_spec(&input("a b", &[], false), 1.0, None, Alignment::Start);
    lines(&l, "a b")[0].2[0]
}

#[test]
fn every_line_but_the_last_ends_flush_and_the_last_keeps_natural_spaces() {
    let mut ts = TextSystem::default();
    let space = natural_space(&mut ts);
    for width in [240.0, 320.0, 420.0, 560.0] {
        let layout = ts.layout_for_spec(&input(PROSE, &[], true), 1.0, Some(width), Alignment::Justify);
        let set = lines(&layout, PROSE);
        assert!(set.len() > 2, "{width}: {set:?}");
        for (i, (words, end, spaces)) in set.iter().enumerate() {
            if i + 1 < set.len() {
                assert!((end - width).abs() < 0.6, "{width} line {i} {words:?} ends at {end}");
                // Within Justice's limits: a quarter narrower, or (relaxed) wider.
                assert!(spaces[..spaces.len() - 1].iter().all(|s| *s >= space * 0.75 - 0.05), "{width} line {i}: {spaces:?} vs {space}");
            } else {
                assert!(*end < width, "the last line stays ragged");
                assert!(spaces.iter().all(|s| (s - space).abs() < 0.05), "{width} last line {words:?}: {spaces:?} vs {space}");
            }
        }
        assert_eq!(set.iter().map(|l| l.0.as_str()).collect::<Vec<_>>().join(" "), PROSE);
    }
}

#[test]
fn total_fit_spaces_lines_more_evenly_than_greedy_justification() {
    let mut ts = TextSystem::default();
    let space = natural_space(&mut ts);
    let worst = |layout: &parley::Layout<crate::Ink>| {
        let set = lines(layout, PROSE);
        set[..set.len() - 1].iter().flat_map(|l| l.2[..l.2.len().saturating_sub(1)].to_vec()).map(|s| s / space).fold(0.0f32, f32::max)
    };
    let (mut fit, mut greedy) = (0.0f32, 0.0f32);
    for width in [260.0, 300.0, 340.0, 380.0, 420.0] {
        fit = fit.max(worst(&ts.layout_for_spec(&input(PROSE, &[], true), 1.0, Some(width), Alignment::Justify)));
        greedy = greedy.max(worst(&ts.layout_for_spec(&input(PROSE, &[], false), 1.0, Some(width), Alignment::Justify)));
    }
    assert!(fit < greedy, "widest space: total-fit {fit}, greedy {greedy}");
}

#[test]
fn no_wrap_ranges_never_break_and_a_cursor_lands_where_the_glyphs_are() {
    let mut ts = TextSystem::default();
    let code = "bun run check";
    let at = PROSE.find("whole paragraph").unwrap();
    let text = format!("{}{code} {}", &PROSE[..at], &PROSE[at..]);
    let range = [(at as u32, (at + code.len()) as u32)];
    for width in [200.0, 230.0, 260.0, 290.0, 320.0] {
        let layout = ts.layout_for_spec(&input(&text, &range, true), 1.0, Some(width), Alignment::Justify);
        for line in layout.lines() {
            let r = line.text_range();
            assert!(!(r.start > at && r.start < at + code.len()), "{width}: a line starts inside the code");
        }
        // Parley places the cursor from the same justified advances it draws.
        let byte = text.find("paragraph,").unwrap();
        let cursor = parley::Cursor::from_byte_index(&layout, byte, parley::Affinity::Downstream);
        let x = cursor.geometry(&layout, 1.0).x0 as f32;
        let back = parley::Cursor::from_point(&layout, x + 1.0, cursor.geometry(&layout, 1.0).y0 as f32 + 2.0);
        assert_eq!(back.index(), byte, "{width}");
    }
}

#[test]
fn ineligible_or_unasked_text_justifies_as_before() {
    let mut ts = TextSystem::default();
    let greedy = ts.layout_for_spec(&input(PROSE, &[], false), 1.0, Some(300.0), Alignment::Justify);
    let mono = TextInput { style: TextStyle { family: rune_core::tok::Family::Mono, ..body() }, ..input(PROSE, &[], true) };
    let left = ts.layout_for_spec(&input(PROSE, &[], true), 1.0, Some(300.0), Alignment::Start);
    let greedy_left = ts.layout_for_spec(&input(PROSE, &[], false), 1.0, Some(300.0), Alignment::Start);
    assert_eq!(lines(&left, PROSE), lines(&greedy_left, PROSE), "only justified text sets total-fit");
    let mono_fit = ts.layout_for_spec(&mono, 1.0, Some(300.0), Alignment::Justify);
    let mono_greedy = ts.layout_for_spec(&TextInput { total_fit: false, ..mono }, 1.0, Some(300.0), Alignment::Justify);
    assert_eq!(lines(&mono_fit, PROSE), lines(&mono_greedy, PROSE), "monospace keeps greedy lines");
    assert!(lines(&greedy, PROSE).len() > 2);
}

#[test]
fn hard_breaks_solve_each_paragraph_apart() {
    let mut ts = TextSystem::default();
    let text = format!("{PROSE}\n{PROSE}");
    let layout = ts.layout_for_spec(&input(&text, &[], true), 1.0, Some(320.0), Alignment::Justify);
    let set = lines(&layout, &text);
    let half = set.len() / 2;
    assert_eq!(set[..half], set[half..], "the same words set the same way after a hard break");
}
/// A resize's cost, shaped once and broken again at each width: total-fit against greedy.
/// `cargo test -p rune-text --release justify_tests::rebreak_cost -- --ignored --nocapture`.
#[test]
#[ignore]
#[allow(clippy::disallowed_methods, reason = "a wall-clock benchmark, run by hand")]
fn rebreak_cost() {
    let mut ts = TextSystem::default();
    let long = [PROSE; 3].join(" ");
    for total_fit in [false, true] {
        let spec = input(&long, &[], total_fit);
        let _ = ts.layout_for_spec(&spec, 1.0, Some(400.0), Alignment::Justify);
        let widths: Vec<f32> = (0..200).map(|i| 300.0 + (i % 50) as f32 * 7.0 + 0.5 * (i / 50) as f32).collect();
        let start = std::time::Instant::now();
        for &w in &widths {
            std::hint::black_box(ts.layout_for_spec(&spec, 1.0, Some(w), Alignment::Justify));
        }
        let us = start.elapsed().as_secs_f64() * 1e6 / widths.len() as f64;
        println!("{} words, total_fit {total_fit}: {us:.1} µs per re-break", long.split(' ').count());
    }
}
/// A link split from its run by style, with an icon before it, and a long unbreakable code
/// path: each run reads once, and a short last line never buys a ruinously loose paragraph.
#[test]
fn styled_links_and_long_code_paths_keep_lines_within_reach() {
    use crate::{BareIcon, PillChip};
    let mut ts = TextSystem::default();
    let space = natural_space(&mut ts);
    let text = "Finished replies are set with total fit straight away, inline code like \u{202f}\u{202f}crates/rune-justify/src/solve.rs\u{202f}\u{202f} and links such as the design notes kept whole.";
    let code = text.find('\u{202f}').unwrap();
    let code_end = text.find(" and links").unwrap();
    let link = text.find("the design").unwrap();
    let link_end = link + "the design notes".len();
    let pills = [PillChip { start: link as u32, end: link_end as u32, icon: None, icon_anim_rate: None, icon_playback: None, image: None, bg: None, fg: None, ring: None, radius: None, pad_x: None, margin_x: None, bare: Some(Box::new(BareIcon { size: 14.0, gap: 4.0, radius: 0.0, image: None, replace: None, label: None, help: None })) }];
    let no_wrap = [(code as u32, code_end as u32), (link as u32, link_end as u32)];
    for pill in [false, true] {
        let spec = TextInput { pills: if pill { &pills } else { &[] }, ..input(text, &no_wrap, true) };
        let layout = ts.layout_for_spec(&spec, 1.0, Some(505.0), Alignment::Justify);
        let set = lines(&layout, text);
        for (i, (words, end, spaces)) in set.iter().enumerate() {
            assert!(*end <= 505.6, "pill {pill} line {i} {words:?} ends at {end}");
            let widest = spaces.iter().copied().fold(0.0f32, f32::max);
            assert!(widest < space * 2.5, "pill {pill} line {i} {words:?}: {spaces:?} vs {space}");
            if i + 1 == set.len() {
                assert!(spaces.iter().all(|s| (s - space).abs() < 0.05), "pill {pill} last line {words:?}: {spaces:?}");
            }
        }
    }
}
