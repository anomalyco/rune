use rune_i18n::negotiate;

#[test]
fn preferred_tags_keep_their_language_and_script_with_extensions() {
    let supported = ["en", "zh-Hans", "zh-Hant"];
    assert_eq!(negotiate(["zh-TW-u-nu-hanidec", "en"], &supported), Some(2));
}

#[test]
fn supported_tags_can_specify_formatting_preferences() {
    assert_eq!(negotiate(["de-AT"], &["en", "de-DE-u-co-phonebk"]), Some(1));
}

#[test]
fn negotiate_prefers_exact_region_before_same_language_and_script() {
    // Regression cases from #4378
    assert_eq!(negotiate(["en-GB"], &["en-US", "en-GB"]), Some(1));
    assert_eq!(negotiate(["en-US"], &["en-GB", "en-US"]), Some(1));
    assert_eq!(negotiate(["en-GB"], &["en", "en-GB"]), Some(1));
    assert_eq!(negotiate(["pt-BR"], &["pt-PT", "pt-BR"]), Some(1));
    assert_eq!(negotiate(["pt-PT"], &["pt-BR", "pt-PT"]), Some(1));
    assert_eq!(negotiate(["pt-PT"], &["pt", "pt-PT"]), Some(1));

    // Explicit vs bare default-region subtags
    assert_eq!(negotiate(["en-US"], &["en", "en-US"]), Some(1));
    assert_eq!(negotiate(["en"], &["en-US", "en"]), Some(1));
    assert_eq!(negotiate(["pt-BR"], &["pt", "pt-BR"]), Some(1));
    assert_eq!(negotiate(["pt-BR"], &["pt-PT", "pt"]), Some(1));
    assert_eq!(negotiate(["en"], &["en-GB", "en-US"]), Some(1));

    // Unlisted region falls back to first matching (language, script)
    assert_eq!(negotiate(["en-AU"], &["en-US", "en-GB"]), Some(0));
    assert_eq!(negotiate(["es-419"], &["es-ES", "es-419"]), Some(1));
    assert_eq!(negotiate(["es-AR"], &["es-ES", "es-MX"]), Some(0));

    // Underscores and mixed case normalize cleanly
    assert_eq!(negotiate(["en_gb"], &["en-US", "en-GB"]), Some(1));
    assert_eq!(negotiate(["PT-br"], &["pt-PT", "pt-BR"]), Some(1));
}

#[test]
fn negotiate_matches_chinese_and_multi_script_locales() {
    assert_eq!(negotiate(["zh-Hans"], &["zh-Hant", "zh-Hans"]), Some(1));
    assert_eq!(negotiate(["zh-Hant"], &["zh-Hans", "zh-Hant"]), Some(1));
    assert_eq!(negotiate(["zh-TW"], &["zh-Hans", "zh-Hant"]), Some(1));
    assert_eq!(negotiate(["zh-CN"], &["zh-Hant", "zh-Hans"]), Some(1));
    assert_eq!(negotiate(["zh-HK"], &["zh-Hans", "zh-Hant"]), Some(1));
    assert_eq!(negotiate(["zh-SG"], &["zh-Hant", "zh-Hans"]), Some(1));
    assert_eq!(negotiate(["zh-HK"], &["zh-Hant", "zh-HK"]), Some(1));
    assert_eq!(negotiate(["zh-TW"], &["zh-Hant-HK", "zh-Hant-TW"]), Some(1));
    assert_eq!(negotiate(["zh-TW"], &["zh-Hant", "zh-TW"]), Some(1));
    assert_eq!(negotiate(["zh-SG"], &["zh-CN", "zh-SG"]), Some(1));

    // Script mismatch must not match across scripts
    assert_eq!(negotiate(["pa-PK"], &["pa-IN", "pa-Arab-PK"]), Some(1));
    assert_eq!(negotiate(["pa-IN"], &["pa-Arab-PK"]), None);
    assert_eq!(negotiate(["sr-Latn"], &["sr", "sr-Latn"]), Some(1));
    assert_eq!(negotiate(["sr-ME"], &["sr-RS", "sr-Latn"]), Some(1));
}

