//! Clean-room RFC 3492 Punycode encoder and decoder with checked arithmetic.

use alloc::string::String;
use alloc::vec::Vec;

const BASE: u32 = 36;
const TMIN: u32 = 1;
const TMAX: u32 = 26;
const SKEW: u32 = 38;
const DAMP: u32 = 700;
const INITIAL_BIAS: u32 = 72;
const INITIAL_N: u32 = 0x80;
const DELIMITER: u8 = b'-';

/// Bias adaptation function (RFC 3492 §6.1).
#[inline]
fn adapt(mut delta: u32, numpoints: u32, first_time: bool) -> u32 {
    delta = if first_time { delta / DAMP } else { delta / 2 };
    delta += delta / numpoints;
    let mut k = 0u32;
    while delta > ((BASE - TMIN) * TMAX) / 2 {
        delta /= BASE - TMIN;
        k += BASE;
    }
    k + ((BASE - TMIN + 1) * delta) / (delta + SKEW)
}

#[inline]
const fn encode_digit(digit: u32) -> u8 {
    if digit < 26 {
        b'a' + digit as u8
    } else {
        b'0' + (digit - 26) as u8
    }
}

#[inline]
const fn decode_digit(byte: u8) -> Option<u32> {
    match byte {
        b'a'..=b'z' => Some((byte - b'a') as u32),
        b'A'..=b'Z' => Some((byte - b'A') as u32),
        b'0'..=b'9' => Some((byte - b'0') as u32 + 26),
        _ => None,
    }
}

/// Encodes a Unicode label into lowercase Punycode (without the `xn--` prefix), appending to `out`.
///
/// Returns `Err(())` on `u32` arithmetic overflow.
pub(super) fn encode_into(input: &str, out: &mut String) -> Result<(), ()> {
    let mut basic_count = 0u32;
    let mut total_len = 0u32;
    for ch in input.chars() {
        total_len = total_len.checked_add(1).ok_or(())?;
        if ch.is_ascii() {
            out.push(ch);
            basic_count += 1;
        }
    }
    if basic_count > 0 {
        out.push(DELIMITER as char);
    }

    let mut n = INITIAL_N;
    let mut delta = 0u32;
    let mut bias = INITIAL_BIAS;
    let mut handled = basic_count;

    while handled < total_len {
        let mut min_cp = u32::MAX;
        for ch in input.chars() {
            let cp = ch as u32;
            if cp >= n && cp < min_cp {
                min_cp = cp;
            }
        }
        let next_handled = handled.checked_add(1).ok_or(())?;
        let step = (min_cp - n).checked_mul(next_handled).ok_or(())?;
        delta = delta.checked_add(step).ok_or(())?;
        n = min_cp;

        for ch in input.chars() {
            let cp = ch as u32;
            if cp < n {
                delta = delta.checked_add(1).ok_or(())?;
            } else if cp == n {
                let mut q = delta;
                let mut k = BASE;
                loop {
                    let t = k.saturating_sub(bias).clamp(TMIN, TMAX);
                    if q < t {
                        break;
                    }
                    let rem = (q - t) % (BASE - t);
                    out.push(encode_digit(t + rem) as char);
                    q = (q - t) / (BASE - t);
                    k = k.checked_add(BASE).ok_or(())?;
                }
                out.push(encode_digit(q) as char);
                let numpoints = handled.checked_add(1).ok_or(())?;
                bias = adapt(delta, numpoints, handled == basic_count);
                delta = 0;
                handled = numpoints;
            }
        }
        delta = delta.checked_add(1).ok_or(())?;
        n = n.checked_add(1).ok_or(())?;
    }
    Ok(())
}

/// Decodes a Punycode string (without the `xn--` prefix) into a UTF-8 `String`.
///
/// Rejects non-ASCII basic bytes, a non-canonical leading delimiter with zero basic code points
/// (such as `"-9ca"`), invalid base-36 digits, truncated deltas, `u32` overflow, and invalid
/// Unicode scalar values (surrogates or `> U+10FFFF`).
pub(super) fn decode(input: &str) -> Result<String, ()> {
    let bytes = input.as_bytes();
    let (basic, extended) = match bytes.iter().rposition(|&b| b == DELIMITER) {
        Some(0) => return Err(()),
        Some(pos) => (&bytes[..pos], &bytes[pos + 1..]),
        None => (&[][..], bytes),
    };

    // Every basic byte and every extended scalar consumes at least one input byte.
    let mut output = Vec::with_capacity(bytes.len());
    for &b in basic {
        if !b.is_ascii() {
            return Err(());
        }
        output.push(b as char);
    }

    let mut n = INITIAL_N;
    let mut i = 0u32;
    let mut bias = INITIAL_BIAS;
    let mut iter = extended.iter().copied();

    while let Some(first) = iter.next() {
        let old_i = i;
        let mut w = 1u32;
        let mut k = BASE;
        let mut byte = first;
        loop {
            let digit = decode_digit(byte).ok_or(())?;
            let add = digit.checked_mul(w).ok_or(())?;
            i = i.checked_add(add).ok_or(())?;
            let t = k.saturating_sub(bias).clamp(TMIN, TMAX);
            if digit < t {
                break;
            }
            w = w.checked_mul(BASE - t).ok_or(())?;
            k = k.checked_add(BASE).ok_or(())?;
            byte = iter.next().ok_or(())?;
        }
        let out_len = u32::try_from(output.len())
            .map_err(|_| ())?
            .checked_add(1)
            .ok_or(())?;
        bias = adapt(i - old_i, out_len, old_i == 0);
        n = n.checked_add(i / out_len).ok_or(())?;
        i %= out_len;
        let ch = char::from_u32(n).ok_or(())?;
        output.insert(i as usize, ch);
        i += 1;
    }

    Ok(output.into_iter().collect())
}
