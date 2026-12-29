use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use rune_json::json;
use crate::{App, AppSpec, Cx, El, Env, Runtime, el};
use crate::app::SharedCore;
use super::*;

#[derive(Default)]
struct State {
    views: Arc<AtomicUsize>,
    focus_events: Vec<bool>,
    visibility_events: Vec<bool>,
}

fn test_runtime() -> (Runtime<State>, Arc<SharedCore>, Arc<AtomicUsize>) {
    let views = Arc::new(AtomicUsize::new(0));
    let counter = views.clone();
    let spec = AppSpec::new(
        "web-platform-events",
        (390.0, 844.0),
        State::default,
        |s: &State, _: &mut Cx<State>| -> El {
            s.views.fetch_add(1, Ordering::Relaxed);
            el().size(100.0, 40.0)
        },
    );
    let app = App::new(spec)
        .init(move || State { views: counter.clone(), ..Default::default() })
        .on_focus(|s, focused, _| s.focus_events.push(focused))
        .on_visibility(|s, visible, _| s.visibility_events.push(visible));
    let (rt, shared, _, _, _) = super::super::start_web_runtime(
        app,
        (390.0, 844.0),
        Env::default(),
        Arc::new(|| {}),
        Arc::new(|| {}),
    );
    shared.core.set_visible(true);
    (rt, shared.core.clone(), views)
}

