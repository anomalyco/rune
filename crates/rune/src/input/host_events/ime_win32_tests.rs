//! Win32 warm-`HIMC` (`ImeAllowed::Parked`) state-machine and keyboard-layout classification tests.

use winit::keyboard::{Key as WKey, NamedKey};

use super::{
    ImeOp, ImeStep, ImeStepInput, ImeSync, ime_area_window, ime_core, ime_ops, ime_sync_step_with,
    windows_hkl_is_cjk,
};
use crate::{Cx, El, Env, Ime, ImePurpose, Runtime, TextEdit, TextStyle, col, el, text_input};

#[test]
fn ime_sync_keep_warm_parks_across_non_secure_hops_and_avoids_set_allowed_on_first_keystroke() {
    #[derive(Default)]
    struct S {
        composer: TextEdit,
    }
    fn view(s: &S, _: &mut Cx<S>) -> El {
        col()
            .size(240.0, 140.0)
            .child(el().key("btn").size(160.0, 32.0).focusable(true))
            .child(
                text_input(&s.composer, TextStyle::new(14.0, 400.0))
                    .key("composer")
                    .size(200.0, 32.0)
                    .on_edit(|s: &mut S| &mut s.composer),
            )
    }

    let mut rt = Runtime::new(S::default(), view, (240.0, 140.0), Env::default());
    rt.frame(0.0);

    // 1. Pre-warmed after frame 1 while no text field is focused (`Disabled -> Parked`).
    let mut ime = ImeSync::default();
    assert!(!ime.is_enabled());
    assert!(!ime.is_os_associated());
    assert!(!ime.is_parked());
    ime.park_from_disabled();
    assert!(!ime.is_enabled());
    assert!(ime.is_os_associated());
    assert!(ime.is_parked());

    // Steady non-text frames stay Parked with zero OS IME ops.
    let was = ime.is_os_associated();
    let idle = ime_sync_step_with(rt.core_mut(), &mut ime, true, true);
    assert_eq!(
        idle,
        ImeStep {
            cancel: false,
            set_allowed: None,
            set_purpose: None,
            cursor_area: None
        }
    );
    assert!(ime_ops(was, idle).is_empty());
    assert!(ime.is_parked());

    // 2. First keystroke focuses the composer (`Parked -> Enabled`):
    //    emits ONLY `SetCursorArea`, with ZERO `SetAllowed` (`ImmAssociateContextEx`) calls.
    let (cx, cy) = rt.find("composer").unwrap();
    rt.pointer_down(cx, cy);
    rt.pointer_up(cx, cy);
    rt.frame(0.0);
    let was = ime.is_os_associated();
    let focus_step = ime_sync_step_with(rt.core_mut(), &mut ime, true, true);
    let area = focus_step.cursor_area.expect("composer cursor area");
    let ops: Vec<_> = ime_ops(was, focus_step).into_iter().collect();
    assert_eq!(ops, vec![ImeOp::SetCursorArea(area)]);
    assert!(ime.is_enabled());
    assert!(ime.is_os_associated());
    assert!(!ime.is_parked());

    // 3. Clicking a non-text button/scrolling leaves the composer (`Enabled -> Parked`):
    //    never emits `SetAllowed(false)` (Android's `FocusEffect::Moved` still sets `ime_reset`
    //    which emits `Cancel` only; desktop platforms emit zero ops).
    let (bx, by) = rt.find("btn").unwrap();
    rt.pointer_down(bx, by);
    rt.pointer_up(bx, by);
    rt.frame(0.0);
    let was = ime.is_os_associated();
    let blur_field = ime_sync_step_with(rt.core_mut(), &mut ime, true, true);
    let focus_always_resets = cfg!(target_os = "android");
    assert_eq!(
        blur_field,
        ImeStep {
            cancel: focus_always_resets,
            set_allowed: None,
            set_purpose: None,
            cursor_area: None,
        }
    );
    let expected_blur: Vec<_> = if focus_always_resets {
        vec![ImeOp::Cancel]
    } else {
        Vec::new()
    };
    assert_eq!(
        ime_ops(was, blur_field).into_iter().collect::<Vec<_>>(),
        expected_blur,
    );
    assert!(!ime.is_enabled());
    assert!(ime.is_os_associated());
    assert!(ime.is_parked());

    // 4. Returning focus to the composer (`Parked -> Enabled`):
    //    again emits ONLY `SetCursorArea` and ZERO `SetAllowed` calls.
    rt.pointer_down(cx, cy);
    rt.pointer_up(cx, cy);
    rt.frame(0.0);
    let was = ime.is_os_associated();
    let refocus_field = ime_sync_step_with(rt.core_mut(), &mut ime, true, true);
    assert_eq!(
        ime_ops(was, refocus_field).into_iter().collect::<Vec<_>>(),
        vec![ImeOp::SetCursorArea(area)],
    );
    assert!(ime.is_enabled());

    // 5. Leaving a composing field for a non-text button (`Enabled -> Parked` with preedit):
    //    cancels the OS composition without detaching `HIMC`.
    ime_core(
        rt.core_mut(),
        None,
        Ime::Preedit("に".into(), Some((0, 3)), Vec::new()),
    );
    rt.frame(0.0);
    let _ = ime_sync_step_with(rt.core_mut(), &mut ime, true, true);
    rt.pointer_down(bx, by);
    rt.pointer_up(bx, by);
    rt.frame(0.0);
    let was = ime.is_os_associated();
    let compose_blur = ime_sync_step_with(rt.core_mut(), &mut ime, true, true);
    assert_eq!(
        ime_ops(was, compose_blur).into_iter().collect::<Vec<_>>(),
        vec![ImeOp::Cancel],
    );
    assert!(ime.is_parked());

    assert_eq!(rt.state.composer.text, "に");

    // 6. Pending dead key while Parked clears cleanly on returning to composer without toggling
    //    `SetAllowed(false) -> SetAllowed(true)`.
    let _ = ime.step_dead_key_parts(&WKey::Dead(Some('\'')), None, true, false);
    rt.pointer_down(cx, cy);
    rt.pointer_up(cx, cy);
    rt.frame(0.0);
    // Independently read the runtime's post-commit caret area before stepping `ImeSync`:
    // blurring in step 5 committed `"に"`, advancing caret X while keeping Y, width, and height.
    let expected_area = ime_area_window(rt.core()).expect("runtime composer IME area");
    assert!(expected_area[0] >= area[0], "committed preedit must not shift caret left");
    assert_eq!(expected_area[1], area[1], "caret Y must remain on the same line");
    assert_eq!(expected_area[2], area[2], "caret width must remain unchanged");
    assert_eq!(expected_area[3], area[3], "caret height must remain unchanged");
    let was = ime.is_os_associated();
    let dk_step = ime_sync_step_with(rt.core_mut(), &mut ime, true, true);
    assert_eq!(dk_step.set_allowed, None);
    assert_eq!(dk_step.cursor_area, Some(expected_area));
    assert_eq!(
        ime_ops(was, dk_step).into_iter().collect::<Vec<_>>(),
        vec![ImeOp::Cancel, ImeOp::SetCursorArea(expected_area)],
    );
    assert!(!ime.step_dead_key_parts(&WKey::Named(NamedKey::Escape), None, true, false));
}

