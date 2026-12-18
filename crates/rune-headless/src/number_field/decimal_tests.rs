use super::{
    CodecDraft, FixedDecimalCodec, FixedDecimalError, NumberFieldCodec, NumberFieldState,
    apply_codec_input_change, commit_codec,
};

#[test]
fn accepts_exact_trailing_zeros_including_huge_runs_and_rejects_nonzero_excess() {
    let cents = FixedDecimalCodec::new(2).fixed_decimals(true);
    assert_eq!(cents.parse_scaled("-0.500"), Some(-50));
    assert_eq!(cents.try_parse_scaled("-0.500"), Ok(-50));
    assert_eq!(cents.parse_detailed("-0.500"), Ok(-50));
    assert_eq!(
        cents.parse_draft("-0.500"),
        CodecDraft::Valid("-0.50".to_owned())
    );
    assert_eq!(cents.parse_scaled("0.0000"), Some(0));
    assert_eq!(cents.parse_scaled("12.3400000"), Some(1234));

    // Scale 0 accepts exact ".000" while still rejecting bare trailing dot "1.".
    let whole = FixedDecimalCodec::new(0);
    assert_eq!(whole.parse_scaled("5.000"), Some(5));
    assert_eq!(
        whole.parse_draft("5.000"),
        CodecDraft::Valid("5".to_owned())
    );
    assert_eq!(whole.parse_draft("5."), CodecDraft::Invalid);

    // 100k leading and 100k trailing zeros must neither overflow nor reject.
    let mut huge_exact = "0".repeat(100_000);
    huge_exact.push_str("42.75");
    huge_exact.push_str(&"0".repeat(100_000));
    assert_eq!(cents.parse_scaled(&huge_exact), Some(4275));
    assert_eq!(cents.try_parse_scaled(&huge_exact), Ok(4275));

    // A single non-zero digit past 100k trailing zeros is rejected as ExcessPrecision.
    let mut huge_excess = "42.75".to_owned();
    huge_excess.push_str(&"0".repeat(100_000));
    huge_excess.push('1');
    assert_eq!(cents.parse_scaled(&huge_excess), None);
    assert_eq!(
        cents.try_parse_scaled(&huge_excess),
        Err(FixedDecimalError::ExcessPrecision)
    );
    assert_eq!(cents.parse_draft(&huge_excess), CodecDraft::Invalid);
    assert_eq!(cents.commit(&huge_excess, None), Some("42.75".to_owned()));

    // Non-zero rounding past scale still rounds half-away-from-zero on commit.
    assert_eq!(
        cents.try_parse_scaled("1.235"),
        Err(FixedDecimalError::ExcessPrecision)
    );
    assert_eq!(cents.commit("1.235", None), Some("1.24".to_owned()));
}

