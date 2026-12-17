use rune::render::{Instance, KIND_RECT, unpack_clip_radii};
use rune::{Color, Cx, El, Env, Runtime, col};

use super::Progress;
use crate::{Kit, ProgressMetrics};

fn assert_near(actual: f32, expected: f32, eps: f32, label: &str) {
    assert!(
        (actual - expected).abs() <= eps,
        "{label}: expected {expected}, got {actual} (diff {})",
        (actual - expected).abs()
    );
}

fn assert_rgba_near(actual: [f32; 4], expected: [f32; 4], label: &str) {
    for i in 0..4 {
        assert_near(actual[i], expected[i], 1e-4, &format!("{label}[{i}]"));
    }
}

fn rect_matches(a: [f32; 4], b: [f32; 4]) -> bool {
    (a[0] - b[0]).abs() < 0.5
        && (a[1] - b[1]).abs() < 0.5
        && (a[2] - b[2]).abs() < 0.5
        && (a[3] - b[3]).abs() < 0.5
}

fn find_track_instance<S: 'static>(rt: &Runtime<S>, track_rect: [f32; 4]) -> &Instance {
    rt.instances
        .iter()
        .find(|i| i.params[1] == KIND_RECT && rect_matches(i.rect, track_rect))
        .unwrap_or_else(|| panic!("no track instance matching {track_rect:?}"))
}

fn find_fill_instance<S: 'static>(rt: &Runtime<S>, fill_rect: [f32; 4]) -> &Instance {
    // Match from the back so at value = 1.0 (when fill matches track's rect) we pick fill.
    rt.instances
        .iter()
        .rfind(|i| i.params[1] == KIND_RECT && rect_matches(i.rect, fill_rect))
        .unwrap_or_else(|| panic!("no fill instance matching {fill_rect:?}"))
}

fn find_el<'a>(els: &'a [rune::ElementInfo], suffix: &str) -> &'a rune::ElementInfo {
    els.iter()
        .find(|e| e.path.ends_with(suffix))
        .unwrap_or_else(|| panic!("no element with path suffix {suffix:?}"))
}

fn find_a11y<'a>(v: &'a rune::rune_json::Value, key: &str) -> Option<&'a rune::rune_json::Value> {
    if v["key"] == key {
        return Some(v);
    }
    v["children"].as_array()?.iter().find_map(|c| find_a11y(c, key))
}

#[test]
fn progress_default_is_bit_identical_to_explicit_kit_defaults() {
    fn view_default(kit: &Kit, _: &mut Cx<Kit>) -> El {
        col()
            .w(200.0)
            .gap(8.0)
            .child(Progress::new(Some(0.4)).build(kit).key("det"))
            .child(Progress::new(None).build(kit).key("indet"))
    }

    fn view_explicit(kit: &Kit, _: &mut Cx<Kit>) -> El {
        let m = kit.progress_metrics();
        col()
            .w(200.0)
            .gap(8.0)
            .child(
                Progress::new(Some(0.4))
                    .height(m.height)
                    .color(kit.c.border_active)
                    .track_color(kit.c.surface_base)
                    .build(kit)
                    .key("det"),
            )
            .child(
                Progress::new(None)
                    .height(m.height)
                    .color(kit.c.border_active)
                    .track_color(kit.c.surface_base)
                    .build(kit)
                    .key("indet"),
            )
    }

    let mut custom_light = Kit::neutral(false);
    custom_light.metrics.progress = Some(ProgressMetrics {
        height: 6.0,
        border_width: 0.0,
        track_radius: 999.0,
        fill_radius: 2.0,
    });
    let mut custom_dark = Kit::neutral(true);
    custom_dark.metrics.progress = Some(ProgressMetrics {
        height: 12.0,
        border_width: 1.0,
        track_radius: 999.0,
        fill_radius: 0.0,
    });

    for (name, kit, want_h) in [
        ("neutral-light", Kit::neutral(false), 8.0),
        ("neutral-dark", Kit::neutral(true), 8.0),
        ("custom-metrics-light", custom_light, 6.0),
        ("custom-metrics-dark", custom_dark, 12.0),
    ] {
        let mut rt_def = Runtime::new(kit.clone(), view_default, (200.0, 120.0), Env::new(kit.dark, 1.0));
        rt_def.frame(0.5);

        let mut rt_exp = Runtime::new(kit.clone(), view_explicit, (200.0, 120.0), Env::new(kit.dark, 1.0));
        rt_exp.frame(0.5);

        assert_eq!(rt_def.instances.len(), rt_exp.instances.len(), "{name}: instance count");
        for (a, b) in rt_def.instances.iter().zip(&rt_exp.instances) {
            assert_eq!(a.rect, b.rect, "{name}: rect");
            assert_eq!(a.radii, b.radii, "{name}: radii");
            assert_eq!(a.clip, b.clip, "{name}: clip");
            assert_eq!(a.fade, b.fade, "{name}: fade");
            assert_eq!(a.fill, b.fill, "{name}: fill");
            assert_eq!(a.border, b.border, "{name}: border");
        }

        let els = rt_def.elements();
        let track = find_el(&els, "/det/track");
        let fill = find_el(&els, "/det/track/fill");
        assert_near(track.rect[2], 200.0, 0.5, &format!("{name}: default track width"));
        assert_eq!(track.rect[3], want_h, "{name}: default height");
        assert_eq!(track.fill, kit.c.surface_base, "{name}: default track colour");
        assert_eq!(fill.fill, kit.c.border_active, "{name}: default indicator colour");
    }
}