#[test]
fn ime_sync_keep_warm_immediately_detaches_on_secure_focus_blur_or_ime_layout() {
    let area = [10.0, 20.0, 2.0, 18.0];
    let step_in = |area, purpose, secure_focus, focused, keep_warm| ImeStepInput {
        reset: false,
        area,
        purpose,
        secure_focus,
        focused,
        scale: 1.0,
        keep_warm,
    };
    let mut ime = ImeSync::default();

    // Cold Disabled with no text focus never spontaneously attaches even when `keep_warm` is true.
    let was = ime.is_os_associated();
    let cold = ime.step_input(step_in(None, ImePurpose::Normal, false, true, true));
    assert!(ime_ops(was, cold).is_empty());
    assert!(!ime.is_os_associated());

    // Focus normal field (`Disabled -> Enabled`), then hop to non-text (`Enabled -> Parked`).
    let was = ime.is_os_associated();
    let step = ime.step_input(step_in(Some(area), ImePurpose::Normal, false, true, true));
    assert_eq!(
        ime_ops(was, step).into_iter().collect::<Vec<_>>(),
        vec![ImeOp::SetAllowed(true), ImeOp::SetCursorArea(area)],
    );
    let was = ime.is_os_associated();
    let park = ime.step_input(step_in(None, ImePurpose::Normal, false, true, true));
    assert!(ime_ops(was, park).is_empty());
    assert!(ime.is_parked());

    // Entering a password / secure field (`Parked -> Disabled`) MUST immediately detach IME.
    let was = ime.is_os_associated();
    let secure = ime.step_input(step_in(Some(area), ImePurpose::Password, true, true, true));
    assert_eq!(
        ime_ops(was, secure).into_iter().collect::<Vec<_>>(),
        vec![ImeOp::SetAllowed(false)],
    );
    assert!(!ime.is_enabled());
    assert!(!ime.is_os_associated());

    // Leaving the password field to a non-text element stays Disabled.
    let was = ime.is_os_associated();
    let after_secure = ime.step_input(step_in(None, ImePurpose::Normal, false, true, true));
    assert!(ime_ops(was, after_secure).is_empty());
    assert!(!ime.is_os_associated());

    // Returning from secure/Disabled to a normal text field re-attaches (`SetAllowed(true)`).
    let was = ime.is_os_associated();
    let back = ime.step_input(step_in(Some(area), ImePurpose::Normal, false, true, true));
    assert_eq!(
        ime_ops(was, back).into_iter().collect::<Vec<_>>(),
        vec![ImeOp::SetAllowed(true), ImeOp::SetCursorArea(area)],
    );

    // Direct `Enabled -> secure_focus` also immediately detaches IME.
    let was = ime.is_os_associated();
    let direct_secure = ime.step_input(step_in(Some(area), ImePurpose::Password, true, true, true));
    assert_eq!(
        ime_ops(was, direct_secure).into_iter().collect::<Vec<_>>(),
        vec![ImeOp::SetAllowed(false)],
    );
    assert!(!ime.is_os_associated());

    // Window blur while Parked (`focused = false`) immediately detaches IME.
    ime.park_from_disabled();
    assert!(ime.is_parked());
    let was = ime.is_os_associated();
    let blur = ime.step_input(step_in(None, ImePurpose::Normal, false, false, true));
    assert_eq!(
        ime_ops(was, blur).into_iter().collect::<Vec<_>>(),
        vec![ImeOp::SetAllowed(false)],
    );
    assert!(!ime.is_os_associated());

    // Switching to an IME/CJK keyboard layout while Parked (`keep_warm = false`) immediately
    // detaches IME so non-text shortcuts are never swallowed as `VK_PROCESSKEY`.
    ime.park_from_disabled();
    assert!(ime.is_parked());
    let was = ime.is_os_associated();
    let to_cjk = ime.step_input(step_in(None, ImePurpose::Normal, false, true, false));
    assert_eq!(
        ime_ops(was, to_cjk).into_iter().collect::<Vec<_>>(),
        vec![ImeOp::SetAllowed(false)],
    );
    assert!(!ime.is_os_associated());
}

