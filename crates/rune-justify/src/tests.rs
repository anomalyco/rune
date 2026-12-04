//! Justice's own oracle tests, ported: every solve must match the exhaustive optimum over all
//! partitions, computed here with no pruning, prefix sums or dynamic programming.

use super::*;

/// Justice's test measure: a space is 4 px, anything else 8 px.
fn measure(text: &str) -> f64 {
    text.chars().map(|c| if c == ' ' { 4.0 } else { 8.0 }).sum()
}

const SUFFIX: &str = ".,;:!?…’”'\"";
const QUOTE: &str = "“‘\"'«‹";

fn words(text: &str) -> Vec<&str> {
    text.split_ascii_whitespace().collect()
}

fn line_text(p: &[&str], l: &Line) -> String {
    p[l.start..l.end].join(" ")
}

struct Lcg(u32);

impl Lcg {
    fn next(&mut self) -> f64 {
        self.0 = self.0.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
        f64::from(self.0) / 4_294_967_296.0
    }
    fn below(&mut self, n: usize) -> usize {
        (self.next() * n as f64) as usize
    }
}

#[allow(clippy::too_many_arguments)]
fn visit(w: &[&str], p: &Paragraph, widths: &[f64], o: &Options, emergency: bool, count: Option<usize>, start: usize, total: f64, previous: u8, line: usize, best: &mut f64) {
    if start == w.len() {
        if count.is_none_or(|c| c == line) {
            *best = best.min(total);
        }
        return;
    }
    let width = widths[line.min(widths.len() - 1)];
    for end in start + 1..=w.len() {
        let text = w[start..end].join(" ");
        let natural = measure(&text);
        let suffix = &text[text.trim_end_matches(|c| SUFFIX.contains(c)).len()..];
        let quote = text.chars().next().filter(|c| QUOTE.contains(*c)).map(String::from).unwrap_or_default();
        let opening = match &p.start_protrusions {
            Some(s) => s[start] * o.protrusion,
            None => measure(&quote) * o.opening,
        };
        let target = width + (measure(suffix) * o.hanging).max(p.end_protrusions.as_ref().map_or(0.0, |e| e[end - 1]) * o.protrusion) + opening;
        let delta = if end == w.len() && natural <= target { 0.0 } else { target - natural };
        let gaps = (end - start - 1) as f64;
        let chars = text.chars().count() as f64;
        let capacity = gaps * p.space * if delta < 0.0 { o.shrink } else { o.stretch } + chars * o.tracking;
        let ratio = if capacity != 0.0 { (delta.abs() / capacity).min(1.0) } else { 0.0 };
        let signed = if capacity != 0.0 { delta / capacity } else if delta == 0.0 { 0.0 } else { delta.signum() * f64::INFINITY };
        let fitness: u8 = if signed < -0.5 { 0 } else if signed <= 0.5 { 1 } else if signed <= 1.0 { 2 } else { 3 };
        let sgn = if delta > 0.0 { 1.0 } else if delta < 0.0 { -1.0 } else { 0.0 };
        let mut residual = delta - sgn * ratio * capacity;
        let mut cost = 1.0 + 100.0 * ratio.powi(3);
        if o.mode == Mode::Balanced {
            cost = 1.0 + 100.0 * (ratio + residual.abs() / capacity.max(gaps * p.space).max(p.space)).powi(3);
            if gaps > 0.0 {
                let before = sgn * ratio * p.space * if delta < 0.0 { o.shrink } else { o.stretch };
                let after = (-p.space * o.shrink).max(before + residual / gaps);
                residual -= (after - before) * gaps;
            }
        }
        if emergency && delta > 0.0 {
            let extra = (width * o.emergency_stretch).min(gaps * p.space);
            cost = 1.0 + 100.0 * (delta / p.space.max(capacity + extra)).powi(3);
        }
        if o.mode == Mode::Balanced && o.emergency_stretch > 0.0 && !emergency && (delta > capacity * 2f64.cbrt() + 0.01 || residual.abs() > 0.01) {
            continue;
        }
        if delta < 0.0 {
            cost = 1.0 + (cost - 1.0) * o.compression_penalty;
        }
        if residual.abs() > 0.01 {
            cost += if o.mode == Mode::Balanced && residual < 0.0 { 1e6 + 1e4 * residual * residual } else { 10000.0 + 100.0 * residual * residual };
        }
        if end == w.len() && start > 0 {
            let deficit = (width * o.last_line - natural).max(0.0);
            let flex = gaps * p.space * o.stretch + chars * o.tracking;
            cost += match o.ending {
                Ending::Soft => o.widow_penalty * (deficit / width).powi(2),
                Ending::Fit => o.widow_penalty / 300.0 * (100.0 * (deficit / p.space.max(flex)).powi(3)).min(10000.0),
            };
        }
        if start > 0 && (fitness as i32 - previous as i32).abs() > 1 {
            cost += o.adjacent_penalty;
        }
        visit(w, p, widths, o, emergency, count, end, total + cost, fitness, line + 1, best);
    }
}

