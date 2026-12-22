use std::borrow::Cow;

use super::esm::has_standalone_esm_keyword;
use super::super::transform;
use super::{
    contains_esm_keyword, find_byte, find_export_default_end, find_last_keyword, is_ident_continue,
    needs_asi_semicolon, prop_access, skip_ascii_ident_continue, skip_ascii_ws, skip_block_comment,
    skip_ws_and_comments, write_js_string_literal,
};

fn assert_borrowed_js(src: &str) {
    let out = transform("init.js", src).expect("plain JS transform should succeed");
    assert!(
        matches!(out, Cow::Borrowed(_)),
        "expected Cow::Borrowed for {src:?}"
    );
    assert_eq!(out.as_ref(), src, "expected unchanged output for {src:?}");
}

fn scalar_write_js_string(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 2);
    out.push('"');
    for ch in s.chars() {
        match ch {
            '\\' => out.push_str("\\\\"),
            '"' => out.push_str("\\\""),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            '\u{2028}' => out.push_str("\\u2028"),
            '\u{2029}' => out.push_str("\\u2029"),
            other => out.push(other),
        }
    }
    out.push('"');
    out
}

fn scalar_skip_ws_and_comments(b: &[u8], mut i: usize, limit: usize) -> usize {
    let end = limit.min(b.len());
    while i < end {
        if b[i].is_ascii_whitespace() {
            i += 1;
        } else if i + 1 < end && b[i] == b'/' && b[i + 1] == b'/' {
            i += 2;
            while i < end && b[i] != b'\n' {
                i += 1;
            }
        } else if i + 1 < end && b[i] == b'/' && b[i + 1] == b'*' {
            i += 2;
            while i + 1 < end && !(b[i] == b'*' && b[i + 1] == b'/') {
                i += 1;
            }
            i = (i + 2).min(end);
        } else {
            break;
        }
    }
    i
}

#[test]
fn prefilter_handles_empty_and_lengths_up_to_65() {
    assert!(!has_standalone_esm_keyword(""));
    assert!(!contains_esm_keyword(""));
    assert_borrowed_js("");

    for len in 0usize..=65 {
        let spaces = " ".repeat(len);
        assert!(!has_standalone_esm_keyword(&spaces), "len={len}");
        assert!(!contains_esm_keyword(&spaces), "len={len}");

        // Fill with `p` and `q` (`'p' ^ 1`) to exercise every SWAR lane and adjacent-byte carry.
        let mut dense = String::with_capacity(len);
        for idx in 0..len {
            dense.push(if idx % 2 == 0 { 'p' } else { 'q' });
        }
        assert!(!has_standalone_esm_keyword(&dense), "dense len={len}");
        assert!(!contains_esm_keyword(&dense), "dense len={len}");
    }
}

#[test]
fn prefilter_finds_keywords_at_every_offset_0_to_64() {
    for kw in ["import", "export"] {
        for offset in 0usize..=64 {
            let at_end = format!("{}{kw}", " ".repeat(offset));
            assert!(
                has_standalone_esm_keyword(&at_end),
                "missing {kw} at offset={offset} (end)"
            );
            assert!(
                contains_esm_keyword(&at_end),
                "contains_esm_keyword missed {kw} at offset={offset} (end)"
            );

            let with_tail = format!("{}{kw}       ", ";".repeat(offset));
            assert!(
                has_standalone_esm_keyword(&with_tail),
                "missing {kw} at offset={offset} (with tail)"
            );

            // Preceded by a `p`-heavy identifier separated by `;` so earlier `p` hits continue.
            let prefix = if offset == 0 {
                String::new()
            } else {
                format!("{};", "p".repeat(offset - 1))
            };
            let after_p = format!("{prefix}{kw}");
            assert!(
                has_standalone_esm_keyword(&after_p),
                "missing {kw} after p-prefix offset={offset}"
            );

            // Embedded inside an identifier at every offset must be rejected.
            let prefixed = format!("{}a{kw}", " ".repeat(offset));
            assert!(
                !has_standalone_esm_keyword(&prefixed),
                "false positive a{kw} at offset={offset}"
            );
            let suffixed = format!("{}{kw}s", " ".repeat(offset));
            assert!(
                !has_standalone_esm_keyword(&suffixed),
                "false positive {kw}s at offset={offset}"
            );
        }
    }
}

