//! Parity, alignment, numeric-literal, and TLS scratch-pool tests for the WGSL lexer.

#![forbid(unsafe_code)]

use super::{
    BYTE_CLASS, CLS_DIGIT, CLS_DOT_STOP, CLS_HEX, CLS_IDENT_CONT, CLS_IDENT_START,
    MAX_RETAINED_CAP, RAW_TOKEN_POOL, RawToken, RawTokenGuard, SINGLE_CHAR_TOKEN, Span, Token,
    TokenKind, tokenize, tokenize_raw_into, tokenize_raw_pooled,
};
use crate::ast::{Expr, Literal, Stmt, TemplateArg, TypeExpr};
use crate::parser::{parse_decimal_u64_fast, parse_module};

fn clear_pool() {
    let old = RAW_TOKEN_POOL.with(|cell| cell.borrow_mut().take());
    drop(old);
}

fn guard_cap(guard: &RawTokenGuard) -> usize {
    guard.buf.as_ref().map_or(0, Vec::capacity)
}

fn assert_parity(source: &str) -> Vec<(TokenKind, &str, Span)> {
    let owned = tokenize(source).unwrap_or_else(|e| panic!("tokenize failed for {source:?}: {e}"));
    let mut raw = Vec::new();
    // Seed with stale token to confirm `tokenize_raw_into` clears `out`.
    raw.push(RawToken { kind: TokenKind::Tilde, span: Span { start: 99, end: 99, line: 9, col: 9 } });
    tokenize_raw_into(source, &mut raw)
        .unwrap_or_else(|e| panic!("tokenize_raw_into failed for {source:?}: {e}"));
    assert_eq!(owned.len(), raw.len(), "token count mismatch for {source:?}");
    let mut summary = Vec::with_capacity(owned.len());
    for (tok, rt) in owned.iter().zip(raw.iter()) {
        assert_eq!(tok.kind, rt.kind, "kind mismatch for {source:?}");
        assert_eq!(tok.span, rt.span, "span mismatch for {source:?}");
        assert_eq!(tok.text, &source[rt.span.start..rt.span.end], "slice mismatch for {source:?}");
        summary.push((tok.kind, tok.text, tok.span));
    }
    let last = raw.last().expect("stream ends with Eof");
    assert_eq!(last.kind, TokenKind::Eof);
    assert_eq!((last.span.start, last.span.end), (source.len(), source.len()));
    summary
}