fn exhaustive(w: &[&str], p: &Paragraph, widths: &[f64], o: &Options, count: Option<usize>) -> f64 {
    let mut best = f64::INFINITY;
    visit(w, p, widths, o, false, count, 0, 0.0, 1, 0, &mut best);
    if best == f64::INFINITY {
        visit(w, p, widths, o, true, count, 0, 0.0, 1, 0, &mut best);
    }
    best
}

fn close(a: f64, b: f64, what: &str) {
    assert!((a - b).abs() < 5e-6 * a.abs().max(1.0), "{what}: {a} != {b}");
}

fn random_text(r: &mut Lcg, min: usize, spread: usize, longest: usize, quotes: bool, ends: &[&str]) -> String {
    let n = min + r.below(spread);
    (0..n)
        .map(|_| {
            let quote = if quotes && r.next() < 0.2 { "“" } else { "" };
            let word = "w".repeat(1 + r.below(longest));
            let end = ends[r.below(ends.len())];
            format!("{quote}{word}{end}")
        })
        .collect::<Vec<_>>()
        .join(" ")
}

#[test]
fn matches_the_exhaustive_optimum_across_widths_limits_and_impossible_fits() {
    let mut r = Lcg(42);
    for i in 0..500 {
        let text = random_text(&mut r, 2, 8, 14, true, &["", "", ".", ",", ".”"]);
        let w = words(&text);
        let mut p = Paragraph::from_text(&text, measure);
        if i % 3 == 0 {
            p.set_protrusions((0..w.len()).map(|k| (k % 3) as f64 * 1.7).collect(), (0..w.len()).map(|k| (k % 2) as f64 * 2.1).collect());
        }
        let width = 20.0 + r.below(300) as f64;
        let o = Options {
            mode: Mode::Strict,
            ending: if i % 2 == 1 { Ending::Soft } else { Ending::Fit },
            emergency_stretch: if i % 3 != 0 { r.next() * 0.2 } else { 0.0 },
            opening: r.next(),
            stretch: r.next() * 2.0,
            shrink: r.next(),
            tracking: if i % 10 == 0 { 10.0 } else { r.next() },
            compression_penalty: r.next() * 4.0,
            hanging: r.next(),
            last_line: r.next(),
            widow_penalty: r.next() * 3000.0,
            ..Options::default()
        };
        for mode in [Mode::Strict, Mode::Balanced] {
            let o = Options { mode, ..o };
            let result = solve(&p, &[width], &o).unwrap();
            close(result.cost, exhaustive(&w, &p, &[width], &o, None), &format!("case {i} {mode:?}"));
            assert_eq!(result.lines.iter().map(|l| line_text(&w, l)).collect::<Vec<_>>().join(" "), text);
            for l in &result.lines {
                assert!(l.tracking.abs() <= o.tracking + 1e-9);
                assert!(l.word_spacing >= -p.space() * o.shrink - 1e-9);
                if mode == Mode::Strict {
                    assert!(l.word_spacing <= p.space() * o.stretch + 1e-9);
                }
                if !l.last || l.natural > width + l.hanging + l.opening {
                    close(l.set_width(&p) + l.residual, width + l.hanging + l.opening, "fills the measure");
                }
                if mode == Mode::Balanced && !l.last && l.end - l.start > 1 {
                    assert!(l.residual <= 1e-9, "a balanced line with spaces never underfills");
                }
            }
        }
    }
}

#[test]
fn matches_the_exhaustive_optimum_for_per_line_measures() {
    let mut r = Lcg(7);
    for i in 0..200 {
        let text = random_text(&mut r, 3, 8, 12, true, &["", "", ".", ","]);
        let w = words(&text);
        let p = Paragraph::from_text(&text, measure);
        let widths: Vec<f64> = (0..1 + r.below(4)).map(|_| 30.0 + r.below(200) as f64).collect();
        let o = Options {
            mode: if i % 2 == 1 { Mode::Strict } else { Mode::Balanced },
            emergency_stretch: if i % 3 != 0 { r.next() * 0.2 } else { 0.0 },
            stretch: r.next() * 2.0,
            shrink: r.next(),
            tracking: r.next(),
            opening: r.next(),
            hanging: r.next(),
            last_line: r.next(),
            widow_penalty: r.next() * 2000.0,
            adjacent_penalty: if i % 4 != 0 { 100.0 } else { 0.0 },
            ..Options::default()
        };
        let result = solve(&p, &widths, &o).unwrap();
        close(result.cost, exhaustive(&w, &p, &widths, &o, None), &format!("case {i}"));
        for (k, l) in result.lines.iter().enumerate() {
            assert_eq!(l.width, widths[k.min(widths.len() - 1)]);
        }
    }
}