#[test]
fn prefilter_accepts_all_standalone_esm_and_unicode_ws_forms() {
    let syntax_forms = [
        "import\"x\"",
        "import'x'",
        "import{a}",
        "import*as a",
        "import.meta",
        "import(x)",
        "export{a}",
        "export*from",
        "export default",
        "export async function",
        ";export{a}",
        "/*c*/import\"x\"",
        "//\nimport\"x\"",
        "\u{FEFF}export default 1;",
        "\u{00A0}import\"x\";",
        "// c\u{2028}export default 1;",
        "export\u{00A0}default 1;",
        "export\u{2029}default 1;",
        "export\u{FEFF}default 1;",
        "export\u{3000}const x = 1;",
        "const x = 1;\r\nexport default x;",
        "const x = 1;// c\rimport\"x\";",
    ];
    for src in syntax_forms {
        assert!(has_standalone_esm_keyword(src), "prefilter missed {src:?}");
        assert!(contains_esm_keyword(src), "contains missed {src:?}");
    }

    let valid_esm = [
        "import\"x\";",
        "import'x';",
        "import{a}from'x';",
        "import*as a from'x';",
        "const a=1;export{a};",
        "export*from'x';",
        "export default 1;",
        "export async function f(){}",
        "const a=1;;export{a};",
        "/*c*/import\"x\";",
        "\u{FEFF}export default 1;",
        "export\u{00A0}default 1;",
    ];
    for src in valid_esm {
        let out = transform("init.js", src).expect("valid ESM should lower");
        assert!(matches!(out, Cow::Owned(_)), "expected rewrite for {src:?}");
    }
}

#[test]
fn prefilter_rejects_commonjs_and_adjacent_identifier_forms() {
    let non_standalone = [
        "module.exports = {};",
        "exports.a = 1;",
        "exports[k] = 2;",
        "Object.defineProperty(exports, \"a\", { value: 1 });",
        "const imported = 1;",
        "const reexport = 2;",
        "const my_import = 3;",
        "const $export = 4;",
        "const export$ = 5;",
        "const export2 = 6;",
        "const import_1 = 7;",
        "const exportDefault = 8;",
        "const importMeta = 9;",
        "const a1import = 10;",
        "const pimport = 11;",
        "const exportp = 12;",
        "const export\u{00E9} = 13;",
        "const \u{00E9}import = 14;",
        "const x = \"module.exports imported reexport\";",
        // CJS containing an ambiguous `}` + `/re/` bypasses both `scan_js` and Oxc.
        "module.exports = 1; function f() {} /re/;",
    ];
    for src in non_standalone {
        assert!(
            !has_standalone_esm_keyword(src),
            "prefilter should reject {src:?}"
        );
        assert!(!contains_esm_keyword(src), "contains should reject {src:?}");
        assert_borrowed_js(src);
    }

    let mixed = "module.exports = {};\nexport default 1;";
    assert!(has_standalone_esm_keyword(mixed));
    assert!(contains_esm_keyword(mixed));

    // Aligns `module.exports` with other non-ESM `.js` files: neither enters Oxc for incidental
    // ASI semicolon insertion after `return` when an ambiguous `}` + `/re/` is present.
    for src in [
        "const x = 1; function f(){return\n(1)} /re/;",
        "module.exports = 1; function f(){return\n(1)} /re/;",
    ] {
        assert!(!has_standalone_esm_keyword(src), "src={src:?}");
        assert!(!contains_esm_keyword(src), "src={src:?}");
        assert_borrowed_js(src);
    }
    // Malformed numeric-prefixed keyword is rejected as non-standalone; VM rejects it later.
    assert!(!has_standalone_esm_keyword("1import"));
    assert!(!contains_esm_keyword("1import"));
}

