//! Headless Runtime tests for static-text display-only range projections:
//! `El::text_case_range` / `El::text_case_ranges`, `El::conceal`, and
//! `El::replace_range` / `El::replace_ranges`.

use super::*;
use crate::a11y::AccessibilityLink;
use crate::color::Color;
use crate::el::{col, el, rich, text, text_input};
use crate::tooling::test_alloc::{ReleaseCheck, watch_release};
use crate::{Direction, Env, InlineBox, Link, LiveText, PillStyle, Span, TextCase, TextEdit, TextHighlight, TextStyle};

fn node_by_key<'a, S: 'static>(rt: &'a Runtime<S>, key: &str) -> &'a Node {
    rt.tree.nodes.iter().find(|n| n.key.as_deref() == Some(key)).expect("node by key")
}

fn node_lines<'a, S: 'static>(rt: &'a Runtime<S>, key: &str) -> Vec<&'a str> {
    let n = node_by_key(rt, key);
    let spec = n.text.as_ref().expect("text spec");
    let layout = n.text_layout.as_ref().expect("text layout").single().expect("single layout");
    layout.lines().map(|l| &spec.content[l.text_range()]).collect()
}

fn elem_by_key<S: 'static>(rt: &Runtime<S>, key: &str) -> crate::ElementInfo {
    rt.elements().into_iter().find(|e| e.key.as_deref() == Some(key)).expect("element by key")
}

fn a11y_value<S: 'static>(rt: &mut Runtime<S>, key: &str) -> Option<String> {
    let mut link = AccessibilityLink::new();
    link.activate();
    let update = link.service(rt, "Window").expect("a11y tree update");
    update
        .nodes
        .into_iter()
        .find(|(_, n)| n.author_id() == Some(key))
        .and_then(|(_, n)| n.value().map(str::to_owned))
}

#[test]
fn type_sizes_stay_within_budgets() {
    assert_eq!(std::mem::size_of::<El>(), 192);
    assert_eq!(std::mem::size_of::<crate::el::TextSpec>(), 224);
    assert!(std::mem::size_of::<Tx>() <= 400);
}