#[test]
fn motion_contrast_languages_and_focus_short_circuit_unchanged_values() {
    let (mut rt, _, _) = test_runtime();

    // Defaults: reduced_motion = false, reduced_transparency = false, contrast = None.
    assert!(!apply_motion(rt.core_mut(), &json!({ "kind": "motion", "reduced": false })));
    assert!(apply_motion(rt.core_mut(), &json!({ "kind": "motion", "reduced": true })));
    assert!(!apply_motion(rt.core_mut(), &json!({ "kind": "motion", "reduced": true })));
    assert!(apply_motion(rt.core_mut(), &json!({ "kind": "motion", "reduced": false })));

    assert!(!apply_transparency(rt.core_mut(), &json!({ "kind": "transparency", "reduced": false })));
    assert!(apply_transparency(rt.core_mut(), &json!({ "kind": "transparency", "reduced": true })));
    assert!(!apply_transparency(rt.core_mut(), &json!({ "kind": "transparency", "reduced": true })));
    assert!(apply_transparency(rt.core_mut(), &json!({ "kind": "transparency", "reduced": false })));

    let colors = json!([
        [0, 0, 0], [255, 255, 255], [0, 120, 215], [255, 255, 255],
        [128, 128, 128], [32, 32, 32], [255, 255, 255], [80, 160, 255]
    ]);
    assert!(!apply_contrast(rt.core_mut(), &json!({ "kind": "contrast", "colors": null, "increased": false })));
    assert!(!rt.core().system_increased_contrast());
    // Forced colors sets both system_contrast and system_increased_contrast, even if "increased" is omitted.
    assert!(apply_contrast(rt.core_mut(), &json!({ "kind": "contrast", "colors": &colors })));
    assert!(rt.core().system_contrast().is_some());
    assert!(rt.core().system_increased_contrast());
    assert!(!apply_contrast(rt.core_mut(), &json!({ "kind": "contrast", "colors": colors, "increased": true })));
    // Leaving forced-colors while prefers-contrast: more stays on clears colors but keeps increased contrast.
    assert!(apply_contrast(rt.core_mut(), &json!({ "kind": "contrast", "colors": null, "increased": true })));
    assert!(rt.core().system_contrast().is_none());
    assert!(rt.core().system_increased_contrast());
    assert!(!apply_contrast(rt.core_mut(), &json!({ "kind": "contrast", "colors": null, "increased": true })));
    // Turning prefers-contrast: more off clears increased contrast and triggers a redraw.
    assert!(apply_contrast(rt.core_mut(), &json!({ "kind": "contrast", "colors": null, "increased": false })));
    assert!(!rt.core().system_increased_contrast());
    assert!(!apply_contrast(rt.core_mut(), &json!({ "kind": "contrast", "colors": null, "increased": false })));
    // prefers-contrast: more alone (macOS/iOS/Linux browser without forced-colors) flips increased contrast.
    assert!(apply_contrast(rt.core_mut(), &json!({ "kind": "contrast", "colors": null, "increased": true })));
    assert!(rt.core().system_contrast().is_none());
    assert!(rt.core().system_increased_contrast());
    assert!(apply_contrast(rt.core_mut(), &json!({ "kind": "contrast", "colors": null, "increased": false })));
    assert!(!rt.core().system_increased_contrast());

    // Text scale defaults to 1.0, short-circuits repeats, and sanitizes invalid values.
    assert!(!apply_text_scale(rt.core_mut(), &json!({ "kind": "text_scale", "scale": 1.0 })));
    assert!(apply_text_scale(rt.core_mut(), &json!({ "kind": "text_scale", "scale": 1.5 })));
    assert_eq!(rt.system_text_scale(), 1.5);
    assert!(!apply_text_scale(rt.core_mut(), &json!({ "kind": "text_scale", "scale": 1.5 })));
    assert!(apply_text_scale(rt.core_mut(), &json!({ "kind": "text_scale", "scale": 0.0 })));
    assert_eq!(rt.system_text_scale(), 1.0);

    assert!(apply_languages(rt.core_mut(), &json!({ "kind": "languages", "languages": ["fr-FR", "en-US"] })));
    assert!(!apply_languages(rt.core_mut(), &json!({ "kind": "languages", "languages": [" fr-FR ", "", "en-US", "fr-FR"] })));
    assert!(apply_languages(rt.core_mut(), &json!({ "kind": "languages", "languages": ["de-DE"] })));

    assert_eq!(parse_hour_cycle(&json!("h23")), Some(crate::HourCycle::H24));
    assert_eq!(parse_hour_cycle(&json!("h24")), Some(crate::HourCycle::H24));
    assert_eq!(parse_hour_cycle(&json!("h11")), Some(crate::HourCycle::H12));
    assert_eq!(parse_hour_cycle(&json!("h12")), Some(crate::HourCycle::H12));
    assert_eq!(parse_hour_cycle(&json!("unknown")), None);
    assert!(!apply_hour_cycle(rt.core_mut(), &json!({ "kind": "hour_cycle", "hourCycle": "" })));
    assert!(apply_hour_cycle(rt.core_mut(), &json!({ "kind": "hour_cycle", "hourCycle": "h12" })));
    assert_eq!(rt.system_hour_cycle(), crate::HourCycle::H12);
    assert!(!apply_hour_cycle(rt.core_mut(), &json!({ "kind": "hour_cycle", "hourCycle": "h11" })));
    assert!(apply_hour_cycle(rt.core_mut(), &json!({ "kind": "hour_cycle", "hourCycle": "h23" })));
    assert_eq!(rt.system_hour_cycle(), crate::HourCycle::H24);
    assert!(!apply_hour_cycle(rt.core_mut(), &json!({ "kind": "hour_cycle", "hourCycle": "h24" })));
    // A second unseeded runtime still sees its first languagechange transition even after another
    // runtime already updated the process cache, while an explicit override keeps winning.
    let (mut unseeded, _, _) = test_runtime();
    assert!(apply_hour_cycle(unseeded.core_mut(), &json!({ "kind": "hour_cycle", "hourCycle": "h23" })));
    assert_eq!(unseeded.system_hour_cycle(), crate::HourCycle::H24);
    unseeded.set_system_hour_cycle(crate::HourCycle::H12);
    assert!(!apply_hour_cycle(unseeded.core_mut(), &json!({ "kind": "hour_cycle", "hourCycle": "h23" })));
    assert_eq!(unseeded.system_hour_cycle(), crate::HourCycle::H12);

    // Focus transitions None -> Some(true) once, then no-ops on duplicate true, then flips to false.
    {
        let (core, mut app) = rt.split_mut();
        assert_eq!(
            apply_focus(core, &mut app, &json!({ "kind": "focus", "focused": true })),
            FocusChange { focused: true, changed: true }
        );
        assert_eq!(
            apply_focus(core, &mut app, &json!({ "kind": "focus", "focused": true })),
            FocusChange { focused: true, changed: false }
        );
        assert_eq!(
            apply_focus(core, &mut app, &json!({ "kind": "focus", "focused": false })),
            FocusChange { focused: false, changed: true }
        );
        assert_eq!(
            apply_focus(core, &mut app, &json!({ "kind": "focus", "focused": false })),
            FocusChange { focused: false, changed: false }
        );
    }
    assert_eq!(rt.state.focus_events, vec![true, false]);
}

