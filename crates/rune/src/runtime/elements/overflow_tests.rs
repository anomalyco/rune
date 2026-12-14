use crate::runtime::Node;
use crate::tooling::tree_json;
use crate::{
    Align, Cx, El, Env, OverflowKind, OverlayTarget, Runtime, ScrollSpec, Side, TextEdit,
    TextStyle, col, el, row, text, text_input,
};

fn run_once<S: 'static>(
    state: S,
    view: fn(&S, &mut Cx<S>) -> El,
    viewport: (f32, f32),
) -> Runtime<S> {
    let mut rt = Runtime::new(state, view, viewport, Env::new(true, 1.0));
    rt.frame(0.0);
    rt
}

#[test]
fn escape_reports_outermost_escaping_node_only() {
    fn view(_: &(), _: &mut Cx<()>) -> El {
        col().key("settings").size(400.0, 200.0).child(
            col().key("card").w(146.0).child(
                row().key("env-row").w(362.0).h(28.0).child(
                    el().key("deep-child").w(420.0).h(24.0),
                ),
            ),
        )
    }

    let rt = run_once((), view, (400.0, 200.0));
    let warnings = rt.overflow_warnings();
    assert_eq!(warnings.len(), 1, "only outermost escaping node should report: {warnings:?}");
    let w = &warnings[0];
    assert_eq!(w.kind, OverflowKind::Escape);
    assert_eq!(w.path, "settings/card/env-row");
    assert!((w.overflow_pt - 216.0).abs() < 0.2, "overflow_pt={}", w.overflow_pt);
    assert_eq!(w.message, "overflow: settings/card/env-row 216.0pt past its parent");
}

#[test]
fn escape_checks_left_overflow_and_ignores_sub_point_tolerance() {
    fn view(_: &(), _: &mut Cx<()>) -> El {
        col()
            .key("root")
            .size(300.0, 200.0)
            .gap(8.0)
            .child(
                row()
                    .key("within-tol")
                    .w(100.0)
                    .h(24.0)
                    .child(el().key("ok").w(100.9).h(20.0)),
            )
            .child(
                el().key("left-box")
                    .w(100.0)
                    .h(24.0)
                    .child(
                        el().key("pin-left")
                            .pin(Some(-25.0), Some(0.0), None, None)
                            .size(40.0, 20.0),
                    ),
            )
    }

    let rt = run_once((), view, (300.0, 200.0));
    let warnings = rt.overflow_warnings();
    assert_eq!(warnings.len(), 1, "expected only left overflow > 1.0 pt: {warnings:?}");
    assert_eq!(warnings[0].kind, OverflowKind::Escape);
    assert_eq!(warnings[0].path, "root/left-box/pin-left");
    assert!((warnings[0].overflow_pt - 25.0).abs() < 0.2);
}

#[test]
fn escape_exempts_scroll_horizontal_scroll_and_clip_fade_soft_parents() {
    fn view(_: &(), _: &mut Cx<()>) -> El {
        col()
            .key("root")
            .size(300.0, 400.0)
            .gap(4.0)
            // Horizontal scroll: all descendants exempt.
            .child(
                col()
                    .key("hscroll")
                    .size(120.0, 30.0)
                    .scroll_x()
                    .child(row().key("table").w(80.0).child(el().key("cell").w(260.0).h(20.0))),
            )
            // Two-axis scroll: all descendants exempt.
            .child(
                col()
                    .key("xyscroll")
                    .size(120.0, 30.0)
                    .scroll_xy()
                    .child(el().key("wide-xy").w(260.0).h(20.0)),
            )
            // Vertical scroll: direct child exempt.
            .child(
                col()
                    .key("vscroll-direct")
                    .size(120.0, 30.0)
                    .scroll(ScrollSpec::default())
                    .child(el().key("wide-direct").w(260.0).h(20.0)),
            )
            // clip_soft / clip_fade* / clip_x: descendants exempt.
            .child(
                row()
                    .key("soft")
                    .size(100.0, 24.0)
                    .clip_soft(0.0)
                    .child(row().key("track").w(100.0).child(el().key("item").w(180.0).h(20.0))),
            )
            .child(
                row()
                    .key("fade-x")
                    .size(100.0, 24.0)
                    .clip_fade_x(12.0)
                    .child(el().key("tabs").w(180.0).h(20.0)),
            )
            .child(
                row()
                    .key("fade-linear")
                    .size(100.0, 24.0)
                    .clip_fade_linear(8.0, 0.0, 8.0, 0.0)
                    .child(el().key("strip").w(180.0).h(20.0)),
            )
            .child(
                row()
                    .key("clip-x")
                    .size(100.0, 24.0)
                    .clip_x()
                    .child(el().key("clipped-x").w(180.0).h(20.0)),
            )
            // Vertical scroll page with an inner card whose child escapes the card: NOT exempt!
            .child(
                col()
                    .key("page-scroll")
                    .size(260.0, 80.0)
                    .scroll(ScrollSpec::default())
                    .child(
                        col()
                            .key("page-inner")
                            .w_full()
                            .child(
                                col()
                                    .key("narrow-card")
                                    .w(100.0)
                                    .child(el().key("card-leak").w(160.0).h(20.0)),
                            ),
                    ),
            )
            // clip_y clips only vertically, so horizontal escape is still reported.
            .child(
                row()
                    .key("clip-y")
                    .size(100.0, 24.0)
                    .clip_y()
                    .child(el().key("y-leak").w(150.0).h(20.0)),
            )
    }

    let rt = run_once((), view, (300.0, 400.0));
    let warnings = rt.overflow_warnings();
    let paths: Vec<&str> = warnings
        .iter()
        .filter(|w| w.kind == OverflowKind::Escape)
        .map(|w| w.path.as_str())
        .collect();
    assert_eq!(
        paths,
        vec![
            "root/page-scroll/page-inner/narrow-card/card-leak",
            "root/clip-y/y-leak",
        ],
        "unexpected escape paths: {paths:?}"
    );
}

