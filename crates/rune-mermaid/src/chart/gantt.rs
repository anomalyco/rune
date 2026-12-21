//! Gantt charts (`gantt`): sections of tasks as bars on a time axis, with `done`, `active`,
//! `crit`, `milestone` and `vert` tags, `after`/`until` links, durations and `excludes`.

use std::collections::{HashMap, HashSet, VecDeque};

use rune::Align;

use super::date::{self, DAY, Span, Step};
use super::{axis_x, bold, chart_room, ink, sanitize_fit_paint, small, soft, strong};
use crate::canvas::{Canvas, Measured, Scene, measure, measure_wrap, over_color, rounded_rect};
use crate::error::{ParseFail, Skipped, SourceLine};
use crate::{DiagramStyle, clean, clean_quoted, oklab_mix, statements};

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(crate) struct Tags {
    pub done: bool,
    pub active: bool,
    pub crit: bool,
    pub milestone: bool,
    /// A vertical marker across the chart rather than a bar.
    pub vert: bool,
}

#[derive(Debug)]
pub(crate) struct Task {
    pub name: String,
    pub section: Option<usize>,
    pub start: f64,
    pub end: f64,
    pub tags: Tags,
}

#[derive(Debug)]
pub(crate) struct Gantt {
    pub title: Option<String>,
    pub sections: Vec<String>,
    pub tasks: Vec<Task>,
    pub axis: String,
    pub tick: Option<Step>,
    /// Days left out of durations, drawn shaded.
    pub excludes: Excludes,
}

#[derive(Debug, Default)]
pub(crate) struct Excludes {
    /// By weekday, 0 Sunday.
    pub weekdays: [bool; 7],
    pub days: HashSet<i64>,
}

impl Excludes {
    pub(crate) fn any(&self) -> bool {
        self.weekdays.contains(&true) || !self.days.is_empty()
    }

    fn has(&self, day: i64) -> bool {
        self.weekdays[(day + 4).rem_euclid(7) as usize] || self.days.contains(&day)
    }
}

enum From {
    Prev,
    At(f64),
    After(Vec<String>),
}

enum To {
    At(f64),
    Span(Span),
    Until(Vec<String>),
}

struct Raw {
    name: String,
    section: Option<usize>,
    tags: Tags,
    id: Option<String>,
    from: From,
    to: To,
}

