use super::*;
use crate::{LiveText, TextStyle};

#[test]
fn relayout_after_text_epoch_change_reshapes_cjk_text_and_bumps_paint_epoch() {
    struct State {
        live_authored: LiveText,
        live_latched: LiveText,
        live_wrapped: LiveText,
        live_trunc: LiveText,
    }
    fn view(s: &State, _: &mut Cx<State>) -> El {
        ran();
        col()
            .w_full()
            .h_full()
            .child(text("\u{6F22}").key("live_authored").live_text(&s.live_authored))
            .child(text("000.00").key("live_latched").live_text(&s.live_latched))
            .child(text("\u{6F22} \u{6F22}\u{5B57}").key("live_wrapped").w(120.0).wrap().live_text(&s.live_wrapped))
            .child(text("\u{6F22}\u{6F22}\u{5B57}\u{5B57}\u{6F22}\u{5B57}").key("live_trunc").w(36.0).truncate().live_text(&s.live_trunc))
            .child(text("\u{6F22}").key("static_cjk"))
            .child(text("\u{6F22}\n\u{5B57}").key("para_cjk").w(120.0).wrap().selectable(true))
    }

    let state = State {
        live_authored: LiveText::new("\u{6F22}"),
        live_latched: LiveText::new("\u{6F22}"),
        live_wrapped: LiveText::new("\u{6F22} \u{6F22}\u{5B57}"),
        live_trunc: LiveText::new("\u{6F22}\u{6F22}\u{5B57}\u{5B57}\u{6F22}\u{5B57}"),
    };
    let mut rt = Runtime::new(state, view, (400.0, 300.0), Env::new(true, 1.0));
    rt.frame(0.0);
    rt.frame(1.0 / 60.0);

    let keys = ["live_authored", "live_latched", "live_wrapped", "live_trunc", "static_cjk", "para_cjk"];
    let epoch0 = rt.text.text_epoch();
    let before: Vec<(usize, u32, u64)> = keys
        .iter()
        .map(|k| {
            let n = node(&rt, k);
            let addr = n.text_layout.as_ref().expect("laid out").address();
            assert_eq!(n.text_epoch, epoch0, "{k} must record initial text_epoch");
            (addr, n.epoch, n.text_epoch)
        })
        .collect();

    // Switch font families directly on this runtime's TextSystem (calls drop_shaped(), incrementing
    // text_epoch) and trigger the same relayout flags `follow_font_families()` sets.
    let (orig_sans, orig_mono) = {
        let (s, m) = rt.text.families();
        (s.to_owned(), m.to_owned())
    };
    let next_sans = if orig_sans == "monospace" { "sans-serif" } else { "monospace" };
    assert!(rt.core_mut().text.set_families(next_sans, &orig_mono));
    let epoch1 = rt.text.text_epoch();
    assert_ne!(epoch1, epoch0, "set_families must advance text_epoch via drop_shaped");
    rt.core_mut().commit.layout.mark_all_dirty();
    rt.core_mut().commit.relayout = true;

    let relayouts0 = rt.stats.relayouts;
    assert_eq!(views(|| { rt.frame(1.0 / 60.0); }), 0, "font-change relayout must take CommitKind::Relayout");
    assert_eq!(rt.stats.relayouts, relayouts0 + 1);

    let after: Vec<(usize, u32)> = keys
        .iter()
        .zip(&before)
        .map(|(k, &(old_addr, old_epoch, _))| {
            let n = node(&rt, k);
            let addr = n.text_layout.as_ref().expect("re-laid out").address();
            assert_eq!(n.text_epoch, epoch1, "{k} must record new text_epoch after relayout");
            assert_ne!(addr, old_addr, "{k} must re-shape instead of reusing stale layout");
            assert_ne!(n.epoch, old_epoch, "{k} must bump PaintKeep epoch so stale quads cannot copy");
            (addr, n.epoch)
        })
        .collect();

    // A subsequent resize with the same text_epoch still keeps valid LiveText layouts and epochs.
    assert_eq!(resize(&mut rt, 380.0, 1.0), 0);
    for (idx, k) in ["live_authored", "live_latched"].iter().enumerate() {
        let n = node(&rt, k);
        assert_eq!(n.text_epoch, epoch1);
        assert_eq!(n.text_layout.as_ref().unwrap().address(), after[idx].0, "{k} keeps layout when text_epoch is unchanged");
        assert_eq!(n.epoch, after[idx].1, "{k} keeps PaintKeep epoch when text_epoch is unchanged");
    }

    // Restore thread-local measure families.
    let _ = rt.core_mut().text.set_families(&orig_sans, &orig_mono);
}

