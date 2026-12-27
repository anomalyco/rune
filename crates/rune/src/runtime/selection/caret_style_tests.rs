//! Deterministic unit tests for [`CaretStyle`] geometry, centering, single-line horizontal
//! scroll-reveal, smooth cosine opacity pulsing, Reduce Motion fallbacks, clamping,
//! `same_visual` / memo reuse, `PaintKeep` epoch preservation, and size invariants (#3949).

use std::time::Duration;

use crate::runtime::AnimSource;
use crate::runtime::commit::memo_reuse::same_visual;
use crate::runtime::selection::blink::{IDLE_TIMEOUT_SECS, PULSE_MIN_ALPHA, pulse_alpha};
use crate::{
    CaretShape, CaretStyle, Color, Cx, El, Env, Ime, Key, KeyEvent, Mods, Runtime, TextEdit, TextGeometryLine,
    TextStyle, Tx, col, el, memo, text, text_input,
};

const CARET_COLOR: Color = Color { r: 1.0, g: 0.0, b: 0.0, a: 1.0 };
const SEL_COLOR: Color = Color { r: 0.2, g: 0.4, b: 0.9, a: 0.3 };

fn find_caret_instances<S: 'static>(rt: &Runtime<S>) -> Vec<crate::render::Instance> {
    rt.instances
        .iter()
        .copied()
        .filter(|q| {
            q.kind() == Some(crate::render::Kind::Rect)
                && q.fill[3] > 0.0
                && q.fill[0] > 0.0
                && q.fill[1].abs() < 0.01
                && q.fill[2].abs() < 0.01
                && (q.fill[0] - q.fill[3]).abs() < 0.02
        })
        .collect()
}

fn single_caret<S: 'static>(rt: &Runtime<S>) -> crate::render::Instance {
    let found = find_caret_instances(rt);
    assert_eq!(found.len(), 1, "expected 1 red caret quad, found {}: {found:?}", found.len());
    found[0]
}

#[test]
fn struct_literal_default_and_builder_parity() {
    let mut mutated = CaretStyle::default();
    mutated.width = 2.5;
    mutated.inset = 1.5;
    mutated.radius = 1.25;
    mutated.pulse = Some(Duration::from_millis(1200));
    let built = CaretStyle::new()
        .width(2.5)
        .inset(1.5)
        .radius(1.25)
        .pulse(Duration::from_millis(1200));
    assert_eq!(mutated, built);
    assert_eq!(built.with_pulse(None).pulse, None);
    assert_eq!(CaretStyle::default(), CaretStyle::DEFAULT);
    assert!(CaretStyle::default().is_default());
    assert_eq!(CaretStyle::DEFAULT.width, 1.5);
    assert_eq!(CaretStyle::DEFAULT.inset, 0.0);
    assert_eq!(CaretStyle::DEFAULT.radius, 0.0);
    assert_eq!(CaretStyle::DEFAULT.pulse, None);
    assert_eq!(CaretStyle::DEFAULT.shape, CaretShape::Bar);
    assert_eq!(CaretStyle::DEFAULT.ink, None);
    assert_eq!(CaretStyle::new().block_ink(Color::WHITE), Color::BLACK);
    assert_eq!(CaretStyle::new().block_ink(Color::BLACK), Color::WHITE);
    assert_eq!(CaretStyle::new().ink(Color::WHITE).block_ink(Color::WHITE), Color::WHITE);
    assert!(!CaretStyle::new().shape(CaretShape::Block).is_default());
    assert!(!CaretStyle::new().shape(CaretShape::Underline).is_default());
}

