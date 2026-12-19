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
    ContextStamp, NS_NOT_FOUND_USIZE, STATE_INACTIVE, STATE_INTERACTIVE_RESTING,
    STATE_INTERACTIVE_STREAMING, STATE_NONINTERACTIVE, apply_coordinator_replacement,
    apply_coordinator_selection, map_context_range_to_doc, plan_context_range,
    should_clear_context_for_state, underline_segment,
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

    // Valid, NSNotFound, overflow, out-of-bounds, shifted-window, and stale-revision checks.
    let s10 = ContextStamp { base_start: 10, text_revision: 0 };
    let s11 = ContextStamp { base_start: 11, text_revision: 0 };
    let s10_rev1 = ContextStamp { base_start: 10, text_revision: 1 };
    let s0 = ContextStamp { base_start: 0, text_revision: 0 };
    let sample = "hello world!";
    assert_eq!(map_context_range_to_doc(0, 5, s10, s10, sample), Some((0, 5)));
    assert_eq!(map_context_range_to_doc(12, 0, s10, s10, sample), Some((12, 12)));
    assert_eq!(map_context_range_to_doc(0, 0, s0, s0, ""), Some((0, 0)));
    assert_eq!(map_context_range_to_doc(0, 1, s0, s0, ""), None);
    assert_eq!(map_context_range_to_doc(NS_NOT_FOUND_USIZE, 0, s0, s0, sample), None);
    assert_eq!(map_context_range_to_doc(usize::MAX, 1, s0, s0, sample), None);
    assert_eq!(map_context_range_to_doc(10, 3, s0, s0, sample), None);
    assert_eq!(map_context_range_to_doc(0, 5, s10, s11, sample), None);
    assert_eq!(map_context_range_to_doc(0, 5, s10, s10_rev1, sample), None);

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
    let sec_stamp = ContextStamp::of(&sec);
    assert_eq!(apply_coordinator_replacement(&mut sec, 0, 0, sec_stamp, "abc"), None);
    assert_eq!(apply_coordinator_selection(&mut sec, 0, 0, sec_stamp), None);

    let mut app = TextDoc::new(DocKind::AppEditor, false, false, None, None, false);
    let app_stamp = ContextStamp::of(&app);
    assert_eq!(apply_coordinator_replacement(&mut app, 0, 0, app_stamp, "abc"), None);
    assert_eq!(apply_coordinator_selection(&mut app, 0, 0, app_stamp), None);

    let ime = ImeText {
        text: "teh fox".to_owned(),
        start: 16,
        selection: 0..3,
    };
    let mut plain = TextDoc::new(DocKind::PlainField, false, true, Some(&ime), None, false);
    let stamp = ContextStamp::of(&plain);
    let shifted = ContextStamp { base_start: 0, text_revision: stamp.text_revision };
    // Shifted base_start and out-of-bounds ranges are rejected without modifying shadow text.
    assert_eq!(apply_coordinator_replacement(&mut plain, 0, 3, shifted, "the"), None);
    assert_eq!(apply_coordinator_replacement(&mut plain, 0, 99, stamp, "the"), None);
    assert_eq!(plain.text(), "teh fox");

    let edits = apply_coordinator_replacement(&mut plain, 0, 3, stamp, "the").unwrap();
    assert!(!edits.is_empty());
    assert_eq!(plain.text(), "the fox");

    // Replacement incremented `text_revision`, so the old stamp is rejected until refreshed.
    let updated = ContextStamp::of(&plain);
    assert_ne!(updated.text_revision, stamp.text_revision);
    assert_eq!(apply_coordinator_selection(&mut plain, 4, 3, stamp), None);
    assert_eq!(apply_coordinator_selection(&mut plain, 4, 3, shifted), None);
    assert!(apply_coordinator_selection(&mut plain, 4, 3, updated).is_some());
    assert_eq!(plain.selected_range_utf16(), (4, 7));
}