#[test]
fn text_case_range_and_ranges_preserve_authored_utf8_and_remap_input_ranges() {
    fn view(_: &(), _: &mut Cx<()>) -> El {
        let style = TextStyle::new(14.0, 400.0).lh(20.0);
        let red = crate::color::hex("#ff0000").unwrap();
        let hi_bg = Color::WHITE.alpha(0.35);
        // "İ link ﬁle Straße"
        // İ: 0..2 (2 -> 3 bytes "i\u{307}" under Lowercase)
        // " ": 2..3
        // "link": 3..7
        // " ": 7..8
        // "ﬁ": 8..11 (3 -> 2 bytes "FI" under Uppercase)
        // "le ": 11..14
        // "Straße": 14..21 (ß: 2 -> 2 bytes "SS" under Uppercase)
        let src = "İ link ﬁle Straße";
        let link_r = 3..7;
        let lig_r = 8..11;
        let str_r = 14..src.len();
        col()
            .w_full()
            .h_full()
            .gap(4.0)
            .child(
                rich(src, vec![Span { color: Some(red), ..Span::new(link_r.start, link_r.end) }])
                    .key("mixed")
                    .font(style)
                    .selectable(true)
                    .text_case_range(0..2, TextCase::Lowercase)
                    .text_case_ranges([(lig_r.clone(), TextCase::Uppercase), (str_r.clone(), TextCase::Uppercase)])
                    .link(Link::new(link_r.clone(), "https://example.com"))
                    .text_highlight(TextHighlight::new(str_r.clone(), hi_bg))
                    .double_underline(link_r.start, link_r.end, Some(red)),
            )
            .child(
                rich("i\u{307} link FIle STRASSE", Vec::new())
                    .key("typed")
                    .font(style)
                    .link(Link::new(4..8, "https://example.com/typed")),
            )
            .child(
                // Whole-element Uppercase overridden by per-range Lowercase (either call order).
                text("Hello World")
                    .key("override-a")
                    .font(style)
                    .text_case(TextCase::Uppercase)
                    .text_case_range(6..11, TextCase::Lowercase),
            )
            .child(
                text("Hello World")
                    .key("override-b")
                    .font(style)
                    .text_case_range(6..11, TextCase::Lowercase)
                    .text_case(TextCase::Uppercase),
            )
            .child(
                // Overlapping text_case_range: later call wins.
                text("Alpha Beta")
                    .key("overlap")
                    .font(style)
                    .text_case_range(0..10, TextCase::Uppercase)
                    .text_case_range(6..10, TextCase::Lowercase),
            )
            .child(
                // Greek final sigma preserved across touching same-case ranges.
                text("ΟΔΟΣ Ω")
                    .key("greek")
                    .font(style)
                    .text_case_range(0..4, TextCase::Lowercase)
                    .text_case_range(4..8, TextCase::Lowercase),
            )
    }

    let mut rt = Runtime::new((), view, (420.0, 320.0), Env::new(true, 2.0));
    rt.frame(0.0);

    let mixed_spec = node_by_key(&rt, "mixed").text.as_ref().unwrap();
    let shown_len = mixed_spec.content.len();
    assert_eq!(mixed_spec.content, "i\u{307} link FIle STRASSE");
    assert_eq!(mixed_spec.source_text(), "İ link ﬁle Straße");
    assert_eq!((mixed_spec.spans[0].start, mixed_spec.spans[0].end), (4, 8));
    assert_eq!(mixed_spec.cold.double_underlines, vec![(4, 8, Some(crate::color::hex("#ff0000").unwrap()))]);
    // After İ (+1) and ﬁ (-1), "STRASSE" starts back at byte 14..21.
    assert_eq!((mixed_spec.cold.highlights[0].start, mixed_spec.cold.highlights[0].end), (14, 21));

    let mixed_el = elem_by_key(&rt, "mixed");
    let typed_el = elem_by_key(&rt, "typed");
    assert_eq!(mixed_el.text.as_deref(), Some("İ link ﬁle Straße"));
    assert_eq!(mixed_el.rect[2], typed_el.rect[2], "projected width matches typed cased glyphs");

    let link_el = elem_by_key(&rt, "https://example.com");
    let typed_link = elem_by_key(&rt, "https://example.com/typed");
    assert_eq!(link_el.text.as_deref(), Some("link"));
    assert_eq!(link_el.rect[0], typed_link.rect[0]);
    assert_eq!(link_el.rect[2], typed_link.rect[2]);

    assert_eq!(a11y_value(&mut rt, "mixed").as_deref(), Some("İ link ﬁle Straße"));

    // Selection byte ranges stay in shown bytes (matching `El::text_case`), while copied text and
    // `SelectedText::text` expose authored UTF-8.
    rt.update(|_, tx| tx.select_text("mixed", 0..shown_len));
    rt.frame(0.0);
    assert_eq!(rt.text_selection().map(|(_, r)| r), Some(0..shown_len));
    assert_eq!(rt.copy_text().as_deref(), Some("İ link ﬁle Straße"));

    // Partial selection inside the uppercased "STRASSE" copies original mixed-case "Straße".
    rt.update(|_, tx| tx.select_text("mixed", 14..21));
    rt.frame(0.0);
    assert_eq!(rt.copy_text().as_deref(), Some("Straße"));

    assert_eq!(node_by_key(&rt, "override-a").text.as_ref().unwrap().content, "HELLO world");
    assert_eq!(node_by_key(&rt, "override-b").text.as_ref().unwrap().content, "HELLO world");
    assert_eq!(node_by_key(&rt, "overlap").text.as_ref().unwrap().content, "ALPHA beta");
    assert_eq!(node_by_key(&rt, "greek").text.as_ref().unwrap().content, "οδος Ω");
}

