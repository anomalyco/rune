//! Tests for locale-derived decimal and thousands-grouping separators on `NumberField`,
//! `NumberFieldSpec`, `FixedDecimalCodec`, `Int64Codec`, and `Uint64Codec`.

use super::{
    CodecDraft, DecimalSymbols, FixedDecimalCodec, Int64Codec, NumberField, NumberFieldCodec,
    NumberFieldSpec, NumberFieldState, Uint64Codec,
};

#[test]
fn number_field_spec_struct_literal_remains_source_compatible() {
    let spec = NumberFieldSpec {
        min: None,
        max: None,
        step: 1.0,
        page_step: 10.0,
        decimals: Some(2),
        fixed_decimals: false,
        allow_empty: true,
        decimal_separator: '.',
        alternate_decimal_separator: None,
    };
    assert_eq!(spec.format(1234.5), "1234.5");
}

#[test]
fn spec_grouping_formats_on_commit_step_and_preserves_live_typing() {
    let de = DecimalSymbols::from_locale("de-DE");
    let wire = NumberField::new(&NumberFieldState::empty())
        .step(1000.0)
        .decimals(2)
        .locale("de-DE")
        .wiring();
    let spec = wire.spec();
    let group = wire.grouping_separator();
    assert_eq!(spec.decimal_separator, ',');
    assert_eq!(group, Some('.'));
    assert_eq!(de, DecimalSymbols::new(',', Some('.')));
    assert_eq!(spec.format_with_grouping(1_234_567.5, group), "1.234.567,5");

    // Live typing is never rewritten; trailing grouping `.` is Intermediate, NOT invalid.
    let mut state = NumberFieldState::empty();
    state.edit_mut().replace_text("1.");
    assert_eq!(spec.apply_input_change_with_grouping(&mut state, group), None);
    assert!(!state.is_invalid(), "trailing grouping char in de-DE must be intermediate");

    // In de-DE (`grouping == Some('.')`), `.` is NOT accepted as a decimal separator!
    state.edit_mut().replace_text("1.234");
    assert_eq!(spec.apply_input_change_with_grouping(&mut state, group), Some(Some(1234.0)));
    assert_eq!(state.text(), "1.234");
    assert_eq!(state.committed_text(), Some("1.234"));

    // Unformatted live input stays ungrouped until commit.
    state.edit_mut().replace_text("12345,5");
    assert_eq!(spec.apply_input_change_with_grouping(&mut state, group), Some(Some(12345.5)));
    assert_eq!(state.text(), "12345,5");
    assert_eq!(state.committed_text(), Some("12.345,5"));

    let out = spec.commit_with_grouping(&mut state, true, group);
    assert_eq!(out.committed, Some(Some(12345.5)));
    assert_eq!(state.text(), "12.345,5");

    // Stepping formats with grouping.
    let (changed, committed) = spec.step_by_with_grouping(&mut state, 1, group);
    assert_eq!((changed, committed), (Some(Some(13345.5)), Some(13345.5)));
    assert_eq!(state.text(), "13.345,5");
}

#[test]
fn french_space_grouping_accepts_ascii_nbsp_nnbsp_and_dot_decimal_fallback() {
    let wire = NumberField::new(&NumberFieldState::empty())
        .decimals(2)
        .locale("fr-FR")
        .wiring();
    let fr = wire.spec();
    let group = wire.grouping_separator();
    assert_eq!(fr.decimal_separator, ',');
    assert_eq!(group, Some('\u{202F}'));
    assert_eq!(fr.format_with_grouping(12_345.67, group), "12\u{202F}345,67");

    for input in ["12 345,67", "12\u{00A0}345,67", "12\u{202F}345,67", "12 345.67"] {
        let mut s = NumberFieldState::empty();
        s.edit_mut().replace_text(input);
        assert_eq!(
            fr.apply_input_change_with_grouping(&mut s, group),
            Some(Some(12_345.67)),
            "input: {input:?}",
        );
        assert!(!s.is_invalid(), "input: {input:?}");
    }
}

#[test]
fn backwards_compat_decimal_separator_without_grouping_keeps_dot_fallback() {
    let wire = NumberField::new(&NumberFieldState::empty())
        .decimals(2)
        .decimal_separator(',')
        .wiring();
    assert_eq!(wire.grouping_separator(), None);
    let legacy = wire.spec();
    assert_eq!(legacy.format(1234.5), "1234,5");

    let mut s = NumberFieldState::empty();
    s.edit_mut().replace_text("1.5");
    assert_eq!(legacy.apply_input_change(&mut s), Some(Some(1.5)));
}

