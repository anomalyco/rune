use std::time::Duration;

use super::machine::{BufferedKey, ChordEffect, ChordEvent, ChordMachine, PendingScope};
use super::{
    Action, ActionScope, DEFAULT_CHORD_TIMEOUT_SECS, KeyBinding, KeyBindings, KeyContext,
    KeyPredicate, KeySequence, Keymap, StrokeRef,
};
use crate::{Chord, ChordKey, ChordMod, Key, KeyEvent, KeyModifierState, KeyPlatform, Mods};

struct SaveAction;
impl Action for SaveAction {
    const ID: &'static str = "file.save";
}

fn ctrl(c: char) -> KeyEvent {
    KeyEvent { key: Key::Command(c), mods: Mods { ctrl: true, ..Mods::default() } }
}

fn plain(c: char) -> KeyEvent {
    KeyEvent { key: Key::Text(c.to_string()), mods: Mods::default() }
}

fn stroke(ev: &KeyEvent) -> StrokeRef<'_> {
    StrokeRef::from_event(ev)
}

fn buffered(ev: KeyEvent, chord: &str) -> BufferedKey {
    BufferedKey {
        ev,
        physical_key: None,
        key_base: None,
        key_modifier_state: KeyModifierState::default(),
        key_fallback: None,
        chord: Chord::parse(chord).unwrap(),
    }
}

fn empty_scope() -> PendingScope {
    PendingScope {
        focus_gen: 1,
        focus_path: Some("root/editor".into()),
        layer_path: None,
        modal_top: None,
        context: KeyContext::new().with_tag("Editor"),
    }
}

#[test]
fn key_sequence_parses_space_comma_plus_and_three_strokes() {
    let space = KeySequence::parse("ctrl+k ctrl+s").unwrap();
    let mixed_case = KeySequence::parse("Ctrl+K Ctrl+S").unwrap();
    let spaced_plus = KeySequence::parse("ctrl + k ctrl + s").unwrap();
    assert_eq!(space, mixed_case);
    assert_eq!(space, spaced_plus);
    assert!(KeySequence::parse("Ctrl+K, Ctrl+S").is_err());
    assert_eq!(space.len(), 2);
    assert!(!space.is_empty());
    assert_eq!(space.to_string(), "ctrl+k ctrl+s");
    assert_eq!(space.label_on(KeyPlatform::Windows), "Ctrl+K Ctrl+S");
    assert_eq!(space.label_on(KeyPlatform::Mac), "⌃K ⌃S");

    let three = KeySequence::parse("g c c").unwrap();
    assert_eq!(three.len(), 3);
    assert_eq!(three.to_string(), "g c c");

    let three_ctrl = KeySequence::parse("ctrl+k ctrl+w ctrl+s").unwrap();
    assert_eq!(three_ctrl.len(), 3);
    assert!(KeySequence::parse("ctrl+k, ctrl+w, ctrl+s").is_err());

    let plus = KeySequence::parse("mod++ s").unwrap();
    assert_eq!(plus.len(), 2);
    assert_eq!(plus.chords()[0], Chord::new(ChordKey::Char('+')).with(ChordMod::Primary));
    assert_eq!(plus.chords()[1], Chord::new(ChordKey::Char('s')));

    let spaced_plus_key = KeySequence::parse("mod + + s").unwrap();
    assert_eq!(spaced_plus_key, plus);

    let bare_plus_seq = KeySequence::parse("+ s").unwrap();
    assert_eq!(bare_plus_seq.len(), 2);
    assert_eq!(bare_plus_seq.chords()[0], Chord::new(ChordKey::Char('+')));

    let comma_key = KeySequence::parse("mod+comma mod+s").unwrap();
    assert_eq!(comma_key.len(), 2);
    assert_eq!(comma_key.chords()[0].key(), ChordKey::Char(','));

    assert!(KeySequence::parse("").is_err());
    assert!(KeySequence::parse("   ").is_err());
    assert!(KeySequence::parse("ctrl+k, ").is_err());
    assert!(KeySequence::parse("ctrl+k, , ctrl+s").is_err());
    assert!(KeySequence::from_chords(Vec::new()).is_err());
}

