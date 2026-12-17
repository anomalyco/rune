//! Checks against CoreGraphics output captured on macOS 15.3 (24D60): dilated paths, native
//! autohint transforms, the luminance sweep and glyph masks with smoothing on and off. The
//! full corpora run with `cargo test -p rune --lib macos_smoothing -- --ignored`:
//! `RUNE_MACOS_SMOOTHING_CORPUS=<dir with paths.jsonl, cases.jsonl, masks.bin>` (Inter and
//! Helvetica: 1,800 paths, 14,400 mask pairs; `RUNE_MACOS_SMOOTHING_FONTS=<dir>` adds Inter
//! Bold) and `RUNE_MACOS_SMOOTHING_SF=<dir>` (SF Pro from the system's SFNS.ttf). `LIST=1`
//! prints every case over 3 levels; `NO_STEM=1` drops the descriptor stemH.

use rune_font::{FontRef, name_id, tags};
use rune_json::Value;

use crate::raster::macos::smoothing::*;
use rune_core::HashMap;
use rune_core::color::Color;
use rune_font::{F2Dot14, GlyphId};

const INTER: &[u8] = include_bytes!("../../../../../rune/assets/Inter-Regular.ttf");
/// Corpus tiles: the pen sits at x = 8 and the baseline 24 px above the bottom edge.
const TILE: (usize, usize) = (96, 112);

fn parse_json(s: &str) -> Value {
    rune_json::parse_owned(s).unwrap()
}

fn parse_json_array(s: &str) -> Vec<Value> {
    match &mut parse_json(s) {
        Value::Array(items) => std::mem::take(items),
        other => panic!("expected JSON array, got {other:?}"),
    }
}

fn field<'a>(v: &'a Value, k: &str) -> &'a Value {
    v.get(k).unwrap_or_else(|| panic!("missing JSON field {k:?}"))
}

fn elem(v: &Value, i: usize) -> &Value {
    v.index(i).unwrap_or_else(|| panic!("missing JSON index {i}"))
}

fn fmt_json(v: &Value) -> String {
    rune_json::to_string(v).unwrap()
}

fn parse_path(v: &Value) -> Path {
    v.as_array().unwrap().iter().map(|r| {
        let r = r.as_array().unwrap();
        let p = |i: usize| [r[i].as_f64().unwrap(), r[i + 1].as_f64().unwrap()];
        match r[0].as_u64().unwrap() {
            0 => Cmd::Move(p(1)),
            1 => Cmd::Line(p(1)),
            2 => Cmd::Quad(p(1), p(3)),
            3 => Cmd::Cubic(p(1), p(3), p(5)),
            _ => Cmd::Close,
        }
    }).collect()
}

fn points(c: &Cmd) -> Vec<Point> {
    match *c {
        Cmd::Move(p) | Cmd::Line(p) => vec![p],
        Cmd::Quad(a, b) => vec![a, b],
        Cmd::Cubic(a, b, c) => vec![a, b, c],
        Cmd::Close => vec![],
    }
}

fn rgb(v: &Value) -> [f64; 3] {
    std::array::from_fn(|i| srgb_to_linear(elem(v, i).as_f64().unwrap()))
}

/// Largest coordinate difference, or None when the command structure differs.
fn path_error(model: &Path, oracle: &Path) -> Option<f64> {
    let same = model.len() == oracle.len()
        && model.iter().zip(oracle).all(|(a, b)| std::mem::discriminant(a) == std::mem::discriminant(b));
    same.then(|| {
        model.iter().zip(oracle).flat_map(|(a, b)| points(a).into_iter().zip(points(b)))
            .fold(0.0f64, |m, (a, b)| m.max((a[0] - b[0]).abs()).max((a[1] - b[1]).abs()))
    })
}

/// A prepared glyph's mask placed in a corpus tile.
fn tile(path: &Path) -> Vec<u8> {
    let (w, h) = TILE;
    let mut out = vec![0u8; w * h];
    if path.is_empty() {
        return out;
    }
    let (data, at) = mask(path);
    for row in 0..at.height as i32 {
        for col in 0..at.width as i32 {
            let (x, y) = (8 + at.left + col, h as i32 - 24 - at.top + row);
            assert!(x >= 0 && y >= 0 && (x as usize) < w && (y as usize) < h, "glyph outside the tile");
            out[y as usize * w + x as usize] = data[(row * at.width as i32 + col) as usize];
        }
    }
    out
}

#[derive(Default, Debug)]
struct Stats {
    pixels: u64,
    sum: u64,
    max: u8,
    /// |error| = 0, 1, 2, 3, more.
    hist: [u64; 5],
    cases: u64,
}

impl Stats {
    /// Compares over the union of both masks' ink plus a one-pixel border, as the spec does.
    fn add(&mut self, a: &[u8], b: &[u8]) {
        let (w, h) = TILE;
        let (mut x0, mut y0, mut x1, mut y1) = (w, h, 0, 0);
        for y in 0..h {
            for x in 0..w {
                if a[y * w + x] != 0 || b[y * w + x] != 0 {
                    (x0, y0, x1, y1) = (x0.min(x), y0.min(y), x1.max(x + 1), y1.max(y + 1));
                }
            }
        }
        self.cases += 1;
        for y in y0.saturating_sub(1)..(y1 + 1).min(h) {
            for x in x0.saturating_sub(1)..(x1 + 1).min(w) {
                let d = a[y * w + x].abs_diff(b[y * w + x]);
                self.pixels += 1;
                self.sum += d as u64;
                self.max = self.max.max(d);
                self.hist[(d as usize).min(4)] += 1;
            }
        }
    }

    fn mae(&self) -> f64 {
        self.sum as f64 / self.pixels.max(1) as f64
    }

