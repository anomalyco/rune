use super::{ImeOp, ImeStep, ImeSync, ime_core, ime_ops, ime_sync_step};
use crate::platform::layer_shell_machine::text_input::{self, CursorRect, Effect, Event};
use crate::{Cx, El, Env, Ime, Runtime, TextEdit, TextStyle, col, el, text_input};

#[test]
fn idle_field_switch_and_session_remount_do_not_toggle_ime_allowed_on_desktop() {
    #[derive(Default)]
    struct S {
        session: u8,
        draft: TextEdit,
        reply: TextEdit,
        search: TextEdit,
    }
    fn view(s: &S, _: &mut Cx<S>) -> El {
        let st = TextStyle::new(14.0, 400.0);
        let page = match s.session {
            0 => col().key("draft-page").child(
                text_input(&s.draft, st)
                    .key("prompt")
                    .size(200.0, 32.0)
                    .on_edit(|s: &mut S| &mut s.draft),
            ),
            _ => col().key("session-page").child(
                text_input(&s.reply, st)
                    .key("prompt")
                    .size(200.0, 32.0)
                    .on_edit(|s: &mut S| &mut s.reply),
            ),
        };
        col()
            .size(240.0, 200.0)
            .child(page)
            .child(
                text_input(&s.search, st)
                    .key("search")
                    .size(200.0, 32.0)
                    .on_edit(|s: &mut S| &mut s.search),
            )
    }

    let mut draft = TextEdit::new("");
    draft.focused = true;
    let mut rt = Runtime::new(S { draft, ..Default::default() }, view, (240.0, 200.0), Env::default());
    rt.frame(0.0);

    let mut ime = ImeSync::default();
    let initial = ime_sync_step(rt.core_mut(), &mut ime, true);
    assert_eq!(initial.set_allowed, Some(true));
    assert!(ime.is_enabled());

    // Switching from draft-page/prompt to session-page/prompt while idle keeps IME continuously
    // enabled on desktop (including Linux Wayland & X11) so fcitx5 never resets to default.
    rt.update(|s, _| {
        s.session = 1;
        s.draft.focused = false;
        s.reply.focused = true;
    });
    rt.frame(0.0);
    let was = ime.is_enabled();
    let step = ime_sync_step(rt.core_mut(), &mut ime, true);
    let ops: Vec<_> = ime_ops(was, step).into_iter().collect();
    if cfg!(target_os = "android") {
        assert!(ops.contains(&ImeOp::SetAllowed(false)) && ops.contains(&ImeOp::SetAllowed(true)));
    } else {
        assert!(!step.cancel, "idle session remount must not emit Cancel");
        assert_eq!(step.set_allowed, None, "idle session remount must not toggle SetAllowed");
        assert!(!ops.iter().any(|op| matches!(op, ImeOp::SetAllowed(_))));
    }

    // Intra-window focus move between two idle text fields updates cursor area without toggling.
    let (sx, sy) = rt.find("search").unwrap();
    rt.pointer_down(sx, sy);
    rt.pointer_up(sx, sy);
    rt.frame(0.0);
    let was = ime.is_enabled();
    let step = ime_sync_step(rt.core_mut(), &mut ime, true);
    let ops: Vec<_> = ime_ops(was, step).into_iter().collect();
    let search_area = step.cursor_area.expect("search field cursor area");
    if cfg!(target_os = "android") {
        assert_eq!(
            ops,
            vec![
                ImeOp::Cancel,
                ImeOp::SetAllowed(false),
                ImeOp::SetAllowed(true),
                ImeOp::SetCursorArea(search_area),
            ],
        );
    } else {
        assert_eq!(ops, vec![ImeOp::SetCursorArea(search_area)]);
    }

    // Leaving an active composition still commits the departing preedit and emits the full
    // Cancel + SetAllowed(false -> true) reset everywhere so stale preedit never leaks.
    ime_core(rt.core_mut(), None, Ime::Preedit("に".into(), Some((0, 3)), Vec::new()));
    rt.frame(0.0);
    let _ = ime_sync_step(rt.core_mut(), &mut ime, true);

    let (px, py) = rt.find("prompt").unwrap();
    rt.pointer_down(px, py);
    rt.pointer_up(px, py);
    rt.frame(0.0);
    assert_eq!(rt.state.search.text, "に");
    let was = ime.is_enabled();
    let step = ime_sync_step(rt.core_mut(), &mut ime, true);
    let prompt_area = step.cursor_area.expect("prompt cursor area");
    assert_eq!(
        ime_ops(was, step).into_iter().collect::<Vec<_>>(),
        vec![
            ImeOp::Cancel,
            ImeOp::SetAllowed(false),
            ImeOp::SetAllowed(true),
            ImeOp::SetCursorArea(prompt_area),
        ],
    );
}

