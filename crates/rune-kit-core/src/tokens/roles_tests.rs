use std::hash::{BuildHasher, RandomState};

use rune::color::hex;
use rune::{Color, Cx, El, Env, Runtime, col};

use crate::controls::text_input::kit_rich_style;
use crate::syntax::{Syntax, SyntaxTheme};
use crate::{Kit, Link, LinkUnderline, LinkVariant, PaletteSeed, TextRole, TextRoles, glyphs};

#[test]
fn default_roles_are_none_and_resolve_to_palette_tokens() {
    let roles = TextRoles::default();
    assert_eq!(roles.meta, None);
    assert_eq!(roles.link, None);
    assert_eq!(roles.code, None);
    assert_eq!(roles.added, None);
    assert_eq!(roles.removed, None);
    assert_eq!(roles.error, None);
    for role in TextRole::ALL {
        assert_eq!(roles.get(role), None);
    }

    let kits = [
        Kit::neutral(false),
        Kit::neutral(true),
        Kit::from_palette(PaletteSeed {
            bg: hex("#0a0a0a").unwrap(),
            fg: hex("#ededed").unwrap(),
            accent: hex("#e5484d").unwrap(),
        }),
        Kit::from_palette(PaletteSeed {
            bg: hex("#ffffff").unwrap(),
            fg: hex("#171717").unwrap(),
            accent: hex("#2563eb").unwrap(),
        }),
    ];
    for k in &kits {
        assert_eq!(k.roles, TextRoles::default());
        assert_eq!(k.role_color(TextRole::Meta), k.c.text_muted);
        assert_eq!(k.role_color(TextRole::Link), k.c.text_accent);
        assert_eq!(k.role_color(TextRole::Code), k.c.text_base);
        assert_eq!(k.role_color(TextRole::Added), k.c.success.icon);
        assert_eq!(k.role_color(TextRole::Removed), k.c.danger.icon);
        assert_eq!(k.role_color(TextRole::Error), k.c.danger.fg);
    }
}

#[test]
fn unset_roles_follow_post_hoc_palette_edits() {
    let mut k = Kit::neutral(true);
    let muted = hex("#94a3b8").unwrap();
    let accent = hex("#38bdf8").unwrap();
    let base = hex("#f8fafc").unwrap();
    let ok = hex("#4ade80").unwrap();
    let bad_icon = hex("#fb7185").unwrap();
    let bad_fg = hex("#f43f5e").unwrap();

    k.c.text_muted = muted;
    k.c.text_accent = accent;
    k.c.text_base = base;
    k.c.success.icon = ok;
    k.c.danger.icon = bad_icon;
    k.c.danger.fg = bad_fg;

    assert_eq!(k.role_color(TextRole::Meta), muted);
    assert_eq!(k.role_color(TextRole::Link), accent);
    assert_eq!(k.role_color(TextRole::Code), base);
    assert_eq!(k.role_color(TextRole::Added), ok);
    assert_eq!(k.role_color(TextRole::Removed), bad_icon);
    assert_eq!(k.role_color(TextRole::Error), bad_fg);
}

#[test]
fn per_role_overrides_are_isolated_and_hash_distinctly() {
    let hasher = RandomState::new();
    let base = Kit::neutral(true);
    let base_hash = hasher.hash_one(base.roles);
    let custom = [
        (TextRole::Meta, hex("#a78bfa").unwrap()),
        (TextRole::Link, hex("#22d3ee").unwrap()),
        (TextRole::Code, hex("#facc15").unwrap()),
        (TextRole::Added, hex("#34d399").unwrap()),
        (TextRole::Removed, hex("#fb7185").unwrap()),
        (TextRole::Error, hex("#ef4444").unwrap()),
    ];

    for (target, color) in custom {
        let mut via_builder = base.clone();
        via_builder.roles = via_builder.roles.with(target, color);

        let mut via_field = base.clone();
        match target {
            TextRole::Meta => via_field.roles.meta = Some(color),
            TextRole::Link => via_field.roles.link = Some(color),
            TextRole::Code => via_field.roles.code = Some(color),
            TextRole::Added => via_field.roles.added = Some(color),
            TextRole::Removed => via_field.roles.removed = Some(color),
            TextRole::Error => via_field.roles.error = Some(color),
        }

        assert_eq!(via_builder.roles, via_field.roles);
        assert_eq!(via_builder.roles.get(target), Some(color));
        assert_eq!(via_builder.role_color(target), color);
        assert_ne!(hasher.hash_one(via_builder.roles), base_hash);

        for other in TextRole::ALL {
            if other != target {
                assert_eq!(via_builder.roles.get(other), None);
                assert_eq!(via_builder.role_color(other), base.role_color(other));
            }
        }
    }

    let pos_zero = TextRoles::default().with(TextRole::Link, Color { r: 0.0, g: 0.5, b: 1.0, a: 1.0 });
    let neg_zero = TextRoles::default().with(TextRole::Link, Color { r: -0.0, g: 0.5, b: 1.0, a: 1.0 });
    assert_eq!(pos_zero, neg_zero);
    assert_eq!(hasher.hash_one(pos_zero), hasher.hash_one(neg_zero));
}

