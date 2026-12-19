//! Host-runnable unit tests for `WritingTools` / `El::writing_tools`, iOS `UITextInputTraits`
//! mapping, secure/non-prose/purpose clamping, `UIWritingToolsCoordinator` pure range/replacement
//! logic (including `TextEdit` undo), and `UIEditMenuInteraction` `suggestedActions` classifiers.

use crate::edit::{ImeText, TextEdit};
use crate::{
    Cx, El, Env, ImePurpose, InputMode, Runtime, TextStyle, TouchPhase, WritingTools, col, el,
    text_input,
};

use super::super::edit_menu::{
    EditMenuActions, is_writing_tools_menu_identifier, is_writing_tools_selector,
    standard_menu_allows_writing_tools,
};
use super::doc::{DocKind, TextDoc};
use super::session::{SessionEffect, SessionManager, sample_runtime};
use super::traits::{
    TextTraits, UI_WRITING_TOOLS_BEHAVIOR_COMPLETE, UI_WRITING_TOOLS_BEHAVIOR_DEFAULT,
    UI_WRITING_TOOLS_BEHAVIOR_LIMITED, UI_WRITING_TOOLS_BEHAVIOR_NONE,
    UI_WRITING_TOOLS_RESULT_DEFAULT, UI_WRITING_TOOLS_RESULT_PLAIN_TEXT,
    ui_writing_tools_behavior, ui_writing_tools_result_options,
};
use super::writing_tools::{
    CONTEXT_SCOPE_FULL_DOCUMENT, CONTEXT_SCOPE_USER_SELECTION, CONTEXT_SCOPE_VISIBLE_AREA,
    NS_NOT_FOUND_USIZE, STATE_INACTIVE, STATE_INTERACTIVE_RESTING, STATE_INTERACTIVE_STREAMING,
    STATE_NONINTERACTIVE, apply_coordinator_replacement, apply_coordinator_selection,
    map_context_range_to_doc, plan_context_range, should_clear_context_for_state,
    underline_segment,
};

const ALL_MODES: [InputMode; 8] = [
    InputMode::Text,
    InputMode::Email,
    InputMode::Url,
    InputMode::Search,
    InputMode::Numeric,
    InputMode::Decimal,
    InputMode::Tel,
    InputMode::None,
];

const ALL_POLICIES: [WritingTools; 4] = [
    WritingTools::Default,
    WritingTools::None,
    WritingTools::Limited,
    WritingTools::Complete,
];