    fn line(&self) -> String {
        let pct = |n: u64| 100.0 * n as f64 / self.pixels.max(1) as f64;
        format!("cases {} pixels {} mae {:.5} max {} | 0: {:.3}% 1: {:.3}% 2: {:.3}% 3: {:.3}% >3: {:.3}%",
            self.cases, self.pixels, self.mae(), self.max, pct(self.hist[0]), pct(self.hist[1]), pct(self.hist[2]), pct(self.hist[3]), pct(self.hist[4]))
    }
}

#[test]
fn radius_matches_the_native_luminance_sweep() {
    let sweep = parse_json(include_str!("smoothing_data/sweep.json"));
    let steps = field(&sweep, "steps").as_u64().unwrap();
    let ppem = field(&sweep, "ppem").as_f64().unwrap();
    let transitions: Vec<(u64, f64)> = field(&sweep, "transitions").as_array().unwrap().iter()
        .map(|t| (elem(t, 0).as_u64().unwrap(), elem(t, 1).as_f64().unwrap())).collect();
    for i in 0..=steps {
        let v = i as f64 / steps as f64;
        let want = transitions.iter().rev().find(|t| t.0 <= i).unwrap().1;
        let lin = srgb_to_linear(v);
        assert_eq!(radius_for_bucket(ppem, luminance_bucket([lin; 3])), want, "grey {v}");
    }
    for c in field(&sweep, "chromatic").as_array().unwrap() {
        assert_eq!(radius_for_bucket(ppem, luminance_bucket(rgb(elem(c, 0)))), elem(c, 1).as_f64().unwrap(), "{}", fmt_json(c));
    }
}

#[test]
fn radius_grows_with_ppem_to_the_f32_cap() {
    // Native radii for #1d1e22 (bucket 0).
    for (ppem, want) in [(8.0, 0.0464), (32.0, 0.1856), (51.0, 0.29579999999999995),
        (52.0, 0.30000001192092896), (200.0, 0.30000001192092896)] {
        assert_eq!(radius_for_bucket(ppem, color_bucket(rune_core::color::hex("#1d1e22").unwrap())), want);
    }
    assert_eq!(color_bucket(rune_core::color::hex("#e6e6e6").unwrap()), 3);
    assert_eq!(color_bucket(rune_core::color::hex("#f1f1f1").unwrap()), 4);
    assert_eq!(color_bucket(rune_core::color::hex("#ff0000").unwrap()), 1);
}

#[test]
fn dilation_matches_coregraphics_paths() {
    let cases = parse_json_array(include_str!("smoothing_data/dilation.json"));
    let mut worst = 0.0f64;
    for c in &cases {
        let d = radius_for_bucket(field(c, "ppem").as_f64().unwrap(), luminance_bucket(rgb(field(c, "color"))));
        let model = dilate(&parse_path(field(c, "path")), d, d);
        let err = path_error(&model, &parse_path(field(c, "oracle"))).unwrap_or_else(|| panic!("structure differs in path {}", fmt_json(field(c, "id"))));
        worst = worst.max(err);
    }
    println!("{} paths, max coordinate error {worst:e} px", cases.len());
    assert!(worst < 1e-11, "max coordinate error {worst:e}");
}

/// The fonts' metrics as the native hint capture reported them, keyed by font name.
fn native_metrics(rows: &[Value]) -> std::collections::BTreeMap<String, HintMetrics> {
    let f = |r: &Value, k: &str| field(r, k).as_f64().unwrap();
    rows.iter().filter(|r| r.get("valid").and_then(Value::as_i64) == Some(1)).map(|r| (field(r, "font").as_str().unwrap().to_owned(), HintMetrics {
        upem: f(r, "upem"), x_height: f(r, "otop"), cap_height: f(r, "Xtop"), max_y: f(r, "fonttop"), stem_height: f(r, "stem"),
    })).collect()
}

#[test]
fn autohint_matches_native_transforms() {
    let rows: Vec<Value> = include_str!("smoothing_data/hints.jsonl").lines().map(parse_json).collect();
    let metrics = native_metrics(&rows);
    let (mut count, mut worst, mut mismatches) = (0, 0.0f64, 0);
    for r in &rows {
        let m = metrics[field(r, "font").as_str().unwrap()];
        let t = autohint(m, field(r, "ppem").as_f64().unwrap(), field(r, "d").as_f64().unwrap());
        mismatches += (t.is_some() != (r.get("valid").and_then(Value::as_i64) == Some(1))) as u32;
        if let Some(t) = t {
            count += 1;
            for (i, v) in t.values.iter().enumerate() {
                worst = worst.max((v - elem(field(r, "transform"), i).as_f64().unwrap()).abs());
            }
        }
    }
    println!("{count} transforms, max parameter error {worst:e}, {mismatches} validity mismatches");
    assert_eq!((count, mismatches), (180, 0));
    assert!(worst < 1e-12, "max parameter error {worst:e}");
}

#[test]
fn rune_font_metrics_match_the_native_hint_inputs() {
    let font = FontRef::from_index(INTER, 0).unwrap();
    let m = truetype_metrics(&font, &[]).unwrap();
    assert_eq!(m, HintMetrics { upem: 2048.0, x_height: 1132.0, cap_height: 1490.0, max_y: 2269.0, stem_height: 0.0 });
}

#[test]
fn flattening_emits_lines_within_coregraphics_tolerance() {
    let path = vec![Cmd::Move([0.0, 0.0]), Cmd::Cubic([0.0, 10.0], [10.0, 10.0], [10.0, 0.0]), Cmd::Quad([5.0, -6.0], [0.0, 0.0]), Cmd::Close];
    let flat = flatten(&path);
    assert!(flat.iter().all(|c| matches!(c, Cmd::Move(_) | Cmd::Line(_) | Cmd::Close)));
    assert!(flat.contains(&Cmd::Line([10.0, 0.0])) && flat[flat.len() - 2] == Cmd::Line([0.0, 0.0]));
    let lines = flat.iter().filter(|c| matches!(c, Cmd::Line(_))).count();
    assert!(lines > 8 && lines < 64, "{lines}");
}

