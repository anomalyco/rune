//! The tail of a [`Markdown`] still streaming draws as what it's about to become: an open
//! emphasis never shows its markers, and a `| …` line never lays out as a paragraph before it's
//! a table.

use rune::motion_gate::{Run, check};
use rune::{Cx, El, Env, Runtime, col};
use rune_kit::{Kit, Markdown};

fn streaming(src: &String, _: &mut Cx<String>) -> El {
    col().w_full().child(Markdown::new(src.clone()).streaming(true).build(&Kit::neutral(true)))
}

fn texts(rt: &Runtime<String>) -> Vec<String> {
    rt.elements().into_iter().filter_map(|e| e.text).filter(|t| !t.is_empty()).collect()
}

/// Streams `deltas` into a fresh runtime, calling `each` after every one lands.
fn stream(deltas: &[&str], mut each: impl FnMut(&str, &Runtime<String>)) {
    let mut rt = Runtime::new(String::new(), streaming, (480.0, 800.0), Env::new(true, 1.0));
    rt.frame(0.0);
    for d in deltas {
        rt.update(|s, _| s.push_str(d));
        rt.frame(1.0 / 60.0);
        let src = rt.state.clone();
        each(&src, &rt);
    }
}

#[test]
fn an_open_bold_never_shows_its_stars() {
    let deltas = ["…and *", "*", "Sett", "ings › Appear", "ance", "*", "*", "…"];
    let mut last = String::new();
    stream(&deltas, |src, rt| {
        let shown = texts(rt).join("\n");
        assert!(!shown.contains('*'), "{src:?} shows {shown:?}");
        assert!(shown.starts_with(&last), "{src:?}: {last:?} became {shown:?}");
        last = shown;
    });
    assert_eq!(last, "…and Settings › Appearance…");
}

#[test]
fn a_header_line_draws_nothing_until_it_is_a_table() {
    // Streaming tables intentionally measure the first open body row as it arrives, so keep
    // the sample cell narrower than the `File` header to verify no resize on row arrival.
    let deltas = ["| File", " |", " Change |\n", "|---|---|\n", "| a | x |"];
    let mut width = None;
    stream(&deltas, |src, rt| {
        for e in rt.elements() {
            if e.text.as_deref() == Some("File") {
                assert!(e.path.contains("th"), "{src:?} draws `File` outside a table: {}", e.path);
            }
        }
        let table = rt.elements().into_iter().find(|e| e.key.as_deref() == Some("b0")).map(|e| e.rect[2]);
        if let (Some(was), Some(now)) = (width, table) {
            assert_eq!(was, now, "{src:?} resized the table");
        }
        width = width.or(table);
    });
    assert!(width.is_some_and(|w| w < 300.0), "the table sizes to its cells, not the column: {width:?}");
}

/// Typed a character a frame, neither document swaps a word or jumps.
#[test]
fn a_stream_types_without_swaps_or_jumps() {
    for doc in ["Then open **Settings › Appearance** and pick *Dark*, or run `theme dark`.", "| File | Change |\n|---|---|\n| a.rs | x |\n"] {
        let mut r = Run::new(Runtime::new(String::new(), streaming, (480.0, 800.0), Env::new(true, 1.0)), 60.0);
        r.step();
        for ch in doc.chars() {
            r.act("type", |rt| rt.update(|s, _| s.push(ch)));
        }
        r.play(1.0);
        let found: Vec<String> = check(&r.rec).into_iter().filter(|f| f.kind == "text-swap" || f.kind.contains("jump")).map(|f| f.to_string()).collect();
        assert!(found.is_empty(), "{doc:?}:\n{}", found.join("\n"));
    }
}