#[test]
fn standalone_keywords_in_literals_and_comments_stay_borrowed() {
    let inert_cases = [
        "const s = \"import x from 'y'\";",
        "const s = 'export default 1';",
        "const s = \"escaped \\\" export default 1 \\\\\\\"\";",
        "const s = 'line1 \\\\'; const t = 'import\"x\"';",
        "const s = \"cont \\\r\n import x\";",
        "const s = \"dash — euro € import x\";",
        "const t = `prefix $ $$ import { a } from 'b' ${\"export\"}`;",
        "const t = `escaped \\` export default 1 \\${import}`;",
        "const t = `multi\r\nline\rexport const x = 1`;",
        "// import x from 'y'\nconst a = 1;",
        "// euro € dash — export default 1\rconst a = 1;",
        "/* export default 1 **** import 'x' */ const a = 1;",
        "/*** * ** export default 1 ***/ const a = 1;",
        "const r = /import\\/(?:[export\\/\\]])/gi;",
        "const r = /euro € dash — export default 1/;",
        "const o = { import: 1, export: 2 };",
        "const v = obj.import + obj.export;",
        "const s = `${import('x')}`;",
    ];
    for src in inert_cases {
        assert!(has_standalone_esm_keyword(src), "prefilter missed {src:?}");
        assert!(!contains_esm_keyword(src), "contains false pos for {src:?}");
        assert_borrowed_js(src);
    }

    let active_after_literals = [
        "const s = \"a \\\"b\\\\\"; export default 1;",
        "const s = 'unterminated\nimport\"x\";",
        "const s = \"unterminated\rexport{a};",
        "const r = /[\\]]/g; export default 1;",
        "const r = /\\—/g; import\"x\";",
        "const r = /abc\u{2028}def/; export default 1;",
        "const r = /unclosed; export default 1;",
        "// comment with —\u{2028}import\"x\";",
        "// comment with €\u{2029}export default 1;",
        "/* closed * ** * */ export default 1;",
        "const t = `a $b \\` c ${1}`; export default 1;",
    ];
    for src in active_after_literals {
        assert!(has_standalone_esm_keyword(src), "prefilter missed {src:?}");
        assert!(contains_esm_keyword(src), "contains missed {src:?}");
    }
}

#[test]
fn huge_inputs_match_prefilter_and_scanner_contracts() {
    let pad = "a".repeat(256);
    let cjs = format!("const x = \"{pad}\";\nmodule.exports = {{ x, imported: 1 }};\n");
    assert!(!has_standalone_esm_keyword(&cjs));
    assert!(!contains_esm_keyword(&cjs));
    assert_borrowed_js(&cjs);

    let stars = "*".repeat(1024);
    let block = format!("/*{stars} export default 1 {stars}*/ const ok = 1;");
    assert!(has_standalone_esm_keyword(&block));
    assert!(!contains_esm_keyword(&block));
    assert_borrowed_js(&block);

    let long_line = format!("// {pad}{pad}{pad}\u{2028}export default 1;");
    assert!(has_standalone_esm_keyword(&long_line));
    assert!(contains_esm_keyword(&long_line));

    let long_tpl = format!("const t = `{pad}$ {pad} export default 1`;");
    assert!(has_standalone_esm_keyword(&long_tpl));
    assert!(!contains_esm_keyword(&long_tpl));
    assert_borrowed_js(&long_tpl);

    let long_regex = format!("const r = /{pad}[{pad}/\\]]{pad} import/g;");
    assert!(has_standalone_esm_keyword(&long_regex));
    assert!(!contains_esm_keyword(&long_regex));
    assert_borrowed_js(&long_regex);

    let ws_run = " ".repeat(512) + "\t\n\x0C\r" + &" ".repeat(512) + "x";
    assert_eq!(skip_ascii_ws(ws_run.as_bytes(), 0, ws_run.len()), 1028);
    assert_eq!(skip_ws_and_comments(ws_run.as_bytes(), 0, ws_run.len()), 1028);

    let long_ident = format!("_{pad}$99!");
    assert_eq!(skip_ascii_ident_continue(long_ident.as_bytes(), 0), 260);
    assert_eq!(prop_access(&long_ident[..260]), format!(".{}", &long_ident[..260]));
}