pub(crate) fn parse(header: SourceLine<'_>, body: &[SourceLine<'_>], max_items: usize) -> Result<Gantt, ParseFail> {
    let mut g = Gantt { title: None, sections: Vec::new(), tasks: Vec::new(), axis: "%Y-%m-%d".into(), tick: None, excludes: Excludes::default() };
    let mut format = "YYYY-MM-DD".to_owned();
    let (mut raws, mut inclusive, mut weekend_friday, mut weekends) = (Vec::new(), false, false, false);
    // `dateFormat` applies to every task, wherever it is set, so tasks are read after it.
    let mut lines: Vec<(usize, &str)> = Vec::new();
    for line in std::iter::once(header).chain(body.iter().copied()) {
        for stmt in statements(line.text) {
            let (word, rest) = stmt.split_once(char::is_whitespace).map_or((stmt, ""), |(w, r)| (w, r.trim()));
            match word {
                "dateFormat" if !rest.is_empty() => format = rest.to_owned(),
                "axisFormat" if !rest.is_empty() => g.axis = rest.to_owned(),
                "tickInterval" => g.tick = Step::parse(rest).or(g.tick),
                "inclusiveEndDates" => inclusive = true,
                "weekend" => weekend_friday = rest.eq_ignore_ascii_case("friday"),
                "title" => g.title = Some(clean_quoted(rest)).filter(|t| !t.is_empty()),
                "excludes" => {
                    let mut dates = false;
                    for part in rest.split([',', ' ']).map(str::trim).filter(|p| !p.is_empty()) {
                        if part.eq_ignore_ascii_case("weekends") {
                            weekends = true;
                        } else if let Some(wd) = WEEKDAYS.iter().position(|d| part.eq_ignore_ascii_case(d)) {
                            g.excludes.weekdays[wd] = true;
                        } else {
                            dates = true;
                        }
                    }
                    // Dates read once `dateFormat` is known.
                    if dates {
                        lines.push((line.line, stmt));
                    }
                }
                "includes" | "todayMarker" | "topAxis" | "weekday" | "displayMode" | "click" | "accTitle" | "accDescr" => {}
                _ => lines.push((line.line, stmt)),
            }
        }
    }
    if weekends {
        let (a, b) = if weekend_friday { (5, 6) } else { (6, 0) };
        g.excludes.weekdays[a] = true;
        g.excludes.weekdays[b] = true;
    }
    let mut skipped = Skipped::default();
    for (line_no, stmt) in lines {
        if let Some(rest) = stmt.strip_prefix("excludes") {
            for part in rest.split([',', ' ']).map(str::trim).filter(|p| !p.is_empty()) {
                if let Some(t) = date::parse(part, &format) {
                    g.excludes.days.insert((t / DAY).floor() as i64);
                }
            }
            continue;
        }
        if let Some(rest) = stmt.strip_prefix("section") {
            if g.sections.len() + raws.len() >= max_items {
                return Err(ParseFail::ItemLimit { limit: max_items, kind: "items" });
            }
            g.sections.push(clean(rest));
            continue;
        }
        let Some((name, meta)) = stmt.split_once(':') else {
            skipped.record(line_no, stmt);
            continue;
        };
        let section = g.sections.len().checked_sub(1);
        if let Some(r) = task(clean(name), section, meta, &format, inclusive) {
            if g.sections.len() + raws.len() >= max_items {
                return Err(ParseFail::ItemLimit { limit: max_items, kind: "items" });
            }
            raws.push(r);
        } else {
            skipped.record(line_no, stmt);
        }
    }
    g.tasks = resolve(&raws, &g.excludes);
    if g.tasks.is_empty() {
        return Err(skipped.into_no_items());
    }
    Ok(g)
}

const WEEKDAYS: [&str; 7] = ["sunday", "monday", "tuesday", "wednesday", "thursday", "friday", "saturday"];

/// `crit, active, id, after a b, 3d` and the shorter forms.
fn task(name: String, section: Option<usize>, meta: &str, format: &str, inclusive: bool) -> Option<Raw> {
    let mut iter = meta.split(',').map(str::trim).peekable();
    let mut tags = Tags::default();
    while let Some(&first) = iter.peek() {
        match first {
            "done" => tags.done = true,
            "active" => tags.active = true,
            "crit" => tags.crit = true,
            "milestone" => tags.milestone = true,
            "vert" => tags.vert = true,
            _ => break,
        }
        iter.next();
    }
    let (id, from, to) = match (iter.next(), iter.next(), iter.next(), iter.next()) {
        (Some(to), None, None, None) => (None, From::Prev, to),
        (Some(from), Some(to), None, None) => (None, from_spec(from, format)?, to),
        (Some(id), Some(from), Some(to), None) => ((!id.is_empty()).then(|| id.to_owned()), from_spec(from, format)?, to),
        _ => return None,
    };
    let to = if let Some(ids) = to.strip_prefix("until ") {
        To::Until(ids.split_whitespace().map(str::to_owned).collect())
    } else if let Some(s) = date::span(to) {
        To::Span(s)
    } else {
        // `inclusiveEndDates` makes an end date the last day of the task, not the day after.
        To::At(date::parse(to, format)? + if inclusive { DAY } else { 0.0 })
    };
    Some(Raw { name, section, tags, id, from, to })
}

fn from_spec(s: &str, format: &str) -> Option<From> {
    match s.strip_prefix("after ") {
        Some(ids) => Some(From::After(ids.split_whitespace().map(str::to_owned).collect())),
        None => date::parse(s, format).map(From::At),
    }
}

