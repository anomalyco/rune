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

#[test]
fn default_paragraph_and_empty_or_oob_line_queries_do_not_panic() {
    let mut p = Paragraph::default();
    assert_eq!(p.len(), 0);
    assert!(p.is_empty());
    assert_eq!(p.natural(0, 0), 0.0);
    assert_eq!(p.natural(0, 5), 0.0);
    assert_eq!(p.natural(3, 1), 0.0);
    assert_eq!(p.opportunities(0, 0), 0.0);
    assert_eq!(p.opportunities(2, 9), 0.0);
    assert_eq!(Line::default().set_width(&p), 0.0);
    assert_eq!(solve(&p, &[100.0], &Options::default()), Ok(Layout::default()));

    p.set_end_hang(0, 4.0);
    p.set_start_hang(0, 4.0);
    p.push_word(24.0, 3.0, 0);
    assert_eq!(p.len(), 1);
    assert_eq!(solve(&p, &[100.0], &Options::default()), Err(Invalid::Space));
    p.set_space(4.0);
    p.push_gap(4.0, 1);
    p.push_word(16.0, 2.0, 0);
    p.set_end_hang(99, 4.0);
    p.set_start_hang(99, 4.0);

    assert_eq!(Line::default().set_width(&p), 0.0);
    let oob = Line { start: 5, end: 10, natural: 12.0, word_spacing: 3.0, tracking: 2.0, ..Line::default() };
    assert_eq!(oob.set_width(&p), 12.0);
    assert_eq!(p.natural(1, 1), 0.0);
    assert_eq!(p.natural(2, 0), 0.0);
    assert_eq!(p.natural(0, 99), p.natural(0, p.len()));
    assert_eq!(p.opportunities(0, 99), p.opportunities(0, p.len()));
    assert!(solve(&p, &[100.0], &Options::default()).is_ok());
}

#[test]
fn out_of_order_builder_calls_and_protrusion_mismatch_stay_safe() {
    let mut p = Paragraph::new(4.0);
    p.push_gap(4.0, 1);
    assert!(p.is_empty());

    p.push_word(16.0, 2.0, 0);
    p.push_word(24.0, 3.0, 1);
    assert_eq!(p.natural(0, 2), 40.0);
    assert_eq!(p.opportunities(0, 2), 1.0);

    p.push_gap(2.0, 1);
    p.push_gap(3.0, 2);
    p.push_word(20.0, 2.0, 0);
    assert_eq!(p.natural(1, 3), 49.0);
    assert_eq!(p.opportunities(1, 3), 4.0);

    p.push_gap(4.0, 1);
    assert!(solve(&p, &[100.0], &Options::default()).is_ok());

    let mut synced = Paragraph::new(4.0);
    synced.push_word(16.0, 2.0, 0);
    synced.set_protrusions(vec![1.5], vec![2.5]);
    synced.push_word(16.0, 2.0, 0);
    assert!(solve(&synced, &[100.0], &Options::default()).is_ok());

    let mut mismatched = Paragraph::new(4.0);
    mismatched.push_word(16.0, 2.0, 0);
    mismatched.push_gap(4.0, 1);
    mismatched.push_word(16.0, 2.0, 0);
    mismatched.set_protrusions(vec![1.0], vec![1.0, 1.0]);
    assert_eq!(solve(&mismatched, &[100.0], &Options::default()), Err(Invalid::Measure));
    mismatched.set_protrusions(vec![1.0, 1.0], vec![1.0, 1.0, 1.0]);
    assert_eq!(solve(&mismatched, &[100.0], &Options::default()), Err(Invalid::Measure));
}

