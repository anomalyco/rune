//! Arbitrary-precision integer offset subtraction for ICU `plural`/`selectordinal` `Arg::Decimal`
//! operands (e.g. `2.1234567890123456789012345678901234567890` with `offset:1`).

#![forbid(unsafe_code)]

use crate::Decimal;

/// Subtracts non-negative integer `offset` from the decimal string `text` with exact digit-level
/// arithmetic (no `i128` power-of-10 scaling overflow for any fractional digit count) while
/// preserving visible fractional digits and trailing zeros.
pub(super) fn subtract_decimal_offset(text: &str, offset: u64) -> Option<Decimal> {
    let trimmed = text.trim();
    let (mut neg, rest) = if let Some(r) = trimmed.strip_prefix('-') {
        (true, r)
    } else if let Some(r) = trimmed.strip_prefix('+') {
        (false, r)
    } else {
        (false, trimmed)
    };
    if rest.is_empty() || rest.contains(['e', 'E']) {
        return None;
    }
    let (int_str, frac_str) = rest.split_once('.').unwrap_or((rest, ""));
    if int_str.is_empty()
        || !int_str.bytes().all(|b| b.is_ascii_digit())
        || !frac_str.bytes().all(|b| b.is_ascii_digit())
    {
        return None;
    }

    let int_norm = trim_leading_zeros(int_str);
    let has_nonzero_frac = frac_str.bytes().any(|b| b != b'0');
    if int_norm == "0" && !has_nonzero_frac {
        neg = false;
    }
    let off_str = offset.to_string();

    let (out_neg, out_int, out_frac): (bool, String, String) = if neg {
        (true, add_decimal_digits(int_norm, &off_str), frac_str.to_owned())
    } else if cmp_decimal_digits(int_norm, &off_str) != core::cmp::Ordering::Less {
        (false, sub_decimal_digits(int_norm, &off_str), frac_str.to_owned())
    } else {
        let int_u64 = int_norm.parse::<u64>().ok()?;
        let diff_int = offset - int_u64;
        if !has_nonzero_frac {
            (true, diff_int.to_string(), frac_str.to_owned())
        } else {
            (true, (diff_int - 1).to_string(), ten_complement_digits(frac_str))
        }
    };

    let sign_prefix = if out_neg { "-" } else { "" };
    let rendered = if out_frac.is_empty() {
        format!("{sign_prefix}{out_int}")
    } else {
        format!("{sign_prefix}{out_int}.{out_frac}")
    };
    rendered.parse::<Decimal>().ok()
}

fn trim_leading_zeros(s: &str) -> &str {
    let trimmed = s.trim_start_matches('0');
    if trimmed.is_empty() { "0" } else { trimmed }
}

fn cmp_decimal_digits(a: &str, b: &str) -> core::cmp::Ordering {
    let a = trim_leading_zeros(a);
    let b = trim_leading_zeros(b);
    a.len().cmp(&b.len()).then_with(|| a.cmp(b))
}

fn add_decimal_digits(a: &str, b: &str) -> String {
    let (ab, bb) = (a.as_bytes(), b.as_bytes());
    let mut out = Vec::with_capacity(ab.len().max(bb.len()) + 1);
    let (mut i, mut j, mut carry) = (ab.len(), bb.len(), 0u8);
    while i > 0 || j > 0 || carry > 0 {
        let da = if i > 0 {
            i -= 1;
            ab[i] - b'0'
        } else {
            0
        };
        let db = if j > 0 {
            j -= 1;
            bb[j] - b'0'
        } else {
            0
        };
        let sum = da + db + carry;
        out.push(b'0' + (sum % 10));
        carry = sum / 10;
    }
    out.reverse();
    String::from_utf8(out).unwrap_or_default()
}

fn sub_decimal_digits(a: &str, b: &str) -> String {
    let (ab, bb) = (a.as_bytes(), b.as_bytes());
    let mut out = Vec::with_capacity(ab.len());
    let (mut i, mut j, mut borrow) = (ab.len(), bb.len(), 0i8);
    while i > 0 {
        i -= 1;
        let da = (ab[i] - b'0') as i8;
        let db = if j > 0 {
            j -= 1;
            (bb[j] - b'0') as i8
        } else {
            0
        };
        let mut diff = da - db - borrow;
        if diff < 0 {
            diff += 10;
            borrow = 1;
        } else {
            borrow = 0;
        }
        out.push(b'0' + diff as u8);
    }
    while out.len() > 1 && out.last() == Some(&b'0') {
        out.pop();
    }
    out.reverse();
    String::from_utf8(out).unwrap_or_default()
}

fn ten_complement_digits(frac: &str) -> String {
    let mut out = vec![b'0'; frac.len()];
    let mut seen_nonzero = false;
    for (idx, &b) in frac.as_bytes().iter().enumerate().rev() {
        let d = b - b'0';
        if !seen_nonzero {
            if d == 0 {
                out[idx] = b'0';
            } else {
                seen_nonzero = true;
                out[idx] = b'0' + (10 - d);
            }
        } else {
            out[idx] = b'0' + (9 - d);
        }
    }
    String::from_utf8(out).unwrap_or_default()
}