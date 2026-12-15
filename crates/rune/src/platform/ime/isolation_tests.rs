//! Multi-window IME isolation tests for macOS `MacosImeSlot` ownership and Windows `GetFocus()`
//! cancel gating (#4365).

use crate::edit::ImeText;

use super::{MacosImeSlot, MacosImeSyncOp, windows_should_cancel_ime};

const VIEW_A: usize = 0x1000;
const VIEW_B: usize = 0x2000;

fn sample_text(text: &str, start: usize, selection: std::ops::Range<usize>) -> ImeText {
    ImeText {
        text: text.to_owned(),
        start,
        selection,
    }
}

#[test]
fn unfocused_window_repaint_preserves_focused_macos_ime_slot() {
    let mut slot = MacosImeSlot::default();

    let op = slot.sync(VIEW_A, true, Some(sample_text("こんにちは", 42, 0..15)));
    assert_eq!(
        op,
        MacosImeSyncOp::Set {
            text: "こんにちは".to_owned(),
            selection: 0..15,
            owner_changed: false,
        }
    );
    assert_eq!(slot, MacosImeSlot::Published { view: VIEW_A, start: 42 });

    // Background window B repaints on an animation/timer tick while unfocused.
    for _ in 0..3 {
        assert_eq!(slot.sync(VIEW_B, false, None), MacosImeSyncOp::Ignore);
    }

    assert_eq!(slot.select_start(VIEW_A), Some(42));
    assert_eq!(slot.select_start(VIEW_B), None);
    assert!(slot.can_take_clauses(VIEW_A, true));
    assert!(!slot.can_take_clauses(VIEW_B, false));
}

#[test]
fn stale_unfocused_sync_with_text_cannot_clobber_key_owner() {
    let mut slot = MacosImeSlot::default();
    let _set = slot.sync(VIEW_A, true, Some(sample_text("alpha", 12, 0..5)));

    // Stale queued Focused(true) for B after AppKit already gave key focus to A.
    assert_eq!(
        slot.sync(VIEW_B, false, Some(sample_text("beta", 99, 0..4))),
        MacosImeSyncOp::Ignore
    );
    assert_eq!(slot.select_start(VIEW_A), Some(12));
    assert_eq!(slot.select_start(VIEW_B), None);

    // When owner A itself is no longer key, syncing A releases its own stale slot.
    assert_eq!(
        slot.sync(VIEW_A, false, Some(sample_text("alpha", 12, 0..5))),
        MacosImeSyncOp::Clear { clear_clauses: true }
    );
    assert_eq!(slot, MacosImeSlot::Idle);
}

#[test]
fn key_window_handoff_and_out_of_order_blur_keep_new_owner_intact() {
    let mut slot = MacosImeSlot::default();
    let _set_a = slot.sync(VIEW_A, true, Some(sample_text("first", 10, 0..5)));

    // Window B becomes key and publishes its text before A's blur event drains.
    assert_eq!(
        slot.sync(VIEW_B, true, Some(sample_text("second", 80, 2..6))),
        MacosImeSyncOp::Set {
            text: "second".to_owned(),
            selection: 2..6,
            owner_changed: true,
        }
    );

    // Late cancel + unfocused repaint from window A must not disturb B.
    assert_eq!(slot.release(VIEW_A), MacosImeSyncOp::Ignore);
    assert_eq!(slot.sync(VIEW_A, false, None), MacosImeSyncOp::Ignore);

    assert_eq!(slot, MacosImeSlot::Published { view: VIEW_B, start: 80 });
    assert_eq!(slot.select_start(VIEW_B), Some(80));
    assert_eq!(slot.select_start(VIEW_A), None);
    assert!(slot.can_take_clauses(VIEW_B, true));
    assert!(!slot.can_take_clauses(VIEW_A, false));

    // Subsequent frame updates from the same owner B do not drain its own pending clauses/ranges.
    assert_eq!(
        slot.sync(VIEW_B, true, Some(sample_text("second!", 80, 7..7))),
        MacosImeSyncOp::Set {
            text: "second!".to_owned(),
            selection: 7..7,
            owner_changed: false,
        }
    );
}