#[test]
fn escape_exempts_anchored_overlays_portals_zero_width_parents_and_small_marks() {
    const POPOVERS: OverlayTarget = OverlayTarget::new("popovers");

    fn view(_: &(), _: &mut Cx<()>) -> El {
        col()
            .key("root")
            .size(300.0, 240.0)
            .child(
                el().key("anchor").size(40.0, 24.0).portal(
                    POPOVERS,
                    col()
                        .key("portal-menu")
                        .w(80.0)
                        .child(el().key("portal-child").w(180.0).h(20.0)),
                ),
            )
            // Anchored overlay and its subtree are exempt.
            .child(
                col()
                    .key("popover")
                    .w(80.0)
                    .anchored("anchor", Side::Bottom, Align::Start, 4.0)
                    .child(el().key("popover-child").w(160.0).h(20.0)),
            )
            // Modal overlay and its subtree are exempt.
            .child(
                col()
                    .key("modal-dialog")
                    .w(80.0)
                    .modal_trap()
                    .child(el().key("modal-child").w(160.0).h(20.0)),
            )
            // Zero-width anchor parent is exempt.
            .child(
                el().key("zero-anchor")
                    .size(0.0, 20.0)
                    .child(el().key("from-zero").size(60.0, 20.0)),
            )
            // Marks <= 8x8 pt (badge dots) are exempt; > 8 pt on either axis is reported.
            .child(
                el().key("icon-box")
                    .size(16.0, 16.0)
                    .child(el().key("badge-dot").pin(Some(14.0), Some(0.0), None, None).size(8.0, 8.0))
                    .child(el().key("wide-mark").pin(Some(14.0), Some(0.0), None, None).size(9.0, 8.0)),
            )
            .child(
                el().key("popover-host")
                    .pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0))
                    .overlay_target(POPOVERS),
            )
    }

    let rt = run_once((), view, (300.0, 240.0));
    let warnings = rt.overflow_warnings();
    let paths: Vec<&str> = warnings
        .iter()
        .filter(|w| w.kind == OverflowKind::Escape)
        .map(|w| w.path.as_str())
        .collect();
    assert_eq!(paths, vec!["root/icon-box/wide-mark"]);
}

#[test]
fn unwrapped_text_warns_when_wider_than_box_and_exempts_truncate_fade_clamp() {
    fn view(_: &(), _: &mut Cx<()>) -> El {
        let style = TextStyle::new(14.0, 400.0);
        let long = "This unwrapped label is much wider than sixty points";
        col()
            .key("root")
            .size(300.0, 240.0)
            .gap(4.0)
            .child(text(long).key("raw-overflow").font(style).w(60.0))
            .child(text("Short").key("fits").font(style).w(120.0))
            .child(text("").key("empty").font(style).w(10.0))
            .child(text(long).key("truncated").font(style).w(60.0).truncate())
            .child(text(long).key("faded").font(style).w(60.0).truncate_fade())
            .child(text(long).key("clamped").font(style).w(100.0).wrap().max_lines(2))
    }

    let rt = run_once((), view, (300.0, 240.0));
    let warnings = rt.overflow_warnings();
    assert_eq!(warnings.len(), 1, "expected only raw-overflow: {warnings:?}");
    let w = &warnings[0];
    assert_eq!(w.kind, OverflowKind::UnwrappedText);
    assert_eq!(w.path, "root/raw-overflow");
    assert!(w.overflow_pt > 20.0, "expected sizable text overflow, got {}", w.overflow_pt);
    assert!(w.message.starts_with("overflow: root/raw-overflow "), "{}", w.message);
}