#[test]
fn visibility_short_circuits_unchanged_state_and_preserves_transitions() {
    let (mut rt, shared, _) = test_runtime();
    rt.frame(0.0);

    // Initial focus = true, visible = true.
    {
        let (core, mut app) = rt.split_mut();
        assert_eq!(
            apply_focus(core, &mut app, &json!({ "kind": "focus", "focused": true })),
            FocusChange { focused: true, changed: true }
        );
        assert_eq!(
            apply_visibility(core, &mut app, &shared, &json!({ "kind": "visibility", "visible": true, "focused": true })),
            VisibilityAction::NoOp
        );
        // Unfocused -> visible+focused with same visibility still triggers focus gain redraw.
        assert_eq!(
            apply_focus(core, &mut app, &json!({ "kind": "focus", "focused": false })),
            FocusChange { focused: false, changed: true }
        );
        assert_eq!(
            apply_visibility(core, &mut app, &shared, &json!({ "kind": "visibility", "visible": true, "focused": true })),
            VisibilityAction::Redraw
        );
        // Repeating visible+focused now no-ops.
        assert_eq!(
            apply_visibility(core, &mut app, &shared, &json!({ "kind": "visibility", "visible": true, "focused": true })),
            VisibilityAction::NoOp
        );
        // Visible -> hidden returns Hide; duplicate hidden returns NoOp.
        assert_eq!(
            apply_visibility(core, &mut app, &shared, &json!({ "kind": "visibility", "visible": false, "focused": false })),
            VisibilityAction::Hide
        );
        assert!(!shared.is_visible());
        assert_eq!(
            apply_visibility(core, &mut app, &shared, &json!({ "kind": "visibility", "visible": false, "focused": false })),
            VisibilityAction::NoOp
        );
        // Hidden -> visible returns Show and updates focus when focused.
        assert_eq!(
            apply_visibility(core, &mut app, &shared, &json!({ "kind": "visibility", "visible": true, "focused": true })),
            VisibilityAction::Show
        );
        assert!(shared.is_visible());
    }
    assert_eq!(rt.state.visibility_events, vec![false, true]);
}

