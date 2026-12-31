//! Headless Runtime tests for `El::calibrate_baseline` (#13835): default zero-alloc, subtree
//! inheritance, descendant opt-out, memo invalidation, `text_input` exemption, and paint-only
//! glyph shifting without reshaping or layout changes.

use crate::el::{col, text, text_input};
use crate::{Env, Runtime, TextEdit, TextStyle, memo};

const INTER: &[u8] = include_bytes!("../../../assets/web/Inter-Regular.ttf");

fn node_by_key<'a, S: 'static>(rt: &'a Runtime<S>, key: &str) -> &'a crate::runtime::Node {
    rt.tree
        .walk_nodes()
        .map(|(_, n)| n)
        .find(|n| n.key.as_deref() == Some(key))
        .expect("node by key")
}

fn rect_of<S: 'static>(rt: &Runtime<S>, key: &str) -> [f32; 4] {
    rt.elements()
        .into_iter()
        .find(|e| e.key.as_deref() == Some(key))
        .expect("element by key")
        .rect
}

fn glyph_ys<S: 'static>(rt: &Runtime<S>) -> Vec<f32> {
    rt.instances
        .iter()
        .filter(|inst| inst.kind() == Some(crate::render::Kind::Glyph))
        .map(|inst| inst.rect[1])
        .collect()
}

#[test]
fn calibrate_baseline_inherits_overrides_and_invalidates_memo() {
    // Plain text allocates no cold state.
    let plain = text("Save");
    assert!(plain.cold.get().is_none());

    struct State {
        on: bool,
        edit: TextEdit,
    }
    let ts = crate::text::TextSystem::new(&[INTER], ("Inter", "Inter"));
    let mut rt = Runtime::with_text(
        State { on: true, edit: TextEdit::new("Input") },
        |s: &State, _| {
            let style = TextStyle::new(16.0, 400.0).lh(40.0);
            col()
                .w(400.0)
                .child(
                    col()
                        .calibrate_baseline(s.on)
                        .child(col().child(text("Save").key("inherited").font(style)))
                        .child(memo("memoized", 0u32, move || text("Memo").font(style)))
                        .child(
                            col()
                                .calibrate_baseline(false)
                                .child(text("OptOut").key("opt_out").font(style)),
                        )
                        .child(text_input(&s.edit, style).key("field")),
                )
                .child(text("Default").key("default").font(style))
        },
        (400.0, 300.0),
        Env::default(),
        ts,
    );
    rt.frame(0.0);
    assert!(node_by_key(&rt, "inherited").calibrate_baseline());
    assert!(node_by_key(&rt, "memoized").calibrate_baseline());
    assert!(!node_by_key(&rt, "opt_out").calibrate_baseline());
    assert!(!node_by_key(&rt, "default").calibrate_baseline());
    let rect_on = rect_of(&rt, "inherited");
    let shaped_before = rt.text.shaped;

    assert!(rt.update_if(|s, _| {
        s.on = false;
        true
    }));
    rt.frame(0.016);
    assert!(!node_by_key(&rt, "inherited").calibrate_baseline());
    assert!(!node_by_key(&rt, "memoized").calibrate_baseline());
    assert!(!node_by_key(&rt, "opt_out").calibrate_baseline());
    assert!(!node_by_key(&rt, "default").calibrate_baseline());
    assert_eq!(rect_of(&rt, "inherited"), rect_on, "layout rect must not change");
    assert_eq!(rt.text.shaped, shaped_before, "toggling calibrate_baseline must not reshape");
}

#[test]
fn calibrate_baseline_is_paint_only_and_leaves_text_input_untouched() {
    let ts = crate::text::TextSystem::new(&[INTER], ("Inter", "Inter"));
    let mut rt = Runtime::with_text(
        false,
        |on: &bool, _| {
            let style = TextStyle::new(32.0, 400.0).lh(64.0);
            col().w(300.0).child(text("H").key("lbl").font(style).calibrate_baseline(*on))
        },
        (300.0, 120.0),
        Env { scale: 2.0, ..Env::default() },
        ts,
    );
    rt.frame(0.0);
    let ys_off = glyph_ys(&rt);
    let rect_off = rect_of(&rt, "lbl");
    let shaped_off = rt.text.shaped;
    assert!(!ys_off.is_empty());

    assert!(rt.update_if(|on, _| {
        *on = true;
        true
    }));
    rt.frame(0.016);
    let ys_on = glyph_ys(&rt);
    assert_eq!(rect_of(&rt, "lbl"), rect_off);
    assert_eq!(rt.text.shaped, shaped_off);
    assert_eq!(ys_on.len(), ys_off.len());
    // Note: Inter is nearly symmetric; check non-zero painted shift via Avenir Next on macOS below.

    // Toggle back off: painted glyph positions must return bit-for-bit to the uncalibrated frame.
    assert!(rt.update_if(|on, _| {
        *on = false;
        true
    }));
    rt.frame(0.032);
    let ys_off_again = glyph_ys(&rt);
    assert_eq!(
        ys_off.iter().map(|y| y.to_bits()).collect::<Vec<_>>(),
        ys_off_again.iter().map(|y| y.to_bits()).collect::<Vec<_>>(),
    );

    // Editable `text_input` inside a calibrated container keeps its uncalibrated glyph y.
    struct InputState {
        on: bool,
        edit: TextEdit,
    }
    let ts_in = crate::text::TextSystem::new(&[INTER], ("Inter", "Inter"));
    let mut rt_in = Runtime::with_text(
        InputState { on: false, edit: TextEdit::new("H") },
        |s: &InputState, _| {
            let style = TextStyle::new(32.0, 400.0).lh(64.0);
            col().w(300.0).calibrate_baseline(s.on).child(text_input(&s.edit, style).key("inp"))
        },
        (300.0, 120.0),
        Env { scale: 2.0, ..Env::default() },
        ts_in,
    );
    rt_in.frame(0.0);
    let in_off = glyph_ys(&rt_in);
    assert!(rt_in.update_if(|s, _| {
        s.on = true;
        true
    }));
    rt_in.frame(0.016);
    let in_on = glyph_ys(&rt_in);
    assert_eq!(
        in_off.iter().map(|y| y.to_bits()).collect::<Vec<_>>(),
        in_on.iter().map(|y| y.to_bits()).collect::<Vec<_>>(),
    );
}

#[cfg(target_os = "macos")]
#[test]
fn macos_calibrate_baseline_shifts_painted_glyphs_and_reverts() {
    use crate::Family;
    let ts = crate::text::TextSystem::default();
    let mut rt = Runtime::with_text(
        false,
        |on: &bool, _| {
            let style = TextStyle::new(24.0, 400.0).lh(48.0).family(Family::Named("Avenir Next"));
            col().w(300.0).child(text("Save").key("lbl").font(style).calibrate_baseline(*on))
        },
        (300.0, 120.0),
        Env { scale: 2.0, ..Env::default() },
        ts,
    );
    rt.frame(0.0);
    let ys_off = glyph_ys(&rt);
    let rect_off = rect_of(&rt, "lbl");
    assert!(!ys_off.is_empty());

    assert!(rt.update_if(|on, _| {
        *on = true;
        true
    }));
    rt.frame(0.016);
    let ys_on = glyph_ys(&rt);
    assert_eq!(rect_of(&rt, "lbl"), rect_off);
    assert_ne!(ys_on, ys_off, "Avenir Next should visibly shift when calibrated");

    assert!(rt.update_if(|on, _| {
        *on = false;
        true
    }));
    rt.frame(0.032);
    assert_eq!(glyph_ys(&rt), ys_off, "toggling off must restore exact painted glyph y");
}
