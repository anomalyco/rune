use std::hash::{BuildHasher, RandomState};

use rune::color::hex;
use rune::{Cx, Env, Runtime};

use super::super::*;
use crate::tokens::palette::tint;

#[test]
fn markdown_style_from_kit_default_roles_match_legacy_palette_colours() {
    for dark in [false, true] {
        for blend in [false, true] {
            let mut k = Kit::neutral(dark);
            if blend {
                k.blend_over = Some(k.c.bg_base);
            }
            let s = MarkdownStyle::from_kit(&k);
            let t = if dark { 0.11 } else { 0.14 };
            assert_eq!(s.text, k.c.text_base);
            assert_eq!(s.muted, k.c.text_muted);
            assert_eq!(s.accent, k.c.text_accent);
            assert_eq!(s.link_underline, k.alpha(k.c.text_accent, 0.4));
            assert_eq!(s.inline_code_text, None);
            assert_eq!(s.diff_add, tint(k.c.layer_01, k.c.success.icon, t));
            assert_eq!(s.diff_remove, tint(k.c.layer_01, k.c.danger.icon, t));
            assert_eq!(s.diff_hues, [k.c.success.icon, k.c.danger.icon]);
            assert_eq!(s.diff_hunk, k.c.text_muted);
            assert_eq!(s.syntax.color(Syntax::Inserted), k.c.success.icon);
            assert_eq!(s.syntax.color(Syntax::Deleted), k.c.danger.icon);
        }
    }
}

#[test]
fn markdown_style_and_rendered_spans_follow_kit_text_roles() {
    let hasher = RandomState::new();
    let link = hex("#38bdf8").unwrap();
    let code = hex("#fbbf24").unwrap();
    let added = hex("#10b981").unwrap();
    let removed = hex("#f43f5e").unwrap();
    let meta = hex("#a78bfa").unwrap();

    let mut base_kit = Kit::neutral(true);
    base_kit.blend_over = Some(base_kit.c.bg_base);
    let base_style = MarkdownStyle::from_kit(&base_kit);

    let mut custom_kit = base_kit.clone();
    custom_kit.roles.link = Some(link);
    custom_kit.roles.code = Some(code);
    custom_kit.roles.added = Some(added);
    custom_kit.roles.removed = Some(removed);
    custom_kit.roles.meta = Some(meta);
    let custom_style = MarkdownStyle::from_kit(&custom_kit);

    assert_ne!(hasher.hash_one(&base_style), hasher.hash_one(&custom_style));
    assert_eq!(custom_style.accent, link);
    assert_eq!(custom_style.link_underline, custom_kit.alpha(link, 0.4));
    assert_eq!(custom_style.inline_code_text, Some(code));
    assert_eq!(custom_style.diff_add, tint(custom_kit.c.layer_01, added, 0.11));
    assert_eq!(custom_style.diff_remove, tint(custom_kit.c.layer_01, removed, 0.11));
    assert_eq!(custom_style.diff_hues, [added, removed]);
    assert_eq!(custom_style.diff_hunk, meta);
    // Prose muted ink (H4+, quote defaults, diagrams) remains tied to c.text_muted.
    assert_eq!(custom_style.muted, custom_kit.c.text_muted);
    assert_eq!(custom_style.syntax.color(Syntax::Inserted), added);
    assert_eq!(custom_style.syntax.color(Syntax::Deleted), removed);

    // diff_text_tint follows diff_hues derived from roles.added / roles.removed.
    let tinted = custom_style.clone().diff_text_tint(0.5);
    assert_eq!(tinted.diff_add_text, tint(custom_style.text, added, 0.5));
    assert_eq!(tinted.diff_remove_text, tint(custom_style.text, removed, 0.5));

    // Rendered paragraph spans pick up roles.link and roles.code, while code inside links inherits link ink.
    let (blocks, sources, tasks, _, _) =
        doc_cached("See [docs](https://example.com) and run `cargo test` or [`linked`](https://example.com).");
    let Block::Para(inl) = &blocks[0] else { panic!("expected paragraph") };
    let cfg = Markdown::new("");
    let renderer = test_renderer(&cfg, &custom_style, sources, tasks);
    let spans = renderer.spans(inl, custom_style.body);

    let link_span = spans
        .iter()
        .find(|sp| &inl.text[sp.start as usize..sp.end as usize] == "docs")
        .expect("missing docs link span");
    assert_eq!(link_span.color, Some(link));
    assert_eq!(link_span.underline, Some(custom_kit.alpha(link, 0.4)));

    let code_span = spans
        .iter()
        .find(|sp| &inl.text[sp.start as usize..sp.end as usize] == "cargo test")
        .expect("missing inline code span");
    assert_eq!(code_span.color, Some(code));

    let in_link_code = spans
        .iter()
        .find(|sp| sp.mono && &inl.text[sp.start as usize..sp.end as usize] == "linked")
        .expect("missing code-in-link span");
    assert_eq!(in_link_code.color, None);

    // Explicit MarkdownStyle builders override Kit::roles.
    let explicit_link = hex("#e879f9").unwrap();
    let explicit_code = hex("#4ade80").unwrap();
    let explicit_add = hex("#0ea5e9").unwrap();
    let explicit_del = hex("#fb923c").unwrap();
    let overridden = custom_style
        .link(explicit_link)
        .inline_code_text(explicit_code)
        .diff(explicit_add, explicit_del);
    assert_eq!(overridden.accent, explicit_link);
    assert_eq!(overridden.inline_code_text, Some(explicit_code));
    assert_eq!(overridden.diff_add, explicit_add);
    assert_eq!(overridden.diff_remove, explicit_del);
}