#[test]
fn writing_tools_enum_defaults_and_ui_trait_mapping() {
    assert_eq!(WritingTools::default(), WritingTools::Default);
    assert_eq!(UI_WRITING_TOOLS_BEHAVIOR_NONE, -1);
    assert_eq!(UI_WRITING_TOOLS_BEHAVIOR_DEFAULT, 0);
    assert_eq!(UI_WRITING_TOOLS_BEHAVIOR_COMPLETE, 1);
    assert_eq!(UI_WRITING_TOOLS_BEHAVIOR_LIMITED, 2);
    assert_eq!(UI_WRITING_TOOLS_RESULT_DEFAULT, 0);
    assert_eq!(UI_WRITING_TOOLS_RESULT_PLAIN_TEXT, 1 << 0);

    for mode in [InputMode::Text, InputMode::Search] {
        for (policy, expected_behavior, expected_enabled) in [
            (WritingTools::Default, UI_WRITING_TOOLS_BEHAVIOR_DEFAULT, true),
            (WritingTools::None, UI_WRITING_TOOLS_BEHAVIOR_NONE, false),
            (WritingTools::Limited, UI_WRITING_TOOLS_BEHAVIOR_LIMITED, true),
            (WritingTools::Complete, UI_WRITING_TOOLS_BEHAVIOR_COMPLETE, true),
        ] {
            let b = ui_writing_tools_behavior(mode, false, policy);
            assert_eq!(b, expected_behavior, "mode={mode:?} policy={policy:?}");
            let opts = ui_writing_tools_result_options(b);
            assert_eq!(
                opts,
                if expected_enabled {
                    UI_WRITING_TOOLS_RESULT_PLAIN_TEXT
                } else {
                    UI_WRITING_TOOLS_RESULT_DEFAULT
                }
            );
            let traits = TextTraits::from_field(mode, false, false, false, None, None)
                .unwrap()
                .with_writing_tools(mode, policy);
            assert_eq!(traits.writing_tools_behavior, expected_behavior);
            assert_eq!(traits.allowed_writing_tools_result_options, opts);
            assert_eq!(traits.writing_tools_enabled(), expected_enabled);
        }
    }

    for mode in [
        InputMode::Email,
        InputMode::Url,
        InputMode::Numeric,
        InputMode::Decimal,
        InputMode::Tel,
        InputMode::None,
    ] {
        for policy in ALL_POLICIES {
            assert_eq!(
                ui_writing_tools_behavior(mode, false, policy),
                UI_WRITING_TOOLS_BEHAVIOR_NONE,
                "non-prose mode {mode:?} must disable Writing Tools for {policy:?}"
            );
            if let Some(base) = TextTraits::from_field(mode, true, false, false, None, None) {
                let traits = base.with_writing_tools(mode, policy);
                assert_eq!(traits.writing_tools_behavior, UI_WRITING_TOOLS_BEHAVIOR_NONE);
                assert_eq!(traits.allowed_writing_tools_result_options, UI_WRITING_TOOLS_RESULT_DEFAULT);
                assert!(!traits.writing_tools_enabled());
            }
        }
    }

    let pw_app = TextTraits::for_app(ImePurpose::Password);
    assert_eq!(pw_app.writing_tools_behavior, UI_WRITING_TOOLS_BEHAVIOR_NONE);
    assert_eq!(pw_app.allowed_writing_tools_result_options, UI_WRITING_TOOLS_RESULT_DEFAULT);
    assert!(!pw_app.writing_tools_enabled());

    let term_app = TextTraits::for_app(ImePurpose::Terminal);
    assert_eq!(term_app.writing_tools_behavior, UI_WRITING_TOOLS_BEHAVIOR_NONE);
    assert_eq!(term_app.allowed_writing_tools_result_options, UI_WRITING_TOOLS_RESULT_DEFAULT);
    assert!(!term_app.writing_tools_enabled());

    let normal_app = TextTraits::for_app(ImePurpose::Normal);
    assert_eq!(normal_app.writing_tools_behavior, UI_WRITING_TOOLS_BEHAVIOR_DEFAULT);
    assert_eq!(normal_app.allowed_writing_tools_result_options, UI_WRITING_TOOLS_RESULT_PLAIN_TEXT);
    assert!(normal_app.writing_tools_enabled());
}

#[test]
fn writing_tools_secure_clamping_all_modes_and_policies() {
    for mode in ALL_MODES {
        for policy in ALL_POLICIES {
            assert_eq!(
                ui_writing_tools_behavior(mode, true, policy),
                UI_WRITING_TOOLS_BEHAVIOR_NONE,
                "secure field must clamp mode={mode:?} policy={policy:?}"
            );
            for single_line in [false, true] {
                if let Some(base) =
                    TextTraits::from_field(mode, single_line, true, false, None, None)
                {
                    let traits = base.with_writing_tools(mode, policy);
                    assert_eq!(traits.writing_tools_behavior, UI_WRITING_TOOLS_BEHAVIOR_NONE);
                    assert_eq!(
                        traits.allowed_writing_tools_result_options,
                        UI_WRITING_TOOLS_RESULT_DEFAULT
                    );
                    assert!(!traits.writing_tools_enabled());
                }
            }
        }
    }
}

