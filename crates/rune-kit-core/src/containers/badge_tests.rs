use rune::{Color, Cx, Direction, El, Env, Runtime, col, el, row, text};
use rune::rune_json::Value;

use super::*;
use crate::PaletteSeed;

const fn rgb(r: f32, g: f32, b: f32) -> Color {
    Color { r, g, b, a: 1.0 }
}

const WARN_BG: Color = rgb(0.32, 0.26, 0.10);
const WARN_FG: Color = rgb(0.95, 0.78, 0.25);
const WARN_BORDER: Color = rgb(0.68, 0.54, 0.18);

const DANGER_BG: Color = rgb(0.38, 0.11, 0.13);
const DANGER_FG: Color = rgb(0.96, 0.36, 0.38);
const DANGER_BORDER: Color = rgb(0.72, 0.20, 0.22);

const SUCCESS_BG: Color = rgb(0.10, 0.28, 0.16);
const SUCCESS_FG: Color = rgb(0.36, 0.88, 0.52);
const SUCCESS_BORDER: Color = rgb(0.18, 0.56, 0.30);

fn distinct_kit() -> Kit {
    let mut k = Kit::neutral(true);
    k.c.warning.bg = WARN_BG;
    k.c.warning.fg = WARN_FG;
    k.c.warning.border = WARN_BORDER;
    k.c.danger.bg = DANGER_BG;
    k.c.danger.fg = DANGER_FG;
    k.c.danger.border = DANGER_BORDER;
    k.c.success.bg = SUCCESS_BG;
    k.c.success.fg = SUCCESS_FG;
    k.c.success.border = SUCCESS_BORDER;
    k.ty.small_medium = k.ty.small_medium.tracking(0.25);
    k.ty.mono = k.ty.mono.tracking(0.5);
    k
}

fn find_a11y<'a>(node: &'a Value, key: &str) -> Option<&'a Value> {
    if node.get("key").and_then(Value::as_str) == Some(key) {
        return Some(node);
    }
    node.get("children")?.as_array()?.iter().find_map(|c| find_a11y(c, key))
}

fn view(_: &(), _: &mut Cx<()>) -> El {
    let k = distinct_kit();
    let pal = Kit::from_palette(PaletteSeed {
        bg: rgb(0.08, 0.09, 0.10),
        fg: rgb(0.95, 0.95, 0.96),
        accent: rgb(0.20, 0.50, 0.90),
    });
    col()
        .gap(6.0)
        .items_start()
        .child(Badge::new("Neutral").build(&k).key("neutral"))
        .child(Badge::new("Standard").standard().build(&k).key("neutral-std"))
        .child(Badge::new("Contrast").high_contrast().build(&k).key("neutral-hc"))
        .child(Badge::new("Accent").variant(BadgeVariant::Accent).build(&k).key("accent"))
        .child(Badge::new("Subtle").variant(BadgeVariant::Subtle).build(&k).key("subtle"))
        .child(Badge::new("Warning").variant(BadgeVariant::Warning).build(&k).key("warning"))
        .child(Badge::new("Danger").variant(BadgeVariant::Danger).build(&k).key("danger"))
        .child(Badge::new("Success").variant(BadgeVariant::Success).build(&k).key("success"))
        .child(Badge::new("Warning std").variant(BadgeVariant::Warning).standard().build(&k).key("warning-std"))
        .child(Badge::new("Palette ok").variant(BadgeVariant::Success).build(&pal).key("pal-success"))
        .child(
            Badge::new("Warn icon")
                .variant(BadgeVariant::Warning)
                .icon(k.glyph.lock)
                .build(&k)
                .key("with-icon"),
        )
        .child(
            Badge::new("Std icon")
                .variant(BadgeVariant::Danger)
                .standard()
                .icon(k.glyph.circle_x)
                .build(&k)
                .key("std-icon"),
        )
        .child(
            Badge::new("Custom lead")
                .variant(BadgeVariant::Success)
                .icon(k.glyph.lock)
                .leading(el().key("dot").size(6.0, 6.0).radius(3.0).fill(SUCCESS_FG))
                .build(&k)
                .key("with-leading"),
        )
        .child(
            Badge::new("Icon wins")
                .leading(el().key("dot").size(6.0, 6.0))
                .icon(k.glyph.check)
                .build(&k)
                .key("icon-wins"),
        )
        .child(Badge::new("E404").variant(BadgeVariant::Danger).mono().build(&k).key("mono-compact"))
        .child(Badge::new("v2.1").standard().mono().build(&k).key("mono-std"))
        .child(Badge::new("").icon(k.glyph.check).build(&k).key("icon-only"))
        .child(
            col()
                .dir(Direction::Rtl)
                .child(Badge::new("RTL").variant(BadgeVariant::Success).icon(k.glyph.check).build(&k).key("rtl-icon")),
        )
        .child(text("ref").font(k.ty.mono).key("ref-mono"))
}