#[test]
fn key_window_without_text_clears_previous_owner_and_deduplicates_idle_frames() {
    let mut slot = MacosImeSlot::default();
    let _set_a = slot.sync(VIEW_A, true, Some(sample_text("secret", 24, 0..6)));

    // Window A closed or skipped redraw on minimize; B becomes key on a non-text element.
    assert_eq!(
        slot.sync(VIEW_B, true, None),
        MacosImeSyncOp::Clear { clear_clauses: true }
    );
    assert_eq!(slot, MacosImeSlot::ActiveNoText { view: VIEW_B });
    assert_eq!(slot.select_start(VIEW_A), None);
    assert_eq!(slot.select_start(VIEW_B), None);
    assert!(slot.can_take_clauses(VIEW_B, true));
    assert!(!slot.can_take_clauses(VIEW_A, false));

    // Repeated idle frames on B emit no redundant clears.
    assert_eq!(slot.sync(VIEW_B, true, None), MacosImeSyncOp::Ignore);
}

#[test]
fn same_key_window_entering_composition_clears_text_but_preserves_clauses() {
    let mut slot = MacosImeSlot::default();
    let _set_a = slot.sync(VIEW_A, true, Some(sample_text("nihongo", 16, 0..7)));

    // While composing, RuntimeCore::ime_text() returns None; the same key view clears TEXT and
    // any replacement range tied to the old start offset, but keeps CLAUSES readable.
    assert_eq!(
        slot.sync(VIEW_A, true, None),
        MacosImeSyncOp::Clear { clear_clauses: false }
    );
    assert_eq!(slot, MacosImeSlot::ActiveNoText { view: VIEW_A });
    assert_eq!(slot.select_start(VIEW_A), None);
    assert!(slot.can_take_clauses(VIEW_A, true));

    // Unfocused window B painting mid-composition must leave A's active clause ownership alone.
    assert_eq!(slot.sync(VIEW_B, false, None), MacosImeSyncOp::Ignore);
    assert!(slot.can_take_clauses(VIEW_A, true));
    assert!(!slot.can_take_clauses(VIEW_B, false));

    // Next composition frame in A stays quiet and keeps clause ownership.
    assert_eq!(slot.sync(VIEW_A, true, None), MacosImeSyncOp::Ignore);
    assert!(slot.can_take_clauses(VIEW_A, true));
}

#[test]
fn release_clears_only_owning_view() {
    let mut slot = MacosImeSlot::default();
    assert_eq!(slot.release(VIEW_A), MacosImeSyncOp::Ignore);

    let _set_a = slot.sync(VIEW_A, true, Some(sample_text("hello", 4, 0..5)));
    assert_eq!(slot.release(VIEW_B), MacosImeSyncOp::Ignore);
    assert_eq!(slot, MacosImeSlot::Published { view: VIEW_A, start: 4 });

    assert_eq!(
        slot.release(VIEW_A),
        MacosImeSyncOp::Clear { clear_clauses: true }
    );
    assert_eq!(slot, MacosImeSlot::Idle);

    // Also releases ActiveNoText when the active composing view blurs/hides without redrawing.
    assert_eq!(slot.sync(VIEW_A, true, None), MacosImeSyncOp::Ignore);
    assert_eq!(slot.release(VIEW_B), MacosImeSyncOp::Ignore);
    assert_eq!(
        slot.release(VIEW_A),
        MacosImeSyncOp::Clear { clear_clauses: true }
    );
    assert_eq!(slot, MacosImeSlot::Idle);
}

#[test]
fn idle_slot_allows_clauses_only_for_key_window() {
    let slot = MacosImeSlot::default();
    assert!(slot.can_take_clauses(VIEW_A, true));
    assert!(!slot.can_take_clauses(VIEW_A, false));
}

#[test]
fn windows_cancel_guard_requires_matching_non_null_focus_hwnd() {
    assert!(!windows_should_cancel_ime(0, 0));
    assert!(!windows_should_cancel_ime(0x1010, 0));
    assert!(!windows_should_cancel_ime(0, 0x1010));
    assert!(!windows_should_cancel_ime(0x2020, 0x1010));
    assert!(windows_should_cancel_ime(0x1010, 0x1010));
}