#[test]
fn invalid_negative_nan_and_infinite_values_clamp_safely() {
    let weird = CaretStyle::new()
        .width(f32::NAN)
        .inset(f32::NAN)
        .radius(f32::NAN)
        .pulse(Duration::ZERO)
        .sanitized();
    assert_eq!(weird, CaretStyle::DEFAULT);
    assert!(weird.is_default());

    let inf = CaretStyle::new()
        .width(f32::INFINITY)
        .inset(f32::INFINITY)
        .radius(f32::NEG_INFINITY)
        .pulse(Duration::from_secs(999))
        .sanitized();
    assert_eq!(inf.width, CaretStyle::DEFAULT_WIDTH);
    assert_eq!(inf.inset, 0.0);
    assert_eq!(inf.radius, 0.0);
    assert_eq!(inf.pulse, Some(CaretStyle::MAX_PULSE));

    let neg = CaretStyle::new()
        .width(-5.0)
        .inset(-3.0)
        .radius(-2.0)
        .pulse(Duration::from_millis(5))
        .sanitized();
    assert_eq!(neg.width, CaretStyle::MIN_WIDTH);
    assert_eq!(neg.inset.to_bits(), 0.0_f32.to_bits());
    assert_eq!(neg.radius.to_bits(), 0.0_f32.to_bits());
    assert_eq!(neg.pulse, Some(CaretStyle::MIN_PULSE));

    let neg_zero = CaretStyle::new()
        .width(0.0)
        .inset(-0.0)
        .radius(-0.0)
        .sanitized();
    assert_eq!(neg_zero.width, CaretStyle::MIN_WIDTH);
    assert_eq!(neg_zero.inset.to_bits(), 0.0_f32.to_bits());
    assert_eq!(neg_zero.radius.to_bits(), 0.0_f32.to_bits());

    let huge = CaretStyle::new()
        .width(500.0)
        .inset(9999.0)
        .radius(500.0)
        .sanitized();
    assert_eq!(huge.width, CaretStyle::MAX_WIDTH);
    assert_eq!(huge.inset, CaretStyle::MAX_INSET);
    assert_eq!(huge.radius, CaretStyle::MAX_RADIUS);
}