#[test]
fn rejects_non_finite_paragraph_measurements_and_preserves_exact_lines_under_extreme_widths() {
    let opts = Options::default();
    for bad in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
        let mut p = Paragraph::new(4.0);
        p.push_word(bad, 1.0, 0);
        assert_eq!(solve(&p, &[100.0], &opts), Err(Invalid::Measure));

        let mut p = Paragraph::new(4.0);
        p.push_word(16.0, 2.0, 0);
        p.push_gap(bad, 1);
        p.push_word(16.0, 2.0, 0);
        assert_eq!(solve(&p, &[100.0], &opts), Err(Invalid::Measure));
    }

    let mut overflow = Paragraph::new(4.0);
    overflow.push_word(f64::MAX, 1.0, 0);
    overflow.push_gap(4.0, 1);
    overflow.push_word(f64::MAX, 1.0, 0);
    assert_eq!(solve(&overflow, &[100.0], &opts), Err(Invalid::Measure));

    for bad in [f64::NAN, f64::INFINITY, -1.0] {
        let mut p = Paragraph::new(4.0);
        p.push_word(16.0, bad, 0);
        assert_eq!(solve(&p, &[100.0], &opts), Err(Invalid::Measure));

        let mut p = Paragraph::new(4.0);
        p.push_word(16.0, 2.0, 0);
        p.set_end_hang(0, bad);
        assert_eq!(solve(&p, &[100.0], &opts), Err(Invalid::Measure));

        let mut p = Paragraph::new(4.0);
        p.push_word(16.0, 2.0, 0);
        p.set_start_hang(0, bad);
        assert_eq!(solve(&p, &[100.0], &opts), Err(Invalid::Measure));

        let mut p = Paragraph::new(4.0);
        p.push_word(16.0, 2.0, 0);
        p.set_protrusions(vec![bad], vec![0.0]);
        assert_eq!(solve(&p, &[100.0], &opts), Err(Invalid::Measure));

        let mut p = Paragraph::new(4.0);
        p.push_word(16.0, 2.0, 0);
        p.set_protrusions(vec![0.0], vec![bad]);
        assert_eq!(solve(&p, &[100.0], &opts), Err(Invalid::Measure));
    }

    let nan_end = Paragraph::from_text("word.", |s| if s == "." { f64::NAN } else if s == " " { 4.0 } else { 32.0 });
    assert_eq!(solve(&nan_end, &[100.0], &opts), Err(Invalid::Measure));
    let nan_start = Paragraph::from_text("“word", |s| if s == "“" { f64::NAN } else if s == " " { 4.0 } else { 32.0 });
    assert_eq!(solve(&nan_start, &[100.0], &opts), Err(Invalid::Measure));
    let inf_end = Paragraph::from_text("word.", |s| if s == "." { f64::INFINITY } else if s == " " { 4.0 } else { 32.0 });
    assert_eq!(solve(&inf_end, &[100.0], &opts), Err(Invalid::Measure));

    let mut kern = Paragraph::new(4.0);
    kern.push_word(-2.0, 1.0, 0);
    kern.push_gap(-1.0, 1);
    kern.push_word(12.0, 2.0, 0);
    assert!(solve(&kern, &[100.0], &opts).is_ok());

    let kern_punct = Paragraph::from_text("“word.", |s| if matches!(s, " " | "“" | ".") { 4.0 } else { -2.0 });
    let kern_layout = solve(&kern_punct, &[100.0], &opts).unwrap();
    assert_eq!((kern_layout.lines[0].opening, kern_layout.lines[0].hanging), (0.0, 0.0));

    let mut huge = Paragraph::new(4.0);
    huge.push_word(1e160, 1.0, 0);
    huge.push_gap(4.0, 1);
    huge.push_word(1e160, 1.0, 0);
    let mut normal = Paragraph::new(4.0);
    normal.push_word(16.0, 2.0, 0);
    normal.push_gap(4.0, 1);
    normal.push_word(16.0, 2.0, 0);
    for mode in [Mode::Balanced, Mode::Strict] {
        let exact = Options { mode, lines: Some(LineCount::Exactly(2)), ..opts };
        let over = solve(&huge, &[100.0], &exact).unwrap();
        assert_eq!(over.lines.len(), 2);
        assert_eq!((over.lines[0].start, over.lines[0].end, over.lines[1].start, over.lines[1].end), (0, 1, 1, 2));
        assert!(over.cost.is_finite());

        let under = solve(&normal, &[1e160], &exact).unwrap();
        assert_eq!(under.lines.len(), 2);
        assert!(under.cost.is_finite());
    }

    let mut mixed = Paragraph::new(4.0);
    mixed.push_word(1e160, 1.0, 0);
    mixed.push_gap(4.0, 1);
    mixed.push_word(1e160, 1.0, 0);
    mixed.push_gap(4.0, 1);
    mixed.push_word(10.0, 1.0, 0);
    let mixed_exact = solve(&mixed, &[100.0], &Options { lines: Some(LineCount::Exactly(2)), ..opts }).unwrap();
    assert_eq!(mixed_exact.lines.len(), 2);
    assert_eq!(mixed_exact.lines[0].end, 2);
    assert!(mixed_exact.cost.is_finite());

    let max_adj = solve(&normal, &[1e160], &Options { adjacent_penalty: f64::MAX, lines: Some(LineCount::Exactly(2)), ..opts }).unwrap();
    assert_eq!(max_adj.lines.len(), 2);
    assert!(max_adj.cost.is_finite());

    let mut many = vec![100.0; 65_536];
    assert_eq!(solve(&normal, &many, &opts), solve(&normal, &[100.0, 100.0], &opts));
    many[65_535] = f64::NAN;
    assert_eq!(solve(&normal, &many, &opts), Err(Invalid::Measure));
}