#[test]
fn dead_key_focus_move_cancels_compose_without_toggling_ime_allowed() {
    use winit::keyboard::{Key as WKey, NamedKey};

    #[derive(Default)]
    struct S {
        first: TextEdit,
        second: TextEdit,
    }
    fn view(s: &S, _: &mut Cx<S>) -> El {
        let st = TextStyle::new(14.0, 400.0);
        col()
            .size(240.0, 120.0)
            .child(
                text_input(&s.first, st)
                    .key("first")
                    .size(200.0, 32.0)
                    .on_edit(|s: &mut S| &mut s.first),
            )
            .child(
                text_input(&s.second, st)
                    .key("second")
                    .size(200.0, 32.0)
                    .on_edit(|s: &mut S| &mut s.second),
            )
    }

    let mut first = TextEdit::new("");
    first.focused = true;
    let mut rt = Runtime::new(S { first, ..Default::default() }, view, (240.0, 120.0), Env::default());
    rt.frame(0.0);
    let mut ime = ImeSync::default();
    let _ = ime_sync_step(rt.core_mut(), &mut ime, true);

    assert!(!ime.step_dead_key_parts(&WKey::Dead(Some('\'')), None, true, false));
    let (sx, sy) = rt.find("second").unwrap();
    rt.pointer_down(sx, sy);
    rt.pointer_up(sx, sy);
    rt.frame(0.0);

    let was = ime.is_enabled();
    let step = ime_sync_step(rt.core_mut(), &mut ime, true);
    let ops: Vec<_> = ime_ops(was, step).into_iter().collect();
    let area = step.cursor_area.expect("second field cursor area");
    assert!(step.cancel, "pending dead key across focus move must cancel XKB compose");
    if !cfg!(target_os = "android") {
        assert_eq!(step.set_allowed, None, "dead-key-only cancel must not toggle SetAllowed");
        assert_eq!(ops, vec![ImeOp::Cancel, ImeOp::SetCursorArea(area)]);
    }
    assert!(
        !ime.step_dead_key_parts(&WKey::Named(NamedKey::Escape), None, true, false),
        "dead-key state must be cleared after cross-field cancel",
    );
}

