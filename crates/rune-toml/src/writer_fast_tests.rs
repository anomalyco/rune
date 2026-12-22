//! Unit tests for SWAR string escaping, bare-key checks, `DEC_DIGITS_LUT` integer formatting,
//! and single-buffer iterative section path traversal in `writer`.

use alloc::format;
use alloc::string::String;
use alloc::vec;
use alloc::vec::Vec;

use super::{
    DEC_DIGITS_LUT, escape_mask, format_kv_line, format_table_section, format_value, is_bare_key,
    non_bare_key_mask, to_string, try_to_string, write_i64, write_string,
};
use crate::lex::is_bare_key_byte;
use crate::parse;
use crate::value::Value;

fn expected_escaped(s: &str) -> String {
    let mut out = String::from("\"");
    for ch in s.chars() {
        match ch {
            '\u{0008}' => out.push_str("\\b"),
            '\t' => out.push_str("\\t"),
            '\n' => out.push_str("\\n"),
            '\u{000C}' => out.push_str("\\f"),
            '\r' => out.push_str("\\r"),
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            c if (c as u32) < 0x20 || c == '\u{007F}' => {
                out.push_str(&format!("\\u{:04X}", c as u32));
            }
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

#[test]
fn write_string_all_ascii_and_alignments() {
    let mut out = String::new();
    for b in 0u8..=0x7F {
        let ch = char::from(b);
        for pad in 0usize..=24 {
            let mut input = "a".repeat(pad);
            input.push(ch);
            input.push_str("tail");
            out.clear();
            write_string(&mut out, &input);
            assert_eq!(out, expected_escaped(&input), "byte={b:#04x} pad={pad}");
        }
    }
    assert_eq!(
        format_value(&Value::String(String::from("\x00\x08\t\n\x0C\r\"\\\x1F\x7F"))),
        "\"\\u0000\\b\\t\\n\\f\\r\\\"\\\\\\u001F\\u007F\""
    );
    assert_eq!(format_value(&Value::String(String::new())), "\"\"");
}

#[test]
fn write_string_multibyte_and_c1_controls_verbatim() {
    let mut c1 = String::new();
    for cp in 0x80u8..=0x9F {
        c1.push(char::from(cp));
    }
    let mut out = String::new();
    for pad in 0usize..=16 {
        let sample = format!("{}{c1}café日本語🦀", "x".repeat(pad));
        out.clear();
        write_string(&mut out, &sample);
        assert_eq!(out, format!("\"{sample}\""), "pad={pad}");
    }
    let mixed = Value::Table(vec![(
        String::from("msg"),
        Value::String(String::from("héllo\n世界\t\"ok\"\\🦀")),
    )]);
    let encoded = to_string(&mixed).unwrap();
    assert_eq!(encoded, "msg = \"héllo\\n世界\\t\\\"ok\\\"\\\\🦀\"\n");
    assert_eq!(parse(&encoded).unwrap(), mixed);
}

#[test]
fn swar_masks_are_carry_free_across_lanes() {
    for fill in [0x00u8, 0x1F, 0x20, 0x7F, 0x80, 0xFF] {
        for lane in 0usize..8 {
            for b in 0u8..=0xFF {
                let mut bytes = [fill; 8];
                bytes[lane] = b;
                let word = u64::from_le_bytes(bytes);
                let em = escape_mask(word);
                let bm = non_bare_key_mask(word);
                let want_esc = b < 0x20 || b == b'"' || b == b'\\' || b == 0x7F;
                let want_non_bare = !is_bare_key_byte(b);
                assert_eq!(((em >> (lane * 8)) & 0x80) != 0, want_esc);
                assert_eq!(((bm >> (lane * 8)) & 0x80) != 0, want_non_bare);
                assert_eq!(em & 0x7f7f_7f7f_7f7f_7f7f, 0);
                assert_eq!(bm & 0x7f7f_7f7f_7f7f_7f7f, 0);
            }
        }
    }
}

#[test]
fn is_bare_key_matches_byte_predicate_and_alignments() {
    assert!(!is_bare_key(""));
    for b in 0u8..=0x7F {
        let mut s = String::new();
        s.push(char::from(b));
        assert_eq!(is_bare_key(&s), is_bare_key_byte(b), "byte={b:#04x}");
    }
    for pad in 0usize..=24 {
        let valid = format!("{}Z_9-a", "k".repeat(pad));
        assert!(is_bare_key(&valid), "pad={pad}");
        for bad in [' ', '.', '"', '\\', '/', '@', '[', '`', '{', '\x00', '\x7F', 'é'] {
            let mut key = "k".repeat(pad);
            key.push(bad);
            assert!(!is_bare_key(&key), "pad={pad} bad={bad:?}");
        }
    }
}

#[test]
fn dec_digits_lut_and_write_i64_boundaries() {
    assert_eq!(DEC_DIGITS_LUT.len(), 200);
    for n in 0usize..100 {
        assert_eq!(DEC_DIGITS_LUT[n * 2], b'0' + (n / 10) as u8);
        assert_eq!(DEC_DIGITS_LUT[n * 2 + 1], b'0' + (n % 10) as u8);
    }

    let mut cases = vec![
        0i64,
        1,
        -1,
        9,
        10,
        99,
        100,
        999,
        1000,
        -9,
        -10,
        -99,
        -100,
        -999,
        -1000,
        i64::from(i32::MIN),
        i64::from(i32::MAX),
        i64::MIN,
        i64::MIN + 1,
        i64::MAX - 1,
        i64::MAX,
    ];
    for exp in 0u32..=18 {
        let p = 10i64.pow(exp);
        cases.extend([p - 1, p, p + 1, -(p - 1), -p, -(p + 1)]);
    }

    let mut buf = String::new();
    for n in cases {
        let want = format!("{n}");
        buf.clear();
        write_i64(&mut buf, n);
        assert_eq!(buf, want, "n={n}");
        assert_eq!(format_value(&Value::Integer(n)), want, "n={n}");
    }
}

#[test]
fn section_path_dfs_nested_aot_quoted_and_inline() {
    let doc = Value::Table(vec![
        (String::from("title"), Value::String(String::from("app"))),
        (
            String::from("inline_first"),
            Value::Table(vec![(String::from("z"), Value::Integer(-7))]),
        ),
        (String::from("flag"), Value::Bool(true)),
        (String::from("ratio"), Value::Float(1.5)),
        (String::from("empty_tbl"), Value::Table(Vec::new())),
        (String::from("empty_arr"), Value::Array(Vec::new())),
        (
            String::from("spaced key"),
            Value::Array(vec![
                Value::Integer(1),
                Value::String(String::from("a\"b")),
            ]),
        ),
        (
            String::from("only_child"),
            Value::Table(vec![(
                String::from("has.dot"),
                Value::Table(vec![(String::from("x"), Value::Integer(9))]),
            )]),
        ),
        (
            String::from("items"),
            Value::Array(vec![
                Value::Table(vec![
                    (String::from("name"), Value::String(String::from("one"))),
                    (
                        String::from("sub"),
                        Value::Table(vec![(String::from("v"), Value::Integer(10))]),
                    ),
                    (
                        String::from("tags"),
                        Value::Array(vec![
                            Value::Table(vec![(
                                String::from("k"),
                                Value::String(String::from("t1")),
                            )]),
                            Value::Table(Vec::new()),
                        ]),
                    ),
                ]),
                Value::Table(vec![(
                    String::from("name"),
                    Value::String(String::from("two")),
                )]),
            ]),
        ),
        (String::from("empty_sec"), Value::Table(Vec::new())),
        (
            String::from("a b\\c\nd\"e"),
            Value::Table(vec![(String::new(), Value::Integer(0))]),
        ),
    ]);

    let expected = concat!(
        "title = \"app\"\n",
        "inline_first = { z = -7 }\n",
        "flag = true\n",
        "ratio = 1.5\n",
        "empty_tbl = {}\n",
        "empty_arr = []\n",
        "\"spaced key\" = [1, \"a\\\"b\"]\n",
        "\n",
        "[only_child.\"has.dot\"]\n",
        "x = 9\n",
        "\n",
        "[[items]]\n",
        "name = \"one\"\n",
        "\n",
        "[items.sub]\n",
        "v = 10\n",
        "\n",
        "[[items.tags]]\n",
        "k = \"t1\"\n",
        "\n",
        "[[items.tags]]\n",
        "\n",
        "[[items]]\n",
        "name = \"two\"\n",
        "\n",
        "[empty_sec]\n",
        "\n",
        "[\"a b\\\\c\\nd\\\"e\"]\n",
        "\"\" = 0\n",
    );

    let written = try_to_string(&doc).unwrap();
    assert_eq!(written, expected);
    assert_eq!(parse(&written).unwrap(), doc);
    assert_eq!(try_to_string(&Value::Table(Vec::new())).unwrap(), "");
}

#[test]
fn deeply_nested_table_and_prefixed_helpers() {
    let mut node = Value::Table(vec![(String::from("leaf"), Value::Integer(42))]);
    for depth in (0usize..160).rev() {
        node = Value::Table(vec![(format!("k{depth}"), node)]);
    }
    let mut expected = String::from("[");
    for depth in 0usize..160 {
        if depth > 0 {
            expected.push('.');
        }
        expected.push_str(&format!("k{depth}"));
    }
    expected.push_str("]\nleaf = 42\n");
    assert_eq!(try_to_string(&node).unwrap(), expected);

    let entries = [
        (String::from("a"), Value::Integer(1)),
        (
            String::from("nested.key"),
            Value::Table(vec![(String::from("b"), Value::Bool(false))]),
        ),
        (String::from("sibling"), Value::Table(Vec::new())),
    ];
    let section = format_table_section(&["pkg", "my meta"], &entries, "\r\n");
    assert_eq!(
        section,
        "[pkg.\"my meta\"]\r\na = 1\r\n\r\n[pkg.\"my meta\".\"nested.key\"]\r\nb = false\r\n\r\n[pkg.\"my meta\".sibling]\r\n"
    );
    assert_eq!(
        format_kv_line(&["bare-key_1", "has space", ""], &Value::Integer(-99), "\n"),
        "bare-key_1.\"has space\".\"\" = -99\n"
    );
}
