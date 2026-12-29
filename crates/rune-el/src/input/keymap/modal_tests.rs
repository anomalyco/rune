//! Tests for modal keymap extensions: default compatibility, numeric count prefixes,
//! one-shot character capture, split timeout policies, and deterministic invariant fuzzing.
use std::collections::HashSet;
use std::time::Duration;
use rune_core::machine::Attempt;
use super::*;
use crate::{Chord, Key, KeyEvent, KeyModifierState, KeyPlatform, Modifier, Mods};
fn seq(s: &str) -> KeySequence { KeySequence::parse(s).unwrap() }
fn ev(key: Key, mods: Mods) -> KeyEvent { KeyEvent { key, mods } }
fn named(key: Key) -> KeyEvent { KeyEvent::from(key) }
fn plain(c: char) -> KeyEvent { ev(Key::Text(c.to_string()), Mods::NONE) }
fn text(s: &str) -> KeyEvent { ev(Key::Text(s.to_string()), Mods::NONE) }
fn shift_text(s: &str) -> KeyEvent { ev(Key::Text(s.to_string()), Mods::SHIFT) }
fn capture_km(platform: KeyPlatform, trigger: &str, action: &str, spec: CaptureSpec) -> Keymap {
    Keymap::new().platform(platform).with_binding(KeyBinding::new(seq(trigger), action).capture(spec))
}
fn feed_full(m: &mut ChordMachine, km: &Keymap, e: &KeyEvent, state: KeyModifierState, repeat: bool, scope: &PendingScope, now: f64) -> KeymapStep {
    let stroke = StrokeRef { ev: e, key_base: None, physical_key: None, key_modifier_state: state, key_platform: None };
    m.feed_key(km, stroke, None, repeat, scope, &[], now, MatchOptions::default())
}
fn feed(m: &mut ChordMachine, km: &Keymap, e: &KeyEvent, scope: &PendingScope, now: f64) -> KeymapStep {
    feed_full(m, km, e, KeyModifierState::default(), false, scope, now)
}
fn feed_repeat(m: &mut ChordMachine, km: &Keymap, e: &KeyEvent, repeat: bool, scope: &PendingScope, now: f64) -> KeymapStep {
    feed_full(m, km, e, KeyModifierState::default(), repeat, scope, now)
}
fn feed_state(m: &mut ChordMachine, km: &Keymap, e: &KeyEvent, state: KeyModifierState, repeat: bool, scope: &PendingScope, now: f64) -> KeymapStep {
    feed_full(m, km, e, state, repeat, scope, now)
}
fn matched(o: KeymapOutcome) -> MatchedAction {
    match o { KeymapOutcome::Matched(a) => a, other => panic!("expected Matched, got {other:?}") }
}
fn effects_vec(s: KeymapStep) -> (KeymapOutcome, Vec<ChordEffect>) {
    (s.outcome, s.effects.into_iter().collect())
}
fn assert_close(a: f64, b: f64) { assert!((a - b).abs() < 1e-9, "expected {b}, got {a}"); }
fn has_wake(effects: &[ChordEffect], at: f64) -> bool {
    effects.iter().any(|e| matches!(e, ChordEffect::WakeAt(t) if (*t - at).abs() < 1e-9))
}
fn assert_no_flush(effects: &[ChordEffect]) {
    assert!(!effects.iter().any(|e| matches!(e, ChordEffect::Flush { .. })), "unexpected Flush: {effects:?}");
}
trait FlushedExactInfo {
    fn action(&self) -> Option<&str>;
    fn count(&self) -> Option<Option<u32>>;
}
impl FlushedExactInfo for Option<String> {
    fn action(&self) -> Option<&str> { self.as_deref() }
    fn count(&self) -> Option<Option<u32>> { None }
}
impl FlushedExactInfo for Option<MatchedAction> {
    fn action(&self) -> Option<&str> { self.as_ref().map(|m| m.action.as_str()) }
    fn count(&self) -> Option<Option<u32>> { self.as_ref().map(|m| m.count) }
}
#[test] fn default_machine_has_counts_disabled_and_starts_idle() {
    let machine = ChordMachine::new();
    assert_eq!((machine.count_config(), machine.timeout_policy()), (CountConfig::default(), None));
    assert!(!machine.count_config().is_enabled() && !machine.count_config().accumulates());
    assert_eq!((machine.is_pending(), machine.pending_len()), (false, 0));
    assert!(machine.pending_state().is_idle());
    assert_eq!((machine.pending_label_on(KeyPlatform::Linux), machine.pending_state().to_string().as_str()), (None, ""));
    assert_eq!((machine.pending_count(), machine.pending_capture().is_none(), machine.pending_scope(), machine.pending_deadline(), machine.pending_attempt()), (None, true, None, None, None));
    let scope = PendingScope::default();
    let km = Keymap::new().platform(KeyPlatform::Linux).bind("j", "nav.down").bind("5", "item.select");
    let mut m = ChordMachine::new();
    let five = matched(feed(&mut m, &km, &plain('5'), &scope, 0.0).outcome);
    assert_eq!((five.action.as_str(), five.count, five.captured), ("item.select", None, None));
    assert!(!m.is_pending());
    let j = matched(feed(&mut m, &km, &plain('j'), &scope, 0.1).outcome);
    assert_eq!((j.action.as_str(), j.count), ("nav.down", None));
    let km_j = Keymap::new().platform(KeyPlatform::Linux).bind("j", "nav.down");
    let mut m2 = ChordMachine::new();
    assert!(matches!(feed(&mut m2, &km_j, &plain('5'), &scope, 0.0).outcome, KeymapOutcome::Unmatched));
    let j2 = matched(feed(&mut m2, &km_j, &plain('j'), &scope, 0.1).outcome);
    assert_eq!((j2.action.as_str(), j2.count), ("nav.down", None));
}
#[test] fn count_prefix_accumulates_before_single_and_multi_stroke_bindings() {
    let scope = PendingScope::default();
    let km = Keymap::new().platform(KeyPlatform::Linux)
        .bind("j", "nav.down").bind("shift+g", "nav.bottom")
        .bind("g t", "tab.next").bind("g 0", "tab.first");
    let mut m = ChordMachine::new().with_count_config(CountConfig::enabled());
    assert!(matches!(feed(&mut m, &km, &plain('5'), &scope, 0.0).outcome, KeymapOutcome::Pending));
    assert_eq!(m.pending_count(), Some(5));
    assert_eq!(m.pending_label_on(KeyPlatform::Linux).as_deref(), Some("5"));
    let action = matched(feed(&mut m, &km, &plain('j'), &scope, 0.1).outcome);
    assert_eq!(action, MatchedAction { action: "nav.down".into(), count: Some(5), captured: None, used_physical_fallback: false });
    assert!(!m.is_pending());
    feed(&mut m, &km, &plain('1'), &scope, 0.2);
    feed(&mut m, &km, &plain('2'), &scope, 0.3);
    assert_eq!(m.pending_label_on(KeyPlatform::Linux).as_deref(), Some("12"));
    let lower = matched(feed(&mut m, &km, &shift_text("G"), &scope, 0.4).outcome);
    assert_eq!((lower.action.as_str(), lower.count), ("nav.bottom", Some(12)));
    feed(&mut m, &km, &plain('3'), &scope, 0.5);
    feed(&mut m, &km, &plain('g'), &scope, 0.6);
    assert_eq!(m.pending_label_on(KeyPlatform::Linux).as_deref(), Some("3 G"));
    assert_eq!(m.pending_state().to_string(), "3 g");
    let next = matched(feed(&mut m, &km, &plain('t'), &scope, 0.7).outcome);
    assert_eq!((next.action.as_str(), next.count), ("tab.next", Some(3)));
    feed(&mut m, &km, &plain('5'), &scope, 0.8);
    feed(&mut m, &km, &plain('g'), &scope, 0.9);
    assert_eq!(m.pending_count(), Some(5));
    let first = matched(feed(&mut m, &km, &plain('0'), &scope, 1.0).outcome);
    assert_eq!((first.action.as_str(), first.count), ("tab.first", Some(5)));
}
#[test] fn count_zero_leading_digit_and_zero_starts_count_behavior() {
    let scope = PendingScope::default();
    let km = Keymap::new().platform(KeyPlatform::Linux).bind("0", "nav.line_start").bind("j", "nav.down");
    let mut m = ChordMachine::new().with_count_config(CountConfig::enabled());
    let zero = matched(feed(&mut m, &km, &plain('0'), &scope, 0.0).outcome);
    assert_eq!((zero.action.as_str(), zero.count), ("nav.line_start", None));
    assert!(!m.is_pending());
    feed(&mut m, &km, &plain('1'), &scope, 0.1);
    assert!(matches!(feed(&mut m, &km, &plain('0'), &scope, 0.2).outcome, KeymapOutcome::Pending));
    assert_eq!(m.pending_count(), Some(10));
    let ten = matched(feed(&mut m, &km, &plain('j'), &scope, 0.3).outcome);
    assert_eq!((ten.action.as_str(), ten.count), ("nav.down", Some(10)));
    feed(&mut m, &km, &plain('5'), &scope, 0.4);
    feed(&mut m, &km, &plain('0'), &scope, 0.5);
    assert_eq!(m.pending_count(), Some(50));
    let fifty = matched(feed(&mut m, &km, &plain('j'), &scope, 0.6).outcome);
    assert_eq!((fifty.action.as_str(), fifty.count), ("nav.down", Some(50)));
    let cfg = CountConfig::enabled().with_zero_starts_count(true);
    let mut z = ChordMachine::new().with_count_config(cfg);
    assert!(matches!(feed(&mut z, &km, &plain('0'), &scope, 0.0).outcome, KeymapOutcome::Pending));
    assert_eq!(z.pending_count(), Some(0));
    assert_eq!(z.pending_label_on(KeyPlatform::Linux).as_deref(), Some("0"));
    let zj = matched(feed(&mut z, &km, &plain('j'), &scope, 0.1).outcome);
    assert_eq!((zj.action.as_str(), zj.count), ("nav.down", Some(0)));
    let mut z2 = ChordMachine::new().with_count_config(cfg);
    feed(&mut z2, &km, &plain('0'), &scope, 0.0);
    assert_eq!(matched(feed(&mut z2, &km, &plain('j'), &scope, 0.1).outcome).count, Some(0));
    let mut z3 = ChordMachine::new().with_count_config(cfg);
    feed(&mut z3, &km, &plain('0'), &scope, 0.0);
    feed(&mut z3, &km, &plain('5'), &scope, 0.1);
    assert_eq!(z3.pending_count(), Some(5));
    assert_eq!(matched(feed(&mut z3, &km, &plain('j'), &scope, 0.2).outcome).count, Some(5));
    let mut z4 = ChordMachine::new().with_count_config(cfg);
    feed(&mut z4, &km, &plain('0'), &scope, 0.0);
    assert!(matches!(feed(&mut z4, &km, &named(Key::Backspace), &scope, 0.1).outcome, KeymapOutcome::Cancelled));
    assert!(!z4.is_pending());
    assert_eq!(z4.pending_count(), None);
}
#[test] fn count_rejects_modified_foreign_and_command_digits() {
    let scope = PendingScope::default();
    let km = Keymap::new().platform(KeyPlatform::Linux).bind("j", "nav.down");
    let cfg = CountConfig::enabled();
    let mut shifted_m = ChordMachine::new().with_count_config(cfg);
    feed(&mut shifted_m, &km, &shift_text("5"), &scope, 0.0);
    assert_eq!(shifted_m.pending_count(), Some(5));
    assert_eq!(matched(feed(&mut shifted_m, &km, &plain('j'), &scope, 0.1).outcome).count, Some(5));
    let cases = [
        (Mods::CTRL, KeyModifierState::default()), (Mods::ALT, KeyModifierState::default()),
        (Mods::CMD, KeyModifierState::default()), (Mods::LOGO, KeyModifierState::default()),
        (Mods::NONE, KeyModifierState::default().with_hyper(true)),
        (Mods::NONE, KeyModifierState::default().with_xkb_meta(true)),
        (Mods::NONE, KeyModifierState::default().with_alt_graph(true)),
    ];
    for (mods, state) in cases {
        let e = ev(Key::Text("5".into()), mods);
        let mut machine = ChordMachine::new().with_count_config(cfg);
        let step = feed_state(&mut machine, &km, &e, state, false, &scope, 0.0);
        assert_eq!(machine.pending_count(), None, "mods={mods:?} state={state:?}");
        assert!(!matches!(step.outcome, KeymapOutcome::Pending));
        assert!(!machine.is_pending());
        assert_eq!(matched(feed(&mut machine, &km, &plain('j'), &scope, 0.1).outcome).count, None);
    }
    for bad in [text("\u{0665}"), ev(Key::Command('5'), Mods::NONE)] {
        let mut machine = ChordMachine::new().with_count_config(cfg);
        assert!(matches!(feed(&mut machine, &km, &bad, &scope, 0.0).outcome, KeymapOutcome::Unmatched));
        assert_eq!(machine.pending_count(), None);
        assert_eq!(matched(feed(&mut machine, &km, &plain('j'), &scope, 0.1).outcome).count, None);
    }
}
#[test] fn count_clamps_at_configured_max_without_overflow() {
    let scope = PendingScope::default();
    let km = Keymap::new().platform(KeyPlatform::Linux).bind("j", "nav.down");
    let mut m = ChordMachine::new().with_count_config(CountConfig::enabled());
    for ch in "999999999".chars() { feed(&mut m, &km, &plain(ch), &scope, 0.0); }
    assert_eq!(matched(feed(&mut m, &km, &plain('j'), &scope, 0.1).outcome).count, Some(DEFAULT_MAX_COUNT));
    let mut huge = ChordMachine::new().with_count_config(CountConfig::enabled().with_max(u32::MAX));
    for ch in "999999999999999".chars() { feed(&mut huge, &km, &plain(ch), &scope, 0.0); }
    assert_eq!(matched(feed(&mut huge, &km, &plain('j'), &scope, 0.1).outcome).count, Some(u32::MAX));
    let mut clamped = ChordMachine::new().with_count_config(CountConfig::enabled().with_max(50));
    feed(&mut clamped, &km, &plain('9'), &scope, 0.0);
    feed(&mut clamped, &km, &plain('9'), &scope, 0.1);
    assert_eq!(clamped.pending_count(), Some(50));
    assert_eq!(matched(feed(&mut clamped, &km, &plain('j'), &scope, 0.2).outcome).count, Some(50));
    let no_accum = CountConfig::enabled().with_max(0);
    assert!(!no_accum.accumulates());
    assert_eq!(no_accum.push_digit(None, 5), None);
    let mut disabled_max = ChordMachine::new().with_count_config(no_accum);
    assert!(matches!(feed(&mut disabled_max, &km, &plain('5'), &scope, 0.0).outcome, KeymapOutcome::Unmatched));
    assert_eq!(disabled_max.pending_count(), None);
}
#[test] fn count_backspace_pops_digits_and_chord_strokes_preserving_count() {
    let scope = PendingScope::default();
    let km = Keymap::new().platform(KeyPlatform::Linux).bind("j", "nav.down").bind("g t", "tab.next");
    let mut m = ChordMachine::new().with_count_config(CountConfig::enabled());
    for ch in "123".chars() { feed(&mut m, &km, &plain(ch), &scope, 0.0); }
    assert_eq!(m.pending_count(), Some(123));
    for (expected, pending) in [(Some(12), true), (Some(1), true), (None, false)] {
        let step = feed(&mut m, &km, &named(Key::Backspace), &scope, 0.1);
        assert_eq!(m.pending_count(), expected);
        assert_eq!(matches!(step.outcome, KeymapOutcome::Pending), pending);
        if !pending { assert!(matches!(step.outcome, KeymapOutcome::Cancelled)); }
    }
    assert!(!m.is_pending());
    feed(&mut m, &km, &plain('1'), &scope, 0.2);
    feed(&mut m, &km, &plain('0'), &scope, 0.3);
    assert_eq!(m.pending_count(), Some(10));
    feed(&mut m, &km, &named(Key::Backspace), &scope, 0.4);
    assert_eq!(m.pending_count(), Some(1));
    assert!(matches!(feed(&mut m, &km, &named(Key::Backspace), &scope, 0.5).outcome, KeymapOutcome::Cancelled));
    assert!(!m.is_pending());
    feed(&mut m, &km, &plain('1'), &scope, 0.6);
    feed(&mut m, &km, &plain('0'), &scope, 0.7);
    assert_eq!(matched(feed(&mut m, &km, &plain('j'), &scope, 0.8).outcome).count, Some(10));
    feed(&mut m, &km, &plain('5'), &scope, 1.0);
    feed(&mut m, &km, &plain('g'), &scope, 1.1);
    assert_eq!((m.pending_count(), m.pending_len()), (Some(5), 1));
    assert!(matches!(feed(&mut m, &km, &named(Key::Backspace), &scope, 1.2).outcome, KeymapOutcome::Pending));
    assert_eq!((m.pending_count(), m.pending_len()), (Some(5), 0));
    assert!(matches!(feed(&mut m, &km, &named(Key::Backspace), &scope, 1.3).outcome, KeymapOutcome::Cancelled));
    assert!(!m.is_pending());
    assert_eq!(m.pending_count(), None);
}
#[test] fn escape_mismatch_and_scope_change_clear_count_and_repeat_does_not_reuse_it() {
    let scope = PendingScope::default();
    let km = Keymap::new().platform(KeyPlatform::Linux).bind("j", "nav.down").bind("g t", "tab.next");
    let cfg = CountConfig::enabled();
    let mut m = ChordMachine::new().with_count_config(cfg);
    feed(&mut m, &km, &plain('5'), &scope, 0.0);
    assert!(matches!(feed(&mut m, &km, &named(Key::Escape), &scope, 0.1).outcome, KeymapOutcome::Cancelled));
    assert_eq!((m.pending_count(), m.is_pending()), (None, false));
    feed(&mut m, &km, &plain('5'), &scope, 0.2);
    feed(&mut m, &km, &plain('g'), &scope, 0.3);
    assert!(matches!(feed(&mut m, &km, &named(Key::Escape), &scope, 0.4).outcome, KeymapOutcome::Cancelled));
    assert_eq!((m.pending_len(), m.pending_count()), (0, None));
    assert_eq!(matched(feed(&mut m, &km, &plain('j'), &scope, 0.5).outcome).count, None);
    feed(&mut m, &km, &plain('5'), &scope, 0.6);
    assert!(matches!(feed(&mut m, &km, &plain('q'), &scope, 0.7).outcome, KeymapOutcome::Cancelled));
    assert_eq!((m.pending_count(), m.is_pending()), (None, false));
    assert_eq!(matched(feed(&mut m, &km, &plain('j'), &scope, 0.8).outcome).count, None);
    let scope_a = PendingScope { focus_gen: 4, modal_top: Some("panel.a".into()), context: KeyContext::new().with_mode("normal"), ..PendingScope::default() };
    let others = [
        PendingScope { focus_gen: 5, ..scope_a.clone() },
        PendingScope { modal_top: Some("panel.b".into()), ..scope_a.clone() },
        PendingScope { context: KeyContext::new().with_mode("insert"), ..scope_a.clone() },
    ];
    for other in others {
        let mut scoped = ChordMachine::new().with_count_config(cfg);
        feed(&mut scoped, &km, &plain('5'), &scope_a, 0.0);
        assert_eq!(scoped.pending_count(), Some(5));
        let (outcome, effects) = effects_vec(feed(&mut scoped, &km, &plain('j'), &other, 0.1));
        let action = matched(outcome);
        assert_eq!((action.action.as_str(), action.count), ("nav.down", None));
        assert!(effects.contains(&ChordEffect::PendingChanged));
        assert_no_flush(&effects);
    }
    let mut rep = ChordMachine::new().with_count_config(cfg);
    feed(&mut rep, &km, &plain('5'), &scope, 0.0);
    assert_eq!(matched(feed_repeat(&mut rep, &km, &plain('j'), false, &scope, 0.1).outcome).count, Some(5));
    let repeated = matched(feed_repeat(&mut rep, &km, &plain('j'), true, &scope, 0.2).outcome);
    assert_eq!((repeated.action.as_str(), repeated.count), ("nav.down", None));
}
#[test] fn count_overflow_and_config_updates_clear_or_clamp_pending_count() {
    let scope = PendingScope::default();
    let long_spec = vec!["g"; MAX_PENDING_STROKES + 2].join(" ");
    let km = Keymap::new().platform(KeyPlatform::Linux).bind(&long_spec, "macro.long");
    let mut m = ChordMachine::new().with_count_config(CountConfig::enabled());
    feed(&mut m, &km, &plain('5'), &scope, 0.0);
    for i in 0..MAX_PENDING_STROKES {
        let step = feed(&mut m, &km, &plain('g'), &scope, i as f64 * 0.01);
        assert!(matches!(step.outcome, KeymapOutcome::Pending));
        assert_eq!((m.pending_len(), m.pending_count()), (i + 1, Some(5)));
    }
    let (outcome, effects) = effects_vec(feed(&mut m, &km, &plain('g'), &scope, 1.0));
    assert!(matches!(outcome, KeymapOutcome::Cancelled));
    assert!(effects.contains(&ChordEffect::PendingChanged));
    assert!(!m.is_pending());
    assert_eq!((m.pending_len(), m.pending_count(), m.pending_scope()), (0, None, None));
    let km2 = Keymap::new().platform(KeyPlatform::Linux).bind("j", "nav.down").bind("g t", "tab.next");
    let cfg = CountConfig::enabled();
    let mut disabled = ChordMachine::new().with_count_config(cfg);
    feed(&mut disabled, &km2, &plain('5'), &scope, 0.0);
    disabled.set_count_config(CountConfig::disabled());
    assert_eq!((disabled.pending_count(), disabled.is_pending()), (None, false));
    disabled.set_count_config(cfg);
    feed(&mut disabled, &km2, &plain('5'), &scope, 0.1);
    feed(&mut disabled, &km2, &plain('g'), &scope, 0.2);
    assert_eq!((disabled.pending_count(), disabled.pending_len()), (Some(5), 1));
    disabled.set_count_config(CountConfig::disabled());
    assert_eq!((disabled.pending_count(), disabled.pending_len(), disabled.is_pending()), (None, 1, true));
    let mut lowered = ChordMachine::new().with_count_config(cfg);
    for ch in "123".chars() { feed(&mut lowered, &km2, &plain(ch), &scope, 0.0); }
    assert_eq!(lowered.pending_count(), Some(123));
    lowered.set_count_config(CountConfig::enabled().with_max(50));
    assert_eq!(lowered.pending_count(), Some(50));
    assert_eq!(lowered.pending_label_on(KeyPlatform::Linux).as_deref(), Some("50"));
}
#[test] fn capture_accepts_character_with_and_without_count() {
    let scope = PendingScope::default();
    let km = capture_km(KeyPlatform::Linux, "m", "mark.set", CaptureSpec::new(CaptureClass::AsciiLower));
    let mut m = ChordMachine::new();
    assert!(matches!(feed(&mut m, &km, &plain('m'), &scope, 0.0).outcome, KeymapOutcome::Pending));
    let cap = m.pending_capture().unwrap();
    assert_eq!((cap.action(), cap.spec().class(), cap.hint(), cap.count()), ("mark.set", CaptureClass::AsciiLower, "<a-z>", None));
    assert_eq!(cap.trigger().to_string(), "m");
    assert_eq!(m.pending_label_on(KeyPlatform::Linux).as_deref(), Some("M <a-z>"));
    assert_eq!(m.pending_state().to_string(), "m <a-z>");
    let mut label = String::from("pending:");
    m.write_pending_label_on(KeyPlatform::Linux, &mut label);
    assert_eq!(label, "pending:M <a-z>");
    let (outcome, effects) = effects_vec(feed(&mut m, &km, &plain('a'), &scope, 0.1));
    assert_no_flush(&effects);
    assert_eq!(matched(outcome), MatchedAction { action: "mark.set".into(), count: None, captured: Some('a'), used_physical_fallback: false });
    assert!(!m.is_pending());
    let mut counted = ChordMachine::new().with_count_config(CountConfig::enabled());
    feed(&mut counted, &km, &plain('2'), &scope, 0.0);
    feed(&mut counted, &km, &plain('m'), &scope, 0.1);
    assert_eq!(counted.pending_count(), Some(2));
    assert_eq!(counted.pending_label_on(KeyPlatform::Linux).as_deref(), Some("2 M <a-z>"));
    let captured = matched(feed(&mut counted, &km, &plain('a'), &scope, 0.2).outcome);
    assert_eq!((captured.action.as_str(), captured.count, captured.captured), ("mark.set", Some(2), Some('a')));
    assert!(!counted.is_pending());
    for spec in [CaptureSpec::new(CaptureClass::AsciiDigit), CaptureSpec::new(CaptureClass::AsciiAlnum)] {
        let digit_km = capture_km(KeyPlatform::Linux, "m", "mark.set", spec);
        let mut dm = ChordMachine::new().with_count_config(CountConfig::enabled());
        feed(&mut dm, &digit_km, &plain('2'), &scope, 0.0);
        feed(&mut dm, &digit_km, &plain('m'), &scope, 0.1);
        let captured = matched(feed(&mut dm, &digit_km, &plain('5'), &scope, 0.2).outcome);
        assert_eq!((captured.action.as_str(), captured.count, captured.captured), ("mark.set", Some(2), Some('5')));
    }
}
#[test] fn capture_escape_and_invalid_keys_cancel_and_clear_count() {
    let scope = PendingScope::default();
    let km = Keymap::new().platform(KeyPlatform::Linux)
        .with_binding(KeyBinding::new(seq("m"), "mark.set").capture(CaptureClass::AsciiLower))
        .bind("a", "text.a").bind("5", "nav.line_start");
    let mut m = ChordMachine::new().with_count_config(CountConfig::enabled());
    feed(&mut m, &km, &plain('2'), &scope, 0.0);
    feed(&mut m, &km, &plain('m'), &scope, 0.1);
    assert_eq!(m.pending_count(), Some(2));
    assert!(matches!(feed(&mut m, &km, &named(Key::Escape), &scope, 0.2).outcome, KeymapOutcome::Cancelled));
    assert!(!m.is_pending());
    assert_eq!(m.pending_count(), None);
    let after = matched(feed(&mut m, &km, &plain('a'), &scope, 0.3).outcome);
    assert_eq!((after.action.as_str(), after.captured, after.count), ("text.a", None, None));
    let invalids = [
        plain('5'), shift_text("A"), named(Key::Enter), named(Key::Tab),
        ev(Key::Text("a".into()), Mods::CTRL), ev(Key::Command('a'), Mods::CTRL), text("ab"),
    ];
    for invalid in invalids {
        let mut machine = ChordMachine::new().with_count_config(CountConfig::enabled());
        feed(&mut machine, &km, &plain('2'), &scope, 0.0);
        assert!(matches!(feed(&mut machine, &km, &plain('m'), &scope, 0.1).outcome, KeymapOutcome::Pending));
        assert!(machine.pending_capture().is_some());
        let step = feed(&mut machine, &km, &invalid, &scope, 0.2);
        assert!(matches!(step.outcome, KeymapOutcome::Cancelled), "invalid {invalid:?}: {:?}", step.outcome);
        assert!(!machine.is_pending());
        assert_eq!(machine.pending_count(), None);
        assert!(machine.pending_capture().is_none());
        let normal = matched(feed(&mut machine, &km, &plain('a'), &scope, 0.3).outcome);
        assert_eq!((normal.action.as_str(), normal.count, normal.captured), ("text.a", None, None));
    }
}
#[test] fn capture_ignores_modifiers_locks_dead_keys_and_repeats() {
    let scope = PendingScope::default();
    let km = capture_km(KeyPlatform::Linux, "m", "mark.set", CaptureSpec::new(CaptureClass::AsciiAlpha));
    let mut m = ChordMachine::new();
    feed(&mut m, &km, &plain('m'), &scope, 0.0);
    assert!(m.pending_capture().is_some());
    let ignored = [
        named(Key::Modifier { modifier: Modifier::ShiftLeft, pressed: true }),
        named(Key::CapsLock), named(Key::NumLock), named(Key::ScrollLock), named(Key::Dead('^')),
    ];
    for e in ignored {
        let step = feed(&mut m, &km, &e, &scope, 0.1);
        assert!(matches!(step.outcome, KeymapOutcome::Ignored), "{e:?}: {:?}", step.outcome);
        assert!(m.pending_capture().is_some());
    }
    assert!(matches!(feed_repeat(&mut m, &km, &plain('a'), true, &scope, 0.2).outcome, KeymapOutcome::Ignored));
    assert!(m.pending_capture().is_some());
    let upper = matched(feed(&mut m, &km, &shift_text("A"), &scope, 0.3).outcome);
    assert_eq!((upper.action.as_str(), upper.count, upper.captured), ("mark.set", None, Some('A')));
    assert!(!m.is_pending());
}
#[test] fn capture_backspace_pops_capture_or_restores_chord_and_count() {
    let scope = PendingScope::default();
    let km = capture_km(KeyPlatform::Linux, "m", "mark.set", CaptureSpec::new(CaptureClass::AsciiLower));
    let mut m = ChordMachine::new();
    feed(&mut m, &km, &plain('m'), &scope, 0.0);
    assert!(matches!(feed(&mut m, &km, &named(Key::Backspace), &scope, 0.1).outcome, KeymapOutcome::Cancelled));
    assert!(!m.is_pending() && m.pending_capture().is_none());
    let mut counted = ChordMachine::new().with_count_config(CountConfig::enabled());
    feed(&mut counted, &km, &plain('2'), &scope, 0.0);
    feed(&mut counted, &km, &plain('m'), &scope, 0.1);
    assert!(matches!(feed(&mut counted, &km, &named(Key::Backspace), &scope, 0.2).outcome, KeymapOutcome::Pending));
    assert_eq!((counted.pending_capture().is_some(), counted.pending_count(), counted.pending_len()), (false, Some(2), 0));
    let chain_km = Keymap::new().platform(KeyPlatform::Linux).bind("g t", "tab.next")
        .with_binding(KeyBinding::new(seq("g m"), "mark.set").capture(CaptureClass::AsciiLower));
    let mut chain = ChordMachine::new();
    feed(&mut chain, &chain_km, &plain('g'), &scope, 1.0);
    let old_attempt = chain.pending_attempt().unwrap();
    feed(&mut chain, &chain_km, &plain('m'), &scope, 1.1);
    assert_eq!((chain.pending_capture().unwrap().trigger().to_string().as_str(), chain.pending_attempt()), ("g m", None));
    assert!(matches!(feed(&mut chain, &chain_km, &named(Key::Backspace), &scope, 1.2).outcome, KeymapOutcome::Pending));
    assert!(chain.pending_capture().is_none());
    assert_eq!(chain.pending_len(), 1);
    assert_eq!(chain.pending_sequence().unwrap().to_string(), "g");
    assert_ne!(old_attempt, chain.pending_attempt().unwrap());
    assert_close(chain.pending_deadline().unwrap(), 2.2);
    assert_eq!(matched(feed(&mut chain, &chain_km, &plain('t'), &scope, 1.3).outcome).action, "tab.next");
    let mut counted_chain = ChordMachine::new().with_count_config(CountConfig::enabled());
    feed(&mut counted_chain, &chain_km, &plain('2'), &scope, 2.0);
    feed(&mut counted_chain, &chain_km, &plain('g'), &scope, 2.1);
    feed(&mut counted_chain, &chain_km, &plain('m'), &scope, 2.2);
    assert_eq!(counted_chain.pending_label_on(KeyPlatform::Linux).as_deref(), Some("2 G M <a-z>"));
    assert!(matches!(feed(&mut counted_chain, &chain_km, &named(Key::Backspace), &scope, 2.3).outcome, KeymapOutcome::Pending));
    assert_eq!((counted_chain.pending_count(), counted_chain.pending_len()), (Some(2), 1));
    assert_eq!(counted_chain.pending_sequence().unwrap().to_string(), "g");
    let next = matched(feed(&mut counted_chain, &chain_km, &plain('t'), &scope, 2.4).outcome);
    assert_eq!((next.action.as_str(), next.count), ("tab.next", Some(2)));
}
#[test] fn capture_spec_classes_helpers_and_equality() {
    for ch in ['a', 'm', 'z'] { assert!(CaptureClass::AsciiLower.matches(ch)); }
    for ch in ['A', 'Z', '0', 'é'] { assert!(!CaptureClass::AsciiLower.matches(ch)); }
    for ch in ['A', 'M', 'Z'] { assert!(CaptureClass::AsciiUpper.matches(ch)); }
    for ch in ['a', 'z', '9'] { assert!(!CaptureClass::AsciiUpper.matches(ch)); }
    for ch in ['0', '5', '9'] { assert!(CaptureClass::AsciiDigit.matches(ch)); }
    assert!(!CaptureClass::AsciiDigit.matches('a'));
    assert!(CaptureClass::AsciiAlpha.matches('a') && CaptureClass::AsciiAlpha.matches('Z') && !CaptureClass::AsciiAlpha.matches('5'));
    assert!(CaptureClass::AsciiAlnum.matches('a') && CaptureClass::AsciiAlnum.matches('Z') && CaptureClass::AsciiAlnum.matches('7') && !CaptureClass::AsciiAlnum.matches('!'));
    assert!(!CaptureClass::AsciiGraphic.matches(' ') && CaptureClass::AsciiGraphic.matches('!') && CaptureClass::AsciiGraphic.matches('~') && !CaptureClass::AsciiGraphic.matches('é'));
    assert!(CaptureClass::Printable.matches(' ') && CaptureClass::Printable.matches('é') && CaptureClass::Printable.matches('中'));
    for bad in ['\n', '\0', '\u{7f}', '\u{9f}'] { assert!(!CaptureClass::Printable.matches(bad)); }
    assert!(!CaptureClass::None.matches('a'));
    let hints = [(CaptureClass::None, "<key>"), (CaptureClass::AsciiLower, "<a-z>"), (CaptureClass::AsciiUpper, "<A-Z>"), (CaptureClass::AsciiDigit, "<0-9>"), (CaptureClass::AsciiAlpha, "<a-zA-Z>"), (CaptureClass::AsciiAlnum, "<a-zA-Z0-9>"), (CaptureClass::AsciiGraphic, "<graph>"), (CaptureClass::Printable, "<char>")];
    for (class, hint) in hints { assert_eq!(class.hint(), hint); }
    let one_of = CaptureSpec::one_of("'`");
    assert!(one_of.matches('\'') && one_of.matches('`') && !one_of.matches('a'));
    assert_eq!((one_of.class(), one_of.extra(), one_of.hint(), one_of.to_string().as_str()), (CaptureClass::None, &['\'', '`'][..], "<key>", "<key>"));
    assert_eq!(CaptureSpec::one_of("ba"), CaptureSpec::one_of("aab"));
    assert_eq!(CaptureSpec::one_of("ba").extra(), &['a', 'b']);
    let unique: HashSet<CaptureSpec> = [CaptureSpec::one_of("ba"), CaptureSpec::one_of("aab")].into_iter().collect();
    assert_eq!(unique.len(), 1);
    let mut lower = CaptureSpec::from(CaptureClass::AsciiLower).with_extra("'`");
    assert!(lower.matches('a') && lower.matches('\'') && lower.matches('`') && !lower.matches('A'));
    assert_eq!((lower.extra(), lower.hint()), (&['\'', '`'][..], "<a-z>"));
    lower = lower.with_hint("<mark>");
    assert_eq!((lower.hint(), lower.to_string().as_str()), ("<mark>", "<mark>"));
    assert_eq!(CaptureSpec::new(CaptureClass::AsciiDigit).with_hint("  <d>  ").hint(), "<d>");
    assert_eq!(CaptureSpec::new(CaptureClass::AsciiDigit).with_hint("   ").hint(), "<0-9>");
    let from_class: CaptureSpec = CaptureClass::AsciiAlpha.into();
    assert_eq!(from_class.to_string(), "<a-zA-Z>");
    assert!(CaptureSpec::new(CaptureClass::None).is_empty() && CaptureSpec::one_of("").is_empty());
    assert!(!CaptureSpec::one_of("a").is_empty() && !CaptureSpec::new(CaptureClass::AsciiLower).is_empty() && !CaptureSpec::new(CaptureClass::None).with_extra("x").is_empty());
}
#[test] fn capture_altgr_and_mac_option_text_rules() {
    let scope = PendingScope::default();
    let graphic = CaptureSpec::new(CaptureClass::AsciiGraphic);
    let linux_km = capture_km(KeyPlatform::Linux, "m", "mark.set", graphic.clone());
    for (e, state, expected) in [
        (ev(Key::Text("@".into()), Mods::NONE), KeyModifierState::default().with_alt_graph(true), '@'),
        (ev(Key::Text("{".into()), Mods::ALT), KeyModifierState::default().with_alt_graph(true), '{'),
    ] {
        let mut m = ChordMachine::new();
        feed(&mut m, &linux_km, &plain('m'), &scope, 0.0);
        let action = matched(feed_state(&mut m, &linux_km, &e, state, false, &scope, 0.1).outcome);
        assert_eq!((action.action.as_str(), action.captured), ("mark.set", Some(expected)));
    }
    let windows_km = capture_km(KeyPlatform::Windows, "m", "mark.set", graphic.clone());
    let mut win = ChordMachine::new();
    feed(&mut win, &windows_km, &plain('m'), &scope, 0.0);
    let win_ev = ev(Key::Text("@".into()), Mods::CTRL | Mods::ALT | Mods::CMD);
    assert_eq!(matched(feed(&mut win, &windows_km, &win_ev, &scope, 0.1).outcome).captured, Some('@'));
    let mac_km = capture_km(KeyPlatform::Mac, "m", "mark.set", graphic);
    let mut mac = ChordMachine::new();
    feed(&mut mac, &mac_km, &plain('m'), &scope, 0.0);
    assert_eq!(matched(feed(&mut mac, &mac_km, &ev(Key::Text("{".into()), Mods::ALT), &scope, 0.1).outcome).captured, Some('{'));
    let print_km = capture_km(KeyPlatform::Mac, "m", "mark.set", CaptureSpec::new(CaptureClass::Printable));
    let mut print_mac = ChordMachine::new();
    feed(&mut print_mac, &print_km, &plain('m'), &scope, 0.0);
    assert_eq!(matched(feed(&mut print_mac, &print_km, &ev(Key::Text("é".into()), Mods::ALT), &scope, 0.1).outcome).captured, Some('é'));
    let print_linux = capture_km(KeyPlatform::Linux, "m", "mark.set", CaptureSpec::new(CaptureClass::Printable));
    for mods in [Mods::CTRL, Mods::CMD, Mods::ALT] {
        let mut rejected = ChordMachine::new();
        feed(&mut rejected, &print_linux, &plain('m'), &scope, 0.0);
        let step = feed(&mut rejected, &print_linux, &ev(Key::Text("a".into()), mods), &scope, 0.1);
        assert!(matches!(step.outcome, KeymapOutcome::Cancelled), "mods={mods:?}: {:?}", step.outcome);
        assert!(!rejected.is_pending());
    }
}
#[test] fn capture_unbind_replace_and_continuations_preserve_specs() {
    let unbind = KeyBinding::unbind(seq("m")).capture(CaptureClass::AsciiLower);
    assert_eq!(unbind.capture_spec(), None);
    assert!(unbind.action().is_none());
    let spec = CaptureSpec::new(CaptureClass::AsciiLower);
    let mut km = Keymap::new().platform(KeyPlatform::Linux)
        .with_binding(KeyBinding::new(seq("m"), "mark.set").capture(spec.clone()));
    km.replace_action_bindings("mark.set", KeyBindings::new("n"));
    let rebound: Vec<_> = km.bindings_for_action("mark.set").collect();
    assert_eq!(rebound.len(), 1);
    assert_eq!(rebound[0].capture_spec(), Some(&spec));
    assert_eq!(rebound[0].sequence().to_string(), "n");
    let scope = PendingScope::default();
    let mut machine = ChordMachine::new();
    assert!(matches!(feed(&mut machine, &km, &plain('n'), &scope, 0.0).outcome, KeymapOutcome::Pending));
    assert_eq!(machine.pending_capture().unwrap().spec(), &spec);
    let done = matched(feed(&mut machine, &km, &plain('q'), &scope, 0.1).outcome);
    assert_eq!((done.action.as_str(), done.captured), ("mark.set", Some('q')));
    let chain_km = Keymap::new().platform(KeyPlatform::Linux).bind("g t", "tab.next")
        .with_binding(KeyBinding::new(seq("g m"), "mark.set").capture(spec));
    let ctx = KeyContext::new();
    let g = Chord::parse("g").unwrap();
    let conts = chain_km.continuations(&[g], &ctx);
    let m_cont = conts.iter().find(|c| c.chord.same_keys(&Chord::parse("m").unwrap(), KeyPlatform::Linux)).unwrap();
    assert_eq!((m_cont.action, m_cont.has_more), (Some("mark.set"), true));
    let t_cont = conts.iter().find(|c| c.chord.same_keys(&Chord::parse("t").unwrap(), KeyPlatform::Linux)).unwrap();
    assert_eq!((t_cont.action, t_cont.has_more), (Some("tab.next"), false));
    let mut m = ChordMachine::new();
    feed(&mut m, &chain_km, &plain('g'), &scope, 0.0);
    assert!(!chain_km.pending_continuations(&m, &ctx).is_empty());
    feed(&mut m, &chain_km, &plain('m'), &scope, 0.1);
    assert!(m.pending_capture().is_some());
    assert!(chain_km.pending_continuations(&m, &ctx).is_empty());
}
#[test] fn capture_conflict_detection_distinguishes_specs() {
    let lower = CaptureSpec::new(CaptureClass::AsciiLower);
    let alpha = CaptureSpec::new(CaptureClass::AsciiAlpha);
    let prefix_km = Keymap::new().platform(KeyPlatform::Linux)
        .with_binding(KeyBinding::new(seq("m"), "mark.set").capture(lower.clone()))
        .bind("m a", "mark.append");
    let conflicts = prefix_km.detect_conflicts_by_mode_on(KeyPlatform::Linux);
    assert_eq!(conflicts.len(), 1);
    assert_eq!((conflicts[0].first, conflicts[0].second, conflicts[0].kind), (0, 1, KeyConflictKind::PrefixOfSecond));
    let vs_plain = Keymap::new().platform(KeyPlatform::Linux)
        .with_binding(KeyBinding::new(seq("m"), "mark.set").capture(lower.clone()))
        .with_binding(KeyBinding::new(seq("m"), "mark.set"));
    let c = vs_plain.detect_conflicts_by_mode_on(KeyPlatform::Linux);
    assert_eq!((c.len(), c[0].kind), (1, KeyConflictKind::Exact));
    let vs_alpha = Keymap::new().platform(KeyPlatform::Linux)
        .with_binding(KeyBinding::new(seq("m"), "mark.set").capture(lower.clone()))
        .with_binding(KeyBinding::new(seq("m"), "mark.set").capture(alpha));
    let c = vs_alpha.detect_conflicts_by_mode_on(KeyPlatform::Linux);
    assert_eq!((c.len(), c[0].kind), (1, KeyConflictKind::Exact));
    let alias_km = Keymap::new().platform(KeyPlatform::Linux)
        .with_binding(KeyBinding::new(seq("m"), "mark.set").capture(lower.clone()))
        .with_binding(KeyBinding::new(seq("m"), "mark.set").capture(lower));
    assert!(alias_km.detect_conflicts_by_mode_on(KeyPlatform::Linux).is_empty());
}
#[test] fn capture_ambiguous_prefix_completes_longer_or_enters_capture_on_timeout() {
    let scope = PendingScope::default();
    let km = Keymap::new().platform(KeyPlatform::Linux)
        .timeout_policy(ChordTimeoutPolicy::split(DEFAULT_AMBIGUOUS_TIMEOUT_SECS))
        .with_binding(KeyBinding::new(seq("m"), "mark.set").capture(CaptureClass::AsciiLower))
        .bind("m m", "macro.run");
    let mut quick = ChordMachine::new();
    feed(&mut quick, &km, &plain('m'), &scope, 10.0);
    assert!(quick.pending_capture().is_none());
    assert_eq!(quick.pending_len(), 1);
    assert_close(quick.pending_deadline().unwrap(), 10.0 + DEFAULT_AMBIGUOUS_TIMEOUT_SECS);
    let action = matched(feed(&mut quick, &km, &plain('m'), &scope, 10.2).outcome);
    assert_eq!((action.action.as_str(), action.count), ("macro.run", None));
    assert!(!quick.is_pending());
    let mut slow = ChordMachine::new();
    feed(&mut slow, &km, &plain('m'), &scope, 10.0);
    let attempt = slow.pending_attempt().unwrap();
    let (outcome, effects) = effects_vec(slow.poll_timeout(&km, attempt, 10.4, &scope, &[], MatchOptions::default()));
    assert!(matches!(outcome, KeymapOutcome::Pending));
    assert_no_flush(&effects);
    let cap = slow.pending_capture().unwrap();
    assert_eq!((cap.action(), cap.spec(), cap.trigger().to_string().as_str()), ("mark.set", &CaptureSpec::new(CaptureClass::AsciiLower), "m"));
    assert_eq!(slow.pending_label_on(KeyPlatform::Linux).as_deref(), Some("M <a-z>"));
    let action = matched(feed(&mut slow, &km, &plain('a'), &scope, 10.5).outcome);
    assert_eq!((action.action.as_str(), action.count, action.captured), ("mark.set", None, Some('a')));
}
#[test] fn timeout_policy_sanitizes_values_and_is_reflexive() {
    let defaults = ChordTimeoutPolicy::new(f64::NAN, f64::NEG_INFINITY);
    assert_close(defaults.prefix_timeout_secs(), DEFAULT_CHORD_TIMEOUT_SECS);
    assert_close(defaults.ambiguous_timeout_secs(), DEFAULT_AMBIGUOUS_TIMEOUT_SECS);
    let defaults_copy = defaults;
    assert_eq!(defaults, defaults_copy);
    assert_eq!(ChordTimeoutPolicy::default(), ChordTimeoutPolicy::uniform(DEFAULT_CHORD_TIMEOUT_SECS));
    for bad in [f64::NAN, f64::NEG_INFINITY, 0.0, -0.0, -5.0] {
        let p = ChordTimeoutPolicy::new(bad, bad);
        assert_close(p.prefix_timeout_secs(), DEFAULT_CHORD_TIMEOUT_SECS);
        assert_close(p.ambiguous_timeout_secs(), DEFAULT_AMBIGUOUS_TIMEOUT_SECS);
        assert_eq!((p.timeout_for(true), p.timeout_for(false)), (p.ambiguous_timeout_secs(), p.prefix_timeout_secs()));
        let p_copy = p;
        assert_eq!(p, p_copy);
        let u = ChordTimeoutPolicy::uniform(bad);
        assert_close(u.prefix_timeout_secs(), DEFAULT_CHORD_TIMEOUT_SECS);
        assert_close(u.ambiguous_timeout_secs(), DEFAULT_CHORD_TIMEOUT_SECS);
        let u_copy = u;
        assert_eq!(u, u_copy);
        let s = ChordTimeoutPolicy::split(bad);
        assert!(s.prefix_timeout_secs().is_infinite() && s.prefix_timeout_secs().is_sign_positive());
        assert_close(s.ambiguous_timeout_secs(), DEFAULT_AMBIGUOUS_TIMEOUT_SECS);
        let s_copy = s;
        assert_eq!(s, s_copy);
    }
    let inf = ChordTimeoutPolicy::new(f64::INFINITY, f64::INFINITY);
    assert!(inf.prefix_timeout_secs().is_infinite() && inf.prefix_timeout_secs().is_sign_positive());
    assert!(inf.ambiguous_timeout_secs().is_infinite() && inf.ambiguous_timeout_secs().is_sign_positive());
    assert_eq!(ChordTimeoutPolicy::uniform(f64::INFINITY).timeout_for(true), f64::INFINITY);
    assert_eq!(ChordTimeoutPolicy::split(DEFAULT_AMBIGUOUS_TIMEOUT_SECS).prefix_timeout_secs(), f64::INFINITY);
    let timed = ChordTimeoutPolicy::split(0.4).with_prefix_timeout(Duration::from_millis(250)).with_ambiguous_timeout(Duration::from_millis(750));
    assert_close(timed.prefix_timeout_secs(), 0.25);
    assert_close(timed.ambiguous_timeout_secs(), 0.75);
    let secs = ChordTimeoutPolicy::uniform(1.0).with_prefix_timeout_secs(0.0).with_ambiguous_timeout_secs(f64::NAN);
    assert_close(secs.prefix_timeout_secs(), DEFAULT_CHORD_TIMEOUT_SECS);
    assert_close(secs.ambiguous_timeout_secs(), DEFAULT_AMBIGUOUS_TIMEOUT_SECS);
}
#[test] fn split_policy_prefix_only_has_no_deadline() {
    let scope = PendingScope::default();
    let km = Keymap::new().platform(KeyPlatform::Linux)
        .timeout_policy(ChordTimeoutPolicy::split(DEFAULT_AMBIGUOUS_TIMEOUT_SECS))
        .bind("g g", "tab.next");
    let mut m = ChordMachine::new();
    let (outcome, effects) = effects_vec(feed(&mut m, &km, &plain('g'), &scope, 1.0));
    assert!(matches!(outcome, KeymapOutcome::Pending));
    assert_no_flush(&effects);
    assert!(!effects.iter().any(|e| matches!(e, ChordEffect::WakeAt(_))), "{effects:?}");
    assert_eq!((m.pending_deadline(), m.pending_len()), (None, 1));
    let attempt = m.pending_attempt().unwrap();
    let (outcome, effects) = effects_vec(m.poll_timeout(&km, attempt, 1_000_000.0, &scope, &[], MatchOptions::default()));
    assert!(matches!(outcome, KeymapOutcome::Ignored));
    assert_no_flush(&effects);
    assert_eq!((m.pending_len(), m.pending_deadline()), (1, None));
}
#[test] fn split_policy_ambiguous_timeout_fires_exact_and_stale_timer_is_ignored() {
    let scope = PendingScope::default();
    let km = Keymap::new().platform(KeyPlatform::Linux)
        .timeout_policy(ChordTimeoutPolicy::split(DEFAULT_AMBIGUOUS_TIMEOUT_SECS))
        .bind("g", "g.single").bind("g g", "g.double");
    let mut m = ChordMachine::new();
    let (outcome, effects) = effects_vec(feed(&mut m, &km, &plain('g'), &scope, 10.0));
    assert!(matches!(outcome, KeymapOutcome::Pending));
    assert!(has_wake(&effects, 10.4), "{effects:?}");
    assert_close(m.pending_deadline().unwrap(), 10.4);
    let attempt = m.pending_attempt().unwrap();
    assert!(matches!(m.poll_timeout(&km, attempt, 10.39, &scope, &[], MatchOptions::default()).outcome, KeymapOutcome::Ignored));
    assert!(m.is_pending());
    let (outcome, effects) = effects_vec(m.poll_timeout(&km, attempt, 10.4, &scope, &[], MatchOptions::default()));
    assert_no_flush(&effects);
    let action = matched(outcome);
    assert_eq!((action.action.as_str(), action.count), ("g.single", None));
    assert!(!m.is_pending());
    let mut counted = ChordMachine::new().with_count_config(CountConfig::enabled());
    feed(&mut counted, &km, &plain('5'), &scope, 10.0);
    feed(&mut counted, &km, &plain('g'), &scope, 10.0);
    let attempt = counted.pending_attempt().unwrap();
    let action = matched(counted.poll_timeout(&km, attempt, 10.4, &scope, &[], MatchOptions::default()).outcome);
    assert_eq!((action.action.as_str(), action.count), ("g.single", Some(5)));
    let mut fast = ChordMachine::new();
    feed(&mut fast, &km, &plain('g'), &scope, 10.0);
    let stale = fast.pending_attempt().unwrap();
    let double = matched(feed(&mut fast, &km, &plain('g'), &scope, 10.2).outcome);
    assert_eq!((double.action.as_str(), double.count), ("g.double", None));
    assert!(!fast.is_pending());
    let (outcome, effects) = effects_vec(fast.poll_timeout(&km, stale, 10.5, &scope, &[], MatchOptions::default()));
    assert!(matches!(outcome, KeymapOutcome::Ignored));
    assert_no_flush(&effects);
    assert!(!fast.is_pending());
}
#[test] fn split_policy_propagates_and_restores_deadlines_across_strokes() {
    let scope = PendingScope::default();
    let km = Keymap::new().platform(KeyPlatform::Linux)
        .timeout_policy(ChordTimeoutPolicy::split(DEFAULT_AMBIGUOUS_TIMEOUT_SECS))
        .bind("g", "g.single").bind("g c w", "macro.triple");
    let mut m = ChordMachine::new();
    feed(&mut m, &km, &plain('g'), &scope, 10.0);
    assert_close(m.pending_deadline().unwrap(), 10.4);
    let (outcome, effects) = effects_vec(feed(&mut m, &km, &plain('c'), &scope, 10.1));
    assert!(matches!(outcome, KeymapOutcome::Pending));
    assert_no_flush(&effects);
    assert!(!effects.iter().any(|e| matches!(e, ChordEffect::WakeAt(_))), "{effects:?}");
    assert_eq!((m.pending_deadline(), m.pending_len()), (None, 2));
    let before = m.pending_attempt().unwrap();
    let (outcome, effects) = effects_vec(feed(&mut m, &km, &named(Key::Backspace), &scope, 10.2));
    assert!(matches!(outcome, KeymapOutcome::Pending));
    assert!(has_wake(&effects, 10.6), "{effects:?}");
    assert_close(m.pending_deadline().unwrap(), 10.6);
    assert_eq!(m.pending_len(), 1);
    assert_eq!(m.pending_sequence().unwrap().to_string(), "g");
    assert_ne!(before, m.pending_attempt().unwrap());
}
#[test] fn timeout_policy_scope_mismatch_cancels_and_mismatch_flushes_exact() {
    let scope = PendingScope::default();
    let other = PendingScope { focus_gen: 99, ..PendingScope::default() };
    let km = Keymap::new().platform(KeyPlatform::Linux)
        .timeout_policy(ChordTimeoutPolicy::split(DEFAULT_AMBIGUOUS_TIMEOUT_SECS))
        .bind("g", "g.single").bind("g g", "g.double");
    let mut mismatched = ChordMachine::new();
    feed(&mut mismatched, &km, &plain('g'), &scope, 10.0);
    let attempt = mismatched.pending_attempt().unwrap();
    let (outcome, effects) = effects_vec(mismatched.poll_timeout(&km, attempt, 10.5, &other, &[], MatchOptions::default()));
    assert!(matches!(outcome, KeymapOutcome::Cancelled));
    assert_no_flush(&effects);
    assert!(effects.contains(&ChordEffect::PendingChanged));
    assert!(!mismatched.is_pending());
    assert_eq!(mismatched.pending_count(), None);
    let mut flushing = ChordMachine::new().with_count_config(CountConfig::enabled());
    feed(&mut flushing, &km, &plain('5'), &scope, 10.0);
    feed(&mut flushing, &km, &plain('g'), &scope, 10.0);
    assert_eq!(flushing.pending_count(), Some(5));
    let (outcome, effects) = effects_vec(feed(&mut flushing, &km, &plain('x'), &scope, 10.1));
    assert_no_flush(&effects);
    assert!(effects.contains(&ChordEffect::PendingChanged));
    match outcome {
        KeymapOutcome::Flushed { keys, exact_len, exact_match, count } => {
            assert_eq!(keys.len(), 1);
            assert_eq!(keys[0].chord.to_string(), "g");
            assert_eq!((exact_len, count), (Some(1), Some(5)));
            assert_eq!(exact_match.action(), Some("g.single"));
            if let Some(inner_count) = exact_match.count() { assert_eq!(inner_count, Some(5)); }
        }
        other => panic!("expected Flushed, got {other:?}"),
    }
    assert!(!flushing.is_pending());
}
#[test] fn chord_timeout_resets_policy_and_machine_policy_overrides_keymap() {
    let scope = PendingScope::default();
    let km = Keymap::new().platform(KeyPlatform::Linux)
        .bind("g", "g.single").bind("g g", "g.double")
        .timeout_policy(ChordTimeoutPolicy::split(DEFAULT_AMBIGUOUS_TIMEOUT_SECS))
        .chord_timeout(Duration::from_millis(250));
    let policy = km.chord_timeout_policy();
    assert_close(policy.prefix_timeout_secs(), 0.25);
    assert_close(policy.ambiguous_timeout_secs(), 0.25);
    assert_close(km.timeout_secs_for(false), 0.25);
    assert_close(km.timeout_secs_for(true), 0.25);
    let mut reset_machine = ChordMachine::new();
    let (_, effects) = effects_vec(feed(&mut reset_machine, &km, &plain('g'), &scope, 10.0));
    assert!(has_wake(&effects, 10.25), "{effects:?}");
    assert_close(reset_machine.pending_deadline().unwrap(), 10.25);
    let mut zero_reset = Keymap::new().platform(KeyPlatform::Linux).bind("g", "g.single").bind("g g", "g.double").timeout_policy(ChordTimeoutPolicy::split(0.1));
    zero_reset.set_chord_timeout(Duration::ZERO);
    assert_close(zero_reset.timeout_secs_for(false), DEFAULT_CHORD_TIMEOUT_SECS);
    assert_close(zero_reset.timeout_secs_for(true), DEFAULT_CHORD_TIMEOUT_SECS);
    let override_policy = ChordTimeoutPolicy::split(0.2);
    let mut overridden = ChordMachine::new().with_timeout_policy(override_policy);
    assert_eq!(overridden.timeout_policy(), Some(override_policy));
    let (_, effects) = effects_vec(feed(&mut overridden, &km, &plain('g'), &scope, 10.0));
    assert!(has_wake(&effects, 10.2), "{effects:?}");
    assert_close(overridden.pending_deadline().unwrap(), 10.2);
    let mut fallback = ChordMachine::new();
    assert_eq!(fallback.timeout_policy(), None);
    let (_, effects) = effects_vec(feed(&mut fallback, &km, &plain('g'), &scope, 10.0));
    assert!(has_wake(&effects, 10.25), "{effects:?}");
    assert_eq!(fallback.timeout_policy(), None);
}
fn rand64(state: &mut u64) -> u64 {
    let mut x = *state;
    x ^= x << 13; x ^= x >> 7; x ^= x << 17;
    *state = x; x
}
fn random_mod_state(r: u64) -> KeyModifierState {
    let mut s = KeyModifierState::default();
    if r & 1 != 0 { s = s.with_alt_graph(true); }
    if r & 2 != 0 { s = s.with_hyper(true); }
    if r & 4 != 0 { s = s.with_xkb_meta(true); }
    if r & 8 != 0 { s = s.with_caps_lock(true); }
    if r & 16 != 0 { s = s.with_num_lock(true); }
    if r & 32 != 0 { s = s.with_scroll_lock(true); }
    s
}
fn random_key_event(r: u64) -> KeyEvent {
    let mods = Mods { shift: r & 0x100 != 0, ctrl: r & 0x200 != 0, alt: r & 0x400 != 0, cmd: r & 0x800 != 0, logo: r & 0x1000 != 0 };
    match r % 26 {
        0..=5 => { let digits = ['0', '1', '5', '9', '2', '0']; plain(digits[(r % 6) as usize]) }
        6..=10 => { let letters = ['j', 'k', 'g', 't', 'm', 'd', 'x', 'a', 'q', 'n']; ev(Key::Text(letters[(r % 10) as usize].to_string()), mods) }
        11 => shift_text("G"), 12 => shift_text("5"), 13 => named(Key::Escape), 14 => named(Key::Backspace),
        15 => ev(Key::Backspace, Mods::SHIFT), 16 => named(Key::Tab), 17 => named(Key::Enter),
        18 => ev(Key::Command('a'), Mods::CTRL), 19 => named(Key::Dead('^')),
        20 => named(Key::Modifier { modifier: Modifier::ShiftLeft, pressed: true }),
        21 => named(Key::CapsLock), 22 => named(Key::NumLock), 23 => named(Key::ScrollLock),
        24 => text("ab"), _ => ev(Key::Text("é".into()), mods),
    }
}
fn assert_modal_invariants(machine: &ChordMachine, keymap: &Keymap, cfg: CountConfig, context: &KeyContext) {
    let left = machine;
    let right = machine;
    assert!(left == right, "ChordMachine PartialEq must be reflexive");
    assert!(machine.pending_len() <= MAX_PENDING_STROKES);
    assert!(machine.pending_count().is_none_or(|c| c <= cfg.max()), "count {:?} > {}", machine.pending_count(), cfg.max());
    assert_eq!(machine.is_pending(), !machine.pending_state().is_idle());
    assert_eq!(machine.pending_label_on(KeyPlatform::Linux).is_some(), machine.is_pending());
    if machine.pending_capture().is_some() {
        assert_eq!(machine.pending_len(), 0);
        assert!(machine.pending_deadline().is_none());
        assert!(keymap.pending_continuations(machine, context).is_empty());
    }
    if !machine.is_pending() {
        assert!(machine.pending_count().is_none());
        assert!(machine.pending_capture().is_none());
        assert!(machine.pending_scope().is_none());
        assert!(machine.pending_deadline().is_none());
        assert!(machine.pending_attempt().is_none());
    }
}
#[test] fn fuzz_invariants_hold_across_mixed_modal_steps() {
    let cfg = CountConfig::enabled().with_max(99).with_zero_starts_count(true);
    let keymap = Keymap::new().platform(KeyPlatform::Linux)
        .timeout_policy(ChordTimeoutPolicy::split(DEFAULT_AMBIGUOUS_TIMEOUT_SECS))
        .bind("j", "nav.down").bind("k", "nav.up").bind("5", "nav.line_start").bind("0", "nav.line_start")
        .bind("g", "nav.top").bind("g g", "nav.bottom").bind("g t", "tab.next").bind("g 0", "tab.first")
        .with_binding(KeyBinding::new(seq("m"), "mark.set").capture(CaptureClass::AsciiLower))
        .with_binding(KeyBinding::new(seq("d"), "mark.delete").capture(CaptureClass::AsciiAlnum))
        .with_binding(KeyBinding::new(seq("g m"), "mark.smart").capture(CaptureClass::Printable));
    let scopes = [
        PendingScope { focus_gen: 1, ..PendingScope::default() },
        PendingScope { focus_gen: 1, modal_top: Some("modal.sheet".into()), context: KeyContext::new().with_mode("normal"), ..PendingScope::default() },
        PendingScope { focus_gen: 2, focus_path: Some("root/editor".into()), context: KeyContext::new().with_mode("insert"), ..PendingScope::default() },
    ];
    let mut machine = ChordMachine::new().with_count_config(cfg);
    let mut rng = 0x1234_5678_9ABC_DEF1u64;
    let mut last_attempt: Option<Attempt> = None;
    for _ in 0..2_000 {
        let choice = rand64(&mut rng);
        let scope = &scopes[(rand64(&mut rng) % scopes.len() as u64) as usize];
        let now = match rand64(&mut rng) % 12 {
            0 => f64::NAN, 1 => f64::INFINITY, 2 => f64::NEG_INFINITY, 3 => 0.0,
            4 => -((rand64(&mut rng) % 1_000) as f64), 5 => f64::MAX, 6 => f64::MIN_POSITIVE,
            _ => (rand64(&mut rng) % 100_000) as f64 / 100.0,
        };
        match choice % 10 {
            0..=6 => {
                let e = random_key_event(rand64(&mut rng));
                let state = random_mod_state(rand64(&mut rng));
                let repeat = rand64(&mut rng) & 1 == 0;
                let stroke = StrokeRef { ev: &e, key_base: None, physical_key: None, key_modifier_state: state, key_platform: Some(KeyPlatform::Linux) };
                let _step = machine.feed_key(&keymap, stroke, None, repeat, scope, &[], now, MatchOptions::default());
            }
            7..=8 => {
                let attempt = if rand64(&mut rng) & 1 == 0 { machine.pending_attempt().or(last_attempt).unwrap_or(Attempt(0)) } else { Attempt((rand64(&mut rng) & 0xFFFF_FFFF) as u32) };
                last_attempt = Some(attempt);
                let _step = machine.poll_timeout(&keymap, attempt, now, scope, &[], MatchOptions::default());
            }
            _ => {
                let effects: Vec<ChordEffect> = machine.cancel_for_ime().into_iter().collect();
                assert_no_flush(&effects);
                assert!(!machine.is_pending());
            }
        }
        if let Some(attempt) = machine.pending_attempt() { last_attempt = Some(attempt); }
        assert_modal_invariants(&machine, &keymap, cfg, &scope.context);
        let mut canceled = machine.clone();
        let cancel_effects: Vec<ChordEffect> = canceled.cancel_for_ime().into_iter().collect();
        assert_no_flush(&cancel_effects);
        assert!(!canceled.is_pending());
    }
}