#[test]
fn semantic_variants_paint_state_colors_and_defaults_hold() {
    let k = distinct_kit();
    let pal = Kit::from_palette(PaletteSeed {
        bg: rgb(0.08, 0.09, 0.10),
        fg: rgb(0.95, 0.95, 0.96),
        accent: rgb(0.20, 0.50, 0.90),
    });

    let mut rt = Runtime::new((), view, (320.0, 600.0), Env::new(true, 1.0));
    rt.frame(0.0);
    let els = rt.elements();
    let by_key = |key: &str| els.iter().find(|e| e.key.as_deref() == Some(key)).unwrap_or_else(|| panic!("missing {key}"));
    let child_of = |key: &str, child: &str| {
        let path = format!("{}/{child}", by_key(key).path);
        els.iter().find(|e| e.path == path)
    };

    // Existing defaults stay untouched.
    let neutral = by_key("neutral");
    assert_eq!(neutral.fill, k.c.layer_02);
    assert_eq!(neutral.border_color, Some(k.c.border_base));
    assert_eq!(neutral.rect[3], 16.0);
    assert_eq!(neutral.radius, 2.0);
    assert_eq!(child_of("neutral", "label").unwrap().text_color, Some(k.c.text_muted));

    let std = by_key("neutral-std");
    assert_eq!(std.fill, k.c.surface_raised_base);
    assert_eq!(std.border_color, Some(k.c.border_weak));
    assert_eq!(std.rect[3], 18.0);
    assert_eq!(std.radius, k.radius.xs);
    assert_eq!(child_of("neutral-std", "label").unwrap().text_color, Some(k.c.std_text));

    assert_eq!(by_key("neutral-hc").border_color, Some(k.c.border_strong));

    let accent = by_key("accent");
    assert_eq!(accent.fill, k.c.bg_accent);
    assert_eq!(accent.border_color, None);
    assert_eq!(child_of("accent", "label").unwrap().text_color, Some(k.c.text_contrast));

    let subtle = by_key("subtle");
    assert_eq!(subtle.fill, k.c.layer_03);
    assert_eq!(subtle.border_color, None);
    assert_eq!(child_of("subtle", "label").unwrap().text_color, Some(k.c.text_muted));

    // Semantic variants map to StateColors { bg, fg, border }.
    for (key, bg, fg, border) in [
        ("warning", WARN_BG, WARN_FG, WARN_BORDER),
        ("danger", DANGER_BG, DANGER_FG, DANGER_BORDER),
        ("success", SUCCESS_BG, SUCCESS_FG, SUCCESS_BORDER),
    ] {
        let badge = by_key(key);
        assert_eq!(badge.fill, bg, "{key}: fill");
        assert_eq!(badge.border_color, Some(border), "{key}: border");
        assert_eq!(badge.rect[3], 16.0, "{key}: compact height");
        assert_eq!(child_of(key, "label").unwrap().text_color, Some(fg), "{key}: label ink");
    }

    // Standard appearance keeps semantic StateColors with standard height.
    let warn_std = by_key("warning-std");
    assert_eq!(warn_std.fill, WARN_BG);
    assert_eq!(warn_std.border_color, Some(WARN_BORDER));
    assert_eq!(warn_std.rect[3], 18.0);
    assert_eq!(child_of("warning-std", "label").unwrap().text_color, Some(WARN_FG));

    // Kit::from_palette semantic tokens flow through unchanged.
    let pal_ok = by_key("pal-success");
    assert_eq!(pal_ok.fill, pal.c.success.bg);
    assert_eq!(pal_ok.border_color, Some(pal.c.success.border));
    assert_eq!(child_of("pal-success", "label").unwrap().text_color, Some(pal.c.success.fg));
}

