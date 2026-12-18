use rune::color::hex;
use rune::{Cx, El, Env, Runtime, col};

use super::*;
use crate::diff::{DiffMode, DiffState, FileDiff, FoldRow, LineRange, LineRef, Side};

fn has_color<S: 'static>(rt: &Runtime<S>, c: Color) -> bool {
    rt.instances.iter().any(|inst| {
        (inst.fill[0] - c.r).abs() < 1e-3
            && (inst.fill[1] - c.g).abs() < 1e-3
            && (inst.fill[2] - c.b).abs() < 1e-3
            && (inst.fill[3] - c.a).abs() < 1e-3
    })
}

fn settle<S: 'static>(rt: &mut Runtime<S>) {
    for _ in 0..40 {
        rt.frame(1.0 / 60.0);
    }
}

fn hash_of<T: Hash>(value: &T) -> u64 {
    let mut h = std::hash::DefaultHasher::new();
    value.hash(&mut h);
    h.finish()
}

#[test]
fn diff_look_defaults_keep_distinct_icon_and_fg_and_overrides_bump_version() {
    for dark in [false, true] {
        let mut k = Kit::neutral(dark);
        let ok_icon = hex("#16a34a").unwrap();
        let ok_fg = hex("#4ade80").unwrap();
        let bad_icon = hex("#dc2626").unwrap();
        let bad_fg = hex("#f87171").unwrap();
        k.c.success.icon = ok_icon;
        k.c.success.fg = ok_fg;
        k.c.danger.icon = bad_icon;
        k.c.danger.fg = bad_fg;

        let base = Look::new(&k, LookSpec::default());
        assert_eq!(base.add.bar, ok_icon);
        assert_eq!(base.add.count, ok_fg);
        assert_eq!(base.add.line, tint(k.c.bg_base, ok_icon, if dark { 0.13 } else { 0.1 }));
        assert_eq!(base.add.gutter, tint(k.c.bg_base, ok_icon, if dark { 0.2 } else { 0.17 }));
        assert_eq!(base.add.word, tint(k.c.bg_base, ok_icon, if dark { 0.32 } else { 0.27 }));
        assert_eq!(base.add.number, tint(k.c.text_muted, ok_icon, 0.7));
        assert_eq!(base.del.bar, bad_icon);
        assert_eq!(base.del.count, bad_fg);
        assert_eq!(base.del.line, tint(k.c.bg_base, bad_icon, if dark { 0.13 } else { 0.1 }));

        // Setting roles.added to ok_icon keeps bar identical while shifting count from ok_fg to ok_icon;
        // version must still change so memoised rows/headers refresh.
        let mut same_bar = k.clone();
        same_bar.roles.added = Some(ok_icon);
        let same_bar_look = Look::new(&same_bar, LookSpec::default());
        assert_eq!(same_bar_look.add.bar, ok_icon);
        assert_eq!(same_bar_look.add.count, ok_icon);
        assert_ne!(same_bar_look.version, base.version);

        // Distinct custom added/removed colours recolour every tint, count, syntax slot, and version.
        let custom_add = hex("#06b6d4").unwrap();
        let custom_del = hex("#d946ef").unwrap();
        let mut custom = k.clone();
        custom.roles.added = Some(custom_add);
        custom.roles.removed = Some(custom_del);
        let custom_look = Look::new(&custom, LookSpec::default());
        assert_eq!(custom_look.add.bar, custom_add);
        assert_eq!(custom_look.add.count, custom_add);
        assert_eq!(custom_look.add.line, tint(k.c.bg_base, custom_add, if dark { 0.13 } else { 0.1 }));
        assert_eq!(custom_look.add.gutter, tint(k.c.bg_base, custom_add, if dark { 0.2 } else { 0.17 }));
        assert_eq!(custom_look.add.word, tint(k.c.bg_base, custom_add, if dark { 0.32 } else { 0.27 }));
        assert_eq!(custom_look.add.number, tint(k.c.text_muted, custom_add, 0.7));
        assert_eq!(custom_look.del.bar, custom_del);
        assert_eq!(custom_look.del.count, custom_del);
        assert_eq!(custom_look.del.line, tint(k.c.bg_base, custom_del, if dark { 0.13 } else { 0.1 }));
        // SyntaxTheme::from_kit holds every token to the kit's WCAG contrast floor across
        // text_surfaces() (#4589), darkening bright overrides on light surfaces while leaving
        // already-legible overrides verbatim.
        let surfaces = custom.text_surfaces();
        let floor = custom.text_floor();
        assert_eq!(
            custom_look.syntax.color(crate::syntax::Syntax::Inserted),
            crate::legible_on_all(custom_add, &surfaces, floor),
        );
        assert_eq!(
            custom_look.syntax.color(crate::syntax::Syntax::Deleted),
            crate::legible_on_all(custom_del, &surfaces, floor),
        );
        assert_ne!(
            custom_look.syntax.color(crate::syntax::Syntax::Inserted),
            base.syntax.color(crate::syntax::Syntax::Inserted),
        );
        assert_ne!(
            custom_look.syntax.color(crate::syntax::Syntax::Deleted),
            base.syntax.color(crate::syntax::Syntax::Deleted),
        );
        assert_ne!(custom_look.version, base.version);
    }
}