#[test]
fn zero_compression_and_widow_penalties_preserve_optimum_under_extreme_overflow() {
    let base = Options {
        stretch: 0.0,
        shrink: 0.0,
        mode: Mode::Balanced,
        tracking: 0.0,
        compression_penalty: 0.0,
        emergency_stretch: 0.0,
        hanging: 0.0,
        opening: 0.0,
        protrusion: 0.0,
        adjacent_penalty: 0.0,
        last_line: 1.0,
        ending: Ending::Soft,
        widow_penalty: 0.0,
        lines: None,
    };

    // Sub-threshold residual (-1/256) with tiny space makes strain overflow to +Inf while
    // failure stays 0.0; compression_penalty == 0.0 must yield 0.0 instead of NaN.
    let mut single = Paragraph::new(1e-120);
    single.push_word(10.003_906_25, 1.0, 0);
    let single_layout = solve(&single, &[10.0], &base).unwrap();
    assert_eq!(single_layout.cost, 1.0);
    assert_eq!(single_layout.lines[0].cost, 1.0);

    let mut three = Paragraph::new(1e-120);
    three.push_word(10.003_906_25, 1.0, 0);
    three.push_gap(0.0, 0);
    three.push_word(5.0, 1.0, 0);
    three.push_gap(0.0, 0);
    three.push_word(5.0, 1.0, 0);
    let unconstrained = solve(&three, &[10.0], &base).unwrap();
    let ranges: Vec<_> = unconstrained.lines.iter().map(|l| (l.start, l.end)).collect();
    assert_eq!(ranges, vec![(0, 1), (1, 3)]);
    assert_eq!(unconstrained.lines[0].cost, 1.0);
    assert_eq!(unconstrained.lines[1].cost, 1.0);
    assert_eq!(unconstrained.cost, 2.0);

    // Combine strain == +Inf on 0..1 with Ending::Soft (missing / width)^2 == +Inf on 1..3.
    let mut widow = Paragraph::new(1e-120);
    widow.push_word(10.003_906_25, 1.0, 0);
    widow.push_gap(0.0, 0);
    widow.push_word(2.0, 1.0, 0);
    widow.push_gap(0.0, 0);
    widow.push_word(-1e160, 1.0, 0);
    for ending in [Ending::Soft, Ending::Fit] {
        let opts = Options { ending, lines: Some(LineCount::Exactly(2)), ..base };
        let layout = solve(&widow, &[10.0], &opts).unwrap();
        let ranges: Vec<_> = layout.lines.iter().map(|l| (l.start, l.end)).collect();
        assert_eq!(ranges, vec![(0, 1), (1, 3)]);
        assert_eq!(layout.lines[0].cost, 1.0);
        assert_eq!(layout.lines[1].cost, 1.0);
        assert_eq!(layout.cost, 2.0);
    }

    // Positive-width overflow where strain overflows (+Inf) while overflow_cost stays finite.
    let mut positive = Paragraph::new(1.0);
    positive.push_word(1e120, 1.0, 0);
    positive.push_gap(1.0, 1);
    positive.push_word(10.0, 1.0, 0);
    positive.push_gap(1.0, 1);
    positive.push_word(10.0, 1.0, 0);
    let pos_layout = solve(&positive, &[100.0], &base).unwrap();
    assert!(pos_layout.cost < 1e250);
}

