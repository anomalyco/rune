//! The hinting instance a face's glyphs share at one size.

use crate::outline::*;

const INTER: &[u8] = include_bytes!("../../../../rune/assets/Inter-Regular.ttf");

fn font() -> rune_font::FontRef<'static> {
    rune_font::FontRef::from_data(INTER).unwrap()
}

fn glyph(ch: char) -> u16 {
    font().cmap().unwrap().map(ch).unwrap().to_u16()
}

fn made() -> usize {
    HINTERS_MADE.get()
}

#[test]
fn a_faces_glyphs_at_one_size_share_one_hinting_instance() {
    let f = font();
    let before = made();
    for ch in "Lightsof".chars() {
        assert!(hinted(&f, 1, 0, &[], glyph(ch), 13.0, HintKind::Vertical).is_some(), "{ch}");
    }
    assert_eq!(made() - before, 1, "eight glyphs, one instance");
    // Another size, another font and the other hinting modes each take their own.
    hinted(&f, 1, 0, &[], glyph('L'), 14.0, HintKind::Vertical).unwrap();
    hinted(&f, 2, 0, &[], glyph('L'), 13.0, HintKind::Vertical).unwrap();
    hinted(&f, 1, 0, &[], glyph('L'), 13.0, HintKind::Auto).unwrap();
    hinted(&f, 1, 0, &[], glyph('L'), 13.0, HintKind::TrueType).unwrap();
    assert_eq!(made() - before, 5);
    hinted(&f, 1, 0, &[], glyph('i'), 13.0, HintKind::Vertical).unwrap();
    assert_eq!(made() - before, 5, "the first one is still kept");
}

#[test]
fn a_kept_hinting_instance_draws_what_a_new_one_draws() {
    let f = font();
    // A new thread has kept nothing: each of its outlines comes from an instance made for it.
    let fresh = |ch: char| std::thread::spawn(move || hinted(&font(), 3, 0, &[], glyph(ch), 13.0, HintKind::Vertical).unwrap()).join().unwrap();
    for ch in ['g', 'L', 'g', 'o', 'L'] {
        let kept = hinted(&f, 3, 0, &[], glyph(ch), 13.0, HintKind::Vertical).unwrap();
        assert_eq!(format!("{kept:?}"), format!("{:?}", fresh(ch)), "{ch}");
    }
}

#[test]
fn the_stalest_hinting_instance_goes_when_one_more_than_the_thread_keeps_is_made() {
    let f = font();
    let before = made();
    for size in 0..HINTERS_KEPT {
        hinted(&f, 4, 0, &[], glyph('a'), 10.0 + size as f32, HintKind::Vertical).unwrap();
    }
    // The first is used again, so the second is now the stalest.
    hinted(&f, 4, 0, &[], glyph('b'), 10.0, HintKind::Vertical).unwrap();
    hinted(&f, 4, 0, &[], glyph('a'), 40.0, HintKind::Vertical).unwrap();
    assert_eq!(made() - before, HINTERS_KEPT + 1);
    hinted(&f, 4, 0, &[], glyph('a'), 10.0, HintKind::Vertical).unwrap();
    assert_eq!(made() - before, HINTERS_KEPT + 1, "the one used last stayed");
    hinted(&f, 4, 0, &[], glyph('a'), 11.0, HintKind::Vertical).unwrap();
    assert_eq!(made() - before, HINTERS_KEPT + 2, "the stalest went");
}

