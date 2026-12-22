#![forbid(unsafe_code)]

use crate::rest_hooks::{run_thread_rest_hooks, run_thread_trim_hooks};

use super::path::{
    PATH_CMD, PATH_LUT, PATH_VALID, PATH_WS, parse_fast_f32, read_path_number, validate_path_data,
};
use super::scratch::{
    ACTIVE_TRIM_BYTES, ACTIVE_TRIM_ENTRIES, MAX_RETAINED_BYTES, MAX_RETAINED_ENTRIES,
    SANITIZE_REST_EPOCH, SANITIZE_SCRATCH, SanitizeScratchGuard, release_sanitize_scratch,
    trim_sanitize_scratch,
};
use super::{SvgDiagnosticKind, SvgLimits, admit_icon_svg, check_control_bytes, sanitize_svg};

#[test]
fn path_lut_matches_reference_sets_and_error_precedence() {
    for b in 0..=255u8 {
        let is_cmd = b"MmLlHhVvCcSsQqTtAaZz".contains(&b);
        let is_valid = is_cmd || b"0123456789eE.+-, \t\r\n".contains(&b);
        let flags = PATH_LUT[b as usize];
        assert_eq!((flags & PATH_CMD) != 0, is_cmd, "cmd mismatch at 0x{b:02x}");
        assert_eq!((flags & PATH_VALID) != 0, is_valid, "valid mismatch at 0x{b:02x}");
        assert_eq!((flags & PATH_WS) != 0, b.is_ascii_whitespace(), "ws mismatch at 0x{b:02x}");
    }
    // Form feed (0x0c), disallowed ASCII, and non-ASCII fail before coordinate/command checks.
    for bad in ["M 0\x0c0", "M 999999 0 @", "L 0 0 @", "M 0 0 café"] {
        let err = validate_path_data(bad, &SvgLimits::DEFAULT_ICON).unwrap_err();
        assert_eq!(err.kind, SvgDiagnosticKind::InvalidValue, "bad={bad:?}");
        assert!(err.message.contains("invalid character"), "got {}", err.message);
    }
    assert_eq!(
        validate_path_data("  M 0 0 L 1 2 Z  ", &SvgLimits::DEFAULT_ICON).unwrap(),
        "M 0 0 L 1 2 Z"
    );
}

#[test]
fn swar_control_bytes_matches_scalar_at_every_lane_and_precedence() {
    for pad_len in 0..=17usize {
        let prefix = "a".repeat(pad_len);
        for b in 0..=0x7fu8 {
            let mut s = prefix.clone();
            s.push(b as char);
            s.push_str("zzzzzzzzz");
            let res = check_control_bytes(&s);
            if b == 0 {
                let err = res.unwrap_err();
                assert_eq!(err.kind, SvgDiagnosticKind::MalformedXml);
                assert_eq!(err.message, "SVG contains NUL byte");
            } else if b < 0x20 && !matches!(b, b'\t' | b'\n' | b'\r') {
                let err = res.unwrap_err();
                assert_eq!(err.kind, SvgDiagnosticKind::MalformedXml);
                assert_eq!(err.message, format!("SVG contains disallowed control byte 0x{b:02x}"));
            } else {
                assert!(res.is_ok(), "unexpected error for pad={pad_len} b=0x{b:02x}");
            }
        }
        // Allowed UTF-8 C1 controls (U+0080..=U+009F), BOM, ZWSP, and multibyte chars pass.
        let mut utf8 = prefix;
        for cp in 0x80u32..=0x9fu32 {
            utf8.push(char::from_u32(cp).unwrap());
        }
        utf8.push_str("\u{feff}\u{200b}café日本語😀\t\n\r\x7f");
        assert!(check_control_bytes(&utf8).is_ok());
    }
    // First offending byte wins even when preceded by allowed controls or followed by NUL.
    for (sample, needle) in [("\t\n\r\x01\x00", "0x01"), ("\t\x00\x01", "NUL"), ("abcdef\t\x1f", "0x1f"), ("abcdefg\r\x0b\x00", "0x0b"), ("12345678\n\x0c", "0x0c"), ("0123456\t\x00", "NUL")] {
        let err = check_control_bytes(sample).unwrap_err();
        assert_eq!(err.kind, SvgDiagnosticKind::MalformedXml);
        assert!(err.message.contains(needle), "sample={sample:?} got {}", err.message);
    }
    let title_ok = admit_icon_svg(
        "<svg viewBox=\"0 0 8 8\" aria-label=\"ok\x7f\"><title>\u{0085}\u{009f}é</title><path d=\"M0 0\"/></svg>",
    );
    assert!(title_ok.is_ok());
}