#[test]
fn context_range_planning_and_validation() {
    // UserSelection normalizes and clamps selection bounds.
    assert_eq!(plan_context_range(CONTEXT_SCOPE_USER_SELECTION, 12, (2, 7)), (2, 5));
    assert_eq!(plan_context_range(CONTEXT_SCOPE_USER_SELECTION, 12, (7, 2)), (2, 5));
    assert_eq!(plan_context_range(CONTEXT_SCOPE_USER_SELECTION, 12, (4, 4)), (4, 0));
    assert_eq!(plan_context_range(CONTEXT_SCOPE_USER_SELECTION, 10, (20, 30)), (10, 0));

    // FullDocument, VisibleArea, and unknown scopes evaluate the full window.
    assert_eq!(plan_context_range(CONTEXT_SCOPE_FULL_DOCUMENT, 12, (2, 7)), (0, 12));
    assert_eq!(plan_context_range(CONTEXT_SCOPE_VISIBLE_AREA, 12, (2, 7)), (0, 12));
    assert_eq!(plan_context_range(99, 12, (2, 7)), (0, 12));

    // Valid, NSNotFound, overflow, out-of-bounds, and shifted-window checks.
    assert_eq!(map_context_range_to_doc(0, 5, 10, 10, 12), Some((0, 5)));
    assert_eq!(map_context_range_to_doc(12, 0, 10, 10, 12), Some((12, 12)));
    assert_eq!(map_context_range_to_doc(NS_NOT_FOUND_USIZE, 0, 0, 0, 12), None);
    assert_eq!(map_context_range_to_doc(usize::MAX, 1, 0, 0, 12), None);
    assert_eq!(map_context_range_to_doc(10, 3, 0, 0, 12), None);
    assert_eq!(map_context_range_to_doc(0, 5, 10, 11, 12), None);

    assert!(should_clear_context_for_state(STATE_INACTIVE));
    assert!(!should_clear_context_for_state(STATE_NONINTERACTIVE));
    assert!(!should_clear_context_for_state(STATE_INTERACTIVE_RESTING));
    assert!(!should_clear_context_for_state(STATE_INTERACTIVE_STREAMING));

    assert_eq!(underline_segment([10.0, 20.0, 80.0, 18.0]), ([10.0, 37.0], [90.0, 37.0]));
    let (p0, p1) = underline_segment([f32::NAN, f32::INFINITY, -1.0, 0.0]);
    assert!(p0[0].is_finite() && p0[1].is_finite() && p1[0] > p0[0]);
}

#[test]
fn coordinator_replacement_and_selection_guard_secure_and_app_docs() {
    let mut sec = TextDoc::new(DocKind::SecureField, true, false, None, None, true);
    assert_eq!(apply_coordinator_replacement(&mut sec, 0, 0, 0, "abc"), None);
    assert_eq!(apply_coordinator_selection(&mut sec, 0, 0, 0), None);

    let mut app = TextDoc::new(DocKind::AppEditor, false, false, None, None, false);
    assert_eq!(apply_coordinator_replacement(&mut app, 0, 0, 0, "abc"), None);
    assert_eq!(apply_coordinator_selection(&mut app, 0, 0, 0), None);

    let ime = ImeText {
        text: "teh fox".to_owned(),
        start: 16,
        selection: 0..3,
    };
    let mut plain = TextDoc::new(DocKind::PlainField, false, true, Some(&ime), None, false);
    // Shifted base_start and out-of-bounds ranges are rejected without modifying shadow text.
    assert_eq!(apply_coordinator_replacement(&mut plain, 0, 3, 0, "the"), None);
    assert_eq!(apply_coordinator_replacement(&mut plain, 0, 99, 16, "the"), None);
    assert_eq!(plain.text(), "teh fox");

    let edits = apply_coordinator_replacement(&mut plain, 0, 3, 16, "the").unwrap();
    assert!(!edits.is_empty());
    assert_eq!(plain.text(), "the fox");

    assert_eq!(apply_coordinator_selection(&mut plain, 4, 3, 0), None);
    assert!(apply_coordinator_selection(&mut plain, 4, 3, 16).is_some());
    assert_eq!(plain.selected_range_utf16(), (4, 7));
}

struct WtForm {
    body: TextEdit,
    policy: WritingTools,
    pw_before: TextEdit,
    pw_after: TextEdit,
    pw_model: TextEdit,
    nested_secure: TextEdit,
}

fn wt_view(s: &WtForm, _: &mut Cx<WtForm>) -> El {
    let style = TextStyle::new(16.0, 400.0);
    col()
        .size(320.0, 320.0)
        .child(el().key("bare").writing_tools(WritingTools::Complete))
        .child(
            text_input(&s.body, style)
                .key("body")
                .size(260.0, 40.0)
                .autocorrect(false)
                .writing_tools(s.policy)
                .on_edit(|st: &mut WtForm| &mut st.body),
        )
        .child(
            text_input(&s.pw_before, style)
                .key("pw_before")
                .size(260.0, 40.0)
                .writing_tools(WritingTools::Complete)
                .secure()
                .on_edit(|st: &mut WtForm| &mut st.pw_before),
        )
        .child(
            text_input(&s.pw_after, style)
                .key("pw_after")
                .size(260.0, 40.0)
                .secure()
                .writing_tools(WritingTools::Complete)
                .on_edit(|st: &mut WtForm| &mut st.pw_after),
        )
        .child(
            text_input(&s.pw_model, style)
                .key("pw_model")
                .size(260.0, 40.0)
                .writing_tools(WritingTools::Complete)
                .on_edit(|st: &mut WtForm| &mut st.pw_model),
        )
        .child(
            col().secure().child(
                text_input(&s.nested_secure, style)
                    .key("nested_secure")
                    .size(260.0, 40.0)
                    .writing_tools(WritingTools::Complete)
                    .on_edit(|st: &mut WtForm| &mut st.nested_secure),
            ),
        )
}