#[test]
fn syntax_theme_and_rich_style_follow_role_overrides() {
    let mut k = Kit::neutral(true);
    let default_syntax = SyntaxTheme::from_kit(&k);
    assert_eq!(default_syntax.color(Syntax::Inserted), k.c.success.icon);
    assert_eq!(default_syntax.color(Syntax::Deleted), k.c.danger.icon);

    let default_rich = kit_rich_style(&k);
    assert_eq!(default_rich.link, k.c.text_accent);
    assert_eq!(default_rich.code_fg, None);

    let add = hex("#10b981").unwrap();
    let del = hex("#f43f5e").unwrap();
    let link = hex("#38bdf8").unwrap();
    let code = hex("#fbbf24").unwrap();
    k.roles = TextRoles {
        added: Some(add),
        removed: Some(del),
        link: Some(link),
        code: Some(code),
        ..TextRoles::default()
    };

    let custom_syntax = SyntaxTheme::from_kit(&k);
    assert_eq!(custom_syntax.color(Syntax::Inserted), add);
    assert_eq!(custom_syntax.color(Syntax::Deleted), del);
    assert_eq!(custom_syntax.color(Syntax::Keyword), default_syntax.color(Syntax::Keyword));
    assert_eq!(custom_syntax.color(Syntax::Link), default_syntax.color(Syntax::Link));

    let custom_rich = kit_rich_style(&k);
    assert_eq!(custom_rich.link, link);
    assert_eq!(custom_rich.code_fg, Some(code));
}

struct LinkCase {
    text_accent: Color,
    icon_accent: Color,
    role_link: Option<Color>,
    explicit: Color,
}

fn has_fill(rt: &Runtime<LinkCase>, c: Color) -> bool {
    rt.instances.iter().any(|inst| {
        (inst.fill[0] - c.r).abs() < 1e-3
            && (inst.fill[1] - c.g).abs() < 1e-3
            && (inst.fill[2] - c.b).abs() < 1e-3
            && (inst.fill[3] - c.a).abs() < 1e-3
    })
}

fn build_links(s: &LinkCase, _: &mut Cx<LinkCase>) -> El {
    let mut k = Kit::neutral(true);
    k.c.text_accent = s.text_accent;
    k.c.icon_accent = s.icon_accent;
    k.roles.link = s.role_link;
    col()
        .child(
            Link::new("Docs")
                .variant(LinkVariant::Accent)
                .underline(LinkUnderline::Hover)
                .state(crate::State::Hover)
                .trailing_icon(&glyphs::CHEVRON_DOWN)
                .build(&k)
                .key("accent-link"),
        )
        .child(
            Link::new("Explicit")
                .variant(LinkVariant::Accent)
                .underline(LinkUnderline::Hover)
                .state(crate::State::Hover)
                .color(s.explicit)
                .build(&k)
                .key("explicit-link"),
        )
}

#[test]
fn standalone_link_uses_link_role_and_respects_explicit_color() {
    let text_accent = hex("#1188ee").unwrap();
    let icon_accent = hex("#ee8811").unwrap();
    let role_link = hex("#c026d3").unwrap();
    let explicit = hex("#22c55e").unwrap();

    let mut rt_default = Runtime::new(
        LinkCase { text_accent, icon_accent, role_link: None, explicit },
        build_links,
        (300.0, 120.0),
        Env::new(true, 1.0),
    );
    rt_default.set_srgb_blend(false);
    rt_default.frame(0.0);
    // Forced-hover underline quad carries the accent link's resolved ink color.
    assert!(has_fill(&rt_default, text_accent));
    assert!(has_fill(&rt_default, explicit));
    assert!(!has_fill(&rt_default, role_link));

    let mut rt_role = Runtime::new(
        LinkCase { text_accent, icon_accent, role_link: Some(role_link), explicit },
        build_links,
        (300.0, 120.0),
        Env::new(true, 1.0),
    );
    rt_role.set_srgb_blend(false);
    rt_role.frame(0.0);
    assert!(has_fill(&rt_role, role_link));
    assert!(has_fill(&rt_role, explicit));
    assert!(!has_fill(&rt_role, text_accent));
}