#[test]
fn leading_icon_custom_slot_mono_and_a11y() {
    let k = distinct_kit();
    let mut rt = Runtime::new((), view, (320.0, 600.0), Env::new(true, 1.0));
    rt.frame(0.0);
    let els = rt.elements();
    let by_key = |key: &str| els.iter().find(|e| e.key.as_deref() == Some(key)).unwrap_or_else(|| panic!("missing {key}"));
    let child_of = |key: &str, child: &str| {
        let path = format!("{}/{child}", by_key(key).path);
        els.iter().find(|e| e.path == path)
    };

    // Compact icon: 12x12, tinted with variant fg, placed before the label with 4 pt gap.
    let ic = child_of("with-icon", "icon").expect("compact icon");
    let lab = child_of("with-icon", "label").expect("compact label");
    assert_eq!(ic.rect[2], 12.0);
    assert_eq!(ic.rect[3], 12.0);
    assert_eq!(ic.text_color, Some(WARN_FG));
    assert!(ic.rect[0] + ic.rect[2] < lab.rect[0], "icon precedes label in LTR");
    assert!(((lab.rect[0] - (ic.rect[0] + ic.rect[2])) - 4.0).abs() < 0.5, "4 pt gap between icon and label");

    // Standard icon: 14x14, tinted with variant fg.
    let std_ic = child_of("std-icon", "icon").expect("standard icon");
    assert_eq!(std_ic.rect[2], 14.0);
    assert_eq!(std_ic.rect[3], 14.0);
    assert_eq!(std_ic.text_color, Some(DANGER_FG));

    // .leading(El) replaces .icon() and preserves the caller's element and key.
    assert!(child_of("with-leading", "icon").is_none(), "leading replaces prior icon");
    let dot = child_of("with-leading", "dot").expect("leading dot");
    let lead_lab = child_of("with-leading", "label").expect("leading label");
    assert_eq!(dot.rect[2], 6.0);
    assert_eq!(dot.rect[3], 6.0);
    assert!(dot.rect[0] + dot.rect[2] < lead_lab.rect[0], "leading element precedes label");

    // .icon() replaces .leading(El).
    assert!(child_of("icon-wins", "dot").is_none(), "icon replaces prior leading");
    assert!(child_of("icon-wins", "icon").is_some(), "icon present after leading");

    // Empty label with icon omits the empty text child so there is no trailing gap (4 + 12 + 4 = 20).
    let icon_only = by_key("icon-only");
    assert!(child_of("icon-only", "icon").is_some());
    assert!(child_of("icon-only", "label").is_none());
    assert!((icon_only.rect[2] - 20.0).abs() < 0.5, "width hugs icon + horizontal padding without trailing gap: {:?}", icon_only.rect);

    // RTL places the leading icon to the right of the label.
    let rtl_ic = child_of("rtl-icon", "icon").expect("rtl icon");
    let rtl_lab = child_of("rtl-icon", "label").expect("rtl label");
    assert!(rtl_ic.rect[0] > rtl_lab.rect[0] + rtl_lab.rect[2], "icon sits at inline-start (right) in RTL");

    // .mono() uses k.ty.mono's family and tracking while preserving compact/standard size, weight and line height.
    let ref_mono = by_key("ref-mono").text_style.as_ref().expect("ref mono style");
    let neutral_style = child_of("neutral", "label").unwrap().text_style.as_ref().expect("neutral style");
    let mono_compact = child_of("mono-compact", "label").unwrap().text_style.as_ref().expect("mono compact style");
    assert_eq!(mono_compact.family, ref_mono.family);
    assert_eq!(mono_compact.size, k.ty.small_medium.size);
    assert_eq!(mono_compact.weight, k.ty.small_medium.weight);
    assert_eq!(mono_compact.line_height, 11.0);
    assert_eq!(mono_compact.tracking, k.ty.mono.tracking);
    assert_eq!(neutral_style.tracking, k.ty.small_medium.tracking);

    let mono_std = child_of("mono-std", "label").unwrap().text_style.as_ref().expect("mono std style");
    assert_eq!(mono_std.family, ref_mono.family);
    assert_eq!(mono_std.size, k.ty.text_small_medium.size);
    assert_eq!(mono_std.weight, k.ty.text_small_medium.weight);
    assert_eq!(mono_std.line_height, k.ty.text_small_medium.line_px());
    assert_eq!(mono_std.tracking, k.ty.mono.tracking);

    // Accessibility: default badges are static (not live `status` regions), keep decorative vector
    // icons hidden, expose inner label text once, and leave custom leading/trailing slots visible.
    let tree = rt.accessibility_json();
    for (key, expected_name) in [
        ("warning", "Warning"),
        ("with-icon", "Warn icon"),
        ("with-leading", "Custom lead"),
        ("mono-compact", "E404"),
    ] {
        let node = find_a11y(&tree, key).unwrap_or_else(|| panic!("missing a11y node {key}"));
        assert_ne!(
            node["role"], "status",
            "{key} must not default to live status: {node}"
        );
        assert!(
            node.get("name").is_none(),
            "{key} must not echo outer name: {node}"
        );
        assert!(
            find_a11y(node, "icon").is_none(),
            "{key} vector icon stays hidden: {node}"
        );
        assert_eq!(
            find_a11y(node, "label").expect("label child")["name"],
            expected_name
        );
    }
    let with_lead = find_a11y(&tree, "with-leading").expect("with-leading node");
    assert!(
        find_a11y(with_lead, "dot").is_some(),
        "custom leading slot is exposed by default"
    );
}