#[test]
fn apply_init_decides_commit_noop_or_hidden_across_startup_states() {
    let (mut rt, shared, views) = test_runtime();
    let init = json!({
        "kind": "init",
        "h": 844,
        "insets": [0, 0, 0, 0],
        "visual": [0, 844, 844],
        "reduced": true,
        "reducedTransparency": true,
        "hover": false,
        "coarse": true,
        "colors": [
            [0, 0, 0], [255, 255, 255], [0, 120, 215], [255, 255, 255],
            [128, 128, 128], [32, 32, 32], [255, 255, 255], [80, 160, 255]
        ],
        "textScale": 1.5,
        "focused": true,
        "visible": true
    });

    assert_eq!(parse_primary_pointer(&init), PrimaryPointer::Touch);
    assert_eq!(parse_visual_viewport(&init["visual"]), Some([0.0, 844.0, 844.0]));
    let outcome = {
        let (core, mut app) = rt.split_mut();
        apply_init(core, &mut app, &shared, &init, true, true)
    };
    assert_eq!(
        outcome,
        InitOutcome {
            action: InitAction::CommitFrame,
            focus: FocusChange { focused: true, changed: true },
            clear_presented: false,
        }
    );
    assert!(rt.core().host.system_reduced_motion());
    assert!(rt.core().host.system_reduced_transparency());
    assert!(rt.core().system_contrast().is_some());
    assert!(rt.core().system_increased_contrast());
    assert_eq!(rt.system_text_scale(), 1.5);
    assert_eq!(rt.state.focus_events, vec![true]);

    rt.frame(0.0);
    assert_eq!(views.load(Ordering::Relaxed), 1);

    // Repeating the same init snapshot with unchanged viewport and pointer returns NoOp.
    let repeat = {
        let (core, mut app) = rt.split_mut();
        apply_init(core, &mut app, &shared, &init, false, false)
    };
    assert_eq!(
        repeat,
        InitOutcome {
            action: InitAction::NoOp,
            focus: FocusChange { focused: true, changed: false },
            clear_presented: false,
        }
    );

    // Viewport-only or pointer-only changes still request CommitFrame.
    let viewport_only = {
        let (core, mut app) = rt.split_mut();
        apply_init(core, &mut app, &shared, &init, true, false)
    };
    assert_eq!(viewport_only.action, InitAction::CommitFrame);
    let pointer_only = {
        let (core, mut app) = rt.split_mut();
        apply_init(core, &mut app, &shared, &init, false, true)
    };
    assert_eq!(pointer_only.action, InitAction::CommitFrame);

    // Hidden startup returns CommitHidden, clears presented cache, and does not fire on_visibility before frame 0.
    let (mut hidden_rt, hidden_shared, hidden_views) = test_runtime();
    let hidden_init = json!({
        "kind": "init",
        "h": 844,
        "insets": [0, 0, 0, 0],
        "visual": [0, 844, 844],
        "reduced": false,
        "hover": true,
        "coarse": false,
        "colors": null,
        "focused": false,
        "visible": false
    });
    assert_eq!(parse_primary_pointer(&hidden_init), PrimaryPointer::Hover);
    let hidden_outcome = {
        let (core, mut app) = hidden_rt.split_mut();
        apply_init(core, &mut app, &hidden_shared, &hidden_init, true, false)
    };
    assert_eq!(
        hidden_outcome,
        InitOutcome {
            action: InitAction::CommitHidden,
            focus: FocusChange { focused: false, changed: true },
            clear_presented: true,
        }
    );
    assert!(!hidden_shared.is_visible());
    assert!(hidden_rt.state.visibility_events.is_empty(), "hidden startup before frame 0 must not fire on_visibility");
    hidden_rt.frame(0.0);
    assert_eq!(hidden_views.load(Ordering::Relaxed), 1);

    // Becoming visible from a hidden state via init returns CommitFrame and clears presented cache.
    let show_init = json!({
        "kind": "init",
        "reduced": false,
        "colors": null,
        "focused": false,
        "visible": true
    });
    let show_outcome = {
        let (core, mut app) = hidden_rt.split_mut();
        apply_init(core, &mut app, &hidden_shared, &show_init, false, false)
    };
    assert_eq!(
        show_outcome,
        InitOutcome {
            action: InitAction::CommitFrame,
            focus: FocusChange { focused: false, changed: false },
            clear_presented: true,
        }
    );
    assert!(hidden_shared.is_visible());

    // Starting with shared.set_visible(false) already synced from document.hidden must still yield
    // CommitHidden on the startup init snapshot.
    let (mut pre_hidden_rt, pre_hidden_shared, _) = test_runtime();
    pre_hidden_shared.set_visible(false);
    let pre_hidden_outcome = {
        let (core, mut app) = pre_hidden_rt.split_mut();
        apply_init(core, &mut app, &pre_hidden_shared, &hidden_init, true, false)
    };
    assert_eq!(pre_hidden_outcome.action, InitAction::CommitHidden);
    assert!(pre_hidden_outcome.clear_presented);
    assert!(!pre_hidden_shared.is_visible());
}

#[test]
fn prefers_contrast_more_alone_sets_increased_contrast_and_reruns_view() {
    use std::cell::RefCell;
    use std::rc::Rc;

    type Seen = Rc<RefCell<Vec<(Option<crate::SystemContrast>, bool)>>>;
    let seen: Seen = Rc::default();
    let observed = seen.clone();
    let spec = AppSpec::new(
        "web-prefers-contrast",
        (390.0, 844.0),
        Seen::default,
        |s: &Seen, cx: &mut Cx<Seen>| -> El {
            s.borrow_mut().push((cx.system_contrast(), cx.system_increased_contrast()));
            el().size(100.0, 40.0)
        },
    );
    let app = App::new(spec).init(move || observed.clone());
    let (mut rt, shared, _, _, _) = super::super::start_web_runtime(
        app,
        (390.0, 844.0),
        Env::default(),
        Arc::new(|| {}),
        Arc::new(|| {}),
    );
    shared.core.set_visible(true);
    rt.frame(0.0);
    assert_eq!(seen.borrow().as_slice(), &[(None, false)]);

    // Startup init with only prefers-contrast: more (macOS/iOS/Linux browser) commits a frame.
    let init = json!({
        "kind": "init",
        "reduced": false,
        "colors": null,
        "increased": true,
        "focused": false,
        "visible": true
    });
    let outcome = {
        let (core, mut app) = rt.split_mut();
        apply_init(core, &mut app, &shared.core, &init, false, false)
    };
    assert_eq!(outcome.action, InitAction::CommitFrame);
    rt.frame(0.0);
    assert_eq!(seen.borrow().as_slice(), &[(None, false), (None, true)]);

    // Repeating the same init is a NoOp and does not rebuild the view.
    let repeat = {
        let (core, mut app) = rt.split_mut();
        apply_init(core, &mut app, &shared.core, &init, false, false)
    };
    assert_eq!(repeat.action, InitAction::NoOp);

    // Live contrast event turning prefers-contrast: more off marks dirty and re-runs the view.
    assert!(apply_contrast(rt.core_mut(), &json!({ "kind": "contrast", "colors": null, "increased": false })));
    rt.frame(0.0);
    assert_eq!(seen.borrow().as_slice(), &[(None, false), (None, true), (None, false)]);
}