#[test]
fn diff_look_from_kit_matches_default_look_and_neutral_parity() {
    for dark in [false, true] {
        let mut k = Kit::neutral(dark);
        assert_eq!(DiffLook::neutral(dark), DiffLook::from_kit(&k));

        k.roles.added = Some(hex("#14b8a6").unwrap());
        k.roles.removed = Some(hex("#f43f5e").unwrap());

        let implicit = Look::new(&k, LookSpec::default());
        let explicit = Look::new(&k, LookSpec { look: Some(DiffLook::from_kit(&k)), ..LookSpec::default() });

        assert_eq!(explicit.bg, implicit.bg);
        assert_eq!(explicit.text, implicit.text);
        assert_eq!(explicit.muted, implicit.muted);
        assert_eq!(explicit.faint, implicit.faint);
        assert_eq!(explicit.border, implicit.border);
        assert_eq!(explicit.header_bg, implicit.header_bg);
        assert_eq!(explicit.hover, implicit.hover);
        assert_eq!(explicit.add, implicit.add);
        assert_eq!(explicit.del, implicit.del);
        assert_eq!(explicit.gap_bg, implicit.gap_bg);
        assert_eq!(explicit.separator, implicit.separator);
        assert_eq!(explicit.empty_bg, implicit.empty_bg);
        assert_eq!(explicit.selected, implicit.selected);
        assert_eq!(explicit.selected_gutter, implicit.selected_gutter);
        assert_eq!(explicit.selection, implicit.selection);
        assert_eq!(explicit.accent, implicit.accent);
        assert_eq!(explicit.on_accent, implicit.on_accent);
        assert_eq!(explicit.version, implicit.version);
    }
}

#[test]
fn every_diff_look_slot_updates_hash_and_row_memo_version() {
    let k = Kit::neutral(true);
    let base = DiffLook::from_kit(&k);
    let base_hash = hash_of(&base);
    let base_version = Look::new(&k, LookSpec::default()).version;
    let probe = Color { r: 0.77, g: 0.19, b: 0.53, a: 0.91 };

    let cases: [(&str, DiffLook); 27] = [
        ("bg", base.bg(probe)),
        ("text", base.text(probe)),
        ("muted", base.muted(probe)),
        ("faint", base.faint(probe)),
        ("border", base.border(probe)),
        ("header", base.header(probe)),
        ("hover", base.hover(probe)),
        ("added.line", base.added(probe, base.add.gutter, base.add.word)),
        ("added.gutter", base.added(base.add.line, probe, base.add.word)),
        ("added.word", base.added(base.add.line, base.add.gutter, probe)),
        ("added_bar", base.added_bar(probe)),
        ("added_number", base.added_number(probe)),
        ("added_count", base.added_count(probe)),
        ("removed.line", base.removed(probe, base.del.gutter, base.del.word)),
        ("removed.gutter", base.removed(base.del.line, probe, base.del.word)),
        ("removed.word", base.removed(base.del.line, base.del.gutter, probe)),
        ("removed_bar", base.removed_bar(probe)),
        ("removed_number", base.removed_number(probe)),
        ("removed_count", base.removed_count(probe)),
        ("gap", base.gap(probe)),
        ("separator", base.separator(probe)),
        ("empty", base.empty(probe)),
        ("selected.line", base.selected(probe, base.selected_gutter)),
        ("selected.gutter", base.selected(base.selected, probe)),
        ("selection", base.selection(probe)),
        ("accent.bg", base.accent(probe, base.on_accent)),
        ("accent.icon", base.accent(base.accent, probe)),
    ];

    for (name, modified) in cases {
        assert_ne!(modified, base, "{name} override must differ from base");
        assert_ne!(hash_of(&modified), base_hash, "{name} override must change DiffLook hash");
        let look = Look::new(&k, LookSpec { look: Some(modified), ..LookSpec::default() });
        assert_ne!(look.version, base_version, "{name} override must bump Look::version");
    }

    // Signed zero matches Color::PartialEq and Color::Hash.
    let pos_zero = base.bg(Color { r: 0.0, g: 0.0, b: 0.0, a: 1.0 });
    let neg_zero = base.bg(Color { r: -0.0, g: -0.0, b: -0.0, a: 1.0 });
    assert_eq!(pos_zero, neg_zero);
    assert_eq!(hash_of(&pos_zero), hash_of(&neg_zero));
}

