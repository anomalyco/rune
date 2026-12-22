//! Bit-exact parity, validation precedence, and scratch-reuse tests for [`solve_with_scratch`].

#![forbid(unsafe_code)]

use super::*;

const CUBE_ROOT_2: f64 = 1.259_921_049_894_873_2;

struct Rng(u64);

impl Rng {
    fn next_u32(&mut self) -> u32 {
        self.0 = self.0.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1_442_695_040_888_963_407);
        (self.0 >> 32) as u32
    }
    fn f64(&mut self) -> f64 { f64::from(self.next_u32()) / 4_294_967_296.0 }
    fn below(&mut self, n: usize) -> usize { (self.f64() * n as f64) as usize }
}

fn line_bits(l: &Line) -> (usize, usize, u64, u64, u64, u64, u64, u64, u64, bool, u64, bool, u8) {
    (l.start, l.end, l.width.to_bits(), l.natural.to_bits(), l.word_spacing.to_bits(), l.tracking.to_bits(), l.hanging.to_bits(), l.opening.to_bits(), l.residual.to_bits(), l.relaxed, l.cost.to_bits(), l.last, l.fitness)
}

fn assert_layout_bits_eq(a: &Layout, b: &Layout, ctx: &str) {
    assert_eq!(a.cost.to_bits(), b.cost.to_bits(), "{ctx}: cost");
    assert_eq!(a.candidates, b.candidates, "{ctx}: candidates");
    assert_eq!(a.lines.len(), b.lines.len(), "{ctx}: line count");
    for (i, (la, lb)) in a.lines.iter().zip(&b.lines).enumerate() {
        assert_eq!(line_bits(la), line_bits(lb), "{ctx}: line {i}");
    }
}

fn ref_span_bounds(s: &[f64]) -> (f64, f64) {
    let Some((&first, rest)) = s.split_first() else { return (0.0, 0.0); };
    rest.iter().fold((first, first), |(lo, hi), &v| (lo.min(v), hi.max(v)))
}

fn ref_validate(p: &Paragraph, measure: &[f64], o: &Options) -> Result<(), Invalid> {
    if measure.is_empty() || measure.iter().any(|w| !w.is_finite() || *w <= 0.0) { return Err(Invalid::Measure); }
    let n = p.len();
    let gaps_ok = if n == 0 { p.gaps.is_empty() && p.opportunities.is_empty() } else { (p.gaps.len() == n || p.gaps.len() == n + 1) && p.opportunities.len() == p.gaps.len() };
    let lengths_ok = p.widths.len() == n + 1 && p.characters.len() == n + 1 && p.inner.len() == n + 1
        && p.end_hangs.len() == n && p.start_hangs.len() == n && gaps_ok;
    let all_fin = |s: &[f64]| s.iter().all(|v| v.is_finite());
    let non_neg = |s: &[f64]| s.iter().all(|v| v.is_finite() && *v >= 0.0);
    let pro_ok = |opt: &Option<Vec<f64>>| opt.as_ref().is_none_or(|v| v.len() == n && non_neg(v));
    if !lengths_ok || !all_fin(&p.widths) || !all_fin(&p.characters) || !all_fin(&p.inner)
        || !all_fin(&p.gaps) || !all_fin(&p.opportunities)
        || !p.characters.windows(2).all(|w| w[1] >= w[0])
        || !p.inner.windows(2).all(|w| w[1] >= w[0])
        || !p.opportunities.windows(2).all(|w| w[1] >= w[0])
        || !non_neg(&p.end_hangs) || !non_neg(&p.start_hangs)
        || !pro_ok(&p.start_protrusions) || !pro_ok(&p.end_protrusions) { return Err(Invalid::Measure); }
    let ((w_lo, w_hi), (g_lo, g_hi)) = (ref_span_bounds(&p.widths), ref_span_bounds(&p.gaps));
    let (ws, gs) = (w_hi - w_lo, g_hi - g_lo);
    let (o_lo, o_hi) = (p.opportunities.first().copied().unwrap_or(0.0), p.opportunities.last().copied().unwrap_or(0.0));
    let (i_lo, i_hi) = (p.inner.first().copied().unwrap_or(0.0), p.inner.last().copied().unwrap_or(0.0));
    let (c_lo, c_hi) = (p.characters.first().copied().unwrap_or(0.0), p.characters.last().copied().unwrap_or(0.0));
    if !ws.is_finite() || !gs.is_finite() || !(ws + gs).is_finite() || !(ws + g_hi - g_lo).is_finite()
        || !(-ws + g_lo - g_hi).is_finite() || !(o_hi - o_lo).is_finite() || !(o_hi + i_hi).is_finite()
        || !(o_hi - o_lo + i_hi - i_lo).is_finite() || !(c_hi - c_lo + n as f64).is_finite()
        || !(c_hi + n as f64).is_finite() { return Err(Invalid::Measure); }
    if o.lines == Some(LineCount::Exactly(0)) { return Err(Invalid::LineCount); }
    let numeric = [o.stretch, o.shrink, o.tracking, o.compression_penalty, o.emergency_stretch, o.hanging, o.opening, o.protrusion, o.adjacent_penalty, o.last_line, o.widow_penalty];
    if numeric.iter().any(|v| !v.is_finite() || *v < 0.0) || [o.shrink, o.last_line, o.hanging, o.opening, o.protrusion].iter().any(|v| *v > 1.0) { return Err(Invalid::Policy); }
    if !p.is_empty() && !(p.space > 0.0 && p.space.is_finite()) { return Err(Invalid::Space); }
    Ok(())
}

