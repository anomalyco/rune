//! RollingText as rolling-number: wheels keyed by digit place, columns that slide, a new digit
//! that holds below its slot while room opens, and a spring that carries its velocity.

use rune::ElementInfo;
use rune::text::TextSystem;
use rune::{Cx, El, Env, Runtime, TextStyle};
use rune_kit::{Kit, RollingText};

pub struct S {
    pub text: String,
    pub reduced: bool,
    pub trailing: bool,
}

fn view(s: &S, _: &mut Cx<S>) -> El {
    let k = Kit::neutral(true);
    let mut l = RollingText::new("n", s.text.clone()).font(k.ty.mono).reduced_motion(s.reduced);
    if s.trailing {
        l = l.trailing();
    }
    let slot = rune::row().w(240.0).padding(20.0).motion(RollingText::SPRING);
    rune::col().child(if s.trailing { slot.justify_end() } else { slot }.child(l.build(&k)))
}

pub fn runtime(text: &str) -> Runtime<S> {
    with(text, false, false)
}

fn with(text: &str, reduced: bool, trailing: bool) -> Runtime<S> {
    let mut rt = Runtime::new(S { text: text.into(), reduced, trailing }, view, (400.0, 120.0), Env::new(true, 2.0));
    rt.frame(0.0);
    rt
}

pub fn retext(rt: &mut Runtime<S>, text: &str) {
    rt.update(|s, _| s.text = text.into());
}

/// The label's columns, leaving ones included, in tree order.
pub fn columns<T>(rt: &Runtime<T>, label: &str) -> Vec<ElementInfo> {
    let prefix = format!("{label}.");
    rt.elements().into_iter().filter(|e| e.key.as_deref().and_then(|k| k.strip_prefix(&prefix)).is_some_and(|id| id.bytes().all(|b| b.is_ascii_digit()))).collect()
}

pub fn part<T>(rt: &Runtime<T>, column: &ElementInfo, suffix: &str) -> Option<ElementInfo> {
    let key = format!("{}{suffix}", column.key.as_deref()?);
    rt.elements().into_iter().find(|e| e.key.as_deref() == Some(key.as_str()))
}

/// The face a column shows in its slot: the wheel face nearest the slot, or a symbol's glyph.
pub fn face<T>(rt: &Runtime<T>, c: &ElementInfo) -> String {
    let t = part(rt, c, ".t").expect("every column has its text");
    if let Some(text) = t.text {
        return text;
    }
    let prefix = format!("{}.t.", c.key.as_deref().unwrap());
    rt.elements().into_iter()
        .filter(|e| e.key.as_deref().is_some_and(|k| k.starts_with(&prefix)))
        .min_by(|a, b| (a.rect[1] - c.rect[1]).abs().total_cmp(&(b.rect[1] - c.rect[1]).abs()))
        .and_then(|e| e.text)
        .unwrap_or_default()
}

/// What the label shows once its leaving columns are gone.
pub fn shown<T>(rt: &Runtime<T>, label: &str) -> String {
    columns(rt, label).iter().filter(|c| !c.exiting).map(|c| face(rt, c)).collect()
}

/// How far a wheel's reel has rolled up from its base, in lines (fractional while it rolls).
pub fn roll<T>(rt: &Runtime<T>, c: &ElementInfo) -> f32 {
    let reel = part(rt, c, ".t").unwrap();
    (c.rect[1] - reel.rect[1]) / c.rect[3]
}

fn settle<T>(rt: &mut Runtime<T>) {
    for _ in 0..240 {
        rt.frame(1.0 / 120.0);
    }
}