#[test]
fn secure_field_non_field_blur_and_window_focus_loss_disable_ime_strictly() {
    #[derive(Default)]
    struct S {
        normal: TextEdit,
        secret: TextEdit,
    }
    fn view(s: &S, _: &mut Cx<S>) -> El {
        let st = TextStyle::new(14.0, 400.0);
        col()
            .size(240.0, 180.0)
            .child(el().key("btn").size(160.0, 32.0).focusable(true))
            .child(
                text_input(&s.normal, st)
                    .key("normal")
                    .size(200.0, 32.0)
                    .on_edit(|s: &mut S| &mut s.normal),
            )
            .child(
                text_input(&s.secret, st)
                    .key("secret")
                    .secure()
                    .size(200.0, 32.0)
                    .on_edit(|s: &mut S| &mut s.secret),
            )
    }

    let mut normal = TextEdit::new("");
    normal.focused = true;
    let mut rt = Runtime::new(S { normal, ..Default::default() }, view, (240.0, 180.0), Env::default());
    rt.frame(0.0);
    let mut ime = ImeSync::default();
    assert_eq!(ime_sync_step(rt.core_mut(), &mut ime, true).set_allowed, Some(true));

    // Moving to a `.secure()` password field MUST disable IME and keep it disabled across frames
    // and window refocuses.
    let (px, py) = rt.find("secret").unwrap();
    rt.pointer_down(px, py);
    rt.pointer_up(px, py);
    rt.frame(0.0);
    let was = ime.is_enabled();
    let step = ime_sync_step(rt.core_mut(), &mut ime, true);
    assert_eq!(step.set_allowed, Some(false));
    assert!(!ime.is_enabled());
    assert!(ime_ops(was, step).into_iter().any(|op| op == ImeOp::SetAllowed(false)));

    // Steady frame & window blur/refocus on `.secure()` never re-enables IME.
    rt.frame(0.0);
    assert_eq!(ime_sync_step(rt.core_mut(), &mut ime, true).set_allowed, None);
    assert!(!ime.is_enabled());
    ime.clear();
    assert_eq!(ime_sync_step(rt.core_mut(), &mut ime, false).set_allowed, None);
    assert_eq!(ime_sync_step(rt.core_mut(), &mut ime, true).set_allowed, None);
    assert!(!ime.is_enabled());

    // Returning to an ordinary text field re-enables IME cleanly.
    let (nx, ny) = rt.find("normal").unwrap();
    rt.pointer_down(nx, ny);
    rt.pointer_up(nx, ny);
    rt.frame(0.0);
    let was = ime.is_enabled();
    let step = ime_sync_step(rt.core_mut(), &mut ime, true);
    assert_eq!(step.set_allowed, Some(true));
    assert!(ime.is_enabled());
    assert!(!ime_ops(was, step).into_iter().any(|op| op == ImeOp::SetAllowed(false)));

    // Non-field blur disables IME; refocusing re-enables without spurious SetAllowed(false).
    let (bx, by) = rt.find("btn").unwrap();
    rt.pointer_down(bx, by);
    rt.pointer_up(bx, by);
    rt.frame(0.0);
    assert_eq!(ime_sync_step(rt.core_mut(), &mut ime, true).set_allowed, Some(false));
    assert!(!ime.is_enabled());

    rt.pointer_down(nx, ny);
    rt.pointer_up(nx, ny);
    rt.frame(0.0);
    assert_eq!(ime_sync_step(rt.core_mut(), &mut ime, true).set_allowed, Some(true));
    assert!(ime.is_enabled());

    // Window focus loss disables IME; refocus restores it.
    assert_eq!(ime_sync_step(rt.core_mut(), &mut ime, false).set_allowed, Some(false));
    assert!(!ime.is_enabled());
    assert_eq!(ime_sync_step(rt.core_mut(), &mut ime, true).set_allowed, Some(true));
    assert!(ime.is_enabled());
}

#[test]
fn layer_shell_dead_key_cancel_resets_compose_without_disabling_text_input() {
    let mut state = text_input::State::default();
    let _ = text_input::step(&mut state, Event::Enter { ours: true });
    let _ = text_input::step(
        &mut state,
        Event::Sync(ImeStep {
            cancel: false,
            set_allowed: Some(true),
            set_purpose: None,
            cursor_area: Some([10.0, 20.0, 2.0, 16.0]),
        }),
    );

    // Dead-key-only cancel (cancel: true, set_allowed: None) resets XKB compose and updates
    // cursor rectangle without issuing Disable/Enable on zwp_text_input_v3.
    let effects: Vec<_> = text_input::step(
        &mut state,
        Event::Sync(ImeStep {
            cancel: true,
            set_allowed: None,
            set_purpose: None,
            cursor_area: Some([40.0, 20.0, 2.0, 16.0]),
        }),
    )
    .into_iter()
    .collect();
    assert_eq!(
        effects,
        vec![
            Effect::ResetCompose,
            Effect::SetCursorRectangle(CursorRect { x: 40, y: 20, width: 2, height: 16 }),
            Effect::Commit,
        ],
    );

    // Dead-key-only cancel with unchanged rect emits only ResetCompose (no empty Commit).
    let idle_cancel: Vec<_> = text_input::step(
        &mut state,
        Event::Sync(ImeStep {
            cancel: true,
            set_allowed: None,
            set_purpose: None,
            cursor_area: None,
        }),
    )
    .into_iter()
    .collect();
    assert_eq!(idle_cancel, vec![Effect::ResetCompose]);

    // Dead-key-only cancel while EnteredDisabled also emits only ResetCompose.
    let _ = text_input::step(
        &mut state,
        Event::Sync(ImeStep {
            cancel: false,
            set_allowed: Some(false),
            set_purpose: None,
            cursor_area: None,
        }),
    );
    let disabled_cancel: Vec<_> = text_input::step(
        &mut state,
        Event::Sync(ImeStep {
            cancel: true,
            set_allowed: None,
            set_purpose: None,
            cursor_area: None,
        }),
    )
    .into_iter()
    .collect();
    assert_eq!(disabled_cancel, vec![Effect::ResetCompose]);
}