#[test]
fn fast_float_f64_and_f32_match_std_parse_bit_for_bit() {
    let cases = [
        "0", "-0", "+0", "0.0", "-0.0", "+0.0", ".5", "-.5", "+.5", "5.", "-5.", "0.", ".0",
        "1.e2", "1e0", "1e-4", "1e-400", "-1e-400", "1e39", "1e309", "0e999999999999",
        "-0.0e999999999999", "1e999999999999", "00000000000000000001.5", "1.5000000000000000000",
        "999999999999999", "999999999999999e22", "1000000000000000", "99999999999999999999",
        "16777215", "16777216", "1234567", "1234567e10", "1234567e-10", "1234567e11",
        "1234567e-11", "0.1", "0.2", "0.3", "0.016", "3.141592", "1.2345678", "1.234567e-7",
        "1e-22", "1e22", "1e-23", "1e23", "NaN", "Inf", "-inf", "infinity", "", ".", "-.", "+",
        "-", "1e", "1e+", "1e-", ".e2", "1.2.3", "1px", "1 2", "0e",
    ];
    for s in cases {
        if let Some(fast) = parse_fast_f32(s) {
            let std_val: f32 = s.parse().unwrap_or_else(|e| panic!("fast accepted {s:?}: {e}"));
            assert!(std_val.is_finite(), "fast accepted non-finite {s:?}");
            assert_eq!(fast.to_bits(), std_val.to_bits(), "f32 mismatch for {s:?}");
        }
        let std_f64 = s.parse::<f64>();
        let path_res = read_path_number(s);
        match (path_res, std_f64) {
            (Ok((v, pos)), Ok(expected)) if pos == s.len() => {
                assert!(expected.is_finite() && (expected as f32).is_finite());
                assert_eq!(v.to_bits(), expected.to_bits(), "f64 mismatch for {s:?}");
            }
            (Ok((v, pos)), _) => {
                let prefix = &s[..pos];
                let expected: f64 = prefix.parse().unwrap();
                assert_eq!(v.to_bits(), expected.to_bits(), "prefix f64 mismatch for {s:?}");
            }
            (Err(err), Ok(expected)) if (!expected.is_finite() || !(expected as f32).is_finite()) && s.bytes().any(|b| b.is_ascii_digit()) => {
                assert_eq!(err.kind, SvgDiagnosticKind::LimitExceeded, "s={s:?}");
            }
            (Err(err), _) => {
                assert!(
                    matches!(err.kind, SvgDiagnosticKind::InvalidValue | SvgDiagnosticKind::LimitExceeded),
                    "s={s:?} err={err:?}"
                );
            }
        }
    }
    let mut state = 0x9e37_79b9_7f4a_7c15u64;
    let mut next_u64 = || {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        state
    };
    for _ in 0..400 {
        let neg = (next_u64() & 1) == 1;
        let digits_len = 1 + (next_u64() % 16) as usize;
        let mut s = String::new();
        if neg { s.push('-'); }
        let dot_pos = (next_u64() % (digits_len as u64 + 2)) as usize;
        for j in 0..digits_len {
            if j == dot_pos { s.push('.'); }
            s.push((b'0' + (next_u64() % 10) as u8) as char);
        }
        if dot_pos == digits_len { s.push('.'); }
        if (next_u64() & 3) == 0 {
            let exp = (next_u64() % 51) as i32 - 25;
            s.push('e');
            s.push_str(&exp.to_string());
        }
        if let Some(fast) = parse_fast_f32(&s) {
            let expected: f32 = s.parse().unwrap();
            assert_eq!(fast.to_bits(), expected.to_bits(), "rand f32 {s:?}");
        }
        let expected: f64 = s.parse().unwrap();
        let res = read_path_number(&s);
        if expected.is_finite() && (expected as f32).is_finite() {
            let (got, pos) = res.unwrap_or_else(|e| panic!("rand f64 {s:?}: {e:?}"));
            assert_eq!(pos, s.len());
            assert_eq!(got.to_bits(), expected.to_bits(), "rand f64 {s:?}");
        } else {
            assert_eq!(res.unwrap_err().kind, SvgDiagnosticKind::LimitExceeded);
        }
    }
}