fn ref_cube(v: f64) -> f64 { v * v * v }
fn ref_sign(v: f64) -> f64 { if v > 0.0 { 1.0 } else if v < 0.0 { -1.0 } else { 0.0 } }
fn ref_clamp(v: f64) -> f64 { v.clamp(-f64::MAX, f64::MAX) }
fn ref_max_cost(words: usize) -> f64 { f64::MAX / ((words.saturating_add(2) as f64) * 2.0) }
fn ref_overflow(r: f64, mode: Mode) -> f64 { match mode { Mode::Balanced => 1e6 + r * r * 1e4, Mode::Strict => 1e4 + r * r * 100.0 } }
fn ref_flex(gaps: f64, space: f64, flex: f64) -> f64 {
    if gaps <= 0.0 || space <= 0.0 || flex <= 0.0 { return 0.0; }
    let t = gaps * (space * flex);
    if t == 0.0 { gaps * space * flex } else { t }
}

/// Unoptimized baseline solver for ordinary finite-capacity inputs (14 validation scans, no cached
/// protrusions, full-range `tight` scan, and fresh `Vec`s per call).
fn ref_solve_finite(p: &Paragraph, measure: &[f64], o: &Options) -> Result<Layout, Invalid> {
    ref_validate(p, measure, o)?;
    let n = p.len();
    let cap_lines = match o.lines { Some(LineCount::Exactly(k)) if k <= n => k, _ => n };
    let widths = &measure[..measure.len().min(cap_lines.max(1))];
    let raw_target = match o.lines {
        None => 0usize,
        Some(LineCount::Exactly(k)) => k,
        Some(LineCount::Ragged) => {
            let (mut lines, mut start) = (0usize, 0usize);
            while start < n {
                let mut end = start + 1;
                while end < n && p.natural(start, end + 1) <= widths[lines.min(widths.len() - 1)] { end += 1; }
                lines += 1;
                start = end;
            }
            lines
        }
    };
    let target = if raw_target <= n { raw_target } else { 0 };
    let fitnesses = if o.adjacent_penalty != 0.0 { 4usize } else { 1usize };
    let lines_dim = if target > 0 { target + 1 } else { widths.len() };
    let (states, origin) = (fitnesses * lines_dim, if fitnesses == 4 { 1usize } else { 0usize });
    let (open, finals_from, finals) = (if target > 0 { target } else { lines_dim }, target * fitnesses, if target > 0 { fitnesses } else { states });
    let widest = widths.iter().copied().fold(0.0f64, f64::max);
    let max_cost = ref_max_cost(n);
    let adj = o.adjacent_penalty.min(max_cost);
    let width_at = |l: usize| widths[l.min(widths.len() - 1)];
    let fit_line = |start: usize, end: usize, width: f64, emergency: bool| -> Line {
        let (gaps, chars, natural, last) = (p.opportunities(start, end), p.characters(start, end), p.natural(start, end), end == p.len());
        let hanging = (p.end_hangs[end - 1] * o.hanging).max(p.end_protrusions.as_ref().map_or(0.0, |e| e[end - 1]) * o.protrusion);
        let opening = match &p.start_protrusions { Some(s) => s[start] * o.protrusion, None => p.start_hangs[start] * o.opening };
        let tgt = ref_clamp(width + hanging + opening);
        let delta = if last && natural <= tgt { 0.0 } else { ref_clamp(tgt - natural) };
        let flex = if delta >= 0.0 { o.stretch } else { o.shrink };
        let (sp_b, tr_b) = (ref_flex(gaps, p.space, flex), chars * o.tracking);
        let cap = sp_b + tr_b;
        assert!(cap.is_finite(), "ref_solve_finite requires finite capacity");
        let sgn = ref_sign(delta);
        let (ratio, mut ws, tr, mut res, unb) = if delta == 0.0 {
            (0.0, 0.0, 0.0, 0.0, 0.0)
        } else if cap == 0.0 {
            (0.0, 0.0, 0.0, delta, sgn * f64::INFINITY)
        } else {
            let r = (delta.abs() / cap).min(1.0);
            let w = if gaps > 0.0 { ref_clamp(sgn * r * sp_b / gaps) } else { 0.0 };
            (r, w, sgn * r * o.tracking, delta - sgn * r * cap, delta / cap)
        };
        let strain = if emergency && delta > 0.0 {
            100.0 * ref_cube(delta / p.space.max(cap + (width * o.emergency_stretch).min(gaps * p.space)))
        } else if o.mode == Mode::Balanced {
            let extra = if res == 0.0 { 0.0 } else { res.abs() / cap.max(gaps * p.space).max(p.space) };
            100.0 * ref_cube(ratio + extra)
        } else {
            ref_cube(ratio) * 100.0
        };
        let missing = ref_clamp(o.last_line * width - natural).max(0.0);
        let ending = if last && start > 0 && o.widow_penalty > 0.0 && missing > 0.0 {
            match o.ending {
                Ending::Fit => {
                    let sb = if delta >= 0.0 { sp_b } else { ref_flex(gaps, p.space, o.stretch) };
                    o.widow_penalty / 300.0 * (100.0 * ref_cube(missing / p.space.max(sb + tr_b))).min(10000.0)
                }
                Ending::Soft => if width > 0.0 { let r = missing / width; o.widow_penalty * (r * r) } else { 0.0 },
            }
        } else { 0.0 };
        let mut relaxed = false;
        if o.mode != Mode::Strict && gaps > 0.0 && res != 0.0 {
            let sp = (ws + res / gaps).clamp(ref_clamp(-p.space * o.shrink), f64::MAX);
            let adj_sp = sp - ws;
            relaxed = adj_sp.abs() > 1e-9;
            res = ref_clamp(res - adj_sp * gaps);
            if res.abs() < 1e-9 { res = 0.0; }
            ws = sp;
        }
        let failure = if res.abs() > 0.01 { ref_overflow(res, if res < 0.0 { o.mode } else { Mode::Strict }) } else { 0.0 };
        let w_strain = if delta < 0.0 { if o.compression_penalty == 0.0 { 0.0 } else { strain * o.compression_penalty } } else { strain };
        let mut cost = (1.0 + w_strain + failure + ending).min(ref_max_cost(p.len()));
        if o.mode == Mode::Balanced && o.emergency_stretch > 0.0 && !emergency && (delta > cap * CUBE_ROOT_2 + 0.01 || res.abs() > 0.01) { cost = f64::INFINITY; }
        let fitness = if unb < -0.5 { 0 } else if unb <= 0.5 { 1 } else if unb <= 1.0 { 2 } else { 3 };
        Line { start, end, width, natural, word_spacing: ws, tracking: tr, hanging, opening, residual: res, relaxed, cost, last, fitness }
    };
    let max_opening = match &p.start_protrusions {
        Some(v) => v.iter().fold(0.0f64, |m, x| m.max(x * o.protrusion)),
        None => p.start_hangs.iter().fold(0.0f64, |m, x| m.max(x * o.opening)),
    };
    let compressed = |w: f64, sp: f64, ch: f64| w - ref_flex(sp, p.space, o.shrink) >= ch * o.tracking;
    let monotone = (0..n).all(|i| compressed(p.widths[i + 1] - p.widths[i], p.inner[i + 1] - p.inner[i], p.characters[i + 1] - p.characters[i]))
        && (1..n).all(|i| compressed(p.gaps[i] - p.gaps[i - 1], p.opportunities[i] - p.opportunities[i - 1], 1.0));
    let balanced_first = o.mode == Mode::Balanced && o.emergency_stretch > 0.0;
    let cells = (n + 1) * states;
    let (mut costs, mut previous, mut reachable) = (vec![f64::INFINITY; cells], vec![0usize; cells], vec![0usize; n + 1]);
    let (mut candidates, mut emergency) = (0usize, false);
    for pass in 0..2 {
        emergency = pass == 1;
        if pass > 0 { costs.fill(f64::INFINITY); }
        costs[origin] = 0.0;
        let mut count = 1usize;
        reachable[0] = 0;
        for end in 1..=n {
            for index in (0..count).rev() {
                let start = reachable[index];
                let (mut fitted, mut last_cand) = (false, Line::default());
                for l in 0..open {
                    let base = start * states + l * fitnesses;
                    if !costs[base..base + fitnesses].iter().any(|c| *c != f64::INFINITY) { continue; }
                    last_cand = fit_line(start, end, width_at(l), emergency);
                    fitted = true;
                    candidates += 1;
                    let tgt = end * states + (l + 1).min(lines_dim - 1) * fitnesses + if fitnesses == 4 { last_cand.fitness as usize } else { 0 };
                    for f in 0..fitnesses {
                        let src = base + f;
                        let jump = start > 0 && (f as i32 - last_cand.fitness as i32).abs() > 1;
                        let c = costs[src] + last_cand.cost + if jump { adj } else { 0.0 };
                        if c < costs[tgt] { costs[tgt] = c; previous[tgt] = src; }
                    }
                }
                if !fitted { continue; }
                let bound = last_cand.residual + (widest - last_cand.width) + max_opening - last_cand.opening;
                let (mut tight, mut l) = (0.0f64, 1.min(lines_dim - 1));
                while l < lines_dim && l <= end { tight = tight.max(costs[end * states + l * fitnesses]); l += 1; }
                if monotone && bound < -0.01 && ((!emergency && balanced_first) || (1.0 + ref_overflow(bound, o.mode)).min(max_cost) >= tight) { break; }
            }
            if costs[end * states..end * states + states].iter().any(|c| *c != f64::INFINITY) { reachable[count] = end; count += 1; }
        }
        if costs[n * states + finals_from..n * states + finals_from + finals].iter().any(|c| *c != f64::INFINITY) { break; }
    }
    let mut terminal = n * states + finals_from;
    for i in terminal + 1..n * states + finals_from + finals { if costs[i] < costs[terminal] { terminal = i; } }
    let (mut lines, mut slot) = (Vec::new(), terminal);
    while slot >= states {
        let src = previous[slot];
        let mut line = fit_line(src / states, slot / states, width_at(src % states / fitnesses), emergency);
        if src / states > 0 && ((src % fitnesses) as i32 - line.fitness as i32).abs() > 1 { line.cost += adj; }
        lines.push(line);
        slot = src;
    }
    lines.reverse();
    Ok(Layout { lines, cost: costs[terminal], candidates })
}