/// Starts and ends for every task that has them, following links in any order; a task left
/// without one (a link to nothing, a loop) is dropped.
fn resolve(raws: &[Raw], excludes: &Excludes) -> Vec<Task> {
    let ids: HashMap<&str, usize> = raws.iter().enumerate().filter_map(|(i, r)| Some((r.id.as_deref()?, i))).collect();
    let mut deps_of: Vec<Vec<usize>> = vec![Vec::new(); raws.len()];
    let mut rem_deps: Vec<usize> = vec![0; raws.len()];
    let mut ready: VecDeque<usize> = VecDeque::new();
    for (i, r) in raws.iter().enumerate() {
        let mut deps = 0usize;
        let mut possible = true;
        let from_links = match &r.from {
            From::At(_) => None,
            From::Prev => {
                if let Some(p) = i.checked_sub(1) {
                    deps_of[p].push(i);
                    deps += 1;
                } else {
                    possible = false;
                }
                None
            }
            From::After(names) => Some(names.as_slice()),
        };
        let to_links = match &r.to {
            To::At(_) | To::Span(_) => None,
            To::Until(names) => Some(names.as_slice()),
        };
        if possible {
            for names in [from_links, to_links].into_iter().flatten() {
                let mut any = false;
                for name in names {
                    if let Some(&k) = ids.get(name.as_str()) {
                        deps_of[k].push(i);
                        deps += 1;
                        any = true;
                    }
                }
                if !any {
                    possible = false;
                    break;
                }
            }
        }
        // Keep one unreachable count when a link names nothing so `i` never reaches zero.
        rem_deps[i] = deps + usize::from(!possible);
        if possible && deps == 0 {
            ready.push_back(i);
        }
    }
    let mut times: Vec<Option<(f64, f64)>> = vec![None; raws.len()];
    while let Some(i) = ready.pop_front() {
        let r = &raws[i];
        let linked = |names: &[String], pick: fn(&(f64, f64)) -> f64, best: fn(f64, f64) -> f64| -> Option<f64> {
            let mut acc: Option<f64> = None;
            for n in names {
                let Some(&k) = ids.get(n.as_str()) else { continue };
                let v = pick(times[k].as_ref()?);
                acc = Some(match acc {
                    Some(cur) => best(cur, v),
                    None => v,
                });
            }
            acc
        };
        let start = match &r.from {
            From::At(t) => Some(*t),
            From::Prev => i.checked_sub(1).and_then(|p| times[p]).map(|t| t.1),
            From::After(names) => linked(names, |t| t.1, f64::max),
        };
        let Some(start) = start else { continue };
        let end = match &r.to {
            To::At(t) => Some(*t),
            To::Span(s) => Some(skip_excluded(start, s.after(start), excludes)),
            To::Until(names) => linked(names, |t| t.0, f64::min),
        };
        let Some(end) = end else { continue };
        times[i] = Some((start, end.max(start)));
        for &dep in &deps_of[i] {
            rem_deps[dep] -= 1;
            if rem_deps[dep] == 0 {
                ready.push_back(dep);
            }
        }
    }
    raws.iter()
        .zip(times)
        .filter_map(|(r, t)| t.map(|(start, end)| Task { name: r.name.clone(), section: r.section, start, end, tags: r.tags }))
        .collect()
}

