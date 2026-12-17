//! Security regression tests verifying revealed `.secure()` fields, revealed `.secure()`
//! labels, `secret_input`, and text inside `.secure()` subtrees NEVER leak plaintext bytes,
//! character widths, cache entries, or placeholder traffic to custom [`TextMeasurer`] callbacks,
//! shared Parley caches, or serialized [`FrameSnapshot`] output.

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

pub(super) const INTER: &[u8] = include_bytes!("../../../../../assets/Inter-Regular.ttf");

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

pub(super) fn runs_for<'a>(snap: &'a FrameSnapshot, key: &str) -> Vec<&'a PaintTextRun> {
    snap.commands
        .iter()
        .filter_map(|c| match c {
            PaintCommand::Text(r) if r.key.as_deref() == Some(key) => Some(r),
            _ => None,
        })
        .collect()
}

fn color_json(c: Color) -> rune_json::Value {
    rune_json::json!([c.r, c.g, c.b, c.a])
}

/// Serializes the complete [`FrameSnapshot`] (every command, text run, cluster, link URL,
/// diagnostic, caret, fill, icon, and image metadata) to JSON for exhaustive zero-leak assertions.
pub(super) fn snapshot_to_json(snap: &FrameSnapshot) -> rune_json::Value {
    let commands: Vec<rune_json::Value> = snap
        .commands
        .iter()
        .map(|cmd| match cmd {
            PaintCommand::PushTransform(m) => rune_json::json!({ "op": "PushTransform", "m": *m }),
            PaintCommand::PushClip(b) => rune_json::json!({ "op": "PushClip", "rect": b.rect, "radii": b.radii }),
            PaintCommand::PushOpacityGroup(a) => rune_json::json!({ "op": "PushOpacityGroup", "alpha": a }),
            PaintCommand::Pop => rune_json::json!({ "op": "Pop" }),
            PaintCommand::Fill { element_index, key, role, shape, color, text_line_index, text_bytes, decoration_style, composition_target, .. } => {
                rune_json::json!({
                    "op": "Fill",
                    "element_index": *element_index,
                    "key": key.as_deref(),
                    "role": role,
                    "rect": shape.rect,
                    "radii": shape.radii,
                    "color": color_json(*color),
                    "text_line_index": *text_line_index,
                    "text_bytes": text_bytes.as_ref().map(|r| [r.start, r.end]),
                    "decoration_style": decoration_style.map(|d| format!("{d:?}")),
                    "composition_target": composition_target,
                })
            }
            PaintCommand::Border { element_index, shape, widths, color, dash, .. } => rune_json::json!({
                "op": "Border",
                "element_index": *element_index,
                "rect": shape.rect,
                "radii": shape.radii,
                "widths": *widths,
                "color": color_json(*color),
                "dash": *dash,
            }),
            PaintCommand::Outline { element_index, shape, width, offset, color, .. } => rune_json::json!({
                "op": "Outline",
                "element_index": *element_index,
                "rect": shape.rect,
                "radii": shape.radii,
                "width": width,
                "offset": offset,
                "color": color_json(*color),
            }),
            PaintCommand::Text(r) => {
                let clusters: Vec<rune_json::Value> = r
                    .clusters
                    .iter()
                    .map(|cl| rune_json::json!({ "bytes": [cl.bytes.start, cl.bytes.end], "x": cl.x, "advance": cl.advance }))
                    .collect();
                rune_json::json!({
                    "op": "Text",
                    "element_index": r.element_index,
                    "key": r.key.as_deref(),
                    "line_index": r.line_index,
                    "display": r.display.as_ref(),
                    "bytes": [r.bytes.start, r.bytes.end],
                    "baseline_origin": r.baseline_origin,
                    "style": format!("{:?}", r.style),
                    "resolved_family": r.resolved_family.as_ref(),
                    "color": color_json(r.color),
                    "underline": r.underline.map(|d| format!("{d:?}")),
                    "strikethrough": r.strikethrough.map(|d| format!("{d:?}")),
                    "overline": r.overline.map(|d| format!("{d:?}")),
                    "link_url": r.link_url.as_deref(),
                    "rtl": r.rtl,
                    "redacted": r.redacted,
                    "placeholder": r.placeholder,
                    "marker": r.marker,
                    "clusters": clusters,
                })
            }
            PaintCommand::Caret {
                element_index,
                rect,
                color,
                style,
                kind,
                line_index,
                byte_offset,
                anchor_x,
                ..
            } => rune_json::json!({
                "op": "Caret",
                "element_index": *element_index,
                "rect": *rect,
                "color": color_json(*color),
                "style": format!("{style:?}"),
                "kind": format!("{kind:?}"),
                "line_index": *line_index,
                "byte_offset": *byte_offset,
                "anchor_x": *anchor_x,
            }),
            PaintCommand::Icon { element_index, rect, name, svg, view_box, tint, rotation, .. } => rune_json::json!({
                "op": "Icon",
                "element_index": *element_index,
                "rect": *rect,
                "name": name.as_ref(),
                "svg": svg.as_ref(),
                "view_box": *view_box,
                "tint": tint.map(color_json),
                "rotation": rotation,
            }),
            PaintCommand::Image { element_index, rect, size_px, rgba8, crop, tint, .. } => rune_json::json!({
                "op": "Image",
                "element_index": *element_index,
                "rect": *rect,
                "size_px": *size_px,
                "rgba8_len": rgba8.len(),
                "crop": *crop,
                "tint": tint.map(color_json),
            }),
            other => panic!("unexpected PaintCommand variant: {other:?}"),
        })
        .collect();
    let diagnostics: Vec<rune_json::Value> = snap
        .diagnostics
        .iter()
        .map(|d| rune_json::json!({ "feature": d.feature, "element_key": d.element_key.as_deref() }))
        .collect();
    rune_json::json!({
        "viewport": snap.viewport,
        "device_scale": snap.device_scale,
        "clear_color": color_json(snap.clear_color),
        "srgb_blend": snap.srgb_blend,
        "commands": commands,
        "diagnostics": diagnostics,
    })
}