#[test]
fn markdown_diff_fence_renders_role_tinted_rows() {
    struct State {
        added: Color,
        removed: Color,
    }
    fn build(s: &State, _: &mut Cx<State>) -> El {
        let mut k = Kit::neutral(true);
        k.roles.added = Some(s.added);
        k.roles.removed = Some(s.removed);
        Markdown::new("```diff\n@@ -1 +1 @@\n-old\n+new\n```").build(&k)
    }

    let added = hex("#06b6d4").unwrap();
    let removed = hex("#d946ef").unwrap();
    let expected_add = tint(Kit::neutral(true).c.layer_01, added, 0.11);
    let expected_del = tint(Kit::neutral(true).c.layer_01, removed, 0.11);

    let mut rt = Runtime::new(State { added, removed }, build, (480.0, 200.0), Env::new(true, 1.0));
    rt.set_srgb_blend(false);
    rt.frame(0.0);

    let has_fill = |c: Color| {
        rt.instances.iter().any(|inst| {
            (inst.fill[0] - c.r).abs() < 1e-3
                && (inst.fill[1] - c.g).abs() < 1e-3
                && (inst.fill[2] - c.b).abs() < 1e-3
                && (inst.fill[3] - c.a).abs() < 1e-3
        })
    };
    assert!(has_fill(expected_add), "diff fence added line must use roles.added tint");
    assert!(has_fill(expected_del), "diff fence removed line must use roles.removed tint");
}