/// A committed reference mask, cropped to its ink, back in its corpus tile.
fn reference_tile(blob: &[u8], crop: &Value) -> Vec<u8> {
    let [x0, y0, cw, ch, at] = std::array::from_fn(|i| elem(crop, i).as_u64().unwrap() as usize);
    let w = TILE.0;
    let mut out = vec![0u8; TILE.0 * TILE.1];
    for y in 0..ch {
        out[(y0 + y) * w + x0..(y0 + y) * w + x0 + cw].copy_from_slice(&blob[at + y * cw..at + (y + 1) * cw]);
    }
    out
}

/// Inter Regular through each pipeline against CoreGraphics with smoothing on (dark and white
/// ink) and off, at hinted and unhinted sizes and two phases.
#[test]
fn masks_match_coregraphics_within_three_levels() {
    let index = parse_json_array(include_str!("smoothing_data/masks.json"));
    let blob = include_bytes!("smoothing_data/masks.bin");
    let font = FontRef::from_index(INTER, 0).unwrap();
    let metrics = truetype_metrics(&font, &[]);
    for (pipeline, tag) in [(ApplePipeline::SMOOTHED, "on"), (ApplePipeline::UNSMOOTHED, "off")] {
        let mut stats = Stats::default();
        for c in &index {
            let ppem = field(c, "ppem").as_f64().unwrap();
            let phase = [elem(field(c, "phase"), 0).as_f64().unwrap(), elem(field(c, "phase"), 1).as_f64().unwrap()];
            let outline = design_outline(&font, &[], field(c, "glyph").as_u64().unwrap() as u16, ppem).unwrap();
            let d = radius_for_bucket(ppem, luminance_bucket(rgb(field(c, "color"))));
            let ours = tile(&prepare_outline(&outline, pipeline, ppem, d, phase, metrics));
            let before = stats.max;
            stats.add(&ours, &reference_tile(blob, field(c, tag)));
            assert!(stats.max <= 3 || before > 3, "smoothing {tag}: case {} ({} at {ppem} px) differs by {}", fmt_json(field(c, "case")), fmt_json(field(c, "char")), stats.max);
        }
        println!("smoothing {tag}: {}", stats.line());
        assert!(stats.max <= 3 && stats.mae() < 0.2, "{}", stats.line());
    }
}

/// The text system's own path: light ink dilates more than dark ink, so it gets its own masks.
#[test]
fn text_system_keys_glyphs_by_ink() {
    let mut ts = crate::TextSystem::default();
    // Select the CoreGraphics rasterizer; off macOS the default is WindfoilChromium.
    ts.set_font_smoothing(crate::FontSmoothing::On);
    ts.set_apple_pipeline(ApplePipeline::SMOOTHED);
    let style = rune_core::tok::TextStyle::new(16.0, 400.0);
    let mut dark = Vec::new();
    let mut light = Vec::new();
    ts.set_glyph_inks(rune_core::color::hex("#1d1e22").unwrap(), &[]);
    ts.glyphs("Hamburg", style, 1.0, [0.0, 0.0], &mut dark);
    let before = ts.atlas.rasterized();
    ts.set_glyph_inks(rune_core::color::Color::WHITE, &[]);
    ts.glyphs("Hamburg", style, 1.0, [0.0, 0.0], &mut light);
    assert_eq!(dark.len(), light.len());
    assert!(ts.atlas.rasterized() > before);
    let area = |q: &[crate::GlyphQuad]| q.iter().map(|q| q.rect[2] * q.rect[3]).sum::<f32>();
    assert!(area(&light) >= area(&dark));
    assert!(dark.iter().zip(&light).any(|(a, b)| a.uv != b.uv));
}

/// Each pipeline rasterizes its own masks; undilated glyphs ignore ink.
#[test]
fn pipelines_never_share_masks() {
    let mut ts = crate::TextSystem::default();
    // Select the CoreGraphics rasterizer; off macOS the default is WindfoilChromium.
    ts.set_font_smoothing(crate::FontSmoothing::On);
    let style = rune_core::tok::TextStyle::new(16.0, 400.0);
    let mut seen = Vec::new();
    for pipeline in [ApplePipeline::SMOOTHED, ApplePipeline::UNSMOOTHED, ApplePipeline { flatten: false, ..ApplePipeline::UNSMOOTHED }] {
        ts.set_apple_pipeline(pipeline);
        let before = ts.atlas.rasterized();
        let mut q = Vec::new();
        ts.glyphs("Hamburg", style, 1.0, [0.0, 0.0], &mut q);
        assert!(ts.atlas.rasterized() > before, "{pipeline:?} reused another pipeline's masks");
        seen.push(q);
    }
    ts.set_apple_pipeline(ApplePipeline::UNSMOOTHED);
    ts.set_glyph_inks(rune_core::color::Color::WHITE, &[]);
    let before = ts.atlas.rasterized();
    ts.glyphs("Hamburg", style, 1.0, [0.0, 0.0], &mut Vec::new());
    assert_eq!(ts.atlas.rasterized(), before);
}

// ---------------------------------------------------------------------------------------------
// Full corpus and cost measurements: explicit runs only.

fn corpus_dir() -> Option<std::path::PathBuf> {
    std::env::var_os("RUNE_MACOS_SMOOTHING_CORPUS").map(Into::into)
}