#[test]
fn progress_sibling_bars_accept_independent_height_and_color_overrides_on_shared_kit() {
    let warn = Color { r: 0.95, g: 0.6, b: 0.1, a: 1.0 };
    let warn_track = Color { r: 0.25, g: 0.18, b: 0.1, a: 1.0 };
    let danger = Color { r: 0.9, g: 0.15, b: 0.2, a: 1.0 };
    let danger_track = Color { r: 0.3, g: 0.1, b: 0.12, a: 0.6 };

    struct Palette {
        warn: Color,
        warn_track: Color,
        danger: Color,
        danger_track: Color,
    }

    fn view(p: &Palette, _: &mut Cx<Palette>) -> El {
        let mut k = Kit::neutral(true);
        k.metrics.progress = Some(ProgressMetrics { height: 10.0, ..ProgressMetrics::kit(&k) });
        col()
            .w(200.0)
            .gap(8.0)
            .child(
                Progress::new(Some(0.35))
                    .height(4.0)
                    .color(p.warn)
                    .track_color(p.warn_track)
                    .build(&k)
                    .key("slim-warn"),
            )
            .child(
                Progress::new(Some(0.8))
                    .height(14.0)
                    .color(p.danger)
                    .track_color(p.danger_track)
                    .build(&k)
                    .key("tall-danger"),
            )
            .child(Progress::new(Some(0.5)).build(&k).key("kit-default"))
            .child(Progress::new(Some(0.5)).height(6.0).build(&k).key("height-only"))
            .child(Progress::new(Some(0.5)).color(p.warn).build(&k).key("color-only"))
            .child(Progress::new(Some(0.5)).track_color(p.danger_track).build(&k).key("track-only"))
    }

    let k = Kit::neutral(true);
    let mut rt = Runtime::new(
        Palette { warn, warn_track, danger, danger_track },
        view,
        (200.0, 200.0),
        Env::new(true, 1.0),
    );
    assert!(!rt.frame(0.0));

    let els = rt.elements();

    let cases: &[(&str, f32, f32, Color, Color)] = &[
        ("slim-warn", 4.0, 70.0, warn, warn_track),
        ("tall-danger", 14.0, 160.0, danger, danger_track),
        ("kit-default", 10.0, 100.0, k.c.border_active, k.c.surface_base),
        ("height-only", 6.0, 100.0, k.c.border_active, k.c.surface_base),
        ("color-only", 10.0, 100.0, warn, k.c.surface_base),
        ("track-only", 10.0, 100.0, k.c.border_active, danger_track),
    ];

    for &(key, want_h, want_fill_w, want_color, want_track) in cases {
        let track = find_el(&els, &format!("/{key}/track"));
        let fill = find_el(&els, &format!("/{key}/track/fill"));

        assert_near(track.rect[2], 200.0, 0.5, &format!("{key} track width"));
        assert_near(track.rect[3], want_h, 1e-3, &format!("{key} track height"));
        assert_near(fill.rect[3], want_h, 1e-3, &format!("{key} fill height"));
        assert_near(fill.rect[2], want_fill_w, 0.5, &format!("{key} fill width"));
        assert_eq!(track.fill, want_track, "{key} track element colour");
        assert_eq!(fill.fill, want_color, "{key} fill element colour");

        let track_inst = find_track_instance(&rt, track.rect);
        let fill_inst = find_fill_instance(&rt, fill.rect);
        assert_near(track_inst.rect[3], want_h, 1e-3, &format!("{key} track instance height"));
        assert_near(fill_inst.rect[3], want_h, 1e-3, &format!("{key} fill instance height"));
        assert_rgba_near(track_inst.fill, want_track.premul_srgb(1.0), &format!("{key} track instance fill"));
        assert_rgba_near(fill_inst.fill, want_color.premul_srgb(1.0), &format!("{key} fill instance fill"));
    }
}

