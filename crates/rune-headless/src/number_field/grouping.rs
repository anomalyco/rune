//! Grouping-separator sanitization, space-like equivalence, integer digit grouping, and
//! separator-aware integer-part validation shared by [`super::NumberFieldSpec`],
//! [`super::FixedDecimalCodec`], [`super::Int64Codec`], and [`super::Uint64Codec`].

/// Sanitizes an optional grouping separator, rejecting ASCII digits, signs (`+`, `-`), and
/// control characters while preserving space-like grouping separators (`' '`, `'\u{00A0}'`,
/// `'\u{202F}'`, `'\u{2009}'`) and punctuation (`','`, `'.'`, `'\''`, `'\u{2019}'`, `'_'`).
pub(super) const fn sanitize_grouping_separator(sep: Option<char>) -> Option<char> {
    match sep {
        Some(c)
            if !c.is_ascii_digit()
                && !c.is_ascii_control()
                && !matches!(c, '+' | '-' | '\u{0080}'..='\u{009F}') =>
        {
            Some(c)
        }
        _ => None,
    }
}

/// Resolves the active grouping separator, suppressing it if it collides with `decimal`.
pub(super) const fn effective_grouping(group: Option<char>, decimal: char) -> Option<char> {
    match sanitize_grouping_separator(group) {
        Some(g) if g != decimal => Some(g),
        _ => None,
    }
}

/// Whether `c` is a space-like thousands grouping separator (`' '`, NBSP, NNBSP, thin space).
pub(super) const fn is_space_grouping(c: char) -> bool {
    matches!(c, ' ' | '\u{00A0}' | '\u{202F}' | '\u{2009}')
}

/// Whether `c` matches the configured grouping separator `group`, treating space-like separators
/// (`' '`, `'\u{00A0}'`, `'\u{202F}'`, `'\u{2009}'`) and apostrophe-like separators (`'\''`,
/// `'\u{2019}'`) interchangeably during user input.
pub(super) const fn matches_grouping(c: char, group: char) -> bool {
    c == group
        || (is_space_grouping(group) && is_space_grouping(c))
        || (matches!(group, '\'' | '\u{2019}') && matches!(c, '\'' | '\u{2019}'))
}

/// Whether `c` acts as a decimal separator given the primary separator `sep`, optional alternate
/// separator `alt`, and effective grouping separator `group`.
///
/// The fallback `'.'` decimal is preserved for backwards compatibility unless `group == Some('.')`
/// (as in `de-DE`, where `'.'` is the thousands grouping separator and `','` is the decimal).
pub(super) const fn is_decimal_sep(
    c: char,
    sep: char,
    alt: Option<char>,
    group: Option<char>,
) -> bool {
    if c == sep {
        return true;
    }
    if c == '.' && !matches!(group, Some('.')) {
        return true;
    }
    matches!(alt, Some(a) if c == a && !matches!(group, Some(g) if g == a))
}

/// Whether `s` consists of exactly one decimal separator character.
pub(super) fn is_single_decimal_sep(
    s: &str,
    sep: char,
    alt: Option<char>,
    group: Option<char>,
) -> bool {
    let mut chars = s.chars();
    matches!((chars.next(), chars.next()), (Some(c), None) if is_decimal_sep(c, sep, alt, group))
}

/// Result of validating and stripping grouping characters from an integer digit sequence.
pub(super) enum GroupedInt {
    /// Valid sequence of ASCII digits (possibly empty when `allow_empty` is `true`).
    Digits(String),
    /// One or more valid digits ending with a trailing grouping character (for example `"1."` in
    /// `de-DE` or `"1,"` in `en-US`), treated as an in-progress intermediate draft while typing.
    TrailingGroup,
    /// Invalid characters, leading grouping separator, or consecutive grouping separators.
    Invalid,
}

/// Trims leading whitespace and trailing control whitespace while preserving a trailing
/// space-like grouping character (such as `' '`, `'\u{00A0}'`, or `'\u{202F}'`) when `group`
/// is space-like, so live input like `"1\u{202F}"` stays `Intermediate`.
pub(super) fn trim_for_draft(raw: &str, group: Option<char>) -> &str {
    let start = raw.trim_start();
    if let Some(g) = group
        && is_space_grouping(g)
    {
        let no_ctrl = start.trim_end_matches(['\r', '\n', '\t']);
        if no_ctrl
            .chars()
            .last()
            .is_some_and(|c| matches_grouping(c, g))
        {
            return no_ctrl;
        }
    }
    start.trim_end()
}