#[test]
fn unbreakable_word_warns_for_wrapped_text_and_multiline_input_only() {
    struct State {
        area: TextEdit,
        single: TextEdit,
    }

    fn view(s: &State, _: &mut Cx<State>) -> El {
        let style = TextStyle::new(14.0, 400.0);
        let token = "supercalifragilisticexpialidocious_unbreakable_identifier";
        col()
            .key("root")
            .size(300.0, 300.0)
            .gap(8.0)
            .child(text(token).key("wrapped-word").font(style).wrap().w(80.0))
            .child(text(token).key("wrap-anywhere").font(style).wrap().wrap_anywhere().w(80.0))
            .child(
                text("one two three four five six")
                    .key("prose")
                    .font(style)
                    .wrap()
                    .w(80.0),
            )
            .child(text_input(&s.area, style).key("multiline-area").w(80.0))
            .child(
                text_input(&s.single, style)
                    .single_line()
                    .key("single-input")
                    .w(80.0),
            )
    }

    let token = "supercalifragilisticexpialidocious_unbreakable_identifier";
    let rt = run_once(
        State {
            area: TextEdit::new(token),
            single: TextEdit::new(token),
        },
        view,
        (300.0, 300.0),
    );
    let warnings = rt.overflow_warnings();
    let pairs: Vec<(&str, OverflowKind)> = warnings
        .iter()
        .map(|w| (w.path.as_str(), w.kind))
        .collect();
    assert_eq!(
        pairs,
        vec![
            ("root/wrapped-word", OverflowKind::UnbreakableWord),
            ("root/multiline-area", OverflowKind::UnbreakableWord),
        ],
        "unexpected text warnings: {warnings:?}"
    );
}

#[test]
fn tree_json_appends_overflow_warnings_after_key_warnings_and_omits_default_width() {
    fn view(edit: &TextEdit, _: &mut Cx<TextEdit>) -> El {
        let style = TextStyle::new(14.0, 400.0);
        col()
            .key("root")
            .size(640.0, 240.0)
            .child(
                col()
                    .key("dups")
                    .children([el().key("dup").size(10.0, 10.0), el().key("dup").size(10.0, 10.0)]),
            )
            .child(col().key("card").w(100.0).child(el().key("leak").w(180.0).h(20.0)))
            // 280 pt default-width field inside a 640 pt column: opt-in only, NOT in --tree warnings!
            .child(text_input(edit, style).single_line().key("default-field").w(280.0))
    }

    let mut rt = Runtime::new(
        TextEdit::new("ok"),
        view,
        (640.0, 240.0),
        Env::new(true, 1.0),
    );
    rt.enable_key_warnings();
    rt.frame(0.0);

    let tree = tree_json(&rt, 0.0);
    let warnings: Vec<&str> = tree["warnings"]
        .as_array()
        .expect("warnings array")
        .iter()
        .map(|v| v.as_str().expect("warning string"))
        .collect();
    assert_eq!(warnings.len(), 2, "expected 1 key warning + 1 overflow warning: {warnings:?}");
    assert!(warnings[0].contains("duplicate sibling key"), "key warning first: {}", warnings[0]);
    assert_eq!(warnings[1], "overflow: root/card/leak 80.0pt past its parent");
    assert!(
        warnings.iter().all(|w| !w.contains("default-width:")),
        "default-width warnings stay out of --tree warnings: {warnings:?}"
    );
    assert_eq!(rt.default_width_warnings().len(), 1);
}