#[test]
fn strict_grouping_rejects_uneven_widths_while_keeping_live_drafts_intermediate() {
    let us = FixedDecimalCodec::new(2)
        .grouping_separator(Some(','))
        .strict_grouping(true)
        .fixed_decimals(true);
    assert!(us.is_strict_grouping());
    assert!(us.formats_grouping());

    // Valid grouped and ungrouped inputs.
    for (raw, expected) in [
        ("1234", 123_400),
        ("1,234", 123_400),
        ("12,345", 1_234_500),
        ("123,456", 12_345_600),
        ("-1,234,567.89", -123_456_789),
        ("1,000.500", 100_050),
    ] {
        assert_eq!(us.try_parse_scaled(raw), Ok(expected), "raw={raw:?}");
        assert!(
            matches!(us.parse_draft(raw), CodecDraft::Valid(_)),
            "raw={raw:?}"
        );
    }

    // In-progress live typing before a decimal separator remains Intermediate, while finalized
    // parse/commit rejects it as InvalidGrouping.
    for in_progress in ["1,", "1,2", "1,23", "1,234,", "1,234,5", "1,234,56"] {
        assert_eq!(
            us.parse_draft(in_progress),
            CodecDraft::Intermediate,
            "raw={in_progress:?}"
        );
        assert_eq!(
            us.try_parse_scaled(in_progress),
            Err(FixedDecimalError::InvalidGrouping),
            "raw={in_progress:?}",
        );
        assert_eq!(us.commit(in_progress, None), None, "raw={in_progress:?}");
    }

    // Malformed / uneven groups are rejected even in parse_draft.
    for bad in [
        ",123",
        "1,,234",
        "1234,567",
        "1,2345",
        "1,23,456",
        "1,2,",
        "1,23.",
        "1,23.00",
        "12,34.00",
        "1,234,.00",
    ] {
        assert_eq!(us.parse_draft(bad), CodecDraft::Invalid, "bad={bad:?}");
        assert_eq!(
            us.try_parse_scaled(bad),
            Err(FixedDecimalError::InvalidGrouping),
            "bad={bad:?}"
        );
        assert_eq!(us.commit(bad, None), None, "bad={bad:?}");
    }

    // de-DE with strict_grouping refuses "1234.5" instead of silently multiplying to "12.345,00".
    let de = FixedDecimalCodec::new(2)
        .locale("de-DE")
        .strict_grouping(true)
        .fixed_decimals(true);
    assert_eq!(de.commit("1234.5", None), None);
    assert_eq!(
        de.try_parse_scaled("1234.5"),
        Err(FixedDecimalError::InvalidGrouping)
    );
    assert_eq!(de.try_parse_scaled("1.234,50"), Ok(123_450));

    // fr-FR space-like grouping preserves trailing space for valid groups and rejects short ones.
    let fr = FixedDecimalCodec::new(2)
        .locale("fr-FR")
        .strict_grouping(true);
    assert_eq!(fr.parse_draft("1\u{202F}"), CodecDraft::Intermediate);
    assert_eq!(fr.parse_draft("1\u{202F}23"), CodecDraft::Intermediate);
    assert_eq!(fr.parse_draft("1\u{202F}2 "), CodecDraft::Invalid);
    assert_eq!(fr.try_parse_scaled("1 234,50"), Ok(123_450));
    assert_eq!(fr.try_parse_scaled("\t1\u{202F}234,50\n"), Ok(123_450));
    for bad in [
        "1\u{202F}234\u{202F}\u{202F}",
        "\u{202F}1\u{202F}234",
        "\u{202F}1\u{202F}",
        "1\u{00A0}234\u{00A0}\u{00A0}",
        "\u{00A0}1\u{00A0}234",
        "1\u{202F}2 ",
    ] {
        assert_eq!(fr.parse_draft(bad), CodecDraft::Invalid, "bad={bad:?}");
        assert_eq!(fr.parse_scaled(bad), None, "bad={bad:?}");
        assert_eq!(
            fr.try_parse_scaled(bad),
            Err(FixedDecimalError::InvalidGrouping),
            "bad={bad:?}",
        );
        assert_eq!(fr.commit(bad, None), None, "bad={bad:?}");
    }
    assert_eq!(
        fr.parse_draft("1\u{202F}234\u{202F}"),
        CodecDraft::Intermediate
    );
    assert_eq!(
        fr.try_parse_scaled("1\u{202F}234\u{202F}"),
        Err(FixedDecimalError::InvalidGrouping),
    );
    assert_eq!(fr.commit("1\u{202F}234\u{202F}", None), None);

    // Parse-only grouping: accepts commas on parse while formatting ungrouped.
    let parse_only = FixedDecimalCodec::new(2)
        .grouping_separator(Some(','))
        .format_grouping(false)
        .fixed_decimals(true);
    assert!(!parse_only.formats_grouping());
    assert_eq!(parse_only.try_parse_scaled("1,234.50"), Ok(123_450));
    assert_eq!(parse_only.format_scaled(123_450), "1234.50");
}