#[test]
fn static_conceal_suppresses_trailing_newline_height_while_keeping_authored_copy_and_a11y() {
    fn view(_: &(), _: &mut Cx<()>) -> El {
        let style = TextStyle::new(14.0, 400.0).lh(20.0);
        col()
            .w_full()
            .h_full()
            .child(text("hello\n").key("raw").font(style).wrap())
            .child(text("hello").key("plain").font(style).wrap())
            .child(text("hello\n").key("suppressed").font(style).wrap().selectable(true).conceal(std::iter::once(5..6)))
            .child(text("**lead").key("lead").font(style).selectable(true).conceal(std::iter::once(0..2)))
            .child(
                rich("hi **world**!", vec![Span::new(5, 10).bold()])
                    .key("mid")
                    .font(style)
                    .selectable(true)
                    .conceal([3..5, 10..12])
                    .link(Link::new(5..10, "https://example.com/world")),
            )
            .child(text("\n").key("all-hidden").size(40.0, 20.0).font(style).conceal(std::iter::once(0..1)))
    }

    let mut rt = Runtime::new((), view, (320.0, 320.0), Env::new(true, 1.0));
    rt.frame(0.0);

    let raw_el = elem_by_key(&rt, "raw");
    let plain_el = elem_by_key(&rt, "plain");
    let sup_el = elem_by_key(&rt, "suppressed");
    assert!(raw_el.rect[3] > plain_el.rect[3], "unsuppressed trailing newline adds a blank line");
    assert_eq!(sup_el.rect[3], plain_el.rect[3], "concealed trailing newline suppresses the extra blank line");
    assert_eq!(node_lines(&rt, "suppressed"), vec!["hello"]);
    assert_eq!(sup_el.text.as_deref(), Some("hello\n"));
    assert_eq!(a11y_value(&mut rt, "suppressed").as_deref(), Some("hello\n"));

    // Select all (0..5 in shown bytes) copies the trailing `\n`.
    rt.update(|_, tx| tx.select_text("suppressed", 0..5));
    rt.frame(0.0);
    assert_eq!(rt.text_selection().map(|(_, r)| r), Some(0..5));
    assert_eq!(rt.copy_text().as_deref(), Some("hello\n"));

    // Prefix selection does not grab the trailing `\n`.
    rt.update(|_, tx| tx.select_text("suppressed", 0..3));
    rt.frame(0.0);
    assert_eq!(rt.copy_text().as_deref(), Some("hel"));

    // Leading conceal preserved when selecting from start.
    rt.update(|_, tx| tx.select_text("lead", 0..4));
    rt.frame(0.0);
    assert_eq!(rt.copy_text().as_deref(), Some("**lead"));
    assert_eq!(a11y_value(&mut rt, "lead").as_deref(), Some("**lead"));

    // Interior conceal: link & span stay cleanly on "world"; full copy preserves both `**`.
    let mid_spec = node_by_key(&rt, "mid").text.as_ref().unwrap();
    assert_eq!(mid_spec.content, "hi world!");
    assert_eq!((mid_spec.spans[0].start, mid_spec.spans[0].end), (3, 8));
    assert_eq!(elem_by_key(&rt, "https://example.com/world").text.as_deref(), Some("world"));
    rt.update(|_, tx| tx.select_text("mid", 3..8));
    rt.frame(0.0);
    assert_eq!(rt.copy_text().as_deref(), Some("world"));
    rt.update(|_, tx| tx.select_text("mid", 0..9));
    rt.frame(0.0);
    assert_eq!(rt.copy_text().as_deref(), Some("hi **world**!"));

    // Entirely concealed text keeps authored text for elements, AccessKit, and web a11y JSON.
    assert_eq!(node_by_key(&rt, "all-hidden").text.as_ref().unwrap().content, "");
    assert_eq!(elem_by_key(&rt, "all-hidden").text.as_deref(), Some("\n"));
    assert_eq!(a11y_value(&mut rt, "all-hidden").as_deref(), Some("\n"));
    let web_json: Vec<serde_json::Value> = serde_json::from_str(&rt.a11y_json()).unwrap();
    let hidden_item = web_json
        .iter()
        .find(|v| v["p"].as_str().is_some_and(|p| p.ends_with("all-hidden")))
        .expect("web a11y item for all-hidden");
    assert_eq!(hidden_item["t"], "\n");
}