#[test]
fn fullscreen_event_updates_cx_and_short_circuits_unchanged_values() {
    #[derive(Default)]
    struct FsState(std::rc::Rc<std::cell::RefCell<Vec<bool>>>);
    let seen = std::rc::Rc::new(std::cell::RefCell::new(Vec::<bool>::new()));
    let seen_init = seen.clone();
    let spec = AppSpec::new(
        "web-fullscreen",
        (390.0, 844.0),
        FsState::default,
        |s: &FsState, cx: &mut Cx<FsState>| -> El {
            s.0.borrow_mut().push(cx.is_full_screen());
            el().size(100.0, 40.0)
        },
    );
    let (mut rt, _, _, _, _) = super::super::start_web_runtime(
        App::new(spec).init(move || FsState(seen_init.clone())),
        (390.0, 844.0),
        Env::default(),
        Arc::new(|| {}),
        Arc::new(|| {}),
    );
    rt.frame(0.0);
    assert_eq!(seen.borrow().as_slice(), &[false]);
    assert!(!rt.core().is_full_screen());

    // Requesting fullscreen never flips is_full_screen optimistically.
    rt.update(|_, tx| tx.toggle_full_screen());
    rt.frame(0.0);
    assert!(!rt.core().is_full_screen());
    assert_eq!(seen.borrow().as_slice(), &[false, false]);
    assert_eq!(rt.core_mut().take_full_screen_request(), Some(crate::el::FullScreenRequest::Toggle));

    // Unchanged false event is a no-op.
    assert!(!apply_fullscreen(rt.core_mut(), &json!({ "kind": "fullscreen", "active": false })));

    // Confirmed fullscreenchange(true) flips state, marks dirty, and rebuilds view.
    assert!(apply_fullscreen(rt.core_mut(), &json!({ "kind": "fullscreen", "active": true })));
    assert!(rt.core().is_full_screen());
    rt.frame(0.0);
    assert_eq!(seen.borrow().as_slice(), &[false, false, true]);

    // Duplicate true event short-circuits without rebuilding.
    assert!(!apply_fullscreen(rt.core_mut(), &json!({ "kind": "fullscreen", "active": true })));

    // Leaving fullscreen flips back to false and rebuilds view.
    assert!(apply_fullscreen(rt.core_mut(), &json!({ "kind": "fullscreen", "active": false })));
    assert!(!rt.core().is_full_screen());
    rt.frame(0.0);
    assert_eq!(seen.borrow().as_slice(), &[false, false, true, false]);

    assert_eq!(std::mem::size_of::<El>(), 160);
    assert!(std::mem::size_of::<crate::Tx>() <= 400);
}