/// `end` pushed back a day for each excluded day from `start` up to it.
fn skip_excluded(start: f64, mut end: f64, excludes: &Excludes) -> f64 {
    const MAX_DAYS: usize = 3660;
    const FAST_BOUND: f64 = 1.0e18;
    if !excludes.any() {
        return end;
    }
    let mut day = (start / DAY).floor() as i64;
    let mut limit = MAX_DAYS;
    // Below `2^60`, `DAY` (`2^10 * 84_375`) is an even multiple of every crossed ULP; requiring
    // an integer ms value or `|end| >= MAX_DAYS * DAY` avoids multi-exponent double rounding.
    let exact_jump = end.fract() == 0.0 || end.abs() >= MAX_DAYS as f64 * DAY;
    if excludes.days.is_empty() && start.abs() < FAST_BOUND && end.abs() < FAST_BOUND && exact_jump {
        if day as f64 * DAY >= end {
            return end;
        }
        let excluded = excludes.weekdays.iter().filter(|&&b| b).count();
        if excluded == 7 {
            return end + MAX_DAYS as f64 * DAY;
        }
        let kept = 7 - excluded;
        let whole_days = ((end - day as f64 * DAY) / DAY).floor().clamp(0.0, MAX_DAYS as f64) as usize;
        // Leave at least one non-excluded day so the tail loop stops on the exact boundary day.
        let weeks = (whole_days.saturating_sub(1) / kept).min(MAX_DAYS / 7);
        if weeks > 0 {
            day += (weeks * 7) as i64;
            end += (weeks * excluded) as f64 * DAY;
            limit -= weeks * 7;
        }
    }
    for d in (day..).take(limit) {
        if d as f64 * DAY >= end {
            break;
        }
        if excludes.has(d) {
            end += DAY;
        }
    }
    end
}

/// Section hues: the series palette without its reds, which mean `crit`.
const SECTION_HUES: [f32; 8] = [255.0, 150.0, 70.0, 305.0, 195.0, 110.0, 280.0, 225.0];
const CRIT: f32 = 25.0;

fn section_hue(s: usize) -> f32 {
    SECTION_HUES[s % SECTION_HUES.len()]
}

const BAR: f32 = 22.0;
const PITCH: f32 = 28.0;