#[test]
fn static_replace_range_and_ranges_compose_with_conceal_casing_isolates_and_uncopied() {
    fn view(_: &(), _: &mut Cx<()>) -> El {
        let style = TextStyle::new(14.0, 400.0).lh(20.0);
        col()
            .w_full()
            .h_full()
            .child(
                text("a -> b != c\n")
                    .key("rep")
                    .font(style)
                    .selectable(true)
                    .text_case(TextCase::Uppercase)
                    .replace_range(7..9, "≠")
                    .replace_range(2..4, "→") // out-of-order append sorts cleanly
                    .conceal(std::iter::once(11..12))
                    .link(Link::new(10..11, "https://example.com/c")),
            )
            .child(
                // `replace_ranges` replaces earlier calls; conceal beats overlapping replacement.
                text("abcdef")
                    .key("prec")
                    .font(style)
                    .replace_range(0..2, "OLD")
                    .replace_ranges([(0..2, "NEW"), (3..5, "HIDDEN")])
                    .conceal(std::iter::once(2..4)),
            )
            .child(
                // Bidi isolate immediately before a concealed trailing span must still preserve
                // the concealed bytes when copying and speaking.
                text("run npm now")
                    .key("iso-tail")
                    .font(style)
                    .selectable(true)
                    .isolate(4..7, Direction::Ltr)
                    .conceal(std::iter::once(7..11)),
            )
            .child(
                // Concealing an explicitly uncopied range must NOT leak it into copy/a11y.
                text("hello\n")
                    .key("uncopied-conceal")
                    .font(style)
                    .selectable(true)
                    .uncopied(5..6)
                    .conceal(std::iter::once(5..6)),
            )
            .child(
                // Pill and inline box follow replaced/cased offsets.
                text("a -> tag")
                    .key("pill-inline")
                    .font(style)
                    .replace_range(2..4, "→")
                    .pill(5..8, PillStyle::default())
                    .inline(8, InlineBox::new(10.0, 10.0), el()),
            )
    }

    let mut rt = Runtime::new((), view, (420.0, 320.0), Env::new(true, 1.0));
    rt.frame(0.0);

    let rep_spec = node_by_key(&rt, "rep").text.as_ref().unwrap();
    assert_eq!(rep_spec.content, "A → B ≠ C");
    assert_eq!(rep_spec.source_text(), "a -> b != c\n");
    assert_eq!(elem_by_key(&rt, "https://example.com/c").text.as_deref(), Some("c"));
    let rep_len = rep_spec.content.len();
    rt.update(|_, tx| tx.select_text("rep", 0..rep_len));
    rt.frame(0.0);
    assert_eq!(rt.copy_text().as_deref(), Some("a -> b != c\n"));

    assert_eq!(node_by_key(&rt, "prec").text.as_ref().unwrap().content, "NEWef");
    assert_eq!(elem_by_key(&rt, "prec").text.as_deref(), Some("abcdef"));

    let iso_spec = node_by_key(&rt, "iso-tail").text.as_ref().unwrap();
    let iso_len = iso_spec.content.len();
    assert_eq!(iso_spec.copy_slice(0, iso_len as u32).as_deref(), Some("run npm now"));
    assert_eq!(a11y_value(&mut rt, "iso-tail").as_deref(), Some("run npm now"));

    let uc_spec = node_by_key(&rt, "uncopied-conceal").text.as_ref().unwrap();
    assert_eq!(uc_spec.copy_slice(0, uc_spec.content.len() as u32).as_deref(), Some("hello"));
    assert_eq!(a11y_value(&mut rt, "uncopied-conceal").as_deref(), Some("hello"));

    // Pill gets isolated (+3 LRI before `tag`), and `->` (2) -> `→` (3) adds +1 byte before it.
    let pi_spec = node_by_key(&rt, "pill-inline").text.as_ref().unwrap();
    assert_eq!(pi_spec.cold.pills[0].start, 9);
    assert_eq!(pi_spec.cold.pills[0].end, 12);
    // Inline box after `tag` sits past the PDI (+3) as well: 8 + 1 + 6 = 15.
    assert_eq!(pi_spec.cold.inline_boxes[0].at, 15);
    assert_eq!(pi_spec.cold.inline_anchors[0].at, 8, "inline_anchors stay in authored bytes");
}