#[test]
fn a_carry_rolls_every_wheel_one_face_up_together_and_lands_exactly() {
    let mut rt = runtime("199");
    let cols = columns(&rt, "n");
    let rest: Vec<f32> = cols.iter().map(|c| roll(&rt, c)).collect();
    retext(&mut rt, "200");
    let mut paths: Vec<Vec<f32>> = vec![Vec::new(); 3];
    for _ in 0..120 {
        rt.frame(1.0 / 120.0);
        let now = columns(&rt, "n");
        assert_eq!(now.len(), 3, "no column comes or goes in a carry");
        for (i, c) in now.iter().enumerate() {
            paths[i].push(roll(&rt, c) - rest[i]);
        }
    }
    for p in &paths {
        assert!(p.windows(2).all(|w| w[1] >= w[0] - 1e-4), "each wheel rolls only up: {p:?}");
        assert!((p.last().unwrap() - 1.0).abs() < 1e-3, "one face: {}", p.last().unwrap());
        assert!(p[3] > 0.05 && p[3] < 0.9, "and it rolls, not jumps: {}", p[3]);
    }
    for f in 0..120 {
        assert!((paths[0][f] - paths[2][f]).abs() < 1e-4 && (paths[1][f] - paths[2][f]).abs() < 1e-4, "the wheels roll together, with no lag (frame {f})");
    }
    assert_eq!(shown(&rt, "n"), "200");
    retext(&mut rt, "199");
    settle(&mut rt);
    assert_eq!(shown(&rt, "n"), "199", "and back down");
}

#[test]
fn growing_a_digit_holds_it_below_its_slot_while_room_opens_then_rises() {
    let mut rt = runtime("999");
    let x0 = columns(&rt, "n")[0].rect[0];
    retext(&mut rt, "1,000");
    rt.frame(1.0 / 120.0);
    let cols = columns(&rt, "n");
    assert_eq!(cols.len(), 5);
    let one = cols[0].clone();
    let rise = |rt: &Runtime<S>| {
        let r = part(rt, &one, ".r").unwrap();
        r.rect[1] - one.rect[1]
    };
    let h = one.rect[3];
    let mut ys = vec![rise(&rt)];
    let mut comma = Vec::new();
    let mut lead_x = Vec::new();
    for _ in 0..90 {
        rt.frame(1.0 / 120.0);
        ys.push(rise(&rt));
        let c = columns(&rt, "n");
        comma.push(part(&rt, &c[1], ".t").unwrap().opacity);
        lead_x.push(c[2].rect[0]);
    }
    // 14 % of 0.5 s is 70 ms: 8 frames at 120 Hz.
    assert!(ys[..8].iter().all(|y| (y - h).abs() < 0.01), "the new 1 waits a line below: {:?}", &ys[..10]);
    assert!(ys[12] < h - 0.5 && ys.windows(2).all(|w| w[1] <= w[0] + 1e-3), "then rises: {:?}", &ys[..20]);
    assert!(ys.last().unwrap().abs() < 0.05, "and lands on the line");
    assert!(comma[..7].iter().all(|o| *o < 0.01), "the comma waits for it: {:?}", &comma[..10]);
    assert!(*comma.last().unwrap() > 0.99);
    assert!((cols[0].rect[0] - x0).abs() < 0.5, "the 1 opens where the 9 was");
    assert!(lead_x.windows(2).all(|w| w[1] >= w[0] - 0.01) && lead_x.last().unwrap() > &(x0 + 10.0), "the old 9 slides right: {:?}", &lead_x[..12]);
    settle(&mut rt);
    assert_eq!(shown(&rt, "n"), "1,000");
    retext(&mut rt, "999");
    settle(&mut rt);
    assert_eq!(shown(&rt, "n"), "999");
}

#[test]
fn a_shrinking_number_fades_its_leading_digit_in_place() {
    let mut rt = runtime("10");
    let one = columns(&rt, "n")[0].clone();
    retext(&mut rt, "9");
    let mut fades = Vec::new();
    for _ in 0..60 {
        rt.frame(1.0 / 120.0);
        if let Some(c) = columns(&rt, "n").into_iter().find(|c| c.key == one.key) {
            assert!(c.exiting && (c.rect[0] - one.rect[0]).abs() < 0.01 && (c.rect[1] - one.rect[1]).abs() < 0.01, "it fades where it was: {:?}", c.rect);
            fades.push(c.opacity);
        }
    }
    assert!(fades.len() > 10 && fades.windows(2).all(|w| w[1] <= w[0] + 1e-4), "{fades:?}");
    settle(&mut rt);
    assert_eq!(shown(&rt, "n"), "9");
}