#[test]
fn web_html_templates_and_handler_allow_pinch_zoom_and_expose_wcag_landmarks() {
    let web_build = include_str!("../../../../../scripts/web-build.sh");
    let end = web_build
        .find("} > \"$out/.index.html.tmp.$$\"")
        .expect("scripts/web-build.sh must emit index.html");
    assert!(
        web_build[end..].contains("\"$out/.index.html.tmp.$$\" \"$out/index.html\""),
        "scripts/web-build.sh must atomically replace index.html",
    );
    let start = web_build[..end]
        .rfind("{\n        cat <<HTML")
        .or_else(|| web_build[..end].rfind("{\r\n        cat <<HTML"))
        .expect("start of index.html heredoc block");
    let index_html = &web_build[start..end];

    assert!(index_html.contains("<html lang=\"en\">"));
    assert!(index_html.contains("content=\"width=device-width,initial-scale=1,viewport-fit=cover\""));
    assert!(!index_html.contains("user-scalable=no"), "WCAG 1.4.4 forbids user-scalable=no");
    assert!(!index_html.contains("maximum-scale=1"), "WCAG 1.4.4 forbids maximum-scale=1");
    assert!(index_html.contains("touch-action:pinch-zoom"));
    assert!(!index_html.contains("touch-action:none"));
    assert!(index_html.contains(":focus-visible"));
    assert!(index_html.contains("<main id=\"status\" aria-live=\"polite\">"));

    let components = include_str!("../../../../../www/components.html");
    assert!(components.contains("<html lang=\"en\">"));
    assert!(components.contains("width=device-width, initial-scale=1.0, viewport-fit=cover"));
    assert!(!components.contains("user-scalable=no"));
    assert!(!components.contains("maximum-scale=1"));
    assert!(components.contains("touch-action: pinch-zoom"));
    assert!(!components.contains("touch-action: none"));
    assert!(components.contains(":focus-visible"));
    assert!(components.contains("<main id=\"status\" aria-live=\"polite\">"));

    let handler = include_str!("../web/handler.rs");
    assert!(handler.contains("self.borrowed.style_document_canvas(&canvas, &app.title);"));
    assert!(handler.contains("page::style_overlay_canvas(&canvas);"));
    assert!(handler.contains("self.borrowed.style_fullscreen_canvas(&canvas, &app.title);"));

    let page = include_str!("../web/page.rs");
    let extract_const = |name: &str| {
        let pat = format!("const {name}: &str = \"");
        let start = page.find(&pat).unwrap_or_else(|| panic!("page.rs missing {name}")) + pat.len();
        let end = start + page[start..].find("\";").unwrap_or_else(|| panic!("page.rs unterminated {name}"));
        &page[start..end]
    };
    let doc_css = extract_const("DOCUMENT_CANVAS_CSS");
    let overlay_css = extract_const("OVERLAY_CANVAS_CSS");
    let fullscreen_css = extract_const("FULLSCREEN_CANVAS_CSS");

    assert!(
        doc_css.contains("touch-action:pan-y pinch-zoom") && !doc_css.contains("touch-action:none"),
        "document canvas branch must allow pan-y pinch-zoom and never set touch-action:none",
    );
    assert!(
        overlay_css.contains("touch-action:none") && !overlay_css.contains("touch-action:pan-y pinch-zoom"),
        "click-through canvas branch must set touch-action:none",
    );
    assert!(
        fullscreen_css.contains("touch-action:none")
            && !fullscreen_css.contains("touch-action:pan-y pinch-zoom"),
        "non-document full-viewport canvas branch must set touch-action:none",
    );
    for (label, css) in [("document", doc_css), ("overlay", overlay_css), ("fullscreen", fullscreen_css)] {
        assert!(css.contains("-webkit-touch-callout:none"), "{label} canvas must disable iOS touch callout");
        assert!(
            css.contains("-webkit-tap-highlight-color:transparent"),
            "{label} canvas must hide iOS tap highlight",
        );
    }
    let lock_start = page.find("const SCROLL_LOCK_PROPS").expect("page.rs missing SCROLL_LOCK_PROPS");
    let lock_end = lock_start
        + page[lock_start..]
            .find("pub(super) fn style_overlay_canvas")
            .expect("page.rs missing style_overlay_canvas");
    let lock_block = &page[lock_start..lock_end];
    assert!(
        lock_block.contains("(\"overflow-x\", \"hidden\")")
            && lock_block.contains("(\"overflow-y\", \"hidden\")")
            && lock_block.contains("(\"overscroll-behavior-y\", \"none\")")
            && !lock_block.contains("(\"overflow\", \"hidden\")")
            && !lock_block.contains("(\"overscroll-behavior\", \"none\")")
            && !lock_block.contains("(\"overscroll-behavior-x\", \"none\")"),
        "full-viewport root/body must lock overflow-x/overflow-y longhands and only overscroll-behavior-y so horizontal Back/Forward swipes work",
    );
    for side in ["margin-top", "margin-right", "margin-bottom", "margin-left"] {
        assert!(lock_block.contains(&format!("(\"{side}\", \"0\")")), "page.rs must save/apply {side} longhand");
    }
    assert!(
        page.contains("get_property_priority") && page.contains("set_property_with_priority"),
        "page.rs must preserve inline !important priorities when restoring root/body longhands",
    );
    let give_back = &page[page.find("fn give_back_styles").expect("page.rs missing give_back_styles")..];
    assert_eq!(
        give_back.matches("set_css_text").count(),
        1,
        "give_back_styles may only call set_css_text on the borrowed canvas, preserving :root/body custom properties",
    );
}