#[test]
fn finds_the_exhaustive_optimum_with_exactly_the_requested_line_count() {
    let mut r = Lcg(11);
    for i in 0..300 {
        let text = random_text(&mut r, 2, 8, 12, false, &["", "", ".", ","]);
        let w = words(&text);
        let p = Paragraph::from_text(&text, measure);
        let widths: Vec<f64> = if i % 3 != 0 { vec![30.0 + r.below(250) as f64] } else { (0..1 + r.below(3)).map(|_| 30.0 + r.below(200) as f64).collect() };
        let count = 1 + r.below(w.len());
        let o = Options {
            mode: if i % 2 == 1 { Mode::Strict } else { Mode::Balanced },
            emergency_stretch: if i % 4 != 0 { r.next() * 0.2 } else { 0.0 },
            stretch: r.next() * 2.0,
            shrink: r.next(),
            tracking: r.next(),
            last_line: r.next(),
            adjacent_penalty: if i % 5 != 0 { 100.0 } else { 0.0 },
            ..Options::default()
        };
        let result = solve(&p, &widths, &Options { lines: Some(LineCount::Exactly(count)), ..o }).unwrap();
        assert_eq!(result.lines.len(), count, "case {i}");
        close(result.cost, exhaustive(&w, &p, &widths, &o, Some(count)), &format!("case {i}"));
    }
}

#[test]
fn keeps_the_ragged_line_count() {
    let text = "Justice picks every break in a paragraph together, so a justified paragraph can need fewer lines than the same text set ragged, which moves everything below it on the page.";
    let p = Paragraph::from_text(text, measure);
    let w = words(text);
    let o = Options { tracking: 0.0, ..Options::default() };
    let width = 320.0;
    let free = solve(&p, &[width], &o).unwrap();
    let ragged = solve(&p, &[width], &Options { lines: Some(LineCount::Ragged), ..o }).unwrap();
    let mut count = 0;
    let mut start = 0;
    while start < w.len() {
        let mut end = start + 1;
        while end < w.len() && measure(&w[start..=end].join(" ")) <= width {
            end += 1;
        }
        count += 1;
        start = end;
    }
    assert_eq!(free.lines.len(), count - 1);
    assert_eq!(ragged.lines.len(), count);
    assert_eq!(solve(&p, &[width], &Options { lines: Some(LineCount::Exactly(count)), ..o }).unwrap().lines, ragged.lines);
    for l in &ragged.lines[..count - 1] {
        assert_eq!(l.residual, 0.0);
        close(l.set_width(&p), width + l.hanging + l.opening, "flush");
    }
    assert_eq!(solve(&p, &[width], &Options { lines: Some(LineCount::Exactly(1000)), ..Options::default() }).unwrap(), solve(&p, &[width], &Options::default()).unwrap());
}

#[test]
fn finishes_loose_lines_and_modest_overflow_without_stretching_ragged_endings() {
    let o = Options { tracking: 0.0, ..Options::default() };
    let p = Paragraph::from_text("aaa bbb ccccccc", measure);
    let strict = solve(&p, &[70.0], &Options { mode: Mode::Strict, ..o }).unwrap();
    let balanced = solve(&p, &[70.0], &o).unwrap();
    assert!(strict.lines[0].residual > 0.0);
    assert_eq!(balanced.lines[0].residual, 0.0);
    assert!(balanced.lines[0].relaxed);
    assert_eq!(balanced.lines.last().unwrap().word_spacing, 0.0);
    let tight = Paragraph::from_text("aaa bbb", measure);
    assert_eq!(solve(&tight, &[50.0], &Options { mode: Mode::Strict, ..o }).unwrap().lines[0].residual, -1.0);
    let finished = solve(&tight, &[50.0], &Options { shrink: 0.5, ..o }).unwrap().lines[0];
    assert_eq!(finished.word_spacing, -2.0);
    assert_eq!(finished.residual, 0.0);
}