#[test]
fn a_burst_retargets_from_where_the_wheel_is_with_its_velocity() {
    let mut rt = runtime("1");
    let ones = |rt: &Runtime<S>| columns(rt, "n").into_iter().rfind(|c| !c.exiting).unwrap();
    let start = roll(&rt, &ones(&rt));
    let mut ys = Vec::new();
    for (i, v) in ["2", "3", "4", "5", "14", "8"].iter().enumerate() {
        retext(&mut rt, v);
        for _ in 0..if i < 4 { 17 } else { 18 } {
            rt.frame(1.0 / 120.0);
            ys.push(roll(&rt, &ones(&rt)) - start);
        }
    }
    settle(&mut rt);
    assert_eq!(shown(&rt, "n"), "8");
    let v: Vec<f32> = ys.windows(2).map(|w| (w[1] - w[0]) * 120.0).collect();
    let jerk = v.windows(2).map(|w| (w[1] - w[0]).abs()).fold(0.0, f32::max);
    // Retargeting only changes the pull: at most ω² × distance (20² × 9.5 rows) per second.
    assert!(jerk < 400.0 * 9.5 / 120.0 * 1.1, "no update kicks the reel: largest change {jerk} rows/s in a frame");
    // 14 → 8 lands while the reel still rises toward 14: it carries on up before it turns.
    let turn = 4 * 17 + 18;
    assert!(ys[turn] > ys[turn - 1], "the reel keeps its upward velocity through the reversal: {:?}", &ys[turn - 2..turn + 3]);
    let peak = ys.iter().cloned().fold(f32::MIN, f32::max);
    assert!(peak < 13.0 && peak > 9.0, "5 → 14 heads up, 14 → 8 turns back down without overshooting far: {peak}");
}

#[test]
fn reduced_motion_lands_wheels_at_once() {
    let mut rt = with("0:30", true, false);
    retext(&mut rt, "0:29");
    rt.frame(1.0 / 120.0);
    assert_eq!(shown(&rt, "n"), "0:29");
}

#[test]
fn a_trailing_label_grows_to_the_left_and_its_unit_holds_still() {
    let mut rt = with("9s", false, true);
    let s_x = |rt: &Runtime<S>| columns(rt, "n").into_iter().rfind(|c| !c.exiting).unwrap().rect[0];
    let x0 = s_x(&rt);
    retext(&mut rt, "10s");
    let mut drift = 0.0f32;
    for _ in 0..90 {
        rt.frame(1.0 / 120.0);
        drift = drift.max((s_x(&rt) - x0).abs());
    }
    assert!(drift < 0.5, "the s holds still: {drift}");
    settle(&mut rt);
    assert_eq!(shown(&rt, "n"), "10s");
    retext(&mut rt, "100s");
    settle(&mut rt);
    assert_eq!(shown(&rt, "n"), "100s");
}

/// "Copy password" → "Copied, clears in 0:30": "Cop" stays where it was, and no letter of
/// "password" glides across to "clears" (its "a" and "s" sit as far from the end of the prose
/// before the number as they did in "password").
#[test]
fn a_new_phrase_keeps_its_shared_prefix_still_and_glides_no_stray_letter() {
    let mut rt = runtime("Copy password");
    let before: Vec<(Option<String>, String, f32)> = columns(&rt, "n").iter().map(|c| (c.key.clone(), face(&rt, c), c.rect[0])).collect();
    let old = |c: &ElementInfo| before.iter().find(|b| b.0 == c.key).cloned();
    retext(&mut rt, "Copied, clears in 0:30");
    rt.frame(1.0 / 120.0);
    let kept: String = columns(&rt, "n").iter().filter(|c| !c.exiting).filter_map(|c| old(c).map(|b| b.1)).collect();
    assert_eq!(kept, "Cop");
    let mut drift = 0.0f32;
    for _ in 0..90 {
        rt.frame(1.0 / 120.0);
        for c in columns(&rt, "n") {
            if let Some(b) = old(&c) {
                drift = drift.max((c.rect[0] - b.2).abs());
            }
        }
    }
    assert!(drift < 0.5, "what stays holds still and what leaves fades where it stood: {drift}");
    settle(&mut rt);
    assert_eq!(shown(&rt, "n"), "Copied, clears in 0:30");
}

