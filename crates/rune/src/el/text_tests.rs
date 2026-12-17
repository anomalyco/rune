use crate::tooling::test_alloc::{ReleaseCheck, watch_release};
use crate::{Cx, Direction, El, Env, InlineBox, Link, Runtime, TextCase, el, rich, text};

#[test]
fn redacted_label_set_content_wipes_old_text_on_growth_shrink_and_clear() {
    for revealed in [false, true] {
        let mut label = text("old-label-secret").secure().revealed(revealed);

        // 1. Growing past old capacity must wipe the old buffer before release.
        let (old_ptr, old_len) = {
            let t = &label.text.as_ref().unwrap().content;
            (t.as_ptr(), t.len())
        };
        let (_, check) = watch_release(old_ptr, old_len, || {
            label.set_content("a-much-longer-replacement-label-secret-beyond-old-capacity");
        });
        assert_eq!(check, ReleaseCheck::Zeroed, "growing redacted label (revealed={revealed}) must wipe old buffer");
        assert_eq!(
            label.text.as_ref().unwrap().content,
            "a-much-longer-replacement-label-secret-beyond-old-capacity"
        );

        // 2. Shrinking must wipe and drop the old buffer rather than leaving tail bytes in spare capacity.
        let (old_ptr, old_len) = {
            let t = &label.text.as_ref().unwrap().content;
            (t.as_ptr(), t.len())
        };
        let (_, check) = watch_release(old_ptr, old_len, || {
            label.set_content("tiny");
        });
        assert_eq!(check, ReleaseCheck::Zeroed, "shrinking redacted label (revealed={revealed}) must wipe old buffer");
        {
            let t = &label.text.as_ref().unwrap().content;
            assert_eq!((t.as_str(), t.capacity()), ("tiny", 4));
        }

        // 3. Clearing to empty must wipe and free the old buffer.
        let (old_ptr, old_len) = {
            let t = &label.text.as_ref().unwrap().content;
            (t.as_ptr(), t.len())
        };
        let (_, check) = watch_release(old_ptr, old_len, || {
            label.set_content("");
        });
        assert_eq!(check, ReleaseCheck::Zeroed, "clearing redacted label (revealed={revealed}) must wipe old buffer");
        {
            let t = &label.text.as_ref().unwrap().content;
            assert_eq!((t.as_str(), t.capacity()), ("", 0));
        }
    }
}

#[test]
fn redacted_label_set_content_wipes_spare_capacity_source_and_links() {
    // 1. Spare capacity holding trailing bytes of a truncated secret string is wiped both when
    //    converting into `TextStr` and when the materialized redacted label is later replaced.
    let mut padded = String::from("head-and-hidden-spare-secret-tail");
    padded.truncate(4);
    let (padded_ptr, padded_cap) = (padded.as_ptr(), padded.capacity());
    let (mut label, shrink_check) = watch_release(padded_ptr, padded_cap, || text(padded).secure());
    assert_eq!(
        shrink_check,
        ReleaseCheck::Zeroed,
        "spare capacity in truncated String must be wiped when converted into TextStr",
    );
    let (old_ptr, old_cap) = {
        let t = &label.text.as_ref().unwrap().content;
        (t.as_ptr(), t.capacity())
    };
    let (_, check) = watch_release(old_ptr, old_cap, || {
        label.set_content("next");
    });
    assert_eq!(check, ReleaseCheck::Zeroed, "redacted label buffer must be wiped on replace");

    // 2. Authored `TextSpec::source` (from `apply_case` prior to `.secure()`) is wiped on `set_content`.
    let mut cased = text("cased-secret-value").text_case(TextCase::Uppercase);
    cased.text.as_mut().unwrap().apply_case();
    let mut cased = cased.secure();
    let (src_ptr, src_len) = {
        let s = &cased.text.as_ref().unwrap().cold.source.as_ref().unwrap().text;
        (s.as_ptr(), s.len())
    };
    let (_, check) = watch_release(src_ptr, src_len, || {
        cased.set_content("replacement");
    });
    assert_eq!(check, ReleaseCheck::Zeroed, "redacted TextSpec::source must be wiped on set_content");
    assert!(cased.text.as_ref().unwrap().cold.source.is_none());

    // 3. Links attached to a redacted label have id, label and help wiped on `set_content` and `conceal`.
    let make_linked = || {
        rich("secret-text", vec![])
            .link(Link::new(0..6, "https://secret.example/token").href("https://secret.example/href").label("secret-link-label").help("secret-link-help"))
            .secure()
    };
    let mut a = make_linked();
    let (id_ptr, id_len) = {
        let l = &a.text.as_ref().unwrap().cold.links[0];
        (l.id.as_ptr(), l.id.len())
    };
    let (_, check) = watch_release(id_ptr, id_len, || { a.set_content("next"); });
    assert_eq!(check, ReleaseCheck::Zeroed, "redacted link id must be wiped on set_content");

    let mut b = make_linked();
    let (lbl_ptr, lbl_len) = {
        let l = b.text.as_ref().unwrap().cold.links[0].label.as_ref().unwrap();
        (l.as_ptr(), l.len())
    };
    let (_, check) = watch_release(lbl_ptr, lbl_len, || { b.set_content("next"); });
    assert_eq!(check, ReleaseCheck::Zeroed, "redacted link label must be wiped on set_content");

    let mut c = make_linked();
    let (help_ptr, help_len) = {
        let h = c.text.as_ref().unwrap().cold.links[0].help.as_ref().unwrap();
        (h.as_ptr(), h.len())
    };
    let (_, check) = watch_release(help_ptr, help_len, || { c.text.as_mut().unwrap().conceal(); });
    assert_eq!(check, ReleaseCheck::Zeroed, "redacted link help must be wiped on conceal");

    let mut d = make_linked();
    let (href_ptr, href_len) = {
        let h = d.text.as_ref().unwrap().cold.links[0].href.as_ref().unwrap();
        (h.as_ptr(), h.len())
    };
    let (_, check) = watch_release(href_ptr, href_len, || { d.set_content("next"); });
    assert_eq!(check, ReleaseCheck::Zeroed, "redacted link href must be wiped on set_content");

    // 4. Range-scoped text_help attached to a redacted label is wiped on `conceal` and `set_content`.
    let make_helped = || rich("secret-text", vec![]).text_help(0..6, "secret-range-help").secure();
    let mut e = make_helped();
    let (th_ptr, th_len) = {
        let h = &e.text.as_ref().unwrap().cold.helps[0].text;
        (h.as_ptr(), h.len())
    };
    let (_, check) = watch_release(th_ptr, th_len, || { e.text.as_mut().unwrap().conceal(); });
    assert_eq!(check, ReleaseCheck::Zeroed, "redacted text_help must be wiped on conceal");

    let mut f = make_helped();
    let (th_ptr, th_len) = {
        let h = &f.text.as_ref().unwrap().cold.helps[0].text;
        (h.as_ptr(), h.len())
    };
    let (_, check) = watch_release(th_ptr, th_len, || { f.set_content("next"); });
    assert_eq!(check, ReleaseCheck::Zeroed, "redacted text_help must be wiped on set_content");
}