#[test]
fn trim_thread_scratch_shrinks_fill_scratch_and_clears_hinters_and_ink_on_idle() {
    fill::inflate_scratch_for_test(4096);
    assert!(
        fill::scratch_capacities_for_test().iter().all(|&c| c >= 4096),
        "inflated scratch capacities must exceed soft trim floors",
    );
    let f = font();
    assert!(hinted(&f, 9001, 0, &[], glyph('a'), 15.0, HintKind::Vertical).is_some());
    assert!(hinters_len_for_test() > 0);
    assert!(crate::ink("A", crate::TextStyle::new(14.0, 400.0)).is_some());
    assert!(crate::measure::ink::cache_len_for_test() > 0);

    // Soft trim shrinks all 12 fill scratch vecs to small working floors while keeping hot hinters and ink cache.
    trim_thread_scratch(false);
    let soft_floors = [64, 64, 128, 128, 64, 128, 128, 64, 128, 32, 32, 128];
    for (cap, floor) in fill::scratch_capacities_for_test().into_iter().zip(soft_floors) {
        assert!(cap <= floor, "soft trim must shrink fill scratch cap {cap} <= {floor}");
    }
    assert!(hinters_len_for_test() > 0, "soft trim keeps warm hinting instances");
    assert!(crate::measure::ink::cache_len_for_test() > 0, "soft trim keeps warm ink cache");

    // Idle rest drops all 12 fill scratch vecs, hinting instances, and ink cache entries.
    trim_thread_scratch(true);
    crate::measure::ink::clear_cache();
    assert_eq!(fill::scratch_capacities_for_test(), [0; 12]);
    assert_eq!(hinters_len_for_test(), 0);
    assert_eq!(crate::measure::ink::cache_len_for_test(), 0);

    // End-to-end: `TextSystem::rest()` invokes `trim_thread_scratch(true)`.
    fill::inflate_scratch_for_test(2048);
    assert!(hinted(&f, 9002, 0, &[], glyph('b'), 16.0, HintKind::Vertical).is_some());
    assert!(crate::ink("B", crate::TextStyle::new(14.0, 400.0)).is_some());
    let mut ts = crate::TextSystem::default();
    ts.rest();
    assert_eq!(fill::scratch_capacities_for_test(), [0; 12]);
    assert_eq!(hinters_len_for_test(), 0);
    assert_eq!(crate::measure::ink::cache_len_for_test(), 0);
}
#[test]
fn release_hidden_clears_thread_scratch_and_feature_cache() {
    fill::inflate_scratch_for_test(2048);
    let f = font();
    assert!(hinted(&f, 9003, 0, &[], glyph('c'), 16.0, HintKind::Vertical).is_some());
    assert!(crate::ink("C", crate::TextStyle::new(14.0, 400.0)).is_some());

    let mut ts = crate::TextSystem::default();
    let style = crate::TextStyle { features: "'tnum' 1", ..crate::TextStyle::new(14.0, 400.0) };
    let _ = ts.layout_rich("1234", &[], style, 1.0, None);
    assert_eq!(ts.feature_cache.len(), 1);
    assert!(hinters_len_for_test() > 0);
    assert!(crate::measure::ink::cache_len_for_test() > 0);

    ts.release_hidden();
    assert_eq!(ts.feature_cache.len(), 0, "release_hidden must clear feature_cache");
    assert_eq!(fill::scratch_capacities_for_test(), [0; 12], "release_hidden must shrink fill scratch");
    assert_eq!(hinters_len_for_test(), 0, "release_hidden must clear HINTERS");
    assert_eq!(crate::measure::ink::cache_len_for_test(), 0, "release_hidden must clear ink cache");
}

#[test]
fn web_hinting_options_uses_interpreter_only_for_hinted_truetype_and_never_autohints() {
    assert_eq!(
        web_hinting_options(HintKind::TrueType, true, true),
        Some(rune_font::HintMode::SmoothLcd),
        "hinted TrueType uses SmoothLcd interpreter on browser wasm32"
    );
    assert_eq!(
        web_hinting_options(HintKind::Vertical, true, true),
        Some(rune_font::HintMode::Vertical),
        "vertical TrueType uses Vertical interpreter on browser wasm32"
    );
    assert!(
        web_hinting_options(HintKind::Auto, true, true).is_none(),
        "HintKind::Auto falls back to unhinted outlines on browser wasm32"
    );
    assert!(
        web_hinting_options(HintKind::TrueType, true, false).is_none(),
        "unhinted TrueType (no fpgm/prep) falls back to unhinted outlines on browser wasm32"
    );
    for kind in [HintKind::TrueType, HintKind::Vertical, HintKind::Auto] {
        assert!(
            web_hinting_options(kind, false, true).is_none(),
            "CFF/CFF2/missing outlines fall back to unhinted outlines on browser wasm32"
        );
    }
}