#[test]
fn relayout_after_text_epoch_change_invalidates_tabular_and_placeholder_size() {
    struct State {
        val: LiveText,
    }
    fn view(s: &State, _: &mut Cx<State>) -> El {
        ran();
        let style = TextStyle::new(12.0, 400.0).features("'tnum' 1");
        col().w_full().h_full().child(
            text("000.00 bar")
                .key("cell")
                .font(style)
                .live_text(&s.val),
        )
    }

    let val = LiveText::new("100.00 bar");
    let handle = val.clone();
    let mut rt = Runtime::new(State { val }, view, (320.0, 120.0), Env::new(true, 1.0));
    rt.frame(0.0);
    rt.frame(1.0 / 60.0);
    handle.set("200.00 bar");
    rt.frame(1.0 / 60.0);
    handle.set("300.00 bar");
    rt.frame(1.0 / 60.0);

    let epoch0 = rt.text.text_epoch();
    let cell0 = node(&rt, "cell");
    let addr0 = cell0.text_layout.as_ref().expect("laid out").address();
    let paint_epoch0 = cell0.epoch;
    assert_eq!(cell0.text_epoch, epoch0);
    let ph_epoch0 = cell0
        .cold
        .get()
        .and_then(|c| c.live_placeholder.as_deref())
        .and_then(|p| p.single_line_size)
        .map(|(_, ep, _, _)| ep);
    assert_eq!(ph_epoch0, Some(epoch0), "placeholder single_line_size must record shaping epoch");

    let (orig_sans, orig_mono) = {
        let (s, m) = rt.text.families();
        (s.to_owned(), m.to_owned())
    };
    let next_sans = if orig_sans == "monospace" { "sans-serif" } else { "monospace" };
    assert!(rt.core_mut().text.set_families(next_sans, &orig_mono));
    let epoch1 = rt.text.text_epoch();
    assert_ne!(epoch1, epoch0);
    rt.core_mut().commit.layout.mark_all_dirty();
    rt.core_mut().commit.relayout = true;

    let relayouts0 = rt.stats.relayouts;
    assert_eq!(views(|| { rt.frame(1.0 / 60.0); }), 0);
    assert_eq!(rt.stats.relayouts, relayouts0 + 1);

    let cell1 = node(&rt, "cell");
    assert_eq!(cell1.text_epoch, epoch1);
    assert_ne!(cell1.text_layout.as_ref().unwrap().address(), addr0, "latched tabular LiveText must re-shape");
    assert_ne!(cell1.epoch, paint_epoch0, "latched tabular LiveText must bump PaintKeep epoch");
    assert!(
        cell1.cold.get().is_none_or(|c| c.tabular_layout.is_none()),
        "stale tabular_layout from old font epoch must be cleared on relayout",
    );

    let _ = rt.core_mut().text.set_families(&orig_sans, &orig_mono);
}

#[test]
fn relayout_marks_stale_text_epoch_leaves_dirty_after_language_drop_shaped() {
    struct State {
        live: LiveText,
    }
    fn view(s: &State, _: &mut Cx<State>) -> El {
        ran();
        col()
            .w_full()
            .h_full()
            .child(text("\u{6F22}").key("live_han").live_text(&s.live))
            .child(text("\u{6F22}").key("static_han"))
    }

    let mut rt = Runtime::new(State { live: LiveText::new("\u{6F22}") }, view, (320.0, 120.0), Env::new(true, 1.0));
    rt.frame(0.0);
    rt.frame(1.0 / 60.0);

    let epoch0 = rt.text.text_epoch();
    let live0 = (node(&rt, "live_han").text_layout.as_ref().unwrap().address(), node(&rt, "live_han").epoch);
    let stat0 = (node(&rt, "static_han").text_layout.as_ref().unwrap().address(), node(&rt, "static_han").epoch);

    // Trigger drop_shaped() via per-instance set_language without touching mark_all_dirty().
    let ja = parley::fontique::Language::parse("ja").ok();
    assert!(rt.core_mut().text.set_language(ja));
    let epoch1 = rt.text.text_epoch();
    assert_ne!(epoch1, epoch0);
    rt.core_mut().commit.relayout = true;

    let relayouts0 = rt.stats.relayouts;
    assert_eq!(views(|| { rt.frame(1.0 / 60.0); }), 0);
    assert_eq!(rt.stats.relayouts, relayouts0 + 1);

    let live1 = node(&rt, "live_han");
    let stat1 = node(&rt, "static_han");
    assert_eq!(live1.text_epoch, epoch1);
    assert_ne!(live1.text_layout.as_ref().unwrap().address(), live0.0);
    assert_ne!(live1.epoch, live0.1);
    assert_eq!(stat1.text_epoch, epoch1);
    assert_ne!(stat1.text_layout.as_ref().unwrap().address(), stat0.0);
    assert_ne!(stat1.epoch, stat0.1);
}