#[test]
fn default_width_warnings_opt_in_for_field_group_and_wide_column_only() {
    fn field_shell(edit: &TextEdit, key: &'static str, width: Option<f32>) -> El {
        let style = TextStyle::new(13.0, 400.0);
        let base = row()
            .key(key)
            .role("textbox")
            .h(28.0)
            .child(text_input(edit, style).single_line().key("input").grow(1.0).shrink().min_w(0.0));
        match width {
            Some(w) => base.w(w),
            None => base.w_full(),
        }
    }

    fn view(edit: &TextEdit, _: &mut Cx<TextEdit>) -> El {
        col()
            .key("root")
            .size(700.0, 400.0)
            .gap(8.0)
            // 1. Inside explicit Field (role="group") wider than 280 pt (< 560 pt): WARNS.
            .child(
                col()
                    .key("field-wide")
                    .role("group")
                    .w(400.0)
                    .child(field_shell(edit, "in-field-default", Some(280.0)))
                    .child(field_shell(edit, "in-field-full", None)),
            )
            // 2. Inside explicit Field that is already 280 pt wide: OK.
            .child(
                col()
                    .key("field-280")
                    .role("group")
                    .w(280.0)
                    .child(field_shell(edit, "in-field-exact", Some(280.0))),
            )
            // 3. Standalone inside a plain narrow column (< 560 pt): OK.
            .child(
                col()
                    .key("narrow-col")
                    .w(400.0)
                    .child(field_shell(edit, "standalone-col", Some(280.0))),
            )
            // 4. Standalone inside a wide horizontal row: OK.
            .child(
                row()
                    .key("wide-row")
                    .w(640.0)
                    .child(field_shell(edit, "standalone-row", Some(280.0))),
            )
            // 5. Inside a plain vertical column >= 560 pt wide: WARNS.
            .child(
                col()
                    .key("wide-col")
                    .w(600.0)
                    .child(field_shell(edit, "in-wide-col", Some(280.0))),
            )
    }

    let rt = run_once(TextEdit::new("hello"), view, (700.0, 400.0));
    assert!(
        rt.overflow_warnings().is_empty(),
        "default-width fields must not fire overflow_warnings(): {:?}",
        rt.overflow_warnings()
    );
    let warnings = rt.default_width_warnings();
    assert_eq!(warnings.len(), 2, "unexpected default-width warnings: {warnings:?}");
    assert!(warnings[0].contains("root/field-wide/in-field-default"), "{}", warnings[0]);
    assert!(warnings[1].contains("root/wide-col/in-wide-col"), "{}", warnings[1]);
}

#[cfg(debug_assertions)]
#[test]
fn resize_stderr_warning_is_gated_behind_rune_overflow_warn_env() {
    fn view(_: &(), _: &mut Cx<()>) -> El {
        col()
            .key("root")
            .w_full()
            .h_full()
            .child(el().key("fixed-wide").size(300.0, 24.0))
    }

    let mut rt = Runtime::new((), view, (400.0, 200.0), Env::new(true, 1.0));
    rt.frame(0.0);
    assert!(rt.overflow_warnings().is_empty());

    // Default (unset): silent on resize even when the layout now overflows.
    {
        let _env = super::FakeOverflowWarnEnv::new(None);
        let capture = super::ResizeWarnCapture::new();
        rt.set_viewport((200.0, 200.0), 1.0);
        rt.frame(1.0 / 60.0);
        assert_eq!(rt.overflow_warnings().len(), 1);
        assert!(capture.take().is_empty(), "default resize must emit nothing");
    }

    // Opt-in (`RUNE_OVERFLOW_WARN=1`): emits on actual viewport resize, not generic relayouts.
    {
        let _env = super::FakeOverflowWarnEnv::new(Some("1"));
        let capture = super::ResizeWarnCapture::new();
        rt.set_viewport((180.0, 200.0), 1.0);
        rt.frame(1.0 / 60.0);
        let emitted = capture.take();
        assert_eq!(
            emitted,
            vec!["overflow: root/fixed-wide 120.0pt past its parent"]
        );

        // Non-resize relayout invalidation at the same viewport size must stay silent.
        rt.core_mut().commit.relayout = true;
        rt.frame(1.0 / 60.0);
        assert!(
            capture.take().is_empty(),
            "non-resize relayout must not emit resize overflow warnings"
        );
    }
}