#[test]
fn set_content_drops_the_old_strings_isolates_and_inline_ranges() {
    let mut label = text("hello world")
        .isolate(0..5, Direction::Ltr)
        .inline(5, InlineBox::new(24.0, 18.0), el());
    label.set_content("hi");
    let t = label.text.as_ref().unwrap();
    assert!(t.cold.isolates.is_empty(), "the old string's isolate must not slice the new one");
    assert!(t.cold.inline_boxes.is_empty(), "no inline run keeps an old byte offset");
    assert!(t.cold.inline_anchors.is_empty(), "no authored anchor keeps an old byte offset");
    // Flattening for the next commit must not slice "hi" at the old bytes.
    label.text.as_mut().unwrap().apply_isolates();
    assert_eq!(label.text.as_ref().unwrap().content, "hi");
}

/// A template rebuilt for each use: its old isolate no longer fits its new words.
struct Template;

fn template_view(_: &Template, _: &mut Cx<Template>) -> El {
    let mut label = text("hello").isolate(0..5, Direction::Ltr);
    label.set_content("hi");
    label
}

#[test]
fn a_template_that_takes_new_words_commits_without_slicing_the_old_isolate() {
    let mut rt = Runtime::new(Template, template_view, (120.0, 40.0), Env::default());
    rt.frame(0.0);
}

#[test]
fn single_line_input_enables_flex_shrink_and_zero_min_width_without_clobbering_overrides() {
    use crate::runtime::Node;
    use crate::{TextEdit, TextStyle, text_input};
    use rune_layout::prelude::length;

    let edit = TextEdit::new("hello");
    let style = TextStyle::new(14.0, 400.0);

    let sl = text_input(&edit, style).single_line();
    assert_eq!(sl.style.flex_shrink(), 1.0);
    assert_eq!(sl.style.min_size().width, length(0.0));
    assert!(sl.style.min_size().height.is_auto());

    let min_first = text_input(&edit, style).min_w(120.0).single_line();
    assert_eq!(min_first.style.flex_shrink(), 1.0);
    assert_eq!(min_first.style.min_size().width, length(120.0));
    assert!(min_first.style.min_size().height.is_auto());

    let min_after = text_input(&edit, style).single_line().min_w(120.0);
    assert_eq!(min_after.style.flex_shrink(), 1.0);
    assert_eq!(min_after.style.min_size().width, length(120.0));
    assert!(min_after.style.min_size().height.is_auto());

    let grown_first = text_input(&edit, style).grow(1.0).single_line();
    assert_eq!(grown_first.style.flex_grow(), 1.0);
    assert_eq!(grown_first.style.flex_shrink(), 1.0);
    assert_eq!(grown_first.style.min_size().width, length(0.0));

    let grown_after = text_input(&edit, style).single_line().grow(1.0);
    assert_eq!(grown_after.style.flex_grow(), 1.0);
    assert_eq!(grown_after.style.flex_shrink(), 1.0);
    assert_eq!(grown_after.style.min_size().width, length(0.0));

    let shrink_first = text_input(&edit, style).shrink_by(2.5).single_line();
    assert_eq!(shrink_first.style.flex_shrink(), 2.5);
    assert_eq!(shrink_first.style.min_size().width, length(0.0));

    let shrink_after = text_input(&edit, style).single_line().shrink_by(2.5);
    assert_eq!(shrink_after.style.flex_shrink(), 2.5);
    assert_eq!(shrink_after.style.min_size().width, length(0.0));

    assert_eq!(text_input(&edit, style).shrink_by(0.0).single_line().style.flex_shrink(), 1.0);
    assert_eq!(text_input(&edit, style).single_line().shrink_by(0.0).style.flex_shrink(), 0.0);

    let static_txt = text("static").single_line();
    assert_eq!(static_txt.style.flex_shrink(), 0.0);
    assert!(static_txt.style.min_size().width.is_auto());
    assert!(static_txt.style.min_size().height.is_auto());

    #[cfg(target_pointer_width = "64")]
    {
        assert_eq!(std::mem::size_of::<El>(), 160, "El must stay packed at 160 bytes");
        assert_eq!(std::mem::size_of::<Node>(), 136, "Node must stay packed at 136 bytes");
    }
}
