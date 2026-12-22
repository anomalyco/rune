use std::borrow::Cow;
use std::rc::Rc;

use rune::color::hex;
use rune::text::{SpanProof, reset_span_proof_stats};
use rune::{Span, TextStyle};

use crate::markdown::parser::parse_doc;
use crate::markdown::render::{VerifiedStream, test_renderer};
use crate::markdown::{Block, BlockMap, Dialect, Markdown, MarkdownStyle, StreamSourceKey};
use crate::syntax::{Highlighter, Syntax, SyntaxTheme, ThemedSpans, reset_stream_prefix_hash_calls, rest_syntax_cache};

#[test]
fn markdown_for_stream_skips_syntax_prefix_rehash_and_reuses_weighted_open_fence_spans() {
    let head = "// head_segment ".repeat(6);
    let tail = "// tail_segment ".repeat(6);
    let mid_a = "let val = 1111;\n".repeat(6);
    let mid_b = "//  val = 1111;\n".repeat(6);
    assert_eq!(mid_a.len(), mid_b.len());

    // 1. Unweighted Rust fence via Markdown::for_stream: monotonic newline + mid-line appends skip rehash.
    rest_syntax_cache();
    let plain_style = MarkdownStyle::neutral(true);
    let sid = 0x51A7_0001_u64;
    let f1 = format!("```rust\n{head}\n/* block\ncomment */\n{mid_a}{tail}\nlet d = 4;\n");
    let f2 = format!("{f1}let e = ");
    let f3 = format!("{f2}5;\n");
    let f4 = format!("{f3}let g");
    drop(Markdown::for_stream(StreamSourceKey::new(sid, 1, f1.len())).render_str(&plain_style, &f1));
    reset_stream_prefix_hash_calls();
    for s in [&f2, &f3, &f4] {
        drop(Markdown::for_stream(StreamSourceKey::new(sid, 1, s.len())).render_str(&plain_style, s));
    }
    assert_eq!(reset_stream_prefix_hash_calls(), 0, "verified Markdown::for_stream appends must skip prefix rehash");

    // Epoch bump with same-length mid-prefix rewrite must re-verify prefix hash.
    let f_edit = format!("```rust\n{head}\n/* block\ncomment */\n{mid_b}{tail}\nlet d = 4;\nlet e = 5;\nlet g");
    assert_eq!(f_edit.len(), f4.len());
    reset_stream_prefix_hash_calls();
    drop(Markdown::for_stream(StreamSourceKey::new(sid, 2, f_edit.len())).render_str(&plain_style, &f_edit));
    assert!(reset_stream_prefix_hash_calls() > 0, "epoch bump must re-verify prefix hash");

    // Dialect toggle on the same (source_id, epoch) must re-verify prefix hash.
    let f_next = format!("{f_edit} = 6;\n");
    reset_stream_prefix_hash_calls();
    drop(
        Markdown::for_stream(StreamSourceKey::new(sid, 2, f_next.len()))
            .autolink(false)
            .render_str(&plain_style, &f_next),
    );
    assert!(reset_stream_prefix_hash_calls() > 0, "dialect toggle must re-verify prefix hash");

    // CRLF fence is non-verbatim (`source.verbatim == false`), so it falls back to prefix hashing.
    rest_syntax_cache();
    let mid_crlf = "let val = 1111;\r\n".repeat(6);
    let c1 = format!("```rust\r\n{head}\r\n{mid_crlf}{tail}\r\nlet d = 4;\r\n");
    let c2 = format!("{c1}let e = 5;\r\n");
    drop(Markdown::for_stream(StreamSourceKey::new(sid, 3, c1.len())).render_str(&plain_style, &c1));
    reset_stream_prefix_hash_calls();
    drop(Markdown::for_stream(StreamSourceKey::new(sid, 3, c2.len())).render_str(&plain_style, &c2));
    assert!(reset_stream_prefix_hash_calls() > 0, "CRLF non-verbatim fence must verify prefix hash");

    // 2. Weighted open Markdown fence uses a single lookup and reuses Rc<[Span]> across mid-line tokens.
    rest_syntax_cache();
    let weighted = SyntaxTheme::neutral(true).with_weight(Syntax::Heading, 700.0);
    let weighted_style = MarkdownStyle::neutral(true).syntax_theme(weighted);
    let m1 = "```markdown\n# Heading\nbody line\npart";
    let m2 = "```markdown\n# Heading\nbody line\npartial tail";
    let make_full = |doc: &str| -> Rc<[Span]> {
        let (blocks, sources, tasks, _, _, maps) = parse_doc(doc, true);
        let md = Markdown::new(doc).streaming(true);
        let mut r = test_renderer(&md, &weighted_style, Rc::new(sources.clone()), Rc::new(tasks));
        r.verified_stream = Some(VerifiedStream {
            source_id: sid + 1,
            epoch: 1,
            dialect: Dialect::default(),
            streaming: true,
        });
        let Block::Code(ref code) = blocks[0] else { panic!("expected code block") };
        let BlockMap::Code(ref map) = maps[0] else { panic!("expected code map") };
        let verified = r.verified_syntax_stream(code, Some(&sources[0]), Some(map));
        assert!(verified.is_some());
        match r.themed_syntax_spans(code, Some(&sources[0]), verified).expect("themed spans") {
            ThemedSpans::Full(spans) => spans,
            ThemedSpans::Color(_) => panic!("expected Full spans for weighted Heading fence"),
        }
    };
    let s1 = make_full(m1);
    assert!(s1.iter().any(|sp| sp.weight == Some(700.0)));
    reset_span_proof_stats();
    reset_stream_prefix_hash_calls();
    let s2 = make_full(m2);
    assert!(Rc::ptr_eq(&s1, &s2), "mid-line token on weighted open fence must reuse Rc<[Span]>");
    assert_eq!(reset_span_proof_stats().converted, 0);
    assert_eq!(reset_stream_prefix_hash_calls(), 0);

    // 3. Monospace short-circuit in prepare_code_spans leaves tabbed code borrowed without padding.
    let mono = TextStyle::new(13.0, 400.0).mono();
    let c = hex("#c792ea").unwrap();
    let spans: rune::text::CertifiedSpans = [Span::new(0, 1).color(c)].into_iter().collect();
    let (shown, _, _, uncopied) = super::prepare_code_spans("a\tb\tc", spans, Vec::new(), mono);
    assert!(matches!(shown, Cow::Borrowed(_)));
    assert!(uncopied.is_empty());

    rest_syntax_cache();
}

