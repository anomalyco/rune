//! Security regression tests verifying revealed `.secure()` fields, revealed `.secure()`
//! labels, `secret_input`, and text inside `.secure()` subtrees NEVER leak plaintext bytes to
//! custom [`TextMeasurer`] callbacks OR [`PaintTextRun::display`] in [`Runtime::frame_snapshot`].

use std::cell::RefCell;
use std::rc::Rc;

use crate::edit::MULTILINE_SECURE_MASK;
use crate::text::{
    CaretSide, CaretStop, FontConfig, LineEnd, MeasuredLine, MeasuredText, TextLayout,
    TextMeasureRequest, TextMeasurer, TextSystem, VisualCluster,
};
use crate::{
    Color, Cx, El, Env, FrameSnapshot, Key, KeyEvent, Mods, PaintCommand, PaintTextRun, Runtime,
    SecretInput, SecretVisibility, Span, TextEdit, TextStyle, col, rich, secret_input, text,
    text_input,
};

const INTER: &[u8] = include_bytes!("../../../../../assets/Inter-Regular.ttf");

struct RecordingGridMeasurer {
    cell_w: f32,
    line_h: f32,
    seen: Rc<RefCell<Vec<String>>>,
}

impl RecordingGridMeasurer {
    fn new(cell_w: f32, line_h: f32) -> (Rc<Self>, Rc<RefCell<Vec<String>>>) {
        let seen = Rc::new(RefCell::new(Vec::new()));
        let m = Rc::new(Self { cell_w, line_h, seen: Rc::clone(&seen) });
        (m, seen)
    }
}

impl TextMeasurer for RecordingGridMeasurer {
    fn layout(&self, req: &TextMeasureRequest<'_>) -> Option<MeasuredText> {
        self.seen.borrow_mut().push(req.display.to_owned());
        let cw = self.cell_w;
        let mut x = 0.0f32;
        let mut clusters = Vec::new();
        let mut carets = vec![CaretStop { byte: 0, side: CaretSide::Downstream, x: 0.0 }];
        for (i, ch) in req.display.char_indices() {
            let end = i + ch.len_utf8();
            clusters.push(VisualCluster { bytes: i..end, x: x..(x + cw) });
            x += cw;
            carets.push(CaretStop { byte: end, side: CaretSide::Downstream, x });
        }
        Some(MeasuredText {
            lines: vec![MeasuredLine {
                bytes: 0..req.display.len(),
                end: LineEnd::EndOfText,
                top: 0.0,
                height: self.line_h,
                baseline: self.line_h * 0.8,
                advance: x,
                full_advance: x,
                clusters,
                carets,
            }],
        })
    }
}

fn text_system_with(m: Rc<dyn TextMeasurer>) -> TextSystem {
    TextSystem::with_config(FontConfig::new().fonts(&[INTER]).system_fonts(false).measurer(m))
}

fn runs_for<'a>(snap: &'a FrameSnapshot, key: &str) -> Vec<&'a PaintTextRun> {
    snap.commands
        .iter()
        .filter_map(|c| match c {
            PaintCommand::Text(r) if r.key.as_deref() == Some(key) => Some(r),
            _ => None,
        })
        .collect()
}

fn assert_valid_masked_run(run: &PaintTextRun, expected_mask: &str) {
    assert!(run.redacted, "expected redacted=true on {run:?}");
    assert!(!run.placeholder, "expected placeholder=false on {run:?}");
    assert_eq!(run.link_url, None, "redacted run must never carry link_url");
    assert_eq!(run.display.as_ref(), expected_mask);
    assert_eq!(&run.display[run.bytes.clone()], expected_mask);
    assert!(!run.clusters.is_empty(), "expected non-empty clusters for masked run");
    let mut cursor = 0usize;
    for cl in &run.clusters {
        assert_eq!(cl.bytes.start, cursor, "disjoint full cluster coverage failed: {run:?}");
        assert!(run.display.is_char_boundary(cl.bytes.start));
        assert!(run.display.is_char_boundary(cl.bytes.end));
        assert_eq!(&run.display[cl.bytes.clone()], "•");
        cursor = cl.bytes.end;
    }
    assert_eq!(cursor, expected_mask.len());
}