#[test]
fn swar_helpers_match_scalar_references_across_boundaries() {
    let ws_samples: [&[u8]; 15] = [
        b"",
        b" ",
        b" x",
        b"  x",
        b"        x",
        b"         x",
        b"  \t\n\x0C\r  \x0Bx",
        b"  // line without nl",
        b"  // line\rwithout nl",
        b"  // line\n  /* blk * ** */  ok",
        b"/* unterminated",
        b"/*",
        b"*",
        b"*/x",
        b"        /*0123456789*/        z",
    ];
    for sample in ws_samples {
        for limit in 0..=sample.len() + 2 {
            for start in 0..=sample.len() {
                assert_eq!(
                    skip_ws_and_comments(sample, start, limit),
                    scalar_skip_ws_and_comments(sample, start, limit),
                    "sample={sample:?} start={start} limit={limit}"
                );
                let end = limit.min(sample.len());
                let want_ws = if start >= end {
                    start
                } else {
                    start
                        + sample[start..end]
                            .iter()
                            .take_while(|&&c| c.is_ascii_whitespace())
                            .count()
                };
                assert_eq!(skip_ascii_ws(sample, start, limit), want_ws);
                let mut want_blk = start;
                while want_blk + 1 < end
                    && !(sample[want_blk] == b'*' && sample[want_blk + 1] == b'/')
                {
                    want_blk += 1;
                }
                assert_eq!(
                    skip_block_comment(sample, start, limit),
                    (want_blk + 2).min(end)
                );
            }
        }
        assert_eq!(
            find_byte(sample, b'*'),
            sample.iter().position(|&b| b == b'*')
        );
    }

    // Check ASCII ident scanning across every byte value 0..=255 at every chunk lane.
    for lane in 0usize..=16 {
        let mut buf = vec![b'a'; lane + 1];
        for byte in 0u8..=255 {
            buf[lane] = byte;
            let want = if is_ident_continue(byte) {
                lane + 1
            } else {
                lane
            };
            assert_eq!(
                skip_ascii_ident_continue(&buf, 0),
                want,
                "lane={lane} byte={byte}"
            );
        }
    }

    // Check JS string escaping across offsets including `0xE2` straddling 8-byte boundaries.
    let needles = ["\\", "\"", "\n", "\r", "\t", "\u{2028}", "\u{2029}", "—", "€", "🚀"];
    for offset in 0usize..=18 {
        let pad = "x".repeat(offset);
        for needle in needles {
            let input = format!("{pad}{needle}{pad}");
            let mut got = String::new();
            write_js_string_literal(&input, &mut got);
            assert_eq!(got, scalar_write_js_string(&input), "input={input:?}");
        }
    }

    assert!(needs_asi_semicolon("const a = 1  // c\n  (foo)()", 11));
    assert!(!needs_asi_semicolon("const a = 1  /* c */  (foo)()", 11));
    assert_eq!(find_export_default_end("  export /* c */ default  x", 0, 27), 24);
    assert_eq!(find_last_keyword("const a = x as /* as */ as T", 0, 28, "as"), Some(24));
    assert_eq!(prop_access("not-ident\u{2028}"), "[\"not-ident\\u2028\"]");
}