#[test]
fn bit_exact_parity_across_modes_protrusions_and_scratch_reuse() {
    let (mut rng, mut scratch, mut reused_para) = (Rng(0x50A3_0001_CAFE_BABEu64), SolveScratch::default(), Paragraph::new(4.0));
    for case in 0..240usize {
        let n = if case == 0 || case % 37 == 0 { 0 } else if case == 1 { 1 } else { 1 + rng.below(18) };
        let space = if n == 0 && case % 2 == 0 { 0.0 } else { 0.5 + (rng.below(120) as f64) * 0.1 };
        reused_para.clear(space);
        for i in 0..n {
            let w = if rng.below(15) == 0 { -((rng.below(5) as f64) * 0.5) } else { 2.0 + (rng.below(56) as f64) * 0.75 };
            reused_para.push_word(w, (rng.below(10) as f64) * 0.5, rng.below(3));
            if rng.below(3) == 0 { reused_para.set_end_hang(i, (rng.below(6) as f64) * 0.5); }
            if rng.below(3) == 0 { reused_para.set_start_hang(i, (rng.below(6) as f64) * 0.5); }
            if i + 1 < n || rng.below(4) == 0 {
                reused_para.push_gap(if rng.below(16) == 0 { -0.5 } else { space * (0.5 + rng.f64()) }, rng.below(3));
            }
        }
        if rng.below(3) == 0 {
            reused_para.set_protrusions((0..n).map(|_| (rng.below(8) as f64) * 0.4).collect(), (0..n).map(|_| (rng.below(8) as f64) * 0.4).collect());
        }
        let m_len = if case % 5 == 0 { 1 } else { 1 + rng.below(6) };
        let widths: Vec<f64> = (0..m_len).map(|_| 4.0 + (rng.below(260) as f64) * 0.5).collect();
        let o = Options {
            stretch: if rng.below(5) == 0 { 0.0 } else { (rng.below(30) as f64) * 0.1 },
            shrink: (rng.below(11) as f64) * 0.1,
            mode: if rng.below(2) == 0 { Mode::Balanced } else { Mode::Strict },
            tracking: if rng.below(8) == 0 { 25.0 } else { (rng.below(10) as f64) * 0.2 },
            compression_penalty: if rng.below(6) == 0 { 0.0 } else { (rng.below(40) as f64) * 0.25 },
            emergency_stretch: if rng.below(3) == 0 { 0.0 } else { (rng.below(20) as f64) * 0.05 },
            hanging: (rng.below(11) as f64) * 0.1, opening: (rng.below(11) as f64) * 0.1,
            protrusion: (rng.below(11) as f64) * 0.1,
            adjacent_penalty: if rng.below(4) == 0 { 0.0 } else { (rng.below(20) as f64) * 20.0 },
            last_line: (rng.below(11) as f64) * 0.1,
            ending: if rng.below(2) == 0 { Ending::Fit } else { Ending::Soft },
            widow_penalty: if rng.below(5) == 0 { 0.0 } else { (rng.below(10) as f64) * 75.0 },
            lines: match rng.below(5) { 0 => None, 1 => Some(LineCount::Ragged), _ => Some(LineCount::Exactly(1 + rng.below(n + 3))) },
        };
        let expected = ref_solve_finite(&reused_para, &widths, &o).expect("valid case");
        let fresh = solve(&reused_para, &widths, &o).expect("fresh solve");
        let pooled = solve_with_scratch(&reused_para, &widths, &o, &mut scratch).expect("pooled solve");
        let tag = format!("case {case} n={n} m={m_len}");
        assert_layout_bits_eq(&fresh, &expected, &tag);
        assert_layout_bits_eq(&pooled, &expected, &tag);
        if case % 41 == 0 { scratch.clear(); }
        if case % 53 == 0 { scratch.clear(); scratch.shrink_to(16, 4); }
    }
}