fn tap(rt: &mut Runtime<WtForm>, id: u64, key: &str, t: f64) {
    let (x, y) = rt.find(key).unwrap();
    rt.touch(id, TouchPhase::Started, x, y, t);
    rt.frame(1.0 / 60.0);
    rt.touch(id, TouchPhase::Ended, x, y, t + 0.04);
    rt.frame(1.0 / 60.0);
}

#[test]
fn el_writing_tools_setter_preserves_input_spec_and_clamps_secure() {
    let mut rt = Runtime::new(
        WtForm {
            body: TextEdit::new("teh quick fox"),
            policy: WritingTools::Complete,
            pw_before: TextEdit::default(),
            pw_after: TextEdit::default(),
            pw_model: TextEdit::new("secret").secure(),
            nested_secure: TextEdit::default(),
        },
        wt_view,
        (320.0, 320.0),
        Env::new(true, 3.0),
    );
    rt.window_focus(true);
    rt.frame(0.0);

    let find_input = |key: &str| {
        rt.tree
            .nodes
            .iter()
            .find(|n| n.key.as_deref() == Some(key))
            .unwrap()
            .input
            .as_deref()
    };

    assert!(find_input("bare").is_none());

    let body = find_input("body").unwrap();
    assert_eq!(body.writing_tools, WritingTools::Complete);
    assert_eq!(body.effective_writing_tools(), WritingTools::Complete);
    assert_eq!(body.autocorrect, Some(false));
    assert!(!body.single_line);

    let sec_clone = body.clone_for_flatten(true);
    assert_eq!(sec_clone.writing_tools, WritingTools::None);
    assert_eq!(sec_clone.effective_writing_tools(), WritingTools::None);

    let mut fresh = crate::el::InputSpec::new(
        TextEdit::new("scratch"),
        crate::el::input::InputModelFlags::default(),
    );
    fresh.writing_tools = WritingTools::Limited;
    assert!(fresh.reset_for_pool());
    assert_eq!(fresh.writing_tools, WritingTools::Default);

    for key in ["pw_before", "pw_after", "pw_model"] {
        let spec = find_input(key).unwrap();
        assert_eq!(spec.writing_tools, WritingTools::None, "{key} must clamp writing_tools");
        assert_eq!(spec.effective_writing_tools(), WritingTools::None);
    }

    // Focusing the field inside `col().secure()` also resolves to `WritingTools::None`.
    tap(&mut rt, 1, "nested_secure", 0.0);
    assert_eq!(rt.core().focused_editable_writing_tools(), Some(WritingTools::None));
    let mut mgr = SessionManager::default();
    let out = mgr.sync(sample_runtime(rt.core_mut()));
    assert!(matches!(
        out.effects.as_slice(),
        [SessionEffect::OpenResponder { traits, .. }]
            if traits.writing_tools_behavior == UI_WRITING_TOOLS_BEHAVIOR_NONE
                && !traits.writing_tools_enabled()
    ));
}

