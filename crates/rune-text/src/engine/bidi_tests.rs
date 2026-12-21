//! Deterministic UAX #9 unit tests for linear `FSI` direction precomputation, Rule `L1` + `X9`
//! level inheritance, and BD13 isolating-run-sequence chaining across directional overrides.

use rune_unicode::{bidi_mirroring_glyph, lookup};

use super::*;

fn bidi_char(ch: char) -> (char, BidiClass, BidiMirroringGlyph) {
    let props = lookup(ch);
    let bracket = if props.is_bidi_mirrored() {
        bidi_mirroring_glyph(ch)
    } else {
        BidiMirroringGlyph::default()
    };
    (ch, props.bidi_class(), bracket)
}

fn resolve_str(resolver: &mut BidiResolver, text: &str, base: BaseDirection) -> Vec<u8> {
    resolver.resolve(text.chars().map(bidi_char), base, false);
    resolver.levels.iter().copied().map(BidiLevel::to_u8).collect()
}

/// Resolves one paragraph without `finish_resolve`'s post-call scratch cleanup for white-box tests.
fn resolve_single_paragraph(resolver: &mut BidiResolver, text: &str, base: BaseDirection) -> Vec<u8> {
    resolver.clear();
    resolver.all_chars.extend(text.chars().map(bidi_char));
    let len = resolver.all_chars.len();
    resolver.resolve_paragraph(0, len, base);
    resolver.para_levels_scratch.iter().copied().map(BidiLevel::to_u8).collect()
}

/// Reference UAX #9 X5c / P2–P3 forward scan from just after an `FSI` to its matching `PDI` or
/// paragraph end.
fn fsi_oracle(rest: &[BidiClass]) -> u8 {
    let mut iso = 0_u32;
    for &ty in rest {
        match ty {
            BidiClass::RightToLeftIsolate
            | BidiClass::LeftToRightIsolate
            | BidiClass::FirstStrongIsolate => iso += 1,
            BidiClass::PopDirectionalIsolate if iso > 0 => iso -= 1,
            BidiClass::PopDirectionalIsolate => return 0,
            BidiClass::LeftToRight if iso == 0 => return 0,
            BidiClass::RightToLeft | BidiClass::ArabicLetter if iso == 0 => return 1,
            _ => {}
        }
    }
    0
}

fn check_exhaustive_alphabet(resolver: &mut BidiResolver, alphabet: &[BidiClass], max_len: usize) {
    let base = alphabet.len();
    let mut seq = Vec::with_capacity(max_len);
    for len in 0..=max_len {
        seq.resize(len, BidiClass::OtherNeutral);
        let total = base.pow(len as u32);
        for code in 0..total {
            let mut x = code;
            for slot in &mut seq {
                *slot = alphabet[x % base];
                x /= base;
            }
            resolver.initial_types.clear();
            resolver.initial_types.extend_from_slice(&seq);
            resolver.precompute_fsi_directions(len);
            assert_eq!(resolver.fsi_rtl.len(), len);
            assert_eq!(resolver.fsi_steps(), len);
            for (i, &ty) in seq.iter().enumerate() {
                let expected = if ty == BidiClass::FirstStrongIsolate {
                    fsi_oracle(&seq[i + 1..])
                } else {
                    0
                };
                assert_eq!(
                    resolver.fsi_rtl[i], expected,
                    "mismatch at index {i} for sequence {seq:?}"
                );
            }
        }
    }
}

#[test]
fn exhaustive_fsi_reverse_pass_matches_uax9_x5c_oracle() {
    assert!(needs_bidi_resolution(BidiClass::FirstStrongIsolate));
    let mut resolver = BidiResolver::default();
    let alphabet = [
        BidiClass::FirstStrongIsolate,
        BidiClass::LeftToRightIsolate,
        BidiClass::RightToLeftIsolate,
        BidiClass::PopDirectionalIsolate,
        BidiClass::LeftToRight,
        BidiClass::RightToLeft,
    ];
    // Covers every balanced, over-closed, under-closed, and interleaved pattern up to length 6
    // (`1 + 6 + 36 + 216 + 1,296 + 7,776 + 46,656 = 55,987` sequences).
    check_exhaustive_alphabet(&mut resolver, &alphabet, 6);

    // Also verify `ArabicLetter` (AL) and `OtherNeutral` (ON) across `FSI`/`PDI` nesting.
    let al_alphabet = [
        BidiClass::FirstStrongIsolate,
        BidiClass::PopDirectionalIsolate,
        BidiClass::ArabicLetter,
        BidiClass::OtherNeutral,
    ];
    check_exhaustive_alphabet(&mut resolver, &al_alphabet, 5);
}