/// Validates and strips grouping characters from `int_part` using permissive group widths.
pub(super) fn strip_grouping_int(
    int_part: &str,
    group: Option<char>,
    allow_empty: bool,
) -> GroupedInt {
    strip_grouping_int_opt(int_part, group, allow_empty, false, false)
}

/// Validates and strips grouping characters from `int_part`.
///
/// When `strict` is `true` and at least one grouping separator appears, enforces 3-digit thousands
/// grouping (leading group `1..=3` digits, interior groups exactly `3` digits, and trailing group
/// exactly `3` digits). When `allow_incomplete_last` is also `true` (live typing before a decimal
/// separator), a `1..=2` digit final group after a valid separator returns
/// [`GroupedInt::TrailingGroup`] so the draft stays intermediate until finalized.
pub(super) fn strip_grouping_int_opt(
    int_part: &str,
    group: Option<char>,
    allow_empty: bool,
    strict: bool,
    allow_incomplete_last: bool,
) -> GroupedInt {
    if int_part.is_empty() {
        return if allow_empty {
            GroupedInt::Digits(String::new())
        } else {
            GroupedInt::Invalid
        };
    }
    let Some(g) = group else {
        return if int_part.bytes().all(|b| b.is_ascii_digit()) {
            GroupedInt::Digits(int_part.to_owned())
        } else {
            GroupedInt::Invalid
        };
    };

    let mut digits = String::with_capacity(int_part.len());
    let mut prev_group = false;
    let mut group_seps: usize = 0;
    let mut cur_len: usize = 0;
    for ch in int_part.chars() {
        if ch.is_ascii_digit() {
            digits.push(ch);
            cur_len += 1;
            prev_group = false;
            if strict && group_seps > 0 && cur_len > 3 {
                return GroupedInt::Invalid;
            }
        } else if matches_grouping(ch, g) {
            if digits.is_empty() || prev_group {
                return GroupedInt::Invalid;
            }
            if strict && ((group_seps == 0 && cur_len > 3) || (group_seps > 0 && cur_len != 3)) {
                return GroupedInt::Invalid;
            }
            group_seps += 1;
            cur_len = 0;
            prev_group = true;
        } else {
            return GroupedInt::Invalid;
        }
    }
    if prev_group {
        GroupedInt::TrailingGroup
    } else if strict && group_seps > 0 && cur_len != 3 {
        if allow_incomplete_last && cur_len < 3 {
            GroupedInt::TrailingGroup
        } else {
            GroupedInt::Invalid
        }
    } else {
        GroupedInt::Digits(digits)
    }
}

/// Inserts `group` every three integer digits from the right when `group` is `Some` and the
/// unsigned integer portion has more than 3 ASCII digits. Preserves any leading `'-'` or `'+'`.
pub(super) fn format_grouped_digits(signed_digits: &str, group: Option<char>) -> String {
    let Some(g) = sanitize_grouping_separator(group) else {
        return signed_digits.to_owned();
    };
    let (sign, digits) = if let Some(rest) = signed_digits.strip_prefix('-') {
        ("-", rest)
    } else if let Some(rest) = signed_digits.strip_prefix('+') {
        ("+", rest)
    } else {
        ("", signed_digits)
    };
    if digits.len() <= 3 || !digits.bytes().all(|b| b.is_ascii_digit()) {
        return signed_digits.to_owned();
    }
    let group_count = (digits.len() - 1) / 3;
    let mut out = String::with_capacity(sign.len() + digits.len() + group_count * g.len_utf8());
    out.push_str(sign);
    let first_len = digits.len() % 3;
    let mut idx = if first_len == 0 { 3 } else { first_len };
    out.push_str(&digits[..idx]);
    while idx < digits.len() {
        out.push(g);
        out.push_str(&digits[idx..idx + 3]);
        idx += 3;
    }
    out
}

/// Formats a plain ASCII decimal string (using `'.'` as decimal separator) with localized decimal
/// and optional thousands-grouping separators.
pub(super) fn format_grouped_number(
    plain_ascii: &str,
    decimal: char,
    group: Option<char>,
) -> String {
    let eff_group = effective_grouping(group, decimal);
    if plain_ascii.contains(['e', 'E']) {
        if decimal != '.' && plain_ascii.contains('.') {
            let mut buf = [0u8; 4];
            return plain_ascii.replace('.', decimal.encode_utf8(&mut buf));
        }
        return plain_ascii.to_owned();
    }
    match plain_ascii.split_once('.') {
        Some((int_part, frac)) => {
            let mut out = format_grouped_digits(int_part, eff_group);
            out.push(decimal);
            out.push_str(frac);
            out
        }
        None => format_grouped_digits(plain_ascii, eff_group),
    }
}
