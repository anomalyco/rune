//! Unit tests for first-party CSS `font-family`, `font-feature-settings`, and
//! `font-variation-settings` parsers (`fonts/css.rs`).

use std::borrow::Cow;

use super::{FontFamilyName, parse_css_feature_list, parse_css_variation_list};
use crate::engine::{Feature, Variation};
use crate::fonts::locale::GenericFamily;

#[test]
fn css_family_list_handles_quoted_unquoted_generics_and_escapes() {
    let parsed: Vec<_> = FontFamilyName::parse_css_list(
        r#"Inter, "IBM Plex Mono", 'Apple Color Emoji', ui-monospace, sans-serif, Noto   Sans   JP, Noto Sans Symbols 2"#,
    )
    .flatten()
    .collect();
    assert_eq!(
        parsed,
        vec![
            FontFamilyName::named("Inter"),
            FontFamilyName::named("IBM Plex Mono"),
            FontFamilyName::named("Apple Color Emoji"),
            FontFamilyName::Generic(GenericFamily::UiMonospace),
            FontFamilyName::Generic(GenericFamily::SansSerif),
            FontFamilyName::Named(Cow::Owned("Noto Sans JP".into())),
            FontFamilyName::named("Noto Sans Symbols 2"),
        ]
    );
    // Quoted generics stay literal named families.
    let quoted: Vec<_> = FontFamilyName::parse_css_list(r#""ui-monospace", 'serif'"#)
        .flatten()
        .collect();
    assert_eq!(
        quoted,
        vec![FontFamilyName::named("ui-monospace"), FontFamilyName::named("serif")]
    );
    // Leading dot (`.SF NS`) is not a CSS ident so `css_or_named` falls back to literal.
    assert!(FontFamilyName::parse_css_list(".SF NS").flatten().next().is_none());
    // Escaped quotes & commas inside quoted strings stay intact.
    let esc: Vec<_> = FontFamilyName::parse_css_list(r#""A, \"B\"", Inter"#)
        .flatten()
        .collect();
    assert_eq!(
        esc,
        vec![
            FontFamilyName::Named(Cow::Owned(r#"A, "B""#.into())),
            FontFamilyName::named("Inter"),
        ]
    );
}

#[test]
fn css_feature_list_handles_on_off_ints_normal_and_stop_at_error() {
    let ok: Vec<_> = parse_css_feature_list("'tnum' 1, \"liga\" off, 'ss01' on, 'zero'")
        .map_while(Result::ok)
        .collect();
    assert_eq!(
        ok,
        vec![
            Feature::new(*b"tnum", 1),
            Feature::new(*b"liga", 0),
            Feature::new(*b"ss01", 1),
            Feature::new(*b"zero", 1),
        ]
    );
    assert!(parse_css_feature_list("normal").next().is_none());
    // Stop-at-first-error boundary (out-of-range u16 stops iteration).
    let stopped: Vec<_> = parse_css_feature_list("'tnum' 1, 'ss01' 99999, 'zero' 1")
        .map_while(Result::ok)
        .collect();
    assert_eq!(stopped, vec![Feature::new(*b"tnum", 1)]);
    // Flattening skips errors and keeps valid entries.
    let flattened: Vec<_> = parse_css_feature_list("'tnum' 1, 'bad' 1, 'zero' 1")
        .flatten()
        .collect();
    assert_eq!(flattened, vec![Feature::new(*b"tnum", 1), Feature::new(*b"zero", 1)]);
}

#[test]
fn css_variation_list_handles_floats_normal_and_errors() {
    let ok: Vec<_> = parse_css_variation_list("'wght' 550, \"opsz\" 14.5, 'slnt' -10")
        .flatten()
        .collect();
    assert_eq!(
        ok,
        vec![
            Variation::new(*b"wght", 550.0),
            Variation::new(*b"opsz", 14.5),
            Variation::new(*b"slnt", -10.0),
        ]
    );
    assert!(parse_css_variation_list("normal").next().is_none());
    assert!(parse_css_variation_list("'wght'").flatten().next().is_none());
    assert!(parse_css_variation_list("'wght' NaN").flatten().next().is_none());
}

#[test]
fn css_family_list_matches_ui_sans_serif_generic_and_escaped_commas() {
    let generics: Vec<_> = FontFamilyName::parse_css_list("ui-sans-serif, UI-SANS-SERIF, ui-monospace")
        .flatten()
        .collect();
    assert_eq!(
        generics,
        vec![
            FontFamilyName::Generic(GenericFamily::UiSansSerif),
            FontFamilyName::Generic(GenericFamily::UiSansSerif),
            FontFamilyName::Generic(GenericFamily::UiMonospace),
        ]
    );

    let escaped: Vec<_> = FontFamilyName::parse_css_list(r"Foo\,Bar, serif")
        .flatten()
        .collect();
    assert_eq!(
        escaped,
        vec![
            FontFamilyName::Named(Cow::Owned("Foo,Bar".into())),
            FontFamilyName::Generic(GenericFamily::Serif),
        ]
    );
}