#[test]
fn adversarial_fsi_chain_and_deep_neutral_tail_run_in_linear_time() {
    const FSI: char = '\u{2068}';
    let mut resolver = BidiResolver::default();

    let mut chain = String::with_capacity(32_768 * FSI.len_utf8() + 'א'.len_utf8());
    for _ in 0..32_768 {
        chain.push(FSI);
    }
    chain.push('א');
    let levels = resolve_single_paragraph(&mut resolver, &chain, BaseDirection::Ltr);
    assert_eq!(levels.len(), 32_769);
    assert_eq!(resolver.fsi_steps(), 32_769);
    assert!(resolver.fsi_rtl[..32_767].iter().all(|&v| v == 0));
    assert_eq!(resolver.fsi_rtl[32_767], 1);
    for (i, &lvl) in levels[..62].iter().enumerate() {
        assert_eq!(lvl, (i * 2) as u8);
    }
    assert!(levels[62..32_768].iter().all(|&lvl| lvl == 124));
    assert_eq!(levels[32_768], 125);

    let mut tail = String::with_capacity(64 * FSI.len_utf8() + 32_768 + 'א'.len_utf8());
    for _ in 0..64 {
        tail.push(FSI);
    }
    for _ in 0..32_768 {
        tail.push('.');
    }
    tail.push('א');
    let tail_levels = resolve_single_paragraph(&mut resolver, &tail, BaseDirection::Ltr);
    assert_eq!(tail_levels.len(), 64 + 32_768 + 1);
    assert_eq!(resolver.fsi_steps(), 64 + 32_768 + 1);
    assert!(resolver.fsi_rtl[..63].iter().all(|&v| v == 0));
    assert_eq!(resolver.fsi_rtl[63], 1);
    assert_eq!(tail_levels[61], 122);
    assert!(tail_levels[62..64 + 32_768].iter().all(|&lvl| lvl == 124));
    assert_eq!(tail_levels[64 + 32_768], 125);

    // Just below `overflow_iso` (62 `FSI`s), the innermost `FSI` lifts the tail to odd level 123.
    let mut non_overflow = String::with_capacity(62 * FSI.len_utf8() + 32_768 + 'א'.len_utf8());
    for _ in 0..62 {
        non_overflow.push(FSI);
    }
    for _ in 0..32_768 {
        non_overflow.push('.');
    }
    non_overflow.push('א');
    let no_levels = resolve_single_paragraph(&mut resolver, &non_overflow, BaseDirection::Ltr);
    assert_eq!(resolver.fsi_steps(), no_levels.len());
    assert_eq!(resolver.fsi_rtl[61], 1);
    assert_eq!(no_levels[60], 120);
    assert_eq!(no_levels[61], 122);
    assert!(no_levels[62..].iter().all(|&lvl| lvl == 123));

    // Reusing the resolver across `FSI` and non-`FSI` paragraphs clears `fsi_rtl` and `fsi_stack`.
    let multi = resolve_str(&mut resolver, "\u{2068}א\n\u{2068}a\nplain", BaseDirection::Ltr);
    assert_eq!(multi, [0, 1, 0, 0, 2, 0, 0, 0, 0, 0, 0]);
    assert!(resolver.fsi_rtl.is_empty());
    assert!(resolver.fsi_stack.is_empty());
    assert_eq!(resolver.fsi_steps(), 0);

    assert_eq!(resolve_str(&mut resolver, "\u{2068}\u{2069}\u{2069}", BaseDirection::Ltr), [0, 0, 0]);
    resolver.clear();
    assert!(resolver.fsi_rtl.is_empty());
    assert!(resolver.fsi_stack.is_empty());
    assert_eq!(resolver.fsi_steps(), 0);
}