#[test]
fn runtime_ime_queries_report_plain_focused_input_preedit_and_zoom_window_area() {
    use crate::{Cx, El, Env, Ime, Runtime, TextEdit, TextStyle, col, text_input};

    struct State {
        edit: TextEdit,
        zoom: f32,
    }

    fn view(s: &State, cx: &mut Cx<State>) -> El {
        cx.zoom(s.zoom);
        col().size(300.0, 120.0).child(
            text_input(&s.edit, TextStyle::new(14.0, 400.0))
                .key("plain")
                .size(200.0, 40.0)
                .on_edit(|s: &mut State| &mut s.edit),
        )
    }

    let mut rt = Runtime::new(
        State {
            edit: TextEdit::new("hello world"),
            zoom: 1.5,
        },
        view,
        (300.0, 120.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);

    // Unfocused: every public IME query returns None.
    assert_eq!(rt.ime_area(), None);
    assert_eq!(rt.window_ime_area(), None);
    assert_eq!(rt.ime_text(), None);
    assert_eq!(rt.focused_preedit(), None);

    // Focused plain input: view/window IME area, paragraph ImeText, and word_at work.
    rt.update(|s, _| {
        s.edit.focused = true;
        s.edit.set_selection(6, 11);
    });
    rt.frame(0.0);

    let view_area = rt.ime_area().expect("plain focused input publishes ime_area");
    assert_eq!(Some(view_area), rt.ime_area);
    assert!(view_area[2] > 0.0 && view_area[3] > 0.0);
    let win_area = rt
        .window_ime_area()
        .expect("plain focused input publishes window_ime_area");
    assert_eq!(win_area, rt.to_window(view_area));
    for k in 0..4 {
        assert!((win_area[k] - view_area[k] * 1.5).abs() < 1e-3);
    }
    let ime_text = rt.ime_text().expect("plain focused input publishes ime_text");
    assert_eq!(
        ime_text,
        ImeText {
            text: "hello world".to_owned(),
            start: 0,
            selection: 6..11,
        }
    );
    assert_eq!(ime_text.word_at(0), 0..5);
    assert_eq!(ime_text.word_at(6), 6..11);
    assert_eq!(rt.focused_preedit(), None);

    // Active IME preedit: area stays live, ime_text pauses (None), focused_preedit reports preedit.
    rt.ime(Ime::Preedit("かな".into(), Some((0, 6)), Vec::new()));
    rt.frame(0.0);

    let pre_area = rt.ime_area().expect("active preedit publishes ime_area");
    assert_eq!(rt.window_ime_area(), Some(rt.to_window(pre_area)));
    assert_eq!(rt.ime_text(), None);
    assert_eq!(rt.focused_preedit(), Some(("かな", Some((0, 6)))));

    // Commit replaces selection, clears focused_preedit, and resumes ime_text.
    rt.ime(Ime::Commit("仮名".into()));
    rt.frame(0.0);

    let committed_area = rt.ime_area().expect("post-commit input keeps ime_area");
    assert_eq!(rt.window_ime_area(), Some(rt.to_window(committed_area)));
    assert_eq!(rt.focused_preedit(), None);
    let committed = rt.ime_text().expect("ime_text resumes after commit");
    assert_eq!(committed.text, "hello 仮名");
    assert_eq!(committed.start, 0);
    assert_eq!(committed.selection, "hello 仮名".len().."hello 仮名".len());

    // Blur returns every IME query to None.
    rt.update(|s, _| s.edit.focused = false);
    rt.frame(0.0);

    assert_eq!(rt.ime_area(), None);
    assert_eq!(rt.window_ime_area(), None);
    assert_eq!(rt.ime_text(), None);
    assert_eq!(rt.focused_preedit(), None);
}

#[test]
fn runtime_ime_queries_return_none_for_secure_edit_and_secure_ancestor() {
    use crate::{Cx, El, Env, Ime, Runtime, TextEdit, TextStyle, col, text_input};

    fn secure_edit_view(s: &TextEdit, _: &mut Cx<TextEdit>) -> El {
        col().size(240.0, 80.0).child(
            text_input(s, TextStyle::new(14.0, 400.0))
                .single_line()
                .secure()
                .key("secret")
                .size(200.0, 40.0)
                .on_edit(|s: &mut TextEdit| s),
        )
    }

    let mut secret = TextEdit::new("hunter2").secure();
    secret.focused = true;
    let mut rt = Runtime::new(secret, secure_edit_view, (240.0, 80.0), Env::new(true, 1.0));
    rt.frame(0.0);
    assert!(rt.has_secure_focus());
    assert_eq!(rt.ime_area(), None);
    assert_eq!(rt.window_ime_area(), None);
    assert_eq!(rt.ime_text(), None);
    assert_eq!(rt.focused_preedit(), None);

    rt.ime(Ime::Preedit("かな".into(), Some((0, 6)), Vec::new()));
    rt.frame(0.0);
    assert_eq!(rt.ime_area(), None);
    assert_eq!(rt.window_ime_area(), None);
    assert_eq!(rt.ime_text(), None);
    assert_eq!(rt.focused_preedit(), None);

    // Non-secure TextEdit inside an El::secure ancestor must also suppress all IME queries.
    fn secure_ancestor_view(s: &TextEdit, _: &mut Cx<TextEdit>) -> El {
        col().size(240.0, 80.0).secure().child(
            text_input(s, TextStyle::new(14.0, 400.0))
                .single_line()
                .key("nested")
                .size(200.0, 40.0)
                .on_edit(|s: &mut TextEdit| s),
        )
    }

    let mut nested = TextEdit::new("vault-token");
    nested.focused = true;
    let mut rt = Runtime::new(
        nested,
        secure_ancestor_view,
        (240.0, 80.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    assert!(!rt.state.is_secure(), "backing TextEdit itself is non-secure");
    assert_eq!(rt.ime_area(), None);
    assert_eq!(rt.window_ime_area(), None);
    assert_eq!(rt.ime_text(), None);
    assert_eq!(rt.focused_preedit(), None);

    rt.ime(Ime::Preedit("かな".into(), Some((0, 6)), Vec::new()));
    rt.frame(0.0);
    assert_eq!(
        rt.state.preedit(),
        Some(("かな", Some((0, 6)))),
        "backing non-secure TextEdit holds preedit while ancestor El::secure suppresses exposure",
    );
    assert_eq!(rt.ime_area(), None);
    assert_eq!(rt.window_ime_area(), None);
    assert_eq!(rt.ime_text(), None);
    assert_eq!(rt.focused_preedit(), None);
}

#[test]
fn runtime_ime_queries_return_none_for_offscreen_secure_virtualized_input() {
    use crate::{
        Cx, El, Env, GrowthSpec, Ime, Runtime, ScrollSpec, TextEdit, TextStyle, col, el,
        text_input,
    };

    struct State {
        edit: TextEdit,
        wrap_row_secure: bool,
    }

    fn view(s: &State, _: &mut Cx<State>) -> El {
        let rows = col()
            .key("rows")
            .w_full()
            .growth(GrowthSpec::default())
            .virtual_rows(
                100,
                30.0,
                |_: &State, i| std::borrow::Cow::Owned(format!("r{i}")),
                |s: &State, i| {
                    if i == 0 {
                        let field = text_input(&s.edit, TextStyle::new(14.0, 400.0))
                            .key("field")
                            .w_full()
                            .h(30.0)
                            .on_edit(|s: &mut State| &mut s.edit);
                        if s.wrap_row_secure {
                            col().key("row-sec").w_full().h(30.0).secure().child(field)
                        } else {
                            field
                        }
                    } else {
                        el().w_full().h(30.0)
                    }
                },
            );
        let list = col()
            .key("viewport")
            .size(240.0, 100.0)
            .scroll(ScrollSpec { stick_bottom: false })
            .child(rows);
        if s.wrap_row_secure {
            col().key("outer").size(240.0, 120.0).child(list)
        } else {
            col().key("outer").size(240.0, 120.0).secure().child(list)
        }
    }

    for wrap_row_secure in [false, true] {
        let mut edit = TextEdit::new("offscreen-vault-secret");
        edit.focused = true;
        let mut rt = Runtime::new(
            State {
                edit,
                wrap_row_secure,
            },
            view,
            (240.0, 120.0),
            Env::new(true, 1.0),
        );
        rt.frame(0.0);
        assert!(rt.core().focused_index().is_some(), "row 0 starts mounted");
        assert!(!rt.state.edit.is_secure(), "backing TextEdit itself is non-secure");
        assert_eq!(rt.ime_area(), None);
        assert_eq!(rt.window_ime_area(), None);
        assert_eq!(rt.ime_text(), None);
        assert_eq!(rt.focused_preedit(), None);

        // Scroll far down so row 0 unmounts into commit.virtual_inputs while staying focused.
        rt.update(|_, tx| tx.scroll_to("viewport", 0.0, 2000.0));
        rt.frame(0.0);
        assert!(
            rt.core().focused_index().is_none(),
            "wrap_row_secure={wrap_row_secure}: row 0 input must scroll out of mounted nodes",
        );
        assert!(
            rt.has_focus() && rt.core().paste_target().is_some(),
            "wrap_row_secure={wrap_row_secure}: focused input must remain live in virtual_inputs",
        );
        assert!(rt.state.edit.ime_text().is_some());
        assert_eq!(rt.ime_area(), None);
        assert_eq!(rt.window_ime_area(), None);
        assert_eq!(rt.ime_text(), None);
        assert_eq!(rt.focused_preedit(), None);

        // Populate an active preedit on the non-secure backing TextEdit while row 0 stays
        // offscreen in virtual_inputs (mutating via rt.update avoids caret_follow remounting).
        rt.update(|s, _| {
            s.edit.ime(&Ime::Preedit("かな".into(), Some((0, 6)), Vec::new()));
        });
        rt.frame(0.0);
        assert!(rt.core().focused_index().is_none());
        assert!(rt.has_focus() && rt.core().paste_target().is_some());
        assert_eq!(
            rt.state.edit.preedit(),
            Some(("かな", Some((0, 6)))),
            "wrap_row_secure={wrap_row_secure}: backing non-secure TextEdit holds preedit",
        );
        assert_eq!(rt.ime_area(), None);
        assert_eq!(rt.window_ime_area(), None);
        assert_eq!(rt.ime_text(), None);
        assert_eq!(rt.focused_preedit(), None);
    }
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn windows_cancel_checks_get_focus_before_imm_get_context() {
    let ime_rs = std::fs::read_to_string(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/src/platform/ime.rs"
    ))
    .expect("read platform/ime.rs");
    let after_helper = ime_rs
        .split("pub(crate) const fn windows_should_cancel_ime")
        .nth(1)
        .expect("windows_should_cancel_ime helper");
    let win_cancel = after_helper
        .split("#[cfg(target_os = \"windows\")]")
        .nth(1)
        .and_then(|s| s.split("#[cfg(target_os = \"macos\")]").next())
        .expect("windows cancel body");
    let focus_pos = win_cancel.find("GetFocus()").expect("GetFocus call in windows cancel");
    let guard_pos = win_cancel
        .find("windows_should_cancel_ime")
        .expect("windows_should_cancel_ime guard in windows cancel");
    let imm_pos = win_cancel
        .find("ImmGetContext(hwnd)")
        .expect("ImmGetContext call in windows cancel");
    assert!(focus_pos < guard_pos && guard_pos < imm_pos);
}

#[test]
fn vendored_winit_macos_mouse_down_flushes_marked_text_and_patch_matches() {
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let view = std::fs::read_to_string(root.join("vendor/winit/src/platform_impl/macos/view.rs"))
        .expect("read vendor/winit macOS view.rs")
        .replace("\r\n", "\n");
    for handler in ["fn mouse_down(", "fn right_mouse_down(", "fn other_mouse_down("] {
        let body = view
            .split(handler)
            .nth(1)
            .and_then(|s| s.split("#[unsafe(method(").next())
            .unwrap_or_else(|| panic!("missing {handler}"));
        let finish_pos = body
            .find("self.finish_marked_text_on_mouse_down(event);")
            .unwrap_or_else(|| panic!("{handler} must call finish_marked_text_on_mouse_down"));
        let click_pos = body
            .find("self.mouse_click(event, ElementState::Pressed);")
            .unwrap_or_else(|| panic!("{handler} must call mouse_click"));
        assert!(
            finish_pos < click_pos,
            "{handler} must finish marked text before queuing MouseInput",
        );
    }
    let helper = view
        .split("fn finish_marked_text_on_mouse_down(")
        .nth(1)
        .and_then(|s| s.split("fn mouse_click(").next())
        .expect("finish_marked_text_on_mouse_down body");
    for needle in [
        "ime.begin_mouse_down(has_marked)",
        "self.existing_input_context()",
        "input_context.handleEvent(event)",
        "input_context.discardMarkedText()",
        "ime.finish_mouse_down(still_marked, &fallback)",
        "MouseDownAction::CommitUnmarked",
        "MouseDownAction::ClearAndCommit",
    ] {
        assert!(
            helper.contains(needle),
            "finish_marked_text_on_mouse_down must contain `{needle}`",
        );
    }
    assert!(
        !helper.contains("self.inputContext()"),
        "finish_marked_text_on_mouse_down must use existing_input_context() to keep NSTextInputContext lazy",
    );

    let patch = std::fs::read_to_string(root.join("vendor/winit.patch"))
        .expect("read vendor/winit.patch")
        .replace("\r\n", "\n");
    for needle in [
        "+            self.finish_marked_text_on_mouse_down(event);",
        "+    fn finish_marked_text_on_mouse_down(&self, event: &NSEvent) {",
        "+pub(crate) enum MouseDownAction {",
        "+    pub(crate) fn begin_mouse_down(&mut self, has_marked_text: bool) -> bool {",
        "+    pub(crate) fn finish_mouse_down(",
    ] {
        assert!(
            patch.contains(needle),
            "vendor/winit.patch must record `{needle}` so scripts/vendor-winit.sh preserves #4366",
        );
    }
}

#[cfg(target_os = "macos")]
#[allow(unsafe_code)]
mod macos_live {
    use std::sync::atomic::{AtomicUsize, Ordering};

    use objc2::rc::Retained;
    use objc2::runtime::{AnyObject, Bool, NSObject};
    use objc2::{ClassType, msg_send};

    use super::super::MacosImeSlot;
    use super::super::macos::{
        current_slot, discard_marked_text, release_view, reset_slot, sync_for_view,
        take_clauses_for_view, take_select_for_view, view_is_key,
    };
    use super::sample_text;

    static UNMARKED_CONTEXT_CALLS: AtomicUsize = AtomicUsize::new(0);
    static MARKED_DISCARD_CALLS: AtomicUsize = AtomicUsize::new(0);

    objc2::define_class!(
        /// Stub view with `hasMarkedText == NO` asserting `inputContext` is never awakened lazily.
        #[unsafe(super(NSObject))]
        #[name = "RuneTestImeUnmarkedView"]
        struct UnmarkedView;

        impl UnmarkedView {
            #[unsafe(method(hasMarkedText))]
            fn has_marked_text(&self) -> Bool { Bool::NO }

            #[unsafe(method(inputContext))]
            fn input_context(&self) -> *const AnyObject {
                UNMARKED_CONTEXT_CALLS.fetch_add(1, Ordering::Relaxed);
                std::ptr::null()
            }
        }
    );

    objc2::define_class!(
        /// Stub view with `hasMarkedText == YES` acting as its own `NSTextInputContext` stub.
        #[unsafe(super(NSObject))]
        #[name = "RuneTestImeMarkedView"]
        struct MarkedView;

        impl MarkedView {
            #[unsafe(method(hasMarkedText))]
            fn has_marked_text(&self) -> Bool { Bool::YES }

            #[unsafe(method(inputContext))]
            fn input_context(&self) -> *const Self { self }

            #[unsafe(method(discardMarkedText))]
            fn discard_marked_text_msg(&self) {
                MARKED_DISCARD_CALLS.fetch_add(1, Ordering::Relaxed);
            }
        }
    );

    objc2::define_class!(
        /// Stub view with `hasMarkedText == YES` whose `inputContext` returns `nil`.
        #[unsafe(super(NSObject))]
        #[name = "RuneTestImeMarkedNilContextView"]
        struct MarkedNilContextView;

        impl MarkedNilContextView {
            #[unsafe(method(hasMarkedText))]
            fn has_marked_text(&self) -> Bool { Bool::YES }

            #[unsafe(method(inputContext))]
            fn input_context(&self) -> *const AnyObject { std::ptr::null() }
        }
    );

    objc2::define_class!(
        /// Stub view whose hosting window reports `isKeyWindow == YES`.
        #[unsafe(super(NSObject))]
        #[name = "RuneTestImeKeyView"]
        struct KeyView;

        impl KeyView {
            #[unsafe(method(window))]
            fn window(&self) -> *const Self { self }

            #[unsafe(method(isKeyWindow))]
            fn is_key_window(&self) -> Bool { Bool::YES }
        }
    );

    objc2::define_class!(
        /// Stub view whose hosting window reports `isKeyWindow == NO`.
        #[unsafe(super(NSObject))]
        #[name = "RuneTestImeUnfocusedView"]
        struct UnfocusedView;

        impl UnfocusedView {
            #[unsafe(method(window))]
            fn window(&self) -> *const Self { self }

            #[unsafe(method(isKeyWindow))]
            fn is_key_window(&self) -> Bool { Bool::NO }
        }
    );

    objc2::define_class!(
        /// Stub view detached from any hosting window (`window` returns `nil`).
        #[unsafe(super(NSObject))]
        #[name = "RuneTestImeDetachedView"]
        struct DetachedView;

        impl DetachedView {
            #[unsafe(method(window))]
            fn window(&self) -> *const Self { std::ptr::null() }
        }
    );

    #[test]
    fn view_is_key_reads_hosting_window_key_state_and_handles_null_or_detached() {
        assert!(!view_is_key(std::ptr::null_mut()));
        // SAFETY: stub Objective-C instances stay alive for the full scope on this thread.
        let (key_view, unfocused_view, detached_view): (
            Retained<KeyView>,
            Retained<UnfocusedView>,
            Retained<DetachedView>,
        ) = unsafe {
            (
                msg_send![KeyView::class(), new],
                msg_send![UnfocusedView::class(), new],
                msg_send![DetachedView::class(), new],
            )
        };
        assert!(view_is_key(Retained::as_ptr(&key_view) as *mut AnyObject));
        assert!(!view_is_key(Retained::as_ptr(&unfocused_view) as *mut AnyObject));
        assert!(!view_is_key(Retained::as_ptr(&detached_view) as *mut AnyObject));
    }

    #[test]
    fn macos_slot_thread_local_isolates_key_view_from_unfocused_repaints_and_blur() {
        reset_slot();
        // SAFETY: stub Objective-C instances stay alive for the full scope on this thread.
        let (key_view, unfocused_view): (Retained<KeyView>, Retained<UnfocusedView>) = unsafe {
            (
                msg_send![KeyView::class(), new],
                msg_send![UnfocusedView::class(), new],
            )
        };
        let key_ptr = Retained::as_ptr(&key_view) as *mut AnyObject;
        let bg_ptr = Retained::as_ptr(&unfocused_view) as *mut AnyObject;
        let key_id = key_ptr as usize;
        let bg_id = bg_ptr as usize;

        sync_for_view(key_id, view_is_key(key_ptr), Some(sample_text("東京", 30, 0..6)));
        assert_eq!(current_slot(), MacosImeSlot::Published { view: key_id, start: 30 });

        // Unfocused repaint and late release from the background view leave the key slot intact.
        sync_for_view(bg_id, view_is_key(bg_ptr), None);
        release_view(bg_id);
        assert_eq!(current_slot(), MacosImeSlot::Published { view: key_id, start: 30 });
        assert_eq!(take_select_for_view(bg_id), None);
        assert!(take_clauses_for_view(bg_id, view_is_key(bg_ptr), "東京").is_empty());

        // Releasing the owning key view returns the slot to Idle.
        release_view(key_id);
        assert_eq!(current_slot(), MacosImeSlot::Idle);
        reset_slot();
    }

    #[test]
    fn discard_marked_text_guards_lazy_input_context_and_discards_when_marked() {
        assert!(!discard_marked_text(std::ptr::null_mut()));
        // SAFETY: stub Objective-C instances stay alive for the full scope on this thread.
        let (unmarked, marked, nil_ctx): (
            Retained<UnmarkedView>,
            Retained<MarkedView>,
            Retained<MarkedNilContextView>,
        ) = unsafe {
            (
                msg_send![UnmarkedView::class(), new],
                msg_send![MarkedView::class(), new],
                msg_send![MarkedNilContextView::class(), new],
            )
        };
        let before_ctx = UNMARKED_CONTEXT_CALLS.load(Ordering::Relaxed);
        assert!(!discard_marked_text(Retained::as_ptr(&unmarked) as *mut AnyObject));
        assert_eq!(
            UNMARKED_CONTEXT_CALLS.load(Ordering::Relaxed),
            before_ctx,
            "discard_marked_text must not wake lazy inputContext when hasMarkedText is NO",
        );

        let before_discard = MARKED_DISCARD_CALLS.load(Ordering::Relaxed);
        assert!(discard_marked_text(Retained::as_ptr(&marked) as *mut AnyObject));
        assert_eq!(MARKED_DISCARD_CALLS.load(Ordering::Relaxed), before_discard + 1);

        assert!(!discard_marked_text(Retained::as_ptr(&nil_ctx) as *mut AnyObject));
    }
}