fn assert_zero_leak(snap: &FrameSnapshot, seen: &[String], secrets: &[&str]) {
    for secret in secrets {
        for observed in seen {
            assert!(
                !observed.contains(secret),
                "secret {secret:?} leaked to TextMeasurer: {seen:?}"
            );
        }
        for cmd in &snap.commands {
            if let PaintCommand::Text(run) = cmd {
                assert!(
                    !run.display.contains(secret),
                    "secret {secret:?} leaked to PaintTextRun.display ({:?}): {:?}",
                    run.key,
                    run.display
                );
            }
        }
    }
}

#[test]
fn revealed_secure_text_inputs_never_leak_to_measurer_or_snapshot() {
    const SINGLE_SECRET: &str = "s3cr3t!";
    const UNICODE_SECRET: &str = "hé🙂-key";
    const MULTI_SECRET: &str = "line-one-secret\nline-two-secret\nline-three";
    const SECRET_INPUT_SINGLE: &str = "tok-alpha-9";
    const SECRET_INPUT_MULTI: &str = "pem-line-a\npem-line-b";

    struct State {
        single: TextEdit,
        unicode: TextEdit,
        multi: TextEdit,
        empty_rev: TextEdit,
        sec_single: SecretInput,
        sec_multi: SecretInput,
    }

    fn view(s: &State, _: &mut Cx<State>) -> El {
        let style = TextStyle::new(14.0, 400.0);
        col()
            .size(320.0, 360.0)
            .child(
                text_input(&s.single, style)
                    .key("single")
                    .single_line()
                    .secure()
                    .revealed(true)
                    .size(260.0, 30.0)
                    .on_edit(|st: &mut State| &mut st.single),
            )
            .child(
                text_input(&s.unicode, style)
                    .key("unicode")
                    .single_line()
                    .secure()
                    .revealed(true)
                    .size(260.0, 30.0)
                    .on_edit(|st: &mut State| &mut st.unicode),
            )
            .child(
                text_input(&s.multi, style)
                    .key("multi")
                    .secure()
                    .revealed(true)
                    .size(260.0, 80.0)
                    .on_edit(|st: &mut State| &mut st.multi),
            )
            .child(
                text_input(&s.empty_rev, style)
                    .key("empty_rev")
                    .single_line()
                    .secure()
                    .revealed(true)
                    .placeholder("Password", Color::WHITE.alpha(0.5))
                    .size(260.0, 30.0)
                    .on_edit(|st: &mut State| &mut st.empty_rev),
            )
            .child(
                secret_input(&s.sec_single, style)
                    .key("sec_single")
                    .size(260.0, 30.0)
                    .on_secret_edit(|st: &mut State| &mut st.sec_single),
            )
            .child(
                secret_input(&s.sec_multi, style)
                    .key("sec_multi")
                    .size(260.0, 60.0)
                    .on_secret_edit(|st: &mut State| &mut st.sec_multi),
            )
    }

    let (m, seen) = RecordingGridMeasurer::new(10.0, 20.0);
    let mut single = TextEdit::new(SINGLE_SECRET).secure().revealed(true);
    single.focused = true;
    single.set_selection(1, 5);
    let unicode = TextEdit::new(UNICODE_SECRET).secure().revealed(true);
    let multi = TextEdit::new(MULTI_SECRET).secure().revealed(true);
    let empty_rev = TextEdit::new("").secure().revealed(true);
    let sec_single = SecretInput::new(SECRET_INPUT_SINGLE)
        .single_line()
        .with_visibility(SecretVisibility::Revealed);
    let sec_multi = SecretInput::new(SECRET_INPUT_MULTI)
        .multiline()
        .with_visibility(SecretVisibility::Revealed);

    let mut rt = Runtime::with_text(
        State { single, unicode, multi, empty_rev, sec_single, sec_multi },
        view,
        (320.0, 360.0),
        Env::new(true, 1.0),
        text_system_with(m),
    );
    rt.window_focus(true);

    let out = rt.frame_snapshot(0.0);
    let snap = &out.snapshot;

    let forbidden = [
        SINGLE_SECRET,
        "s3cr",
        UNICODE_SECRET,
        "hé",
        "line-one",
        "line-two",
        "line-three",
        SECRET_INPUT_SINGLE,
        "tok-alpha",
        "pem-line",
    ];
    assert_zero_leak(snap, &seen.borrow(), &forbidden);
    assert_eq!(rt.core().text.atlas.rasterized(), 0);

    // Revealed fields stay on Rune's trusted Parley shaper (never CustomTextLayout),
    // preserving on-screen visual reveal while keeping TextMeasurer blind to secrets.
    for key in ["single", "unicode", "multi", "sec_single", "sec_multi"] {
        let node = rt
            .core()
            .tree
            .nodes
            .iter()
            .find(|n| n.key.as_deref() == Some(key))
            .unwrap();
        assert!(
            matches!(node.text_layout(), Some(TextLayout::Single(_))),
            "{key} must bypass TextLayout::Custom and use trusted Parley layout"
        );
    }

    // Single-line revealed secure inputs emit matching per-character bullet masks.
    let single_runs = runs_for(snap, "single");
    assert_eq!(single_runs.len(), 1);
    assert_valid_masked_run(single_runs[0], &"•".repeat(SINGLE_SECRET.chars().count()));

    let unicode_runs = runs_for(snap, "unicode");
    assert_eq!(unicode_runs.len(), 1);
    assert_valid_masked_run(unicode_runs[0], &"•".repeat(UNICODE_SECRET.chars().count()));

    let sec_single_runs = runs_for(snap, "sec_single");
    assert_eq!(sec_single_runs.len(), 1);
    assert_valid_masked_run(sec_single_runs[0], &"•".repeat(SECRET_INPUT_SINGLE.chars().count()));

    // Multi-line revealed secure inputs emit only fixed MULTILINE_SECURE_MASK (hiding length + lines).
    let multi_runs = runs_for(snap, "multi");
    assert_eq!(multi_runs.len(), 1);
    assert_valid_masked_run(multi_runs[0], MULTILINE_SECURE_MASK);

    let sec_multi_runs = runs_for(snap, "sec_multi");
    assert_eq!(sec_multi_runs.len(), 1);
    assert_valid_masked_run(sec_multi_runs[0], MULTILINE_SECURE_MASK);

    // Empty revealed secure input emits only its public placeholder, zero redacted content runs.
    let empty_runs = runs_for(snap, "empty_rev");
    assert_eq!(empty_runs.len(), 1);
    assert!(empty_runs[0].placeholder && !empty_runs[0].redacted);
    assert_eq!(empty_runs[0].display.as_ref(), "Password");

    // Keyboard navigation invokes `focused_layout`: must STILL never leak plaintext to TextMeasurer.
    rt.key(KeyEvent { key: Key::End, mods: Mods::default() });
    rt.key(KeyEvent { key: Key::Home, mods: Mods::default() });
    let out2 = rt.frame_snapshot(1.0 / 60.0);
    assert_zero_leak(&out2.snapshot, &seen.borrow(), &forbidden);
    assert_eq!(rt.core().text.atlas.rasterized(), 0);
}