#[test]
fn narrow_320px_viewport_200_percent_text_scale_and_pinch_zoom_propagate_cleanly() {
    use std::cell::RefCell;
    use std::rc::Rc;

    type Seen = Rc<RefCell<Vec<((f32, f32), f32, f32)>>>;
    let seen: Seen = Rc::default();
    let observed = seen.clone();
    let spec = AppSpec::new(
        "web-wcag-reflow",
        (320.0, 568.0),
        Seen::default,
        |s: &Seen, cx: &mut Cx<Seen>| -> El {
            s.borrow_mut().push((cx.window_size(), cx.system_text_scale(), cx.keyboard_inset()));
            el().size(100.0, 40.0)
        },
    );
    let (mut rt, shared, _, _, _) = super::super::start_web_runtime(
        App::new(spec).init(move || observed.clone()),
        (320.0, 568.0),
        Env::default(),
        Arc::new(|| {}),
        Arc::new(|| {}),
    );
    shared.core.set_visible(true);

    // Startup init at 320px narrow width with 200% root font-size (32px / 16px = 2.0)
    // and pinch-zoom active (visual: null).
    let init = json!({
        "kind": "init",
        "h": 568,
        "insets": [0, 0, 0, 0],
        "visual": null,
        "reduced": false,
        "hover": false,
        "coarse": true,
        "colors": null,
        "textScale": 2.0,
        "focused": true,
        "visible": true
    });
    let outcome = {
        let (core, mut app) = rt.split_mut();
        apply_init(core, &mut app, &shared.core, &init, false, false)
    };
    assert_eq!(outcome.action, InitAction::CommitFrame);

    let mut kb = super::super::viewport_keyboard::WebViewportKeyboard::default();
    let applied = super::super::viewport_keyboard::apply_web_viewport(
        rt.core_mut(),
        &mut kb,
        super::super::viewport_keyboard::WebViewportSample {
            layout_w: 320.0,
            layout_h: 568.0,
            large_h: 568.0,
            visual: None,
            embedded: false,
            hover_none: true,
            text_focused: true,
        },
    );
    assert!(!applied.has_visual_band);

    rt.frame(0.0);
    assert_eq!(rt.system_text_scale(), 2.0);
    assert_eq!(seen.borrow().as_slice(), &[((320.0, 568.0), 2.0, 0.0)]);

    // Live root font-size adjustment propagates and triggers a view rebuild.
    assert!(apply_text_scale(rt.core_mut(), &json!({ "kind": "text_scale", "scale": 1.5 })));
    rt.frame(0.0);
    assert_eq!(rt.system_text_scale(), 1.5);
    assert_eq!(seen.borrow().as_slice(), &[((320.0, 568.0), 2.0, 0.0), ((320.0, 568.0), 1.5, 0.0)]);
}

#[test]
fn multi_island_shared_core_page_hide_and_show_delivers_transitions_to_all_siblings() {
    // Primary and sibling island share one `Arc<SharedCore>` (as `App::web_island` does).
    // Once both have committed frames, hiding the document must deliver `VisibilityAction::Hide`
    // to BOTH runtimes (even though primary flips `shared.is_visible()` to `false` first) so
    // sibling canvases also release swap buffers, and showing must deliver `Show` to both.
    let (mut primary, shared, _) = test_runtime();
    let (mut sibling, _, _) = test_runtime();

    primary.frame(0.0);
    sibling.frame(0.0);
    assert!(primary.core().stats.commits > 0 && sibling.core().stats.commits > 0);
    assert!(shared.is_visible());
    assert!(primary.live_visible() && sibling.live_visible());

    let hide = json!({ "kind": "visibility", "visible": false, "focused": false });
    let primary_hide = {
        let (core, mut app) = primary.split_mut();
        apply_visibility(core, &mut app, &shared, &hide)
    };
    assert_eq!(primary_hide, VisibilityAction::Hide);
    assert!(!shared.is_visible());
    assert!(!primary.live_visible());

    // Sibling still has `live_visible() == true` even though `shared.is_visible()` is already false.
    let sibling_hide = {
        let (core, mut app) = sibling.split_mut();
        apply_visibility(core, &mut app, &shared, &hide)
    };
    assert_eq!(sibling_hide, VisibilityAction::Hide);
    assert!(!sibling.live_visible());

    // Duplicate hide is a NoOp for both.
    let sibling_hide_again = {
        let (core, mut app) = sibling.split_mut();
        apply_visibility(core, &mut app, &shared, &hide)
    };
    assert_eq!(sibling_hide_again, VisibilityAction::NoOp);

    // Returning to visible delivers `Show` to both primary and sibling.
    let show = json!({ "kind": "visibility", "visible": true, "focused": true });
    let primary_show = {
        let (core, mut app) = primary.split_mut();
        apply_visibility(core, &mut app, &shared, &show)
    };
    assert_eq!(primary_show, VisibilityAction::Show);
    assert!(shared.is_visible());
    assert!(primary.live_visible());

    let sibling_show = {
        let (core, mut app) = sibling.split_mut();
        apply_visibility(core, &mut app, &shared, &show)
    };
    assert_eq!(sibling_show, VisibilityAction::Show);
    assert!(sibling.live_visible());
}