#[test]
fn pre_layout_measurement_matches_rendered_layout_including_text_scale() {
    for scale in [0.75f32, 1.0, 1.5, 2.0] {
        let k = Kit::neutral(true).with_text_scale(scale);
        let specs: Vec<(&str, [f32; 2])> = vec![
            ("empty", Badge::new("").size(&k)),
            ("compact", Badge::new("Neutral").size(&k)),
            ("standard", Badge::new("Standard tag").standard().size(&k)),
            ("accent", Badge::new("Accent").variant(BadgeVariant::Accent).size(&k)),
            ("mono", Badge::new("v2.1.0-rc1").mono().size(&k)),
            ("mono-std", Badge::new("E404").standard().mono().size(&k)),
            ("icon", Badge::new("Warn icon").icon(k.glyph.lock).size(&k)),
            ("std-icon", Badge::new("Std icon").standard().icon(k.glyph.circle_x).size(&k)),
            ("icon-only", Badge::new("").icon(k.glyph.check).size(&k)),
            ("wide", Badge::new("日本語").size(&k)),
            // Custom leading element reports 0.0 for its own width while keeping the 4 pt gap.
            (
                "custom-lead",
                {
                    let b = Badge::new("Dot").leading(el().size(6.0, 6.0));
                    let sz = b.size(&k);
                    assert_eq!(b.measure_width(&k), sz[0]);
                    [sz[0] + 6.0, sz[1]]
                },
            ),
        ];

        assert_eq!(Badge::new("Neutral").measure_width(&k), specs[1].1[0]);

        let mut rt = Runtime::new(
            scale,
            |&sc, _: &mut Cx<f32>| {
                let k = Kit::neutral(true).with_text_scale(sc);
                col()
                    .items_start()
                    .gap(4.0)
                    .child(Badge::new("").build(&k).key("empty"))
                    .child(Badge::new("Neutral").build(&k).key("compact"))
                    .child(Badge::new("Standard tag").standard().build(&k).key("standard"))
                    .child(Badge::new("Accent").variant(BadgeVariant::Accent).build(&k).key("accent"))
                    .child(Badge::new("v2.1.0-rc1").mono().build(&k).key("mono"))
                    .child(Badge::new("E404").standard().mono().build(&k).key("mono-std"))
                    .child(Badge::new("Warn icon").icon(k.glyph.lock).build(&k).key("icon"))
                    .child(Badge::new("Std icon").standard().icon(k.glyph.circle_x).build(&k).key("std-icon"))
                    .child(Badge::new("").icon(k.glyph.check).build(&k).key("icon-only"))
                    .child(Badge::new("日本語").build(&k).key("wide"))
                    .child(Badge::new("Dot").leading(el().size(6.0, 6.0)).build(&k).key("custom-lead"))
            },
            (1200.0, 600.0),
            Env::new(true, 1.0),
        );
        rt.frame(0.0);
        let els = rt.elements();
        for (name, exp) in specs {
            let el = els
                .iter()
                .find(|e| e.key.as_deref() == Some(name))
                .unwrap_or_else(|| panic!("missing {name} at scale {scale}"));
            assert!(
                (el.rect[2] - exp[0]).abs() <= 1.0,
                "scale={scale} {name}: width expected {}, rendered {}",
                exp[0],
                el.rect[2],
            );
            assert!(
                (el.rect[3] - exp[1]).abs() <= 0.5,
                "scale={scale} {name}: height expected {}, rendered {}",
                exp[1],
                el.rect[3],
            );
        }
    }

    let base = Badge::new("Status ok").icon(Kit::neutral(true).glyph.check).measure_width(&Kit::neutral(true));
    let big = Badge::new("Status ok")
        .icon(Kit::neutral(true).glyph.check)
        .measure_width(&Kit::neutral(true).with_text_scale(2.0));
    assert!(big > base * 1.4, "expected 2x text scale to widen badge: base={base} big={big}");
}