#[test]
fn typed_parse_faults_fallible_builders_and_const_getters() {
    assert_eq!(
        FixedDecimalCodec::try_new(19),
        Err(FixedDecimalError::ScaleOutOfRange { max: 18 }),
    );
    let codec = FixedDecimalCodec::try_new(2)
        .expect("scale 2 valid")
        .try_range_scaled(-500..=10_000)
        .expect("range valid")
        .try_step_scaled(25)
        .expect("step valid")
        .try_page_steps(4)
        .expect("page_steps valid")
        .fixed_decimals(true)
        .allow_empty(false)
        .decimal_separator('.')
        .alternate_decimal_separator(',')
        .grouping_separator(Some('_'))
        .format_grouping(false)
        .strict_grouping(true);

    assert_eq!(
        codec.try_range_scaled(std::ops::RangeInclusive::new(100, 50)),
        Err(FixedDecimalError::InvertedRange)
    );
    assert_eq!(
        codec.try_step_scaled(0),
        Err(FixedDecimalError::NonPositiveStep)
    );
    assert_eq!(
        codec.try_step_scaled(-1),
        Err(FixedDecimalError::NonPositiveStep)
    );
    assert_eq!(
        codec.try_page_steps(0),
        Err(FixedDecimalError::NonPositiveStep)
    );
    assert_eq!(
        codec.try_page_steps(-2),
        Err(FixedDecimalError::NonPositiveStep)
    );

    assert_eq!(codec.scale(), 2);
    assert_eq!(codec.min(), Some(-500));
    assert_eq!(codec.max(), Some(10_000));
    assert_eq!(codec.step_value(), 25);
    assert_eq!(codec.page_step_count(), 4);
    assert!(codec.is_fixed_decimals());
    assert!(!codec.allows_empty());
    assert_eq!(codec.decimal_sep(), '.');
    assert_eq!(codec.alternate_decimal_sep(), Some(','));
    assert_eq!(codec.grouping_sep(), Some('_'));
    assert!(!codec.formats_grouping());
    assert!(codec.is_strict_grouping());

    assert_eq!(codec.parse_detailed(""), Err(FixedDecimalError::Empty));
    assert_eq!(codec.parse_detailed("   "), Err(FixedDecimalError::Empty));
    assert_eq!(
        codec.parse_detailed("abc"),
        Err(FixedDecimalError::InvalidSyntax)
    );
    assert_eq!(
        codec.parse_detailed("1_abc"),
        Err(FixedDecimalError::InvalidSyntax)
    );
    assert_eq!(
        codec.parse_detailed("-"),
        Err(FixedDecimalError::InvalidSyntax)
    );
    assert_eq!(
        codec.parse_detailed("1."),
        Err(FixedDecimalError::InvalidSyntax)
    );
    assert_eq!(
        codec.parse_detailed("1_23"),
        Err(FixedDecimalError::InvalidGrouping)
    );
    assert_eq!(
        codec.parse_detailed("1.234"),
        Err(FixedDecimalError::ExcessPrecision)
    );
    assert_eq!(
        codec.parse_detailed("9999999999999999999999999999999999999999"),
        Err(FixedDecimalError::Overflow),
    );
    assert_eq!(
        codec.parse_detailed("-9999999999999999999999999999999999999999"),
        Err(FixedDecimalError::Overflow),
    );
    assert_eq!(
        codec.parse_detailed("-5.01"),
        Err(FixedDecimalError::BelowMin { min: -500 })
    );
    assert_eq!(
        codec.parse_detailed("100.01"),
        Err(FixedDecimalError::AboveMax { max: 10_000 })
    );
    // `try_parse_scaled` skips bounds checks (matching `parse_scaled`).
    assert_eq!(codec.try_parse_scaled("-5.01"), Ok(-501));
    assert_eq!(codec.try_parse_scaled("100.01"), Ok(10_001));
    assert_eq!(codec.parse_detailed("100.000"), Ok(10_000));
    assert!(!FixedDecimalError::ExcessPrecision.to_string().is_empty());
}

#[test]
fn set_with_codec_preserving_invalid_keeps_draft_and_previous_committed_value() {
    let codec = FixedDecimalCodec::new(2)
        .range_scaled(0..=1_000)
        .fixed_decimals(true)
        .allow_empty(false)
        .grouping_separator(Some(','))
        .strict_grouping(true);
    let mut state = NumberFieldState::with_codec(Some("2.50"), &codec);

    for bad in [
        Some("abc"),
        Some("1,23"),
        Some("1.234"),
        Some("99.00"),
        Some(""),
        None,
    ] {
        assert!(
            !state.set_with_codec_preserving_invalid(bad, &codec),
            "bad={bad:?}"
        );
        assert!(state.is_invalid(), "bad={bad:?}");
        assert_eq!(state.text(), bad.unwrap_or(""), "bad={bad:?}");
        assert_eq!(state.committed_text(), Some("2.50"), "bad={bad:?}");
        assert_eq!(state.value(), Some(2.5), "bad={bad:?}");
    }

    assert!(state.set_with_codec_preserving_invalid(Some("5.000"), &codec));
    assert!(!state.is_invalid());
    assert_eq!(state.text(), "5.00");
    assert_eq!(state.committed_text(), Some("5.00"));
    assert_eq!(state.value(), Some(5.0));

    // Confirm live editing + commit flow matches when a strict-grouped draft completes.
    state.edit_mut().replace_text("1,2");
    assert_eq!(apply_codec_input_change(&codec, &mut state), None);
    assert!(!state.is_invalid());
    state.edit_mut().replace_text("1,234");
    assert_eq!(apply_codec_input_change(&codec, &mut state), None);
    assert!(state.is_invalid()); // out of bounds [0, 10]
    let out = commit_codec(&codec, &mut state, false);
    assert_eq!(out.committed_text, Some(Some("10.00".to_owned())));
}