#[test]
fn progress_indeterminate_applies_height_color_and_track_color_overrides() {
    let accent = Color { r: 0.2, g: 0.75, b: 0.95, a: 1.0 };
    let track_bg = Color { r: 0.12, g: 0.16, b: 0.22, a: 1.0 };

    fn view(colors: &(Color, Color), _: &mut Cx<(Color, Color)>) -> El {
        let k = Kit::neutral(true);
        col().w(200.0).child(
            Progress::new(None)
                .height(6.0)
                .color(colors.0)
                .track_color(colors.1)
                .essential(true)
                .build(&k)
                .key("busy"),
        )
    }

    let mut rt = Runtime::new((accent, track_bg), view, (200.0, 60.0), Env::new(true, 1.0));
    // Advance past t=0 so the sliding quarter-width segment sits inside the track.
    rt.frame(0.5);

    let els = rt.elements();
    let track = find_el(&els, "/busy/track");
    let fill = find_el(&els, "/busy/track/fill");

    assert_near(track.rect[2], 200.0, 0.5, "indeterminate track width");
    assert_near(track.rect[3], 6.0, 1e-3, "indeterminate track height");
    assert_near(fill.rect[3], 6.0, 1e-3, "indeterminate fill height");
    assert_near(fill.rect[2], 50.0, 0.5, "indeterminate quarter-width segment");
    assert!(fill.loop_phase.is_some(), "indeterminate fill keeps its slide loop");
    assert_eq!(track.fill, track_bg, "indeterminate track element colour");
    assert_eq!(fill.fill, accent, "indeterminate indicator element colour");

    let track_inst = find_track_instance(&rt, track.rect);
    let fill_inst = find_fill_instance(&rt, fill.rect);
    assert_rgba_near(track_inst.fill, track_bg.premul_srgb(1.0), "indeterminate track instance fill");
    assert_rgba_near(fill_inst.fill, accent.premul_srgb(1.0), "indeterminate fill instance fill");
}

#[test]
fn progress_height_override_updates_effective_capsule_clip_radius() {
    struct Case {
        kit_height: f32,
        fill_radius: f32,
        override_height: Option<f32>,
        value: Option<f32>,
    }

    fn view(c: &Case, _: &mut Cx<Case>) -> El {
        let mut k = Kit::neutral(true);
        k.metrics.progress = Some(ProgressMetrics {
            height: c.kit_height,
            border_width: 0.0,
            track_radius: 999.0,
            fill_radius: c.fill_radius,
        });
        let mut bar = Progress::new(c.value);
        if let Some(h) = c.override_height {
            bar = bar.height(h);
        }
        col().w(200.0).child(bar.build(&k).key("p"))
    }

    // 1. Baseline 4pt kit bar with 2pt fill_radius is already a pill (no rounded clip mask);
    // growing it per-bar past 2 * fill_radius activates rounded capsule clipping at height / 2.
    let mut rt_base = Runtime::new(
        Case { kit_height: 4.0, fill_radius: 2.0, override_height: None, value: Some(0.5) },
        view,
        (200.0, 40.0),
        Env::new(true, 1.0),
    );
    rt_base.frame(0.0);
    let els_base = rt_base.elements();
    let fill_base = find_el(&els_base, "/p/track/fill");
    let inst_base = find_fill_instance(&rt_base, fill_base.rect);
    assert_eq!(inst_base.fade[3], 0, "4pt baseline with 2pt fill_radius needs no rounded clip mask");

    let mut rt_grow = Runtime::new(
        Case { kit_height: 4.0, fill_radius: 2.0, override_height: Some(10.0), value: Some(0.5) },
        view,
        (200.0, 40.0),
        Env::new(true, 1.0),
    );
    rt_grow.frame(0.0);
    let els_grow = rt_grow.elements();
    let fill_grow = find_el(&els_grow, "/p/track/fill");
    let inst_grow = find_fill_instance(&rt_grow, fill_grow.rect);
    assert_ne!(inst_grow.fade[3], 0, "10pt bar with 2pt fill_radius must clip to 5pt capsule");
    assert_eq!(unpack_clip_radii(inst_grow.fade[3]), [5.0; 4]);

    // 2. Shrinking a bar to <= 2 * fill_radius drops the rounded clip mask (fill is already a pill).
    for shrunk in [4.0, 2.0] {
        let mut rt_shrink = Runtime::new(
            Case { kit_height: 12.0, fill_radius: 2.0, override_height: Some(shrunk), value: Some(0.5) },
            view,
            (200.0, 40.0),
            Env::new(true, 1.0),
        );
        rt_shrink.frame(0.0);
        let els = rt_shrink.elements();
        let fill = find_el(&els, "/p/track/fill");
        let inst = find_fill_instance(&rt_shrink, fill.rect);
        assert_eq!(
            inst.fade[3], 0,
            "shrunk={shrunk}: fill_radius 2.0 >= eff_track_radius needs no rounded clip mask"
        );
    }

    // 3. Square fills (fill_radius = 0.0) track the overridden height's half-height capsule for
    // both determinate and indeterminate bars.
    for (h, value) in [(4.0, Some(0.4)), (14.0, Some(0.4)), (14.0, None)] {
        let mut rt = Runtime::new(
            Case { kit_height: 8.0, fill_radius: 0.0, override_height: Some(h), value },
            view,
            (200.0, 40.0),
            Env::new(true, 1.0),
        );
        rt.frame(if value.is_none() { 0.5 } else { 0.0 });
        let els = rt.elements();
        let track = find_el(&els, "/p/track");
        let fill = find_el(&els, "/p/track/fill");
        assert_near(track.rect[3], h, 1e-3, "square-fill overridden track height");
        let inst = find_fill_instance(&rt, fill.rect);
        assert_eq!(
            unpack_clip_radii(inst.fade[3]),
            [h * 0.5; 4],
            "h={h}, value={value:?}: capsule clip matches height * 0.5"
        );
    }
}