#[test]
fn sanitize_svg_preserves_output_limits_and_security_rejections() {
    let rich = "\u{feff}<?xml version=\"1.0\" encoding=\"utf-8\"?><!-- ok -->\
        <svg viewBox=\"0 0 20 10\" preserveAspectRatio=\"xMidYMid meet\" data-x=\"a&amp;b\" aria-label=\"x&lt;y\">\
        <title>Hi &amp; bye</title><desc>d</desc>\
        <g transform=\"translate(1 2) rotate(45)\" opacity=\"0.5\">\
        <rect x=\"0\" y=\"0\" width=\"20\" height=\"10\" display=\"none\" fill=\"white\" style=\"display: inline; fill: black\"/>\
        <circle cx=\"12\" cy=\"12\" r=\"5\" fill=\"rgb(16,32,48)\" stroke=\"rgba(1,2,3,1)\" stroke-dasharray=\"1, 2.5\" paint-order=\"stroke fill\"/>\
        <polyline points=\"0,0 1-2 .5 5. 4 5\" fill=\"transparent\"/>\
        <path d=\"M0 0L10 10H12V-2C1 2 3 4 5 6S7 8 9 10Q1 1 2 2T4 4a5 5 0 015 5l.5.5 1e-2 0z\"/>\
        <animate attributeName=\"stroke-dasharray\" values=\"1 2;3,4\" dur=\"500ms\" keyTimes=\"0;1\" calcMode=\"spline\" keySplines=\"0.25 0.1 0.25 1\" repeatCount=\"indefinite\"/>\
        <animateTransform attributeName=\"transform\" type=\"rotate\" from=\"0 12 12\" to=\"360 12 12\" dur=\"2s\"/>\
        <set attributeName=\"opacity\" to=\"1\" dur=\"indefinite\"/>\
        </g></svg>";
    let out = admit_icon_svg(rich).unwrap();
    assert_eq!(out.view, 20.0);
    assert!(out.animated);
    assert!(out.is_color);
    assert!(out.body.starts_with(r#"<g transform="translate(0 5)">"#));
    assert!(out.body.contains(r##"<rect x="0" y="0" width="20" height="10" fill="#000000"/>"##));
    assert!(out.body.contains(r##"fill="#102030" stroke="#010203ff" stroke-dasharray="1 2.5" paint-order="stroke fill""##));
    assert!(out.body.contains(r#"<polyline points="0 0 1 -2 0.5 5 4 5" fill="none"/>"#));
    assert!(out.body.contains(r#"values="1 2;3 4" dur="0.5s""#));
    assert!(out.body.ends_with("</g>"));

    let nest = |n| format!("<svg viewBox=\"0 0 8 8\">{}<path d=\"M0 0\"/>{}</svg>", "<g>".repeat(n), "</g>".repeat(n));
    assert!(admit_icon_svg(&nest(15)).is_ok());
    assert_eq!(admit_icon_svg(&nest(16)).unwrap_err().kind, SvgDiagnosticKind::LimitExceeded);

    // 100+ attributes rejected at default 32, accepted when raised.
    let many_attrs: String = (0..105).map(|i| format!(" data-a{i}=\"1\"")).collect();
    let many_doc = format!("<svg viewBox=\"0 0 8 8\"{many_attrs}><path d=\"M0 0\"/></svg>");
    assert_eq!(admit_icon_svg(&many_doc).unwrap_err().kind, SvgDiagnosticKind::LimitExceeded);
    let wide = SvgLimits { max_attrs_per_tag: 128, ..SvgLimits::DEFAULT_ICON };
    assert!(sanitize_svg(&many_doc, &wide).is_ok());

    // Security rejections, malformed prologs, entities, CSS escapes, and size caps.
    let huge = format!("<svg viewBox=\"0 0 8 8\"><path d=\"M0 0\" data-p=\"{}\"/></svg>", "x".repeat(SvgLimits::MAX_SVG_BYTES));
    let rejected: [(&str, SvgDiagnosticKind); 22] = [
        ("", SvgDiagnosticKind::Empty),
        (&huge, SvgDiagnosticKind::LimitExceeded),
        ("<svg viewBox=\"0 0 8 8\"><script/></svg>", SvgDiagnosticKind::DisallowedElement),
        ("<svg viewBox=\"0 0 8 8\"><svg:script/></svg>", SvgDiagnosticKind::DisallowedElement),
        ("<svg viewBox=\"0 0 8 8\"><foreignObject/></svg>", SvgDiagnosticKind::DisallowedElement),
        ("<svg viewBox=\"0 0 8 8\"><path d=\"M0 0\" onload=\"x\"/></svg>", SvgDiagnosticKind::DisallowedAttribute),
        ("<svg viewBox=\"0 0 8 8\"><path d=\"M0 0\" ONCLICK=\"x\"/></svg>", SvgDiagnosticKind::DisallowedAttribute),
        ("<svg viewBox=\"0 0 8 8\"><path d=\"M0 0\" xlink:href=\"#x\"/></svg>", SvgDiagnosticKind::DisallowedAttribute),
        ("<svg viewBox=\"0 0 8 8\"><path d=\"M0 0\" aria-label=\"javascript:x\"/></svg>", SvgDiagnosticKind::DisallowedReference),
        ("<svg viewBox=\"0 0 8 8\"><path d=\"M0 0\" aria-label=\"java\tscript:x\"/></svg>", SvgDiagnosticKind::DisallowedReference),
        ("<svg viewBox=\"0 0 8 8\"><path d=\"M0 0\" aria-label=\"u r l ( #x )\"/></svg>", SvgDiagnosticKind::DisallowedReference),
        ("<svg viewBox=\"0 0 8 8\"><path d=\"M0 0\" aria-label=\"data:text/html,x\"/></svg>", SvgDiagnosticKind::DisallowedReference),
        ("<svg viewBox=\"0 0 8 8\"><path d=\"M0 0\" aria-label=\"@import x\"/></svg>", SvgDiagnosticKind::DisallowedReference),
        ("<svg viewBox=\"0 0 8 8\"><path d=\"M0 0\" aria-label=\"expression(1)\"/></svg>", SvgDiagnosticKind::DisallowedReference),
        ("<!DOCTYPE svg><svg viewBox=\"0 0 8 8\"><path d=\"M0 0\"/></svg>", SvgDiagnosticKind::DisallowedProlog),
        ("<!ENTITY x \"y\"><svg viewBox=\"0 0 8 8\"><path d=\"M0 0\"/></svg>", SvgDiagnosticKind::DisallowedProlog),
        ("<![CDATA[x]]><svg viewBox=\"0 0 8 8\"><path d=\"M0 0\"/></svg>", SvgDiagnosticKind::DisallowedProlog),
        ("<?xml-stylesheet href=\"a\"?><svg viewBox=\"0 0 8 8\"><path d=\"M0 0\"/></svg>", SvgDiagnosticKind::DisallowedProlog),
        ("<!-- a--b --><svg viewBox=\"0 0 8 8\"><path d=\"M0 0\"/></svg>", SvgDiagnosticKind::MalformedXml),
        ("<svg viewBox=\"0 0 8 8\"><path d=\"M0 0\" aria-label=\"&#x6a;\"/></svg>", SvgDiagnosticKind::DisallowedEntity),
        ("<svg viewBox=\"0 0 8 8\"><path d=\"M0 0\" aria-label=\"&#0;\"/></svg>", SvgDiagnosticKind::DisallowedEntity),
        ("<svg viewBox=\"0 0 8 8\"><path d=\"M0 0\" style=\"fill: \\62 lack\"/></svg>", SvgDiagnosticKind::DisallowedCssProperty),
    ];
    for (doc, want) in rejected {
        assert_eq!(admit_icon_svg(doc).unwrap_err().kind, want, "doc={doc:?}");
    }
    // SWAR forbidden-ref prefilter catches '(', ':', '@' at every 8-byte lane.
    for pad in 0..=24usize {
        for payload in ["url(x)", "javascript:1", "@import"] {
            let doc = format!("<svg viewBox=\"0 0 8 8\"><path d=\"M0 0\" aria-label=\"{}{payload}\"/></svg>", "a".repeat(pad));
            assert_eq!(admit_icon_svg(&doc).unwrap_err().kind, SvgDiagnosticKind::DisallowedReference);
        }
    }
}

fn parked_buf_ptr() -> Option<*const u8> {
    SANITIZE_SCRATCH.with(|c| c.borrow().as_ref().map(|s| s.out_attrs.buf_ptr()))
}

#[test]
fn tls_warm_reuse_caps_small_retention_and_rest_drop() {
    release_sanitize_scratch();
    let sample = "<svg viewBox=\"0 0 24 24\" preserveAspectRatio=\"xMidYMid\"><path d=\"M0 0L12 12\" data-x=\"a&amp;b\" transform=\"translate(1 2)\"/></svg>";
    assert!(admit_icon_svg(sample).is_ok());
    let first_ptrs = SANITIZE_SCRATCH.with(|c| {
        let borrow = c.borrow();
        let s = borrow.as_ref().expect("scratch parked after sanitize");
        assert!(s.raw_attrs.decoded.is_empty());
        assert!(s.out_attrs.is_empty());
        assert!(s.stack.is_empty());
        assert!(s.work.nums.is_empty());
        (s.out_attrs.buf_ptr(), s.stack.as_ptr(), s.work.nums.as_ptr(), s.raw_attrs.decoded.as_ptr())
    });
    assert!(admit_icon_svg(sample).is_ok());
    let second_ptrs = SANITIZE_SCRATCH.with(|c| {
        let borrow = c.borrow();
        let s = borrow.as_ref().unwrap();
        (s.out_attrs.buf_ptr(), s.stack.as_ptr(), s.work.nums.as_ptr(), s.raw_attrs.decoded.as_ptr())
    });
    assert_eq!(first_ptrs, second_ptrs, "warm sanitize must reuse parked buffers");

    // Small buffers survive active trim with exact capacity and pointer.
    release_sanitize_scratch();
    let small_ptr = {
        let mut g = SanitizeScratchGuard::checkout();
        g.scratch.out_attrs.reserve_for_test(4, 64);
        g.scratch.work.nums.reserve(4);
        g.scratch.out_attrs.buf_ptr()
    };
    run_thread_trim_hooks();
    SANITIZE_SCRATCH.with(|c| {
        let borrow = c.borrow();
        let s = borrow.as_ref().expect("small scratch retained after trim");
        assert_eq!(s.out_attrs.buf_ptr(), small_ptr);
        assert!(s.out_attrs.capacities().1 >= 64 && s.out_attrs.capacities().1 <= ACTIVE_TRIM_BYTES);
    });

    // Oversized buffers are capped on normal drop, then capped further on trim, then dropped on rest.
    {
        let mut g = SanitizeScratchGuard::checkout();
        g.scratch.out_attrs.reserve_for_test(MAX_RETAINED_ENTRIES * 2, MAX_RETAINED_BYTES * 2);
        g.scratch.raw_attrs.entries.reserve(MAX_RETAINED_ENTRIES * 2);
        g.scratch.raw_attrs.decoded.reserve(MAX_RETAINED_BYTES * 2);
        g.scratch.stack.reserve(MAX_RETAINED_ENTRIES * 2);
        g.scratch.work.nums.reserve(MAX_RETAINED_ENTRIES * 2);
        g.scratch.work.compact.reserve(MAX_RETAINED_BYTES * 2);
        g.scratch.work.lower.reserve(MAX_RETAINED_BYTES * 2);
    }
    SANITIZE_SCRATCH.with(|c| {
        if let Some(s) = c.borrow().as_ref() {
            assert!(s.out_attrs.capacities().0 <= MAX_RETAINED_ENTRIES);
            assert!(s.out_attrs.capacities().1 <= MAX_RETAINED_BYTES);
            assert!(s.raw_attrs.entries.capacity() <= MAX_RETAINED_ENTRIES);
            assert!(s.raw_attrs.decoded.capacity() <= MAX_RETAINED_BYTES);
            assert!(s.stack.capacity() <= MAX_RETAINED_ENTRIES);
            assert!(s.work.nums.capacity() <= MAX_RETAINED_ENTRIES);
            assert!(s.work.compact.capacity() <= MAX_RETAINED_BYTES);
            assert!(s.work.lower.capacity() <= MAX_RETAINED_BYTES);
        }
    });
    run_thread_trim_hooks();
    SANITIZE_SCRATCH.with(|c| {
        if let Some(s) = c.borrow().as_ref() {
            assert!(s.out_attrs.capacities().0 <= ACTIVE_TRIM_ENTRIES);
            assert!(s.out_attrs.capacities().1 <= ACTIVE_TRIM_BYTES);
            assert!(s.raw_attrs.decoded.capacity() <= ACTIVE_TRIM_BYTES);
            assert!(s.work.compact.capacity() <= ACTIVE_TRIM_BYTES);
        }
    });
    run_thread_rest_hooks();
    assert!(parked_buf_ptr().is_none(), "rest hook must drop parked scratch to None");
}

#[test]
fn tls_epoch_reentrancy_and_borrow_contention() {
    for hook in [release_sanitize_scratch as fn(), trim_sanitize_scratch as fn()] {
        // Order 1: take(A) -> hook -> take(B) -> drop(A) -> drop(B).
        release_sanitize_scratch();
        let mut a = SanitizeScratchGuard::checkout();
        a.scratch.out_attrs.reserve_for_test(1, 32);
        let before = SANITIZE_REST_EPOCH.with(|e| e.get());
        hook();
        assert_ne!(SANITIZE_REST_EPOCH.with(|e| e.get()), before);
        let mut b = SanitizeScratchGuard::checkout();
        b.scratch.out_attrs.reserve_for_test(1, 128);
        let ptr_b = b.scratch.out_attrs.buf_ptr();
        drop(a);
        assert!(parked_buf_ptr().is_none(), "stale guard A must not repopulate TLS");
        drop(b);
        assert_eq!(parked_buf_ptr(), Some(ptr_b));

        // Order 2: take(A) -> hook -> take(B) -> drop(B) -> drop(A).
        release_sanitize_scratch();
        let mut a = SanitizeScratchGuard::checkout();
        a.scratch.out_attrs.reserve_for_test(1, 32);
        hook();
        let mut b = SanitizeScratchGuard::checkout();
        b.scratch.out_attrs.reserve_for_test(1, 128);
        let ptr_b = b.scratch.out_attrs.buf_ptr();
        drop(b);
        drop(a);
        assert_eq!(parked_buf_ptr(), Some(ptr_b));
    }

    // Re-entrancy and outer borrow contention fall back without panicking.
    release_sanitize_scratch();
    let ptr_0 = {
        let mut g = SanitizeScratchGuard::checkout();
        g.scratch.out_attrs.reserve_for_test(1, 48);
        g.scratch.out_attrs.buf_ptr()
    };
    let g1 = SanitizeScratchGuard::checkout();
    assert_eq!(g1.scratch.out_attrs.buf_ptr(), ptr_0);
    let mut g2 = SanitizeScratchGuard::checkout();
    g2.scratch.out_attrs.reserve_for_test(1, 64);
    let ptr_2 = g2.scratch.out_attrs.buf_ptr();
    assert_ne!(ptr_2, ptr_0);
    drop(g2);
    drop(g1);
    assert_eq!(parked_buf_ptr(), Some(ptr_2));

    SANITIZE_SCRATCH.with(|cell| {
        let borrow = cell.borrow_mut();
        assert!(admit_icon_svg("<svg viewBox=\"0 0 8 8\"><path d=\"M0 0\"/></svg>").is_ok());
        let mut g = SanitizeScratchGuard::checkout();
        g.scratch.out_attrs.reserve_for_test(1, 96);
        drop(g);
        trim_sanitize_scratch();
        release_sanitize_scratch();
        drop(borrow);
    });
    assert_eq!(parked_buf_ptr(), Some(ptr_2));
    release_sanitize_scratch();
}

#[cfg(panic = "unwind")]
#[test]
fn tls_unwind_discards_checked_out_scratch() {
    release_sanitize_scratch();
    let res = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let mut g = SanitizeScratchGuard::checkout();
        g.scratch.out_attrs.push("d", "M0 0");
        panic!("intentional unwind");
    }));
    assert!(res.is_err());
    assert!(parked_buf_ptr().is_none());
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn tls_is_isolated_across_threads() {
    release_sanitize_scratch();
    let ptr_main = {
        let mut g = SanitizeScratchGuard::checkout();
        g.scratch.out_attrs.reserve_for_test(1, 64);
        g.scratch.out_attrs.buf_ptr()
    };
    let handle = std::thread::spawn(|| {
        assert!(parked_buf_ptr().is_none());
        assert!(admit_icon_svg("<svg viewBox=\"0 0 8 8\"><path d=\"M0 0\"/></svg>").is_ok());
        assert!(parked_buf_ptr().is_some());
        release_sanitize_scratch();
        assert!(parked_buf_ptr().is_none());
    });
    handle.join().unwrap();
    assert_eq!(parked_buf_ptr(), Some(ptr_main));
    release_sanitize_scratch();
}