#[test]
fn block_and_underline_caret_shapes_cover_cluster_and_fallback() {
    struct S {
        edit: TextEdit,
        style: CaretStyle,
    }
    fn view(s: &S, _: &mut Cx<S>) -> El {
        col().size(240.0, 60.0).child(
            text_input(&s.edit, TextStyle::new(16.0, 400.0).lh(24.0))
                .key("field")
                .size(220.0, 40.0)
                .caret(CARET_COLOR, SEL_COLOR)
                .caret_style(s.style)
                .on_edit(|s: &mut S| &mut s.edit),
        )
    }

    let mut edit = TextEdit::new("W");
    edit.focused = true;
    edit.set_selection(0, 0);
    let mut rt = Runtime::new(
        S { edit, style: CaretStyle::new().shape(CaretShape::Block) },
        view,
        (240.0, 60.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    let block_q = single_caret(&rt);
    assert!(block_q.rect[2] > 4.0, "block caret should cover 'W', got {:?}", block_q.rect);

    // Underline matches the block's width and uses CaretStyle::width as its thickness.
    rt.update(|s, _| s.style = CaretStyle::new().shape(CaretShape::Underline).width(3.0));
    rt.frame(0.0);
    let under_q = single_caret(&rt);
    assert_eq!(under_q.rect[2], block_q.rect[2]);
    assert_eq!(under_q.rect[3], 3.0);
    assert!(((under_q.rect[1] + under_q.rect[3]) - (block_q.rect[1] + block_q.rect[3])).abs() < 1e-3);

    // At end of text, block caret falls back to a positive default cell width.
    rt.update(|s, _| {
        s.style = CaretStyle::new().shape(CaretShape::Block);
        s.edit.set_selection(1, 1);
    });
    rt.frame(0.0);
    let eof_q = single_caret(&rt);
    assert!(eof_q.rect[2] >= 4.0, "EOF block caret should use fallback width, got {:?}", eof_q.rect);
}

#[test]
fn default_caret_unchanged_and_custom_geometry_reflected_in_painted_quad() {
    struct S {
        edit: TextEdit,
        style: Option<CaretStyle>,
    }
    fn view(s: &S, _: &mut Cx<S>) -> El {
        let mut field = text_input(&s.edit, TextStyle::new(16.0, 400.0).lh(24.0))
            .key("field")
            .size(220.0, 40.0)
            .caret(CARET_COLOR, SEL_COLOR)
            .on_edit(|s: &mut S| &mut s.edit);
        if let Some(st) = s.style {
            field = field.caret_style(st);
        }
        col().size(240.0, 60.0).child(field)
    }

    let mut edit = TextEdit::new("hello world");
    edit.focused = true;
    edit.set_selection(5, 5);
    let mut rt = Runtime::new(S { edit, style: None }, view, (240.0, 60.0), Env::new(true, 1.0));
    rt.frame(0.0);
    let unset_quad = single_caret(&rt);
    assert_eq!(unset_quad.rect[2], 2.0, "default 1.5 pt rounds to 2 px at 1x scale");
    assert_eq!(unset_quad.radii, [0.0; 4]);

    // Explicit CaretStyle::default() matches unset bit-for-bit.
    rt.update(|s, _| s.style = Some(CaretStyle::default()));
    rt.frame(0.0);
    let def_quad = single_caret(&rt);
    assert_eq!(def_quad.rect.map(f32::to_bits), unset_quad.rect.map(f32::to_bits));
    assert_eq!(def_quad.radii, [0.0; 4]);

    // Custom width, vertical inset, and pill corner radius.
    let custom = CaretStyle::new().width(4.0).inset(3.0).radius(2.0);
    rt.update(|s, _| s.style = Some(custom));
    rt.frame(0.0);
    let q = single_caret(&rt);
    assert_eq!(q.rect[2], 4.0, "custom width reflected in painted quad");
    assert!((q.rect[1] - (unset_quad.rect[1] + 3.0)).abs() < 1e-3, "top shifted by +inset");
    assert!((q.rect[3] - (unset_quad.rect[3] - 6.0)).abs() < 1e-3, "height reduced by 2*inset");
    // Midpoint stays vertically centered.
    let mid_default = unset_quad.rect[1] + unset_quad.rect[3] * 0.5;
    let mid_custom = q.rect[1] + q.rect[3] * 0.5;
    assert!((mid_custom - mid_default).abs() < 1e-3);
    // Horizontal centering shifts wider caret left relative to unshifted glyph edge.
    assert!(
        q.rect[0] < unset_quad.rect[0],
        "centered 4 pt caret ({}) should start left of unshifted default ({})",
        q.rect[0],
        unset_quad.rect[0]
    );
    assert_eq!(q.radii, [2.0; 4], "corner radius reflected in painted quad");

    // Excessive radius caps cleanly at half of min(width, height), and huge inset keeps >= 1 px height.
    rt.update(|s, _| {
        s.style = Some(CaretStyle::new().width(3.0).inset(500.0).radius(99.0));
    });
    rt.frame(0.0);
    let clamped = single_caret(&rt);
    assert_eq!(clamped.rect[2], 3.0);
    assert!((clamped.rect[3] - 1.0).abs() < 1e-3, "huge inset clamps to 1 px height, got {}", clamped.rect[3]);
    assert_eq!(clamped.radii, [0.5; 4], "radius caps at half of min(w, h) = 0.5");

    // HiDPI (2x) scales width, inset, and radius properly.
    rt.set_viewport((240.0, 60.0), 2.0);
    rt.update(|s, _| {
        s.style = Some(CaretStyle::new().width(2.5).inset(2.0).radius(1.25));
    });
    rt.frame(0.0);
    let hidpi = single_caret(&rt);
    assert_eq!(hidpi.rect[2], 5.0, "2.5 pt * 2x = 5 px");
    assert_eq!(hidpi.radii, [2.5; 4], "1.25 pt * 2x = 2.5 px pill cap");

    // At byte 0, centered wide caret clamps to the left edge so it is not clipped.
    rt.set_viewport((240.0, 60.0), 1.0);
    rt.update(|s, _| {
        s.edit.set_selection(0, 0);
        s.style = Some(CaretStyle::new().width(6.0).radius(3.0));
    });
    rt.frame(0.0);
    let at_start = single_caret(&rt);
    assert!(at_start.rect[0] >= 0.0, "wide caret at byte 0 must not clip left: {:?}", at_start.rect);
    assert_eq!(at_start.rect[2], 6.0);
    assert_eq!(at_start.radii, [3.0; 4]);
}

#[test]
fn single_line_horizontal_scroll_reveal_accounts_for_wide_caret() {
    struct S {
        edit: TextEdit,
        width: f32,
    }
    fn view(s: &S, _: &mut Cx<S>) -> El {
        col().size(120.0, 50.0).child(
            text_input(&s.edit, TextStyle::new(14.0, 400.0))
                .key("sl")
                .single_line()
                .size(80.0, 32.0)
                .caret(CARET_COLOR, SEL_COLOR)
                .caret_style(CaretStyle::new().width(s.width))
                .on_edit(|s: &mut S| &mut s.edit),
        )
    }

    let long = "abcdefghijklmnopqrstuvwxyz0123456789";
    let mut edit = TextEdit::new(long);
    edit.focused = true;
    edit.set_selection(long.len(), long.len());
    let mut rt = Runtime::new(S { edit, width: 8.0 }, view, (120.0, 50.0), Env::new(true, 1.0));
    rt.frame(0.0);
    let q_end = single_caret(&rt);
    assert_eq!(q_end.rect[2], 8.0);
    assert!(
        q_end.rect[0] >= 0.0 && q_end.rect[0] + q_end.rect[2] <= 80.5,
        "wide caret at end of single-line field must stay inside [0, 80]: {:?}",
        q_end.rect
    );

    // Move caret back to start; full 8 pt width stays inside [0, 80].
    rt.update(|s, _| s.edit.set_selection(0, 0));
    rt.frame(0.0);
    let q_start = single_caret(&rt);
    assert!(
        q_start.rect[0] >= 0.0 && q_start.rect[0] + q_start.rect[2] <= 80.5,
        "wide caret at start of single-line field must stay inside [0, 80]: {:?}",
        q_start.rect
    );

    // Scrolled mid-string: moving left reveals the left half of the centered wide caret.
    rt.update(|s, _| s.edit.set_selection(long.len(), long.len()));
    rt.frame(0.0);
    for _ in 0..18 {
        rt.key(KeyEvent::from(Key::Left));
        rt.frame(0.0);
        let q = single_caret(&rt);
        assert!(
            q.rect[0] >= -0.5 && q.rect[0] + q.rect[2] <= 80.5,
            "wide caret clipped while stepping left: {:?}",
            q.rect
        );
    }
}

#[test]
fn secondary_carets_text_geometry_and_caret_browsing_use_caret_style() {
    struct Multi {
        edit: TextEdit,
    }
    let mut edit = TextEdit::new("alpha beta gamma");
    edit.focused = true;
    edit.set_selection(2, 2);
    edit.add_caret(10);
    const MULTI_STYLE: CaretStyle = CaretStyle::new().width(4.0).inset(2.0).radius(2.0);
    let mut rt = Runtime::new(
        Multi { edit },
        |s: &Multi, _| {
            col().size(240.0, 60.0).child(
                text_input(&s.edit, TextStyle::new(14.0, 400.0).lh(22.0))
                    .size(220.0, 40.0)
                    .caret(CARET_COLOR, SEL_COLOR)
                    .caret_style(MULTI_STYLE)
                    .on_edit(|s: &mut Multi| &mut s.edit),
            )
        },
        (240.0, 60.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    let carets = find_caret_instances(&rt);
    assert_eq!(carets.len(), 2, "primary + secondary carets should both paint");
    for q in &carets {
        assert_eq!(q.rect[2], 4.0);
        assert_eq!(q.radii, [2.0; 4]);
    }
    assert!((carets[0].rect[3] - carets[1].rect[3]).abs() < 1e-3);

    // Custom El::text_geometry field.
    let mut g_edit = TextEdit::new("ab");
    g_edit.focused = true;
    g_edit.set_selection(1, 1);
    let mut grt = Runtime::new(
        Multi { edit: g_edit },
        |s: &Multi, _| {
            let lines = vec![TextGeometryLine {
                range: 0..2,
                rect: [0.0, 0.0, 40.0, 20.0],
                carets: vec![0.0, 10.0, 20.0],
            }];
            col().size(120.0, 40.0).child(
                text_input(&s.edit, TextStyle::new(14.0, 400.0))
                    .key("geom")
                    .size(100.0, 30.0)
                    .caret(CARET_COLOR, SEL_COLOR)
                    .caret_style(CaretStyle::new().width(4.0).inset(2.0).radius(2.0))
                    .text_geometry(lines)
                    .on_edit(|s: &mut Multi| &mut s.edit),
            )
        },
        (120.0, 40.0),
        Env::new(true, 1.0),
    );
    grt.frame(0.0);
    let gq = single_caret(&grt);
    assert_eq!(gq.rect, [8.0, 4.0, 4.0, 12.0]);
    assert_eq!(gq.radii, [2.0; 4]);

    // Selectable text with caret_browsing(true).
    let mut brt = Runtime::new(
        (),
        |_, _| {
            col().size(200.0, 40.0).child(
                text("browse me")
                    .key("browse")
                    .font(TextStyle::new(14.0, 400.0).lh(20.0))
                    .selectable(true)
                    .caret_browsing(true)
                    .caret(CARET_COLOR, SEL_COLOR)
                    .caret_style(CaretStyle::new().width(3.0).inset(1.0).radius(1.5)),
            )
        },
        (200.0, 40.0),
        Env::new(true, 1.0),
    );
    brt.frame(0.0);
    let r = brt.elements().into_iter().find(|e| e.key.as_deref() == Some("browse")).unwrap().rect;
    brt.pointer_down(r[0] + 1.0, r[1] + r[3] * 0.5);
    brt.pointer_up(r[0] + 1.0, r[1] + r[3] * 0.5);
    brt.frame(0.0);
    assert!(
        find_caret_instances(&brt).is_empty(),
        "plain pointer click on caret_browsing(true) must hide painted caret by default",
    );
    assert!(
        brt.elements().into_iter().find(|e| e.key.as_deref() == Some("browse")).unwrap().caret.is_some(),
        "logical ElementInfo::caret must remain populated on pointer focus",
    );
    assert!(
        brt.core().caret_browse_endpoints().is_some(),
        "accessibility caret_browse_endpoints must remain populated on pointer focus",
    );
    brt.key(KeyEvent::from(Key::Right));
    brt.frame(0.0);
    let bq = single_caret(&brt);
    assert_eq!(bq.rect[2], 3.0);
    assert_eq!(bq.radii, [1.5; 4]);
}

#[test]
fn smooth_pulse_opacity_curve_resets_and_differs_from_hard_blink() {
    struct S {
        edit: TextEdit,
        style: CaretStyle,
        blink: bool,
        reduced: bool,
        cached: bool,
    }
    fn view(s: &S, cx: &mut Cx<S>) -> El {
        if s.reduced {
            cx.reduced_motion(true);
        }
        let mut field = text_input(&s.edit, TextStyle::new(14.0, 400.0))
            .key("field")
            .size(200.0, 40.0)
            .caret(CARET_COLOR, SEL_COLOR)
            .caret_blink(s.blink)
            .caret_style(s.style)
            .on_edit(|s: &mut S| &mut s.edit);
        if s.cached {
            field = col().key("cached").size(200.0, 40.0).cache().child(field);
        }
        col().size(220.0, 60.0).child(field)
    }

    let mut edit = TextEdit::new("hello");
    edit.focused = true;
    let pulse_style = CaretStyle::new().width(2.0).radius(1.0).pulse(Duration::from_secs(1));
    let mut rt = Runtime::new(
        S { edit, style: pulse_style, blink: true, reduced: false, cached: false },
        view,
        (220.0, 60.0),
        Env::new(true, 1.0),
    );
    rt.window_focus(true);
    rt.frame(0.0);
    let commits_at_focus = rt.stats.commits;

    // t = 0.0: starts at full opacity, requests continuous frames via CARET_PULSE, zero discrete wake.
    assert!((single_caret(&rt).fill[3] - 1.0).abs() < 1e-4);
    assert!(rt.animating, "smooth pulse must request continuous frames");
    assert_ne!(rt.core().motion.anim_sources() & AnimSource::CARET_PULSE, 0);
    assert_eq!(rt.wake_deadline(), None, "smooth pulse does not arm discrete blink wakes");

    // Quarter cycle (t = 0.25 s): smooth midpoint opacity without view rebuild.
    rt.frame(0.25);
    let mid = pulse_alpha(0.25, 1.0);
    assert!(mid > PULSE_MIN_ALPHA && mid < 1.0);
    assert!((single_caret(&rt).fill[3] - mid).abs() < 1e-3);
    assert_eq!(rt.stats.commits, commits_at_focus, "pulsing must not re-run the view");

    // Half cycle (t = 0.50 s): trough at PULSE_MIN_ALPHA (unlike hard blink which disappears).
    rt.frame(0.25);
    assert!((single_caret(&rt).fill[3] - PULSE_MIN_ALPHA).abs() < 1e-3);
    assert_eq!(rt.stats.commits, commits_at_focus);

    // Three-quarter cycle (t = 0.75 s): rises symmetrically back to midpoint.
    rt.frame(0.25);
    assert!((single_caret(&rt).fill[3] - mid).abs() < 1e-3);

    // Full cycle (t = 1.00 s): back to full opacity.
    rt.frame(0.25);
    assert!((single_caret(&rt).fill[3] - 1.0).abs() < 1e-3);

    // Typing at trough immediately resets opacity to 1.0.
    rt.frame(0.5);
    assert!((single_caret(&rt).fill[3] - PULSE_MIN_ALPHA).abs() < 1e-3);
    rt.key(KeyEvent::from(Key::Text("!".into())));
    rt.frame(0.0);
    assert!((single_caret(&rt).fill[3] - 1.0).abs() < 1e-4, "typing must snap pulse back to 1.0");

    // Caret arrow movement at trough immediately resets opacity to 1.0.
    rt.frame(0.5);
    assert!((single_caret(&rt).fill[3] - PULSE_MIN_ALPHA).abs() < 1e-3);
    rt.key(KeyEvent::from(Key::Left));
    rt.frame(0.0);
    assert!((single_caret(&rt).fill[3] - 1.0).abs() < 1e-4, "caret move must snap pulse back to 1.0");

    // System reduced motion keeps caret solid with zero animation or wakes.
    rt.frame(0.5);
    rt.set_system_reduced_motion(true);
    rt.frame(0.0);
    assert!((single_caret(&rt).fill[3] - 1.0).abs() < 1e-4, "system reduced motion must stay solid");
    assert!(!rt.animating, "system reduced motion must stop pulsing animation");
    assert_eq!(rt.wake_deadline(), None);
    rt.set_system_reduced_motion(false);
    rt.frame(0.0);
    assert!(rt.animating);

    // View-level cx.reduced_motion(true) also holds solid.
    rt.update(|s, _| s.reduced = true);
    rt.frame(0.5);
    assert!((single_caret(&rt).fill[3] - 1.0).abs() < 1e-4, "cx.reduced_motion must stay solid");
    assert!(!rt.animating);
    assert_eq!(rt.wake_deadline(), None);
    rt.update(|s, _| s.reduced = false);
    rt.frame(0.0);
    assert!(rt.animating);

    // El::caret_blink(false), OS blink disabled, IME preedit, range selection, and window blur all stop pulsing.
    rt.update(|s, _| s.blink = false);
    rt.frame(0.5);
    assert!((single_caret(&rt).fill[3] - 1.0).abs() < 1e-4);
    assert!(!rt.animating);
    rt.update(|s, _| s.blink = true);
    rt.frame(0.0);
    assert!(rt.animating);

    rt.set_system_caret_blink(None);
    rt.frame(0.5);
    assert!((single_caret(&rt).fill[3] - 1.0).abs() < 1e-4);
    assert!(!rt.animating);
    rt.set_system_caret_blink(Some((0.5, 0.5)));
    rt.frame(0.0);
    assert!(rt.animating);

    rt.ime(Ime::Preedit("ka".into(), Some((2, 2)), Vec::new()));
    rt.frame(0.5);
    assert!((single_caret(&rt).fill[3] - 1.0).abs() < 1e-4);
    assert!(!rt.animating);
    rt.ime(Ime::Commit("か".into()));
    rt.frame(0.0);
    assert!(rt.animating);

    rt.key(KeyEvent { key: Key::Left, mods: Mods { shift: true, ..Mods::default() } });
    rt.frame(0.0);
    assert!(find_caret_instances(&rt).is_empty());
    assert!(!rt.animating);
    rt.key(KeyEvent::from(Key::Right));
    rt.frame(0.0);
    assert!(rt.animating);

    rt.window_focus(false);
    rt.frame(0.0);
    assert!(find_caret_instances(&rt).is_empty());
    assert!(!rt.animating);
    rt.window_focus(true);
    rt.frame(0.0);
    assert!((single_caret(&rt).fill[3] - 1.0).abs() < 1e-4);
    assert!(rt.animating);

    // 60 s idle cutoff rests solid and stops animating.
    rt.frame(IDLE_TIMEOUT_SECS);
    assert!((single_caret(&rt).fill[3] - 1.0).abs() < 1e-4);
    assert!(!rt.animating);
    assert_eq!(rt.wake_deadline(), None);

    // Switching back to pulse: None restores hard blink (discrete wake, animating == false).
    rt.update(|s, _| s.style.pulse = None);
    rt.key(KeyEvent::from(Key::Text("x".into())));
    rt.frame(0.0);
    assert!(!rt.animating, "hard blink must not animate continuously");
    assert!(rt.wake_deadline().is_some(), "hard blink must arm discrete wake");
    rt.frame(0.5);
    assert!(find_caret_instances(&rt).is_empty(), "hard blink hides caret at off phase");

    // Focused field inside El::cache() stays live while pulsing.
    let mut cached_edit = TextEdit::new("cached");
    cached_edit.focused = true;
    let mut crt = Runtime::new(
        S { edit: cached_edit, style: pulse_style, blink: true, reduced: false, cached: true },
        view,
        (220.0, 60.0),
        Env::new(true, 1.0),
    );
    crt.window_focus(true);
    crt.frame(0.0);
    assert!((single_caret(&crt).fill[3] - 1.0).abs() < 1e-4);
    assert!(crt.animating);
    crt.frame(0.5);
    assert!((single_caret(&crt).fill[3] - PULSE_MIN_ALPHA).abs() < 1e-3, "cached subtree must pulse");
    crt.frame(0.5);
    assert!((single_caret(&crt).fill[3] - 1.0).abs() < 1e-3);
}

#[test]
fn headless_unfocused_pulse_stays_solid_without_animation() {
    struct S {
        edit: TextEdit,
    }
    let mut edit = TextEdit::new("still");
    edit.focused = true;
    let mut rt = Runtime::new(
        S { edit },
        |s: &S, _| {
            col().size(180.0, 40.0).child(
                text_input(&s.edit, TextStyle::new(14.0, 400.0))
                    .size(160.0, 32.0)
                    .caret(CARET_COLOR, SEL_COLOR)
                    .caret_style(CaretStyle::new().pulse(Duration::from_secs(1)))
                    .on_edit(|s: &mut S| &mut s.edit),
            )
        },
        (180.0, 40.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    rt.frame(0.5);
    assert!((single_caret(&rt).fill[3] - 1.0).abs() < 1e-4);
    assert!(!rt.animating);
    assert_eq!(rt.wake_deadline(), None);
}

#[test]
fn same_visual_memo_reuse_and_keep_epoch_respect_caret_style() {
    // Visual itself is untouched by caret_style (stored cold on InputSpec / TextCold).
    let plain = text("alpha").selectable(true);
    let styled = text("alpha").selectable(true).caret_style(CaretStyle::new().width(3.0).radius(1.5));
    assert!(same_visual(&plain.vis, &styled.vis));

    // Applying CaretStyle::default() to a fresh text does not allocate TextCold.
    let def_styled = text("alpha").selectable(true).caret_style(CaretStyle::default());
    assert!(def_styled.text.as_ref().unwrap().cold.get().is_none());

    // Calling caret_style(default) after a custom style clears it back to None.
    let reset = styled.caret_style(CaretStyle::default());
    assert_eq!(reset.text.as_ref().unwrap().cold.caret_style, None);

    // Non-text elements safely ignore caret_style.
    let box_el = el().size(20.0, 20.0).caret_style(CaretStyle::new().width(4.0));
    assert!(same_visual(&el().size(20.0, 20.0).vis, &box_el.vis));

    // PaintKeep epoch preservation preserves epoch when CaretStyle is unchanged and invalidates
    // it when width, inset, radius, or pulse changes.
    struct EpochState {
        style: Option<CaretStyle>,
        tick: u32,
    }
    let mut rt = Runtime::new(
        EpochState { style: Some(CaretStyle::new().width(2.0).inset(1.0).radius(1.0)), tick: 0 },
        |s: &EpochState, _| {
            let mut t = text("memo text").key("t").selectable(true).caret_browsing(true);
            if let Some(st) = s.style {
                t = t.caret_style(st);
            }
            col().size(200.0, 60.0).child(t).child(text(format!("{}", s.tick)).key("counter"))
        },
        (200.0, 60.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    let epoch_of = |rt: &Runtime<EpochState>| {
        rt.tree.walk_nodes().map(|(_, n)| n).find(|n| n.key.as_deref() == Some("t")).unwrap().epoch
    };
    let e0 = epoch_of(&rt);

    // Unrelated commit with identical CaretStyle preserves epoch.
    rt.update(|s, _| s.tick += 1);
    rt.frame(0.0);
    assert_eq!(epoch_of(&rt), e0, "identical CaretStyle should preserve paint epoch");

    // Changing each field invalidates the paint epoch.
    for next in [
        Some(CaretStyle::new().width(3.0).inset(1.0).radius(1.0)),
        Some(CaretStyle::new().width(3.0).inset(2.0).radius(1.0)),
        Some(CaretStyle::new().width(3.0).inset(2.0).radius(1.5)),
        Some(CaretStyle::new().width(3.0).inset(2.0).radius(1.5).pulse(Duration::from_secs(1))),
        None,
    ] {
        let prev = epoch_of(&rt);
        rt.update(|s, _| s.style = next);
        rt.frame(0.0);
        assert_ne!(epoch_of(&rt), prev, "changing CaretStyle to {next:?} must bust paint epoch");
    }

    // Memo reuse: applying CaretStyle::default() post-memo keeps reuse; applying a custom
    // CaretStyle clones SharedBox<TextSpec> and rejects reuse so the new style takes effect.
    struct MemoState {
        post_style: Option<CaretStyle>,
        tick: u32,
    }
    let mut mrt = Runtime::new(
        MemoState { post_style: None, tick: 0 },
        |s: &MemoState, _| {
            let mut m = memo("careted", 1u32, || text("cached text").selectable(true).caret_browsing(true));
            if let Some(st) = s.post_style {
                m = m.caret_style(st);
            }
            col().size(200.0, 60.0).child(m.key("m")).child(text(format!("{}", s.tick)))
        },
        (200.0, 60.0),
        Env::new(true, 1.0),
    );
    mrt.frame(0.0);
    mrt.update(|s, _| {
        s.post_style = Some(CaretStyle::default());
        s.tick += 1;
    });
    mrt.frame(0.0);
    let m_node = mrt.tree.walk_nodes().map(|(_, n)| n).find(|n| n.key.as_deref() == Some("m")).unwrap();
    assert_eq!(m_node.text().unwrap().cold.caret_style, None);

    let custom = CaretStyle::new().width(3.5).radius(1.75);
    mrt.update(|s, _| {
        s.post_style = Some(custom);
        s.tick += 1;
    });
    mrt.frame(0.0);
    let m_node = mrt.tree.walk_nodes().map(|(_, n)| n).find(|n| n.key.as_deref() == Some("m")).unwrap();
    assert_eq!(m_node.text().unwrap().cold.caret_style, Some(custom));
}

#[test]
fn caret_browsing_pointer_opt_in_and_group_modality_flip_invalidation() {
    let mut prt = Runtime::new(
        (),
        |_, _| {
            col().size(200.0, 40.0).child(
                text("always browse")
                    .key("browse")
                    .font(TextStyle::new(14.0, 400.0).lh(20.0))
                    .selectable(true)
                    .caret_browsing(true)
                    .caret_on_pointer_focus()
                    .caret(CARET_COLOR, SEL_COLOR)
                    .caret_style(CaretStyle::new().width(3.0).inset(1.0).radius(1.5)),
            )
        },
        (200.0, 40.0),
        Env::new(true, 1.0),
    );
    prt.frame(0.0);
    let pr = prt.elements().into_iter().find(|e| e.key.as_deref() == Some("browse")).unwrap().rect;
    prt.pointer_down(pr[0] + 1.0, pr[1] + pr[3] * 0.5);
    prt.pointer_up(pr[0] + 1.0, pr[1] + pr[3] * 0.5);
    prt.frame(0.0);
    let pq = single_caret(&prt);
    assert_eq!(pq.rect[2], 3.0);
    assert_eq!(pq.radii, [1.5; 4]);

    let mut grt = Runtime::new(
        (),
        |_, _| {
            col()
                .key("doc")
                .size(200.0, 60.0)
                .selection_group(true)
                .caret_browsing(true)
                .child(
                    text("first line")
                        .key("p1")
                        .font(TextStyle::new(14.0, 400.0).lh(20.0))
                        .selectable(true)
                        .caret(CARET_COLOR, SEL_COLOR),
                )
        },
        (200.0, 60.0),
        Env::new(true, 1.0),
    );
    grt.frame(0.0);
    grt.key(KeyEvent::from(Key::Tab));
    grt.frame(0.0);
    let _ = single_caret(&grt);
    grt.frame(0.0);
    let r = grt.elements().into_iter().find(|e| e.key.as_deref() == Some("p1")).unwrap().rect;
    grt.pointer_down(r[0] + 1.0, r[1] + r[3] * 0.5);
    grt.pointer_up(r[0] + 1.0, r[1] + r[3] * 0.5);
    grt.frame(0.0);
    assert!(
        find_caret_instances(&grt).is_empty(),
        "flipping keyboard focus modality off on selection_group must dirty and hide painted caret",
    );
    grt.key(KeyEvent::from(Key::Right));
    grt.frame(0.0);
    let _ = single_caret(&grt);
}

#[test]
fn type_size_invariants_preserved() {
    assert_eq!(std::mem::size_of::<El>(), 160);
    assert!(std::mem::size_of::<Tx>() <= 400);
    #[cfg(target_pointer_width = "64")]
    assert_eq!(std::mem::size_of::<crate::el::TextSpec>(), 112);
}