#[test]
fn manifest_gates_skrifa_autohint_shaping_behind_opt_in_feature() {
    const REMOVED_CRATES: [&str; 5] = [
        "harfrust",
        "skrifa",
        "read-fonts",
        "font-types",
        "bytemuck_derive",
    ];
    let text_manifest = std::fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/Cargo.toml"))
        .expect("read crates/rune-text/Cargo.toml");
    let features_section = text_manifest
        .split("[features]")
        .nth(1)
        .and_then(|s| s.split("\n[").next())
        .expect("rune-text [features] table");
    assert!(
        features_section.contains(r#"autohint-shaping = ["text-full"]"#),
        "rune-text must keep autohint-shaping = [\"text-full\"] as a semver compatibility alias"
    );
    let default_line = features_section
        .lines()
        .find(|line| line.trim_start().starts_with("default ="))
        .expect("rune-text default feature list");
    assert!(
        !default_line.contains("autohint-shaping"),
        "rune-text default features must not enable autohint-shaping"
    );
    for line in features_section
        .lines()
        .map(str::trim)
        .filter(|l| !l.starts_with('#'))
    {
        assert!(
            !line.contains("skrifa") && !line.contains("harfrust"),
            "rune-text [features] must not reference skrifa or harfrust: {line}"
        );
    }
    let deps_and_targets = text_manifest
        .split("[dependencies]")
        .nth(1)
        .expect("rune-text dependencies sections");
    for line in deps_and_targets
        .lines()
        .map(str::trim)
        .filter(|l| !l.starts_with('#'))
    {
        assert!(
            !line.contains("skrifa") && !line.contains("harfrust"),
            "rune-text must not depend on skrifa or harfrust: {line}"
        );
    }
    let root_manifest =
        std::fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/../../Cargo.toml"))
            .expect("read workspace Cargo.toml");
    for line in root_manifest
        .lines()
        .map(str::trim)
        .filter(|l| !l.starts_with('#'))
    {
        for crate_name in REMOVED_CRATES {
            assert!(
                !line.contains(crate_name),
                "workspace Cargo.toml must not declare {crate_name}: {line}"
            );
        }
    }
    let lockfile =
        std::fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/../../Cargo.lock"))
            .expect("read workspace Cargo.lock");
    for crate_name in REMOVED_CRATES {
        let needle = format!(r#"name = "{crate_name}""#);
        assert!(
            !lockfile.contains(&needle),
            "workspace Cargo.lock must not contain {needle}"
        );
    }
}

/// Self-contained pre-change reference outline builder (independent `contours`, `reverse`,
/// `dilation_elements`, `monotone`, and `bands_into` + texel encoder) so 0-ULP differential tests
/// catch any regression in production `BuildScratch` helpers.
mod reference_build {
    use rune_svg::Command;

    use crate::outline::build::Built;

    type Quad = [f64; 6];

    const TARGET_PER_BAND: usize = 10;
    const MAX_BANDS: usize = 64;
    const SORT_MIN: usize = 4;
    const CONNECTOR: u32 = 1 << 8;

    struct Element {
        q: Quad,
        code: u32,
    }

    impl Element {
        fn connector(&self) -> bool { self.code & CONNECTOR != 0 }
        fn y_range(&self) -> (f64, f64) { (self.q[1].min(self.q[5]), self.q[1].max(self.q[5])) }
        fn x_max(&self) -> f64 { self.q[0].max(self.q[2]).max(self.q[4]) }
    }

    pub(super) fn build(commands: impl Iterator<Item = Command>, unit: f64, skew: f64) -> Option<Built> {
        let mut texels = Vec::new();
        let contours = contours(commands, unit, skew);
        if contours.iter().all(|c| c.is_empty()) {
            return None;
        }
        let contours = if signed_area(&contours) < 0.0 { reverse(contours) } else { contours };
        let mut elements = Vec::new();
        for contour in &contours {
            dilation_elements(contour, &mut elements);
        }
        let bbox = contours.iter().flatten().fold([f64::MAX, f64::MAX, f64::MIN, f64::MIN], |b, q| {
            [b[0].min(q[0]).min(q[2]).min(q[4]), b[1].min(q[1]).min(q[3]).min(q[5]), b[2].max(q[0]).max(q[2]).max(q[4]), b[3].max(q[1]).max(q[3]).max(q[5])]
        });
        if !(bbox[2] >= bbox[0] && bbox[3] >= bbox[1]) {
            return None;
        }
        bands_into(&elements, bbox[1], bbox[3], &mut texels);
        Some(Built { texels, bbox: bbox.map(|v| v as f32), upem: 0.0 })
    }

    fn contours(commands: impl Iterator<Item = Command>, unit: f64, skew: f64) -> Vec<Vec<Quad>> {
        let p = |v: rune_svg::Point| [(v.x as f64 + v.y as f64 * skew) * unit, v.y as f64 * unit];
        let mut out: Vec<Vec<Quad>> = Vec::new();
        let (mut cur, mut start, mut open) = ([0.0; 2], [0.0; 2], false);
        let close = |out: &mut Vec<Vec<Quad>>, cur: [f64; 2], start: [f64; 2]| {
            if let Some(c) = out.last_mut() && !c.is_empty() {
                c.push([cur[0], cur[1], (cur[0] + start[0]) / 2.0, (cur[1] + start[1]) / 2.0, start[0], start[1]]);
            }
        };
        for command in commands {
            match command {
                Command::MoveTo(a) => {
                    if open { close(&mut out, cur, start); }
                    (cur, start, open) = (p(a), p(a), true);
                    out.push(Vec::new());
                }
                Command::LineTo(a) => {
                    let a = p(a);
                    if let Some(c) = out.last_mut() { c.push([cur[0], cur[1], (cur[0] + a[0]) / 2.0, (cur[1] + a[1]) / 2.0, a[0], a[1]]); }
                    cur = a;
                }
                Command::QuadTo(c1, a) => {
                    let (c1, a) = (p(c1), p(a));
                    if let Some(c) = out.last_mut() { c.push([cur[0], cur[1], c1[0], c1[1], a[0], a[1]]); }
                    cur = a;
                }
                Command::CurveTo(c1, c2, a) => {
                    let (c1, c2, a) = (p(c1), p(c2), p(a));
                    if let Some(c) = out.last_mut() { cubic_quads([cur, c1, c2, a], c); }
                    cur = a;
                }
                Command::Close => {
                    if open { close(&mut out, cur, start); }
                    (cur, open) = (start, false);
                }
            }
        }
        if open { close(&mut out, cur, start); }
        out
    }

    fn cubic_quads(p: [[f64; 2]; 4], out: &mut Vec<Quad>) {
        const TOLERANCE: f64 = 0.1;
        let err = cubic_quad_error(p);
        let n = ((err / TOLERANCE).cbrt().ceil() as usize).clamp(1, 16);
        cubic_quads_step(p, n, out);
    }

    fn cubic_quad_error(p: [[f64; 2]; 4]) -> f64 {
        let d = [p[3][0] - 3.0 * p[2][0] + 3.0 * p[1][0] - p[0][0], p[3][1] - 3.0 * p[2][1] + 3.0 * p[1][1] - p[0][1]];
        (d[0] * d[0] + d[1] * d[1]).sqrt() * 3f64.sqrt() / 36.0
    }

    fn cubic_quads_step(p: [[f64; 2]; 4], n: usize, out: &mut Vec<Quad>) {
        let at = |t: f64| {
            let u = 1.0 - t;
            let w = [u * u * u, 3.0 * u * u * t, 3.0 * u * t * t, t * t * t];
            [0, 1].map(|k| w[0] * p[0][k] + w[1] * p[1][k] + w[2] * p[2][k] + w[3] * p[3][k])
        };
        let tangent = |t: f64| {
            let u = 1.0 - t;
            [0, 1].map(|k| 3.0 * (u * u * (p[1][k] - p[0][k]) + 2.0 * u * t * (p[2][k] - p[1][k]) + t * t * (p[3][k] - p[2][k])))
        };
        for i in 0..n {
            let (t0, t1) = (i as f64 / n as f64, (i + 1) as f64 / n as f64);
            let (a, b) = (at(t0), at(t1));
            let (ta, tb) = (tangent(t0), tangent(t1));
            let den = ta[0] * tb[1] - ta[1] * tb[0];
            let c = if den.abs() > 1e-12 {
                let s = ((b[0] - a[0]) * tb[1] - (b[1] - a[1]) * tb[0]) / den;
                [a[0] + ta[0] * s, a[1] + ta[1] * s]
            } else {
                let m = at((t0 + t1) / 2.0);
                [2.0 * m[0] - (a[0] + b[0]) / 2.0, 2.0 * m[1] - (a[1] + b[1]) / 2.0]
            };
            let (cdx, cdy) = (b[0] - a[0], b[1] - a[1]);
            let (odx, ody) = (c[0] - (a[0] + b[0]) / 2.0, c[1] - (a[1] + b[1]) / 2.0);
            let chord2 = cdx * cdx + cdy * cdy;
            let off2 = odx * odx + ody * ody;
            let c = if den.abs() > 1e-12 && off2 <= chord2 * 4.0 { c } else {
                let m = at((t0 + t1) / 2.0);
                [2.0 * m[0] - (a[0] + b[0]) / 2.0, 2.0 * m[1] - (a[1] + b[1]) / 2.0]
            };
            out.push([a[0], a[1], c[0], c[1], b[0], b[1]]);
        }
    }

    fn signed_area(contours: &[Vec<Quad>]) -> f64 {
        let cross = |ax: f64, ay: f64, bx: f64, by: f64| ax * by - ay * bx;
        contours.iter().flatten().map(|q| {
            2.0 * cross(q[0], q[1], q[2], q[3]) + cross(q[0], q[1], q[4], q[5]) + 2.0 * cross(q[2], q[3], q[4], q[5])
        }).sum::<f64>() / 6.0
    }

    fn reverse(contours: Vec<Vec<Quad>>) -> Vec<Vec<Quad>> {
        contours.into_iter().map(|c| c.into_iter().rev().map(|q| [q[4], q[5], q[2], q[3], q[0], q[1]]).collect()).collect()
    }

    fn dilation_elements(contour: &[Quad], out: &mut Vec<Element>) {
        if contour.is_empty() {
            return;
        }
        let mut pieces: Vec<(Quad, u32)> = Vec::with_capacity(contour.len());
        let mut split = Vec::with_capacity(3);
        for q in contour {
            let degenerate = q[0] == q[4] && q[1] == q[5];
            if degenerate {
                pieces.push((*q, code(0, 1)));
                continue;
            }
            split.clear();
            monotone(q, &mut split);
            for &s in &split {
                pieces.push((s, direction_code(&s)));
            }
        }
        let n = pieces.len();
        out.reserve(n);
        for i in 0..n {
            let (q, c) = pieces[i];
            if q[1] != q[3] || q[1] != q[5] {
                out.push(Element { q, code: c | c << 4 });
            }
            let next = pieces[(i + 1) % n].1;
            if next != c {
                out.push(Element { q: [q[4], q[5], q[4], q[5], q[4], q[5]], code: c | next << 4 | CONNECTOR });
            }
        }
    }

    fn code(x: i32, y: i32) -> u32 {
        ((x + 1) | y << 2) as u32
    }

    fn direction_code(q: &Quad) -> u32 {
        let sign = |v: f32| if v > 0.0 { 1 } else if v < 0.0 { -1 } else { 0 };
        let (dx, dy) = ((q[4] as f32 - q[0] as f32), (q[5] as f32 - q[1] as f32));
        code(sign(dy), 1 - sign(dx))
    }

    fn extremum_t(p0: f64, p1: f64, p2: f64) -> Option<f64> {
        let a = p0 - 2.0 * p1 + p2;
        if a == 0.0 {
            return None;
        }
        let t = (p0 - p1) / a;
        (t > 0.0 && t < 1.0).then_some(t)
    }

    fn subdivide(q: &Quad, t: f64) -> (Quad, Quad) {
        let lerp = |a: f64, b: f64| a + (b - a) * t;
        let (x01, y01, x12, y12) = (lerp(q[0], q[2]), lerp(q[1], q[3]), lerp(q[2], q[4]), lerp(q[3], q[5]));
        let (xm, ym) = (lerp(x01, x12), lerp(y01, y12));
        ([q[0], q[1], x01, y01, xm, ym], [xm, ym, x12, y12, q[4], q[5]])
    }

    fn monotone(q: &Quad, out: &mut Vec<Quad>) {
        let (tx, ty) = (extremum_t(q[0], q[2], q[4]), extremum_t(q[1], q[3], q[5]));
        let (first, second) = match (tx, ty) {
            (Some(a), Some(b)) => (Some(a.min(b)), Some(a.max(b))),
            (a, b) => (a.or(b), None),
        };
        let mut rest = *q;
        let mut consumed = 0.0;
        for t in [first, second].into_iter().flatten() {
            let local = (t - consumed) / (1.0 - consumed);
            if !(local > 0.0 && local < 1.0) {
                continue;
            }
            let (l, r) = subdivide(&rest, local);
            out.push(l);
            rest = r;
            consumed = t;
        }
        out.push(rest);
    }

    fn bands_into(elements: &[Element], y0: f64, y1: f64, texels: &mut Vec<[u32; 4]>) {
        let n = elements.len();
        let r = if n <= TARGET_PER_BAND { 1 } else { n.div_ceil(TARGET_PER_BAND).min(MAX_BANDS) };
        let inv_h = if r > 1 && y1 > y0 { r as f64 / (y1 - y0) } else { 0.0 };
        let r = if inv_h == 0.0 { 1 } else { r };
        let band = |y: f64| if inv_h == 0.0 { 0 } else { (((y - y0) * inv_h).floor().max(0.0) as usize).min(r - 1) };
        let mut buckets: Vec<Vec<usize>> = vec![Vec::new(); r];
        for (k, e) in elements.iter().enumerate() {
            let (lo, hi) = e.y_range();
            if e.connector() {
                buckets[band(lo)].push(k);
                continue;
            }
            for bucket in &mut buckets[band(lo)..=band(hi)] {
                bucket.push(k);
            }
        }
        let f = |v: f64| (v as f32).to_bits();
        let total_texels = 1 + r + buckets.iter().map(Vec::len).sum::<usize>() * 2;
        texels.clear();
        texels.reserve(total_texels);
        texels.push([1, r as u32, f(y0), (inv_h as f32).to_bits()]);
        texels.resize(1 + r, [0; 4]);
        for (b, bucket) in buckets.iter_mut().enumerate() {
            if bucket.len() > SORT_MIN {
                bucket.sort_unstable_by(|&a, &c| {
                    elements[c].x_max().total_cmp(&elements[a].x_max()).then_with(|| a.cmp(&c))
                });
            }
            texels[1 + b] = [texels.len() as u32, bucket.len() as u32, 0, 0];
            for &k in bucket.iter() {
                let e = &elements[k];
                texels.push([f(e.q[0]), f(e.q[1]), f(e.q[2]), f(e.q[3])]);
                texels.push([f(e.q[4]), f(e.q[5]), e.code, f(e.x_max())]);
            }
        }
    }
}

#[test]
fn build_into_with_scratch_matches_reference_zero_ulp_across_inter_and_post_close_edges() {
    let f = font();
    let upem = f.head().unwrap().units_per_em;
    let num_glyphs = f.maxp().unwrap().num_glyphs;
    assert!(num_glyphs > 100, "embedded Inter-Regular.ttf must expose full glyph set");

    let modes = [
        (Hinting::None, 0u8),
        (Hinting::TrueType(15.0), 0u8),
        (Hinting::Auto(15.0), 0u8),
        (Hinting::Vertical(15.0), 0u8),
        (Hinting::None, 12u8),
    ];

    let mut build_scratch = build::BuildScratch::new();
    let mut commands = Vec::new();
    let mut location = Vec::new();
    let mut glyph_scratch = rune_font::GlyphScratch::new();
    let mut scratch_texels = Vec::new();
    let mut into_texels = Vec::new();

    for (mode_idx, (hinting, skew)) in modes.into_iter().enumerate() {
        let lean = if skew == 0 { 0.0 } else { (skew as f64).to_radians().tan() };
        let mut ref_store = OutlineStore::default();
        let mut scratch_store = OutlineStore::default();
        let mut non_empty = 0usize;

        for gid in 0..num_glyphs {
            if ref_store.remaining_texels() < 8192 {
                assert_eq!(scratch_store.used_texels(), ref_store.used_texels());
                ref_store = OutlineStore::default();
                scratch_store = OutlineStore::default();
            }
            let unit = extract_commands_into(&f, 7855, 0, &[], gid, upem, hinting, &mut commands, &mut location, &mut glyph_scratch);
            let ref_built = unit.and_then(|u| {
                let mut b = reference_build::build(commands.iter().copied(), u, lean)?;
                b.upem = upem as f32;
                Some(b)
            });
            let scratch_bbox = unit.and_then(|u| {
                build::build_into_with_scratch(commands.iter().copied(), u, lean, &mut build_scratch, &mut scratch_texels)
            });
            match (&ref_built, scratch_bbox) {
                (Some(rb), Some(sb)) => {
                    non_empty += 1;
                    assert_eq!(sb.map(f32::to_bits), rb.bbox.map(f32::to_bits), "bbox mismatch mode={mode_idx} gid={gid}");
                    assert_eq!(scratch_texels, rb.texels, "texels mismatch mode={mode_idx} gid={gid}");
                }
                (None, None) => {}
                _ => panic!("presence mismatch mode={mode_idx} gid={gid}"),
            }

            let key = Key { font: 7855, index: 0, glyph: u32::from(gid), coords: 0, skew, hinted: hinting.key() };
            let ref_found = ref_store.glyph(key, || ref_built.clone());
            let mut misses = 0usize;
            let scratch_found = extract_into_store(&mut scratch_store, key, &f, 7855, 0, &[], gid, skew, hinting, || {
                misses += 1;
            });
            assert_eq!(misses, 1, "first lookup must miss mode={mode_idx} gid={gid}");
            match (ref_found, scratch_found) {
                (Found::Outline(rg), Found::Outline(sg)) => {
                    assert_eq!(sg.record, rg.record, "record mismatch mode={mode_idx} gid={gid}");
                    assert_eq!(sg.bbox.map(f32::to_bits), rg.bbox.map(f32::to_bits), "store bbox mismatch mode={mode_idx} gid={gid}");
                    assert_eq!(sg.upem.to_bits(), rg.upem.to_bits(), "upem mismatch mode={mode_idx} gid={gid}");
                }
                (Found::Empty, Found::Empty) => {}
                _ => panic!("store Found mismatch mode={mode_idx} gid={gid}"),
            }
        }
        assert!(non_empty > 100, "mode={mode_idx} must exercise non-empty glyphs");
        assert_eq!(scratch_store.used_texels(), ref_store.used_texels(), "store texel stream mismatch mode={mode_idx}");

        for ch in "AgMWQ@&08il1%(){}[]?!#+-*/=<> ".chars() {
            let gid = glyph(ch);
            let unit = extract_commands_into(&f, 7855, 0, &[], gid, upem, hinting, &mut commands, &mut location, &mut glyph_scratch);
            let ref_built = unit.and_then(|u| {
                let mut b = reference_build::build(commands.iter().copied(), u, lean)?;
                b.upem = upem as f32;
                Some(b)
            });
            let via_extract = extract(&f, 7855, 0, &[], gid, skew, hinting);
            let via_into = extract_into(&f, 7855, 0, &[], gid, skew, hinting, &mut into_texels);
            match (ref_built, via_extract, via_into) {
                (Some(rb), Some(eb), Some(meta)) => {
                    assert_eq!(eb.bbox.map(f32::to_bits), rb.bbox.map(f32::to_bits));
                    assert_eq!(eb.upem.to_bits(), rb.upem.to_bits());
                    assert_eq!(eb.texels, rb.texels);
                    assert_eq!(meta.bbox.map(f32::to_bits), rb.bbox.map(f32::to_bits));
                    assert_eq!(meta.upem.to_bits(), rb.upem.to_bits());
                    assert_eq!(into_texels, rb.texels);
                }
                (None, None, None) => {}
                _ => panic!("extract/extract_into presence mismatch mode={mode_idx} ch={ch:?}"),
            }
        }
    }

    // Synthetic post-Close trailing segment & CW winding reversal parity cases.
    let edge_cases: [&[rune_svg::Command]; 3] = [
        // Leading LineTo before MoveTo + LineTo/QuadTo/CurveTo after Close without a new MoveTo.
        &[
            rune_svg::Command::LineTo([5.0, 5.0].into()),
            rune_svg::Command::MoveTo([0.0, 0.0].into()),
            rune_svg::Command::LineTo([100.0, 0.0].into()),
            rune_svg::Command::LineTo([100.0, 80.0].into()),
            rune_svg::Command::Close,
            rune_svg::Command::LineTo([40.0, 120.0].into()),
            rune_svg::Command::QuadTo([20.0, 140.0].into(), [10.0, 90.0].into()),
            rune_svg::Command::CurveTo([0.0, 60.0].into(), [5.0, 20.0].into(), [0.0, 0.0].into()),
        ],
        // MoveTo immediately followed by Close, then trailing segments (empty-before-close parity).
        &[
            rune_svg::Command::MoveTo([10.0, 10.0].into()),
            rune_svg::Command::Close,
            rune_svg::Command::LineTo([90.0, 10.0].into()),
            rune_svg::Command::LineTo([50.0, 110.0].into()),
        ],
        // Clockwise negative-area multi-contour triggering in-place per-contour reversal.
        &[
            rune_svg::Command::MoveTo([0.0, 0.0].into()),
            rune_svg::Command::LineTo([0.0, 200.0].into()),
            rune_svg::Command::LineTo([200.0, 200.0].into()),
            rune_svg::Command::LineTo([200.0, 0.0].into()),
            rune_svg::Command::Close,
            rune_svg::Command::MoveTo([50.0, 50.0].into()),
            rune_svg::Command::LineTo([150.0, 50.0].into()),
            rune_svg::Command::LineTo([150.0, 150.0].into()),
            rune_svg::Command::LineTo([50.0, 150.0].into()),
            rune_svg::Command::Close,
        ],
    ];
    for (idx, cmds) in edge_cases.into_iter().enumerate() {
        let rb = reference_build::build(cmds.iter().copied(), 1.0, 0.15).expect("non-empty synthetic edge case");
        let sb = build::build_into_with_scratch(cmds.iter().copied(), 1.0, 0.15, &mut build_scratch, &mut scratch_texels)
            .expect("scratch synthetic edge case");
        assert_eq!(sb.map(f32::to_bits), rb.bbox.map(f32::to_bits), "edge bbox mismatch idx={idx}");
        assert_eq!(scratch_texels, rb.texels, "edge texels mismatch idx={idx}");
    }
}

#[test]
fn extract_into_store_cache_hits_skip_on_miss_and_never_touch_scratch() {
    let f = font();
    let mut store = OutlineStore::default();
    let gid_g = glyph('g');
    let gid_space = glyph(' ');
    let key_g = Key { font: 78551, index: 0, glyph: u32::from(gid_g), coords: 0, skew: 0, hinted: 0 };
    let key_space = Key { font: 78551, index: 0, glyph: u32::from(gid_space), coords: 0, skew: 0, hinted: 0 };

    trim_thread_scratch(true);
    assert_eq!(extract_scratch_caps_for_test(), ([0; 3], [0; 6]));

    let mut misses = 0usize;
    let Found::Outline(g1) = extract_into_store(&mut store, key_g, &f, 78551, 0, &[], gid_g, 0, Hinting::None, || {
        misses += 1;
    }) else {
        panic!("expected outlined glyph for 'g'");
    };
    assert!(matches!(
        extract_into_store(&mut store, key_space, &f, 78551, 0, &[], gid_space, 0, Hinting::None, || {
            misses += 1;
        }),
        Found::Empty
    ));
    assert_eq!(misses, 2);

    // Clear thread-local scratch completely, then re-query both cached entries.
    trim_thread_scratch(true);
    assert_eq!(extract_scratch_caps_for_test(), ([0; 3], [0; 6]));
    assert_eq!(extract_scratch_bytes_for_test(), (0, 0, 0));

    let Found::Outline(g2) = extract_into_store(&mut store, key_g, &f, 78551, 0, &[], gid_g, 0, Hinting::None, || {
        misses += 1;
    }) else {
        panic!("expected cached outlined glyph for 'g'");
    };
    assert!(matches!(
        extract_into_store(&mut store, key_space, &f, 78551, 0, &[], gid_space, 0, Hinting::None, || {
            misses += 1;
        }),
        Found::Empty
    ));
    assert_eq!(misses, 2, "outlined and empty cache hits must never invoke on_miss");
    assert_eq!(g2.record, g1.record);
    assert_eq!(g2.bbox.map(f32::to_bits), g1.bbox.map(f32::to_bits));
    assert_eq!(g2.upem.to_bits(), g1.upem.to_bits());
    assert_eq!(extract_scratch_caps_for_test(), ([0; 3], [0; 6]), "cache hits must not touch EXTRACT_SCRATCH");
    assert_eq!(extract_scratch_bytes_for_test(), (0, 0, 0), "cache hits must leave EXTRACT_SCRATCH gauge at 0");
}

#[test]
fn extract_scratch_enforces_outlier_caps_soft_trim_and_rest_zeroes_gauge() {
    let f = font();
    let gid_g = glyph('g');
    let mut store = OutlineStore::default();

    // 1. Inflate beyond the 32 KiB commands/texels and 64 KiB build outlier caps.
    inflate_extract_scratch_for_test(2048, 8, 4096, 2048, 64, 64);
    let (heap_before, build_before, gauge_before) = extract_scratch_bytes_for_test();
    assert!(build_before > EXTRACT_BUILD_MAX_BYTES, "inflated build scratch must exceed 64 KiB cap");
    assert_eq!(gauge_before, heap_before, "lease must mirror scratch heap bytes");

    let key1 = Key { font: 78552, index: 0, glyph: u32::from(gid_g), coords: 0, skew: 0, hinted: 0 };
    assert!(matches!(
        extract_into_store(&mut store, key1, &f, 78552, 0, &[], gid_g, 0, Hinting::None, || ()),
        Found::Outline(_)
    ));
    assert_eq!(extract_scratch_lens_for_test(), ([0; 3], [0; 5]), "finish_call must clear active scratch vecs");
    let ([cmd_cap, _, texel_cap], _) = extract_scratch_caps_for_test();
    let (heap_after, build_after, gauge_after) = extract_scratch_bytes_for_test();
    assert!(cmd_cap * std::mem::size_of::<rune_svg::Command>() <= EXTRACT_COMMANDS_MAX_BYTES);
    assert!(texel_cap * std::mem::size_of::<[u32; 4]>() <= EXTRACT_TEXELS_MAX_BYTES);
    assert!(build_after <= EXTRACT_BUILD_MAX_BYTES);
    assert_eq!(gauge_after, heap_after, "post-cap lease must match trimmed heap bytes");

    // 2. Soft trim shrinks above-floor working capacities while keeping small scratch warm.
    inflate_extract_scratch_for_test(700, 48, 1200, 600, 32, 96);
    trim_thread_scratch(false);
    let ([cmd_soft, loc_soft, texel_soft], [q_soft, cr_soft, el_soft, p_soft, bk_soft, bk_inner_soft]) =
        extract_scratch_caps_for_test();
    assert!(cmd_soft <= 256);
    assert!(loc_soft <= 16);
    assert!(texel_soft <= 512);
    assert!(q_soft <= 128 && cr_soft <= 16 && el_soft <= 256 && p_soft <= 128 && bk_soft <= 16);
    assert!(bk_inner_soft <= 16 * 32);
    let (heap_soft, _, gauge_soft) = extract_scratch_bytes_for_test();
    assert_eq!(gauge_soft, heap_soft);

    // 3. End-to-end TextSystem::rest() drops every scratch buffer and zeroes the OUTLINE_GAUGE lease.
    let key2 = Key { font: 78553, index: 0, glyph: u32::from(gid_g), coords: 0, skew: 0, hinted: 0 };
    assert!(matches!(
        extract_into_store(&mut store, key2, &f, 78553, 0, &[], gid_g, 0, Hinting::None, || ()),
        Found::Outline(_)
    ));
    let (heap_warm, _, gauge_warm) = extract_scratch_bytes_for_test();
    assert!(heap_warm > 0 && gauge_warm == heap_warm);
    if procwatch::gauges_enabled() {
        assert!(store::OUTLINE_GAUGE.get() >= gauge_warm as i64);
    }

    let mut ts = crate::TextSystem::default();
    ts.rest();
    assert_eq!(extract_scratch_caps_for_test(), ([0; 3], [0; 6]), "TextSystem::rest() must zero all scratch capacities");
    assert_eq!(extract_scratch_bytes_for_test(), (0, 0, 0), "TextSystem::rest() must zero OUTLINE_GAUGE lease");
}