#[test]
fn runtime_writing_tools_rewrite_supports_undo_and_reloads_traits() {
    let mut rt = Runtime::new(
        WtForm {
            body: TextEdit::new("teh quick fox"),
            policy: WritingTools::Complete,
            pw_before: TextEdit::default(),
            pw_after: TextEdit::default(),
            pw_model: TextEdit::new("secret").secure(),
            nested_secure: TextEdit::default(),
        },
        wt_view,
        (320.0, 320.0),
        Env::new(true, 3.0),
    );
    rt.window_focus(true);
    rt.frame(0.0);
    let mut mgr = SessionManager::default();

    tap(&mut rt, 1, "body", 0.0);
    let out1 = mgr.sync(sample_runtime(rt.core_mut()));
    assert!(matches!(
        out1.effects.as_slice(),
        [SessionEffect::OpenResponder { traits, .. }]
            if traits.writing_tools_behavior == UI_WRITING_TOOLS_BEHAVIOR_COMPLETE
                && traits.allowed_writing_tools_result_options == UI_WRITING_TOOLS_RESULT_PLAIN_TEXT
                && traits.writing_tools_enabled()
    ));
    let id = mgr.active().unwrap().id;
    let base = mgr.active().unwrap().doc.base_start();
    assert_eq!(base, 0);

    let outcome = mgr
        .mutate(id, |d| apply_coordinator_replacement(d, 0, 3, base, "the").unwrap())
        .unwrap();
    assert_eq!(mgr.active().unwrap().doc.text(), "the quick fox");
    for edit in outcome.edits {
        rt.core_mut().queue_keyboard_edit(outcome.target.clone(), edit);
    }
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.body.text, "the quick fox");

    // Rewrites apply through `Ime::Select` + `Ime::Commit` so `TextEdit::undo` reverts cleanly.
    rt.update(|s, _| s.body.undo());
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.body.text, "teh quick fox");

    // Disabling Writing Tools triggers `ReloadTraits` with `UIWritingToolsBehaviorNone`.
    rt.update(|s, _| s.policy = WritingTools::None);
    rt.frame(1.0 / 60.0);
    let out2 = mgr.sync(sample_runtime(rt.core_mut()));
    assert!(out2.effects.iter().any(|e| matches!(
        e,
        SessionEffect::ReloadTraits { id: sid, traits }
            if *sid == id
                && traits.writing_tools_behavior == UI_WRITING_TOOLS_BEHAVIOR_NONE
                && traits.allowed_writing_tools_result_options == UI_WRITING_TOOLS_RESULT_DEFAULT
                && !traits.writing_tools_enabled()
    )));
}

#[test]
fn edit_menu_suggested_actions_classifiers() {
    assert!(is_writing_tools_selector("showWritingTools:"));
    for other in ["paste:", "copy:", "cut:", "selectAll:", "_showWritingTools:", ""] {
        assert!(!is_writing_tools_selector(other), "unexpected selector match: {other}");
    }

    for id in [
        "com.apple.menu.writing-tools",
        "com.apple.menu.Writing-Tools",
        "com.apple.menu.writingTools",
    ] {
        assert!(is_writing_tools_menu_identifier(id), "expected menu id match: {id}");
    }
    for other in [
        "",
        "com.apple.menu.standard-edit",
        "com.apple.menu.writing-direction",
        "com.apple.menu.format",
        "com.apple.menu.lookup",
    ] {
        assert!(!is_writing_tools_menu_identifier(other), "unexpected menu id match: {other}");
    }

    let undo_only = EditMenuActions(EditMenuActions::UNDO | EditMenuActions::REDO);
    let copy_only = EditMenuActions(EditMenuActions::COPY);
    assert!(!standard_menu_allows_writing_tools(copy_only, false));
    assert!(!standard_menu_allows_writing_tools(EditMenuActions::NONE, true));
    assert!(!standard_menu_allows_writing_tools(undo_only, true));
    assert!(standard_menu_allows_writing_tools(copy_only, true));
    assert!(standard_menu_allows_writing_tools(
        EditMenuActions(EditMenuActions::COPY | EditMenuActions::UNDO),
        true
    ));
}

#[test]
fn objc_bridges_register_writing_tools_selectors() {
    let editing = include_str!("input/editing.rs");
    for sel in [
        "sel!(writingToolsBehavior)",
        "sel!(allowedWritingToolsResultOptions)",
    ] {
        assert!(editing.contains(sel), "editing.rs must register {sel}");
    }

    let uikit = include_str!("writing_tools/uikit.rs");
    for needle in [
        "lookup_class(c\"UIWritingToolsCoordinator\")",
        "lookup_class(c\"UIWritingToolsCoordinatorContext\")",
        "lookup_protocol(c\"UIWritingToolsCoordinatorDelegate\")",
        "writingToolsCoordinator:requestsContextsForScope:completion:",
        "writingToolsCoordinator:replaceRange:inContext:proposedText:reason:animationParameters:completion:",
        "writingToolsCoordinator:selectRanges:inContext:completion:",
        "writingToolsCoordinator:requestsBoundingBezierPathsForRange:inContext:completion:",
        "writingToolsCoordinator:requestsUnderlinePathsForRange:inContext:completion:",
        "writingToolsCoordinator:prepareForTextAnimation:forRange:inContext:completion:",
        "writingToolsCoordinator:requestsPreviewForTextAnimation:ofRange:inContext:completion:",
        "writingToolsCoordinator:finishTextAnimation:forRange:inContext:completion:",
    ] {
        assert!(uikit.contains(needle), "writing_tools/uikit.rs must contain {needle}");
    }
}
