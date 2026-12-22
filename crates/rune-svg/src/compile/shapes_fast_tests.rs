//! Bit-exact parity and edge-case tests for [`NumCursor::next_f32`] and streaming [`build_poly`].

use crate::path_stroke::{PathBuf, PathBuilder, Verb};

use super::num::{POW10_EXACT, scale_fast_f32};
use super::{MAX_POLY_RESERVE, NumCursor, build_poly, parse_number_list};

fn legacy_skip_sep(b: &[u8], i: &mut usize) {
    while *i < b.len() && (b[*i].is_ascii_whitespace() || b[*i] == b',') {
        *i += 1;
    }
}

/// Reference `NumCursor::next_f32` matching the prior two-pass `str::parse::<f32>()` scanner.
fn legacy_next_f32(s: &str, i: &mut usize) -> Option<f32> {
    let b = s.as_bytes();
    legacy_skip_sep(b, i);
    let start = *i;
    if *i >= b.len() {
        return None;
    }
    if matches!(b[*i], b'+' | b'-') {
        *i += 1;
    }
    let mut has_digits = false;
    while *i < b.len() && b[*i].is_ascii_digit() {
        has_digits = true;
        *i += 1;
    }
    if *i < b.len() && b[*i] == b'.' {
        *i += 1;
        while *i < b.len() && b[*i].is_ascii_digit() {
            has_digits = true;
            *i += 1;
        }
    }
    if !has_digits {
        *i = start;
        return None;
    }
    if *i < b.len() && matches!(b[*i], b'e' | b'E') {
        let exp_pos = *i;
        *i += 1;
        if *i < b.len() && matches!(b[*i], b'+' | b'-') {
            *i += 1;
        }
        let dstart = *i;
        while *i < b.len() && b[*i].is_ascii_digit() {
            *i += 1;
        }
        if *i == dstart {
            *i = exp_pos;
        }
    }
    let v: f32 = s[start..*i].parse().ok()?;
    if !v.is_finite() {
        *i = start;
        return None;
    }
    Some(v)
}

/// Reference `build_poly` collecting into an intermediate `Vec<f32>`.
fn legacy_build_poly(points: &str, close: bool) -> Option<PathBuf> {
    let mut nums = Vec::new();
    let mut i = 0_usize;
    while let Some(v) = legacy_next_f32(points, &mut i) {
        nums.push(v);
    }
    if nums.len() < 4 {
        return None;
    }
    let mut pb = PathBuilder::new();
    let pairs = nums.len() / 2;
    pb.move_to(nums[0], nums[1]);
    for idx in 1..pairs {
        pb.line_to(nums[idx * 2], nums[idx * 2 + 1]);
    }
    if close {
        pb.close();
    }
    pb.finish()
}

fn assert_stream_parity(input: &str) {
    let mut cur = NumCursor::new(input);
    let mut ref_i = 0_usize;
    let mut step = 0_usize;
    loop {
        let got = cur.next_f32();
        let want = legacy_next_f32(input, &mut ref_i);
        assert_eq!(
            got.map(f32::to_bits),
            want.map(f32::to_bits),
            "step {step} value mismatch for {input:?} (got={got:?}, want={want:?})"
        );
        assert_eq!(
            cur.remaining(),
            input.len() - ref_i,
            "step {step} cursor mismatch for {input:?}"
        );
        if got.is_none() {
            break;
        }
        step += 1;
    }
}

fn assert_poly_parity(points: &str) {
    for close in [false, true] {
        let got = build_poly(points, close);
        let want = legacy_build_poly(points, close);
        match (got.as_ref(), want.as_ref()) {
            (None, None) => {}
            (Some(g), Some(w)) => {
                assert_eq!(g.verbs(), w.verbs(), "verbs mismatch for {points:?} close={close}");
                assert_eq!(
                    g.points().len(),
                    w.points().len(),
                    "point count mismatch for {points:?} close={close}"
                );
                for (idx, (&gp, &wp)) in g.points().iter().zip(w.points().iter()).enumerate() {
                    assert_eq!(
                        (gp.x.to_bits(), gp.y.to_bits()),
                        (wp.x.to_bits(), wp.y.to_bits()),
                        "point {idx} mismatch for {points:?} close={close}"
                    );
                }
            }
            (g, w) => panic!("presence mismatch for {points:?} close={close}: got={g:?} want={w:?}"),
        }
    }
}

#[test]
fn pow10_table_exactness_bounds() {
    assert_eq!(POW10_EXACT.len(), 23);
    assert_eq!(POW10_EXACT[0].to_bits(), 1.0_f64.to_bits());
    for k in 1..POW10_EXACT.len() {
        assert_eq!(
            POW10_EXACT[k].to_bits(),
            (POW10_EXACT[k - 1] * 10.0_f64).to_bits(),
            "POW10_EXACT[{k}]"
        );
    }
    for (k, &v) in POW10_EXACT.iter().enumerate().take(11) {
        assert_eq!(f64::from(v as f32).to_bits(), v.to_bits(), "f32 exact 1e{k}");
    }
    assert_ne!(f64::from(POW10_EXACT[11] as f32).to_bits(), POW10_EXACT[11].to_bits());
}

