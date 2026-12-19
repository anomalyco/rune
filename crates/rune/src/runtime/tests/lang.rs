//! Headless runtime tests for `El::lang`, inheritance, reset, portals, memo/`PaintKeep`,
//! and `.secure()` scrubbing.

use super::*;
use crate::el::row;
use crate::memo::memo;
use crate::text::Language;
use crate::{OverlayTarget, TextEdit, TextStyle, text, text_input};

fn node_by_key<'a, S>(rt: &'a Runtime<S>, key: &str) -> &'a Node {
    rt.tree
        .nodes
        .iter()
        .find(|n| n.key.as_deref() == Some(key))
        .unwrap_or_else(|| panic!("missing node keyed {key:?}"))
}

#[test]
fn size_invariants_hold_with_lang() {
    #[cfg(target_pointer_width = "64")]
    {
        assert_eq!(std::mem::size_of::<El>(), 160, "El must remain 160 bytes");
        assert!(std::mem::size_of::<Node>() <= 104, "Node must remain <= 104 bytes");
    }
    assert!(std::mem::size_of::<crate::el::TextCold>() <= 96);
    assert!(std::mem::size_of::<Tx>() <= 400);
}

#[test]
fn lang_builder_canonicalizes_and_ignores_malformed_without_allocating() {
    assert_eq!(el().lang_ref(), None);
    let bad1 = el().lang("123");
    assert!(bad1.cold.is_empty(), "numeric malformed tag must not allocate ElCold");
    assert_eq!(bad1.lang_ref(), None);
    let bad2 = el().lang("not_a_tag!!!");
    assert!(bad2.cold.is_empty(), "punctuation malformed tag must not allocate ElCold");

    let e = el().lang("  zh_hant_tw  ");
    assert_eq!(e.lang_ref(), Some("zh-Hant-TW"));

    let mut m = el();
    m.set_lang("ja_jp");
    assert_eq!(m.lang_ref(), Some("ja-JP"));
    m.set_lang("bad!!!");
    assert_eq!(m.lang_ref(), Some("ja-JP"), "malformed tag leaves existing lang intact");
    m.set_lang("   ");
    assert_eq!(m.lang_ref(), None, "whitespace explicitly clears lang_ref");
}

#[test]
fn lang_inherits_overrides_resets_and_crosses_portals() {
    const HOST: OverlayTarget = OverlayTarget::new("lang-portal-host");

    fn view(_: &(), _: &mut Cx<()>) -> El {
        col()
            .size(300.0, 200.0)
            .child(
                col()
                    .key("ja-box")
                    .lang("ja")
                    .child(text("山田太郎").key("inherited"))
                    .child(text("Bonjour").key("override").lang("fr"))
                    .child(el().lang("").child(text("Plain").key("cleared")))
                    .portal(HOST, el().key("portal-root").child(text("ポップ").key("portal-text"))),
            )
            .child(el().key("host").overlay_target(HOST))
    }

    let mut rt = Runtime::new((), view, (300.0, 200.0), Env::new(true, 1.0));
    rt.frame(0.0);

    let ja = Language::parse("ja").ok();
    let fr = Language::parse("fr").ok();
    assert_eq!(rt.tree.tables.node_lang(node_by_key(&rt, "inherited")), ja);
    assert_eq!(node_by_key(&rt, "inherited").text_spec().unwrap().cold.lang, ja);
    assert_eq!(rt.tree.tables.node_lang(node_by_key(&rt, "override")), fr);
    assert_eq!(rt.tree.tables.node_lang(node_by_key(&rt, "cleared")), None);
    assert_eq!(node_by_key(&rt, "cleared").text_spec().unwrap().cold.lang, None);
    assert_eq!(rt.tree.tables.node_lang(node_by_key(&rt, "portal-root")), ja);
    assert_eq!(rt.tree.tables.node_lang(node_by_key(&rt, "portal-text")), ja);
}

#[test]
fn lang_change_invalidates_memo_and_paint_keep_epoch() {
    struct State {
        tag: &'static str,
    }

    fn view(s: &State, _: &mut Cx<State>) -> El {
        let cached = memo("lang-memo", 1u32, || {
            col().key("memo-col").child(text("漢字").key("memo-text"))
        });
        col().size(200.0, 100.0).lang(s.tag).child(cached)
    }

    let mut rt = Runtime::new(State { tag: "ja" }, view, (200.0, 100.0), Env::new(true, 1.0));
    rt.frame(0.0);
    let ep_ja = node_by_key(&rt, "memo-text").epoch();
    assert_eq!(rt.tree.tables.node_lang(node_by_key(&rt, "memo-text")), Language::parse("ja").ok());

    // Steady commit preserves epoch.
    rt.frame(0.016);
    assert_eq!(node_by_key(&rt, "memo-text").epoch(), ep_ja);

    // Changing ancestor lang updates inherited lang and bumps PaintKeep epoch.
    rt.update(|s, _| s.tag = "zh-Hant");
    rt.frame(0.016);
    let ep_zh = node_by_key(&rt, "memo-text").epoch();
    assert_ne!(ep_zh, ep_ja, "changing ancestor lang must invalidate PaintKeep epoch");
    assert_eq!(
        rt.tree.tables.node_lang(node_by_key(&rt, "memo-text")),
        Language::parse("zh-Hant").ok()
    );
}

#[test]
fn lang_is_scrubbed_on_secure_text_and_inputs() {
    struct State {
        edit: TextEdit,
    }

    fn view(s: &State, _: &mut Cx<State>) -> El {
        col()
            .size(300.0, 120.0)
            .lang("ja")
            .child(text("secret").key("sec-text").secure())
            .child(
                col()
                    .secure()
                    .child(text("inside-secure").key("sec-child")),
            )
            .child(
                row().child(
                    text_input(&s.edit, TextStyle::new(14.0, 400.0))
                        .key("sec-input")
                        .single_line()
                        .secure()
                        .size(160.0, 24.0)
                        .on_edit(|s: &mut State| &mut s.edit),
                ),
            )
    }

    let mut rt = Runtime::new(State { edit: TextEdit::default() }, view, (300.0, 120.0), Env::new(true, 1.0));
    rt.frame(0.0);
    for key in ["sec-text", "sec-child", "sec-input"] {
        let n = node_by_key(&rt, key);
        assert_eq!(rt.tree.tables.node_lang(n), None, "{key} must not retain node_lang");
        if let Some(ts) = n.text_spec() {
            assert_eq!(ts.cold.lang, None, "{key} must scrub TextCold::lang");
        }
    }
}