#[test]
fn rendered_diff_view_paints_custom_added_and_removed_role_bars() {
    struct App {
        diff: DiffState,
        added: Option<Color>,
        removed: Option<Color>,
    }

    fn view(s: &App, _: &mut Cx<App>) -> El {
        let mut k = Kit::neutral(true);
        k.roles.added = s.added;
        k.roles.removed = s.removed;
        col().w_full().h_full().child(DiffView::new(|a: &App| &a.diff, |a: &mut App| &mut a.diff).build(s, &k))
    }

    let custom_add = hex("#06b6d4").unwrap();
    let custom_del = hex("#d946ef").unwrap();
    let files = vec![FileDiff::from_texts("src/lib.rs", "let old = 1;\n", "let new = 2;\n")];
    let mut rt = Runtime::new(
        App { diff: DiffState::new(files), added: None, removed: None },
        view,
        (600.0, 240.0),
        Env::new(true, 1.0),
    );
    rt.set_srgb_blend(false);
    rt.frame(0.0);
    settle(&mut rt);
    assert!(!has_color(&rt, custom_add));
    assert!(!has_color(&rt, custom_del));

    rt.state.added = Some(custom_add);
    rt.state.removed = Some(custom_del);
    rt.invalidate();
    settle(&mut rt);
    assert!(has_color(&rt, custom_add), "added bar must adopt roles.added (instances={})", rt.instances.len());
    assert!(has_color(&rt, custom_del), "removed bar must adopt roles.removed (instances={})", rt.instances.len());
}