#[test]
fn builder_hygiene_live_text_conflict_secure_wiping_and_input_isolation() {
    // Invalid/empty projections do not allocate TextCold.
    let inverted = std::ops::Range { start: 4, end: 1 };
    let plain = text("café")
        .text_case_range(2..2, TextCase::Uppercase)
        .text_case_range(inverted, TextCase::Uppercase)
        .text_case_range(4..5, TextCase::Uppercase) // mid-char of 'é' (3..5)
        .text_case_range(99..120, TextCase::Uppercase)
        .conceal([0..0, 50..60])
        .replace_range(2..2, "x")
        .replace_ranges(std::iter::empty::<(std::ops::Range<usize>, &str)>());
    assert!(plain.text.as_ref().unwrap().cold.get().is_none(), "no-op calls must not allocate TextCold");

    // Passing empty clears existing static conceal/replace_ranges.
    let cleared = text("hello")
        .conceal(std::iter::once(0..2))
        .conceal([])
        .replace_range(0..2, "HI")
        .replace_ranges(std::iter::empty::<(std::ops::Range<usize>, &str)>());
    assert!(cleared.text.as_ref().unwrap().cold.concealed.is_empty());
    assert!(cleared.text.as_ref().unwrap().cold.replacements.is_empty());

    // `text_case_range` is ignored on `text_input`, and secure `text_input` ignores `conceal`/`replace_range`
    // without touching `TextSpec::cold`.
    let edit = TextEdit::new("secret").secure();
    let field = text_input(&edit, TextStyle::new(14.0, 400.0))
        .text_case_range(0..6, TextCase::Uppercase)
        .conceal(std::iter::once(0..3))
        .replace_range(0..3, "xxx")
        .replace_ranges([(0..3, "yyy")]);
    let fspec = field.text.as_ref().unwrap();
    assert!(fspec.cold.case_ranges.is_empty());
    assert!(fspec.cold.concealed.is_empty());
    assert!(fspec.cold.replacements.is_empty());

    // Static `.secure()` wipes replacement string buffers on `set_content` and `drop`.
    let mut secret = text("secret-token").replace_range(0..6, "sensitive-replacement-value").secure();
    let (ptr, len) = {
        let rep = &secret.text.as_ref().unwrap().cold.replacements[0].2;
        (rep.as_ptr(), rep.len())
    };
    let (_, check) = watch_release(ptr, len, || {
        secret.set_content("next");
    });
    assert_eq!(check, ReleaseCheck::Zeroed, "redacted static replacement must be zeroized on set_content");

    let secret_drop = text("secret-token").replace_range(0..6, "another-sensitive-replacement").secure();
    let (dptr, dlen) = {
        let rep = &secret_drop.text.as_ref().unwrap().cold.replacements[0].2;
        (rep.as_ptr(), rep.len())
    };
    let (_, dcheck) = watch_release(dptr, dlen, || drop(secret_drop));
    assert_eq!(dcheck, ReleaseCheck::Zeroed, "redacted static replacement must be zeroized on drop");

    // `live_text` drops incompatible bindings for per-range projections, while whole-element
    // `text_case` still stays live.
    struct LiveState {
        live: LiveText,
    }
    fn live_view(s: &LiveState, _: &mut Cx<LiveState>) -> El {
        col()
            .child(text("hello").key("whole").text_case(TextCase::Uppercase).live_text(&s.live))
            .child(text("hello").key("range").text_case_range(0..2, TextCase::Uppercase).live_text(&s.live))
            .child(text("hello").key("conceal").conceal(std::iter::once(4..5)).live_text(&s.live))
            .child(text("hello").key("replace").replace_range(0..2, "HI").live_text(&s.live))
    }
    let live = LiveText::new("world");
    let mut rt = Runtime::new(LiveState { live }, live_view, (240.0, 160.0), Env::default());
    rt.frame(0.0);
    assert!(node_by_key(&rt, "whole").text.as_ref().unwrap().cold.live.is_some());
    assert!(node_by_key(&rt, "range").text.as_ref().unwrap().cold.live.is_none());
    assert!(node_by_key(&rt, "conceal").text.as_ref().unwrap().cold.live.is_none());
    assert!(node_by_key(&rt, "replace").text.as_ref().unwrap().cold.live.is_none());
}