#[test]
fn style_builders_reject_or_clamp_non_finite_and_negative_floats() {
    let kit = Kit::neutral(true);
    let rule = hex("#38bdf8").unwrap();
    let qtext = hex("#e2e8f0").unwrap();
    let seed = MarkdownStyle::from_kit(&kit)
        .code_block_padding(14.0, 10.0)
        .list(28.0, 6.0)
        .list_nested_indent(18.0, 24.0)
        .inline_code_font(0.85, 500.0)
        .inline_code_pad(4.0)
        .strong_weight(700.0)
        .diagram_max_width(512.0)
        .diagram_min_scale(0.5)
        .quote(rule, 3.0, 16.0, qtext)
        .diff_text_tint(0.5)
        .table_header_weight(600.0);

    for bad in [f32::NAN, f32::INFINITY, f32::NEG_INFINITY, -5.0] {
        assert_eq!(seed.clone().code_block_padding(bad, bad).code_block_pad, [0.0, 0.0]);
        let list = seed.clone().list(bad, bad);
        assert_eq!([list.list_indent, list.list_gap], [0.0, 0.0]);
        assert_eq!(seed.clone().list_nested_indent(bad, bad).list_nested, Some([0.0, 0.0]));
        assert_eq!(seed.clone().inline_code_pad(bad).inline_code_pad, 0.0);
        let q = seed.clone().quote(rule, bad, bad, qtext).quote;
        assert_eq!([q.width, q.pad], [0.0, 0.0]);

        let mut ts = crate::TableStyle::from_kit(&kit);
        ts.cell_pad = bad;
        ts.row_height = bad;
        assert_eq!(seed.clone().table_like(&ts).table_pad, [0.0, 0.0]);
    }

    let expected_body_pad_y = ((30.0 - seed.body.line_height) / 2.0).max(0.0);
    for bad_pos in [f32::NAN, f32::INFINITY, f32::NEG_INFINITY, 0.0, -5.0] {
        let mut ts_bad = crate::TableStyle::from_kit(&kit);
        ts_bad.cell_pad = 12.0;
        ts_bad.row_height = 30.0;
        ts_bad.font.line_height = bad_pos;
        ts_bad.font.size = bad_pos;
        ts_bad.font.weight = bad_pos;
        ts_bad.font.tracking = f32::NAN;
        let styled = seed.clone().table_like(&ts_bad);
        let font = styled.table_font.expect("table_like sets table_font");
        assert!(font.line_height.is_finite() && font.line_height > 0.0);
        assert!(font.size.is_finite() && font.size > 0.0);
        assert!(font.weight.is_finite() && font.weight > 0.0);
        assert!(font.tracking.is_finite());
        assert_eq!(font.line_height, seed.body.line_height);
        assert_eq!(font.size, seed.body.size);
        assert_eq!(font.weight, seed.body.weight);
        assert!(font.line_px().is_finite() && font.line_px() > 0.0);
        assert!(styled.table_pad[0].is_finite() && styled.table_pad[1].is_finite());
        assert_eq!(styled.table_pad, [12.0, expected_body_pad_y]);
    }

    let prior_font = rune::TextStyle::new(14.0, 450.0).lh(20.0);
    let mut ts_inf_lh = crate::TableStyle::from_kit(&kit);
    ts_inf_lh.cell_pad = 12.0;
    ts_inf_lh.row_height = 30.0;
    ts_inf_lh.font.line_height = f32::INFINITY;
    let with_prior = seed.clone().table_font(prior_font).table_like(&ts_inf_lh);
    let kept = with_prior.table_font.expect("table_like sets table_font");
    assert_eq!(kept.line_height, 20.0);
    assert!(with_prior.table_pad[0].is_finite() && with_prior.table_pad[1].is_finite());
    assert_eq!(with_prior.table_pad, [12.0, 5.0]);

    let mut ts_short = crate::TableStyle::from_kit(&kit);
    ts_short.cell_pad = 12.0;
    ts_short.row_height = 10.0;
    ts_short.font.line_height = 20.0;
    assert_eq!(seed.clone().table_like(&ts_short).table_pad, [12.0, 0.0]);

    let mut ts_ok = crate::TableStyle::from_kit(&kit);
    ts_ok.cell_pad = 12.0;
    ts_ok.row_height = 30.0;
    ts_ok.font.line_height = 18.0;
    assert_eq!(seed.clone().table_like(&ts_ok).table_pad, [12.0, 6.0]);

    for bad_pos in [f32::NAN, f32::INFINITY, f32::NEG_INFINITY, 0.0, -1.0] {
        let both_bad = seed.clone().inline_code_font(bad_pos, bad_pos);
        assert_eq!((both_bad.inline_code_scale, both_bad.inline_code_weight), (0.85, 500.0));
        let scale_only = seed.clone().inline_code_font(1.0, bad_pos);
        assert_eq!((scale_only.inline_code_scale, scale_only.inline_code_weight), (1.0, 500.0));
        let weight_only = seed.clone().inline_code_font(bad_pos, 550.0);
        assert_eq!((weight_only.inline_code_scale, weight_only.inline_code_weight), (0.85, 550.0));
        assert_eq!(seed.clone().strong_weight(bad_pos).strong_weight, 700.0);
        assert_eq!(seed.clone().table_header_weight(bad_pos).table_head_weight, None);
    }

    for non_finite in [f32::NAN, f32::INFINITY, f32::NEG_INFINITY] {
        assert_eq!(seed.clone().diagram_max_width(non_finite).diagram.max_width, 512.0);
        assert_eq!(seed.clone().diagram_min_scale(non_finite).diagram.min_scale, 0.5);
        let tinted = seed.clone().diff_text_tint(non_finite);
        assert_eq!(tinted.diff_add_text, seed.diff_add_text);
        assert_eq!(tinted.diff_remove_text, seed.diff_remove_text);
    }

    assert_eq!(seed.clone().diagram_max_width(-10.0).diagram.max_width, 120.0);
    assert_eq!(seed.clone().diagram_max_width(80.0).diagram.max_width, 120.0);
    assert_eq!(seed.clone().diagram_min_scale(-0.5).diagram.min_scale, 0.0);
    assert_eq!(seed.clone().diagram_min_scale(2.5).diagram.min_scale, 1.0);
    let clamped_lo = seed.clone().diff_text_tint(-0.5);
    assert_eq!(clamped_lo.diff_add_text, tint(seed.text, seed.diff_hues[0], 0.0));
    assert_eq!(clamped_lo.diff_remove_text, tint(seed.text, seed.diff_hues[1], 0.0));
    let clamped_hi = seed.clone().diff_text_tint(2.0);
    assert_eq!(clamped_hi.diff_add_text, tint(seed.text, seed.diff_hues[0], 1.0));
    assert_eq!(clamped_hi.diff_remove_text, tint(seed.text, seed.diff_hues[1], 1.0));
    assert_eq!(seed.table_header_weight(650.0).table_head_weight, Some(650.0));
}