#[test]
fn the_label_reads_as_text_in_lookups() {
    let mut rt = runtime("Import 3 items");
    let by_text = |rt: &Runtime<S>, text: &str| rt.elements().into_iter().find(|e| e.text.as_deref() == Some(text)).and_then(|e| e.key);
    assert_eq!(by_text(&rt, "Import 3 items").as_deref(), Some("n"));
    retext(&mut rt, "Importing…");
    rt.frame(0.0);
    assert_eq!(by_text(&rt, "Importing…").as_deref(), Some("n"));
    assert_eq!(by_text(&rt, "Import 3 items"), None);
}

struct Pair {
    text: String,
    font: TextStyle,
}

/// The label rolled, and below it the same string as one text.
fn pair_view(s: &Pair, _: &mut Cx<Pair>) -> El {
    let k = Kit::neutral(true);
    rune::col()
        .padding(20.0)
        .child(rune::row().child(RollingText::new("pair", s.text.clone()).font(s.font).build(&k)))
        .child(rune::row().child(rune::text(s.text.clone()).font(s.font).key("plain")))
}

#[test]
fn a_rolled_label_is_as_wide_as_the_same_string_set_as_one_text() {
    const INTER: &[u8] = include_bytes!("../../../../themes/opencode/assets/fonts/InterVariable.ttf");
    const PLEX: &[u8] = include_bytes!("../../../../themes/opencode/assets/fonts/IBMPlexMono-Regular.ttf");
    let plex = TextStyle::new(11.0, 400.0).mono();
    let inter = TextStyle::new(13.0, 400.0);
    for (text, font) in [("Copy password", plex), ("Copy password", inter), ("AVATAR Tokyo, WAVE", inter), ("$1,240.50", inter), ("Used 12 tools", inter)] {
        let fonts = TextSystem::new(&[INTER, PLEX], ("Inter", "IBM Plex Mono"));
        let mut rt = Runtime::with_text(Pair { text: text.into(), font }, pair_view, (600.0, 120.0), Env::new(true, 2.0), fonts);
        rt.frame(0.0);
        let rolled = rt.presented("pair").unwrap().0[2];
        let plain = rt.presented("plain").unwrap().0[2];
        assert!((rolled - plain).abs() <= 0.5, "{text:?}: rolled {rolled} vs one text {plain}");
        assert_eq!(shown(&rt, "pair"), text);
    }
}

/// A count that mounts with a fade and changes soon after rolls its wheel.
#[test]
fn a_digit_changing_soon_after_the_label_fades_in_rolls() {
    fn view(s: &(String, bool), _cx: &mut Cx<(String, bool)>) -> El {
        let k = Kit::neutral(true);
        let mut row = rune::row().key("trigger").h(28.0);
        if s.1 {
            row = row.child(RollingText::new("count", s.0.clone()).font(k.ty.body).build(&k));
        }
        rune::col().w_full().child(row)
    }
    for wait in [0.5_f32, 1.0] {
        let mut rt = Runtime::new(("Used 1".to_string(), false), view, (400.0, 100.0), Env::new(true, 2.0));
        rt.frame(0.0);
        rt.update(|s, _| s.1 = true);
        for _ in 0..(wait * 120.0) as usize {
            rt.frame(1.0 / 120.0);
        }
        assert!(rt.presented("count").unwrap().1 > 0.99, "the label has faded in");
        let wheel = columns(&rt, "count").into_iter().last().unwrap();
        let before = roll(&rt, &wheel);
        rt.update(|s, _| s.0 = "Used 2".into());
        rt.frame(1.0 / 60.0);
        let mid = roll(&rt, &columns(&rt, "count").into_iter().last().unwrap()) - before;
        assert!(mid > 0.02 && mid < 0.9, "wait {wait}s: the wheel rolls: {mid}");
        settle(&mut rt);
        assert_eq!(shown(&rt, "count"), "Used 2");
    }
}