#[test]
fn split_surrogate_ranges_are_rejected_without_deleting_emoji() {
    // "a😀b" in UTF-16: 'a' at 0, high surrogate at 1, low surrogate at 2, 'b' at 3 (len 4).
    let ime = ImeText {
        text: "a😀b".to_owned(),
        start: 0,
        selection: 0..0,
    };
    let mut doc = TextDoc::new(DocKind::PlainField, false, true, Some(&ime), None, false);
    let stamp = ContextStamp::of(&doc);

    for (loc, len) in [(2, 0), (1, 1), (2, 1), (0, 2), (2, 2)] {
        assert_eq!(
            map_context_range_to_doc(loc, len, stamp, stamp, doc.text()),
            None,
            "split surrogate range ({loc}, {len}) must be rejected"
        );
        assert_eq!(apply_coordinator_replacement(&mut doc, loc, len, stamp, "x"), None);
        assert_eq!(apply_coordinator_replacement(&mut doc, loc, len, stamp, ""), None);
        assert_eq!(apply_coordinator_selection(&mut doc, loc, len, stamp), None);
    }
    assert_eq!(doc.text(), "a😀b");
    assert_eq!(ContextStamp::of(&doc), stamp);

    // Whole-scalar UTF-16 boundaries around the emoji still succeed.
    assert!(apply_coordinator_selection(&mut doc, 1, 2, stamp).is_some());
    assert_eq!(doc.selected_range_utf16(), (1, 3));
    assert!(apply_coordinator_replacement(&mut doc, 1, 2, stamp, "🎉").is_some());
    assert_eq!(doc.text(), "a🎉b");

    let stamp2 = ContextStamp::of(&doc);
    assert!(apply_coordinator_replacement(&mut doc, 3, 0, stamp2, "!").is_some());
    assert_eq!(doc.text(), "a🎉!b");

    // Multi-byte BMP characters (1 UTF-16 code unit, 3 UTF-8 bytes) use UTF-16 bounds, not bytes.
    assert_eq!(map_context_range_to_doc(1, 1, stamp, stamp, "aあb"), Some((1, 2)));
    assert_eq!(map_context_range_to_doc(3, 0, stamp, stamp, "aあb"), Some((3, 3)));
    assert_eq!(map_context_range_to_doc(3, 1, stamp, stamp, "aあb"), None);
}

#[test]
fn stale_context_rejected_after_external_edit_and_aba_revert() {
    let ime0 = ImeText {
        text: "teh fox".to_owned(),
        start: 16,
        selection: 0..3,
    };
    let mut doc = TextDoc::new(DocKind::PlainField, false, true, Some(&ime0), None, false);
    let stamp0 = ContextStamp::of(&doc);

    // Selection-only reconcile at the same text/window must not invalidate the active context.
    let ime_sel = ImeText {
        text: "teh fox".to_owned(),
        start: 16,
        selection: 4..7,
    };
    assert!(doc.reconcile(false, true, Some(&ime_sel), None, false));
    assert_eq!(ContextStamp::of(&doc), stamp0);

    // External edit at the exact same base_start bumps revision and rejects the stale stamp.
    let ime1 = ImeText {
        text: "NEW fox".to_owned(),
        start: 16,
        selection: 0..3,
    };
    assert!(doc.reconcile(false, true, Some(&ime1), None, false));
    assert_eq!(apply_coordinator_replacement(&mut doc, 0, 3, stamp0, "the"), None);
    assert_eq!(apply_coordinator_selection(&mut doc, 0, 3, stamp0), None);
    assert_eq!(doc.text(), "NEW fox");

    // Reverting text back to the original string (ABA) keeps rejecting stamp0.
    assert!(doc.reconcile(false, true, Some(&ime0), None, false));
    assert_eq!(apply_coordinator_replacement(&mut doc, 0, 3, stamp0, "the"), None);
    assert_eq!(doc.text(), "teh fox");

    // Direct UITextInput mutation also advances revision so prior stamps are rejected.
    let stamp2 = ContextStamp::of(&doc);
    let _ = doc.insert_text("X");
    assert_eq!(apply_coordinator_replacement(&mut doc, 0, 3, stamp2, "the"), None);
    assert_eq!(doc.text(), "X fox");

    // Advancing the stamp after each coordinator edit lets sequential hunks succeed.
    let stamp3 = ContextStamp::of(&doc);
    assert!(apply_coordinator_replacement(&mut doc, 0, 1, stamp3, "the").is_some());
    let stamp4 = ContextStamp::of(&doc);
    assert!(apply_coordinator_replacement(&mut doc, 4, 3, stamp4, "cat").is_some());
    assert_eq!(doc.text(), "the cat");
}