#[test]
fn codecs_support_locale_grouping_and_from_f64_without_dot_corruption() {
    let de = FixedDecimalCodec::new(2).locale("de-DE").fixed_decimals(true);
    assert_eq!(de.parse_draft("1."), CodecDraft::Intermediate);
    assert_eq!(de.parse_draft("1.234,5"), CodecDraft::Valid("1.234,50".into()));
    assert_eq!(de.commit("1234.5", None), Some("12.345,00".into()));
    assert_eq!(de.commit("1.234,56", None), Some("1.234,56".into()));
    assert_eq!(de.from_f64(1234.56), Some("1.234,56".into()));
    assert_eq!(de.to_f64("1.234,56"), Some(1234.56));
    assert_eq!(
        <FixedDecimalCodec as NumberFieldCodec>::step(&de, Some("999,99"), 1),
        Some("1.000,00".into()),
    );

    let i_codec = Int64Codec::new().decimal_symbols(DecimalSymbols::from_locale("en-US"));
    assert_eq!(i_codec.parse_draft("1,"), CodecDraft::Intermediate);
    assert_eq!(i_codec.commit("1234567", None), Some("1,234,567".into()));
    assert_eq!(i_codec.parse("-1,234,567"), Some(-1_234_567));
    assert_eq!(
        <Int64Codec as NumberFieldCodec>::step(&i_codec, Some("999"), 1),
        Some("1,000".into()),
    );

    let u_codec = Uint64Codec::new().locale("fr-FR");
    assert_eq!(u_codec.commit("1000000", None), Some("1\u{202F}000\u{202F}000".into()));
    assert_eq!(u_codec.parse("1 000 000"), Some(1_000_000));
    assert_eq!(u_codec.parse("1\u{00A0}000\u{00A0}000"), Some(1_000_000));
    assert_eq!(
        <Uint64Codec as NumberFieldCodec>::step(&u_codec, Some("999"), 1),
        Some("1\u{202F}000".into()),
    );
}

#[test]
fn pristine_state_under_de_de_preserves_value_on_step_and_commit() {
    let wire = NumberField::new(&NumberFieldState::empty())
        .decimals(2)
        .locale("de-DE")
        .wiring();
    let de = wire.spec();
    let group = wire.grouping_separator();

    // Stepping untouched `NumberFieldState::new(Some(1.5))` gives 2.5 ("2,5"), NEVER 16.
    let mut step_state = NumberFieldState::new(Some(1.5));
    let (changed, committed) = de.step_by_with_grouping(&mut step_state, 1, group);
    assert_eq!((changed, committed), (Some(Some(2.5)), Some(2.5)));
    assert_eq!(step_state.value(), Some(2.5));
    assert_eq!(step_state.text(), "2,5");

    // Forced commit on untouched `NumberFieldState::new(Some(1.5))` gives 1.5 ("1,5"), NEVER 15.
    let mut commit_state = NumberFieldState::new(Some(1.5));
    let out = de.commit_with_grouping(&mut commit_state, true, group);
    assert_eq!(out.changed, None);
    assert_eq!(out.committed, Some(Some(1.5)));
    assert_eq!(commit_state.value(), Some(1.5));
    assert_eq!(commit_state.text(), "1,5");
}

#[test]
fn trailing_space_like_grouping_is_intermediate_in_fr_fr() {
    let wire = NumberField::new(&NumberFieldState::empty())
        .decimals(2)
        .locale("fr-FR")
        .wiring();
    let fr = wire.spec();
    let group = wire.grouping_separator();
    for raw in ["1\u{202F}", "1\u{00A0}", "1 "] {
        let mut s = NumberFieldState::empty();
        s.edit_mut().replace_text(raw);
        assert_eq!(fr.apply_input_change_with_grouping(&mut s, group), None, "raw={raw:?}");
        assert!(!s.is_invalid(), "trailing space grouping must be Intermediate: raw={raw:?}");
    }

    let fr_dec = FixedDecimalCodec::new(2).locale("fr-FR");
    let fr_i64 = Int64Codec::new().locale("fr-FR");
    let fr_u64 = Uint64Codec::new().locale("fr-FR");
    for raw in ["1\u{202F}", "1\u{00A0}", "1 "] {
        assert_eq!(fr_dec.parse_draft(raw), CodecDraft::Intermediate, "dec raw={raw:?}");
        assert_eq!(fr_i64.parse_draft(raw), CodecDraft::Intermediate, "i64 raw={raw:?}");
        assert_eq!(fr_u64.parse_draft(raw), CodecDraft::Intermediate, "u64 raw={raw:?}");
    }
}