#[test]
fn rendered_diff_view_applies_custom_diff_look_and_invalidates_row_memos() {
    struct App {
        diff: DiffState,
        look: Option<DiffLook>,
        fold_row: FoldRow,
    }

    fn view(s: &App, _: &mut Cx<App>) -> El {
        let k = Kit::neutral(true);
        let mut dv = DiffView::new(|a: &App| &a.diff, |a: &mut App| &mut a.diff).fold_row(s.fold_row);
        if let Some(look) = s.look {
            dv = dv.look(look);
        }
        col().w_full().h_full().child(dv.build(s, &k))
    }

    // Plain-text extension avoids syntax colouring overriding default code text colour.
    let mut old_lines: Vec<String> = (1..=14).map(|i| format!("ctx line {i}")).collect();
    let mut new_lines = old_lines.clone();
    old_lines[1] = "before alpha value".into();
    new_lines[1] = "before omega value".into();
    new_lines.insert(2, "extra added line".into());
    old_lines[12] = "tail old".into();
    new_lines[13] = "tail new".into();
    let old = format!("{}\n", old_lines.join("\n"));
    let new = format!("{}\n", new_lines.join("\n"));

    let mut diff = DiffState::new(vec![FileDiff::from_texts("notes.txt", &old, &new)]);
    // Select context line 1 so selected row + gutter colours paint alongside added/removed rows.
    diff.set_selection(Some(LineRange::line(0, LineRef::new(Side::New, 1))));

    let bg = hex("#10141c").unwrap();
    let text = hex("#f1e4c3").unwrap();
    let faint = hex("#7f8ea3").unwrap();
    let border = hex("#5a3e7a").unwrap();
    let header_bg = hex("#261c33").unwrap();
    let add_line = hex("#0f3a2b").unwrap();
    let add_gutter = hex("#15523d").unwrap();
    let add_word = hex("#1f7a5a").unwrap();
    let add_bar = hex("#22c55e").unwrap();
    let add_num = hex("#86efac").unwrap();
    let add_count = hex("#4ade80").unwrap();
    let del_line = hex("#3f1224").unwrap();
    let del_gutter = hex("#5c1a34").unwrap();
    let del_word = hex("#8a264d").unwrap();
    let del_bar = hex("#ef4444").unwrap();
    let del_num = hex("#fca5a5").unwrap();
    let del_count = hex("#f87171").unwrap();
    let sel_line = hex("#1a2f59").unwrap();
    let sel_gutter = hex("#244482").unwrap();
    let gap_bg = hex("#2f2a14").unwrap();
    let sep_bg = hex("#1c2e33").unwrap();
    let empty_bg = hex("#29211d").unwrap();

    let custom_look = DiffLook::neutral(true)
        .bg(bg)
        .text(text)
        .faint(faint)
        .border(border)
        .header(header_bg)
        .added(add_line, add_gutter, add_word)
        .added_bar(add_bar)
        .added_number(add_num)
        .added_count(add_count)
        .removed(del_line, del_gutter, del_word)
        .removed_bar(del_bar)
        .removed_number(del_num)
        .removed_count(del_count)
        .selected(sel_line, sel_gutter)
        .gap(gap_bg)
        .separator(sep_bg)
        .empty(empty_bg);

    let mut rt = Runtime::new(
        App { diff, look: None, fold_row: FoldRow::Summary },
        view,
        (720.0, 480.0),
        Env::new(true, 1.0),
    );
    rt.set_srgb_blend(false);
    rt.frame(0.0);
    settle(&mut rt);

    // Explicit DiffLook::from_kit(&Kit::neutral(true)) matches default instances identically.
    let default_fills: Vec<[f32; 4]> = rt.instances.iter().map(|i| i.fill).collect();
    rt.state.look = Some(DiffLook::from_kit(&Kit::neutral(true)));
    rt.invalidate();
    settle(&mut rt);
    let from_kit_fills: Vec<[f32; 4]> = rt.instances.iter().map(|i| i.fill).collect();
    assert_eq!(from_kit_fills, default_fills, "DiffLook::from_kit must paint identically to default DiffView");

    for (name, c) in [
        ("header_bg", header_bg),
        ("add_line", add_line),
        ("add_gutter", add_gutter),
        ("add_word", add_word),
        ("del_line", del_line),
        ("del_gutter", del_gutter),
        ("del_word", del_word),
        ("sel_line", sel_line),
        ("sel_gutter", sel_gutter),
        ("gap_bg", gap_bg),
    ] {
        assert!(!has_color(&rt, c), "default look should not contain custom {name}");
    }

    // Apply custom DiffLook without mutating DiffState: memoised rows must repaint every slot.
    rt.state.look = Some(custom_look);
    rt.invalidate();
    settle(&mut rt);

    for (name, c) in [
        ("bg", bg),
        ("text", text),
        ("faint", faint),
        ("border", border),
        ("header_bg", header_bg),
        ("add_line", add_line),
        ("add_gutter", add_gutter),
        ("add_word", add_word),
        ("add_bar", add_bar),
        ("add_num", add_num),
        ("add_count", add_count),
        ("del_line", del_line),
        ("del_gutter", del_gutter),
        ("del_word", del_word),
        ("del_bar", del_bar),
        ("del_num", del_num),
        ("del_count", del_count),
        ("sel_line", sel_line),
        ("sel_gutter", sel_gutter),
        ("gap_bg", gap_bg),
    ] {
        assert!(has_color(&rt, c), "custom {name} must flow into rendered quads/text spans");
    }

    // Verify separator fill in FoldRow::LineInfo and empty placeholder half fill in Split mode.
    rt.state.fold_row = FoldRow::LineInfo;
    rt.state.diff.set_mode(DiffMode::Split);
    rt.invalidate();
    settle(&mut rt);
    assert!(has_color(&rt, sep_bg), "custom separator fill must paint in FoldRow::LineInfo");
    assert!(has_color(&rt, empty_bg), "custom empty fill must paint opposite single-sided line in Split mode");

    // Live-switching one wash colour without touching DiffState invalidates row memos cleanly.
    let add_line_v2 = hex("#184f3a").unwrap();
    rt.state.look = Some(custom_look.added(add_line_v2, add_gutter, add_word));
    rt.invalidate();
    settle(&mut rt);
    assert!(!has_color(&rt, add_line), "stale added line wash must clear after live look switch");
    assert!(has_color(&rt, add_line_v2), "updated added line wash must paint after live look switch");

    // Verify element text_color on header counts matches custom added_count / removed_count.
    let adds_el = rt.elements().into_iter().find(|e| e.path.ends_with("/df0/inner/adds")).expect("adds count element");
    let dels_el = rt.elements().into_iter().find(|e| e.path.ends_with("/df0/inner/dels")).expect("dels count element");
    assert_eq!(adds_el.text_color, Some(add_count));
    assert_eq!(dels_el.text_color, Some(del_count));
}