#[test]
fn windows_hkl_is_cjk_classifies_cjk_and_latin_layouts_accurately() {
    // Non-CJK layouts (US English, German, French, Arabic, Hebrew, Russian).
    for hkl in [
        0x0409_0409,
        0x0407_0407,
        0x040C_040C,
        0x0401_0401,
        0x040D_040D,
        0x0419_0419,
    ] {
        assert!(
            !windows_hkl_is_cjk(hkl),
            "layout {hkl:#x} should not be classified as CJK"
        );
    }
    // CJK layouts (Simplified Chinese, Traditional Chinese, Japanese, Korean, and TSF/IMM variants).
    for hkl in [
        0x0804_0804,
        0x0404_0404,
        0x0411_0411,
        0x0412_0412,
        0xE001_0411,
        0xE020_0804,
    ] {
        assert!(
            windows_hkl_is_cjk(hkl),
            "layout {hkl:#x} should be classified as CJK"
        );
    }
}

#[test]
fn ime_sync_note_os_detached_reattaches_himc_when_text_field_focuses_before_wake() {
    let area = [14.0, 28.0, 2.0, 18.0];
    let mut ime = ImeSync::default();
    ime.park_from_disabled();
    assert!(ime.is_parked());
    assert!(ime.is_os_associated());

    // `WM_INPUTLANGCHANGE` switched to a CJK/IME layout while unfocused and natively detached
    // `HIMC` (`IACE_CHILDREN`). Recording `note_os_detached()` transitions `Parked -> Disabled`.
    ime.note_os_detached();
    assert!(!ime.is_parked());
    assert!(!ime.is_os_associated());

    // If the user clicks into a text field before the wake paint runs, `step_input` must emit
    // `SetAllowed(true)` + `SetCursorArea` to re-attach native CJK IME instead of staying detached.
    let was = ime.is_os_associated();
    let step = ime.step_input(ImeStepInput {
        reset: false,
        area: Some(area),
        purpose: ImePurpose::Normal,
        secure_focus: false,
        focused: true,
        scale: 1.0,
        keep_warm: false,
    });
    assert_eq!(
        ime_ops(was, step).into_iter().collect::<Vec<_>>(),
        vec![ImeOp::SetAllowed(true), ImeOp::SetCursorArea(area)],
    );
    assert!(ime.is_enabled());
    assert!(ime.is_os_associated());
}