#[test]
fn badge_role_non_live_a11y_label_and_children_guard_against_echo() {
    fn a11y_view(_: &(), _: &mut Cx<()>) -> El {
        let k = Kit::neutral(true);
        col()
            .gap(4.0)
            .items_start()
            .child(Badge::new("Static tag").non_live().build(&k).key("non-live"))
            .child(Badge::new("Blank role").role(Some("   ")).build(&k).key("blank-role"))
            .child(Badge::new("Note tag").role(Some("note")).build(&k).key("custom-role"))
            .child(
                Badge::new("v2.1")
                    .non_live()
                    .a11y_label("Version 2.1")
                    .build(&k)
                    .key("non-live-labeled"),
            )
            .child(
                Badge::new("Rust")
                    .role(Some("status"))
                    .a11y_children(true)
                    .icon(k.glyph.check)
                    .trailing(el().key("dismiss").role("button").label("Remove Rust").size(12.0, 12.0))
                    .build(&k)
                    .key("exposed-status"),
            )
            .child(
                Badge::new("Tag")
                    .non_live()
                    .a11y_children(true)
                    .trailing(el().key("remove-tag").role("button").label("Remove Tag").size(12.0, 12.0))
                    .build(&k)
                    .key("exposed-non-live"),
            )
            .child(
                Badge::new("Chip")
                    .non_live()
                    .a11y_children(true)
                    .a11y_label("Selected chip")
                    .leading(el().key("swatch").role("img").label("Blue").size(8.0, 8.0))
                    .trailing(el().key("clear").role("button").label("Clear").size(12.0, 12.0))
                    .build(&k)
                    .key("exposed-labeled"),
            )
    }

    let mut rt = Runtime::new((), a11y_view, (320.0, 400.0), Env::new(true, 1.0));
    rt.frame(0.0);
    let els = rt.elements();
    let by_key = |key: &str| els.iter().find(|e| e.key.as_deref() == Some(key)).unwrap_or_else(|| panic!("missing {key}"));

    // Non-live and blank role remove role="status" and outer label so inner text is read once.
    for key in ["non-live", "blank-role"] {
        let info = by_key(key);
        assert_ne!(info.role, "status", "{key} must drop status role");
        assert_eq!(info.label, None, "{key} must not echo outer label");
    }
    let tree = rt.accessibility_json();
    let nl_node = find_a11y(&tree, "non-live").expect("non-live node");
    assert_ne!(nl_node["role"], "status");
    assert!(nl_node.get("name").is_none(), "non-live outer group has no duplicate name: {nl_node}");
    let nl_label = find_a11y(nl_node, "label").expect("non-live inner label exposed in a11y");
    assert_eq!(nl_label["name"], "Static tag");

    // Custom role keeps single announcement with inner text hidden.
    let note = find_a11y(&tree, "custom-role").expect("custom role node");
    assert_eq!(note["role"], "note");
    assert_eq!(note["name"], "Note tag");
    assert!(note["children"].is_null());

    // Non-live + explicit a11y_label sets outer label and hides inner text (no echo).
    let nll = by_key("non-live-labeled");
    assert_ne!(nll.role, "status");
    assert_eq!(nll.label.as_deref(), Some("Version 2.1"));
    let nll_node = find_a11y(&tree, "non-live-labeled").expect("non-live-labeled a11y");
    assert_eq!(nll_node["name"], "Version 2.1");
    assert!(nll_node["children"].is_null(), "inner label hidden when a11y_label is set: {nll_node}");

    // role="status" + a11y_children(true): outer status keeps exact label "Rust" without smashing
    // trailing button names into it, inner label stays hidden (no echo), icon hidden, button exposed.
    let exp_node = find_a11y(&tree, "exposed-status").expect("exposed-status a11y");
    assert_eq!(exp_node["role"], "status");
    assert_eq!(exp_node["name"], "Rust", "status name must not absorb trailing button label: {exp_node}");
    assert!(find_a11y(exp_node, "icon").is_none(), "decorative vector icon stays hidden");
    assert!(find_a11y(exp_node, "label").is_none(), "inner text hidden to prevent status echo: {exp_node}");
    let dismiss = find_a11y(exp_node, "dismiss").expect("trailing button");
    assert_eq!((dismiss["role"].as_str(), dismiss["name"].as_str()), (Some("button"), Some("Remove Rust")));

    // non_live() + a11y_children(true): outer group has no name; inner label and button both expose cleanly.
    let nl_exp = find_a11y(&tree, "exposed-non-live").expect("exposed-non-live a11y");
    assert_ne!(nl_exp["role"], "status");
    assert!(nl_exp.get("name").is_none(), "group has no duplicate name: {nl_exp}");
    assert_eq!(find_a11y(nl_exp, "label").expect("label child")["name"], "Tag");
    assert_eq!(find_a11y(nl_exp, "remove-tag").expect("trailing button")["name"], "Remove Tag");

    // a11y_children(true) + a11y_label exposes leading/trailing slots while hiding raw text to avoid echo.
    let exp_lab = find_a11y(&tree, "exposed-labeled").expect("exposed-labeled a11y");
    assert_eq!(exp_lab["name"], "Selected chip");
    assert!(find_a11y(exp_lab, "label").is_none(), "inner text hidden when a11y_label overrides it");
    assert!(find_a11y(exp_lab, "swatch").is_some(), "leading element exposed");
    assert!(find_a11y(exp_lab, "clear").is_some(), "trailing element exposed");
}

