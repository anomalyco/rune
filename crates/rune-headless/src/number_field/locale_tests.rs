//! Tests for locale-derived decimal and thousands-grouping separators on `NumberFieldSpec`,
//! `FixedDecimalCodec`, `Int64Codec`, and `Uint64Codec`.

use super::{
    CodecDraft, DecimalSymbols, FixedDecimalCodec, Int64Codec, NumberFieldCodec, NumberFieldSpec,
    NumberFieldState, Uint64Codec,
};

#[test]
fn spec_grouping_formats_on_commit_step_and_preserves_live_typing() {
    let spec = NumberFieldSpec::normalized(None, None, 1000.0, None, Some(2), false, true)
        .locale("de-DE");
    assert_eq!(spec.decimal_separator, ',');
    assert_eq!(spec.grouping_separator, Some('.'));
    assert_eq!(spec.format(1_234_567.5), "1.234.567,5");

    // Live typing is never rewritten; trailing grouping `.` is Intermediate, NOT invalid.
    let mut state = NumberFieldState::empty();
    state.edit_mut().replace_text("1.");
    assert_eq!(spec.apply_input_change(&mut state), None);
    assert!(!state.is_invalid(), "trailing grouping char in de-DE must be intermediate");

    // In de-DE (`grouping == Some('.')`), `.` is NOT accepted as a decimal separator!
    state.edit_mut().replace_text("1.234");
    assert_eq!(spec.apply_input_change(&mut state), Some(Some(1234.0)));
    assert_eq!(state.text(), "1.234");
    assert_eq!(state.committed_text(), Some("1.234"));

    // Unformatted live input stays ungrouped until commit.
    state.edit_mut().replace_text("12345,5");
    assert_eq!(spec.apply_input_change(&mut state), Some(Some(12345.5)));
    assert_eq!(state.text(), "12345,5");
    assert_eq!(state.committed_text(), Some("12.345,5"));

    let out = spec.commit(&mut state, true);
    assert_eq!(out.committed, Some(Some(12345.5)));
    assert_eq!(state.text(), "12.345,5");

    // Stepping formats with grouping.
    let (changed, committed) = spec.step_by(&mut state, 1);
    assert_eq!((changed, committed), (Some(Some(13345.5)), Some(13345.5)));
    assert_eq!(state.text(), "13.345,5");
}

#[test]
fn french_space_grouping_accepts_ascii_nbsp_nnbsp_and_dot_decimal_fallback() {
    let fr = NumberFieldSpec::normalized(None, None, 1.0, None, Some(2), false, true)
        .locale("fr-FR");
    assert_eq!(fr.decimal_separator, ',');
    assert_eq!(fr.grouping_separator, Some('\u{202F}'));
    assert_eq!(fr.format(12_345.67), "12\u{202F}345,67");

    for input in ["12 345,67", "12\u{00A0}345,67", "12\u{202F}345,67", "12 345.67"] {
        let mut s = NumberFieldState::empty();
        s.edit_mut().replace_text(input);
        assert_eq!(fr.apply_input_change(&mut s), Some(Some(12_345.67)), "input: {input:?}");
        assert!(!s.is_invalid(), "input: {input:?}");
    }
}

#[test]
fn backwards_compat_decimal_separator_without_grouping_keeps_dot_fallback() {
    let legacy = NumberFieldSpec::normalized(None, None, 1.0, None, Some(2), false, true)
        .decimal_separator(',');
    assert_eq!(legacy.grouping_separator, None);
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
    let de = NumberFieldSpec::normalized(None, None, 1.0, None, Some(2), false, true)
        .locale("de-DE");

    // Stepping untouched `NumberFieldState::new(Some(1.5))` gives 2.5 ("2,5"), NEVER 16.
    let mut step_state = NumberFieldState::new(Some(1.5));
    let (changed, committed) = de.step_by(&mut step_state, 1);
    assert_eq!((changed, committed), (Some(Some(2.5)), Some(2.5)));
    assert_eq!(step_state.value(), Some(2.5));
    assert_eq!(step_state.text(), "2,5");

    // Forced commit on untouched `NumberFieldState::new(Some(1.5))` gives 1.5 ("1,5"), NEVER 15.
    let mut commit_state = NumberFieldState::new(Some(1.5));
    let out = de.commit(&mut commit_state, true);
    assert_eq!(out.changed, None);
    assert_eq!(out.committed, Some(Some(1.5)));
    assert_eq!(commit_state.value(), Some(1.5));
    assert_eq!(commit_state.text(), "1,5");
}

#[test]
fn trailing_space_like_grouping_is_intermediate_in_fr_fr() {
    let fr = NumberFieldSpec::normalized(None, None, 1.0, None, Some(2), false, true)
        .locale("fr-FR");
    for raw in ["1\u{202F}", "1\u{00A0}", "1 "] {
        let mut s = NumberFieldState::empty();
        s.edit_mut().replace_text(raw);
        assert_eq!(fr.apply_input_change(&mut s), None, "raw={raw:?}");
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