#[test]
fn key_context_inheritance_and_innermost_shadowing() {
    let root = KeyContext::new()
        .with_tag("Workspace")
        .with_tag("Editor")
        .with_kv("mode", "insert")
        .with_kv("lang", "rust");
    let pane = KeyContext::new()
        .with_kv("mode", "normal")
        .with_tag("FocusedPane");
    let search = KeyContext::new()
        .with_unset_tag("Editor")
        .with_tag("Search");

    // Innermost-to-root resolution.
    let resolved = KeyContext::resolve([&search, &pane, &root]);
    assert!(resolved.has_tag("Workspace"));
    assert!(resolved.has_tag("FocusedPane"));
    assert!(resolved.has_tag("Search"));
    assert!(!resolved.has_tag("Editor"), "inner unset_tag must shadow outer tag");
    assert_eq!(resolved.get("mode"), Some("normal"), "inner kv must shadow outer kv");
    assert_eq!(resolved.get("lang"), Some("rust"), "unshadowed outer kv inherited");
}

#[test]
fn key_predicate_parsing_precedence_quotes_and_errors() {
    let ctx = KeyContext::new()
        .with_tag("Editor")
        .with_kv("mode", "normal")
        .with_kv("title", "hello world")
        .with_kv("flag_off", "false")
        .with_kv("flag_empty", "");

    let p = KeyPredicate::parse("Editor && mode == normal && !readonly").unwrap();
    assert!(ctx.matches(&p));

    // `&&` binds tighter than `||`.
    let prec = KeyPredicate::parse("Editor || Terminal && mode == insert").unwrap();
    assert!(ctx.matches(&prec));
    let grouped = KeyPredicate::parse("(Editor || Terminal) && mode == insert").unwrap();
    assert!(!ctx.matches(&grouped));

    // Quoted values with spaces and single quotes.
    assert!(ctx.matches(&KeyPredicate::parse(r#"title == "hello world""#).unwrap()));
    assert!(ctx.matches(&KeyPredicate::parse("mode != 'insert'").unwrap()));
    assert!(!ctx.matches(&KeyPredicate::parse("flag_off").unwrap()));
    assert!(!ctx.matches(&KeyPredicate::parse("flag_empty").unwrap()));
    assert!(ctx.matches(&KeyPredicate::parse("mode").unwrap()));
    assert!(ctx.matches(&KeyPredicate::parse("!!Editor").unwrap()));
    assert!(ctx.matches(&KeyPredicate::parse("true && !false").unwrap()));

    // Display round-trip.
    let rt = KeyPredicate::parse(&p.to_string()).unwrap();
    assert_eq!(rt, p);

    // Invalid expressions.
    for bad in ["", "   ", "Editor &&", "&& Editor", "(Editor", "Editor)", "mode ==", r#"a == "unterminated"#] {
        assert!(KeyPredicate::parse(bad).is_err(), "expected error for {bad:?}");
    }

    // Excessive nesting returns an error instead of overflowing the stack.
    let deep = format!("{}Editor{}", "(".repeat(80), ")".repeat(80));
    assert!(KeyPredicate::parse(&deep).is_err());
}

#[test]
fn keymap_precedence_depth_specificity_override_priority_and_unbind() {
    let root = KeyContext::new().with_tag("Workspace");
    let editor = KeyContext::new().with_tag("Editor").with_kv("mode", "normal");
    let resolved = KeyContext::resolve([&editor, &root]);
    let root_to_leaf = [&root, &editor];

    // Innermost context depth (`Editor` at depth 1) beats `Workspace` (depth 0) even when
    // `Workspace` was registered later.
    let km = Keymap::new()
        .platform(KeyPlatform::Linux)
        .bind("ctrl+s", "global.save")
        .bind_when("ctrl+s", "Editor", "editor.save")
        .bind_when("ctrl+s", "Workspace", "workspace.save");
    let ev = ctrl('s');
    let m = km.match_strokes(&[stroke(&ev)], &resolved, &root_to_leaf);
    assert_eq!(
        m.exact,
        vec![
            Some("editor.save".into()),
            Some("workspace.save".into()),
            Some("global.save".into()),
        ]
    );

    // Higher predicate specificity beats fewer atoms at same depth.
    let km_spec = km.clone().bind_when("ctrl+s", "Editor && mode == normal", "editor.normal_save");
    let m = km_spec.match_strokes(&[stroke(&ev)], &resolved, &root_to_leaf);
    assert_eq!(m.exact[0].as_deref(), Some("editor.normal_save"));

    // Later registration overrides earlier binding of identical precedence (user override).
    let km_user = km_spec.clone().bind_when("ctrl+s", "Editor && mode == normal", "user.save");
    let m = km_user.match_strokes(&[stroke(&ev)], &resolved, &root_to_leaf);
    assert_eq!(m.exact[0].as_deref(), Some("user.save"));

    // Explicit higher priority beats everything else.
    let km_prio = km_user.with_binding(
        KeyBinding::new(KeySequence::new("ctrl+s"), "urgent.save").priority(10),
    );
    let m = km_prio.match_strokes(&[stroke(&ev)], &resolved, &root_to_leaf);
    assert_eq!(m.exact[0].as_deref(), Some("urgent.save"));

    // Explicit unbind suppresses a multi-stroke prefix continuation so `ctrl+k` does not hang.
    let km_unbind = Keymap::new()
        .platform(KeyPlatform::Linux)
        .bind_action_when::<SaveAction>("ctrl+k ctrl+s", "Editor")
        .unbind_when("ctrl+k ctrl+s", "Editor && mode == normal");
    let k = ctrl('k');
    let m = km_unbind.match_strokes(&[stroke(&k)], &resolved, &root_to_leaf);
    assert!(!m.has_longer_prefix, "unbound longer chord must not enter pending state");

    // Platform filter & shortcut_label lookup.
    let km_plat = Keymap::new()
        .platform(KeyPlatform::Mac)
        .with_binding(KeyBinding::new(KeySequence::new("cmd+k cmd+s"), "file.save").platform(KeyPlatform::Mac))
        .with_binding(KeyBinding::new(KeySequence::new("ctrl+k ctrl+s"), "file.save").platform(KeyPlatform::Windows));
    assert_eq!(km_plat.shortcut_label("file.save", &resolved).as_deref(), Some("⌘K ⌘S"));
    assert_eq!(km_plat.timeout(), Duration::from_secs_f64(DEFAULT_CHORD_TIMEOUT_SECS));
    assert_eq!(km_plat.clone().chord_timeout(Duration::ZERO).timeout(), Duration::from_secs_f64(DEFAULT_CHORD_TIMEOUT_SECS));
}

#[test]
fn chord_machine_attempt_fencing_and_exact_len_tracking() {
    let mut machine = ChordMachine::default();
    assert!(!machine.is_pending());
    assert_eq!(machine.pending_deadline(), None);

    let scope = empty_scope();
    let e1: Vec<_> = machine
        .step(ChordEvent::Buffer {
            key: buffered(plain('g'), "g"),
            has_exact_match: true,
            scope: scope.clone(),
            now: 1.0,
            timeout_secs: 0.5,
        })
        .into_iter()
        .collect();
    assert_eq!(e1, vec![ChordEffect::WakeAt(1.5), ChordEffect::PendingChanged]);
    let first_attempt = machine.pending_attempt().unwrap();

    // Extending sequence mints a fresh attempt and extends the deadline.
    let e2: Vec<_> = machine
        .step(ChordEvent::Buffer {
            key: buffered(plain('c'), "c"),
            has_exact_match: false,
            scope: scope.clone(),
            now: 1.2,
            timeout_secs: 0.5,
        })
        .into_iter()
        .collect();
    assert_eq!(e2, vec![ChordEffect::WakeAt(1.7), ChordEffect::PendingChanged]);
    let second_attempt = machine.pending_attempt().unwrap();
    assert_ne!(first_attempt, second_attempt);
    assert_eq!(machine.pending_sequence().unwrap().to_string(), "g c");

    // Stale first attempt firing at t=2.0 must be completely ignored.
    let stale: Vec<_> = machine
        .step(ChordEvent::Due { attempt: first_attempt, now: 2.0, scope_matches: true })
        .into_iter()
        .collect();
    assert!(stale.is_empty());
    assert!(machine.is_pending());

    // Early firing of current attempt before due must be ignored.
    let early: Vec<_> = machine
        .step(ChordEvent::Due { attempt: second_attempt, now: 1.69, scope_matches: true })
        .into_iter()
        .collect();
    assert!(early.is_empty());
    assert!(machine.is_pending());

    // Due firing of current attempt with matching scope flushes with exact_len = Some(1).
    let due: Vec<_> = machine
        .step(ChordEvent::Due { attempt: second_attempt, now: 1.7, scope_matches: true })
        .into_iter()
        .collect();
    assert!(!machine.is_pending());
    assert_eq!(due.len(), 2);
    match &due[0] {
        ChordEffect::Flush { keys, exact_len } => {
            assert_eq!(keys.len(), 2);
            assert_eq!(*exact_len, Some(1));
        }
        other => panic!("expected Flush, got {other:?}"),
    }
    assert_eq!(due[1], ChordEffect::PendingChanged);

    // Cancel clears without Flush.
    machine.step(ChordEvent::Buffer {
        key: buffered(ctrl('k'), "ctrl+k"),
        has_exact_match: false,
        scope: scope.clone(),
        now: 3.0,
        timeout_secs: 1.0,
    });
    let cancel: Vec<_> = machine.step(ChordEvent::Cancel).into_iter().collect();
    assert_eq!(cancel, vec![ChordEffect::PendingChanged]);
    assert!(!machine.is_pending());

    // Mismatch when scope changed drops buffered keys without Flush.
    machine.step(ChordEvent::Buffer {
        key: buffered(ctrl('k'), "ctrl+k"),
        has_exact_match: false,
        scope,
        now: 4.0,
        timeout_secs: 1.0,
    });
    let mismatch_changed: Vec<_> = machine
        .step(ChordEvent::Mismatch { scope_matches: false })
        .into_iter()
        .collect();
    assert_eq!(mismatch_changed, vec![ChordEffect::PendingChanged]);
    assert!(!machine.is_pending());
}

#[test]
fn keymap_matches_multi_scalar_non_ascii_via_physical_fallback_and_ignores_ime_and_paste() {
    use crate::{
        ClipboardContent, Cx, El, Env, Ime, PhysicalKeyCode, Runtime, TextEdit, TextStyle, col, el,
        text_input,
    };

    let shift = Mods { shift: true, ..Mods::default() };
    let shift_t = Chord::parse("shift+t").unwrap();
    let ctx = KeyContext::new();
    let km = Keymap::new()
        .platform(KeyPlatform::Linux)
        .bind("shift+t", "tool.text")
        .bind("ctrl+k shift+t", "tool.text_chord");

    fn stroke_with<'a>(
        ev: &'a KeyEvent,
        physical_key: Option<crate::PhysicalKeyCode>,
        key_base: Option<char>,
    ) -> StrokeRef<'a> {
        StrokeRef {
            ev,
            key_base,
            physical_key,
            key_modifier_state: KeyModifierState::default(),
            key_platform: Some(KeyPlatform::Linux),
        }
    }

    // Positive: multi-scalar all-non-ASCII text matches via physical KeyT (single and multi-stroke).
    let conjunct = KeyEvent { key: Key::Text("\u{0915}\u{094d}\u{0937}".into()), mods: shift };
    let good = stroke_with(&conjunct, Some(PhysicalKeyCode::KeyT), None);
    assert!(good.matches(&shift_t, KeyPlatform::Linux));
    assert_eq!(
        km.match_strokes(&[good], &ctx, &[&ctx]).exact,
        vec![Some("tool.text".into())],
    );

    let combining = KeyEvent { key: Key::Text("\u{0442}\u{0301}".into()), mods: shift };
    let ctrl_k = ctrl('k');
    assert_eq!(
        km.match_strokes(
            &[stroke(&ctrl_k), stroke_with(&combining, Some(PhysicalKeyCode::KeyT), None)],
            &ctx,
            &[&ctx],
        )
        .exact,
        vec![Some("tool.text_chord".into())],
    );

    // Negative: ASCII multi-char, mixed ASCII+non-ASCII, empty, wrong physical key, missing Shift,
    // missing physical key, and ASCII logical base precedence.
    for bad_ev in [
        KeyEvent { key: Key::Text("tt".into()), mods: shift },
        KeyEvent { key: Key::Text("a\u{0301}".into()), mods: shift },
        KeyEvent { key: Key::Text("aé".into()), mods: shift },
        KeyEvent { key: Key::Text(String::new()), mods: shift },
        KeyEvent { key: Key::Text("\u{0915}\u{094d}\u{0937}".into()), mods: Mods::default() },
    ] {
        let s = stroke_with(&bad_ev, Some(PhysicalKeyCode::KeyT), None);
        assert!(!s.matches(&shift_t, KeyPlatform::Linux), "must reject {:?}", bad_ev.key);
        assert!(km.match_strokes(&[s], &ctx, &[&ctx]).exact.is_empty());
    }
    assert!(!stroke_with(&conjunct, Some(PhysicalKeyCode::KeyA), None).matches(&shift_t, KeyPlatform::Linux));
    assert!(!stroke_with(&conjunct, None, None).matches(&shift_t, KeyPlatform::Linux));
    assert!(!stroke_with(&conjunct, Some(PhysicalKeyCode::KeyT), Some('a')).matches(&shift_t, KeyPlatform::Linux));

    // End-to-end Runtime: physical key press fires keymap action, while IME commit and paste do not.
    #[derive(Default)]
    struct AppState {
        tool_hits: usize,
        pasted: Vec<String>,
        edit: TextEdit,
    }
    fn view(s: &AppState, _: &mut Cx<AppState>) -> El {
        let style = TextStyle::new(14.0, 400.0);
        col()
            .size(240.0, 120.0)
            .on_action_id("tool.text", |s: &mut AppState, _| {
                s.tool_hits += 1;
                true
            })
            .on_paste(|s: &mut AppState, text, _| s.pasted.push(text.to_owned()))
            .child(el().key("canvas").size(200.0, 40.0).focusable(true).autofocus())
            .child(
                text_input(&s.edit, style)
                    .single_line()
                    .key("field")
                    .size(200.0, 32.0)
                    .on_edit(|s: &mut AppState| &mut s.edit),
            )
    }

    let rt_km = Keymap::new()
        .platform(KeyPlatform::Linux)
        .bind("shift+t", "tool.text");
    let mut rt = Runtime::new(AppState::default(), view, (240.0, 120.0), Env::new(true, 1.0))
        .with_keymap(rt_km);
    rt.frame(0.0);

    // Hardware key press on KeyT with multi-scalar non-ASCII text triggers the bound tool action.
    rt.key_with(conjunct.clone(), PhysicalKeyCode::KeyT, None);
    rt.frame(0.0);
    assert_eq!(rt.state.tool_hits, 1);

    // Bare key event with no physical key does not trigger the tool action.
    rt.key(conjunct);
    rt.frame(0.0);
    assert_eq!(rt.state.tool_hits, 1);

    // Paste delivers multi-scalar non-ASCII text to on_paste without firing the keymap action.
    rt.update(|_, tx| tx.request_paste());
    let reqs = rt.take_paste_requests();
    assert_eq!(reqs.len(), 1);
    assert!(rt.complete_paste(reqs[0].id, Some(ClipboardContent::new("\u{0915}\u{094d}\u{0937}"))));
    rt.frame(0.0);
    assert_eq!(rt.state.tool_hits, 1);
    assert_eq!(rt.state.pasted, vec!["\u{0915}\u{094d}\u{0937}"]);

    // IME commit inserts into a focused text field without firing the keymap action.
    let (fx, fy) = rt.find("field").unwrap();
    rt.pointer_down(fx, fy);
    rt.pointer_up(fx, fy);
    rt.frame(0.0);
    rt.ime(Ime::Commit("\u{0915}\u{094d}\u{0937}".into()));
    rt.frame(0.0);
    assert_eq!(rt.state.tool_hits, 1);
    assert_eq!(rt.state.edit.text, "\u{0915}\u{094d}\u{0937}");
}

#[test]
fn action_scope_defaults_focus_local_and_filters_scoped_matching_and_rebind() {
    let default_binding = KeyBinding::new(KeySequence::new("ctrl+p"), "app.local");
    assert_eq!(default_binding.action_scope(), ActionScope::FocusLocal);
    assert_eq!(
        KeyBinding::unbind(KeySequence::new("ctrl+p")).action_scope(),
        ActionScope::FocusLocal
    );

    let fallback_binding = KeyBinding::new(KeySequence::new("ctrl+comma"), "app.settings")
        .when(KeyPredicate::new("Workspace"))
        .scope(ActionScope::WindowFallback);
    assert_eq!(fallback_binding.action_scope(), ActionScope::WindowFallback);

    let mut km = Keymap::new().platform(KeyPlatform::Linux).bind("ctrl+p", "app.local");
    assert!(!km.has_window_fallback());
    km.push(fallback_binding);
    assert!(km.has_window_fallback());

    let ws = KeyContext::new().with_tag("Workspace");
    let comma = ctrl(',');
    let p = ctrl('p');

    // FocusLocal matching excludes WindowFallback bindings.
    assert!(
        km.match_strokes_scoped(&[stroke(&comma)], &ws, &[&ws], ActionScope::FocusLocal, |_| false)
            .exact
            .is_empty()
    );
    assert_eq!(
        km.match_strokes_scoped(&[stroke(&p)], &ws, &[&ws], ActionScope::FocusLocal, |_| false)
            .exact,
        vec![Some("app.local".into())]
    );

    // WindowFallback matching excludes FocusLocal action bindings.
    assert!(
        km.match_strokes_scoped(&[stroke(&p)], &ws, &[&ws], ActionScope::WindowFallback, |_| false)
            .exact
            .is_empty()
    );
    assert_eq!(
        km.match_strokes_scoped(&[stroke(&comma)], &ws, &[&ws], ActionScope::WindowFallback, |_| false)
            .exact,
        vec![Some("app.settings".into())]
    );

    // Rebinding preserves ActionScope::WindowFallback metadata.
    km.replace_action_bindings("app.settings", KeyBindings::new("ctrl+."));
    assert!(km.has_window_fallback());
    let rebound: Vec<_> = km.bindings_for_action("app.settings").collect();
    assert_eq!(rebound.len(), 1);
    assert_eq!(rebound[0].action_scope(), ActionScope::WindowFallback);
    assert_eq!(rebound[0].predicate(), Some(&KeyPredicate::new("Workspace")));

    // A later explicit unbind still suppresses a WindowFallback binding.
    let unbound_km = km.unbind_when("ctrl+.", "Workspace");
    let dot = ctrl('.');
    let m = unbound_km.match_strokes_scoped(
        &[stroke(&dot)],
        &ws,
        &[&ws],
        ActionScope::WindowFallback,
        |_| false,
    );
    assert_eq!(m.exact.first().and_then(|o| o.as_deref()), None);
    assert!(!m.exact.is_empty());
}