/// Inter Regular and Bold (the corpus's TTFs, `RUNE_MACOS_SMOOTHING_FONTS`) and the system
/// Helvetica, each with the face index that has the corpus's glyph ids.
fn corpus_fonts() -> Vec<(&'static str, Vec<u8>, u32)> {
    let mut fonts = vec![("Inter-Regular", INTER.to_vec(), 0)];
    if let Some(dir) = std::env::var_os("RUNE_MACOS_SMOOTHING_FONTS")
        && let Ok(bold) = std::fs::read(std::path::Path::new(&dir).join("Inter-Bold.ttf"))
    {
        fonts.push(("Inter-Bold", bold, 0));
    }
    if let Ok(helvetica) = std::fs::read("/System/Library/Fonts/Helvetica.ttc") {
        let full = |f: &FontRef<'_>| {
            f.name().ok().and_then(|n| {
                n.localized_strings(name_id::FULL_NAME)
                    .next()
                    .map(|s| s.chars().collect::<String>())
            })
        };
        let index = (0u32..).take_while(|&i| FontRef::from_index(&helvetica, i).is_ok()).find(|&i| {
            FontRef::from_index(&helvetica, i).ok().as_ref().and_then(full).as_deref() == Some("Helvetica")
        });
        if let Some(index) = index {
            fonts.push(("Helvetica", helvetica, index));
        }
    }
    fonts
}

#[test]
#[ignore = "needs RUNE_MACOS_SMOOTHING_CORPUS"]
fn full_corpus() {
    use std::io::{BufRead, Read};
    let dir = corpus_dir().expect("RUNE_MACOS_SMOOTHING_CORPUS");
    let lines = |name: &str| -> Vec<Value> {
        std::io::BufReader::new(std::fs::File::open(dir.join(name)).unwrap()).lines().map(|l| parse_json(&l.unwrap())).collect()
    };
    let paths = lines("paths.jsonl");
    let (mut worst, mut structure) = (0.0f64, 0);
    for p in &paths {
        let d = radius_for_bucket(field(p, "ppem").as_f64().unwrap(), luminance_bucket(rgb(field(p, "color"))));
        if let Some(e) = path_error(&dilate(&parse_path(field(p, "path")), d, d), &parse_path(field(p, "oracle"))) {
            structure += 1;
            worst = worst.max(e);
        }
    }
    println!("dilation: {structure}/{} paths with matching structure, max coordinate error {worst:e} px", paths.len());

    let fonts = corpus_fonts();
    let refs: Vec<_> = fonts.iter().map(|(name, data, index)| {
        let font = FontRef::from_index(data, *index).unwrap();
        let mut metrics = truetype_metrics(&font, &[]);
        if std::env::var_os("NO_STEM").is_some() {
            metrics = metrics.map(|m| HintMetrics { stem_height: 0.0, ..m });
        }
        println!("{name}: {metrics:?}");
        (*name, font, metrics)
    }).collect();
    for (name, font, _) in &refs {
        let (mut same, mut total, mut worst) = (0, 0, 0.0f64);
        for p in paths.iter().filter(|p| p.get("font").and_then(Value::as_str) == Some(*name)) {
            total += 1;
            let ours = design_outline(font, &[], field(p, "glyph").as_u64().unwrap() as u16, field(p, "ppem").as_f64().unwrap()).unwrap();
            if let Some(e) = path_error(&ours, &parse_path(field(p, "path"))) {
                same += 1;
                worst = worst.max(e);
            } else if std::env::var_os("DBG").is_some() && p.get("bucket").and_then(Value::as_i64) == Some(0) && p.get("ppem").and_then(Value::as_f64) == Some(8.0) {
                println!("{name} {} ours {:?}\nct {:?}", fmt_json(field(p, "char")), ours, parse_path(field(p, "path")));
            }
        }
        println!("{name}: rune_font outlines match CoreText's structure in {same}/{total}, max coordinate error {worst:e} px");
    }
    let mut groups: std::collections::BTreeMap<String, Stats> = Default::default();
    let mut masks = std::io::BufReader::new(std::fs::File::open(dir.join("masks.bin")).unwrap());
    let mut cg = vec![0u8; TILE.0 * TILE.1];
    let mut off = cg.clone();
    let undilated_no_hint = ApplePipeline { hint: false, ..ApplePipeline::UNSMOOTHED };
    let undilated_analytic = ApplePipeline { flatten: false, ..ApplePipeline::UNSMOOTHED };
    let runs = [
        ("on", ApplePipeline::SMOOTHED, true),
        ("off", ApplePipeline::UNSMOOTHED, false),
        ("off, no hinter", undilated_no_hint, false),
        ("off, analytic flattening", undilated_analytic, false),
    ];
    for c in lines("cases.jsonl") {
        masks.read_exact(&mut cg).unwrap();
        masks.read_exact(&mut off).unwrap();
        let p = &paths[field(&c, "path").as_u64().unwrap() as usize];
        let Some((name, font, metrics)) = refs.iter().find(|r| p.get("font").and_then(Value::as_str) == Some(r.0)) else { continue };
        let ppem = field(p, "ppem").as_f64().unwrap();
        let phase = [elem(field(&c, "phase"), 0).as_f64().unwrap(), elem(field(&c, "phase"), 1).as_f64().unwrap()];
        let bucket = luminance_bucket(rgb(field(p, "color")));
        let outline = design_outline(font, &[], field(p, "glyph").as_u64().unwrap() as u16, ppem).unwrap();
        let scale = field(&c, "scale").as_u64().unwrap();
        let hinted = phase[1] == 0.0 && ppem <= 18.0;
        let ink = match bucket { 0 => " dark", 4 => " light", _ => "" };
        for (run, pipeline, smoothed) in runs {
            let ours = tile(&prepare_outline(&outline, pipeline, ppem, radius_for_bucket(ppem, bucket), phase, *metrics));
            let reference = if smoothed { &cg } else { &off };
            let mut one = Stats::default();
            one.add(&ours, reference);
            if one.max > 3 && (run == "on" || run == "off") && std::env::var_os("LIST").is_some() {
                println!("over 3 [{run}]: {name} {} {ppem} px bucket {bucket} phase {phase:?} {scale}x: max {}", fmt_json(field(p, "char")), one.max);
            }
            for g in [format!("{run}: all"), format!("{run}: {scale}x{ink}"), format!("{run}: font {name}"),
                format!("{run}: {}", if hinted { "hinted sizes" } else { "unhinted" })] {
                groups.entry(g).or_default().add(&ours, reference);
            }
            if run == "on" || run == "off" {
                groups.entry(format!("{run}: ppem {ppem:>2}")).or_default().add(&ours, reference);
            }
        }
    }
    for (g, s) in &groups {
        println!("{g:<20} {}", s.line());
    }
    assert!(worst < 1e-11 && structure == paths.len());
    // f32 coverage at a different integer offset than the spec's tiles adds the odd level.
    assert!(groups["on: all"].max <= 4 && groups["off: all"].max <= 3);
}