#[test]
fn shared_syntax_spans_reuses_certified_vec_in_place_and_skips_reverify_on_hits() {
    rest_syntax_cache();
    let plain_style = MarkdownStyle::neutral(true);
    let weighted = SyntaxTheme::neutral(true).with_weight(Syntax::Keyword, 700.0);
    let weighted_style = MarkdownStyle::neutral(true).syntax_theme(weighted);

    // 1. Settled fence hits SHARED_SPAN_CACHE with 0 conversions and 0 verify_color_spans scans.
    let closed = "```rust\nlet alpha = 1;\nlet beta = 2;\n```\n";
    let (cb, cs, ct, _, _, _) = parse_doc(closed, true);
    let cmd = Markdown::new(closed);
    let cr = test_renderer(&cmd, &plain_style, Rc::new(cs.clone()), Rc::new(ct));
    let Block::Code(ref ccode) = cb[0] else { panic!("expected code block") };
    drop(cr.code(ccode, Some(&cs[0]), None, false));
    let c_first = cr.shared_syntax_spans(ccode, Some(&cs[0]), None).expect("settled spans");
    assert!(!c_first.is_empty() && c_first.is_color_shared());
    assert!(c_first.proof().is_paint_only_and_disjoint());
    reset_span_proof_stats();
    drop(cr.code(ccode, Some(&cs[0]), None, false));
    let c_hit = reset_span_proof_stats();
    assert_eq!(c_hit.converted, 0, "settled code_card hit must convert 0 spans");
    assert_eq!(c_hit.classified, 0, "settled code_card hit must classify 0 spans");
    let c_second = cr.shared_syntax_spans(ccode, Some(&cs[0]), None).expect("settled spans");
    assert!(c_first.ptr_eq(&c_second), "settled code_card hit must reuse certified SharedSpans");

    // 2. Streaming unweighted fence appends into the same Rc<Vec<ColorSpan>> when uniquely owned
    //    and CoW-clones without mutating held handles when shared.
    let render_open = |doc: &str, style: &MarkdownStyle| {
        let (blocks, sources, tasks, _, _, _) = parse_doc(doc, true);
        let md = Markdown::new(doc).streaming(true);
        let r = test_renderer(&md, style, Rc::new(sources.clone()), Rc::new(tasks));
        let Block::Code(ref code) = blocks[0] else { panic!("expected open code block") };
        drop(r.code(code, Some(&sources[0]), None, false));
        r.shared_syntax_spans(code, Some(&sources[0]), None).expect("streaming spans")
    };
    // Include an unfinished tail token so `push_code` keeps `src.coloured` at the last `\n`
    // (no trailing-newline strip), leaving the entire highlighted prefix settled.
    let s1 = "```rust\nlet alpha = 1;\nlet beta = 2;\nlet cur";
    let s1_mid = "```rust\nlet alpha = 1;\nlet beta = 2;\nlet current = 3";
    let s2 = "```rust\nlet alpha = 1;\nlet beta = 2;\nlet gamma = 3;\nlet next";
    let s3 = "```rust\nlet alpha = 1;\nlet beta = 2;\nlet gamma = 3;\nlet delta = 4;\nlet tail";
    let sp1 = render_open(s1, &plain_style);
    let s1_len = sp1.len();
    assert!(s1_len > 0);
    let s1_ptr = Rc::as_ptr(sp1.as_color_shared_vec().expect("ColorSharedVec")) as usize;
    drop(sp1);

    reset_span_proof_stats();
    let sp1_again = render_open(s1_mid, &plain_style);
    let st_repeat = reset_span_proof_stats();
    assert_eq!(st_repeat.converted, 0);
    assert_eq!(st_repeat.classified, 0);
    assert_eq!(Rc::as_ptr(sp1_again.as_color_shared_vec().expect("ColorSharedVec")) as usize, s1_ptr);
    drop(sp1_again);

    reset_span_proof_stats();
    let sp2 = render_open(s2, &plain_style);
    let st_grow = reset_span_proof_stats();
    let added = sp2.len() - s1_len;
    assert!(added > 0);
    assert_eq!(st_grow.converted, added as u64);
    assert_eq!(st_grow.classified, added as u64, "append must classify only newly added delta spans");
    assert_eq!(
        Rc::as_ptr(sp2.as_color_shared_vec().expect("ColorSharedVec")) as usize,
        s1_ptr,
        "unique-owner streaming append must reuse Rc<Vec<ColorSpan>> in place",
    );

    let snap2 = sp2.as_color_spans().expect("color spans").to_vec();
    let sp3 = render_open(s3, &plain_style);
    assert!(!sp3.ptr_eq(&sp2), "shared-owner streaming append must CoW-allocate");
    assert_eq!(sp2.as_color_spans().expect("color spans"), snap2.as_slice(), "held snapshot must stay immutable");
    assert!(sp3.len() > snap2.len());
    drop((sp2, sp3));

    // Newline-terminated open fences have their final `\n` stripped by `push_code`, so the prior
    // trailing line stays unsettled and is truncated + reconverted alongside the new line while
    // keeping line 1 settled and reusing the same `Rc<Vec<ColorSpan>>` in place.
    rest_syntax_cache();
    let line1_len = render_open("```rust\nlet alpha = 1;\nlet x", &plain_style).len();
    assert!(line1_len > 0 && line1_len < s1_len);
    rest_syntax_cache();
    let eol1 = render_open("```rust\nlet alpha = 1;\nlet beta = 2;\n", &plain_style);
    let eol1_ptr = Rc::as_ptr(eol1.as_color_shared_vec().expect("ColorSharedVec")) as usize;
    drop(eol1);
    reset_span_proof_stats();
    let eol2 = render_open("```rust\nlet alpha = 1;\nlet beta = 2;\nlet gamma = 3;\n", &plain_style);
    let st_eol = reset_span_proof_stats();
    let tail_reconverted = (eol2.len() - line1_len) as u64;
    assert!(tail_reconverted < eol2.len() as u64);
    assert_eq!(st_eol.converted, tail_reconverted);
    assert_eq!(st_eol.classified, tail_reconverted);
    assert_eq!(Rc::as_ptr(eol2.as_color_shared_vec().expect("ColorSharedVec")) as usize, eol1_ptr);
    drop(eol2);

    // 3. Streaming weighted fence reuses SharedCertifiedVec when unique and CoW-clones when shared.
    rest_syntax_cache();
    let w1 = render_open(s1, &weighted_style);
    let w1_ptr = Rc::as_ptr(w1.as_certified_rc().expect("SharedCertifiedVec")) as usize;
    let w1_len = w1.len();
    drop(w1);
    reset_span_proof_stats();
    let w2 = render_open(s2, &weighted_style);
    assert!(w2.len() > w1_len);
    assert_eq!(reset_span_proof_stats().converted, (w2.len() - w1_len) as u64);
    assert_eq!(Rc::as_ptr(w2.as_certified_rc().expect("SharedCertifiedVec")) as usize, w1_ptr);
    let w2_snap = w2.as_slice().to_vec();
    let w3 = render_open(s3, &weighted_style);
    assert!(!w3.ptr_eq(&w2));
    assert_eq!(w2.as_slice(), w2_snap.as_slice());

    // 4. u32::MAX offset overflow preserves invalidation on streaming CertifiedSpans and returns
    //    None from shared_color_spans when a weighted token overflows to empty.
    rest_syntax_cache();
    let hl = Highlighter::builtin();
    let overflow_src = "let a = 1;\nlet b = 2;\n";
    let ov1 = hl.certified_spans_streaming(Some("rust"), overflow_src, &weighted, u32::MAX as usize);
    assert!(ov1.is_empty() && ov1.proof() == SpanProof::UNCERTIFIED);
    let ov2 = hl.certified_spans_streaming(Some("rust"), overflow_src, &weighted, u32::MAX as usize);
    assert!(ov2.is_empty() && ov2.proof() == SpanProof::UNCERTIFIED);
    assert!(hl.shared_color_spans(Some("rust"), overflow_src, &weighted, u32::MAX as usize).is_none());
    assert!(hl.shared_color_spans(Some("rust"), overflow_src, &weighted, u32::MAX as usize).is_none());

    // 5. Partial overflow on an unsettled tail invalidates proof and recovers on tail removal
    //    (both when 0 tail spans fit and when a subset of tail spans fit before overflowing).
    let plain = SyntaxTheme::neutral(true);
    let part1 = "let a = 1;\n";
    for (part2, off) in [
        ("let a = 1;\nlet b = 2;", u32::MAX as usize - part1.len()),
        ("let a = 1;\n1; let b = 2;", u32::MAX as usize - (part1.len() + 2)),
    ] {
        rest_syntax_cache();
        let p_fit = hl.certified_spans_streaming(Some("rust"), part1, &plain, off);
        assert!(!p_fit.is_empty() && p_fit.is_paint_only_and_disjoint());
        let p_ov = hl.certified_spans_streaming(Some("rust"), part2, &plain, off);
        assert_eq!(p_ov.proof(), SpanProof::UNCERTIFIED);
        let p_rec = hl.certified_spans_streaming(Some("rust"), part1, &plain, off);
        assert_eq!(p_rec.len(), p_fit.len());
        assert!(p_rec.is_paint_only_and_disjoint(), "removing overflowing tail must recertify prefix");
        assert_eq!(p_ov.proof(), SpanProof::UNCERTIFIED, "earlier overflow snapshot must stay uncertified");
    }

    rest_syntax_cache();
}