#[test]
fn caret_blink_event_and_init_parse_clamp_and_short_circuit() {
    use std::time::Duration;

    let _: fn(crate::CaretBlinkRate) = crate::set_caret_blink_rate;
    assert_eq!(parse_caret_blink(&json!({})), None);
    assert_eq!(parse_caret_blink(&json!({ "mode": "bogus" })), None);
    assert_eq!(parse_caret_blink(&json!({ "mode": "period" })), None);
    assert_eq!(parse_caret_blink(&json!({ "mode": "system" })), Some(crate::CaretBlinkRate::System));
    assert_eq!(parse_caret_blink(&json!({ "mode": "off" })), Some(crate::CaretBlinkRate::Off));
    assert_eq!(
        parse_caret_blink(&json!({ "mode": "period", "onMs": 0.0, "offMs": 500.0 })),
        Some(crate::CaretBlinkRate::Off),
    );
    assert_eq!(
        parse_caret_blink(&json!({ "mode": "period", "onMs": 10.0, "offMs": 120_000.0 })),
        Some(crate::CaretBlinkRate::Period {
            on: Duration::from_millis(50),
            off: Duration::from_secs(60),
        }),
    );

    let (mut rt, shared, _) = test_runtime();
    assert_eq!(rt.system_caret_blink(), Some((0.5, 0.5)));

    // Unchanged default / invalid payloads are no-ops.
    assert!(!apply_caret_blink(rt.core_mut(), &json!({ "kind": "caret_blink", "mode": "system" })));
    assert!(!apply_caret_blink(rt.core_mut(), &json!({ "kind": "caret_blink", "mode": "unknown" })));

    // Disable blinking (steady caret) and short-circuit duplicates.
    assert!(apply_caret_blink(rt.core_mut(), &json!({ "kind": "caret_blink", "mode": "off" })));
    assert_eq!(rt.system_caret_blink(), None);
    assert!(!apply_caret_blink(rt.core_mut(), &json!({ "kind": "caret_blink", "mode": "off" })));

    // Asymmetric period and symmetric fallback when offMs is omitted.
    assert!(apply_caret_blink(
        rt.core_mut(),
        &json!({ "kind": "caret_blink", "mode": "period", "onMs": 600, "offMs": 400 }),
    ));
    assert_eq!(rt.system_caret_blink(), Some((0.6, 0.4)));
    assert!(apply_caret_blink(
        rt.core_mut(),
        &json!({ "kind": "caret_blink", "mode": "period", "onMs": 530 }),
    ));
    assert_eq!(rt.system_caret_blink(), Some((0.53, 0.53)));

    // Resetting to system restores the 500 ms web fallback.
    assert!(apply_caret_blink(rt.core_mut(), &json!({ "kind": "caret_blink", "mode": "system" })));
    assert_eq!(rt.system_caret_blink(), Some((0.5, 0.5)));

    // Startup init snapshot applies an explicit host-page caretBlink override.
    let init = json!({
        "kind": "init",
        "reduced": false,
        "colors": null,
        "caretBlink": { "mode": "off" },
        "focused": false,
        "visible": true
    });
    let outcome = {
        let (core, mut app) = rt.split_mut();
        apply_init(core, &mut app, &shared, &init, false, false)
    };
    assert_eq!(outcome.action, InitAction::CommitFrame);
    assert_eq!(rt.system_caret_blink(), None);
}