#[test]
fn heading_level_offset_shifts_only_a11y_level_and_keys_memo_caches() {
    const DOC: &str = "# H1\n\n## H2\n\n#### H4\n\n##### H5\n\n###### H6";
    struct State {
        offset: u8,
    }
    fn view(s: &State, _: &mut Cx<State>) -> El {
        let style = MarkdownStyle::neutral(true);
        col().w(480.0).child(Markdown::new(DOC).heading_level_offset(s.offset).render(&style).key("md"))
    }
    let headings = |rt: &Runtime<State>| {
        let els = rt.elements();
        ["b0", "b1", "b2", "b3", "b4"]
            .into_iter()
            .map(|k| {
                let suffix = format!("md/{k}");
                let info = els.iter().find(|e| e.path.ends_with(&suffix)).unwrap_or_else(|| panic!("missing {k}"));
                assert_eq!(info.role, "heading");
                (info.level, info.text_style.clone(), info.text_color)
            })
            .collect::<Vec<_>>()
    };

    let mut rt = Runtime::new(State { offset: 0 }, view, (640.0, 600.0), Env::new(true, 1.0));
    RENDERS.with(|n| n.set(0));
    rt.frame(0.0);
    let base = headings(&rt);
    let r0 = RENDERS.with(Cell::get);
    assert_eq!(base.iter().map(|h| h.0).collect::<Vec<_>>(), vec![Some(1), Some(2), Some(4), Some(5), Some(6)]);

    rt.update(|s, tx| {
        tx.instant();
        s.offset = 2;
    });
    rt.frame(1.0 / 60.0);
    let shifted = headings(&rt);
    assert!(RENDERS.with(Cell::get) > r0, "heading_level_offset change must miss whole-doc memo");
    assert_eq!(shifted.iter().map(|h| h.0).collect::<Vec<_>>(), vec![Some(3), Some(4), Some(6), Some(6), Some(6)]);
    for (b, s) in base.iter().zip(&shifted) {
        assert_eq!((&b.1, b.2), (&s.1, s.2), "visual heading typography and colour must stay unchanged");
    }

    rt.update(|s, tx| {
        tx.instant();
        s.offset = u8::MAX;
    });
    rt.frame(2.0 / 60.0);
    assert_eq!(headings(&rt).iter().map(|h| h.0).collect::<Vec<_>>(), vec![Some(6); 5]);

    let style = MarkdownStyle::neutral(true);
    let (_, sources, tasks, _, _) = doc_cached(DOC);
    let cfg0 = Markdown::new(DOC);
    let cfg2 = Markdown::new(DOC).heading_level_offset(2);
    let rend0 = test_renderer(&cfg0, &style, sources.clone(), tasks.clone());
    let rend2 = test_renderer(&cfg2, &style, sources, tasks);
    assert_ne!(
        memo::with_renderer(&rend0, || rend0.base_hash()),
        memo::with_renderer(&rend2, || rend2.base_hash()),
        "heading_level_offset must separate per-block memo base hashes",
    );
    assert_eq!(cfg2.clone_for_virtual().heading_level_offset, 2);
}

#[test]
fn markdown_style_task_focus_ring_uses_border_focus_and_hashes_hover_anim_fields() {
    use rune::{AnimExt as _, Curve, Easing};

    let seed = crate::PaletteSeed { bg: Color::BLACK, fg: Color::WHITE, accent: Color::WHITE };
    let kit = Kit::from_palette(seed);
    assert_ne!(kit.c.border_focus, kit.c.border_active);
    assert_eq!(MarkdownStyle::from_kit(&kit).task.focus_ring, kit.c.border_focus);

    let custom = hex("#3b82f6").unwrap();
    let custom_kit = Kit::from_palette_focus(seed, crate::PaletteFocus::Custom(custom));
    assert_eq!(MarkdownStyle::from_kit(&custom_kit).task.focus_ring, custom);

    let base_anim = Curve::tween(0.18, Easing::EASE_OUT);
    let mut k_base = Kit::neutral(true);
    k_base.motion = k_base.motion.hover_motion(base_anim, base_anim);
    let mut k_reduced = k_base.clone();
    k_reduced.motion = k_reduced.motion.hover_motion(base_anim.preserve_reduced_easing(), base_anim);
    let mut k_rest = k_base.clone();
    k_rest.motion = k_rest.motion.hover_motion(base_anim, base_anim.rest_within(0.25));

    let hasher = RandomState::new();
    let s_base = MarkdownStyle::from_kit(&k_base);
    let s_reduced = MarkdownStyle::from_kit(&k_reduced);
    let s_rest = MarkdownStyle::from_kit(&k_rest);
    assert_ne!(hasher.hash_one(&s_base), hasher.hash_one(&s_reduced));
    assert_ne!(hasher.hash_one(&s_base), hasher.hash_one(&s_rest));
}