#[test]
fn progress_invalid_height_overrides_clamp_to_zero_without_panicking() {
    struct Case {
        height: f32,
        value: Option<f32>,
    }

    fn view(c: &Case, _: &mut Cx<Case>) -> El {
        let mut k = Kit::neutral(true);
        // Zero fill_radius ensures eff_track_radius = 0.0 still avoids emitting a rounded clip.
        k.metrics.progress = Some(ProgressMetrics {
            height: 8.0,
            border_width: 0.0,
            track_radius: 999.0,
            fill_radius: 0.0,
        });
        col().w(200.0).child(
            Progress::new(c.value)
                .height(c.height)
                .color(Color { r: 0.3, g: 0.7, b: 0.4, a: 1.0 })
                .track_color(Color { r: 0.15, g: 0.15, b: 0.15, a: 1.0 })
                .build(&k)
                .key("clamped"),
        )
    }

    for bad in [0.0, -0.5, -12.0, f32::NAN, f32::INFINITY, f32::NEG_INFINITY] {
        for value in [Some(0.5), None] {
            let mut rt = Runtime::new(Case { height: bad, value }, view, (200.0, 40.0), Env::new(true, 1.0));
            rt.frame(if value.is_none() { 0.5 } else { 0.0 });

            let els = rt.elements();
            for e in &els {
                assert!(
                    e.rect.iter().all(|x| x.is_finite()),
                    "bad={bad:?}, value={value:?}: non-finite rect {:?} on {}",
                    e.rect,
                    e.path
                );
                assert!(
                    e.rect[2] >= 0.0 && e.rect[3] >= 0.0,
                    "bad={bad:?}, value={value:?}: negative size {:?} on {}",
                    e.rect,
                    e.path
                );
            }
            for inst in &rt.instances {
                assert!(
                    inst.rect.iter().all(|x| x.is_finite()) && inst.radii.iter().all(|x| x.is_finite()),
                    "bad={bad:?}, value={value:?}: non-finite instance geometry"
                );
            }

            let track = find_el(&els, "/clamped/track");
            let fill = find_el(&els, "/clamped/track/fill");
            assert_eq!(track.rect[3], 0.0, "bad={bad:?}, value={value:?}: track height clamps to 0");
            assert_eq!(fill.rect[3], 0.0, "bad={bad:?}, value={value:?}: fill height clamps to 0");
        }
    }
}