pub(crate) fn draw(g: &Gantt, paint: &DiagramStyle) -> Option<Scene> {
    let small = small(paint);
    let bold = bold(small);
    let w = chart_room(paint, 120.0);
    // One pass splits vertical markers from bar rows, keeping each side in source order.
    let (marks, rows): (Vec<&Task>, Vec<&Task>) = g.tasks.iter().partition(|t| t.tags.vert);
    let side = (w * 0.28).floor();
    let titles: Vec<Measured> = g.sections.iter().map(|s| measure_wrap(s, bold, (side - 16.0).max(24.0))).collect();
    let left = rows.iter().filter_map(|t| t.section)
        .map(|s| titles[s].size[0] + 16.0)
        .fold(0.0, f32::max)
        .min(side);
    let (x0, x1) = (left + 4.0, w - 4.0);
    let lo = g.tasks.iter().map(|t| t.start).fold(f64::MAX, f64::min);
    let mut hi = g.tasks.iter().map(|t| t.end).fold(f64::MIN, f64::max);
    if hi - lo < 1.0 {
        hi = lo + DAY;
    }
    let sx = |t: f64| x0 + ((t - lo) / (hi - lo)) as f32 * (x1 - x0);

    let mark_labels: Vec<Measured> = marks.iter().map(|t| measure(&t.name, small)).collect();
    let top = mark_labels.iter().map(|m| m.size[1] + 6.0).fold(0.0, f32::max);
    let bottom = top + rows.len() as f32 * PITCH + 4.0;
    let mut c = Canvas::default();

    // Section bands, then shaded excluded days, then the grid, then bars.
    let mut r0 = 0;
    while r0 < rows.len() {
        let sec = rows[r0].section;
        let r1 = rows[r0..].iter().position(|t| t.section != sec).map_or(rows.len(), |n| r0 + n);
        let (y0, y1) = (top + r0 as f32 * PITCH, top + r1 as f32 * PITCH + if r1 == rows.len() { 4.0 } else { 0.0 });
        if let Some(s) = sec {
            c.fill(vec![[0.0, y0], [x1, y0], [x1, y1], [0.0, y1]], strong(paint, section_hue(s)).alpha(0.07));
            c.label(&titles[s], [left / 2.0, (y0 + y1) / 2.0], bold, paint.text, Align::Center);
        }
        r0 = r1;
    }
    let (d0, d1) = ((lo / DAY).floor() as i64, (hi / DAY).ceil() as i64);
    if g.excludes.any() && d1 - d0 <= 400 {
        for day in (d0..d1).filter(|&d| g.excludes.has(d)) {
            let (a, b) = (sx(day as f64 * DAY).max(x0), sx((day + 1) as f64 * DAY).min(x1));
            c.fill(vec![[a, top], [b, top], [b, bottom], [a, bottom]], paint.text.alpha(0.05));
        }
    }
    let probe = measure(&date::format(lo, &g.axis), small).size[0] + 16.0;
    let step = g.tick.unwrap_or_else(|| {
        let px = |s: Step| s.len() / (hi - lo) * (x1 - x0) as f64;
        Step::LADDER.into_iter().find(|&s| px(s) >= probe as f64 && (hi - lo) / s.len() <= 40.0).unwrap_or(Step::Months(60))
    });
    let ticks: Vec<(f32, Measured)> = step.ticks(lo, hi, 200).into_iter().map(|t| (sx(t), measure(&date::format(t, &g.axis), small))).collect();
    axis_x(&mut c, &ticks, [x0, x1], [top, bottom], small, paint);

    // Markers under the bars, so a bar's text stays whole.
    for (t, m) in marks.iter().zip(&mark_labels) {
        let x = sx(t.start);
        let color = if t.tags.crit { strong(paint, CRIT) } else { paint.muted };
        c.dashed(&[[x, top - 2.0], [x, bottom]], 1.25, color, 4.0, 3.0);
        c.label_at(m, [(x - m.size[0] / 2.0).clamp(0.0, (x1 - m.size[0]).max(0.0)), 0.0], small, color, Align::Start);
    }
    for (r, t) in rows.iter().enumerate() {
        let y = top + r as f32 * PITCH + (PITCH - BAR) / 2.0 + 2.0;
        let h = if t.tags.crit { CRIT } else { section_hue(t.section.unwrap_or(0)) };
        let (mut fill, mut border, mut width) = (soft(paint, h), strong(paint, h), 1.0);
        if t.tags.active {
            fill = oklab_mix(fill, paint.surface, 0.55);
            width = 1.5;
        }
        if t.tags.done {
            fill = over_color(paint.text.alpha(0.12), paint.surface);
            if !t.tags.crit {
                border = paint.node_border;
            }
        }
        let m = measure(&t.name, small);
        let (a, b) = (sx(t.start), sx(t.end).max(sx(t.start) + 2.0));
        let mid = y + BAR / 2.0;
        if t.tags.milestone {
            let r = BAR / 2.0;
            c.shape(vec![[a, mid - r], [a + r, mid], [a, mid + r], [a - r, mid]], fill, border, width);
            let x = if a + r + 6.0 + m.size[0] <= x1 { a + r + 6.0 } else { (a - r - 6.0 - m.size[0]).max(0.0) };
            c.label_at(&m, [x, mid - m.size[1] / 2.0], small, paint.text, Align::Start);
            continue;
        }
        c.shape(rounded_rect(a, y, b, y + BAR, 3.0), fill, border, width);
        let at = if m.size[0] + 12.0 <= b - a {
            ((a + b - m.size[0]) / 2.0, ink(fill))
        } else if b + 6.0 + m.size[0] <= x1 {
            (b + 6.0, paint.text)
        } else {
            ((a - 6.0 - m.size[0]).max(0.0), paint.text)
        };
        c.label_at(&m, [at.0, mid - m.size[1] / 2.0], small, at.1, Align::Start);
    }
    c.finish_fit(&sanitize_fit_paint(paint))
}

#[cfg(test)]
#[path = "gantt_tests.rs"]
mod tests;

#[cfg(test)]
mod resolve_tests {
    use std::collections::HashSet;

    use super::{DAY, Excludes, From, Raw, Tags, To, resolve, skip_excluded};

    fn raw(name: &str, id: Option<&str>, from: From, to: To) -> Raw {
        Raw { name: name.to_owned(), section: None, tags: Tags::default(), id: id.map(str::to_owned), from, to }
    }

    fn names(list: &[&str]) -> Vec<String> {
        list.iter().map(|s| (*s).to_owned()).collect()
    }

    #[test]
    fn resolve_preserves_order_links_duplicates_and_cycles() {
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
}