#[test]
fn raw_token_layout_is_smaller_than_token() {
    assert!(std::mem::size_of::<RawToken>() < std::mem::size_of::<Token<'static>>());
    assert_eq!(std::mem::size_of::<Option<TokenKind>>(), 1);
    #[cfg(target_pointer_width = "64")]
    {
        assert_eq!(std::mem::size_of::<Span>(), 24);
        assert_eq!(std::mem::size_of::<RawToken>(), 32);
        assert_eq!(std::mem::size_of::<Token<'static>>(), 48);
    }
    #[cfg(target_pointer_width = "32")]
    {
        assert_eq!(std::mem::size_of::<Span>(), 16);
        assert_eq!(std::mem::size_of::<RawToken>(), 20);
        assert_eq!(std::mem::size_of::<Token<'static>>(), 28);
    }
}

#[test]
fn static_lut_tables_match_scalar_predicates() {
    for b in 0u8..=255u8 {
        let cls = BYTE_CLASS[b as usize];
        assert_eq!((cls & CLS_IDENT_START) != 0, b.is_ascii_alphabetic() || b == b'_');
        assert_eq!((cls & CLS_IDENT_CONT) != 0, b.is_ascii_alphanumeric() || b == b'_');
        assert_eq!((cls & CLS_DIGIT) != 0, b.is_ascii_digit());
        assert_eq!((cls & CLS_HEX) != 0, b.is_ascii_hexdigit());
        assert_eq!(
            (cls & CLS_DOT_STOP) != 0,
            b.is_ascii_alphabetic() && !matches!(b, b'e' | b'E' | b'f' | b'h')
        );
        let expected_single = match b {
            b'(' => Some(TokenKind::LParen),
            b')' => Some(TokenKind::RParen),
            b'{' => Some(TokenKind::LBrace),
            b'}' => Some(TokenKind::RBrace),
            b'[' => Some(TokenKind::LBracket),
            b']' => Some(TokenKind::RBracket),
            b'@' => Some(TokenKind::At),
            b':' => Some(TokenKind::Colon),
            b';' => Some(TokenKind::Semi),
            b',' => Some(TokenKind::Comma),
            b'.' => Some(TokenKind::Dot),
            b'~' => Some(TokenKind::Tilde),
            _ => None,
        };
        assert_eq!(SINGLE_CHAR_TOKEN[b as usize], expected_single);
    }
}

#[test]
fn swar_whitespace_and_comment_boundaries_preserve_spans() {
    for pad in 0usize..=24usize {
        let spaces = " ".repeat(pad);
        let src = format!("{spaces}\t{spaces}x");
        let toks = assert_parity(&src);
        let expected_col = (pad + 1 + pad + 1) as u32;
        assert_eq!(toks[0].0, TokenKind::Ident);
        assert_eq!((toks[0].2.line, toks[0].2.col), (1u32, expected_col));

        let line_lf = format!("{spaces}// {spaces}café 🚀 {spaces}end\ny");
        let t_lf = assert_parity(&line_lf);
        assert_eq!((t_lf[0].1, t_lf[0].2.line, t_lf[0].2.col), ("y", 2u32, 1u32));

        let line_crlf = format!("{spaces}// {spaces}a\r\ny");
        let t_crlf = assert_parity(&line_crlf);
        assert_eq!((t_crlf[0].1, t_crlf[0].2.line, t_crlf[0].2.col), ("y", 2u32, 1u32));

        let line_cr = format!("{spaces}// {spaces}a\ry");
        let t_cr = assert_parity(&line_cr);
        assert_eq!((t_cr[0].1, t_cr[0].2.line, t_cr[0].2.col), ("y", 2u32, 1u32));

        let line_eof = format!("{spaces}// {spaces}café 🚀{spaces}");
        let t_eof = assert_parity(&line_eof);
        let utf8_cols = "café 🚀".chars().count();
        assert_eq!(utf8_cols, 6);
        let eof_col = (pad + 3 + pad + utf8_cols + pad + 1) as u32;
        assert_eq!((t_eof[0].0, t_eof[0].2.line, t_eof[0].2.col), (TokenKind::Eof, 1u32, eof_col));

        let nested = format!("{spaces}/*{spaces}/*{spaces}café 🚀{spaces}*/{spaces}*/z");
        let t_nested = assert_parity(&nested);
        let z_col = (pad + 2 + pad + 2 + pad + utf8_cols + pad + 2 + pad + 2 + 1) as u32;
        assert_eq!((t_nested[0].1, t_nested[0].2.line, t_nested[0].2.col), ("z", 1u32, z_col));

        let multiline = format!("{spaces}/*{spaces}\r\n{spaces}*\r{spaces}/\n{spaces}*/w");
        let t_multi = assert_parity(&multiline);
        assert_eq!((t_multi[0].1, t_multi[0].2.line, t_multi[0].2.col), ("w", 4u32, (pad + 3) as u32));
    }
    // Control chars 0x0B and 0x0C are not horizontal whitespace in WGSL lexer.
    for bad in ["\x0b", "\x0c", "        \x0c"] {
        assert!(tokenize(bad).is_err(), "expected error for {bad:?}");
        let mut raw = Vec::new();
        assert!(tokenize_raw_into(bad, &mut raw).is_err(), "expected raw error for {bad:?}");
    }
}

#[test]
fn unterminated_block_comment_reports_opening_span() {
    for pad in [0usize, 7, 8, 9, 15, 16] {
        let prefix = " ".repeat(pad);
        for tail in ["/*", "/*/", "/*abcdefgh", "/* /* nested */", "/* abc\r\ndef"] {
            let src = format!("{prefix}{tail}");
            let e_tok = tokenize(&src).expect_err("must reject unterminated block comment");
            let mut raw = Vec::new();
            let e_raw = tokenize_raw_into(&src, &mut raw)
                .expect_err("raw must reject unterminated block comment");
            assert_eq!(e_tok, e_raw);
            let want = Span { start: pad, end: pad + 2, line: 1, col: (pad + 1) as u32 };
            assert_eq!(e_tok.span, Some(want));
            assert_eq!(e_tok.message, "unterminated block comment");
        }
    }
}

#[test]
fn numeric_literals_and_all_operators_match_contract() {
    let nums = assert_parity("2.x 2.0f 2.0h 2.f 2.h 2.e3 2.E-3 .5 0xFFu 0X1ai 0x1.8p2h 1.5u 2._");
    let kinds_texts: Vec<(TokenKind, &str)> = nums.iter().map(|t| (t.0, t.1)).collect();
    assert_eq!(
        kinds_texts,
        vec![
            (TokenKind::IntLit, "2"),
            (TokenKind::Dot, "."),
            (TokenKind::Ident, "x"),
            (TokenKind::FloatLit, "2.0f"),
            (TokenKind::FloatLit, "2.0h"),
            (TokenKind::FloatLit, "2.f"),
            (TokenKind::FloatLit, "2.h"),
            (TokenKind::FloatLit, "2.e3"),
            (TokenKind::FloatLit, "2.E-3"),
            (TokenKind::FloatLit, ".5"),
            (TokenKind::IntLit, "0xFFu"),
            (TokenKind::IntLit, "0X1ai"),
            (TokenKind::IntLit, "0x1"),
            (TokenKind::FloatLit, ".8"),
            (TokenKind::Ident, "p2h"),
            (TokenKind::FloatLit, "1.5"),
            (TokenKind::Ident, "u"),
            (TokenKind::FloatLit, "2."),
            (TokenKind::Ident, "_"),
            (TokenKind::Eof, ""),
        ]
    );

    let ops_src = "( ) { } [ ] @ : ; , . -> = == ! != < <= << <<= > >= >> >>= + ++ += - -- -= * *= / /= % %= & && &= | || |= ^ ^= ~";
    let ops = assert_parity(ops_src);
    let op_kinds: Vec<TokenKind> = ops.iter().map(|t| t.0).collect();
    assert_eq!(
        op_kinds,
        vec![
            TokenKind::LParen, TokenKind::RParen, TokenKind::LBrace, TokenKind::RBrace,
            TokenKind::LBracket, TokenKind::RBracket, TokenKind::At, TokenKind::Colon,
            TokenKind::Semi, TokenKind::Comma, TokenKind::Dot, TokenKind::Arrow,
            TokenKind::Eq, TokenKind::EqEq, TokenKind::Bang, TokenKind::BangEq,
            TokenKind::Lt, TokenKind::LtEq, TokenKind::Shl, TokenKind::ShlEq,
            TokenKind::Gt, TokenKind::GtEq, TokenKind::Shr, TokenKind::ShrEq,
            TokenKind::Plus, TokenKind::PlusPlus, TokenKind::PlusEq, TokenKind::Minus,
            TokenKind::MinusMinus, TokenKind::MinusEq, TokenKind::Star, TokenKind::StarEq,
            TokenKind::Slash, TokenKind::SlashEq, TokenKind::Percent, TokenKind::PercentEq,
            TokenKind::Amp, TokenKind::AmpAmp, TokenKind::AmpEq, TokenKind::Pipe,
            TokenKind::PipePipe, TokenKind::PipeEq, TokenKind::Caret, TokenKind::CaretEq,
            TokenKind::Tilde, TokenKind::Eof,
        ]
    );

    // Nested template `>>` splits cleanly in the parser while remaining `Shr` in the lexer.
    let tpl_toks = assert_parity("alias A = array<vec2<f32>>;");
    assert!(tpl_toks.iter().any(|t| t.0 == TokenKind::Shr && t.1 == ">>"));
    let module = parse_module("alias A = array<vec2<f32>>;").expect("nested template must parse");
    assert_eq!(module.aliases.len(), 1);
    assert_eq!(
        module.aliases[0].ty,
        TypeExpr::Template {
            name: "array".to_owned(),
            args: vec![TemplateArg::Type(TypeExpr::Template {
                name: "vec2".to_owned(),
                args: vec![TemplateArg::Type(TypeExpr::Named("f32".to_owned()))],
            })],
        }
    );
}

#[test]
fn decimal_u64_fast_path_and_parser_boundaries() {
    assert_eq!(parse_decimal_u64_fast(""), None);
    assert_eq!(parse_decimal_u64_fast("0"), Some(0u64));
    assert_eq!(parse_decimal_u64_fast("42"), Some(42u64));
    assert_eq!(parse_decimal_u64_fast("0000000000000000000"), Some(0u64));
    assert_eq!(parse_decimal_u64_fast("9223372036854775807"), Some(i64::MAX as u64));
    assert_eq!(parse_decimal_u64_fast("9999999999999999999"), Some(9_999_999_999_999_999_999u64));
    // 20-digit inputs, signs, hex, and suffixes return `None` to fall back to `str::parse::<u64>`.
    assert_eq!(parse_decimal_u64_fast("00000000000000000001"), None);
    assert_eq!(parse_decimal_u64_fast("18446744073709551615"), None);
    assert_eq!(parse_decimal_u64_fast("18446744073709551616"), None);
    assert_eq!(parse_decimal_u64_fast("+1"), None);
    assert_eq!(parse_decimal_u64_fast("-1"), None);
    assert_eq!(parse_decimal_u64_fast("0x10"), None);
    assert_eq!(parse_decimal_u64_fast("12u"), None);
    assert_eq!(parse_decimal_u64_fast("1_0"), None);

    let ok_src = "fn f() { let a = 9223372036854775807; let b = 00000000000000000007; let c = 4294967295u; let d = 2147483647i; let e = 0xFFu; }";
    let module = parse_module(ok_src).expect("boundary int literals must parse");
    let got: Vec<Literal> = module.functions[0]
        .body
        .iter()
        .map(|s| match s {
            Stmt::Let { init: Expr::Lit(lit), .. } => lit.clone(),
            other => panic!("expected literal let, got {other:?}"),
        })
        .collect();
    assert_eq!(
        got,
        vec![
            Literal::Int(i64::MAX, None),
            Literal::Int(7, None),
            Literal::Int(i64::from(u32::MAX), Some('u')),
            Literal::Int(i64::from(i32::MAX), Some('i')),
            Literal::Int(255, Some('u')),
        ]
    );

    let err_19 = parse_module("fn f() { let x = 9999999999999999999; }").expect_err("over i64::MAX");
    assert!(err_19.message.contains("abstract integer literal out of range"));
    let err_u64_max =
        parse_module("fn f() { let x = 18446744073709551615; }").expect_err("u64::MAX over i64::MAX");
    assert!(err_u64_max.message.contains("abstract integer literal out of range"));
    let err_u64_ovf =
        parse_module("fn f() { let x = 18446744073709551616; }").expect_err("u64::MAX + 1");
    assert!(err_u64_ovf.message.contains("invalid int literal"));
}

#[test]
fn raw_token_pool_reuses_handles_reentry_and_shrinks() {
    clear_pool();
    let g1 = RawTokenGuard::acquire(128);
    let ptr1 = g1.as_ptr();
    let cap1 = guard_cap(&g1);
    assert!(cap1 >= 128);
    drop(g1);

    let g2 = RawTokenGuard::acquire(16);
    assert_eq!(g2.as_ptr(), ptr1);
    assert_eq!(guard_cap(&g2), cap1);

    // Re-entrant acquire while `g2` is live allocates a distinct fallback buffer.
    let g3 = RawTokenGuard::acquire(64);
    assert_ne!(g3.as_ptr(), ptr1);
    assert!(guard_cap(&g3) >= 64);
    drop(g3);
    drop(g2);

    // Dropping a non-panic lex error returns the pooled buffer.
    let after = RawTokenGuard::acquire(16);
    assert_eq!(after.as_ptr(), ptr1);
    drop(after);
    assert!(tokenize_raw_pooled("/* unclosed").is_err());
    let after_err = RawTokenGuard::acquire(16);
    assert_eq!(after_err.as_ptr(), ptr1);
    drop(after_err);

    // Active mutable RefCell borrow falls back on both acquire and drop without panicking.
    RAW_TOKEN_POOL.with(|cell| {
        let held = cell.borrow_mut();
        let mut g = RawTokenGuard::acquire(32);
        assert!(guard_cap(&g) >= 32);
        let res = tokenize_raw_into("fn f() {}", g.buf.get_or_insert_with(Vec::new));
        assert!(res.is_ok());
        assert_eq!(g[0].kind, TokenKind::Ident);
        drop(g);
        drop(held);
    });

    // Excess capacity shrinks back to MAX_RETAINED_CAP on drop.
    clear_pool();
    let big_cap = MAX_RETAINED_CAP * 4;
    let mut big = RawTokenGuard::acquire(big_cap);
    assert!(guard_cap(&big) >= big_cap);
    big.buf.get_or_insert_with(Vec::new).push(RawToken {
        kind: TokenKind::Semi,
        span: Span::default(),
    });
    drop(big);
    let retained = RAW_TOKEN_POOL.with(|cell| {
        cell.borrow().as_ref().map(|v| (v.len(), v.capacity()))
    });
    assert_eq!(retained, Some((0usize, MAX_RETAINED_CAP)));
    clear_pool();
}

#[cfg(panic = "unwind")]
#[test]
fn raw_token_pool_discards_buffer_on_unwind() {
    use std::panic::{AssertUnwindSafe, catch_unwind};

    clear_pool();
    let mut guard = RawTokenGuard::acquire(256);
    guard.buf.get_or_insert_with(Vec::new).push(RawToken {
        kind: TokenKind::Semi,
        span: Span::default(),
    });
    let res = catch_unwind(AssertUnwindSafe(move || {
        let held = guard;
        assert_eq!(held.len(), 1);
        panic!("intentional unwind during lex");
    }));
    assert!(res.is_err());
    let empty = RAW_TOKEN_POOL.with(|cell| cell.borrow().is_none());
    assert!(empty);
    clear_pool();
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn raw_token_pool_is_isolated_per_thread() {
    clear_pool();
    let main_g = RawTokenGuard::acquire(128);
    let main_ptr = main_g.as_ptr();
    drop(main_g);

    let child_started_empty = std::thread::spawn(|| {
        let empty = RAW_TOKEN_POOL.with(|cell| cell.borrow().is_none());
        let g = RawTokenGuard::acquire(64);
        assert!(guard_cap(&g) >= 64);
        drop(g);
        clear_pool();
        empty
    })
    .join()
    .expect("child thread must succeed");
    assert!(child_started_empty);

    let main_again = RawTokenGuard::acquire(16);
    assert_eq!(main_again.as_ptr(), main_ptr);
    drop(main_again);
    clear_pool();
}