#[test]
fn double_rounding_guard_and_adjacent_midpoints() {
    // Low 29 bits == 0x1000_0000: naive `f64 -> f32` rounds the wrong way by 1 ULP.
    let traps: [(&str, u64, i32, u32); 4] = [
        ("797910024630255e-20", 797_910_024_630_255_u64, -20_i32, 0x3705_ddf9_u32),
        ("567154198884964e-15", 567_154_198_884_964_u64, -15_i32, 0x3f11_3105_u32),
        ("764869945195657e10", 764_869_945_195_657_u64, 10_i32, 0x68ca_759b_u32),
        ("845207077571805e20", 845_207_077_571_805_u64, 20_i32, 0x7982_398b_u32),
    ];
    for &(tok, mantissa, exp10, exact_bits) in &traps {
        assert_eq!(scale_fast_f32(mantissa, exp10), None, "guard must reject {tok}");
        let mut cur = NumCursor::new(tok);
        assert_eq!(cur.next_f32().map(f32::to_bits), Some(exact_bits), "{tok}");
        assert_eq!(cur.remaining(), 0);
        let parsed = tok.parse::<f32>().ok().map(f32::to_bits);
        assert_eq!(parsed, Some(exact_bits), "std parse {tok}");

        let neg_tok = format!("-{tok}");
        let mut ncur = NumCursor::new(&neg_tok);
        assert_eq!(ncur.next_f32().map(f32::to_bits), Some(exact_bits | 0x8000_0000_u32), "{neg_tok}");
    }

    // Safety-margin neighbors: 0x0FFF_FFFF and 0x1000_0001 must defer; ±2 take the fast path.
    assert_eq!(scale_fast_f32(941_023_792_222_495_u64, -22_i32), None);
    assert_eq!(scale_fast_f32(65_861_527_343_003_u64, -22_i32), None);
    assert_eq!(
        scale_fast_f32(561_817_525_834_840_u64, -22_i32).map(f32::to_bits),
        Some(0x3371_4c7d_u32)
    );
    assert_eq!(
        scale_fast_f32(524_747_978_403_184_u64, -22_i32).map(f32::to_bits),
        Some(0x3361_60a7_u32)
    );
    assert_eq!(scale_fast_f32(1_u64, i32::MIN), None);
    assert_eq!(scale_fast_f32(1_u64, i32::MAX), None);
    assert_eq!(scale_fast_f32(1_u64, -23_i32), None);
    assert_eq!(scale_fast_f32(1_u64, 23_i32), None);
    for tok in [
        "941023792222495e-22",
        "65861527343003e-22",
        "561817525834840e-22",
        "524747978403184e-22",
        "1.0000000596046448",
        "1.000000059604644775390625",
    ] {
        assert_stream_parity(tok);
    }
}

#[test]
fn next_f32_edge_cases_and_malformed_inputs() {
    let cases = [
        "",
        "   ,,, \t\n\r\x0c ",
        "0",
        "+0",
        "-0",
        "-0.0",
        "-000.000",
        "-0e0",
        "-0e99999999999999999999",
        "0e99999999999999999999",
        "-0e-99999999999999999999",
        "00000000000000000001",
        "0.000000000000000001",
        "0.000000000000000000000000000001e30",
        "1e+000000000000000002",
        "0.1",
        "0.2",
        "0.3",
        ".5",
        "+.5",
        "-.5",
        "1.",
        "-1.",
        "42",
        "-42",
        "16777215",
        "16777215.0",
        "16777216.0",
        "16777217.0",
        "16777218.0",
        "16777219.0",
        "123456789012345",
        "1234567890123456",
        "12345678901234567",
        "1000000000000000e-15",
        "1e-10",
        "1e10",
        "1e-11",
        "1e11",
        "1e-22",
        "1e22",
        "1e-23",
        "1e23",
        "999999999999999e22",
        "1000000000000000e22",
        "1.4e-45",
        "7e-46",
        "-1e-46",
        "1.1754942106924411e-38",
        "1.1754943508222875e-38",
        "3.4028234e38",
        "3.4028235677973366e38",
        "3.4028235677973367e38",
        "1e39",
        "-1e39",
        "1e100000000",
        "1e999999999",
        "1e1000000000",
        "1e-999",
        "-1e-999",
        "1.2.3",
        "1-2",
        ".5-.5",
        "1e2.5",
        "1e-3E+4",
        ".",
        "+",
        "-",
        "+.",
        "-.",
        ".e1",
        "1e",
        "1e+",
        "1e-",
        "1ea",
        "1e+a",
        "1e++5",
        "NaN",
        "inf",
        "Infinity",
        "  ,  +.abc",
        "1.0,1e999",
        "1\u{00e9}",
    ];
    for &input in &cases {
        assert_stream_parity(input);
    }

    assert_eq!(NumCursor::new("-0").next_f32().map(f32::to_bits), Some(0x8000_0000_u32));
    assert_eq!(NumCursor::new("+0").next_f32().map(f32::to_bits), Some(0x0000_0000_u32));
    let mut c = NumCursor::new("  1e+xyz");
    assert_eq!(c.next_f32().map(f32::to_bits), Some(1.0_f32.to_bits()));
    assert_eq!(c.peek(), Some(b'e'));
    assert_eq!(c.next_f32(), None);
    assert_eq!(c.peek(), Some(b'e'));

    let mut ov = NumCursor::new("  1e999");
    assert_eq!(ov.next_f32(), None);
    assert_eq!(ov.peek(), Some(b'1'));
}