#[test]
fn i128_min_max_round_trip_and_one_unit_overflow() {
    const MIN_INT: &str = "-170141183460469231731687303715884105728";
    const MIN_INT_UNDER: &str = "-170141183460469231731687303715884105729";
    const MAX_INT: &str = "170141183460469231731687303715884105727";
    const MAX_INT_OVER: &str = "170141183460469231731687303715884105728";
    const MIN_CENTS: &str = "-1701411834604692317316873037158841057.28";
    const MIN_CENTS_UNDER: &str = "-1701411834604692317316873037158841057.29";
    const MAX_CENTS: &str = "1701411834604692317316873037158841057.27";
    const MAX_CENTS_OVER: &str = "1701411834604692317316873037158841057.28";

    let whole = FixedDecimalCodec::new(0);
    assert_eq!(whole.format_scaled(i128::MIN), MIN_INT);
    assert_eq!(whole.format_scaled(i128::MAX), MAX_INT);
    assert_eq!(whole.try_parse_scaled(MIN_INT), Ok(i128::MIN));
    assert_eq!(whole.try_parse_scaled(MAX_INT), Ok(i128::MAX));
    assert_eq!(
        whole.parse_draft(MIN_INT),
        CodecDraft::Valid(MIN_INT.to_owned())
    );
    assert_eq!(
        whole.parse_draft(MAX_INT),
        CodecDraft::Valid(MAX_INT.to_owned())
    );
    assert_eq!(whole.parse_scaled(MIN_INT_UNDER), None);
    assert_eq!(whole.parse_scaled(MAX_INT_OVER), None);
    assert_eq!(
        whole.try_parse_scaled(MIN_INT_UNDER),
        Err(FixedDecimalError::Overflow)
    );
    assert_eq!(
        whole.try_parse_scaled(MAX_INT_OVER),
        Err(FixedDecimalError::Overflow)
    );
    assert_eq!(whole.parse_draft(MIN_INT_UNDER), CodecDraft::Invalid);
    assert_eq!(whole.parse_draft(MAX_INT_OVER), CodecDraft::Invalid);
    assert_eq!(whole.commit(MIN_INT_UNDER, None), Some(MIN_INT.to_owned()));
    assert_eq!(whole.commit(MAX_INT_OVER, None), Some(MAX_INT.to_owned()));

    let cents = FixedDecimalCodec::new(2);
    assert_eq!(cents.format_scaled(i128::MIN), MIN_CENTS);
    assert_eq!(cents.format_scaled(i128::MAX), MAX_CENTS);
    assert_eq!(cents.try_parse_scaled(MIN_CENTS), Ok(i128::MIN));
    assert_eq!(cents.try_parse_scaled(MAX_CENTS), Ok(i128::MAX));
    assert_eq!(
        cents.try_parse_scaled("-1701411834604692317316873037158841057.2800"),
        Ok(i128::MIN),
    );
    assert_eq!(
        cents.try_parse_scaled("1701411834604692317316873037158841057.2700"),
        Ok(i128::MAX),
    );
    assert_eq!(
        cents.try_parse_scaled(MIN_CENTS_UNDER),
        Err(FixedDecimalError::Overflow)
    );
    assert_eq!(
        cents.try_parse_scaled(MAX_CENTS_OVER),
        Err(FixedDecimalError::Overflow)
    );
    assert_eq!(
        cents.parse_scaled_rounded("-1701411834604692317316873037158841057.285"),
        None,
    );
    assert_eq!(
        cents.parse_scaled_rounded("1701411834604692317316873037158841057.275"),
        None,
    );
    assert_eq!(
        cents.commit(MIN_CENTS_UNDER, None),
        Some(MIN_CENTS.to_owned())
    );
    assert_eq!(
        cents.commit(MAX_CENTS_OVER, None),
        Some(MAX_CENTS.to_owned())
    );
}