#[test]
fn inside_a_growth_row_its_width_springs_under_animate_layout() {
    fn view(s: &(String, bool, bool), _cx: &mut Cx<(String, bool, bool)>) -> El {
        let k = Kit::neutral(true);
        let row_of = |key: &str, label: &str| {
            let mut row = rune::row().key("trigger").h(28.0)
                .child(RollingText::new(key, label.to_owned()).font(k.ty.body).build(&k))
                .child(rune::el().key(format!("{key}-chevron")).size(14.0, 14.0));
            if s.1 { row = row.animate_layout(); }
            row
        };
        let mut stack = rune::col().w_full().growth(rune::GrowthSpec::default())
            .child(rune::col().key("r0").w_full().child(row_of("count", &s.0)));
        if s.2 {
            stack = stack.child(rune::col().key("r1").w_full().child(row_of("fresh", "Used 1 tool")));
        }
        stack
    }
    let chevron_x = |rt: &Runtime<(String, bool, bool)>| rt.elements().into_iter()
        .find(|e| e.key.as_deref() == Some("count-chevron")).unwrap().rect[0];
    for animate in [false, true] {
        let mut rt = Runtime::new(("Used 1 tool".to_string(), animate, false), view, (400.0, 100.0), Env::new(true, 2.0));
        rt.frame(0.0);
        let from = chevron_x(&rt);
        rt.update(|s, _| { s.0 = "Used 12 tools".into(); s.2 = true; });
        let mut xs = Vec::new();
        for f in 0..120 {
            rt.frame(1.0 / 120.0);
            if f == 0 {
                assert!(
                    columns(&rt, "fresh").iter().all(|e| e.opacity == 1.0),
                    "a newly mounted growth row's columns ride the row instead of entering"
                );
            }
            xs.push(chevron_x(&rt));
        }
        let to = *xs.last().unwrap();
        assert!(to > from + 10.0, "the label widens: {from} → {to}");
        let step = xs.windows(2).map(|w| (w[1] - w[0]).abs()).fold((xs[0] - from).abs(), f32::max);
        if animate {
            assert!(step < (to - from) / 4.0, "the width springs: a {step}pt step of {}", to - from);
        } else {
            assert!(step > (to - from) * 0.9, "a growth row's contents snap by default: {step}pt");
        }
    }
}

/// A header's usage group: context and cost as trailing labels in a row that slides.
struct Usage {
    cents: i64,
    tokens: u64,
}

fn usage_view(s: &Usage, _: &mut Cx<Usage>) -> El {
    let k = Kit::neutral(true);
    let font = TextStyle::new(12.0, 440.0).lh(16.0).features("'tnum' 1");
    let label = |key: &str, t: String| RollingText::new(key, t).font(font).duration(0.36).trailing().build(&k);
    let tokens = if s.tokens >= 1_000 { format!("{:.1}K", s.tokens as f64 / 1e3) } else { s.tokens.to_string() };
    rune::row().key("header").w(300.0).h(32.0).px(10.0).gap(8.0).center_y()
        .child(rune::row().center_y().shrink().child(rune::text("Refactor the session list so pinned rows keep their place").font(TextStyle::new(13.0, 530.0)).truncate()))
        .child(rune::spacer())
        .child(rune::row().key("usage").gap(6.0).center_y().motion(rune_kit::RollingText::SPRING)
            .child(rune::el().key("ring").size(14.0, 14.0))
            .child(label("ctx", tokens))
            .child(label("cost", format!("${}.{:02}", s.cents / 100, s.cents % 100))))
}

/// How far a path goes the wrong way: against its net travel, or out and back if it has none.
fn wrong_way(xs: &[f32]) -> f32 {
    let (first, last) = (xs[0], xs[xs.len() - 1]);
    let net = last - first;
    if net.abs() < 0.25 {
        return xs.iter().map(|x| (x - first).abs()).fold(0.0, f32::max);
    }
    let dir = net.signum();
    let back = xs.iter().map(|x| (first - x) * dir).fold(0.0, f32::max);
    let past = xs.iter().map(|x| (x - last) * dir).fold(0.0, f32::max);
    back.max(past)
}