/// SF Pro from the system's SFNS.ttf against a CoreText capture of it (body 16 px at opsz 16,
/// headings 28–32 px at opsz = size; `RUNE_MACOS_SMOOTHING_SF=<dir>`). `SF_STEM` overrides the
/// descriptor stemH the autohinter uses.
#[test]
#[ignore = "needs RUNE_MACOS_SMOOTHING_SF and macOS's SFNS.ttf"]
fn sf_corpus() {
    use std::io::{BufRead, Read};
    let dir: std::path::PathBuf = std::env::var_os("RUNE_MACOS_SMOOTHING_SF").expect("RUNE_MACOS_SMOOTHING_SF").into();
    let lines = |name: &str| -> Vec<Value> {
        std::io::BufReader::new(std::fs::File::open(dir.join(name)).unwrap()).lines().map(|l| parse_json(&l.unwrap())).collect()
    };
    let data = std::fs::read("/System/Library/Fonts/SFNS.ttf").unwrap();
    let font = FontRef::from_index(&data, 0).unwrap();
    let stem: Option<f64> = rune_core::env::var("SF_STEM").and_then(|v| v.parse().ok());
    let coords = |p: &Value| -> Vec<i16> {
        let mut out = Vec::new();
        let settings = [
            (tags::OPSZ, field(p, "opsz").as_f64().unwrap() as f32),
            (tags::WGHT, field(p, "wght").as_f64().unwrap() as f32),
        ];
        font.normalize_coords(&settings, &mut out).ok();
        out.into_iter().map(F2Dot14::to_raw).collect()
    };
    let paths = lines("paths.jsonl");
    // Native dilation and autohint transforms.
    let (mut worst, mut structure) = (0.0f64, 0);
    for p in &paths {
        let d = radius_for_bucket(field(p, "ppem").as_f64().unwrap(), luminance_bucket(rgb(field(p, "color"))));
        // rune_json parses decimals via f64::from_str (nearest f64, <= 0.5 ulp); the radius itself is exact.
        assert!((d - field(p, "dy").as_f64().unwrap()).abs() < 1e-15, "{d} vs {}", fmt_json(field(p, "dy")));
        if let Some(e) = path_error(&dilate(&parse_path(field(p, "path")), d, d), &parse_path(field(p, "oracle"))) {
            structure += 1;
            worst = worst.max(e);
        }
    }
    println!("SF dilation: {structure}/{} paths with matching structure, max coordinate error {worst:e} px", paths.len());
    let (mut hints, mut hint_err, mut validity) = (0, 0.0f64, 0);
    let mut metric_err = 0.0f64;
    for r in lines("hints.jsonl") {
        let c = coords(&r);
        let m = truetype_metrics(&font, &c).unwrap();
        metric_err = metric_err.max((m.x_height - field(&r, "otop").as_f64().unwrap()).abs()).max((m.cap_height - field(&r, "Xtop").as_f64().unwrap()).abs())
            .max((m.max_y - field(&r, "fonttop").as_f64().unwrap()).abs());
        let m = HintMetrics { stem_height: field(&r, "stem").as_f64().unwrap(), ..m };
        let t = autohint(m, field(&r, "ppem").as_f64().unwrap(), field(&r, "d").as_f64().unwrap());
        validity += (t.is_some() != (r.get("valid").and_then(Value::as_i64) == Some(1))) as u32;
        if let Some(t) = t {
            hints += 1;
            for (i, v) in t.values.iter().enumerate() {
                hint_err = hint_err.max((v - elem(field(&r, "transform"), i).as_f64().unwrap()).abs());
            }
        }
    }
    println!("SF descriptor stemH: {}", truetype_metrics(&font, &[]).unwrap().stem_height);
    println!("SF autohint: rune_font metrics vs CoreGraphics max error {metric_err} units; {hints} transforms with the native stemH, max parameter error {hint_err:e}, {validity} validity mismatches");

    let mut groups: std::collections::BTreeMap<String, Stats> = Default::default();
    let mut masks = std::io::BufReader::new(std::fs::File::open(dir.join("masks.bin")).unwrap());
    let mut on = vec![0u8; TILE.0 * TILE.1];
    let mut off = on.clone();
    let mut metrics: std::collections::HashMap<Vec<i16>, Option<HintMetrics>> = Default::default();
    for c in lines("cases.jsonl") {
        masks.read_exact(&mut on).unwrap();
        masks.read_exact(&mut off).unwrap();
        let p = &paths[field(&c, "path").as_u64().unwrap() as usize];
        let co = coords(p);
        let m = *metrics.entry(co.clone()).or_insert_with(|| truetype_metrics(&font, &co).map(|m| HintMetrics { stem_height: stem.unwrap_or(m.stem_height), ..m }));
        let ppem = field(p, "ppem").as_f64().unwrap();
        let phase = [elem(field(&c, "phase"), 0).as_f64().unwrap(), elem(field(&c, "phase"), 1).as_f64().unwrap()];
        let bucket = luminance_bucket(rgb(field(p, "color")));
        let outline = design_outline(&font, &co, field(p, "glyph").as_u64().unwrap() as u16, ppem).unwrap();
        let scale = field(&c, "scale").as_u64().unwrap();
        let ink = match bucket { 0 => " dark", 4 => " light", _ => "" };
        let size = format!("{ppem} px wght {}", fmt_json(field(p, "wght")));
        for (run, pipeline, reference) in [("on", ApplePipeline::SMOOTHED, &on), ("off", ApplePipeline::UNSMOOTHED, &off)] {
            let ours = tile(&prepare_outline(&outline, pipeline, ppem, radius_for_bucket(ppem, bucket), phase, m));
            let mut one = Stats::default();
            one.add(&ours, reference);
            if one.max > 3 && std::env::var_os("LIST").is_some() {
                println!("over 3 [{run}]: {} {size} bucket {bucket} phase {phase:?} {scale}x: max {}", fmt_json(field(p, "char")), one.max);
            }
            for g in [format!("{run}: all"), format!("{run}: {scale}x{ink}"), format!("{run}: {size}"),
                format!("{run}: {}", if phase[1] == 0.0 && ppem <= 18.0 { "hinted (16 px, phase y 0)" } else { "unhinted" })] {
                groups.entry(g).or_default().add(&ours, reference);
            }
        }
    }
    for (g, s) in &groups {
        println!("SF {g:<28} {}", s.line());
    }
}