#[test]
fn review_regressions_platform_altgr_capture_count_and_fallback() {
    // 1. CountConfig::default().with_enabled(true) equals CountConfig::enabled().
    assert_eq!(CountConfig::default().with_enabled(true), CountConfig::enabled());
    assert!(!CountConfig::default().accumulates());
    assert!(CountConfig::default().with_enabled(true).accumulates());

    // 2. Per-stroke key_platform is preserved across mismatch and poll_timeout when keymap has no
    // explicit platform override.
    let other_platform = if KeyPlatform::current() == KeyPlatform::Mac {
        KeyPlatform::Linux
    } else {
        KeyPlatform::Mac
    };
    let km_plat = Keymap::new()
        .timeout_policy(ChordTimeoutPolicy::split(0.4))
        .with_binding(KeyBinding::new(KeySequence::new("g"), "short").platform(other_platform))
        .with_binding(KeyBinding::new(KeySequence::new("g t"), "long").platform(other_platform));
    let scope = PendingScope::default();
    let g_ev = plain('g');
    let z_ev = plain('z');
    let with_plat = |ev| StrokeRef { key_platform: Some(other_platform), ..StrokeRef::from_event(ev) };

    let mut m_to = ChordMachine::new();
    let s = m_to.feed_key(&km_plat, with_plat(&g_ev), None, false, &scope, &[&scope.context], 1.0, MatchOptions::logical_only());
    assert!(matches!(s.outcome, KeymapOutcome::Pending));
    let attempt = m_to.pending_attempt().unwrap();
    let due = m_to.poll_timeout(&km_plat, attempt, 1.4, &scope, &[&scope.context], MatchOptions::logical_only());
    assert_eq!(matched(due.outcome).action, "short");
    assert!(!m_to.is_pending());

    let mut m_mm = ChordMachine::new();
    m_mm.feed_key(&km_plat, with_plat(&g_ev), None, false, &scope, &[&scope.context], 1.0, MatchOptions::logical_only());
    let mm = m_mm.feed_key(&km_plat, with_plat(&z_ev), None, false, &scope, &[&scope.context], 1.1, MatchOptions::logical_only());
    match mm.outcome {
        KeymapOutcome::Flushed { exact_len, exact_match, .. } => {
            assert_eq!(exact_len, Some(1));
            assert_eq!(exact_match.as_deref(), Some("short"));
        }
        other => panic!("expected Flushed, got {other:?}"),
    }

    // 3. capture_char rejects Ctrl/Cmd even when alt_graph is set (except Windows Ctrl+Alt AltGr).
    let km_cap = Keymap::new()
        .with_binding(KeyBinding::new(KeySequence::new("m"), "mark.set").capture(CaptureClass::AsciiLower));
    let bad_cases = [
        (KeyPlatform::Linux, Mods { ctrl: true, cmd: true, ..Default::default() }),
        (KeyPlatform::Mac, Mods { ctrl: true, ..Default::default() }),
        (KeyPlatform::Windows, Mods { ctrl: true, cmd: true, alt: false, ..Default::default() }),
    ];
    for (plat, mods) in bad_cases {
        let mut mc = ChordMachine::new();
        let m_ev = plain('m');
        mc.feed_key(&km_cap, StrokeRef { key_platform: Some(plat), ..StrokeRef::from_event(&m_ev) }, None, false, &scope, &[&scope.context], 0.0, MatchOptions::logical_only());
        let a_ev = KeyEvent { key: Key::Text("a".into()), mods };
        let stroke = StrokeRef {
            ev: &a_ev, key_base: None, physical_key: None,
            key_modifier_state: KeyModifierState::default().with_alt_graph(true),
            key_platform: Some(plat),
        };
        let step = mc.feed_key(&km_cap, stroke, None, false, &scope, &[&scope.context], 0.1, MatchOptions::logical_only());
        assert!(matches!(step.outcome, KeymapOutcome::Cancelled), "expected Cancelled on {plat:?}");
    }

    // 4. set_count_config clamps/clears count inside an active capture frame (no leak on Backspace).
    let km_cc = Keymap::new().platform(KeyPlatform::Linux)
        .with_binding(KeyBinding::new(KeySequence::new("m"), "mark.set").capture(CaptureClass::AsciiLower))
        .bind("j", "nav.down");
    let mut mc = ChordMachine::new().with_count_config(CountConfig::enabled());
    for ch in ['1', '2', '3', 'm'] { feed(&mut mc, &km_cc, &plain(ch), &scope, 0.0); }
    assert_eq!(mc.pending_count(), Some(123));
    mc.set_count_config(CountConfig::enabled().with_max(50));
    assert_eq!(mc.pending_count(), Some(50));
    mc.set_count_config(CountConfig::disabled());
    assert_eq!(mc.pending_count(), None);
    let bs = KeyEvent { key: Key::Backspace, mods: Mods::NONE };
    let popped = feed(&mut mc, &km_cc, &bs, &scope, 0.1);
    assert!(matches!(popped.outcome, KeymapOutcome::Cancelled));
    assert!(!mc.is_pending());
    assert_eq!(matched(feed(&mut mc, &km_cc, &plain('j'), &scope, 0.2).outcome).count, None);

    // 5. used_physical_fallback propagates through capture trigger.
    let opts = MatchOptions::logical_only().with_non_ascii_physical_fallback(true);
    let cyr_m = KeyEvent { key: Key::Text("\u{044c}".into()), mods: Mods::NONE };
    let cyr_stroke = StrokeRef {
        ev: &cyr_m, key_base: None, physical_key: Some(PhysicalKeyCode::KeyM),
        key_modifier_state: KeyModifierState::default(), key_platform: Some(KeyPlatform::Linux),
    };
    let mut mf = ChordMachine::new();
    assert!(matches!(mf.feed_key(&km_cc, cyr_stroke, None, false, &scope, &[&scope.context], 0.0, opts).outcome, KeymapOutcome::Pending));
    let done = matched(mf.feed_key(&km_cc, StrokeRef::from_event(&plain('a')), None, false, &scope, &[&scope.context], 0.1, opts).outcome);
    assert_eq!((done.action.as_str(), done.captured, done.used_physical_fallback), ("mark.set", Some('a'), true));

    // 6. matches_non_ascii_fallback returns false for pure logical non-ASCII chord matches.
    let cyr_o = KeyEvent { key: Key::Text("\u{043e}".into()), mods: Mods::NONE };
    let cyr_o_stroke = StrokeRef {
        ev: &cyr_o, key_base: None, physical_key: Some(PhysicalKeyCode::KeyJ),
        key_modifier_state: KeyModifierState::default(), key_platform: Some(KeyPlatform::Linux),
    };
    assert!(!cyr_o_stroke.matches_non_ascii_fallback(&Chord::parse("\u{043e}").unwrap(), KeyPlatform::Linux));
    assert!(cyr_o_stroke.matches_non_ascii_fallback(&Chord::parse("j").unwrap(), KeyPlatform::Linux));
}