#[test]
fn revealed_secure_labels_bullet_secrets_and_secure_containers_never_leak() {
    const LABEL_SECRET: &str = "sk-live-label-secret-9999";
    const RICH_SECRET: &str = "sk-rich-secret-token-7777";
    const BOXED_SECRET: &str = "boxed-container-secret";
    const BOXED_INPUT_SECRET: &str = "boxed-input-secret";
    const BULLET_SECRET: &str = "••••";

    struct State {
        revealed: bool,
        bullet_secret: TextEdit,
        boxed_input: TextEdit,
    }

    fn view(s: &State, _: &mut Cx<State>) -> El {
        let style = TextStyle::new(14.0, 400.0);
        col()
            .size(320.0, 320.0)
            .child(
                col()
                    .href("https://example.com/should-not-leak")
                    .child(
                        text(LABEL_SECRET)
                            .key("sec_label")
                            .font(style)
                            .w(120.0)
                            .truncate()
                            .secure()
                            .revealed(s.revealed),
                    ),
            )
            .child(
                rich(RICH_SECRET, vec![Span::new(0, 7).color(Color::WHITE)])
                    .key("sec_rich")
                    .font(style)
                    .w(120.0)
                    .wrap()
                    .wrap_anywhere()
                    .max_lines(2)
                    .secure()
                    .revealed(s.revealed),
            )
            .child(
                text_input(&s.bullet_secret, style)
                    .key("bullet_secret")
                    .single_line()
                    .secure()
                    .revealed(s.revealed)
                    .size(200.0, 30.0)
                    .on_edit(|st: &mut State| &mut st.bullet_secret),
            )
            .child(
                col()
                    .key("secure_box")
                    .secure()
                    .child(text(BOXED_SECRET).key("boxed_text").font(style).w(240.0))
                    .child(
                        text_input(&s.boxed_input, style)
                            .key("boxed_input")
                            .single_line()
                            .size(240.0, 30.0)
                            .on_edit(|st: &mut State| &mut st.boxed_input),
                    ),
            )
    }

    let (m, seen) = RecordingGridMeasurer::new(10.0, 20.0);
    let mut rt = Runtime::with_text(
        State {
            revealed: true,
            bullet_secret: TextEdit::new(BULLET_SECRET).secure().revealed(true),
            boxed_input: TextEdit::new(BOXED_INPUT_SECRET),
        },
        view,
        (320.0, 320.0),
        Env::new(true, 1.0),
        text_system_with(m),
    );
    let out = rt.frame_snapshot(0.0);
    let snap = &out.snapshot;

    let forbidden = [
        LABEL_SECRET,
        "sk-live",
        RICH_SECRET,
        "sk-rich",
        BOXED_SECRET,
        "boxed-container",
        BOXED_INPUT_SECRET,
        "boxed-input",
    ];
    assert_zero_leak(snap, &seen.borrow(), &forbidden);
    // Even when the revealed secret itself is literal bullets ("••••"), semantic gating must
    // bypass TextMeasurer completely (zero calls received for any revealed/secure node).
    assert!(
        seen.borrow().is_empty(),
        "no revealed secure leaf or secure-container child may invoke TextMeasurer: {:?}",
        *seen.borrow()
    );
    assert_eq!(rt.core().text.atlas.rasterized(), 0);

    // Secure labels and secure-container descendants emit fixed MULTILINE_SECURE_MASK.
    for key in ["sec_label", "sec_rich", "boxed_text", "boxed_input"] {
        let runs = runs_for(snap, key);
        assert_eq!(runs.len(), 1, "expected 1 redacted run for {key}: {runs:?}");
        assert_valid_masked_run(runs[0], MULTILINE_SECURE_MASK);
    }
    let bullet_runs = runs_for(snap, "bullet_secret");
    assert_eq!(bullet_runs.len(), 1);
    assert_valid_masked_run(bullet_runs[0], BULLET_SECRET);

    // Concealing back to hidden restores the masked TextMeasurer path while still leaking zero secrets.
    rt.update(|s, _| {
        s.revealed = false;
        s.bullet_secret.set_revealed(false);
    });
    let hidden_out = rt.frame_snapshot(1.0 / 60.0);
    assert_zero_leak(&hidden_out.snapshot, &seen.borrow(), &forbidden);
    assert!(
        seen.borrow().iter().any(|d| d == BULLET_SECRET || d == MULTILINE_SECURE_MASK),
        "hidden secure leaves should still be eligible for TextMeasurer with masked bullets: {:?}",
        *seen.borrow()
    );
}

