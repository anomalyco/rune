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