/// Rasterization time per glyph on the macOS path, smoothed and unsmoothed, and the atlas
/// texels five ink buckets need against one.
#[test]
#[ignore = "timing; run in release"]
fn rasterize_cost() {
    let font = FontRef::from_index(INTER, 0).unwrap();
    let text = "The quick brown fox jumps over the lazy dog. SPHINX OF BLACK QUARTZ, JUDGE MY VOW! 0123456789 @&%?";
    let glyphs: Vec<u16> = {
        let cmap = font.cmap().unwrap();
        let mut ids: Vec<u16> = text.chars().filter_map(|ch| cmap.map(ch).map(GlyphId::to_u16)).collect();
        ids.sort_unstable();
        ids.dedup();
        ids
    };
    let rounds = 20;
    for (ppem, scale) in [(13.0f32, 1.0f32), (16.0, 1.0), (26.0, 2.0), (32.0, 2.0)] {
        let n = (rounds * glyphs.len() * 4) as f64;
        let mut smoothing = Smoothing::default();
        smoothing.set_pipeline(ApplePipeline::SMOOTHED);
        let mut per_bucket = [0usize; 5];
        let start = rune_core::time::now();
        for _ in 0..rounds {
            for &g in &glyphs {
                for subpx in 0..4 {
                    let radius = radius_for_bucket(ppem as f64, 0);
                    let job = Job { font: &font, key: (0, 0, 0), coords: &[], glyph: g, ppem, phase_x: subpx as f32 / 4.0, shift_y: 0.0, radius, skew: 0 };
                    per_bucket[0] += smoothing.mask(&job).map_or(0, |m| m.0.len());
                }
            }
        }
        let new = start.elapsed().as_secs_f64() * 1e6 / n;
        smoothing.set_pipeline(ApplePipeline::UNSMOOTHED);
        let start = rune_core::time::now();
        for _ in 0..rounds {
            for &g in &glyphs {
                for subpx in 0..4 {
                    let job = Job { font: &font, key: (0, 0, 0), coords: &[], glyph: g, ppem, phase_x: subpx as f32 / 4.0, shift_y: 0.0, radius: 0.0, skew: 0 };
                    std::hint::black_box(smoothing.mask(&job));
                }
            }
        }
        let unsmoothed = start.elapsed().as_secs_f64() * 1e6 / n;
        smoothing.set_pipeline(ApplePipeline::SMOOTHED);
        let mut radii = vec![radius_for_bucket(ppem as f64, 0)];
        for (b, slot) in per_bucket.iter_mut().enumerate().skip(1) {
            let radius = radius_for_bucket(ppem as f64, b as u8);
            if radii.contains(&radius) {
                continue;
            }
            radii.push(radius);
            for &g in &glyphs {
                for subpx in 0..4 {
                    let job = Job { font: &font, key: (0, 0, 0), coords: &[], glyph: g, ppem, phase_x: subpx as f32 / 4.0, shift_y: 0.0, radius, skew: 0 };
                    *slot += smoothing.mask(&job).map_or(0, |m| m.0.len()) * rounds;
                }
            }
        }
        let one = per_bucket[0] as f64;
        println!("{ppem} px ({scale}x): {:.2} us/glyph smoothed, {:.2} us/glyph unsmoothed; texels {}, all five buckets {} distinct radii, x{:.2} of one",
            new, unsmoothed, per_bucket[0] / rounds, radii.len(), per_bucket.iter().sum::<usize>() as f64 / one);
    }
}

/// Reference `Vec`-allocating derivative root solver kept for 0-ULP differential testing.
fn reference_roots(p: [Point; 4], axis: usize) -> Vec<f64> {
    let [p0, p1, p2, p3] = p.map(|v| v[axis]);
    let a = (p1 - p2).mul_add(3.0, p3 - p0);
    let b = p1.mul_add(-2.0, p0 + p2);
    let disc = (p0 - p1).mul_add(p3, p2.mul_add(p2 - p0, (p1 - p2) * p1));
    if disc < 0.0 {
        return vec![];
    }
    let mut ts = if a == 0.0 {
        if b == 0.0 { vec![] } else { vec![(p0 - p1) * 0.5 / b] }
    } else if b == 0.0 && disc == 0.0 {
        vec![]
    } else {
        let q = -(if b < 0.0 { -1.0f64 } else { 1.0f64 }).mul_add(disc.sqrt(), b);
        vec![q / a, (p[1][1] - p[0][1]) / q]
    };
    ts.retain(|t| t.is_finite() && *t >= 1e-10 && *t <= 0.9999999999);
    ts.sort_unstable_by(f64::total_cmp);
    ts.dedup_by(|a, b| (*a - *b).abs() < 1e-12);
    ts
}

