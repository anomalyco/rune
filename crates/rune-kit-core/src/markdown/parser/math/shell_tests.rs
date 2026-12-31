use super::inline_at;
use crate::markdown::{Block, Dialect, Inline, Style, parse, parse_with};

fn maths_in(blocks: &[Block]) -> Vec<String> {
    fn take(inl: &Inline, out: &mut Vec<String>) {
        for &(a, b, st) in &inl.spans {
            if st == Style::Math {
                out.push(inl.text[a as usize..b as usize].to_owned());
            }
        }
    }
    fn walk(blocks: &[Block], out: &mut Vec<String>) {
        for b in blocks {
            match b {
                Block::Para(i) | Block::Heading(_, i) => take(i, out),
                Block::List { items, .. } => items.iter().for_each(|it| walk(it, out)),
                Block::Quote(inner) => walk(inner, out),
                Block::Table(t) => t.head.iter().chain(t.rows.iter().flatten()).for_each(|i| take(i, out)),
                _ => {}
            }
        }
    }
    let mut out = Vec::new();
    walk(blocks, &mut out);
    out
}

#[test]
fn shell_expansions_do_not_close_inline_math_by_default() {
    let repro = "Run echo ONE-$((1+1)); then wait until the marker file exists in the scratch folder, sleep one second, print the date, list the folder, count the lines of every file in it and after all of that run echo TWO-$((2+2)); and report back";
    let user_dialect = Dialect::new().autolink_code(true).hard_breaks(true).html_as_text(true);
    for src in [
        repro,
        "echo $((1+1))-$((2+2))",
        "ONE-$((1+1)) TWO-$((2+2)) THREE-$((3+3))",
        "a=$(cmd1); b=$(cmd2)",
        "$(foo)/$(bar)",
        "$(date):$((1+2))",
        "${HOME}/${USER}",
        "$HOME/${USER}",
        "ONE-${A} TWO-${B}",
        "\"${A}\"/\"${B}\"",
        "echo ONE-$((1+1))",
        "echo $(pwd)",
        "echo ${HOME}",
    ] {
        assert!(maths_in(&parse(src)).is_empty(), "default {src:?}: {:?}", maths_in(&parse(src)));
        assert!(maths_in(&parse_with(src, user_dialect)).is_empty(), "user dialect {src:?}");
        let streamed = crate::markdown::stream::parse_streaming(src, true).0;
        assert!(maths_in(&streamed).is_empty(), "streamed {src:?}: {:?}", maths_in(&streamed));
    }
    match &parse(repro)[..] {
        [Block::Para(inl)] => assert_eq!(inl.text, repro),
        other => panic!("expected single paragraph, got {other:?}"),
    }
}

#[test]
fn shell_expansions_leave_following_and_parenthesized_latex_intact() {
    for (src, expected) in [
        ("$(a+b)$", vec!["$(a+b)$"]),
        ("$((x+1))$", vec!["$((x+1))$"]),
        ("$((a+b)(c+d))$", vec!["$((a+b)(c+d))$"]),
        ("${a+b}$", vec!["${a+b}$"]),
        ("($x$)", vec!["$x$"]),
        ("($(a+b)$)", vec!["$(a+b)$"]),
        ("{$x$}", vec!["$x$"]),
        ("[$x$](https://example.com)", vec!["$x$"]),
        ("Is it $x$?", vec!["$x$"]),
        ("*$x$*", vec!["$x$"]),
        ("echo ONE-$((1+1)) and $x$", vec!["$x$"]),
        ("echo ONE-$((1+1)) and ($(a+b)$)", vec!["$(a+b)$"]),
        ("echo ${A} and ${x+1}$", vec!["${x+1}$"]),
    ] {
        assert_eq!(maths_in(&parse(src)), expected, "{src:?}");
    }
}

#[test]
fn inline_at_respects_end_and_allow_suffix_for_open_delimiters() {
    assert_eq!(inline_at(b"$x$(y)", 0, 3, false), Some(3));
    assert_eq!(inline_at(b"$x$(y)", 0, 6, false), None);
    assert_eq!(inline_at(b"$x${y}", 0, 3, false), Some(3));
    assert_eq!(inline_at(b"$x${y}", 0, 6, false), None);
    // Opt-in Pandoc mode keeps only ASCII digits blocking the closing `$`.
    assert_eq!(inline_at(b"$x$(y)", 0, 6, true), Some(3));
    assert_eq!(inline_at(b"$x${y}", 0, 6, true), Some(3));
}