#[test]
fn animated_shrinking_reflow_text_does_not_report_spurious_unbreakable_word() {
    fn view(width: &f32, _: &mut Cx<f32>) -> El {
        let style = TextStyle::new(14.0, 400.0);
        col().key("root").size(400.0, 240.0).child(
            text("alpha bravo charlie delta echo foxtrot golf hotel")
                .key("lbl")
                .w(*width)
                .font(style)
                .wrap()
                .reflow_motion(crate::Spring::new(0.24, 0.0)),
        )
    }

    let mut rt = Runtime::new(260.0f32, view, (400.0, 240.0), Env::new(true, 1.0));
    rt.frame(0.0);
    assert!(rt.overflow_warnings().is_empty());

    rt.update(|w, tx| {
        *w = 100.0;
        tx.animated();
    });
    // Mid-spring: presented width is still wider than target 100 pt and text is wrapped at it.
    rt.frame(1.0 / 60.0);
    assert!(
        !rt.core().motion.reflow_widths.is_empty(),
        "expected active reflow_widths entry mid-spring"
    );
    assert!(
        rt.overflow_warnings().is_empty(),
        "mid-spring reflow prose must not emit spurious UnbreakableWord: {:?}",
        rt.overflow_warnings()
    );
}

#[test]
fn single_line_input_in_flex_row_shrinks_scrolls_and_emits_no_escape_warning() {
    fn view(edit: &TextEdit, _: &mut Cx<TextEdit>) -> El {
        let style = TextStyle::new(14.0, 400.0);
        col().key("root").size(600.0, 200.0).child(
            row()
                .key("field")
                .w(552.0)
                .h(32.0)
                .px(8.0)
                .clip_rounded(6.0)
                .child(
                    text_input(edit, style)
                        .key("input")
                        .single_line()
                        .on_edit(|s: &mut TextEdit| s),
                ),
        )
    }

    let mut edit = TextEdit::new("abcdefghij".repeat(16));
    edit.focused = true;
    edit.anchor = edit.text.len();
    edit.focus = edit.text.len();

    let rt = run_once(edit, view, (600.0, 200.0));
    assert!(
        rt.overflow_warnings().is_empty(),
        "shrunk single-line input must not emit overflow warnings: {:?}",
        rt.overflow_warnings()
    );
    let els = rt.elements();
    let input = els
        .iter()
        .find(|e| e.key.as_deref() == Some("input"))
        .expect("input element");
    assert!(
        (input.rect[2] - 536.0).abs() < 0.1,
        "expected input width 536.0 inside 552.0pt row with px(8.0), got {:?}",
        input.rect
    );
    assert!(
        input.single_line_scroll > 200.0,
        "expected single_line_scroll > 200.0 for >800pt unbroken value, got {}",
        input.single_line_scroll
    );
    let ime = rt.core().ime_area.expect("focused single-line input publishes ime_area");
    assert!(
        ime[0] >= 8.0 - 0.1 && ime[0] + ime[2] <= 544.0 + 0.1,
        "ime_area must stay inside [8.0, 544.0], got {ime:?}"
    );

    fn overflow_view(edit: &TextEdit, _: &mut Cx<TextEdit>) -> El {
        let style = TextStyle::new(14.0, 400.0);
        col()
            .key("root")
            .size(400.0, 200.0)
            .gap(8.0)
            .child(
                col()
                    .key("card-w")
                    .w(146.0)
                    .child(text_input(edit, style).key("fixed-w").single_line().w(280.0)),
            )
            .child(
                row()
                    .key("card-min-w")
                    .w(146.0)
                    .child(text_input(edit, style).key("fixed-min-w").single_line().min_w(280.0)),
            )
    }

    let rt_escape = run_once(TextEdit::new("hello"), overflow_view, (400.0, 200.0));
    let warnings = rt_escape.overflow_warnings();
    assert_eq!(warnings.len(), 2, "expected 2 Escape warnings: {warnings:?}");
    assert_eq!(warnings[0].kind, OverflowKind::Escape);
    assert_eq!(warnings[0].path, "root/card-w/fixed-w");
    assert!((warnings[0].overflow_pt - 134.0).abs() < 0.2, "overflow_pt={}", warnings[0].overflow_pt);
    assert_eq!(warnings[1].kind, OverflowKind::Escape);
    assert_eq!(warnings[1].path, "root/card-min-w/fixed-min-w");
    assert!((warnings[1].overflow_pt - 134.0).abs() < 0.2, "overflow_pt={}", warnings[1].overflow_pt);
}

#[test]
fn overflow_pass_keeps_el_and_node_sizes_unchanged() {
    #[cfg(target_pointer_width = "64")]
    {
        assert_eq!(std::mem::size_of::<El>(), 160, "El must stay packed at 160 bytes");
        assert_eq!(std::mem::size_of::<Node>(), 144, "Node must stay packed at 144 bytes");
    }
    assert!(std::mem::size_of::<El>() <= 160);
    assert!(std::mem::size_of::<Node>() <= 144);
}