/// Reference `Vec`-allocating monotonic cubic splitter kept for 0-ULP differential testing.
fn reference_monotonic_parts(p: [Point; 4], axis: usize) -> Vec<[Point; 4]> {
    let mut prev = 0.0;
    let mut rem = p;
    let rs = reference_roots(p, axis);
    let mut out = Vec::with_capacity(rs.len() + 1);
    for t in rs {
        let (a, b) = split(rem, (t - prev) / (1.0 - prev));
        out.push(a);
        rem = b;
        prev = t;
    }
    out.push(rem);
    out
}

/// Reference `dilate()` using `reference_monotonic_parts` for end-to-end 0-ULP parity.
fn reference_dilate(path: &[Cmd], dx: f64, dy: f64) -> Path {
    let mut d = Dilator { out: vec![], cur: [0.0; 2], first: [0.0; 2], started: false, dx: dx as f32, dy: dy as f32 };
    let cubic = |d: &mut Dilator, p: [Point; 4]| {
        for xpart in reference_monotonic_parts(p, 0) {
            for part in reference_monotonic_parts(xpart, 1) {
                d.emit(part[3], Some((part[1], part[2])));
            }
        }
    };
    for c in normalize(path) {
        match c {
            Cmd::Move(p) => {
                d.close();
                d.cur = f32p(p);
                d.first = d.cur;
            }
            Cmd::Line(p) => d.emit(p, None),
            Cmd::Quad(q, p) => {
                let cur = d.cur;
                let qc = q.map(|x| (2.0 * x / 3.0) as f32);
                let a = [(cur[0] as f32 / 3.0 + qc[0]) as f64, (cur[1] as f32 / 3.0 + qc[1]) as f64];
                let b = [p[0] / 3.0 + qc[0] as f64, p[1] / 3.0 + qc[1] as f64];
                cubic(&mut d, [cur, a, b, p]);
            }
            Cmd::Cubic(a, b, p) => {
                let cur = d.cur;
                cubic(&mut d, [cur, a, b, p]);
            }
            Cmd::Close => d.close(),
        }
    }
    d.close();
    d.out
}

fn assert_roots_bit_exact(got: (Option<f64>, Option<f64>), want: &[f64], ctx: &str) {
    assert!(got.0.is_some() || got.1.is_none(), "{ctx}: sparse root tuple {got:?}");
    let got_vec: Vec<f64> = got.0.into_iter().chain(got.1).collect();
    assert_eq!(got_vec.len(), want.len(), "{ctx}: root count mismatch: got {got_vec:?}, want {want:?}");
    for (i, (a, b)) in got_vec.iter().zip(want).enumerate() {
        assert_eq!(a.to_bits(), b.to_bits(), "{ctx}: root {i} mismatch: got {a:?}, want {b:?}");
    }
}

fn assert_parts_bit_exact(got: &[[Point; 4]], want: &[[Point; 4]], ctx: &str) {
    assert_eq!(got.len(), want.len(), "{ctx}: part count mismatch");
    for (i, (a, b)) in got.iter().zip(want).enumerate() {
        for j in 0..4 {
            for k in 0..2 {
                assert_eq!(
                    a[j][k].to_bits(),
                    b[j][k].to_bits(),
                    "{ctx}: part {i} point {j} coord {k} mismatch: got {:?}, want {:?}",
                    a[j][k],
                    b[j][k],
                );
            }
        }
    }
}

fn assert_paths_bit_exact(got: &[Cmd], want: &[Cmd], ctx: &str) {
    assert_eq!(got.len(), want.len(), "{ctx}: command count mismatch");
    let eq_pt = |p: Point, q: Point| p[0].to_bits() == q[0].to_bits() && p[1].to_bits() == q[1].to_bits();
    for (i, (a, b)) in got.iter().zip(want).enumerate() {
        let same = match (*a, *b) {
            (Cmd::Move(p), Cmd::Move(q)) | (Cmd::Line(p), Cmd::Line(q)) => eq_pt(p, q),
            (Cmd::Quad(a0, a1), Cmd::Quad(b0, b1)) => eq_pt(a0, b0) && eq_pt(a1, b1),
            (Cmd::Cubic(a0, a1, a2), Cmd::Cubic(b0, b1, b2)) => eq_pt(a0, b0) && eq_pt(a1, b1) && eq_pt(a2, b2),
            (Cmd::Close, Cmd::Close) => true,
            _ => false,
        };
        assert!(same, "{ctx}: cmd {i} mismatch: got {a:?}, want {b:?}");
    }
}

#[test]
fn cubic_monotonic_split_matches_reference_exhaustively() {
    const VALS: [f64; 3] = [-1.0, 0.0, 1.0];
    let mut tested = 0usize;
    for code in 0..6_561usize {
        let mut rem = code;
        let mut p = [[0.0; 2]; 4];
        for pt in &mut p {
            for coord in pt.iter_mut() {
                *coord = VALS[rem % 3];
                rem /= 3;
            }
        }
        tested += 1;
        for axis in [0, 1] {
            let want_roots = reference_roots(p, axis);
            assert_roots_bit_exact(roots(p, axis), &want_roots, "exhaustive");
            let mut got_parts = Vec::new();
            for_each_monotonic_part(p, axis, |part| got_parts.push(part));
            let want_parts = reference_monotonic_parts(p, axis);
            assert_parts_bit_exact(&got_parts, &want_parts, "exhaustive");
        }
    }
    assert_eq!(tested, 6_561);
}

