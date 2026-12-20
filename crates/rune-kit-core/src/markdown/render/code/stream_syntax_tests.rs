use std::borrow::Cow;
use std::rc::Rc;

use rune::color::hex;
use rune::text::reset_span_proof_stats;
use rune::{Span, TextStyle};

use crate::markdown::parser::parse_doc;
use crate::markdown::render::{VerifiedStream, test_renderer};
use crate::markdown::{Block, BlockMap, Dialect, Markdown, MarkdownStyle, StreamSourceKey};
use crate::syntax::{Syntax, SyntaxTheme, ThemedSpans, reset_stream_prefix_hash_calls, rest_syntax_cache};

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