#[test]
fn apply_l1_resets_x9_pdf_and_bn_after_trailing_and_segment_whitespace() {
    let mut resolver = BidiResolver::default();
    assert_eq!(resolve_str(&mut resolver, "a \u{202B}א \u{202C}", BaseDirection::Ltr), [0, 0, 0, 1, 0, 0]);
    assert_eq!(resolve_str(&mut resolver, "a \u{202B}א \u{200B}", BaseDirection::Ltr), [0, 0, 0, 1, 0, 0]);
    assert_eq!(
        resolve_str(&mut resolver, "a \u{202B}א \u{202C}\tnext", BaseDirection::Ltr),
        [0, 0, 0, 1, 0, 0, 0, 0, 0, 0, 0],
    );
    assert_eq!(resolve_str(&mut resolver, "\u{202B}   \u{202C}", BaseDirection::Ltr), [0, 0, 0, 0, 0]);
    assert_eq!(resolve_str(&mut resolver, "a \u{202B}א\u{202C} ", BaseDirection::Ltr), [0, 0, 0, 1, 1, 0]);
    // Consecutive X9 codes between resettable spaces both inherit the reset level in forward order.
    assert_eq!(
        resolve_str(&mut resolver, "a \u{202B}א \u{202C}\u{200B} ", BaseDirection::Ltr),
        [0, 0, 0, 1, 0, 0, 0, 0],
    );
    // Paragraph separator resets preceding whitespace and X9 formatting, and RTL base uses level 1.
    assert_eq!(
        resolve_str(&mut resolver, "a \u{202B}א \u{202C}\r\n", BaseDirection::Ltr),
        [0, 0, 0, 1, 0, 0, 0, 0],
    );
    assert_eq!(resolve_str(&mut resolver, "\u{202B}   \u{202C}", BaseDirection::Rtl), [1, 1, 1, 1, 1]);
}

#[test]
fn override_wrapping_isolate_preserves_bd13_pdi_sequence_chaining() {
    let mut resolver = BidiResolver::default();

    let rlo_levels = resolve_single_paragraph(&mut resolver, "\u{202E}a\u{2066}b\u{2069}c\u{202C}", BaseDirection::Ltr);
    assert_eq!(rlo_levels, [0, 1, 1, 2, 1, 1, 1]);
    assert_eq!(resolver.initial_types[4], BidiClass::PopDirectionalIsolate);
    assert_eq!(resolver.types[4], BidiClass::RightToLeft);
    assert_eq!(resolver.runs.len(), 3);
    assert!(resolver.runs[0].ends_with_isolate);
    assert_eq!(resolver.runs[0].next, Some(2));
    assert!(!resolver.runs[1].in_sequence && resolver.runs[1].next.is_none());
    assert!(resolver.runs[2].starts_with_pdi && resolver.runs[2].in_sequence);

    let lro_levels = resolve_single_paragraph(&mut resolver, "\u{202D}a\u{2067}א\u{2069}c\u{202C}", BaseDirection::Ltr);
    assert_eq!(lro_levels, [0, 2, 2, 3, 2, 2, 2]);
    assert_eq!(resolver.types[4], BidiClass::LeftToRight);
    assert_eq!(resolver.runs.len(), 3);
    assert_eq!(resolver.runs[0].next, Some(2));
    assert!(resolver.runs[2].starts_with_pdi && resolver.runs[2].in_sequence);

    let fsi_levels = resolve_single_paragraph(&mut resolver, "\u{202D}a\u{2068}א\u{2069}c\u{202C}", BaseDirection::Ltr);
    assert_eq!(fsi_levels, [0, 2, 2, 3, 2, 2, 2]);
    assert_eq!(resolver.fsi_rtl[2], 1);
    assert_eq!(resolver.types[4], BidiClass::LeftToRight);
    assert_eq!(resolver.runs[0].next, Some(2));
    assert!(resolver.runs[2].starts_with_pdi && resolver.runs[2].in_sequence);

    let chained = resolve_single_paragraph(
        &mut resolver,
        "\u{202E}a\u{2066}b\u{2069}\u{2066}d\u{2069}c\u{202C}",
        BaseDirection::Ltr,
    );
    assert_eq!(chained.len(), 10);
    assert_eq!(resolver.runs.len(), 5);
    assert_eq!(resolver.runs[0].next, Some(2));
    assert!(resolver.runs[2].starts_with_pdi && resolver.runs[2].ends_with_isolate);
    assert!(resolver.runs[2].in_sequence);
    assert_eq!(resolver.runs[2].next, Some(4));
    assert!(resolver.runs[4].starts_with_pdi && resolver.runs[4].in_sequence);
    assert_eq!(resolve_str(&mut resolver, "\u{202E}a\u{2066}b\u{2069}c\u{202C}", BaseDirection::Ltr), rlo_levels);
}