#[test]
fn cubic_roots_boundary_and_near_duplicate_cases() {
    let collinear = [[0.0, 0.0], [1.0, 1.0], [2.0, 2.0], [3.0, 3.0]];
    assert_eq!(roots(collinear, 0), (None, None));
    assert_eq!(roots(collinear, 1), (None, None));

    // a == 0.0, b != 0.0 -> single root (p0 - p1) * 0.5 / b = 0.25.
    let a_zero = [[0.0, 0.0], [-0.5, 0.0], [0.0, 0.0], [1.5, 0.0]];
    assert_eq!(roots(a_zero, 0), (Some(0.25), None));

    // a != 0.0, b == 0.0 && disc == 0.0 -> early return (None, None).
    let b_disc_zero = [[0.0, 0.0], [0.0, 0.0], [0.0, 0.0], [1.0, 0.0]];
    assert_eq!(roots(b_disc_zero, 0), (None, None));

    // disc < 0.0 -> no real derivative roots.
    let disc_neg = [[0.0, 0.0], [1.0, 0.0], [2.0, 0.0], [4.0, 0.0]];
    assert_eq!(roots(disc_neg, 0), (None, None));

    // Exact x = [0.0, 0.5, 1.0, -0.5] yields a = -2.0, b = 0.0, disc = 1.0, q = -1.0, so
    // q / a = 0.5 and the second root is -(p[1][1] - p[0][1]) with zero rounding error.
    let with_second = |t1: f64| [[0.0, 0.0], [0.5, -t1], [1.0, 0.0], [-0.5, 0.0]];

    // Inclusive filter bounds 1e-10 and 0.9999999999, plus 1 ULP outside each bound.
    let lo_in = 1e-10_f64;
    let lo_out = f64::from_bits(lo_in.to_bits() - 1);
    let hi_in = 0.9999999999_f64;
    let hi_out = f64::from_bits(hi_in.to_bits() + 1);
    assert_eq!(roots(with_second(lo_in), 0), (Some(lo_in), Some(0.5)));
    assert_eq!(roots(with_second(lo_out), 0), (Some(0.5), None));
    assert_eq!(roots(with_second(hi_in), 0), (Some(0.5), Some(hi_in)));
    assert_eq!(roots(with_second(hi_out), 0), (Some(0.5), None));

    // Twin roots separated by 5e-13 (< 1e-12) deduplicate retaining `lo` regardless of order.
    let twin_below = 0.5 - 5e-13;
    let twin_above = 0.5 + 5e-13;
    assert_eq!(roots(with_second(twin_below), 0), (Some(twin_below), None));
    assert_eq!(roots(with_second(twin_above), 0), (Some(0.5), None));

    // Twin roots separated by 2e-12 (>= 1e-12) both survive, sorted ascending.
    let sep_below = 0.5 - 2e-12;
    let sep_above = 0.5 + 2e-12;
    assert_eq!(roots(with_second(sep_below), 0), (Some(sep_below), Some(0.5)));
    assert_eq!(roots(with_second(sep_above), 0), (Some(0.5), Some(sep_above)));

    // Differential check on all boundary, twin, and non-finite (NaN / ±Inf) inputs.
    let torture = [
        collinear,
        a_zero,
        b_disc_zero,
        disc_neg,
        with_second(lo_in),
        with_second(lo_out),
        with_second(hi_in),
        with_second(hi_out),
        with_second(twin_below),
        with_second(twin_above),
        with_second(sep_below),
        with_second(sep_above),
        with_second(f64::NAN),
        with_second(f64::INFINITY),
        with_second(f64::NEG_INFINITY),
        [[f64::NAN, 0.0], [0.5, -0.5], [1.0, 0.0], [-0.5, 0.0]],
        [[f64::INFINITY, 0.0], [0.5, -0.5], [1.0, 0.0], [-0.5, 0.0]],
        [[f64::NEG_INFINITY, 0.0], [0.5, -0.5], [1.0, 0.0], [-0.5, 0.0]],
        [[0.0, 0.0], [0.0, 1.0], [0.0, -1.0], [0.0, 1.0]],
    ];
    for (idx, p) in torture.into_iter().enumerate() {
        for axis in [0, 1] {
            let ctx = format!("torture[{idx}] axis={axis}");
            assert_roots_bit_exact(roots(p, axis), &reference_roots(p, axis), &ctx);
            let mut got = Vec::new();
            for_each_monotonic_part(p, axis, |part| got.push(part));
            assert_parts_bit_exact(&got, &reference_monotonic_parts(p, axis), &ctx);
        }
    }
}

#[test]
fn dilate_full_inter_charset_matches_reference_bit_for_bit() {
    let font = FontRef::from_index(INTER, 0).unwrap();
    let glyphs: Vec<u16> = (0..font.maxp().unwrap().num_glyphs).collect();
    assert!(glyphs.len() > 500, "expected full Inter charset, got {} glyphs", glyphs.len());

    let mut tested_outlines = 0usize;
    for (ppem, bucket) in [(13.0_f64, 0u8), (16.0, 4)] {
        let d = radius_for_bucket(ppem, bucket);
        for &g in &glyphs {
            let Some(outline) = design_outline(&font, &[], g, ppem) else {
                continue;
            };
            if outline.is_empty() {
                continue;
            }
            tested_outlines += 1;
            let got = dilate(&outline, d, d);
            let want = reference_dilate(&outline, d, d);
            assert_paths_bit_exact(&got, &want, &format!("glyph {g} ppem={ppem} bucket={bucket}"));
        }
    }
    assert!(tested_outlines > 500, "expected non-empty outlines, got {tested_outlines}");
}