/// The cost rises past a round number in a sliding usage group: every column holds its place
/// or moves one way; none drifts out and back.
#[test]
fn trailing_labels_in_a_sliding_row_never_reverse() {
    let mut rt = Runtime::new(Usage { cents: 42, tokens: 12_345 }, usage_view, (400.0, 80.0), Env::new(true, 2.0));
    rt.frame(0.0);
    let before = rt.presented("cost").unwrap().0[0];
    for (cents, tokens) in [(7, 1_400), (996, 98_000)] {
        rt.update(|s, _| { s.cents += cents; s.tokens += tokens; });
        let mut paths: Vec<(String, Vec<f32>)> = Vec::new();
        for _ in 0..120 {
            rt.frame(1.0 / 120.0);
            for c in columns(&rt, "cost").into_iter().chain(columns(&rt, "ctx")) {
                let key = c.key.clone().unwrap();
                match paths.iter_mut().find(|p| p.0 == key) {
                    Some(p) => p.1.push(c.rect[0]),
                    None => paths.push((key, vec![c.rect[0]])),
                }
            }
        }
        for (key, xs) in paths {
            let w = wrong_way(&xs);
            assert!(w < 0.5, "{key} goes {w:.2} pt the wrong way: {:?}", &xs[..xs.len().min(30)]);
        }
    }
    assert!(rt.presented("cost").unwrap().0[0] < before - 5.0, "the cost widens to the left");
    assert_eq!(shown(&rt, "cost"), "$10.45");
}

#[test]
fn rolling_number_motion_gate() {
    use rune::motion_gate::{self, Run};
    let row = |name: &str, steps: &'static [&'static str], gap: f64| -> (String, motion_gate::Job) {
        (format!("rolling-number/{name}"), Box::new(move || {
            let mut r = Run::new(runtime(steps[0]), 120.0);
            r.idle(0.3);
            r.step();
            for s in &steps[1..] {
                r.act(s, |rt| retext(rt, s));
                r.play(gap);
            }
            r.play(0.8);
            r.rec
        }))
    };
    motion_gate::gate_rows(vec![
        row("carry", &["9", "10", "9", "199", "200"], 0.7),
        row("thousands", &["999", "1,000", "999"], 0.7),
        row("currency", &["$9.99", "$10.00", "$1,240.50", "$980.25", "+$42.10", "-$42.10"], 0.7),
        row("burst", &["1", "2", "3", "4", "5", "14", "8"], 0.14),
        row("inline", &["Used 1 tool", "Used 2 tools", "Used 12 tools", "2 files, 1 search", "14 files, 3 searches"], 0.7),
    ], &[motion_gate::AllowRow::new(
        "ink-overlap",
        "",
        "rolling-number/",
        "rolling-number's layout: a new column opens where its neighbour was and slides out while a leaving one fades where it stood, so glyphs cross for a few frames",
    )]);
}