#[test]
fn streaming_150_block_windowed_and_eager_a11y_json_parity() {
    use rune::ScrollSpec;
    use rune::rune_json::Value;

    struct State { src: String, windowed: bool }
    fn view(s: &State, _: &mut Cx<State>) -> El {
        col().w_full().h_full().child(
            col().key("pane").w_full().h_full().scroll(ScrollSpec { stick_bottom: false }).child(
                Markdown::new(s.src.clone())
                    .streaming(true)
                    .streaming_motion(false)
                    .windowed(s.windowed)
                    .build(&Kit::neutral(true)),
            ),
        )
    }
    fn build_doc(blocks: usize, suffix: &str) -> String {
        let mut out = String::new();
        for i in 0..blocks {
            if i > 0 { out.push_str("\n\n"); }
            if i % 10 == 0 {
                out.push_str(&format!("## Section {i}"));
            } else {
                out.push_str(&format!("Paragraph block {i} content."));
            }
            if i + 1 == blocks { out.push_str(suffix); }
        }
        out
    }
    fn settle(rt: &mut Runtime<State>) {
        for _ in 0..12 { rt.frame(1.0 / 60.0); }
    }
    fn parse(rt: &Runtime<State>) -> Vec<(String, Option<u64>, String)> {
        let vals = rune::rune_json::parse_owned(&rt.a11y_json())
            .expect("valid a11y_json")
            .into_array()
            .expect("a11y_json array");
        vals.into_iter()
            .filter_map(|v| {
                let k = v.get("k")?.as_str()?.to_owned();
                if k != "heading" && k != "text" { return None; }
                let l = v.get("l").and_then(Value::as_u64);
                let t = v.get("t").and_then(Value::as_str).unwrap_or_default().to_owned();
                Some((k, l, t))
            })
            .collect()
    }
    fn assert_ordered_subset(sub: &[(String, Option<u64>, String)], full: &[(String, Option<u64>, String)], label: &str) {
        let mut pos = 0usize;
        for entry in sub {
            let found = full[pos..].iter().position(|e| e == entry);
            assert!(found.is_some(), "{label}: windowed entry {entry:?} missing after idx {pos}");
            pos += found.unwrap() + 1;
        }
    }

    let mut eager = Runtime::new(State { src: String::new(), windowed: false }, view, (480.0, 600.0), Env::new(true, 1.0));
    let mut win = Runtime::new(State { src: String::new(), windowed: true }, view, (480.0, 600.0), Env::new(true, 1.0));
    eager.frame(0.0);
    win.frame(0.0);

    for &(blocks, suffix) in &[(50usize, ""), (100, ""), (150, ""), (150, " tail-delta")] {
        let doc = build_doc(blocks, suffix);
        eager.update(|s, _| s.src = doc.clone());
        win.update(|s, _| s.src = doc.clone());
        settle(&mut eager);
        settle(&mut win);
        let ei = parse(&eager);
        let wi = parse(&win);
        assert_eq!(ei.len(), blocks, "eager {blocks}{suffix}: expected all blocks");
        assert!(!wi.is_empty() && wi.len() <= ei.len(), "win {blocks}{suffix}: expected windowed subset ({} vs {})", wi.len(), ei.len());
        if blocks >= 150 {
            assert!(wi.len() < ei.len(), "win {blocks}{suffix}: expected 150-block doc to window ({} vs {})", wi.len(), ei.len());
        }
        assert_eq!(wi.first(), ei.first(), "win {blocks}{suffix}: leading block parity");
        assert_ordered_subset(&wi, &ei, &format!("top-{blocks}{suffix}"));
    }

    for _ in 0..3 {
        eager.update(|_, tx| tx.scroll_to_bottom_instant("pane"));
        win.update(|_, tx| tx.scroll_to_bottom_instant("pane"));
        settle(&mut eager);
        settle(&mut win);
    }
    let ei_bot = parse(&eager);
    let wi_bot = parse(&win);
    assert_eq!(wi_bot.last(), ei_bot.last(), "bottom: trailing streamed block parity");
    assert_ordered_subset(&wi_bot, &ei_bot, "bottom");

    let final_doc = build_doc(150, " tail-delta");
    let mut fresh = Runtime::new(State { src: final_doc, windowed: false }, view, (480.0, 600.0), Env::new(true, 1.0));
    fresh.frame(0.0);
    fresh.update(|_, tx| tx.scroll_to_bottom_instant("pane"));
    settle(&mut fresh);
    assert_eq!(parse(&eager), parse(&fresh), "streamed eager matches fresh build");
}