/// Structural seam guard for Linux X11 XIM (`fcitx5`): vendored winit must preserve a window's
/// preedit-capable XIC across `set_ime_allowed(false/true)` transitions (resetting + unfocusing
/// instead of calling `XDestroyIC`/`XCreateIC`), gate `Ime::focus` and `Ime::get_context` on
/// `is_allowed()`, and record every hunk in `vendor/winit.patch`.
#[cfg(not(target_arch = "wasm32"))]
#[test]
fn vendored_winit_x11_ime_preserves_xic_across_set_ime_allowed_and_patch_matches() {
    let manifest = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
    let read_lf = |rel: &str| {
        std::fs::read_to_string(manifest.join(rel))
            .unwrap_or_else(|e| panic!("read {rel}: {e}"))
            .replace("\r\n", "\n")
    };

    let ctx_rs = read_lf("../../vendor/winit/src/platform_impl/linux/x11/ime/context.rs");
    assert!(
        ctx_rs.contains("has_preedit_style: bool")
            && ctx_rs.contains("pub(crate) fn has_preedit_style(&self) -> bool")
            && ctx_rs.contains("pub(crate) fn set_allowed(&mut self, allowed: bool)")
            && ctx_rs.contains("pub(crate) fn reset(&self, xconn: &Arc<XConnection>)")
            && ctx_rs.contains("(xconn.xlib.Xutf8ResetIC)(self.ic)")
            && ctx_rs.contains("(xconn.xlib.XFree)(committed.cast())"),
        "X11 ImeContext must track has_preedit_style and provide Xutf8ResetIC reset + set_allowed",
    );

    let mod_rs = read_lf("../../vendor/winit/src/platform_impl/linux/x11/ime/mod.rs");
    let set_allowed = mod_rs
        .split("pub fn set_ime_allowed")
        .nth(1)
        .and_then(|s| s.split("pub fn is_ime_allowed").next())
        .expect("set_ime_allowed body");
    assert!(
        set_allowed.contains("if context.has_preedit_style()")
            && set_allowed.contains("context.reset(&self.xconn)")
            && set_allowed.contains("context.unfocus(&self.xconn)")
            && set_allowed.contains("context.focus(&self.xconn)")
            && set_allowed.contains("context.set_allowed(true)")
            && set_allowed.contains("context.set_allowed(false)"),
        "X11 Ime::set_ime_allowed must reuse preedit-capable XIC without destroying it",
    );

    let focus_body = mod_rs
        .split("pub fn focus(")
        .nth(1)
        .and_then(|s| s.split("pub fn unfocus(").next())
        .expect("focus body");
    assert!(
        focus_body.contains("if !context.is_allowed()"),
        "X11 Ime::focus must not call XSetICFocus when IME is disallowed",
    );

    let get_ctx_body = mod_rs
        .split("pub fn get_context(")
        .nth(1)
        .and_then(|s| s.split("pub fn remove_context(").next())
        .expect("get_context body");
    assert!(
        get_ctx_body.contains("context.is_allowed().then_some(context.ic)"),
        "X11 Ime::get_context must only expose XIC when IME is allowed",
    );

    let cb_rs = read_lf("../../vendor/winit/src/platform_impl/linux/x11/ime/callbacks.rs");
    assert!(
        cb_rs.contains("if is_allowed && unsafe { (*inner).focused_windows.contains(window) }"),
        "X11 replace_im must only focus rebuilt XIC when IME is allowed",
    );

    let patch = read_lf("../../vendor/winit.patch");
    for needle in [
        "diff --git a/src/platform_impl/linux/x11/ime/context.rs b/src/platform_impl/linux/x11/ime/context.rs",
        "+    has_preedit_style: bool,",
        "+    pub(crate) fn reset(&self, xconn: &Arc<XConnection>) -> Result<(), XError> {",
        "+            let committed = (xconn.xlib.Xutf8ResetIC)(self.ic);",
        "+            if context.has_preedit_style() {",
        "+                    let _ = context.reset(&self.xconn);",
        "+                    let _ = context.unfocus(&self.xconn);",
        "+            if !context.is_allowed() {",
        "+            context.is_allowed().then_some(context.ic)",
        "+        if is_allowed && unsafe { (*inner).focused_windows.contains(window) } {",
    ] {
        assert!(
            patch.contains(needle),
            "vendor/winit.patch must record `{needle}` so scripts/vendor-winit.sh preserves X11 XIC preservation",
        );
    }
}