#[test]
fn increased_contrast_diff_look_strengthens_tints_while_keeping_seven_to_one_and_bumps_version() {
    use crate::tokens::palette::contrast;

    for dark in [false, true] {
        let base_k = Kit::neutral(dark);
        let hc_k = base_k.increased_contrast();
        let base = Look::new(&base_k, LookSpec::default());
        let hc = Look::new(&hc_k, LookSpec::default());

        assert_eq!(base.text_floor, 4.5);
        assert_eq!(hc.text_floor, 7.0);
        assert_ne!(hc.version, base.version);

        // Even with explicit custom look + syntax overrides, toggling increased_contrast must
        // invalidate Look::version so memoised rows re-evaluate against the 7:1 floor.
        let explicit_spec = LookSpec {
            look: Some(DiffLook::from_kit(&base_k)),
            syntax_theme: Some(SyntaxTheme::from_kit(&base_k)),
            code_font: None,
        };
        let explicit_base = Look::new(&base_k, explicit_spec);
        let explicit_hc = Look::new(
            &hc_k,
            LookSpec {
                look: Some(DiffLook::from_kit(&base_k)),
                syntax_theme: Some(SyntaxTheme::from_kit(&base_k)),
                code_font: None,
            },
        );
        assert_ne!(explicit_hc.version, explicit_base.version);

        let dist = |a: Color, b: Color| {
            let (a, b) = (a.to_oklab(), b.to_oklab());
            ((a[0] - b[0]).powi(2) + (a[1] - b[1]).powi(2) + (a[2] - b[2]).powi(2)).sqrt()
        };
        let pole = if dark { Color::WHITE } else { Color::BLACK };

        for (name, b_fill, h_fill) in [
            ("add.line", base.add.line, hc.add.line),
            ("add.gutter", base.add.gutter, hc.add.gutter),
            ("add.word", base.add.word, hc.add.word),
            ("del.line", base.del.line, hc.del.line),
            ("del.gutter", base.del.gutter, hc.del.gutter),
            ("del.word", base.del.word, hc.del.word),
            ("selected", base.selected, hc.selected),
            ("selected_gutter", base.selected_gutter, hc.selected_gutter),
        ] {
            assert_eq!(h_fill.a, 1.0, "{name} (dark={dark}) must be opaque");
            assert!(
                dist(h_fill, hc.bg) > dist(b_fill, base.bg),
                "{name} (dark={dark}) should pull further toward its hue under Increase Contrast",
            );
            assert!(
                contrast(pole, h_fill) >= 7.0,
                "{name} (dark={dark}) must leave >= 7:1 headroom for text, got {}",
                contrast(pole, h_fill),
            );
        }

        assert!(
            contrast(hc.add.number, hc.add.gutter) >= 7.0,
            "add.number on add.gutter (dark={dark}) must clear 7:1, got {}",
            contrast(hc.add.number, hc.add.gutter),
        );
        assert!(
            contrast(hc.del.number, hc.del.gutter) >= 7.0,
            "del.number on del.gutter (dark={dark}) must clear 7:1, got {}",
            contrast(hc.del.number, hc.del.gutter),
        );
    }
}