#[test]
fn invalid_error_precedence_matches_reference() {
    let valid_p = || {
        let mut p = Paragraph::new(4.0);
        p.push_word(12.0, 2.0, 0); p.push_gap(4.0, 1);
        p.push_word(10.0, 2.0, 0); p.push_gap(2.0, 1);
        p
    };
    let mut bad_ps: Vec<(&str, Paragraph)> = Vec::new();
    let mutators: [(&str, fn(&mut Paragraph, f64)); 11] = [
        ("w0", |p, v| p.widths[0] = v), ("w2", |p, v| p.widths[2] = v), ("c0", |p, v| p.characters[0] = v),
        ("c1", |p, v| p.characters[1] = v), ("in2", |p, v| p.inner[2] = v), ("g0", |p, v| p.gaps[0] = v),
        ("g1", |p, v| p.gaps[1] = v), ("g2", |p, v| p.gaps[2] = v), ("o2", |p, v| p.opportunities[2] = v),
        ("eh", |p, v| p.end_hangs[1] = v), ("sh", |p, v| p.start_hangs[0] = v),
    ];
    for bad in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
        for (lbl, f) in mutators { let mut p = valid_p(); f(&mut p, bad); bad_ps.push((lbl, p)); }
    }
    let mut p = valid_p(); p.characters[2] = p.characters[1] - 0.1; bad_ps.push(("c_dec", p));
    let mut p = valid_p(); p.inner[1] = -0.1; bad_ps.push(("in_dec", p));
    let mut p = valid_p(); p.opportunities[2] = 0.0; bad_ps.push(("o_dec_tail", p));
    let mut p = valid_p(); p.end_hangs[0] = -0.01; bad_ps.push(("eh_neg", p));
    let mut p = valid_p(); p.set_protrusions(vec![0.0], vec![0.0, 0.0]); bad_ps.push(("spro_len", p));
    let mut p = valid_p(); p.set_protrusions(vec![0.0, 0.0], vec![0.0, -1.0]); bad_ps.push(("epro_neg", p));
    let mut p = valid_p(); p.widths.clear(); bad_ps.push(("w_empty", p));
    let mut p = Paragraph::new(4.0); p.gaps.push(0.0); bad_ps.push(("empty_gap", p));
    let mut p = valid_p(); p.gaps[2] = 1e308; p.widths[2] = 1e308; bad_ps.push(("tail_span", p));
    for (label, mut p) in bad_ps {
        p.space = 0.0;
        let bad_all = Options { lines: Some(LineCount::Exactly(0)), shrink: 2.0, ..Options::default() };
        assert_eq!(solve(&p, &[100.0], &bad_all), Err(Invalid::Measure), "{label}");
        assert_eq!(ref_validate(&p, &[100.0], &bad_all), Err(Invalid::Measure), "{label}");
    }
    let mut zero_space = valid_p(); zero_space.space = 0.0;
    let both = Options { lines: Some(LineCount::Exactly(0)), shrink: f64::NAN, ..Options::default() };
    assert_eq!(solve(&zero_space, &[], &both), Err(Invalid::Measure));
    assert_eq!(solve(&zero_space, &[100.0, -1.0], &both), Err(Invalid::Measure));
    assert_eq!(solve(&zero_space, &[100.0], &both), Err(Invalid::LineCount));
    assert_eq!(solve(&zero_space, &[100.0], &Options { hanging: 1.5, ..Options::default() }), Err(Invalid::Policy));
    for sp in [0.0, -1.0, f64::NAN, f64::INFINITY] {
        let mut p = valid_p(); p.space = sp;
        assert_eq!(solve(&p, &[100.0], &Options::default()), Err(Invalid::Space));
        assert!(solve(&Paragraph::new(sp), &[100.0], &Options::default()).is_ok());
    }
}