#[test]
fn overflowing_flexibility_budgets_and_targets_keep_lines_finite() {
    let assert_all_finite = |p: &Paragraph, layout: &Layout, label: &str| {
        assert!(layout.cost.is_finite(), "{label}: cost {}", layout.cost);
        for l in &layout.lines {
            assert!(l.width.is_finite(), "{label}: width");
            assert!(l.natural.is_finite(), "{label}: natural");
            assert!(l.word_spacing.is_finite(), "{label}: word_spacing");
            assert!(l.tracking.is_finite(), "{label}: tracking");
            assert!(l.hanging.is_finite(), "{label}: hanging");
            assert!(l.opening.is_finite(), "{label}: opening");
            assert!(l.residual.is_finite(), "{label}: residual");
            assert!(l.cost.is_finite(), "{label}: cost");
            assert!(l.set_width(p).is_finite(), "{label}: set_width");
        }
    };

    let half_max = 2f64.powi(1023);
    for mode in [Mode::Balanced, Mode::Strict] {
        // Exact fit (delta == 0.0) with both budgets infinite on last and non-last lines.
        let mut exact_last = Paragraph::new(1e200);
        exact_last.push_word(10.0, 1e200, 0);
        exact_last.push_gap(4.0, 1);
        exact_last.push_word(10.0, 1e200, 0);
        let inf_opts = Options {
            mode,
            stretch: 1e200,
            tracking: 1e200,
            lines: Some(LineCount::Exactly(1)),
            ..Options::default()
        };
        let r = solve(&exact_last, &[24.0], &inf_opts).unwrap();
        assert_all_finite(&exact_last, &r, "exact_last");
        assert_eq!((r.lines[0].word_spacing, r.lines[0].tracking, r.lines[0].residual), (0.0, 0.0, 0.0));
        assert_eq!(r.lines[0].cost, 1.0);

        let mut exact_mid = Paragraph::new(1e200);
        exact_mid.push_word(10.0, 1e200, 2);
        exact_mid.push_gap(4.0, 1);
        exact_mid.push_word(10.0, 1.0, 0);
        let r = solve(&exact_mid, &[10.0, 10.0], &Options { lines: Some(LineCount::Exactly(2)), ..inf_opts }).unwrap();
        assert_all_finite(&exact_mid, &r, "exact_mid");
        assert_eq!((r.lines[0].word_spacing, r.lines[0].tracking, r.lines[0].residual), (0.0, 0.0, 0.0));
        assert_eq!(r.lines[0].cost, 1.0);

        // Exact scaled ratio when space_budget overflows: space = 2^1023, gaps = 2, shrink = 1,
        // delta = -1.5 * 2^1023 => ratio = -0.75, fitness = 0, cost = 1 + 100 * 0.75^3 * 2 = 85.375.
        let mut exact_ratio = Paragraph::new(half_max);
        exact_ratio.push_word(1.75 * half_max, 1.0, 2);
        let o = Options { mode, shrink: 1.0, tracking: 0.0, compression_penalty: 2.0, lines: Some(LineCount::Exactly(1)), ..Options::default() };
        let r = solve(&exact_ratio, &[0.25 * half_max], &o).unwrap();
        assert_all_finite(&exact_ratio, &r, "exact_scaled_ratio");
        assert_eq!(r.lines[0].word_spacing, -0.75 * half_max);
        assert_eq!(r.lines[0].residual, 0.0);
        assert_eq!(r.lines[0].fitness, 0);
        assert_eq!(r.lines[0].cost, 85.375);
        assert_eq!(r.lines[0].set_width(&exact_ratio), 0.25 * half_max);

        // space_budget infinite, track_budget finite (stretch and shrink).
        let mut sp_stretch = Paragraph::new(1e200);
        sp_stretch.push_word(10.0, 2.0, 2);
        sp_stretch.push_gap(4.0, 1);
        sp_stretch.push_word(10.0, 1.0, 0);
        let o = Options { mode, stretch: 1e200, tracking: 0.5, lines: Some(LineCount::Exactly(2)), ..Options::default() };
        let r = solve(&sp_stretch, &[26.0, 20.0], &o).unwrap();
        assert_all_finite(&sp_stretch, &r, "space_inf_stretch");
        assert_eq!((r.lines[0].word_spacing, r.lines[0].tracking, r.lines[0].residual), (8.0, 0.0, 0.0));

        let mut sp_shrink = Paragraph::new(1e308);
        sp_shrink.push_word(100.0, 1.0, 2);
        let o = Options { mode, shrink: 1.0, tracking: 0.5, lines: Some(LineCount::Exactly(1)), ..Options::default() };
        let r = solve(&sp_shrink, &[50.0], &o).unwrap();
        assert_all_finite(&sp_shrink, &r, "space_inf_shrink");
        assert_eq!((r.lines[0].word_spacing, r.lines[0].residual), (-25.0, 0.0));
        assert!(r.lines[0].tracking < 0.0 && r.lines[0].tracking.abs() < 1e-306);

        // space_budget finite, track_budget infinite (with gaps == 0 and gaps > 0).
        for inner in [0, 1] {
            let mut tr = Paragraph::new(4.0);
            tr.push_word(10.0, 1e200, inner);
            tr.push_gap(4.0, 1);
            tr.push_word(10.0, 1.0, 0);
            let o = Options { mode, stretch: 0.6, tracking: 1e200, lines: Some(LineCount::Exactly(2)), ..Options::default() };
            let r = solve(&tr, &[110.0, 100.0], &o).unwrap();
            assert_all_finite(&tr, &r, "track_inf");
            assert_eq!((r.lines[0].word_spacing, r.lines[0].residual), (0.0, 0.0));
            assert!(r.lines[0].tracking > 0.0);
        }

        // Both budgets infinite: unequal (2e308 vs 2e400) and proportional 2:1 (2e400 vs 1e400).
        let mut both_shrink = Paragraph::new(1e308);
        both_shrink.push_word(100.0, 1e200, 0);
        both_shrink.push_gap(0.0, 2);
        both_shrink.push_word(100.0, 1e200, 0);
        let o = Options { mode, shrink: 1.0, tracking: 1e200, lines: Some(LineCount::Exactly(1)), ..Options::default() };
        let r = solve(&both_shrink, &[100.0], &o).unwrap();
        assert_all_finite(&both_shrink, &r, "both_inf_shrink");
        assert_eq!(r.lines[0].residual, 0.0);
        assert!(r.lines[0].word_spacing < 0.0 && r.lines[0].word_spacing.abs() < 1e-89);
        assert!(r.lines[0].tracking < 0.0);

        let r = solve(&exact_mid, &[40.0, 30.0], &Options { lines: Some(LineCount::Exactly(2)), ..inf_opts }).unwrap();
        assert_all_finite(&exact_mid, &r, "both_inf_stretch");
        close(r.lines[0].word_spacing, 10.0, "2:1 scaled word_spacing");
        assert_eq!(r.lines[0].residual, 0.0);
        assert!(r.lines[0].tracking > 0.0);

        // Both budgets individually finite, but their sum overflows capacity to +Inf.
        let mut sum_inf = Paragraph::new(1e308);
        sum_inf.push_word(20.0, 2.0, 1);
        sum_inf.push_gap(4.0, 1);
        sum_inf.push_word(10.0, 1.0, 0);
        let o = Options { mode, stretch: 1.0, tracking: 5e307, lines: Some(LineCount::Exactly(2)), ..Options::default() };
        let r = solve(&sum_inf, &[120.0, 40.0], &o).unwrap();
        assert_all_finite(&sum_inf, &r, "sum_inf");
        assert_eq!((r.lines[0].word_spacing, r.lines[0].tracking, r.lines[0].residual), (50.0, 25.0, 0.0));

        // gaps * space overflows while flex == 0.0, plus chars == 0.0 with infinite space_budget.
        let mut zero_flex = Paragraph::new(1e308);
        zero_flex.push_word(20.0, 1.0, 2);
        zero_flex.push_gap(0.0, 0);
        zero_flex.push_word(10.0, 1.0, 0);
        let o = Options { mode, stretch: 0.0, shrink: 0.0, tracking: 0.0, lines: Some(LineCount::Exactly(2)), ..Options::default() };
        let r = solve(&zero_flex, &[120.0, 40.0], &o).unwrap();
        assert_all_finite(&zero_flex, &r, "zero_flex");
        if mode == Mode::Balanced {
            assert_eq!((r.lines[0].word_spacing, r.lines[0].residual), (50.0, 0.0));
        } else {
            assert_eq!((r.lines[0].word_spacing, r.lines[0].residual), (0.0, 100.0));
        }

        let mut no_chars = Paragraph::new(1e200);
        no_chars.push_word(20.0, 0.0, 2);
        no_chars.push_gap(0.0, 0);
        no_chars.push_word(10.0, 0.0, 0);
        let r = solve(&no_chars, &[60.0, 40.0], &Options { lines: Some(LineCount::Exactly(2)), ..inf_opts }).unwrap();
        assert_all_finite(&no_chars, &r, "no_chars");
        assert_eq!((r.lines[0].word_spacing, r.lines[0].tracking, r.lines[0].residual), (20.0, 0.0, 0.0));

        // Target/delta overflow to +Inf, and finish() caps (f64::MAX / 3.0) so set_width is finite.
        let mut target_inf = Paragraph::new(4.0);
        target_inf.push_word(-1e308, 1.0, 3);
        target_inf.set_start_hang(0, 1e308);
        target_inf.set_end_hang(0, 1e308);
        target_inf.push_gap(0.0, 0);
        target_inf.push_word(10.0, 1.0, 0);
        let o = Options { mode, hanging: 1.0, opening: 1.0, stretch: 0.0, tracking: 0.0, lines: Some(LineCount::Exactly(2)), ..Options::default() };
        let r = solve(&target_inf, &[1e308, 100.0], &o).unwrap();
        assert_all_finite(&target_inf, &r, "target_inf");
        if mode == Mode::Balanced {
            let expected_ws = (f64::MAX / 3.0).next_down();
            assert_eq!(r.lines[0].word_spacing, expected_ws);
            assert_eq!(r.lines[0].residual, f64::MAX - expected_ws * 3.0);
        } else {
            assert_eq!((r.lines[0].word_spacing, r.lines[0].residual), (0.0, f64::MAX));
        }
    }

    // finish() with natural + word_spacing * gaps + tracking * chars near f64::MAX stays finite.
    let mut sum_cap = Paragraph::new(4.0);
    sum_cap.push_word(0.0, 1.0, 3);
    sum_cap.set_end_hang(0, 1e308);
    sum_cap.push_gap(0.0, 0);
    sum_cap.push_word(0.0, 1.0, 0);
    let o = Options { mode: Mode::Balanced, hanging: 1.0, stretch: 0.0, tracking: 0.5 * f64::MAX, lines: Some(LineCount::Exactly(2)), ..Options::default() };
    let r = solve(&sum_cap, &[1e308, 100.0], &o).unwrap();
    assert_all_finite(&sum_cap, &r, "sum_cap");

    // Non-associative rounding gap in finish(): linear ULP stepping would take 2^51 steps from
    // U = 2^971 down to 0.75 * U, whereas bit-level bisection resolves it in <= 63 iterations.
    let u = 2f64.powi(971);
    let mut bisect_case = Paragraph::new(4.0);
    bisect_case.push_word(2f64.powi(1022) - u * 0.5, 1.0, 1);
    bisect_case.push_gap(0.0, 0);
    bisect_case.push_word(0.0, 1.0, 0);
    let o = Options {
        mode: Mode::Balanced,
        stretch: 0.0,
        tracking: 1.5 * 2f64.powi(1023) - u,
        lines: Some(LineCount::Exactly(2)),
        ..Options::default()
    };
    let r = solve(&bisect_case, &[f64::MAX, 100.0], &o).unwrap();
    assert_all_finite(&bisect_case, &r, "bisect_ulp_gap");
    assert_eq!(r.lines[0].word_spacing, 0.75 * u);
    assert_eq!(r.lines[0].residual, 0.25 * u);
    assert_eq!(r.lines[0].set_width(&bisect_case), f64::MAX);

    // Emergency stretch and Ending::Fit preserve exact scaled ratios past f64::MAX.
    let mut emerg = Paragraph::new(half_max);
    emerg.push_word(-0.5 * half_max, 1.0, 2);
    emerg.push_gap(0.0, 0);
    emerg.push_word(0.5 * half_max, 1.0, 0);
    let o = Options { stretch: 1.0, tracking: 0.0, emergency_stretch: 1.0, adjacent_penalty: 0.0, lines: Some(LineCount::Exactly(2)), ..Options::default() };
    let r = solve(&emerg, &[half_max, 0.25 * half_max], &o).unwrap();
    assert_all_finite(&emerg, &r, "emerg_scaled");
    assert_eq!(r.lines[0].cost, 13.5);

    let mut end_fit = Paragraph::new(half_max);
    end_fit.push_word(half_max, 1.0, 0);
    end_fit.push_gap(0.0, 0);
    end_fit.push_word(0.0, 1.0, 2);
    let o = Options { mode: Mode::Strict, stretch: 1.0, tracking: 0.0, last_line: 1.0, widow_penalty: 300.0, ending: Ending::Fit, adjacent_penalty: 0.0, lines: Some(LineCount::Exactly(2)), ..Options::default() };
    let r = solve(&end_fit, &[half_max, half_max], &o).unwrap();
    assert_all_finite(&end_fit, &r, "end_fit_scaled");
    assert_eq!(r.lines[1].cost, 13.5);

    // Pruning predicate avoids Inf * 0.0 = NaN when spaces * p.space overflows and shrink == 0.0.
    let build_five = |space| {
        let mut p = Paragraph::new(space);
        for i in 0..5 {
            if i > 0 {
                p.push_gap(0.0, 2);
            }
            p.push_word(10.0, 1.0, 2);
        }
        p
    };
    let mono_opts = Options { mode: Mode::Strict, stretch: 0.0, shrink: 0.0, tracking: 0.0, emergency_stretch: 0.0, adjacent_penalty: 0.0, widow_penalty: 0.0, ..Options::default() };
    let small_p = build_five(4.0);
    let huge_p = build_five(1e308);
    assert_eq!(solve(&small_p, &[20.0], &mono_opts).unwrap(), solve(&huge_p, &[20.0], &mono_opts).unwrap());

    // finish() with residual / gaps overflowing to +Inf clamps word_spacing to f64::MAX.
    let mut tiny_gap = Paragraph::new(4.0);
    tiny_gap.push_word(0.0, 1.0, 0);
    tiny_gap.push_gap(0.0, 0);
    tiny_gap.push_word(10.0, 1.0, 0);
    tiny_gap.inner = vec![0.0, 1e-308, 1e-308];
    let o = Options { mode: Mode::Balanced, stretch: 0.0, tracking: 0.0, lines: Some(LineCount::Exactly(2)), ..Options::default() };
    let r = solve(&tiny_gap, &[1e200, 100.0], &o).unwrap();
    assert_all_finite(&tiny_gap, &r, "tiny_gap");
    assert_eq!(r.lines[0].word_spacing, f64::MAX);
}