struct WtForm {
    body: TextEdit,
    policy: WritingTools,
    wrap_body_secure: bool,
    pw_before: TextEdit,
    pw_after: TextEdit,
    pw_model: TextEdit,
    nested_secure: TextEdit,
}

fn wt_view(s: &WtForm, _: &mut Cx<WtForm>) -> El {
    let style = TextStyle::new(16.0, 400.0);
    let mut body_wrap = col().key("body_wrap").size(260.0, 40.0);
    if s.wrap_body_secure {
        body_wrap = body_wrap.secure();
    }
    col()
        .size(320.0, 320.0)
        .child(el().key("bare").writing_tools(WritingTools::Complete))
        .child(
            body_wrap.child(
                text_input(&s.body, style)
                    .key("body")
                    .size(260.0, 40.0)
                    .autocorrect(false)
                    .writing_tools(s.policy)
                    .on_edit(|st: &mut WtForm| &mut st.body),
            ),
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
            wrap_body_secure: false,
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
            if traits.secure_text_entry
                && traits.writing_tools_behavior == UI_WRITING_TOOLS_BEHAVIOR_NONE
                && !traits.writing_tools_enabled()
    ));
    assert_eq!(mgr.active().unwrap().doc.kind(), DocKind::SecureField);
}

#[test]
fn runtime_writing_tools_rewrite_supports_undo_and_reloads_traits() {
    let mut rt = Runtime::new(
        WtForm {
            body: TextEdit::new("teh quick fox"),
            policy: WritingTools::Complete,
            wrap_body_secure: false,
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
    let stamp = ContextStamp::of(&mgr.active().unwrap().doc);
    assert_eq!(stamp.base_start, 0);

    let outcome = mgr
        .mutate(id, |d| apply_coordinator_replacement(d, 0, 3, stamp, "the").unwrap())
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
fn runtime_opt_out_during_composition_and_inherited_secure_ancestry() {
    let mut rt = Runtime::new(
        WtForm {
            body: TextEdit::new("teh quick fox"),
            policy: WritingTools::Complete,
            wrap_body_secure: false,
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
    let _ = mgr.sync(sample_runtime(rt.core_mut()));
    let id = mgr.active().unwrap().id;
    assert!(mgr.active().unwrap().traits.writing_tools_enabled());

    // An external runtime edit at base_start 0 notifies UIKit and invalidates the old stamp.
    let stale_stamp = ContextStamp::of(&mgr.active().unwrap().doc);
    rt.update(|s, _| {
        s.body.set_selection(0, 3);
        s.body.insert("NEW");
    });
    rt.frame(1.0 / 60.0);
    let ext_out = mgr.sync(sample_runtime(rt.core_mut()));
    assert!(ext_out.effects.contains(&SessionEffect::NotifyDocumentChanged { id }));
    let mut rejected = false;
    let _ = mgr.mutate(id, |d| {
        if let Some(edits) = apply_coordinator_replacement(d, 0, 3, stale_stamp, "the") {
            edits
        } else {
            rejected = true;
            Vec::new()
        }
    });
    assert!(rejected, "stale stamp must be rejected after external runtime edit");
    assert_eq!(mgr.active().unwrap().doc.text(), "NEW quick fox");

    // Start IME composition, then opt out of Writing Tools: must disable immediately without
    // emitting ReloadTraits (which would interrupt composition).
    let comp = mgr.mutate(id, |d| d.set_marked_text("に", (1, 0))).unwrap();
    for edit in comp.edits {
        rt.core_mut().queue_keyboard_edit(comp.target.clone(), edit);
    }
    rt.frame(1.0 / 60.0);
    let _ = mgr.sync(sample_runtime(rt.core_mut()));
    assert!(mgr.active().unwrap().doc.is_composing());

    rt.update(|s, _| s.policy = WritingTools::None);
    rt.frame(1.0 / 60.0);
    let opt_out = mgr.sync(sample_runtime(rt.core_mut()));
    assert_eq!(mgr.active().unwrap().id, id);
    assert!(mgr.active().unwrap().doc.is_composing());
    assert!(!mgr.active().unwrap().traits.writing_tools_enabled());
    assert_eq!(
        mgr.active().unwrap().traits.writing_tools_behavior,
        UI_WRITING_TOOLS_BEHAVIOR_NONE
    );
    assert!(
        opt_out
            .effects
            .contains(&SessionEffect::DisableWritingTools { id })
    );
    assert!(
        !opt_out
            .effects
            .iter()
            .any(|e| matches!(e, SessionEffect::ReloadTraits { .. }))
    );

    // Re-enabling during composition remains deferred until unmark_text finishes composition.
    rt.update(|s, _| s.policy = WritingTools::Complete);
    rt.frame(1.0 / 60.0);
    let _ = mgr.sync(sample_runtime(rt.core_mut()));
    assert!(!mgr.active().unwrap().traits.writing_tools_enabled());
    let done = mgr.mutate(id, |d| d.unmark_text()).unwrap();
    assert!(matches!(
        done.reload_traits,
        Some((sid, traits))
            if sid == id && traits.writing_tools_behavior == UI_WRITING_TOOLS_BEHAVIOR_COMPLETE
    ));
    for edit in done.edits {
        rt.core_mut().queue_keyboard_edit(done.target.clone(), edit);
    }
    rt.frame(1.0 / 60.0);
    let _ = mgr.sync(sample_runtime(rt.core_mut()));
    assert!(mgr.active().unwrap().traits.writing_tools_enabled());

    // Wrapping an ancestor in `El::secure()` during composition rotates the session to
    // `SecureField` with an empty shadow doc and disables Writing Tools immediately.
    let comp2 = mgr.mutate(id, |d| d.set_marked_text("か", (1, 0))).unwrap();
    for edit in comp2.edits {
        rt.core_mut().queue_keyboard_edit(comp2.target.clone(), edit);
    }
    rt.frame(1.0 / 60.0);
    let _ = mgr.sync(sample_runtime(rt.core_mut()));
    assert!(mgr.active().unwrap().doc.is_composing());

    rt.update(|s, _| s.wrap_body_secure = true);
    rt.frame(1.0 / 60.0);
    assert!(!rt.state.body.is_secure());
    assert!(rt.core().focused_ime_is_secure());
    assert!(matches!(
        rt.core().focused_editable_input(),
        Some((_, _, true))
    ));
    assert_eq!(rt.core().focused_editable_writing_tools(), Some(WritingTools::None));
    let sec_out = mgr.sync(sample_runtime(rt.core_mut()));
    let active = mgr.active().unwrap();
    assert_ne!(active.id, id);
    assert!(active.traits.secure_text_entry);
    assert!(!active.traits.writing_tools_enabled());
    assert_eq!(active.traits.writing_tools_behavior, UI_WRITING_TOOLS_BEHAVIOR_NONE);
    assert_eq!(active.doc.kind(), DocKind::SecureField);
    assert!(active.doc.text().is_empty());
    assert!(sec_out.effects.iter().any(|e| matches!(
        e,
        SessionEffect::RetireResponder { id: old, resign: false } if *old == id
    )));
    assert!(sec_out.effects.iter().any(|e| matches!(
        e,
        SessionEffect::OpenResponder { id: new_id, traits }
            if *new_id == active.id
                && traits.secure_text_entry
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