#[test]
fn negotiate_prefers_exact_norwegian_subtag_before_cross_tag_fallback() {
    // Regression cases from #4378
    assert_eq!(negotiate(["nn"], &["nb", "nn"]), Some(1));
    assert_eq!(negotiate(["nb"], &["nn", "nb"]), Some(1));
    assert_eq!(negotiate(["no"], &["nb", "no"]), Some(1));
    assert_eq!(negotiate(["no"], &["nn", "no"]), Some(1));
    assert_eq!(negotiate(["nb"], &["no", "nb"]), Some(1));
    assert_eq!(negotiate(["nn"], &["no", "nn"]), Some(1));

    // Explicit Norwegian regions and bare-vs-regional Norwegian subtags
    assert_eq!(negotiate(["nn-NO"], &["nb-NO", "nn-NO"]), Some(1));
    assert_eq!(negotiate(["nn-NO"], &["nn", "nn-NO"]), Some(1));
    assert_eq!(negotiate(["nn-SE"], &["nb-SE", "nn-NO"]), Some(1));
    assert_eq!(negotiate(["nb-NO"], &["no-NO", "nb-NO"]), Some(1));
    assert_eq!(negotiate(["no-NO"], &["nb-NO", "no"]), Some(1));
    assert_eq!(negotiate(["nb-NO"], &["no-NO", "nb"]), Some(1));
    assert_eq!(negotiate(["nn-Latn"], &["nb-Latn", "nn"]), Some(1));

    // Cross-tag Norwegian fallback still works when exact subtag is absent
    assert_eq!(negotiate(["nn"], &["en", "nb"]), Some(1));
    assert_eq!(negotiate(["nb"], &["en", "nn"]), Some(1));
    assert_eq!(negotiate(["nn"], &["en", "no"]), Some(1));
    assert_eq!(negotiate(["nb"], &["en", "no"]), Some(1));
    assert_eq!(negotiate(["no"], &["en", "nb"]), Some(1));
    assert_eq!(negotiate(["no"], &["en", "nn"]), Some(1));
    // Script mismatch must not cross-match Norwegian
    assert_eq!(negotiate(["nn-Cyrl"], &["nb-Latn"]), None);
}

#[test]
fn negotiate_preserves_preferred_order_and_ignores_invalid_tags() {
    // First preferred tag falls back by (language, script) before trying second preferred tag
    assert_eq!(negotiate(["en-GB", "fr"], &["en-US", "fr"]), Some(0));
    assert_eq!(negotiate(["nn", "en"], &["en", "nb"]), Some(1));
    // Invalid tags are skipped without shifting supported indices
    assert_eq!(negotiate(["", "not valid!", "en-GB"], &["bad tag", "en-US", "en-GB"]), Some(2));
    assert_eq!(negotiate(["fr"], &["en", "de"]), None);
    assert_eq!(negotiate(std::iter::empty::<&str>(), &["en"]), None);
    assert_eq!(negotiate(["en"], &[]), None);
}

#[test]
fn negotiate_prefers_exact_variant_and_avoids_shadowing_base_locale() {
    // Regression cases from #6961: exact variant match is independent of catalog order
    assert_eq!(negotiate(["ca-ES-valencia"], &["ca-ES", "ca-ES-valencia"]), Some(1));
    assert_eq!(negotiate(["ca-ES-valencia"], &["ca-ES-valencia", "ca-ES"]), Some(0));

    // Base locale is not shadowed by an earlier variant catalog
    assert_eq!(negotiate(["ca-ES"], &["ca-ES-valencia", "ca-ES"]), Some(1));
    assert_eq!(negotiate(["ca"], &["ca-ES-valencia", "ca-ES"]), Some(1));

    // Likely-subtag variant matching works without an explicit region subtag
    assert_eq!(negotiate(["ca-valencia"], &["ca-ES", "ca-ES-valencia"]), Some(1));
    assert_eq!(negotiate(["ca-ES-valencia"], &["ca-ES", "ca-valencia"]), Some(1));
}

#[test]
fn negotiate_falls_back_from_missing_variant_and_ranks_region_vs_variant() {
    // Variant falls back to explicit region before bare language when absent
    assert_eq!(negotiate(["ca-ES-valencia"], &["ca", "ca-ES"]), Some(1));
    assert_eq!(negotiate(["ca-ES-valencia"], &["en", "ca"]), Some(1));

    // Same-region base beats cross-region variant, while cross-region variant beats cross-region base
    assert_eq!(negotiate(["de-AT-1996"], &["de-AT", "de-CH-1996"]), Some(0));
    assert_eq!(negotiate(["de-AT-1996"], &["de-CH-1996", "de-AT"]), Some(1));
    assert_eq!(negotiate(["ca-AD-valencia"], &["ca-ES", "ca-ES-valencia"]), Some(1));

    // Norwegian cross-tag fallback prefers matching variant before variant-insensitive fallback
    assert_eq!(negotiate(["nn-NO-fonipa"], &["nb-NO", "nb-NO-fonipa"]), Some(1));
    assert_eq!(negotiate(["nn-NO-fonipa"], &["en", "nb-NO"]), Some(1));
}