#[test]
fn signed_prefix_span_overflow_returns_invalid_measure() {
    let opts = Options::default();

    // Every width prefix stays finite, yet natural(1, 3) = 1e308 - (-1e308) overflows.
    let mut wide_span = Paragraph::new(4.0);
    wide_span.push_word(-1e308, 1.0, 0);
    wide_span.push_word(1e308, 1.0, 0);
    wide_span.push_word(1e308, 1.0, 0);
    assert_eq!(solve(&wide_span, &[100.0], &opts), Err(Invalid::Measure));

    // Every gap prefix stays finite, yet natural(1, 4) overflows.
    let mut gap_span = Paragraph::new(4.0);
    gap_span.push_word(10.0, 1.0, 0);
    gap_span.push_gap(-1e308, 1);
    gap_span.push_word(10.0, 1.0, 0);
    gap_span.push_gap(1e308, 1);
    gap_span.push_word(10.0, 1.0, 0);
    gap_span.push_gap(1e308, 1);
    gap_span.push_word(10.0, 1.0, 0);
    assert_eq!(solve(&gap_span, &[100.0], &opts), Err(Invalid::Measure));

    // Width and gap spans are individually finite, but their sum overflows.
    let mut combined = Paragraph::new(4.0);
    combined.push_word(1e308, 1.0, 0);
    combined.push_gap(1e308, 1);
    combined.push_word(0.0, 1.0, 0);
    assert_eq!(solve(&combined, &[100.0], &opts), Err(Invalid::Measure));

    // Half-ULP tie: width_span + gap_span == f64::MAX, yet (width_span + gap_hi) - gap_lo == +Inf.
    let g1 = 2f64.powi(1023);
    let g0 = -(2f64.powi(970));
    let mut tie = Paragraph::new(4.0);
    tie.push_word(0.0, 1.0, 0);
    tie.push_gap(g0, 1);
    tie.push_word(0.0, 1.0, 0);
    tie.push_gap(-g0, 0);
    tie.push_gap(g1, 0);
    tie.push_word(f64::MAX - g1, 1.0, 0);
    assert_eq!(solve(&tie, &[100.0], &opts), Err(Invalid::Measure));

    // opportunities + inner overflow and signed characters span overflow.
    let mut opp_overflow = Paragraph::new(4.0);
    opp_overflow.push_word(10.0, 1.0, 0);
    opp_overflow.push_gap(4.0, 1);
    opp_overflow.push_word(10.0, 1.0, 0);
    opp_overflow.opportunities = vec![0.0, 1e308];
    opp_overflow.inner = vec![0.0, 0.0, 1e308];
    assert_eq!(solve(&opp_overflow, &[100.0], &opts), Err(Invalid::Measure));

    let mut char_overflow = Paragraph::new(4.0);
    char_overflow.push_word(10.0, 1.0, 0);
    char_overflow.characters = vec![-1e308, 1e308];
    assert_eq!(solve(&char_overflow, &[100.0], &opts), Err(Invalid::Measure));

    // Finite boundary spans remain accepted.
    assert!(solve(&Paragraph::new(4.0), &[100.0], &opts).is_ok());
    let mut max_word = Paragraph::new(4.0);
    max_word.push_word(f64::MAX, 1.0, 0);
    assert!(solve(&max_word, &[100.0], &opts).is_ok());
    let mut signed_ok = Paragraph::new(4.0);
    signed_ok.push_word(-1e308, 1.0, 0);
    signed_ok.push_word(1e308, 1.0, 0);
    assert!(solve(&signed_ok, &[100.0], &opts).is_ok());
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