#[test]
fn diff_look_code_font_updates_hash_version_height_gutter_and_view_override() {
    let k = Kit::neutral(true);
    let base = DiffLook::from_kit(&k);
    let base_hash = hash_of(&base);
    let base_look = Look::new(&k, LookSpec::default());

    let look_font = TextStyle::new(18.0, 400.0).lh(28.0);
    let with_font = base.code_font(look_font);
    assert_ne!(with_font, base);
    assert_ne!(hash_of(&with_font), base_hash);

    let resolved = Look::new(&k, LookSpec { look: Some(with_font), ..LookSpec::default() });
    assert_ne!(resolved.version, base_look.version);
    assert_eq!(resolved.font, look_font);
    assert_eq!(resolved.line_h(), 28.0);
    assert_eq!(resolved.adv, crate::diff::state::mono_advance(look_font));

    // A zero line_height resolves to ceil(size * 1.25).
    let auto_lh_font = TextStyle::new(15.0, 400.0);
    let auto_resolved = Look::new(
        &k,
        LookSpec { look: Some(base.code_font(auto_lh_font)), ..LookSpec::default() },
    );
    assert_eq!(auto_resolved.line_h(), 19.0);

    // DiffView::code_font overrides DiffLook::code_font when both are set.
    let view_font = TextStyle::new(11.0, 400.0).lh(16.0).mono();
    let overridden = Look::new(
        &k,
        LookSpec { look: Some(with_font), code_font: Some(view_font), syntax_theme: None },
    );
    assert_eq!(overridden.font, view_font);
    assert_eq!(overridden.line_h(), 16.0);
    assert_eq!(overridden.adv, crate::diff::state::mono_advance(view_font));

    // DiffView::annotation_gutter_w follows DiffLook::code_font, with DiffView::code_font winning.
    let st = DiffState::new(vec![FileDiff::from_texts("a.txt", "one\n", "two\n")]);
    let dv_look = DiffView::new(|s: &DiffState| s, |s: &mut DiffState| s).look(with_font);
    let dv_both = DiffView::new(|s: &DiffState| s, |s: &mut DiffState| s)
        .look(with_font)
        .code_font(view_font);
    let expected_gutter = |font: TextStyle| {
        let adv = crate::diff::state::mono_advance(font);
        let n = (st.digits(0) as f32 * adv + 16.0).ceil();
        3.0 + 2.0 * n
    };
    assert_eq!(dv_look.annotation_gutter_w(&st, 0), expected_gutter(look_font));
    assert_eq!(dv_both.annotation_gutter_w(&st, 0), expected_gutter(view_font));

    // Rendered headless DiffView applies DiffLook::code_font row height and honours DiffView::code_font override.
    struct App {
        diff: DiffState,
        look: DiffLook,
        view_font: Option<TextStyle>,
    }
    fn view(s: &App, _: &mut Cx<App>) -> El {
        let k = Kit::neutral(true);
        let mut dv = DiffView::new(|a: &App| &a.diff, |a: &mut App| &mut a.diff).look(s.look);
        if let Some(font) = s.view_font {
            dv = dv.code_font(font);
        }
        col().w_full().h_full().child(dv.build(s, &k))
    }
    let mut rt = Runtime::new(
        App { diff: st, look: with_font, view_font: None },
        view,
        (600.0, 240.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    settle(&mut rt);
    let row_look = rt
        .elements()
        .into_iter()
        .find(|e| e.path.ends_with("/df0.n1") && !e.exiting)
        .expect("added row under DiffLook::code_font");
    assert!((row_look.rect[3] - 28.0).abs() < 0.5, "expected 28pt row, got {}", row_look.rect[3]);

    rt.state.view_font = Some(view_font);
    rt.invalidate();
    settle(&mut rt);
    let row_override = rt
        .elements()
        .into_iter()
        .find(|e| e.path.ends_with("/df0.n1") && !e.exiting)
        .expect("added row under DiffView::code_font override");
    assert!(
        (row_override.rect[3] - 16.0).abs() < 0.5,
        "expected 16pt row after DiffView::code_font override, got {}",
        row_override.rect[3],
    );
}

#[test]
fn look_version_and_labels_fingerprint_are_deterministic_and_distinct() {
    use super::super::labels::{DiffLabel, LabelsFn, fingerprint};
    let k = Kit::neutral(true);
    let base = Look::new(&k, LookSpec::default()).version;
    assert_eq!(base, Look::new(&k, LookSpec::default()).version);
    let mut shifted = k.clone();
    shifted.c.border_focus = if k.c.border_focus == Color::WHITE { Color::BLACK } else { Color::WHITE };
    assert_ne!(base, Look::new(&shifted, LookSpec::default()).version);

    assert_eq!(fingerprint(None), 0);
    let fr: LabelsFn = std::rc::Rc::new(|l| matches!(l, DiffLabel::EmptyFile).then(|| "vide".to_owned()));
    let de: LabelsFn = std::rc::Rc::new(|l| matches!(l, DiffLabel::EmptyFile).then(|| "leer".to_owned()));
    let fr_fp = fingerprint(Some(&fr));
    assert_eq!(fr_fp, fingerprint(Some(&fr)));
    assert_ne!(fr_fp, 0);
    assert_ne!(fr_fp, fingerprint(Some(&de)));
}