#[test]
fn extreme_floats_and_clear_shrink_invariants() {
    let (mut scratch, opts) = (SolveScratch::default(), Options::default());
    let mut extreme = Paragraph::new(4.0);
    extreme.push_word(1e308, 1.0, 0); extreme.push_gap(0.0, 1); extreme.push_word(-1e308, 1.0, 0);
    assert_layout_bits_eq(&solve_with_scratch(&extreme, &[100.0, 50.0], &opts, &mut scratch).expect("pooled"), &solve(&extreme, &[100.0, 50.0], &opts).expect("fresh"), "1e308");
    let mut p = Paragraph::new(4.0);
    for i in 0..400usize { p.push_word(10.0, 2.0, 0); if i + 1 < 400 { p.push_gap(4.0, 1); } }
    p.set_protrusions(vec![0.5; 400], vec![0.5; 400]);
    p.shrink_to(32);
    assert_eq!(p.len(), 400, "shrink_to preserves live words");
    let (w_cap, g_cap) = (p.widths.capacity(), p.gaps.capacity());
    assert!(w_cap >= 401 && g_cap >= 400);
    assert!(solve_with_scratch(&p, &[120.0], &opts, &mut scratch).is_ok());
    let (sc_before, sw_before) = (scratch.cell_capacity(), scratch.word_capacity());
    assert!(sc_before >= 401 && sw_before >= 400);
    p.widths[0] = -42.0;
    p.clear(3.5);
    assert!(p.is_empty() && p.space().to_bits() == 3.5f64.to_bits() && p.widths.len() == 1);
    assert_eq!((p.widths[0].to_bits(), p.characters[0].to_bits(), p.inner[0].to_bits()), (0, 0, 0));
    assert!(p.start_protrusions.is_none() && p.end_protrusions.is_none());
    assert_eq!((p.widths.capacity(), p.gaps.capacity()), (w_cap, g_cap));
    p.shrink_to(32);
    assert!(p.capacity() <= 32 && p.widths.len() == 1);
    p.shrink_to(0);
    assert_eq!((p.capacity(), p.widths.len()), (0, 1));
    p.push_word(16.0, 2.0, 0);
    let mut fresh_p = Paragraph::new(3.5); fresh_p.push_word(16.0, 2.0, 0);
    assert_layout_bits_eq(&solve(&p, &[80.0], &opts).expect("reused"), &solve(&fresh_p, &[80.0], &opts).expect("new"), "after_clear");
    scratch.clear();
    assert_eq!((scratch.cell_capacity(), scratch.word_capacity()), (sc_before, sw_before));
    scratch.shrink_to(64, 16);
    assert!(scratch.cell_capacity() <= 64 && scratch.word_capacity() <= 16);
    scratch.shrink_to(0, 0);
    assert_eq!((scratch.cell_capacity(), scratch.word_capacity()), (0, 0));
}