#[test]
fn badge_custom_font_truncate_wrap_anywhere_and_dir() {
    const LONG: &str = "very_long_unbroken_identifier_path_segment_for_wrapping_and_truncation";
    fn font_view(big_font: &TextStyle, _: &mut Cx<TextStyle>) -> El {
        let k = Kit::neutral(true);
        col()
            .w(120.0)
            .gap(6.0)
            .items_start()
            .child(Badge::new("Metric 99").font(*big_font).build(&k).key("custom-font"))
            .child(col().w(96.0).child(Badge::new(LONG).truncate().build(&k).key("trunc")))
            .child(col().w(96.0).child(Badge::new(LONG).wrap_anywhere().build(&k).key("wrap")))
            .child(Badge::new("RTL").icon(k.glyph.check).dir(Direction::Rtl).build(&k).key("dir-rtl"))
    }

    let k = Kit::neutral(true);
    let big_font = TextStyle { size: 16.0, line_height: 20.0, ..k.ty.mono };
    let default_w = Badge::new("Metric 99").measure_width(&k);
    let custom_sz = Badge::new("Metric 99").font(big_font).size(&k);
    assert!(custom_sz[0] > default_w + 10.0, "custom font widens pre-layout measurement: {default_w} vs {}", custom_sz[0]);
    assert_eq!(Badge::new("Metric 99").font(big_font).measure_width(&k), custom_sz[0]);

    let mut rt = Runtime::new(big_font, font_view, (240.0, 400.0), Env::new(true, 1.0));
    rt.frame(0.0);
    let els = rt.elements();
    let by_key = |key: &str| els.iter().find(|e| e.key.as_deref() == Some(key)).unwrap_or_else(|| panic!("missing {key}"));
    let child_of = |key: &str, child: &str| {
        let path = format!("{}/{child}", by_key(key).path);
        els.iter().find(|e| e.path == path).unwrap_or_else(|| panic!("missing {path}"))
    };

    // Custom font flows to rendered text style and matches pre-layout width.
    let cf = by_key("custom-font");
    assert!((cf.rect[2] - custom_sz[0]).abs() <= 1.0, "rendered={} measured={}", cf.rect[2], custom_sz[0]);
    let cf_style = child_of("custom-font", "label").text_style.as_ref().expect("text_style");
    assert_eq!(cf_style.size, 16.0);
    assert_eq!(cf_style.line_height, 20.0);

    // Truncate stays single-line within 96 pt width and marks label truncated.
    let trunc = by_key("trunc");
    let trunc_lab = child_of("trunc", "label");
    assert!(trunc.rect[2] <= 96.5, "trunc width={:?}", trunc.rect);
    assert_eq!(trunc.rect[3], 16.0);
    assert!(trunc_lab.truncate && trunc_lab.text_cut, "label should truncate: {trunc_lab:?}");

    // WrapAnywhere grows vertically past compact 16 pt height while staying within 96 pt width.
    let wrap = by_key("wrap");
    let wrap_lab = child_of("wrap", "label");
    assert!(wrap.rect[2] <= 96.5, "wrap width={:?}", wrap.rect);
    assert!(wrap.rect[3] > 24.0, "wrap should grow vertically: {:?}", wrap.rect);
    assert!(wrap_lab.wrap);

    // Explicit dir(Direction::Rtl) places leading icon to the right of the label in an LTR parent.
    let rtl_ic = child_of("dir-rtl", "icon");
    let rtl_lab = child_of("dir-rtl", "label");
    assert!(rtl_ic.rect[0] > rtl_lab.rect[0] + rtl_lab.rect[2]);
}