#[test]
fn ime_sync_cjk_composition_at_150_percent_scale_updates_cursor_area_without_set_allowed_churn() {
    #[derive(Default)]
    struct S {
        composer: TextEdit,
    }
    fn view(s: &S, _: &mut Cx<S>) -> El {
        col().size(320.0, 120.0).child(
            text_input(&s.composer, TextStyle::new(14.0, 400.0))
                .key("composer")
                .size(280.0, 32.0)
                .on_edit(|s: &mut S| &mut s.composer),
        )
    }

    // 150% Windows DPI scaling (144 DPI) with CJK layout (keep_warm == false).
    let mut rt = Runtime::new(S::default(), view, (320.0, 120.0), Env::new(true, 1.5));
    rt.frame(0.0);

    let mut ime = ImeSync::default();
    let (cx, cy) = rt.find("composer").unwrap();
    rt.pointer_down(cx, cy);
    rt.pointer_up(cx, cy);
    rt.frame(0.0);

    // Focusing a text field under a CJK IME attaches HIMC once and publishes the initial area.
    let was = ime.is_os_associated();
    let focus_step = ime_sync_step_with(rt.core_mut(), &mut ime, true, false);
    let area0 = focus_step.cursor_area.expect("initial 150% cursor area");
    assert_eq!(
        ime_ops(was, focus_step).into_iter().collect::<Vec<_>>(),
        vec![ImeOp::SetAllowed(true), ImeOp::SetCursorArea(area0)],
    );

    // Typing Pinyin preedit letters ("n" -> "ni" -> "nihao") updates cursor_area smoothly with
    // ZERO SetAllowed or Cancel churn that would close or hide the candidate window.
    let mut prev_x = area0[0];
    for preedit in ["n", "ni", "nihao"] {
        let len = preedit.len();
        ime_core(
            rt.core_mut(),
            None,
            Ime::Preedit(preedit.into(), Some((len, len)), Vec::new()),
        );
        rt.frame(0.0);
        let was = ime.is_os_associated();
        let step = ime_sync_step_with(rt.core_mut(), &mut ime, true, false);
        assert!(!step.cancel, "active preedit {preedit:?} must not cancel");
        assert_eq!(
            step.set_allowed, None,
            "active preedit {preedit:?} must not toggle SetAllowed",
        );
        let ops: Vec<_> = ime_ops(was, step).into_iter().collect();
        if let Some(area) = step.cursor_area {
            assert_eq!(ops, vec![ImeOp::SetCursorArea(area)]);
            assert!(
                area.iter().all(|v| v.is_finite()),
                "cursor area must remain finite at 150% DPI",
            );
            assert!(
                area[0] >= prev_x,
                "cursor area x should advance with growing preedit",
            );
            prev_x = area[0];
        } else {
            assert!(ops.is_empty());
        }
    }

    // Committing the chosen candidate ("你好") also never toggles SetAllowed.
    ime_core(rt.core_mut(), None, Ime::Commit("你好".into()));
    rt.frame(0.0);
    let was = ime.is_os_associated();
    let commit_step = ime_sync_step_with(rt.core_mut(), &mut ime, true, false);
    assert!(!commit_step.cancel);
    assert_eq!(commit_step.set_allowed, None);
    assert!(ime.is_enabled());
    assert!(
        ime_ops(was, commit_step)
            .into_iter()
            .all(|op| matches!(op, ImeOp::SetCursorArea(_))),
    );
}