pub(super) fn assert_valid_masked_run(run: &PaintTextRun, expected_mask: &str) {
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

pub(super) fn assert_zero_leak(snap: &FrameSnapshot, seen: &[String], secrets: &[&str]) {
    let serialized = rune_json::to_string(&snapshot_to_json(snap)).expect("snapshot JSON serialization");
    let debug_repr = format!("{snap:?}");
    for secret in secrets {
        for observed in seen {
            assert!(
                !observed.contains(secret),
                "secret {secret:?} leaked to TextMeasurer: {seen:?}"
            );
        }
        assert!(
            !serialized.contains(secret),
            "secret {secret:?} leaked into serialized FrameSnapshot JSON: {serialized}"
        );
        assert!(
            !debug_repr.contains(secret),
            "secret {secret:?} leaked into FrameSnapshot Debug output"
        );
    }
}

fn approx_rect(a: [f32; 4], b: [f32; 4], tol: f32) -> bool {
    (a[0] - b[0]).abs() <= tol
        && (a[1] - b[1]).abs() <= tol
        && (a[2] - b[2]).abs() <= tol
        && (a[3] - b[3]).abs() <= tol
}

#[test]
fn revealed_secure_text_inputs_never_leak_to_measurer_or_snapshot() {
    const SINGLE_SECRET: &str = "s3cr3t!";
    const UNICODE_SECRET: &str = "hé🙂-key";
    const MULTI_SECRET: &str = "line-one-secret\nline-two-secret\nline-three";
    const SECRET_INPUT_SINGLE: &str = "tok-alpha-9";
    const SECRET_INPUT_MULTI: &str = "pem-line-a\npem-line-b";
    const SECURE_PLACEHOLDER: &str = "SecretPlaceholderHint";

    struct State {
        single: TextEdit,
        unicode: TextEdit,
        multi: TextEdit,
        empty_rev: TextEdit,
        empty_hid: TextEdit,
        sec_single: SecretInput,
        sec_multi: SecretInput,
    }

    fn view(s: &State, _: &mut Cx<State>) -> El {
        let style = TextStyle::new(14.0, 400.0);
        col()
            .size(320.0, 400.0)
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
                    .placeholder(SECURE_PLACEHOLDER, Color::WHITE.alpha(0.5))
                    .size(260.0, 30.0)
                    .on_edit(|st: &mut State| &mut st.empty_rev),
            )
            .child(
                text_input(&s.empty_hid, style)
                    .key("empty_hid")
                    .single_line()
                    .secure()
                    .placeholder(SECURE_PLACEHOLDER, Color::WHITE.alpha(0.5))
                    .size(260.0, 30.0)
                    .on_edit(|st: &mut State| &mut st.empty_hid),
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
    let empty_hid = TextEdit::new("").secure();
    let sec_single = SecretInput::new(SECRET_INPUT_SINGLE)
        .single_line()
        .with_visibility(SecretVisibility::Revealed);
    let sec_multi = SecretInput::new(SECRET_INPUT_MULTI)
        .multiline()
        .with_visibility(SecretVisibility::Revealed);

    let mut rt = Runtime::with_text(
        State { single, unicode, multi, empty_rev, empty_hid, sec_single, sec_multi },
        view,
        (320.0, 400.0),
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
        SECURE_PLACEHOLDER,
    ];
    assert_zero_leak(snap, &seen.borrow(), &forbidden);
    assert_eq!(rt.core().text.atlas.rasterized(), 0);
    assert_eq!(rt.core().text.cached_layout_count(), 0, "secure fields and placeholders must not populate layout cache");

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

    // Both single-line and multi-line revealed secure inputs emit the same constant-length
    // MULTILINE_SECURE_MASK (zero password-length or line-count leak).
    for key in ["single", "unicode", "sec_single"] {
        let runs = runs_for(snap, key);
        assert_eq!(runs.len(), 1, "expected 1 constant-length masked run for {key}: {runs:?}");
        assert_valid_masked_run(runs[0], MULTILINE_SECURE_MASK);
    }

    // Multi-line revealed secure inputs emit the same constant-length MULTILINE_SECURE_MASK.
    let multi_runs = runs_for(snap, "multi");
    assert_eq!(multi_runs.len(), 1);
    assert_valid_masked_run(multi_runs[0], MULTILINE_SECURE_MASK);

    let sec_multi_runs = runs_for(snap, "sec_multi");
    assert_eq!(sec_multi_runs.len(), 1);
    assert_valid_masked_run(sec_multi_runs[0], MULTILINE_SECURE_MASK);

    // Empty secure inputs (hidden and revealed) skip placeholder emission in frame_snapshot and
    // never forward placeholder text to custom TextMeasurer.
    assert!(runs_for(snap, "empty_rev").is_empty());
    assert!(runs_for(snap, "empty_hid").is_empty());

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
    const FORBIDDEN_HREF: &str = "https://example.com/should-not-leak";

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
                    .href(FORBIDDEN_HREF)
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
        FORBIDDEN_HREF,
    ];
    assert_zero_leak(snap, &seen.borrow(), &forbidden);
    // Even when the revealed secret itself is literal bullets ("••••"), proof-based gating must
    // bypass TextMeasurer completely (zero calls received for any revealed/secure node).
    assert!(
        seen.borrow().is_empty(),
        "no revealed secure leaf or secure-container child may invoke TextMeasurer: {:?}",
        *seen.borrow()
    );
    assert_eq!(rt.core().text.atlas.rasterized(), 0);
    assert_eq!(rt.core().text.cached_layout_count(), 0);
    assert_eq!(rt.core().text.cached_elision_count(), 0);

    // Secure labels and secure-container descendants emit fixed MULTILINE_SECURE_MASK.
    for key in ["sec_label", "sec_rich", "boxed_text", "boxed_input"] {
        let runs = runs_for(snap, key);
        assert_eq!(runs.len(), 1, "expected 1 redacted run for {key}: {runs:?}");
        assert_valid_masked_run(runs[0], MULTILINE_SECURE_MASK);
    }
    let bullet_runs = runs_for(snap, "bullet_secret");
    assert_eq!(bullet_runs.len(), 1);
    assert_valid_masked_run(bullet_runs[0], MULTILINE_SECURE_MASK);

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
fn inherited_secure_container_children_bypass_shared_text_cache() {
    const BOXED_LABEL: &str = "inherited-secure-label-secret";
    const BOXED_INPUT: &str = "inherited-secure-input-secret";

    struct State {
        field: TextEdit,
    }

    fn view(s: &State, _: &mut Cx<State>) -> El {
        let style = TextStyle::new(14.0, 400.0);
        col().size(280.0, 140.0).child(
            col()
                .key("secure_container")
                .secure()
                .child(text(BOXED_LABEL).key("boxed_label").font(style).w(120.0).truncate())
                .child(
                    text_input(&s.field, style)
                        .key("boxed_field")
                        .single_line()
                        .size(240.0, 32.0)
                        .on_edit(|st: &mut State| &mut st.field),
                ),
        )
    }

    let mut rt = Runtime::new(
        State { field: TextEdit::new(BOXED_INPUT) },
        view,
        (280.0, 140.0),
        Env::new(true, 1.0),
    );
    let cached_before = rt.core().text.cached_layout_count();
    let elided_before = rt.core().text.cached_elision_count();

    let out = rt.frame_snapshot(0.0);
    assert_zero_leak(&out.snapshot, &[], &[BOXED_LABEL, BOXED_INPUT, "inherited-secure"]);
    assert_eq!(rt.core().text.atlas.rasterized(), 0);
    assert_eq!(
        rt.core().text.cached_layout_count(),
        cached_before,
        "inherited .secure() container children must use Keep::Secret and never populate Parley layout cache"
    );
    assert_eq!(
        rt.core().text.cached_elision_count(),
        elided_before,
        "inherited .secure() container children must never populate Parley elision cache"
    );
    for key in ["boxed_label", "boxed_field"] {
        let node = rt
            .core()
            .tree
            .nodes
            .iter()
            .find(|n| n.key.as_deref() == Some(key))
            .unwrap();
        assert!(
            node.text().is_some_and(|t| t.redacted),
            "inherited .secure() child {key} must mark TextSpec::redacted = true"
        );
        let runs = runs_for(&out.snapshot, key);
        assert_eq!(runs.len(), 1);
        assert_valid_masked_run(runs[0], MULTILINE_SECURE_MASK);
    }
}

#[test]
fn revealed_secure_snapshot_uses_constant_mask_and_geometry_with_zero_length_leak() {
    const SHORT_SECRET: &str = "iii";
    const WIDE_SECRET: &str = "WWWWWW";
    const LONG_SECRET: &str = "nineteen-char-pass!";
    const MULTI_WIDE: &str = "W\nWWWWWWWW";
    const MULTI_NARROW: &str = "iii";
    assert_eq!(SHORT_SECRET.chars().count(), 3);
    assert_eq!(LONG_SECRET.chars().count(), 19);

    struct SingleState {
        field: TextEdit,
    }

    fn single_view(s: &SingleState, _: &mut Cx<SingleState>) -> El {
        let style = TextStyle::new(14.0, 400.0);
        col().size(280.0, 60.0).child(
            text_input(&s.field, style)
                .key("pw")
                .single_line()
                .secure()
                .revealed(true)
                .size(240.0, 32.0)
                .on_edit(|st: &mut SingleState| &mut st.field),
        )
    }

    let inter_ts = || TextSystem::with_config(FontConfig::new().fonts(&[INTER]).system_fonts(false));
    let make_single = |secret: &str, pos: usize| {
        let mut field = TextEdit::new(secret).secure().revealed(true);
        field.focused = true;
        field.set_selection(pos, pos);
        let mut rt = Runtime::with_text(
            SingleState { field },
            single_view,
            (280.0, 60.0),
            Env::new(true, 1.0),
            inter_ts(),
        );
        rt.window_focus(true);
        rt
    };

    let caret_rect = |snap: &FrameSnapshot| -> [f32; 4] {
        snap.commands
            .iter()
            .find_map(|c| match c {
                PaintCommand::Caret { rect, .. } => Some(*rect),
                _ => None,
            })
            .expect("expected Caret command in snapshot")
    };
    let selection_rect = |snap: &FrameSnapshot| -> [f32; 4] {
        snap.commands
            .iter()
            .find_map(|c| match c {
                PaintCommand::Fill { key: Some(k), role: "selection", shape, .. }
                    if k.as_ref() == "pw" =>
                {
                    Some(shape.rect)
                }
                _ => None,
            })
            .expect("expected selection Fill command in snapshot")
    };

    let mut rt_short = make_single(SHORT_SECRET, 1);
    let mut rt_wide = make_single(WIDE_SECRET, 3);
    let mut rt_long = make_single(LONG_SECRET, 12);

    let snap_short = rt_short.frame_snapshot(0.0).snapshot;
    let snap_wide = rt_wide.frame_snapshot(0.0).snapshot;
    let snap_long = rt_long.frame_snapshot(0.0).snapshot;

    assert_zero_leak(&snap_short, &[], &[SHORT_SECRET]);
    assert_zero_leak(&snap_wide, &[], &[WIDE_SECRET, "WWW"]);
    assert_zero_leak(&snap_long, &[], &[LONG_SECRET, "nineteen", "pass!"]);

    // Non-vacuous check: the real revealed plaintext Parley layouts truly have very different
    // advances and caret x positions across 3-char, 6-char wide, and 19-char secrets.
    let raw_caret_x = |rt: &Runtime<SingleState>, byte: usize| -> f32 {
        let node = rt.core().tree.nodes.iter().find(|n| n.key.as_deref() == Some("pw")).unwrap();
        node.text_layout().unwrap().view().caret(byte, crate::text::Affinity::Downstream, 1.5).x0
    };
    assert!(raw_caret_x(&rt_wide, 3) - raw_caret_x(&rt_short, 1) > 10.0);
    assert!(raw_caret_x(&rt_long, 12) - raw_caret_x(&rt_wide, 3) > 10.0);

    // 1. 3-char, 6-char wide, and 19-char secrets MUST emit the exact same constant-length mask,
    //    caret rect, and serialized FrameSnapshot JSON (zero length, width, or caret-offset leak).
    for snap in [&snap_short, &snap_wide, &snap_long] {
        let runs = runs_for(snap, "pw");
        assert_eq!(runs.len(), 1);
        assert_valid_masked_run(runs[0], MULTILINE_SECURE_MASK);
    }
    let caret_meta = |snap: &FrameSnapshot| -> (Option<usize>, Option<usize>, Option<f32>) {
        snap.commands
            .iter()
            .find_map(|c| match *c {
                PaintCommand::Caret { line_index, byte_offset, anchor_x, .. } => {
                    Some((line_index, byte_offset, anchor_x))
                }
                _ => None,
            })
            .expect("expected Caret command in snapshot")
    };
    let c_short = caret_rect(&snap_short);
    assert!(approx_rect(caret_rect(&snap_wide), c_short, 1e-3));
    assert!(approx_rect(caret_rect(&snap_long), c_short, 1e-3));
    let m_short = caret_meta(&snap_short);
    assert_eq!(m_short.0, Some(0));
    assert_eq!(m_short.1, Some(MULTILINE_SECURE_MASK.len()));
    assert!(m_short.2.is_some());
    assert_eq!(caret_meta(&snap_wide), m_short);
    assert_eq!(caret_meta(&snap_long), m_short);
    assert_eq!(snapshot_to_json(&snap_short), snapshot_to_json(&snap_long));
    assert_eq!(snapshot_to_json(&snap_wide), snapshot_to_json(&snap_long));

    // 2. Non-empty selections of completely different ranges across 3-char vs 19-char secrets
    //    MUST produce the exact same constant-length selection box and serialized snapshot JSON.
    rt_short.update(|s, _| s.field.set_selection(0, 2));
    rt_wide.update(|s, _| s.field.set_selection(1, 5));
    rt_long.update(|s, _| s.field.set_selection(2, 17));
    let sel_snap_short = rt_short.frame_snapshot(1.0 / 60.0).snapshot;
    let sel_snap_wide = rt_wide.frame_snapshot(1.0 / 60.0).snapshot;
    let sel_snap_long = rt_long.frame_snapshot(1.0 / 60.0).snapshot;

    let s_short = selection_rect(&sel_snap_short);
    assert!(approx_rect(selection_rect(&sel_snap_wide), s_short, 1e-3));
    assert!(approx_rect(selection_rect(&sel_snap_long), s_short, 1e-3));
    let sel_bytes = |snap: &FrameSnapshot| {
        snap.commands.iter().find_map(|c| match c {
            PaintCommand::Fill { key: Some(k), role: "selection", text_bytes, composition_target, .. } if k.as_ref() == "pw" => {
                assert!(!*composition_target);
                text_bytes.clone()
            }
            _ => None,
        })
    };
    assert_eq!(sel_bytes(&sel_snap_short), Some(0..MULTILINE_SECURE_MASK.len()));
    assert_eq!(sel_bytes(&sel_snap_wide), Some(0..MULTILINE_SECURE_MASK.len()));
    assert_eq!(sel_bytes(&sel_snap_long), Some(0..MULTILINE_SECURE_MASK.len()));
    assert_eq!(snapshot_to_json(&sel_snap_short), snapshot_to_json(&sel_snap_long));
    assert!(!sel_snap_short.commands.iter().any(|c| matches!(c, PaintCommand::Caret { .. })));
    assert!(!sel_snap_long.commands.iter().any(|c| matches!(c, PaintCommand::Caret { .. })));

    // 3. Multi-line revealed secure fields pin caret to end of fixed MULTILINE_SECURE_MASK and
    //    select the full fixed mask regardless of plaintext line count or length.
    struct MultiState {
        field: TextEdit,
    }
    fn multi_view(s: &MultiState, _: &mut Cx<MultiState>) -> El {
        let style = TextStyle::new(14.0, 400.0);
        col().size(280.0, 80.0).child(
            text_input(&s.field, style)
                .key("pw")
                .secure()
                .revealed(true)
                .size(240.0, 60.0)
                .on_edit(|st: &mut MultiState| &mut st.field),
        )
    }
    let make_multi = |secret: &str, pos: usize| {
        let mut field = TextEdit::new(secret).secure().revealed(true);
        field.focused = true;
        field.set_selection(pos, pos);
        let mut rt = Runtime::with_text(
            MultiState { field },
            multi_view,
            (280.0, 80.0),
            Env::new(true, 1.0),
            inter_ts(),
        );
        rt.window_focus(true);
        rt
    };
    let mut rt_mw = make_multi(MULTI_WIDE, 4);
    let mut rt_mn = make_multi(MULTI_NARROW, 0);
    let m_snap_w = rt_mw.frame_snapshot(0.0).snapshot;
    let m_snap_n = rt_mn.frame_snapshot(0.0).snapshot;
    assert_zero_leak(&m_snap_w, &[], &[MULTI_WIDE, "WWWW"]);
    assert_zero_leak(&m_snap_n, &[], &[MULTI_NARROW]);
    assert_valid_masked_run(runs_for(&m_snap_w, "pw")[0], MULTILINE_SECURE_MASK);
    assert_valid_masked_run(runs_for(&m_snap_n, "pw")[0], MULTILINE_SECURE_MASK);
    assert!(
        approx_rect(caret_rect(&m_snap_w), caret_rect(&m_snap_n), 1e-3),
        "multi-line revealed caret must pin to fixed MULTILINE_SECURE_MASK end regardless of text/line"
    );
    let mw_meta = caret_meta(&m_snap_w);
    assert_eq!(mw_meta.0, Some(0));
    assert_eq!(mw_meta.1, Some(MULTILINE_SECURE_MASK.len()));
    assert!(mw_meta.2.is_some());
    assert_eq!(caret_meta(&m_snap_n), mw_meta);

    // 4. Focused plain inputs inside a `.secure()` subtree also emit identical constant-mask
    //    caret anchor metadata across short ("a") vs long ("hunter2-very-long-secret") secrets.
    fn subtree_view(s: &SingleState, _: &mut Cx<SingleState>) -> El {
        let style = TextStyle::new(14.0, 400.0);
        col().size(280.0, 60.0).secure().child(
            text_input(&s.field, style)
                .key("pw")
                .single_line()
                .size(240.0, 32.0)
                .on_edit(|st: &mut SingleState| &mut st.field),
        )
    }
    let make_subtree = |secret: &str, pos: usize| {
        let mut field = TextEdit::new(secret);
        field.focused = true;
        field.set_selection(pos, pos);
        let mut rt = Runtime::with_text(
            SingleState { field },
            subtree_view,
            (280.0, 60.0),
            Env::new(true, 1.0),
            inter_ts(),
        );
        rt.window_focus(true);
        rt
    };
    let mut rt_sub_short = make_subtree("a", 0);
    let mut rt_sub_long = make_subtree("hunter2-very-long-secret", 15);
    let sub_short = rt_sub_short.frame_snapshot(0.0).snapshot;
    let sub_long = rt_sub_long.frame_snapshot(0.0).snapshot;
    let sub_meta = caret_meta(&sub_short);
    assert_eq!(sub_meta.0, Some(0));
    assert_eq!(sub_meta.1, Some(MULTILINE_SECURE_MASK.len()));
    assert!(sub_meta.2.is_some());
    assert_eq!(caret_meta(&sub_long), sub_meta);
    assert_eq!(snapshot_to_json(&sub_short), snapshot_to_json(&sub_long));

    // 5. Hidden single-line secure inputs (not revealed) also emit bit-identical constant-mask
    //    caret anchor metadata across short ("a") vs long ("hunter2-very-long-secret") secrets
    //    without leaking password length through byte_offset or anchor_x.
    fn hidden_view(s: &SingleState, _: &mut Cx<SingleState>) -> El {
        let style = TextStyle::new(14.0, 400.0);
        col().size(280.0, 60.0).child(
            text_input(&s.field, style)
                .key("pw")
                .single_line()
                .secure()
                .size(240.0, 32.0)
                .on_edit(|st: &mut SingleState| &mut st.field),
        )
    }
    let make_hidden = |secret: &str, pos: usize| {
        let mut field = TextEdit::new(secret).secure();
        field.focused = true;
        field.set_selection(pos, pos);
        let mut rt = Runtime::with_text(
            SingleState { field },
            hidden_view,
            (280.0, 60.0),
            Env::new(true, 1.0),
            inter_ts(),
        );
        rt.window_focus(true);
        rt
    };
    let mut rt_hid_short = make_hidden("a", 1);
    let mut rt_hid_long = make_hidden("hunter2-very-long-secret", 15);
    let hid_short = rt_hid_short.frame_snapshot(0.0).snapshot;
    let hid_long = rt_hid_long.frame_snapshot(0.0).snapshot;
    assert_zero_leak(&hid_long, &[], &["hunter2", "secret"]);
    // Non-vacuous: the hidden single-line displays genuinely have different bullet counts (1 vs 24).
    assert_eq!(runs_for(&hid_short, "pw")[0].display.as_ref(), "•");
    assert_ne!(runs_for(&hid_short, "pw")[0].display, runs_for(&hid_long, "pw")[0].display);
    let hid_meta = caret_meta(&hid_short);
    assert_eq!(hid_meta.0, Some(0));
    assert_eq!(hid_meta.1, Some(MULTILINE_SECURE_MASK.len()));
    assert!(hid_meta.2.is_some());
    assert_eq!(caret_meta(&hid_long), hid_meta);
    // Hidden single-line secure selections also report constant `0..mask_len` (zero offset leak).
    rt_hid_short.update(|s, _| s.field.set_selection(0, 1));
    rt_hid_long.update(|s, _| s.field.set_selection(2, 17));
    let hid_sel_short = rt_hid_short.frame_snapshot(1.0 / 60.0).snapshot;
    let hid_sel_long = rt_hid_long.frame_snapshot(1.0 / 60.0).snapshot;
    assert_eq!(sel_bytes(&hid_sel_short), Some(0..MULTILINE_SECURE_MASK.len()));
    assert_eq!(sel_bytes(&hid_sel_long), Some(0..MULTILINE_SECURE_MASK.len()));
    assert_eq!(rt_hid_short.core().text.cached_layout_count(), 0);
    assert_eq!(rt_hid_long.core().text.cached_layout_count(), 0);

    // 6. Auto-sized hidden single-line secure inputs (start, centered, and end-aligned) emit
    //    bit-identical constant-mask caret metadata across short ("a") vs long secrets even when
    //    live auto-sized box widths and x0 origins differ.
    struct AutoHiddenState {
        field: TextEdit,
        align: u8,
    }
    fn auto_hidden_view(s: &AutoHiddenState, _: &mut Cx<AutoHiddenState>) -> El {
        let style = TextStyle::new(14.0, 400.0);
        let box_el = col().size(320.0, 80.0);
        let box_el = match s.align {
            0 => box_el.items_start(),
            1 => box_el.items_center(),
            _ => box_el.items_end(),
        };
        box_el.child(
            text_input(&s.field, style)
                .key("pw")
                .single_line()
                .secure()
                .padding(6.0)
                .on_edit(|st: &mut AutoHiddenState| &mut st.field),
        )
    }
    for align in [0u8, 1, 2] {
        let make_ah = |secret: &str, pos: usize| {
            let mut field = TextEdit::new(secret).secure();
            field.focused = true;
            field.set_selection(pos, pos);
            let mut rt = Runtime::with_text(
                AutoHiddenState { field, align },
                auto_hidden_view,
                (320.0, 80.0),
                Env::new(true, 1.0),
                inter_ts(),
            );
            rt.window_focus(true);
            rt
        };
        let mut rt_s = make_ah("a", 1);
        let mut rt_l = make_ah("hunter2-very-long-secret", 15);
        let snap_s = rt_s.frame_snapshot(0.0).snapshot;
        let snap_l = rt_l.frame_snapshot(0.0).snapshot;
        let rect_s = rt_s.elements().into_iter().find(|e| e.key.as_deref() == Some("pw")).unwrap().rect;
        let rect_l = rt_l.elements().into_iter().find(|e| e.key.as_deref() == Some("pw")).unwrap().rect;
        assert!(rect_l[2] - rect_s[2] > 40.0, "align={align}: live widths must differ");
        if align > 0 {
            assert!(rect_s[0] - rect_l[0] > 20.0, "align={align}: live x0 must shift");
        }
        let meta = caret_meta(&snap_s);
        assert_eq!((meta.0, meta.1), (Some(0), Some(MULTILINE_SECURE_MASK.len())));
        assert!(meta.2.is_some());
        assert_eq!(caret_meta(&snap_l), meta, "align={align}: hidden caret metadata must match");
        assert_eq!(rt_s.core().text.cached_layout_count(), 0);
        assert_eq!(rt_l.core().text.cached_layout_count(), 0);
    }

    rt_mw.update(|s, _| s.field.set_selection(0, 3));
    rt_mn.update(|s, _| s.field.set_selection(0, 1));
    let ms_w = rt_mw.frame_snapshot(1.0 / 60.0).snapshot;
    let ms_n = rt_mn.frame_snapshot(1.0 / 60.0).snapshot;
    assert!(
        approx_rect(selection_rect(&ms_w), selection_rect(&ms_n), 1e-3),
        "multi-line revealed selection must cover full MULTILINE_SECURE_MASK regardless of range"
    );
    assert_eq!(rt_short.core().text.cached_layout_count(), 0);
    assert_eq!(rt_wide.core().text.cached_layout_count(), 0);
    assert_eq!(rt_long.core().text.cached_layout_count(), 0);
    assert_eq!(rt_mw.core().text.cached_layout_count(), 0);
}