#[test]
fn dir_by_paragraph_keep_epoch_and_html_export_support_range_projections() {
    struct State {
        conceal_idx: usize,
        upper_range: bool,
    }
    fn view(s: &State, _: &mut Cx<State>) -> El {
        let style = TextStyle::new(14.0, 400.0).lh(20.0);
        // Same `content` ("aa") and same `source.text` ("aaa"), different `bounds` when toggled.
        let mut cased = text("hello Straße").key("export").font(style);
        if s.upper_range {
            cased = cased.text_case_range(6..13, TextCase::Uppercase);
        }
        col()
            .w_full()
            .h_full()
            .child(text("aaa").key("epoch-bounds").font(style).conceal(std::iter::once(s.conceal_idx..s.conceal_idx + 1)))
            .child(cased)
            .child(
                // Within-paragraph range projection splits cleanly across RTL/LTR paragraphs.
                text("שלום\nhello world")
                    .key("bidi-split")
                    .font(style)
                    .text_case_range("שלום\n".len().."שלום\nhello".len(), TextCase::Uppercase)
                    .dir_by_paragraph(),
            )
            .child(
                // Concealing the trailing newline across bidi paragraphs stays whole so `\n` stays hidden.
                text("שלום\nhello\n")
                    .key("bidi-whole")
                    .font(style)
                    .conceal(std::iter::once("שלום\nhello".len().."שלום\nhello\n".len()))
                    .dir_by_paragraph(),
            )
    }

    let mut rt = Runtime::new(
        State { conceal_idx: 0, upper_range: true },
        view,
        (400.0, 300.0),
        Env::default(),
    );
    rt.page_mode();
    rt.frame(0.0);

    // keep_epoch invalidates even when both `content` ("aa") and `source.text` ("aaa") stay identical.
    let epoch_before = node_by_key(&rt, "epoch-bounds").epoch;
    rt.update(|s, _| s.conceal_idx = 2);
    rt.frame(0.0);
    let epoch_after = node_by_key(&rt, "epoch-bounds").epoch;
    assert_ne!(epoch_before, epoch_after, "changing concealed range bounds must invalidate paint epoch");

    // dir_by_paragraph split paragraph 1 with remapped `text_case_range`.
    let p1 = node_by_key(&rt, "p1").text.as_ref().unwrap();
    assert_eq!(p1.content, "HELLO world");
    assert_eq!(p1.source_text(), "hello world");

    // dir_by_paragraph kept trailing-newline-concealed text whole.
    let whole_spec = node_by_key(&rt, "bidi-whole").text.as_ref().unwrap();
    assert_eq!(whole_spec.content, "שלום\nhello");
    assert_eq!(whole_spec.source_text(), "שלום\nhello\n");

    // HTML export emits inline CSS `text-transform` while keeping authored UTF-8 text.
    let exported = rt.export_nodes();
    let exp = exported.iter().find(|n| n.path.ends_with("export")).expect("exported node");
    assert_eq!(exp.inner, "hello <span style=\"text-transform:uppercase\">Straße</span>");
}