#[test]
fn next_f32_prng_parity() {
    let mut state = 0x9e37_79b9_7f4a_7c15_u64;
    let mut next_u64 = || -> u64 {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        state
    };
    let mut buf = String::with_capacity(64);
    for _ in 0..2000_usize {
        buf.clear();
        if next_u64() & 1 == 1 {
            buf.push(if next_u64() & 3 == 0 { '+' } else { '-' });
        }
        let lead = (next_u64() % 4) as usize;
        for _ in 0..lead {
            buf.push('0');
        }
        let n_int = (next_u64() % 18) as usize;
        for _ in 0..n_int {
            buf.push(char::from(b'0' + (next_u64() % 10) as u8));
        }
        if next_u64() % 3 != 0 || (lead == 0 && n_int == 0) {
            buf.push('.');
            let n_frac = (next_u64() % 18) as usize + usize::from(lead == 0 && n_int == 0);
            for _ in 0..n_frac {
                buf.push(char::from(b'0' + (next_u64() % 10) as u8));
            }
        }
        if next_u64() % 2 == 0 {
            buf.push(if next_u64() & 1 == 0 { 'e' } else { 'E' });
            let s = next_u64() % 3;
            if s == 1 {
                buf.push('+');
            } else if s == 2 {
                buf.push('-');
            }
            let exp = next_u64() % 48;
            buf.push_str(&exp.to_string());
        }
        assert_stream_parity(&buf);
    }
}

#[test]
fn build_poly_parity_and_reserve_cap() {
    let cases = [
        "",
        "   ,,, ",
        "10",
        "10,20",
        "10,20,30",
        "10,20,30,40",
        "10,20,30,40,50",
        "-0.0 +0.0 .5 -.5",
        "1-2-3-4-5-6",
        ".1.2.3.4.5.6",
        "1e2.5,3e-1+4",
        " \t\n\r\x0c,1,,2, 3\t4\n5\r6 ",
        "1 2 3 4 1e999 5 6",
        "1 2 1e999 3 4",
        "-3e38 0 3e38 0",
        "1 2 3 4 abc 5 6",
        "1 2 3 4 1e+",
        "1 2 3 4 5 6 7 8 9",
    ];
    for &points in &cases {
        assert_poly_parity(points);
    }

    assert!(build_poly("10,20", false).is_none());
    assert!(build_poly("10,20", true).is_none());
    let open = build_poly("1,2,3,4,5", false);
    assert_eq!(open.as_ref().map(PathBuf::verbs), Some(&[Verb::Move, Verb::Line][..]));
    let closed = build_poly("1,2,3,4,5", true);
    assert_eq!(closed.as_ref().map(PathBuf::verbs), Some(&[Verb::Move, Verb::Line, Verb::Close][..]));
    assert_eq!(parse_number_list("1.2.3-4").len(), 3);

    // Valid polyline strictly larger than `MAX_POLY_RESERVE` must preserve every pair.
    let count = MAX_POLY_RESERVE + 17;
    let mut big = String::with_capacity(count * 10);
    for k in 0..count {
        if k > 0 {
            big.push(' ');
        }
        big.push_str(&k.to_string());
        big.push(',');
        big.push_str(&(k * 2).to_string());
    }
    let path = build_poly(&big, true).expect("large polygon should build");
    assert_eq!(path.points().len(), count);
    assert_eq!(path.verbs().len(), count + 1);
    assert_eq!(path.verbs().last().copied(), Some(Verb::Close));
    assert_eq!(path.points()[count - 1].x.to_bits(), ((count - 1) as f32).to_bits());
    assert_eq!(path.points()[count - 1].y.to_bits(), (((count - 1) * 2) as f32).to_bits());

    // Huge trailing padding must not trigger an unbounded speculative `PathBuilder::reserve`.
    let mut padded = String::from("1,2,3,4,");
    padded.push_str(&" ".repeat(200_000));
    let small = build_poly(&padded, false).expect("padded polyline should build");
    assert_eq!(small.points().len(), 2);
    assert!(small.points.capacity() <= MAX_POLY_RESERVE * 2);
    assert!(small.verbs.capacity() <= MAX_POLY_RESERVE * 2);
}

#[test]
fn huge_exponent_matches_std_parse() {
    let mut s = String::with_capacity(700_009);
    s.push_str("0.");
    s.extend(std::iter::repeat_n('0', 699_999));
    s.push_str("1e700000");
    assert_eq!(NumCursor::new(&s).next_f32().map(f32::to_bits), s.parse::<f32>().ok().map(f32::to_bits));
}