#[test]
fn progress_overrides_preserve_accessibility_role_label_and_value_text() {
    fn view(_: &(), _: &mut Cx<()>) -> El {
        let k = Kit::neutral(true);
        let accent = Color { r: 0.25, g: 0.8, b: 0.45, a: 1.0 };
        let track = Color { r: 0.12, g: 0.18, b: 0.14, a: 1.0 };
        col()
            .w(240.0)
            .gap(8.0)
            .child(
                Progress::new(Some(0.65))
                    .label("Quota")
                    .show_value()
                    .value_text("65 / 100")
                    .height(4.0)
                    .color(accent)
                    .track_color(track)
                    .build(&k)
                    .key("quota"),
            )
            .child(
                Progress::new(Some(0.4))
                    .label("Upload")
                    .show_value()
                    .height(12.0)
                    .color(accent)
                    .build(&k)
                    .key("upload"),
            )
            .child(
                Progress::new(None)
                    .label("Syncing")
                    .show_value()
                    .value_text("Step 2 of 4")
                    .height(6.0)
                    .color(accent)
                    .track_color(track)
                    .build(&k)
                    .key("sync"),
            )
    }

    let mut rt = Runtime::new((), view, (240.0, 200.0), Env::new(true, 1.0));
    rt.frame(0.5);

    let els = rt.elements();
    assert_eq!(find_el(&els, "/quota").role, "progressbar");
    assert_eq!(find_el(&els, "/upload").role, "progressbar");
    assert_eq!(find_el(&els, "/sync").role, "progressbar");
    assert_eq!(find_el(&els, "/quota/header/label").text.as_deref(), Some("Quota"));
    assert_eq!(find_el(&els, "/quota/header/value").text.as_deref(), Some("65 / 100"));
    assert_eq!(find_el(&els, "/upload/header/value").text.as_deref(), Some("40%"));
    assert_eq!(find_el(&els, "/sync/header/value").text.as_deref(), Some("Step 2 of 4"));

    let tree = rt.accessibility_json();

    let quota = find_a11y(&tree, "quota").expect("quota a11y node");
    assert_eq!(quota["role"], "progress-indicator");
    assert_eq!(quota["name"], "Quota");
    assert_eq!(quota["value"], "65 / 100");
    assert_eq!(quota["range"], rune::rune_json::json!([0.65, 0.0, 1.0, null]));

    let upload = find_a11y(&tree, "upload").expect("upload a11y node");
    assert_eq!(upload["role"], "progress-indicator");
    assert_eq!(upload["name"], "Upload");
    assert_eq!(upload["value"], "40%");
    assert_eq!(upload["range"], rune::rune_json::json!([0.4, 0.0, 1.0, null]));

    let sync = find_a11y(&tree, "sync").expect("sync a11y node");
    assert_eq!(sync["role"], "progress-indicator");
    assert_eq!(sync["name"], "Syncing");
    assert_eq!(sync["value"], "Step 2 of 4");
    assert!(sync["range"].is_null());
}

#[test]
fn progress_build_normalizes_non_finite_and_out_of_range_values() {
    fn view(_: &(), _: &mut Cx<()>) -> El {
        let k = Kit::neutral(true);
        col()
            .w(200.0)
            .gap(4.0)
            .child(Progress::new(Some(f32::NAN)).show_value().build(&k).key("nan"))
            .child(Progress::new(Some(f32::NEG_INFINITY)).show_value().build(&k).key("ninf"))
            .child(Progress::new(Some(f32::INFINITY)).show_value().build(&k).key("pinf"))
            .child(Progress::new(Some(-0.25)).show_value().build(&k).key("neg"))
            .child(Progress::new(Some(-0.0)).show_value().build(&k).key("nzero"))
            .child(Progress::new(Some(1.75)).show_value().build(&k).key("over"))
    }

    let mut rt = Runtime::new((), view, (200.0, 240.0), Env::new(true, 1.0));
    rt.frame(0.0);
    let els = rt.elements();
    let tree = rt.accessibility_json();

    for (key, expected_text, expected_val, expected_w) in [
        ("nan", "0%", 0.0, 0.0),
        ("ninf", "0%", 0.0, 0.0),
        ("pinf", "100%", 1.0, 200.0),
        ("neg", "0%", 0.0, 0.0),
        ("nzero", "0%", 0.0, 0.0),
        ("over", "100%", 1.0, 200.0),
    ] {
        assert_eq!(find_el(&els, &format!("/{key}/header/value")).text.as_deref(), Some(expected_text));
        let fill = find_el(&els, &format!("/{key}/track/fill"));
        assert!(fill.rect.iter().all(|x| x.is_finite()), "{key}: non-finite fill rect {:?}", fill.rect);
        assert_near(fill.rect[2], expected_w, 0.5, &format!("{key} fill width"));
        let node = find_a11y(&tree, key).unwrap_or_else(|| panic!("missing a11y node {key}"));
        assert_eq!(node["value"], expected_text);
        assert_eq!(node["range"], rune::rune_json::json!([expected_val, 0.0, 1.0, null]));
    }
}