fn internal_scratch_state(r: &BidiResolver) -> [(bool, usize); 10] {
    [
        (r.all_chars.is_empty(), r.all_chars.capacity()),
        (r.initial_types.is_empty(), r.initial_types.capacity()),
        (r.types.is_empty(), r.types.capacity()),
        (r.fsi_rtl.is_empty(), r.fsi_rtl.capacity()),
        (r.fsi_stack.is_empty(), r.fsi_stack.capacity()),
        (r.brackets.is_empty(), r.brackets.capacity()),
        (r.bracket_pairs.is_empty(), r.bracket_pairs.capacity()),
        (r.runs.is_empty(), r.runs.capacity()),
        (r.indices.is_empty(), r.indices.capacity()),
        (r.para_levels_scratch.is_empty(), r.para_levels_scratch.capacity()),
    ]
}

fn assert_internal_scratch_capped(r: &BidiResolver) {
    for (i, (empty, cap)) in internal_scratch_state(r).into_iter().enumerate() {
        assert!(empty && cap <= MAX_RETAINED_BIDI_SCRATCH, "scratch[{i}] empty={empty} cap={cap}");
    }
}

#[test]
fn scratch_buffers_clear_and_shrink_after_spike() {
    let mut spike = String::from("\u{2068}");
    spike.push_str(&"\u{2069}".repeat(4_500));
    spike.push_str(&"()".repeat(4_500));
    spike.push_str(&"\u{2067}א\u{2069}a".repeat(2_500));
    let mut r = BidiResolver::default();
    let expected = resolve_single_paragraph(&mut r, &spike, BaseDirection::Ltr);
    for (i, (_, cap)) in internal_scratch_state(&r).into_iter().enumerate() {
        assert!(cap > MAX_RETAINED_BIDI_SCRATCH, "scratch[{i}] did not spike: {cap}");
    }
    assert_eq!(resolve_str(&mut r, &spike, BaseDirection::Ltr), expected);
    assert_internal_scratch_capped(&r);
    assert_eq!(r.levels.len(), expected.len());
    r.clear();
    assert!(r.levels.is_empty() && r.levels.capacity() <= MAX_RETAINED_BIDI_SCRATCH);

    // Steady-state calls within `MAX_RETAINED_BIDI_SCRATCH` reuse `all_chars` in place.
    let warm = "א".repeat(100);
    assert_eq!(resolve_str(&mut r, &warm, BaseDirection::Auto).len(), 100);
    let (warm_cap, warm_ptr) = (r.all_chars.capacity(), r.all_chars.as_ptr());
    assert!(warm_cap >= 100 && warm_cap <= MAX_RETAINED_BIDI_SCRATCH);
    assert_eq!(resolve_str(&mut r, &warm, BaseDirection::Auto).len(), 100);
    assert_eq!((r.all_chars.capacity(), r.all_chars.as_ptr()), (warm_cap, warm_ptr));

    assert_eq!(resolve_str(&mut r, &"א\na\n".repeat(2_500), BaseDirection::Auto).len(), 10_000);
    assert_eq!(r.para_base_levels.len(), 5_000);
    assert_internal_scratch_capped(&r);
    r.clear();
    assert!(r.para_base_levels.is_empty() && r.para_base_levels.capacity() <= MAX_RETAINED_BIDI_SCRATCH);
    assert!(r.levels.is_empty() && r.levels.capacity() <= MAX_RETAINED_BIDI_SCRATCH);

    // Uniform-direction multi-paragraph spikes drop oversized empty `para_base_levels` immediately.
    assert_eq!(resolve_str(&mut r, &"א\nב\n".repeat(2_500), BaseDirection::Auto).len(), 10_000);
    assert!(r.para_base_levels.is_empty() && r.para_base_levels.capacity() <= MAX_RETAINED_BIDI_SCRATCH);

    // Oversized output `Vec`s swapped back by callers (such as `Analyzer`) shrink on next resolve.
    r.levels = Vec::with_capacity(8_192);
    r.para_base_levels = Vec::with_capacity(8_192);
    assert_eq!(resolve_str(&mut r, "א", BaseDirection::Auto), [1]);
    assert!(r.levels.capacity() <= MAX_RETAINED_BIDI_SCRATCH);
    assert!(r.para_base_levels.capacity() <= MAX_RETAINED_BIDI_SCRATCH);
}