#[test]
fn badge_default_exposes_trailing_button_and_divider_vertical_sets_orientation() {
    fn v(_: &(), _: &mut Cx<()>) -> El {
        let k = Kit::neutral(true);
        col()
            .size(300.0, 200.0)
            .child(
                Badge::new("Rust")
                    .icon(k.glyph.check)
                    .trailing(
                        el().key("dismiss")
                            .role("button")
                            .label("Remove Rust")
                            .size(12.0, 12.0),
                    )
                    .build(&k)
                    .key("chip"),
            )
            .child(
                Badge::new("Muted")
                    .a11y_children(false)
                    .trailing(el().key("hidden-slot").size(6.0, 6.0))
                    .build(&k)
                    .key("muted-chip"),
            )
            .child(
                Badge::new("Live")
                    .role(Some("status"))
                    .build(&k)
                    .key("live-badge"),
            )
            .child(Divider::horizontal().build(&k).key("div-h"))
            .child(
                row()
                    .h(24.0)
                    .child(Divider::vertical().build(&k).key("div-v")),
            )
    }
    let mut rt = Runtime::new((), v, (300.0, 200.0), Env::new(true, 1.0));
    rt.frame(0.0);
    let tree = rt.accessibility_json();

    let chip = find_a11y(&tree, "chip").expect("chip");
    assert_ne!(chip["role"], "status");
    assert!(find_a11y(chip, "icon").is_none());
    assert_eq!(find_a11y(chip, "label").expect("label")["name"], "Rust");
    let dismiss = find_a11y(chip, "dismiss").expect("trailing dismiss exposed by default");
    assert_eq!(
        (dismiss["role"].as_str(), dismiss["name"].as_str()),
        (Some("button"), Some("Remove Rust"))
    );

    let muted = find_a11y(&tree, "muted-chip").expect("muted-chip");
    assert!(
        find_a11y(muted, "hidden-slot").is_none(),
        "a11y_children(false) still hides slot"
    );

    let live = find_a11y(&tree, "live-badge").expect("live-badge");
    assert_eq!(
        (live["role"].as_str(), live["name"].as_str()),
        (Some("status"), Some("Live"))
    );
    assert!(
        live["states"]
            .as_array()
            .is_some_and(|s| s.iter().any(|x| x.as_str() == Some("live-polite")))
    );
    assert!(live["children"].is_null());

    let div_h = find_a11y(&tree, "div-h").expect("div-h");
    assert!(
        div_h.get("orientation").is_none(),
        "horizontal divider keeps default orientation"
    );
    let div_v = find_a11y(&tree, "div-v").expect("div-v");
    assert_eq!(div_v["orientation"].as_str(), Some("vertical"));
}