#[test]
fn revealed_secure_field_without_custom_measurer_masks_snapshot_display() {
    const SECRET: &str = "native-parley-s3cr3t";

    struct State {
        field: TextEdit,
    }

    fn view(s: &State, _: &mut Cx<State>) -> El {
        let style = TextStyle::new(14.0, 400.0);
        col().size(280.0, 80.0).child(
            text_input(&s.field, style)
                .key("secret")
                .single_line()
                .secure()
                .revealed(true)
                .size(240.0, 32.0)
                .on_edit(|st: &mut State| &mut st.field),
        )
    }

    let mut rt = Runtime::new(
        State { field: TextEdit::new(SECRET).secure().revealed(true) },
        view,
        (280.0, 80.0),
        Env::new(true, 1.0),
    );
    let cached_before = rt.core().text.cached_layout_count();
    let out = rt.frame_snapshot(0.0);
    let runs = runs_for(&out.snapshot, "secret");
    assert_eq!(runs.len(), 1);
    assert_valid_masked_run(runs[0], &"•".repeat(SECRET.chars().count()));
    assert!(!runs[0].display.contains(SECRET));
    assert_eq!(rt.core().text.atlas.rasterized(), 0);
    assert_eq!(
        rt.core().text.cached_layout_count(),
        cached_before,
        "revealed secure shaping and snapshot masking must leave zero cached layouts"
    );
}