#[test]
fn pure_ltr_paragraph_fast_path_matches_uax9_across_base_directions() {
    let mut fresh = BidiResolver::default();
    assert_eq!(resolve_str(&mut fresh, "hello (123) 456.78, [x]", BaseDirection::Auto), [0; 23]);
    assert_eq!((fresh.initial_types.capacity(), fresh.brackets.capacity(), fresh.para_levels_scratch.capacity()), (0, 0, 0));

    let mixed_long = format!("{}\nא", "hello (123) ".repeat(100));
    let mut r = BidiResolver::default();
    let long_levels = resolve_str(&mut r, &mixed_long, BaseDirection::Auto);
    assert_eq!(long_levels.len(), 1_202);
    assert!(long_levels[..1_201].iter().all(|&l| l == 0) && long_levels[1_201] == 1);
    assert_eq!(r.para_base_levels, [(0, BidiLevel::new(0)), (1_201, BidiLevel::new(1))]);
    assert_eq!(r.brackets.capacity(), 0);
    assert!(r.initial_types.capacity() < 100 && r.para_levels_scratch.capacity() < 100);

    let text = "א\nabc (123) \n\nב";
    assert_eq!(resolve_str(&mut r, text, BaseDirection::Auto), [1, 1, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 1]);
    assert_eq!(r.base_level(), BidiLevel::new(1));
    assert_eq!(r.para_base_levels, [(0, BidiLevel::new(1)), (2, BidiLevel::new(0)), (13, BidiLevel::new(0)), (14, BidiLevel::new(1))]);
    assert_eq!(resolve_str(&mut r, text, BaseDirection::Ltr), [1, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 1]);
    assert_eq!(r.base_level(), BidiLevel::new(0));
    assert!(r.para_base_levels.is_empty());
    assert_eq!(resolve_str(&mut r, text, BaseDirection::Rtl), [1, 1, 2, 2, 2, 2, 2, 2, 2, 2, 2, 1, 1, 1, 1]);
    assert_eq!(r.base_level(), BidiLevel::new(1));
    assert!(r.para_base_levels.is_empty());

    assert_eq!(resolve_str(&mut r, "abc 123", BaseDirection::Rtl), [2, 2, 2, 2, 2, 2, 2]);
    assert_eq!(resolve_str(&mut r, "123", BaseDirection::Rtl), [2, 2, 2]);
    assert_eq!(resolve_str(&mut r, "123", BaseDirection::Auto), [0, 0, 0]);
    assert_eq!(resolve_str(&mut r, "\u{0661}", BaseDirection::Auto), [2]);
    assert_eq!(resolve_str(&mut r, "\u{202E}abc\u{202C}", BaseDirection::Auto), [0, 1, 1, 1, 1]);
    assert_eq!(resolve_str(&mut r, "א\r\nabc\r\nב", BaseDirection::Auto), [1, 1, 1, 0, 0, 0, 0, 0, 1]);
    assert_eq!(r.para_base_levels, [(0, BidiLevel::new(1)), (3, BidiLevel::new(0)), (8, BidiLevel::new(1))]);
    assert_eq!(resolve_str(&mut r, "\u{202C}\u{2069}", BaseDirection::Auto), [0, 0]);
    assert!(resolve_str(&mut r, "", BaseDirection::Rtl).is_empty());
    assert_eq!(r.base_level(), BidiLevel::new(1));
    assert_internal_scratch_capped(&r);
}