#[test]
fn negotiate_normalizes_variant_case_order_extensions_and_keeps_preference_priority() {
    // Case, underscores, Unicode extensions, and canonical multi-variant ordering
    assert_eq!(negotiate(["ca_es_VALENCIA"], &["ca-ES", "ca-ES-valencia"]), Some(1));
    assert_eq!(
        negotiate(["ca-ES-valencia-u-nu-latn"], &["ca-ES", "ca-ES-valencia"]),
        Some(1)
    );
    assert_eq!(
        negotiate(["ca-ES-valencia"], &["ca-ES", "ca-ES-valencia-u-nu-latn"]),
        Some(1)
    );
    assert_eq!(
        negotiate(["sl-rozaj-biske-1994"], &["sl-SI", "sl-SI-1994-biske-rozaj"]),
        Some(1)
    );
    assert_eq!(
        negotiate(["sl-SI-rozaj-biske-1994"], &["sl-SI", "sl-SI-1994-biske-rozaj"]),
        Some(1)
    );

    // Duplicate variant subtag is invalid and skipped in favor of later preferred tags
    assert_eq!(
        negotiate(["ca-ES-valencia-valencia", "ca-ES"], &["ca-ES-valencia", "ca-ES"]),
        Some(1)
    );

    // Earlier preferred language still wins via variant fallback before a later preferred language
    assert_eq!(negotiate(["ca-ES-valencia", "es-ES"], &["es-ES", "ca-ES"]), Some(1));
}

#[test]
fn negotiate_preserves_script_tie_break_and_extension_parity() {
    // Explicit vs inferred default script keeps first-listed catalog tie-break
    assert_eq!(negotiate(["en-US"], &["en-Latn-US", "en-US"]), Some(0));
    assert_eq!(negotiate(["en-US"], &["en-US", "en-Latn-US"]), Some(0));

    // Extension subtags (-u-va-posix, -t-, -x-) are ignored and never treated as variants
    assert_eq!(negotiate(["en-US-u-va-posix"], &["en-US", "en-US-posix"]), Some(0));
    assert_eq!(negotiate(["en-US-u-va-posix"], &["en-US-posix", "en-US"]), Some(1));
    assert_eq!(negotiate(["en-US-t-en-valencia"], &["en-US-valencia", "en-US"]), Some(1));
    assert_eq!(negotiate(["en-US-x-valencia"], &["en-US-valencia", "en-US"]), Some(1));
    assert_eq!(
        negotiate(["ca-ES-valencia-t-es-m0-iso"], &["ca-ES", "ca-ES-valencia"]),
        Some(1)
    );
    assert_eq!(
        negotiate(["ca-ES-valencia-x-private"], &["ca-ES", "ca-ES-valencia"]),
        Some(1)
    );

    // Malformed RFC 5646 extensions (duplicate singleton, >8-char subtag) are rejected
    assert_eq!(negotiate(["en-a-foo-a-bar", "fr"], &["en", "fr"]), Some(1));
    assert_eq!(negotiate(["en-u-123456789", "fr"], &["en", "fr"]), Some(1));
}

#[test]
fn negotiate_never_selects_pseudo_locales_xa_or_xb() {
    assert_eq!(negotiate(["en"], &["en-XA", "en"]), Some(1));
    assert_eq!(negotiate(["en-XA"], &["en-XA", "en"]), Some(1));
    assert_eq!(negotiate(["en-xa"], &["en-XA"]), None);
    assert_eq!(negotiate(["en-Latn-XA"], &["en-Latn-XA"]), None);
    assert_eq!(negotiate(["ar"], &["ar-XB", "ar"]), Some(1));
    assert_eq!(negotiate(["ar-XB"], &["ar-XB", "ar"]), Some(1));
    assert_eq!(negotiate(["ar-xb"], &["ar-XB"]), None);
    assert_eq!(negotiate(["en-US", "ar-EG"], &["en-XA", "ar-XB"]), None);
}