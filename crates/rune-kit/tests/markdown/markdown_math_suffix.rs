use rune::{Cx, Env, Runtime, col};
use rune_kit::markdown::{Block, Dialect, Style, parse_cached_with, parse_with};
use rune_kit::{Kit, Markdown};

#[test]
fn dialect_math_allow_suffix_and_parse_with_api() {
    let src = "Implement a $(2+1)$D UPPE solver; costs $5 and $10.";
    let opt_in = Dialect::new().math_allow_suffix(true);
    let default_blocks = parse_with(src, Dialect::default());
    let opt_in_blocks = parse_with(src, opt_in);
    let cached_opt_in = parse_cached_with(src, opt_in);
    assert_eq!(*cached_opt_in, opt_in_blocks);

    let [Block::Para(def_p)] = default_blocks.as_slice() else { panic!("{default_blocks:?}") };
    let [Block::Para(opt_p)] = opt_in_blocks.as_slice() else { panic!("{opt_in_blocks:?}") };
    assert_eq!(def_p.text, src);
    assert_eq!(opt_p.text, src);
    assert!(def_p.spans.iter().all(|s| s.2 != Style::Math));
    #[cfg(feature = "math")]
    {
        let math_spans: Vec<&str> = opt_p
            .spans
            .iter()
            .filter(|s| s.2 == Style::Math)
            .map(|&(a, b, _)| &opt_p.text[a as usize..b as usize])
            .collect();
        assert_eq!(math_spans, ["$(2+1)$"]);
    }

    // Markdown::math_allow_suffix and Markdown::dialect build cleanly in a headless Runtime.
    let mut rt = Runtime::new(
        src.to_owned(),
        |s: &String, _: &mut Cx<String>| {
            let kit = Kit::neutral(true);
            col()
                .w_full()
                .child(Markdown::new(s.clone()).math_allow_suffix(true).build(&kit).key("a"))
                .child(Markdown::new(s.clone()).dialect(Dialect::new().math_allow_suffix(true)).build(&kit).key("b"))
        },
        (480.0, 400.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    let texts: Vec<String> = rt
        .elements()
        .into_iter()
        .filter_map(|e| e.text.map(|t| t.replace(['\u{2066}', '\u{2069}'], "")))
        .collect();
    assert_eq!(texts, [src, src]);
}