#[test]
fn reports_unavoidable_overflow_without_losing_a_word() {
    let text = "tiny extraordinarilylongword tiny";
    let p = Paragraph::from_text(text, measure);
    let result = solve(&p, &[40.0], &Options { tracking: 0.0, ..Options::default() }).unwrap();
    assert!(result.lines.iter().any(|l| l.residual < 0.0));
    assert_eq!(result.lines.iter().map(|l| line_text(&words(text), l)).collect::<Vec<_>>().join(" "), text);
}

#[test]
fn hangs_a_measured_period() {
    let p = Paragraph::from_text("word.", measure);
    let at = |hanging| solve(&p, &[32.0], &Options { tracking: 0.0, hanging, ..Options::default() }).unwrap().lines[0];
    assert_eq!([at(0.0).residual, at(0.5).residual, at(1.0).residual], [-8.0, -4.0, 0.0]);
    assert_eq!(at(1.0).hanging, 8.0);
}

#[test]
fn spaces_inside_a_word_take_the_line_spacing_but_never_break() {
    // "run `a b` now": the code's space can't break, yet it stretches with the line's.
    let mut p = Paragraph::new(4.0);
    for (i, (width, inner)) in [(24.0, 0), (20.0, 1), (24.0, 0), (24.0, 0)].into_iter().enumerate() {
        if i > 0 {
            p.push_gap(4.0, 1);
        }
        p.push_word(width, width / 8.0, inner);
    }
    let o = Options { tracking: 0.0, ..Options::default() };
    let result = solve(&p, &[80.0], &o).unwrap();
    let first = result.lines[0];
    assert_eq!((first.start, first.end), (0, 3));
    assert_eq!(p.opportunities(0, 3), 3.0);
    close(first.set_width(&p), 80.0, "flush with the inner space stretched");
}

#[test]
fn handles_empty_paragraphs_and_rejects_invalid_input() {
    let p = Paragraph::from_text(" \n\t", measure);
    assert_eq!(solve(&p, &[100.0], &Options::default()).unwrap(), Layout::default());
    for width in [0.0, -1.0, f64::INFINITY, f64::NAN] {
        assert_eq!(solve(&p, &[width], &Options::default()), Err(Invalid::Measure));
    }
    assert_eq!(solve(&p, &[], &Options::default()), Err(Invalid::Measure));
    assert_eq!(solve(&p, &[100.0], &Options { shrink: 2.0, ..Options::default() }), Err(Invalid::Policy));
    assert_eq!(solve(&p, &[100.0], &Options { tracking: -1.0, ..Options::default() }), Err(Invalid::Policy));
    assert_eq!(solve(&p, &[100.0], &Options { lines: Some(LineCount::Exactly(0)), ..Options::default() }), Err(Invalid::LineCount));
}
/// Solve cost on long paragraphs: `cargo test -p rune-justify --release -- --ignored --nocapture`.
#[test]
#[ignore]
#[allow(clippy::disallowed_methods, reason = "a wall-clock benchmark, run by hand")]
fn solve_cost() {
    // Inter-like advances at 14.5 px: narrow letters, wide letters, a 4 px space.
    let advance = |c: char| match c {
        ' ' => 4.0,
        'i' | 'l' | 'j' | 't' | 'f' | 'r' | '.' | ',' | '\'' => 4.5,
        'm' | 'w' | 'M' | 'W' => 12.0,
        c if c.is_uppercase() => 9.5,
        _ => 8.0,
    };
    let width = |t: &str| t.chars().map(advance).sum::<f64>();
    let sentence = "Locking lines while text streams in loses most of total-fit's advantage, so justification needs the whole paragraph before it sets a single line. ";
    for words in [60, 120, 250, 500] {
        let mut text = String::new();
        while text.split_ascii_whitespace().count() < words {
            text.push_str(sentence);
        }
        let text: String = text.split_ascii_whitespace().take(words).collect::<Vec<_>>().join(" ");
        let p = Paragraph::from_text(&text, width);
        let o = Options { tracking: 0.0, hanging: 0.0, opening: 0.0, ..Options::default() };
        for measure in [320.0, 560.0, 720.0] {
            let runs = 200;
            let start = std::time::Instant::now();
            let mut lines = 0;
            for _ in 0..runs {
                lines = std::hint::black_box(solve(&p, &[measure], &o).unwrap()).lines.len();
            }
            let us = start.elapsed().as_secs_f64() * 1e6 / runs as f64;
            println!("{words:>4} words at {measure:>4} px: {lines:>3} lines, {us:>7.1} µs");
        }
    }
}