#[test]
fn resting_wheels_omit_vertical_fade_mask_while_rolling_and_entering_wheels_keep_it() {
    fn line_view(s: &(String, f32, f32), _: &mut Cx<(String, f32, f32)>) -> El {
        let k = Kit::neutral(true);
        let font = TextStyle::new(s.1, 440.0).lh(s.2).features("'tnum' 1");
        RollingText::new("odo", s.0.clone()).font(font).duration(0.36).build(&k)
    }

    let glyph_vertical_fades = |rt: &Runtime<(String, f32, f32)>| -> Vec<(f32, f32)> {
        rt.instances
            .iter()
            .filter(|i| i.params[1] == rune::render::KIND_GLYPH && i.fill[3] > 0.0)
            .map(|i| {
                let (w, _) = rune::render::unpack_fade(i.fade);
                (w[1].abs(), w[3].abs())
            })
            .collect()
    };

    let column_fades = |rt: &Runtime<(String, f32, f32)>, col_idx: usize| -> Vec<[f32; 4]> {
        let cols: Vec<_> = columns(rt, "odo").into_iter().filter(|c| !c.exiting).collect();
        let [cx, _, cw, _] = cols[col_idx].rect;
        rt.instances
            .iter()
            .filter(|i| i.params[1] == rune::render::KIND_GLYPH && i.fill[3] > 0.0)
            .filter(|i| {
                let gx = (i.rect[0] + i.rect[2] * 0.5) / 2.0;
                gx >= cx && gx <= cx + cw
            })
            .map(|i| rune::render::unpack_fade(i.fade).0)
            .collect()
    };

    let assert_all_unmasked = |rt: &Runtime<(String, f32, f32)>, ctx: &str| {
        let fades = glyph_vertical_fades(rt);
        assert!(!fades.is_empty(), "{ctx}: expected visible glyphs");
        assert!(
            fades.iter().all(|&(top, bot)| top == 0.0 && bot == 0.0),
            "{ctx}: settled digits must carry (0.0, 0.0) vertical fade, got {fades:?}"
        );
    };

    for (size, lh) in [(11.0_f32, 14.0_f32), (13.0, 16.0)] {
        let tag = format!("{size}/{lh}");
        let mut rt = Runtime::new(("15".to_owned(), size, lh), line_view, (200.0, 60.0), Env::new(true, 2.0));
        rt.frame(0.0);
        assert_all_unmasked(&rt, &format!("{tag} initial '15'"));

        // 1. Roll ones digit "15" -> "16": stationary tens stays unmasked, rolling ones wheel masks,
        // and settling returns every digit to (0.0, 0.0) without any commit rebuild.
        rt.update(|s, _| s.0 = "16".to_owned());
        rt.frame(1.0 / 120.0);
        let rolling = glyph_vertical_fades(&rt);
        assert!(rolling.iter().any(|&(top, bot)| top == 0.0 && bot == 0.0), "{tag}: stationary tens digit stays unmasked: {rolling:?}");
        assert!(rolling.iter().any(|&(top, bot)| top > 1.0 && bot > 1.0), "{tag}: rolling ones wheel carries vertical fade: {rolling:?}");
        settle(&mut rt);
        assert!(!rt.animating);
        assert_all_unmasked(&rt, &format!("{tag} settled '16'"));
        // A later commit rebuild with `w.moved != 0` in memory keeps settled digits unmasked.
        rt.update(|_, _| {});
        rt.frame(1.0 / 120.0);
        assert_all_unmasked(&rt, &format!("{tag} rebuilt settled '16'"));

        // 2. Enter a new hundreds digit "16" -> "116": entering wheel carries linear vertical fade
        // while rising, then returns to (0.0, 0.0) once settled.
        rt.update(|s, _| s.0 = "116".to_owned());
        for _ in 0..24 {
            rt.frame(1.0 / 120.0);
        }
        let entering_fades = column_fades(&rt, 0);
        assert!(!entering_fades.is_empty(), "{tag}: entering wheel painted glyphs");
        assert!(
            entering_fades.iter().all(|w| w[1] < -1.0 && w[3] < -1.0),
            "{tag}: entering wheel uses linear top/bottom fade: {entering_fades:?}"
        );
        for idx in [1, 2] {
            let stationary = column_fades(&rt, idx);
            assert!(
                stationary.iter().all(|w| w[1] == 0.0 && w[3] == 0.0),
                "{tag}: settled column {idx} sliding horizontally stays unmasked: {stationary:?}"
            );
        }
        settle(&mut rt);
        assert!(!rt.animating);
        assert_all_unmasked(&rt, &format!("{tag} settled '116'"));

        // 3. Mid-entrance rebuilds ("116" -> "1116" rebuilt in place, then "1116" -> "1117" mid-rise)
        // must keep the entering leading wheel's linear vertical fade active until it settles.
        rt.update(|s, _| s.0 = "1116".to_owned());
        for _ in 0..14 {
            rt.frame(1.0 / 120.0);
        }
        rt.update(|_, _| {});
        rt.frame(1.0 / 120.0);
        let after_same_rebuild = column_fades(&rt, 0);
        assert!(
            !after_same_rebuild.is_empty() && after_same_rebuild.iter().all(|w| w[1] < -1.0 && w[3] < -1.0),
            "{tag}: same-text mid-entrance rebuild must keep entering wheel masked: {after_same_rebuild:?}"
        );
        rt.update(|s, _| s.0 = "1117".to_owned());
        rt.frame(1.0 / 120.0);
        let after_roll_rebuild = column_fades(&rt, 0);
        let rolling_ones = column_fades(&rt, 3);
        let still_hundreds = column_fades(&rt, 1);
        assert!(
            !after_roll_rebuild.is_empty() && after_roll_rebuild.iter().all(|w| w[1] < -1.0 && w[3] < -1.0),
            "{tag}: mid-entrance '1116' -> '1117' rebuild must keep entering thousands wheel masked: {after_roll_rebuild:?}"
        );
        assert!(
            !rolling_ones.is_empty() && rolling_ones.iter().all(|w| w[1] < -1.0 && w[3] < -1.0),
            "{tag}: rolling ones wheel carries linear fade: {rolling_ones:?}"
        );
        assert!(
            !still_hundreds.is_empty() && still_hundreds.iter().all(|w| w[1] == 0.0 && w[3] == 0.0),
            "{tag}: stationary inner digit stays unmasked: {still_hundreds:?}"
        );
        settle(&mut rt);
        assert!(!rt.animating);
        assert_all_unmasked(&rt, &format!("{tag} settled '1117'"));

        // 4. `Tx::settle()` and `Tx::settle_keep_scroll()` land both mid-flight and new updates at (0.0, 0.0).
        // Under Windfoil smoothing (Linux/Windows default), text leaving a sub-pixel glide runs one
        // `RasterPath::Landing` frame (`PathEffect::PlaceMasks` -> `AnimSource::SCALE_SETTLE`) to
        // place resting atlas masks before `rt.animating` clears; the fade mask clears immediately.
        rt.update(|s, _| s.0 = "2228".to_owned());
        for _ in 0..8 {
            rt.frame(1.0 / 120.0);
        }
        assert!(glyph_vertical_fades(&rt).iter().any(|&(top, bot)| top > 1.0 && bot > 1.0));
        rt.update(|_, tx| tx.settle());
        rt.frame(1.0 / 120.0);
        assert_all_unmasked(&rt, &format!("{tag} mid-flight tx.settle()"));
        if rt.animating {
            rt.frame(1.0 / 120.0);
            assert_all_unmasked(&rt, &format!("{tag} mid-flight tx.settle() landed"));
        }
        assert!(!rt.animating);

        rt.update(|s, _| s.0 = "13339".to_owned());
        for _ in 0..14 {
            rt.frame(1.0 / 120.0);
        }
        assert!(glyph_vertical_fades(&rt).iter().any(|&(top, bot)| top > 1.0 && bot > 1.0));
        rt.update(|_, tx| tx.settle_keep_scroll());
        rt.frame(1.0 / 120.0);
        assert_all_unmasked(&rt, &format!("{tag} mid-flight tx.settle_keep_scroll()"));
        if rt.animating {
            rt.frame(1.0 / 120.0);
            assert_all_unmasked(&rt, &format!("{tag} mid-flight tx.settle_keep_scroll() landed"));
        }
        assert!(!rt.animating);

        rt.update(|s, tx| {
            s.0 = "24450".to_owned();
            tx.settle();
        });
        rt.frame(1.0 / 120.0);
        assert!(!rt.animating);
        assert_all_unmasked(&rt, &format!("{tag} direct tx.settle()"));

        rt.update(|s, tx| {
            s.0 = "135561".to_owned();
            tx.settle_keep_scroll();
        });
        rt.frame(1.0 / 120.0);
        assert!(!rt.animating);
        assert_all_unmasked(&rt, &format!("{tag} direct tx.settle_keep_scroll()"));
    }
}
