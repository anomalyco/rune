//! Tests for `<leader>` expansion, declarative mode predicates and per-mode conflict analysis,
//! logical-first keyboard layout matching with opt-in non-ASCII physical fallback, IME
//! cancellation safety, and pending HUD introspection.
use super::*;
use crate::{Chord, Ime, Key, KeyEvent, KeyModifierState, KeyPlatform, Mods, PhysicalKeyCode};
const LINUX: KeyPlatform = KeyPlatform::Linux;
const MAC: KeyPlatform = KeyPlatform::Mac;
const WINDOWS: KeyPlatform = KeyPlatform::Windows;
fn plain(c: char) -> KeyEvent { KeyEvent { key: Key::Text(c.to_string()), mods: Mods::default() } }
fn text(s: &str) -> KeyEvent { KeyEvent { key: Key::Text(s.to_owned()), mods: Mods::default() } }
fn command(c: char, mods: Mods) -> KeyEvent { KeyEvent { key: Key::Command(c), mods } }
fn ctrl_cmd() -> Mods { Mods { ctrl: true, cmd: true, ..Mods::default() } }
fn shift_mods() -> Mods { Mods { shift: true, ..Mods::default() } }
fn stroke_on<'a>(ev: &'a KeyEvent, physical: Option<PhysicalKeyCode>, platform: KeyPlatform) -> StrokeRef<'a> {
    StrokeRef { ev, key_base: None, physical_key: physical, key_modifier_state: KeyModifierState::default(), key_platform: Some(platform) }
}
fn stroke_layout<'a>(ev: &'a KeyEvent, physical: Option<PhysicalKeyCode>, key_base: Option<char>, state: KeyModifierState, platform: KeyPlatform) -> StrokeRef<'a> {
    StrokeRef { ev, key_base, physical_key: physical, key_modifier_state: state, key_platform: Some(platform) }
}
fn resolve_strokes(keymap: &Keymap, strokes: &[StrokeRef<'_>], ctx: &KeyContext, options: MatchOptions) -> ResolvedMatch {
    keymap.match_strokes_with_options(strokes, ctx, &[], options)
}
fn resolve_one(keymap: &Keymap, stroke: StrokeRef<'_>, ctx: &KeyContext, options: MatchOptions) -> ResolvedMatch {
    resolve_strokes(keymap, &[stroke], ctx, options)
}
fn feed_key_l(machine: &mut ChordMachine, keymap: &Keymap, stroke: StrokeRef<'_>, scope: &PendingScope, options: MatchOptions) -> KeymapStep {
    machine.feed_key(keymap, stroke, None, false, scope, &[], 0.0, options)
}
fn feed_char(machine: &mut ChordMachine, keymap: &Keymap, ch: char, scope: &PendingScope, options: MatchOptions) -> KeymapStep {
    let ev = plain(ch);
    feed_key_l(machine, keymap, stroke_on(&ev, None, LINUX), scope, options)
}
fn fallback_options() -> MatchOptions { MatchOptions::logical_only().with_non_ascii_physical_fallback(true) }
fn effects_vec(effects: rune_core::machine::Effects<ChordEffect>) -> Vec<ChordEffect> { effects.into_iter().collect() }
fn first_action(matched: &ResolvedMatch) -> Option<&str> { matched.exact.first().and_then(|c| c.action.as_deref()) }
fn assert_pending(step: KeymapStep) { assert_eq!(step.outcome, KeymapOutcome::Pending); }
fn assert_matched(step: KeymapStep, action: &str, count: Option<u32>, fallback: bool) {
    match step.outcome {
        KeymapOutcome::Matched(a) => {
            assert_eq!(a.action, action); assert_eq!(a.count, count);
            assert_eq!(a.captured, None); assert_eq!(a.used_physical_fallback, fallback);
        }
        other => panic!("expected Matched({action}), got {other:?}"),
    }
}
fn appended_label(machine: &ChordMachine, platform: KeyPlatform) -> String {
    let mut out = String::from("pre:");
    machine.write_pending_label_on(platform, &mut out);
    out
}
// <leader> expansion
#[test]
fn leader_expands_single_and_multi_stroke_leaders_case_insensitively() {
    let leader = KeySequence::new("space");
    let parse = |spec: &str| KeySequence::parse_with_leader(spec, &leader).unwrap();
    assert_eq!(parse("<leader> f"), KeySequence::new("space f")); assert_eq!(parse("<leader>"), KeySequence::new("space"));
    assert_eq!(parse("<LEADER> f"), KeySequence::new("space f")); assert_eq!(parse("<Leader> g t"), KeySequence::new("space g t"));
    assert_eq!(parse("<leader> <leader>"), KeySequence::new("space space"));
    let multi = KeySequence::new("space m");
    let expanded = KeySequence::parse_with_leader("<leader> f", &multi).unwrap();
    assert_eq!(expanded, KeySequence::new("space m f")); assert_eq!(expanded.len(), 3);
    let middle = KeySequence::parse_with_leader("g <leader> f", &multi).unwrap();
    assert_eq!(middle, KeySequence::new("g space m f")); assert_eq!(middle.len(), 4);
    let ctrl_leader = KeySequence::new("ctrl+x ctrl+a");
    let ctrl = KeySequence::parse_with_leader("<leader> f", &ctrl_leader).unwrap();
    assert_eq!(ctrl, KeySequence::new("ctrl+x ctrl+a f")); assert_eq!(ctrl.len(), 3);
}
#[test]
fn leader_alternatives_parse_empty_none_and_literal_commas() {
    let leader = KeySequence::new("space");
    let parsed = KeyBindings::parse_alternatives_with_leader("<leader> f, <leader> g, mod+p", &leader).unwrap();
    assert_eq!(parsed.len(), 3);
    let seqs: Vec<KeySequence> = parsed.into_iter().collect();
    assert_eq!(seqs, vec![KeySequence::new("space f"), KeySequence::new("space g"), KeySequence::new("mod+p")]);
    for empty in ["", "none", "  NONE  "] {
        assert!(KeyBindings::parse_alternatives_with_leader(empty, &leader).unwrap().is_empty());
    }
    let commas = KeyBindings::parse_alternatives_with_leader("<leader> ctrl+,, <leader> .", &leader).unwrap();
    let comma_seqs: Vec<KeySequence> = commas.into_iter().collect();
    assert_eq!(comma_seqs, vec![KeySequence::new("space ctrl+,"), KeySequence::new("space .")]);
}
#[test]
fn leader_keymap_binding_surface_expands_every_entry_point() {
    let leader = KeySequence::new("space");
    let km = Keymap::new().with_leader(leader.clone())
        .bind("<leader> f", "find.open")
        .bind_when("<leader> h", "Editor", "help.show")
        .try_bind("<leader> t", "tab.next").unwrap()
        .bind_alternatives("<leader> e, <leader> shift+e", "mark.jump")
        .bind_in_mode("<leader> s", "normal", "item.select")
        .unbind("<leader> x");
    let b = km.bindings();
    assert_eq!(b.len(), 7); assert_eq!(b[0].sequence(), &KeySequence::new("space f"));
    assert_eq!(b[0].action(), Some("find.open")); assert_eq!(b[1].sequence(), &KeySequence::new("space h"));
    assert!(b[1].predicate().unwrap().matches(&KeyContext::new().with_tag("Editor"))); assert_eq!(b[2].sequence(), &KeySequence::new("space t"));
    assert_eq!(b[3].sequence(), &KeySequence::new("space e")); assert_eq!(b[4].sequence(), &KeySequence::new("space shift+e"));
    assert_eq!(b[3].action(), Some("mark.jump")); assert_eq!(b[4].action(), Some("mark.jump"));
    assert_eq!(b[5].sequence(), &KeySequence::new("space s")); assert_eq!(b[5].predicate().unwrap().required_mode(), Some("normal"));
    assert_eq!(b[6].action(), None); assert_eq!(b[6].sequence(), &KeySequence::new("space x"));
    let parsed: Vec<KeySequence> = km.parse_alternatives("<leader> f, <leader> g").unwrap().into_iter().collect();
    assert_eq!(parsed, vec![KeySequence::new("space f"), KeySequence::new("space g")]);
}
#[test]
fn leader_conflicts_continuations_and_late_leader_change() {
    let leader = KeySequence::new("space");
    let exact = Keymap::new().platform(LINUX).with_leader(leader.clone())
        .bind("<leader> f", "find.open").bind("space f", "find.open.alt");
    let conflicts = exact.detect_conflicts_by_mode_on(LINUX);
    assert_eq!(conflicts.len(), 1); assert_eq!(conflicts[0].kind, KeyConflictKind::Exact);
    assert_eq!((conflicts[0].first, conflicts[0].second), (0, 1));
    let prefix = Keymap::new().platform(LINUX).with_leader(leader.clone())
        .bind("<leader> f", "find.open").bind("space", "tool.palette");
    let conflicts = prefix.detect_conflicts_by_mode_on(LINUX);
    assert_eq!(conflicts.len(), 1); assert_eq!(conflicts[0].kind, KeyConflictKind::PrefixOfFirst);
    assert_eq!((conflicts[0].first, conflicts[0].second), (0, 1));
    let context = KeyContext::new();
    let km = Keymap::new().platform(LINUX).with_leader(leader)
        .bind("<leader> f", "find.open").bind("<leader> g", "mark.jump");
    let space_chord = [Chord::parse("space").unwrap()];
    let conts = km.continuations(&space_chord, &context);
    assert_eq!(conts.len(), 2); assert_eq!((conts[0].chord, conts[0].action, conts[0].has_more), (Chord::parse("f").unwrap(), Some("find.open"), false));
    assert_eq!((conts[1].chord, conts[1].action, conts[1].has_more), (Chord::parse("g").unwrap(), Some("mark.jump"), false));
    let mut machine = ChordMachine::new();
    let scope = PendingScope::default();
    let space_ev = text(" ");
    let options = MatchOptions::logical_only();
    assert_pending(feed_key_l(&mut machine, &km, stroke_on(&space_ev, None, LINUX), &scope, options)); assert_eq!(machine.pending_len(), 1);
    assert_eq!(machine.pending_strokes()[0].chord, Chord::parse("space").unwrap());
    let pending = km.pending_continuations(&machine, &context);
    assert_eq!(pending.len(), 2); assert_eq!((pending[0].chord, pending[0].action), (Chord::parse("f").unwrap(), Some("find.open")));
    assert_eq!((pending[1].chord, pending[1].action), (Chord::parse("g").unwrap(), Some("mark.jump")));
    // A leader installed after an earlier bind only affects subsequent binds.
    let late = Keymap::new().platform(LINUX)
        .bind("space f", "find.open")
        .with_leader(KeySequence::new("ctrl+k"))
        .bind("<leader> g", "mark.jump");
    assert_eq!(late.bindings()[0].sequence(), &KeySequence::new("space f")); assert_eq!(late.bindings()[1].sequence(), &KeySequence::new("ctrl+k g"));
    let f_ev = plain('f');
    let old_match = resolve_strokes(&late, &[stroke_on(&space_ev, None, LINUX), stroke_on(&f_ev, None, LINUX)], &context, options);
    assert_eq!(first_action(&old_match), Some("find.open"));
    let ctrl_k = command('k', ctrl_cmd());
    let g_ev = plain('g');
    let new_match = resolve_strokes(&late, &[stroke_on(&ctrl_k, None, LINUX), stroke_on(&g_ev, None, LINUX)], &context, options);
    assert_eq!(first_action(&new_match), Some("mark.jump"));
}
#[test]
fn leader_accessors_parse_and_missing_leader_or_attached_forms_fail() {
    let space = KeySequence::new("space");
    assert_eq!(Keymap::new().leader(), None); assert!(KeySequence::parse("<leader> f").is_err());
    assert!(Keymap::new().try_bind("<leader> f", "find.open").is_err());
    for bad in ["", "   ", "<leader>", "ctrl+"] {
        assert!(Keymap::new().try_with_leader(bad).is_err(), "leader spec {bad:?}");
    }
    let mut km = Keymap::new().try_with_leader("space").unwrap();
    assert_eq!(km.leader(), Some(&space)); assert_eq!(km.parse_sequence("<leader> f").unwrap(), KeySequence::new("space f"));
    km.set_leader(Some(KeySequence::new("ctrl+k")));
    assert_eq!(km.parse_sequence("<leader> f").unwrap(), KeySequence::new("ctrl+k f")); assert_eq!(km.leader().map(ToString::to_string).as_deref(), Some("ctrl+k"));
    km.set_leader(None);
    assert_eq!(km.leader(), None); assert!(km.parse_sequence("<leader> f").is_err());
    for attached in ["ctrl+<leader>", "<leader><leader>", "<leader>f"] {
        assert!(KeySequence::parse_with_leader(attached, &space).is_err(), "attached {attached:?}");
        assert!(Keymap::new().with_leader(space.clone()).try_bind(attached, "find.open").is_err());
    }
}
#[test]
fn leader_rejects_expansion_bombs() {
    let leader64 = KeySequence::from_chords(vec![Chord::parse("space").unwrap(); 64]).unwrap();
    let four = "<leader> <leader> <leader> <leader>";
    let five = "<leader> <leader> <leader> <leader> <leader>";
    let four_plus = "<leader> <leader> <leader> <leader> a";
    assert_eq!(KeySequence::parse_with_leader(four, &leader64).unwrap().len(), 256); assert!(KeySequence::parse_with_leader(five, &leader64).is_err());
    assert!(KeySequence::parse_with_leader(four_plus, &leader64).is_err());
    let km = Keymap::new().with_leader(leader64.clone()).try_bind(four, "nav.top").unwrap();
    assert_eq!(km.bindings()[0].sequence().len(), 256); assert!(Keymap::new().with_leader(leader64.clone()).try_bind(five, "nav.top").is_err());
    assert!(Keymap::new().with_leader(leader64).try_bind(four_plus, "nav.top").is_err());
}
// Declarative mode / context ergonomics and per-mode conflict analysis
#[test]
fn key_context_mode_builders_set_mode_and_resolve_shadowing() {
    assert_eq!(KeyContext::new().with_mode("normal"), KeyContext::new().with_kv("mode", "normal")); assert_eq!(KeyContext::new().mode(), None);
    let mut ctx = KeyContext::new();
    ctx.set_mode("normal");
    assert_eq!(ctx.mode(), Some("normal"));
    ctx.set_mode("visual");
    assert_eq!(ctx.mode(), Some("visual")); assert_eq!(ctx.get("mode"), Some("visual"));
    let outer = KeyContext::new().with_tag("Editor").with_mode("normal").with_kv("lang", "en");
    let inner = KeyContext::new().with_mode("visual").with_kv("lang", "de");
    let resolved = KeyContext::resolve([&inner, &outer]);
    assert_eq!(resolved.mode(), Some("visual")); assert_eq!(resolved.get("lang"), Some("de"));
    assert!(resolved.has_tag("Editor"));
    let hidden = KeyContext::new().with_unset_tag("Editor");
    let resolved_hidden = KeyContext::resolve([&hidden, &outer]);
    assert!(!resolved_hidden.has_tag("Editor")); assert_eq!(resolved_hidden.mode(), Some("normal"));
}
#[test]
fn key_predicate_mode_accepts_spaces_and_quotes() {
    for mode in ["custom mode", "a\"b"] {
        let predicate = KeyPredicate::mode(mode);
        let matching = KeyContext::new().with_mode(mode);
        assert!(predicate.matches(&matching)); assert!(!predicate.matches(&KeyContext::new().with_mode("other")));
        assert!(!predicate.matches(&KeyContext::new()));
        let reparsed = KeyPredicate::parse(&predicate.to_string()).unwrap();
        assert_eq!(reparsed, predicate); assert!(reparsed.matches(&matching));
    }
}
#[test]
fn key_predicate_and_flattens_and_reports_specificity_and_required_mode() {
    let combined = KeyPredicate::new("Editor").and(KeyPredicate::mode("normal"));
    assert_eq!(combined, KeyPredicate::new("Editor && mode == normal")); assert_eq!((combined.specificity(), combined.required_mode()), (2, Some("normal")));
    assert!(combined.matches(&KeyContext::new().with_tag("Editor").with_mode("normal"))); assert!(!combined.matches(&KeyContext::new().with_tag("Editor")));
    assert!(!combined.matches(&KeyContext::new().with_mode("normal"))); assert_eq!(KeyPredicate::new("Editor").required_mode(), None);
    assert_eq!(KeyPredicate::new("Editor").specificity(), 1);
}
#[test]
fn key_predicate_mode_disjoint_matrix() {
    let normal = KeyPredicate::new("mode == normal");
    let visual = KeyPredicate::new("mode == visual");
    let not_normal = KeyPredicate::new("mode != normal");
    let not_visual = KeyPredicate::new("mode != visual");
    let not_both = KeyPredicate::new("mode != normal && mode != visual");
    let not_eq_normal = KeyPredicate::new("!(mode == normal)");
    let not_neq_visual = KeyPredicate::new("!(mode != visual)");
    let editor = KeyPredicate::new("Editor");
    let terminal = KeyPredicate::new("Terminal");
    let editor_normal = KeyPredicate::new("Editor && mode == normal");
    let editor_visual = KeyPredicate::new("Editor && mode == visual");
    let either = KeyPredicate::new("mode == normal || mode == visual");
    let insert = KeyPredicate::new("mode == insert");
    let unsat = KeyPredicate::new("mode == normal && mode == visual");
    let never = KeyPredicate::new("false");
    let truthy = KeyPredicate::new("true");
    assert!(normal.is_mode_disjoint_from(&visual)); assert!(visual.is_mode_disjoint_from(&normal));
    assert!(!normal.is_mode_disjoint_from(&normal)); assert!(normal.is_mode_disjoint_from(&not_normal));
    assert!(normal.is_mode_disjoint_from(&not_eq_normal)); assert!(normal.is_mode_disjoint_from(&not_neq_visual));
    assert!(!not_normal.is_mode_disjoint_from(&not_visual)); assert!(not_both.is_mode_disjoint_from(&visual));
    assert!(visual.is_mode_disjoint_from(&not_both)); assert!(editor_normal.is_mode_disjoint_from(&editor_visual));
    assert!(!editor.is_mode_disjoint_from(&terminal)); assert!(either.is_mode_disjoint_from(&insert));
    assert!(insert.is_mode_disjoint_from(&either)); assert!(!either.is_mode_disjoint_from(&visual));
    for other in [&editor, &normal, &visual, &never, &truthy] {
        assert!(unsat.is_mode_disjoint_from(other)); assert!(other.is_mode_disjoint_from(&unsat));
    }
    assert!(never.is_mode_disjoint_from(&editor)); assert!(editor.is_mode_disjoint_from(&never));
}
#[test]
fn key_binding_in_mode_alone_and_chained_after_when() {
    let mode_normal = KeyPredicate::mode("normal");
    let solo = KeyBinding::new(KeySequence::new("j"), "nav.down").in_mode("normal");
    assert_eq!(solo.sequence(), &KeySequence::new("j")); assert_eq!(solo.action(), Some("nav.down"));
    assert_eq!(solo.predicate(), Some(&mode_normal)); assert!(solo.predicate().unwrap().matches(&KeyContext::new().with_mode("normal")));
    assert!(!solo.predicate().unwrap().matches(&KeyContext::new().with_mode("visual"))); assert!(!solo.predicate().unwrap().matches(&KeyContext::new()));
    let chained = KeyBinding::new(KeySequence::new("j"), "nav.down").when(KeyPredicate::new("Editor")).in_mode("normal");
    let expected = KeyPredicate::new("Editor && mode == normal");
    assert_eq!(chained.predicate(), Some(&expected));
    assert_eq!((chained.predicate().unwrap().required_mode(), chained.predicate().unwrap().specificity()), (Some("normal"), 2));
    assert!(chained.predicate().unwrap().matches(&KeyContext::new().with_tag("Editor").with_mode("normal")));
    assert!(!chained.predicate().unwrap().matches(&KeyContext::new().with_tag("Editor")));
    assert!(!chained.predicate().unwrap().matches(&KeyContext::new().with_mode("normal")));
}
#[test]
fn keymap_mode_dispatch_includes_in_mode_builders_and_feed_key() {
    let custom_mode = "custom mode";
    let km = Keymap::new().platform(LINUX)
        .bind_in_mode("j", "normal", "nav.down")
        .bind_in_mode("j", "visual", "nav.top")
        .try_bind_in_mode("k", "normal", "nav.bottom").unwrap()
        .bind_in_mode("m", custom_mode, "item.select");
    assert!(Keymap::new().try_bind_in_mode("ctrl+", "normal", "nav.down").is_err());
    let empty = KeyContext::new();
    let normal = KeyContext::new().with_mode("normal");
    let visual = KeyContext::new().with_mode("visual");
    let custom = KeyContext::new().with_mode(custom_mode);
    let j = plain('j');
    let k = plain('k');
    let m = plain('m');
    let sj = stroke_on(&j, None, LINUX);
    let sk = stroke_on(&k, None, LINUX);
    let sm = stroke_on(&m, None, LINUX);
    let options = MatchOptions::logical_only();
    assert_eq!(first_action(&resolve_one(&km, sj, &normal, options)), Some("nav.down"));
    assert_eq!(first_action(&resolve_one(&km, sj, &visual, options)), Some("nav.top"));
    assert_eq!(first_action(&resolve_one(&km, sk, &normal, options)), Some("nav.bottom")); assert!(resolve_one(&km, sk, &visual, options).is_empty());
    assert!(resolve_one(&km, sj, &empty, options).is_empty()); assert_eq!(first_action(&resolve_one(&km, sm, &custom, options)), Some("item.select"));
    let scope_normal = PendingScope { context: normal, ..PendingScope::default() };
    let scope_visual = PendingScope { context: visual, ..PendingScope::default() };
    let scope_empty = PendingScope::default();
    let mut machine = ChordMachine::new();
    assert_matched(feed_key_l(&mut machine, &km, sj, &scope_normal, options), "nav.down", None, false);
    assert_matched(feed_key_l(&mut machine, &km, sj, &scope_visual, options), "nav.top", None, false);
    assert_eq!(feed_key_l(&mut machine, &km, sj, &scope_empty, options).outcome, KeymapOutcome::Unmatched);
}
#[test]
fn conflicts_by_mode_skips_disjoint_while_legacy_stays_conservative() {
    let km = Keymap::new().platform(LINUX)
        .bind_in_mode("j", "normal", "nav.down")
        .bind_in_mode("j", "visual", "nav.top");
    assert!(km.detect_conflicts_by_mode_on(LINUX).is_empty());
    let legacy = km.detect_conflicts_on(LINUX);
    assert_eq!(legacy.len(), 1); assert_eq!(legacy[0].kind, KeyConflictKind::Exact);
    assert_eq!((legacy[0].first, legacy[0].second), (0, 1));
}
#[test]
fn conflicts_for_mode_counts_and_editor_guarded_vs_context_lookup() {
    let km = Keymap::new().platform(LINUX)
        .bind_in_mode("j", "normal", "nav.down")
        .bind("j", "nav.line_start");
    assert_eq!(km.detect_conflicts_by_mode_on(LINUX).len(), 1);
    let normal = km.detect_conflicts_for_mode_on("normal", LINUX);
    assert_eq!(normal.len(), 1); assert_eq!(normal[0].kind, KeyConflictKind::Exact);
    assert!(km.detect_conflicts_for_mode_on("visual", LINUX).is_empty());
    let editor_km = Keymap::new().platform(LINUX)
        .bind_when("j", "Editor && mode == normal", "item.select")
        .bind("j", "nav.line_start");
    assert_eq!(editor_km.detect_conflicts_for_mode_on("normal", LINUX).len(), 1);
    let without_editor = KeyContext::new().with_mode("normal");
    assert!(editor_km.detect_conflicts_in(&without_editor).is_empty());
    let with_editor = KeyContext::new().with_tag("Editor").with_mode("normal");
    assert_eq!(editor_km.detect_conflicts_in(&with_editor).len(), 1);
}
#[test]
fn conflicts_by_mode_prefix_and_unsatisfiable_predicates() {
    let disjoint_prefix = Keymap::new().platform(LINUX)
        .bind_in_mode("g", "normal", "nav.down")
        .bind_in_mode("g g", "visual", "nav.top");
    assert!(disjoint_prefix.detect_conflicts_by_mode_on(LINUX).is_empty()); assert_eq!(disjoint_prefix.detect_conflicts_on(LINUX).len(), 1);
    let normal_prefix = Keymap::new().platform(LINUX)
        .bind_in_mode("g", "normal", "nav.down")
        .bind_in_mode("g g", "normal", "nav.top");
    let conflicts = normal_prefix.detect_conflicts_by_mode_on(LINUX);
    assert_eq!(conflicts.len(), 1); assert_eq!(conflicts[0].kind, KeyConflictKind::PrefixOfSecond);
    assert_eq!((conflicts[0].first, conflicts[0].second), (0, 1));
    let unsat = Keymap::new().platform(LINUX)
        .bind_when("j", "mode == normal && mode == visual", "item.select")
        .bind("j", "nav.line_start");
    assert!(unsat.detect_conflicts_by_mode_on(LINUX).is_empty()); assert!(unsat.detect_conflicts_for_mode_on("normal", LINUX).is_empty());
    assert_eq!(unsat.detect_conflicts_on(LINUX).len(), 1);
}
#[test]
fn conflicts_for_mode_unbind_suppresses_normal_but_leaves_visual_alone() {
    let km = Keymap::new().platform(LINUX)
        .bind("j", "nav.down")
        .unbind_in_mode("j", "normal")
        .bind_in_mode("j", "visual", "nav.top");
    assert!(km.detect_conflicts_for_mode_on("normal", LINUX).is_empty());
    let visual = km.detect_conflicts_for_mode_on("visual", LINUX);
    assert_eq!(visual.len(), 1); assert_eq!(visual[0].kind, KeyConflictKind::Exact);
    let j = plain('j');
    let sj = stroke_on(&j, None, LINUX);
    let options = MatchOptions::logical_only();
    let normal = KeyContext::new().with_mode("normal");
    let visual_ctx = KeyContext::new().with_mode("visual");
    assert_eq!(first_action(&resolve_one(&km, sj, &normal, options)), None);
    let mut machine = ChordMachine::new();
    let scope_normal = PendingScope { context: normal, ..PendingScope::default() };
    assert_eq!(feed_key_l(&mut machine, &km, sj, &scope_normal, options).outcome, KeymapOutcome::Unbound);
    let scope_visual = PendingScope { context: visual_ctx, ..PendingScope::default() };
    assert_matched(feed_key_l(&mut machine, &km, sj, &scope_visual, options), "nav.top", None, false);
}
// Keyboard layout: logical-first + opt-in non-ASCII physical fallback
#[test]
fn layout_non_ascii_physical_fallback_matches_cyrillic_greek_arabic_and_hebrew() {
    let km = Keymap::new().platform(LINUX).bind("j", "nav.down");
    let empty = KeyContext::new();
    for ch in ['о', 'ξ', 'ت', 'ח'] {
        let ev = text(&ch.to_string());
        let stroke = stroke_on(&ev, Some(PhysicalKeyCode::KeyJ), LINUX);
        assert_eq!(stroke.non_ascii_physical_char(LINUX), Some('j'));
        let logical = resolve_one(&km, stroke, &empty, MatchOptions::logical_only());
        assert!(logical.is_empty(), "{ch:?} must not match logical-only"); assert!(!logical.used_physical_fallback);
        let fallback = resolve_one(&km, stroke, &empty, fallback_options());
        assert_eq!(fallback.exact.len(), 1, "{ch:?} fallback"); assert_eq!(first_action(&fallback), Some("nav.down"));
        assert!(fallback.used_physical_fallback);
    }
}
#[test]
fn layout_fallback_respects_shift_and_ctrl_modifiers() {
    let empty = KeyContext::new();
    let options = fallback_options();
    let shift_km = Keymap::new().platform(LINUX).bind("shift+j", "item.select").bind("j", "nav.down");
    let shifted = KeyEvent { key: Key::Text("О".to_owned()), mods: shift_mods() };
    let stroke = stroke_on(&shifted, Some(PhysicalKeyCode::KeyJ), LINUX);
    assert!(resolve_one(&shift_km, stroke, &empty, MatchOptions::logical_only()).is_empty());
    let matched = resolve_one(&shift_km, stroke, &empty, options);
    assert_eq!(matched.exact.len(), 1); assert_eq!(first_action(&matched), Some("item.select"));
    assert!(matched.used_physical_fallback);
    let plain_only = Keymap::new().platform(LINUX).bind("j", "nav.down");
    assert!(resolve_one(&plain_only, stroke, &empty, options).is_empty());
    let ctrl_km = Keymap::new().platform(LINUX).bind("ctrl+d", "nav.bottom");
    let mods = ctrl_cmd();
    for ev in [command('в', mods), KeyEvent { key: Key::Text("в".to_owned()), mods }] {
        let stroke = stroke_on(&ev, Some(PhysicalKeyCode::KeyD), LINUX);
        assert_eq!(stroke.non_ascii_physical_char(LINUX), Some('d')); assert!(resolve_one(&ctrl_km, stroke, &empty, MatchOptions::logical_only()).is_empty());
        let matched = resolve_one(&ctrl_km, stroke, &empty, options);
        assert_eq!(matched.exact.len(), 1); assert_eq!(first_action(&matched), Some("nav.bottom"));
        assert!(matched.used_physical_fallback);
    }
}
#[test]
fn layout_fallback_multi_stroke_tracks_effective_chord_for_hud() {
    let km = Keymap::new().platform(LINUX).bind("g t", "nav.top");
    let empty = KeyContext::new();
    let scope = PendingScope::default();
    let options = fallback_options();
    let mut machine = ChordMachine::new();
    let first = text("п");
    assert_pending(feed_key_l(&mut machine, &km, stroke_on(&first, Some(PhysicalKeyCode::KeyG), LINUX), &scope, options)); assert_eq!(machine.pending_strokes().len(), 1);
    assert_eq!(machine.pending_strokes()[0].chord, Chord::parse("g").unwrap()); assert_eq!(machine.pending_state().to_string(), "g");
    assert_eq!(machine.pending_label_on(LINUX).as_deref(), Some("G"));
    let conts = km.pending_continuations(&machine, &empty);
    assert_eq!(conts.len(), 1); assert_eq!((conts[0].chord, conts[0].action), (Chord::parse("t").unwrap(), Some("nav.top")));
    let second = text("е");
    assert_matched(feed_key_l(&mut machine, &km, stroke_on(&second, Some(PhysicalKeyCode::KeyT), LINUX), &scope, options), "nav.top", None, true);
    assert!(!machine.is_pending());
}
#[test]
fn layout_logical_binding_beats_higher_priority_physical_fallback() {
    let empty = KeyContext::new();
    let options = fallback_options();
    let ev = text("о");
    let stroke = stroke_on(&ev, Some(PhysicalKeyCode::KeyJ), LINUX);
    let km = Keymap::new().platform(LINUX)
        .with_binding(KeyBinding::new(KeySequence::new("о"), "item.select"))
        .with_binding(KeyBinding::new(KeySequence::new("j"), "nav.down").priority(10));
    let matched = resolve_one(&km, stroke, &empty, options);
    assert!(!matched.used_physical_fallback); assert_eq!(matched.exact.len(), 1);
    assert_eq!(first_action(&matched), Some("item.select"));
    let scope = PendingScope::default();
    let mut machine = ChordMachine::new();
    assert_matched(feed_key_l(&mut machine, &km, stroke, &scope, options), "item.select", None, false);
    let unbound_km = Keymap::new().platform(LINUX).bind("j", "nav.down").unbind("о");
    let matched = resolve_one(&unbound_km, stroke, &empty, options);
    assert!(!matched.used_physical_fallback); assert_eq!(matched.exact.len(), 1);
    assert_eq!(matched.exact[0].action, None);
    let mut machine = ChordMachine::new();
    assert_eq!(feed_key_l(&mut machine, &unbound_km, stroke, &scope, options).outcome, KeymapOutcome::Unbound);
    let prefix_km = Keymap::new().platform(LINUX).bind("о x", "mark.jump").bind("j", "nav.down");
    let matched = resolve_one(&prefix_km, stroke, &empty, options);
    assert!(matched.has_longer_prefix); assert!(matched.exact.is_empty());
    assert!(!matched.used_physical_fallback); assert_eq!(matched.last_chord, Some(Chord::parse("о").unwrap()));
    let mut machine = ChordMachine::new();
    assert_pending(feed_key_l(&mut machine, &prefix_km, stroke, &scope, options)); assert_eq!(machine.pending_strokes().len(), 1);
    assert_eq!(machine.pending_strokes()[0].chord, Chord::parse("о").unwrap());
}
#[test]
fn layout_ascii_layout_characters_never_trigger_fallback() {
    let empty = KeyContext::new();
    let options = fallback_options();
    let ev_z = text("z");
    let z_km = Keymap::new().platform(LINUX).bind("z", "item.select");
    let y_km = Keymap::new().platform(LINUX).bind("y", "nav.down");
    for base in [None, Some('z')] {
        let stroke = stroke_layout(&ev_z, Some(PhysicalKeyCode::KeyY), base, KeyModifierState::default(), LINUX);
        assert_eq!(stroke.non_ascii_physical_char(LINUX), None);
        let matched = resolve_one(&z_km, stroke, &empty, options);
        assert_eq!((matched.exact.len(), first_action(&matched), matched.used_physical_fallback), (1, Some("item.select"), false));
        assert!(resolve_one(&y_km, stroke, &empty, options).is_empty());
    }
    let ev_a = text("a");
    let a_km = Keymap::new().platform(LINUX).bind("a", "item.select");
    let q_km = Keymap::new().platform(LINUX).bind("q", "nav.down");
    for base in [None, Some('a')] {
        let stroke = stroke_layout(&ev_a, Some(PhysicalKeyCode::KeyQ), base, KeyModifierState::default(), LINUX);
        assert_eq!(stroke.non_ascii_physical_char(LINUX), None);
        let matched = resolve_one(&a_km, stroke, &empty, options);
        assert_eq!((matched.exact.len(), first_action(&matched), matched.used_physical_fallback), (1, Some("item.select"), false));
        assert!(resolve_one(&q_km, stroke, &empty, options).is_empty());
    }
    let ev_question = KeyEvent { key: Key::Text("?".to_owned()), mods: shift_mods() };
    let question_km = Keymap::new().platform(LINUX).bind("?", "item.select");
    let seven_km = Keymap::new().platform(LINUX).bind("7", "nav.down");
    for base in [None, Some('7')] {
        let stroke = stroke_layout(&ev_question, Some(PhysicalKeyCode::Digit7), base, KeyModifierState::default(), LINUX);
        assert_eq!(stroke.non_ascii_physical_char(LINUX), None);
        let matched = resolve_one(&question_km, stroke, &empty, options);
        assert_eq!((matched.exact.len(), first_action(&matched), matched.used_physical_fallback), (1, Some("item.select"), false));
        assert!(resolve_one(&seven_km, stroke, &empty, options).is_empty());
    }
}
#[test]
fn layout_fallback_guards_reject_ineligible_strokes() {
    let km = Keymap::new().platform(LINUX).bind("j", "nav.down");
    let empty = KeyContext::new();
    let options = fallback_options();
    let chord_j = Chord::parse("j").unwrap();
    let ev = text("о");
    let no_physical = stroke_on(&ev, None, LINUX);
    assert_eq!(no_physical.non_ascii_physical_char(LINUX), None); assert!(!no_physical.matches_non_ascii_fallback(&chord_j, LINUX));
    assert!(resolve_one(&km, no_physical, &empty, options).is_empty());
    let ascii_base = stroke_layout(&ev, Some(PhysicalKeyCode::KeyJ), Some('j'), KeyModifierState::default(), LINUX);
    assert_eq!(ascii_base.non_ascii_physical_char(LINUX), None); assert!(!ascii_base.matches_non_ascii_fallback(&chord_j, LINUX));
    let dead = KeyEvent { key: Key::Dead('^'), mods: Mods::default() };
    let dead_stroke = stroke_on(&dead, Some(PhysicalKeyCode::KeyJ), LINUX);
    assert_eq!(dead_stroke.non_ascii_physical_char(LINUX), None); assert!(!dead_stroke.matches_non_ascii_fallback(&chord_j, LINUX));
    assert!(resolve_one(&km, dead_stroke, &empty, options).is_empty());
    let combining = text("\u{0301}");
    let combining_stroke = stroke_on(&combining, Some(PhysicalKeyCode::KeyJ), LINUX);
    assert_eq!(combining_stroke.non_ascii_physical_char(LINUX), None); assert!(!combining_stroke.matches_non_ascii_fallback(&chord_j, LINUX));
    assert!(resolve_one(&km, combining_stroke, &empty, options).is_empty());
    let nbsp = text("\u{00A0}");
    let nbsp_stroke = stroke_on(&nbsp, Some(PhysicalKeyCode::KeyJ), LINUX);
    assert_eq!(nbsp_stroke.non_ascii_physical_char(LINUX), None); assert!(!nbsp_stroke.matches_non_ascii_fallback(&chord_j, LINUX));
    assert!(resolve_one(&km, nbsp_stroke, &empty, options).is_empty());
    for state in [KeyModifierState::default().with_alt_graph(true), KeyModifierState::default().with_xkb_meta(true)] {
        let stroke = stroke_layout(&ev, Some(PhysicalKeyCode::KeyJ), None, state, LINUX);
        assert_eq!(stroke.non_ascii_physical_char(LINUX), None); assert!(!stroke.matches_non_ascii_fallback(&chord_j, LINUX));
        assert!(resolve_one(&km, stroke, &empty, options).is_empty());
    }
}
#[test]
fn layout_fallback_guards_reject_altgr_and_mac_option() {
    let empty = KeyContext::new();
    let options = fallback_options();
    let altgr = KeyEvent { key: Key::Text("€".to_owned()), mods: Mods { ctrl: true, alt: true, cmd: true, ..Mods::default() } };
    let altgr_stroke = stroke_on(&altgr, Some(PhysicalKeyCode::KeyE), WINDOWS);
    assert_eq!(altgr_stroke.non_ascii_physical_char(WINDOWS), None); assert!(!altgr_stroke.matches_non_ascii_fallback(&Chord::parse("e").unwrap(), WINDOWS));
    let win_km = Keymap::new().platform(WINDOWS).bind("e", "item.select");
    assert!(resolve_one(&win_km, altgr_stroke, &empty, options).is_empty());
    let option = KeyEvent { key: Key::Text("∆".to_owned()), mods: Mods { alt: true, ..Mods::default() } };
    let option_stroke = stroke_on(&option, Some(PhysicalKeyCode::KeyJ), MAC);
    assert_eq!(option_stroke.non_ascii_physical_char(MAC), None); assert!(!option_stroke.matches_non_ascii_fallback(&Chord::parse("j").unwrap(), MAC));
    let mac_km = Keymap::new().platform(MAC).bind("j", "nav.down");
    assert!(resolve_one(&mac_km, option_stroke, &empty, options).is_empty());
}
#[test]
fn layout_legacy_stroke_ref_and_match_strokes_still_fallback() {
    let ev = text("о");
    let stroke = stroke_on(&ev, Some(PhysicalKeyCode::KeyJ), LINUX);
    assert!(stroke.matches(&Chord::parse("j").unwrap(), LINUX));
    let km = Keymap::new().platform(LINUX).bind("j", "nav.down");
    let context = KeyContext::new();
    let legacy = km.match_strokes(&[stroke], &context, &[]);
    assert_eq!(legacy.exact, vec![Some("nav.down".to_owned())]); assert!(!legacy.has_longer_prefix);
    assert!(resolve_one(&km, stroke, &context, MatchOptions::logical_only()).is_empty());
}
// IME cancellation safety
fn pending_chord_with_exact() -> (ChordMachine, Keymap, PendingScope) {
    let keymap = Keymap::new().platform(LINUX).bind("g", "nav.line_start").bind("g g", "nav.top");
    let scope = PendingScope::default();
    let mut machine = ChordMachine::new();
    assert_pending(feed_char(&mut machine, &keymap, 'g', &scope, MatchOptions::logical_only())); assert_eq!(machine.pending_last_exact_len(), Some(1));
    (machine, keymap, scope)
}
fn pending_count_only() -> (ChordMachine, Keymap, PendingScope) {
    let keymap = Keymap::new().platform(LINUX);
    let scope = PendingScope::default();
    let mut machine = ChordMachine::new().with_count_config(CountConfig::enabled());
    assert_pending(feed_char(&mut machine, &keymap, '1', &scope, MatchOptions::logical_only())); assert_eq!(machine.pending_count(), Some(1));
    assert_eq!(machine.pending_attempt(), None);
    (machine, keymap, scope)
}
fn pending_count_plus_chord() -> (ChordMachine, Keymap, PendingScope) {
    let keymap = Keymap::new().platform(LINUX).bind("g g", "nav.top");
    let scope = PendingScope::default();
    let mut machine = ChordMachine::new().with_count_config(CountConfig::enabled());
    let options = MatchOptions::logical_only();
    assert_pending(feed_char(&mut machine, &keymap, '2', &scope, options)); assert_pending(feed_char(&mut machine, &keymap, 'g', &scope, options));
    assert_eq!(machine.pending_count(), Some(2)); assert_eq!(machine.pending_strokes().len(), 1);
    assert!(machine.pending_attempt().is_some());
    (machine, keymap, scope)
}
fn pending_capture_state() -> (ChordMachine, Keymap, PendingScope) {
    let keymap = Keymap::new().platform(LINUX).with_binding(
        KeyBinding::new(KeySequence::new("g m"), "mark.set").capture(CaptureClass::AsciiLower),
    );
    let scope = PendingScope::default();
    let mut machine = ChordMachine::new().with_count_config(CountConfig::enabled());
    let options = MatchOptions::logical_only();
    for ch in ['2', 'g', 'm'] { assert_pending(feed_char(&mut machine, &keymap, ch, &scope, options)); }
    assert_eq!(machine.pending_count(), Some(2)); assert_eq!(machine.pending_capture().map(|c| c.action()), Some("mark.set"));
    assert_eq!(machine.pending_capture().map(|c| c.trigger().to_string()), Some("g m".to_owned()));
    (machine, keymap, scope)
}
fn assert_ime_clears(
    label: &str,
    build: impl Fn() -> (ChordMachine, Keymap, PendingScope),
    cancel: impl Fn(&mut ChordMachine) -> Vec<ChordEffect>,
    expect_attempt: bool,
) {
    let (mut machine, keymap, scope) = build();
    assert!(machine.is_pending(), "{label}: setup must be pending");
    let old_attempt = machine.pending_attempt();
    assert_eq!(old_attempt.is_some(), expect_attempt, "{label}: attempt");
    assert_eq!(cancel(&mut machine), vec![ChordEffect::PendingChanged], "{label}: only PendingChanged"); assert!(!machine.is_pending(), "{label}: idle after cancel");
    assert!(machine.pending_state().is_idle(), "{label}: pending state idle"); assert_eq!(machine.pending_count(), None, "{label}: count cleared");
    assert!(machine.pending_strokes().is_empty(), "{label}: strokes cleared"); assert!(machine.pending_capture().is_none(), "{label}: capture cleared");
    assert_eq!(machine.pending_sequence(), None, "{label}: sequence cleared");
    if let Some(attempt) = old_attempt {
        let step = machine.poll_timeout(&keymap, attempt, 100.0, &scope, &[], MatchOptions::logical_only());
        assert_eq!(step.outcome, KeymapOutcome::Ignored, "{label}: stale due"); assert!(effects_vec(step.effects).is_empty(), "{label}: stale due effects");
        assert!(!machine.is_pending(), "{label}: stale due stays idle");
    }
}
#[test]
fn ime_cancels_pending_classification() {
    assert!(ime_cancels_pending(&Ime::Enabled)); assert!(ime_cancels_pending(&Ime::Preedit("ni".to_owned(), None, vec![])));
    assert!(ime_cancels_pending(&Ime::Commit("你".to_owned()))); assert!(!ime_cancels_pending(&Ime::Disabled));
    assert!(!ime_cancels_pending(&Ime::Preedit(String::new(), None, vec![]))); assert!(!ime_cancels_pending(&Ime::Commit(String::new())));
    assert!(!ime_cancels_pending(&Ime::Select(0..1)));
}
#[test]
fn ime_cancel_and_handle_are_noops_when_idle() {
    let mut machine = ChordMachine::new();
    assert!(effects_vec(machine.cancel_for_ime()).is_empty()); assert!(!machine.is_pending());
    assert!(effects_vec(machine.handle_ime(&Ime::Enabled)).is_empty()); assert!(effects_vec(machine.handle_ime(&Ime::Preedit("ni".to_owned(), None, vec![]))).is_empty());
    assert!(!machine.is_pending()); assert!(machine.pending_state().is_idle());
}
#[test]
fn ime_cancel_clears_count_only_chord_count_chord_and_capture_without_flush() {
    let preview = || Ime::Preedit("ni".to_owned(), None, vec![]);
    assert_ime_clears("count-only/cancel", pending_count_only, |m| effects_vec(m.cancel_for_ime()), false);
    assert_ime_clears("count-only/handle", pending_count_only, |m| effects_vec(m.handle_ime(&preview())), false);
    assert_ime_clears("chord/cancel", pending_chord_with_exact, |m| effects_vec(m.cancel_for_ime()), true);
    assert_ime_clears("chord/handle", pending_chord_with_exact, |m| effects_vec(m.handle_ime(&Ime::Commit("你".to_owned()))), true);
    assert_ime_clears("count-chord/cancel", pending_count_plus_chord, |m| effects_vec(m.cancel_for_ime()), true);
    assert_ime_clears("count-chord/handle", pending_count_plus_chord, |m| effects_vec(m.handle_ime(&Ime::Enabled)), true);
    assert_ime_clears("capture/cancel", pending_capture_state, |m| effects_vec(m.cancel_for_ime()), false);
    assert_ime_clears("capture/handle", pending_capture_state, |m| effects_vec(m.handle_ime(&preview())), false);
}
#[test]
fn ime_capture_clears_prior_chord_attempt_and_ignores_stale_due() {
    let keymap = Keymap::new().platform(LINUX).with_binding(
        KeyBinding::new(KeySequence::new("g m"), "mark.set").capture(CaptureClass::AsciiLower),
    );
    let scope = PendingScope::default();
    let options = MatchOptions::logical_only();
    let mut machine = ChordMachine::new().with_count_config(CountConfig::enabled());
    assert_pending(feed_char(&mut machine, &keymap, '2', &scope, options)); assert_pending(feed_char(&mut machine, &keymap, 'g', &scope, options));
    let prior_attempt = machine.pending_attempt().unwrap();
    assert_pending(feed_char(&mut machine, &keymap, 'm', &scope, options)); assert!(machine.pending_capture().is_some());
    assert_eq!(effects_vec(machine.handle_ime(&Ime::Commit("你".to_owned()))), vec![ChordEffect::PendingChanged]); assert!(!machine.is_pending());
    assert!(machine.pending_capture().is_none());
    let step = machine.poll_timeout(&keymap, prior_attempt, 100.0, &scope, &[], options);
    assert_eq!(step.outcome, KeymapOutcome::Ignored); assert!(effects_vec(step.effects).is_empty());
}
#[test]
fn ime_non_cancelling_events_leave_pending_intact() {
    let builders: [fn() -> (ChordMachine, Keymap, PendingScope); 2] = [pending_count_plus_chord, pending_capture_state];
    for build in builders {
        let (mut machine, _, _) = build();
        let before = machine.clone();
        for ev in [Ime::Disabled, Ime::Preedit(String::new(), None, vec![]), Ime::Commit(String::new()), Ime::Select(0..1)] {
            assert!(effects_vec(machine.handle_ime(&ev)).is_empty()); assert_eq!(machine, before);
            assert!(machine.is_pending());
        }
    }
}
// HUD introspection and formatting
#[test]
fn hud_idle_and_count_only_labels_and_buffer_append() {
    let idle = ChordMachine::new();
    let state = idle.pending_state();
    assert!(state.is_idle()); assert_eq!((state.count, state.strokes.is_empty(), state.capture.is_none()), (None, true, true));
    assert_eq!(state.to_string(), ""); assert_eq!((state.label_on(LINUX), state.label_on(MAC)), (None, None));
    assert_eq!(idle.pending_count(), None); assert!(idle.pending_strokes().is_empty());
    assert!(idle.pending_capture().is_none()); assert_eq!(idle.pending_label_on(LINUX), None);
    assert_eq!(appended_label(&idle, LINUX), "pre:");
    let keymap = Keymap::new().platform(LINUX);
    let scope = PendingScope::default();
    let options = MatchOptions::logical_only();
    let mut machine = ChordMachine::new().with_count_config(CountConfig::enabled());
    assert_pending(feed_char(&mut machine, &keymap, '1', &scope, options)); assert_pending(feed_char(&mut machine, &keymap, '2', &scope, options));
    assert_eq!(machine.pending_count(), Some(12)); assert!(machine.pending_strokes().is_empty());
    assert!(machine.pending_capture().is_none());
    let state = machine.pending_state();
    assert!(!state.is_idle()); assert_eq!((state.count, state.to_string()), (Some(12), "12".to_owned()));
    assert_eq!(state.label_on(LINUX).as_deref(), Some("12")); assert_eq!(state.label_on(MAC).as_deref(), Some("12"));
    assert_eq!(machine.pending_label_on(LINUX).as_deref(), Some("12")); assert_eq!(machine.pending_label_on(MAC).as_deref(), Some("12"));
    assert_eq!(appended_label(&machine, LINUX), "pre:12");
}
#[test]
fn hud_single_stroke_and_count_plus_stroke_labels() {
    let scope = PendingScope::default();
    let options = MatchOptions::logical_only();
    let g_km = Keymap::new().platform(LINUX).bind("g g", "nav.top");
    let mut g_machine = ChordMachine::new();
    assert_pending(feed_char(&mut g_machine, &g_km, 'g', &scope, options)); assert_eq!(g_machine.pending_count(), None);
    assert_eq!(g_machine.pending_strokes().len(), 1); assert_eq!(g_machine.pending_strokes()[0].chord, Chord::parse("g").unwrap());
    assert!(g_machine.pending_capture().is_none());
    let state = g_machine.pending_state();
    assert_eq!(state.to_string(), "g"); assert_eq!(state.label_on(LINUX).as_deref(), Some("G"));
    assert_eq!(state.label_on(MAC).as_deref(), Some("G")); assert_eq!(appended_label(&g_machine, LINUX), "pre:G");
    let mod_km = Keymap::new().platform(LINUX).bind("mod+k mod+s", "item.select");
    let mod_ev = command('k', ctrl_cmd());
    let mut mod_machine = ChordMachine::new();
    assert_pending(feed_key_l(&mut mod_machine, &mod_km, stroke_on(&mod_ev, None, LINUX), &scope, options)); assert_eq!(mod_machine.pending_count(), None);
    assert_eq!(mod_machine.pending_strokes()[0].chord, Chord::parse("mod+k").unwrap());
    let state = mod_machine.pending_state();
    assert_eq!(state.to_string(), "mod+k"); assert_eq!(state.label_on(LINUX).as_deref(), Some("Ctrl+K"));
    assert_eq!(state.label_on(MAC).as_deref(), Some("⌘K")); assert_eq!(appended_label(&mod_machine, MAC), "pre:⌘K");
    let mut count_g = ChordMachine::new().with_count_config(CountConfig::enabled());
    for ch in ['1', '2', 'g'] { assert_pending(feed_char(&mut count_g, &g_km, ch, &scope, options)); }
    assert_eq!(count_g.pending_count(), Some(12)); assert_eq!(count_g.pending_strokes().len(), 1);
    let state = count_g.pending_state();
    assert_eq!((state.count, state.to_string()), (Some(12), "12 g".to_owned())); assert_eq!(state.label_on(LINUX).as_deref(), Some("12 G"));
    assert_eq!(state.label_on(MAC).as_deref(), Some("12 G")); assert_eq!(appended_label(&count_g, LINUX), "pre:12 G");
    let mut count_mod = ChordMachine::new().with_count_config(CountConfig::enabled());
    assert_pending(feed_char(&mut count_mod, &g_km, '1', &scope, options)); assert_pending(feed_char(&mut count_mod, &g_km, '2', &scope, options));
    assert_pending(feed_key_l(&mut count_mod, &mod_km, stroke_on(&mod_ev, None, LINUX), &scope, options)); assert_eq!(count_mod.pending_count(), Some(12));
    assert_eq!(count_mod.pending_strokes().len(), 1);
    let state = count_mod.pending_state();
    assert_eq!(state.to_string(), "12 mod+k"); assert_eq!(state.label_on(LINUX).as_deref(), Some("12 Ctrl+K"));
    assert_eq!(state.label_on(MAC).as_deref(), Some("12 ⌘K")); assert_eq!(appended_label(&count_mod, LINUX), "pre:12 Ctrl+K");
    assert_eq!(appended_label(&count_mod, MAC), "pre:12 ⌘K");
}
#[test]
fn hud_capture_and_count_multi_stroke_capture_labels() {
    let scope = PendingScope::default();
    let options = MatchOptions::logical_only();
    let capture_km = Keymap::new().platform(LINUX).with_binding(
        KeyBinding::new(KeySequence::new("m"), "mark.set").capture(CaptureClass::AsciiLower),
    );
    let mut capture = ChordMachine::new();
    assert_pending(feed_char(&mut capture, &capture_km, 'm', &scope, options)); assert_eq!(capture.pending_count(), None);
    assert!(capture.pending_strokes().is_empty());
    let cap = capture.pending_capture().unwrap();
    assert_eq!((cap.action(), cap.spec().class(), cap.spec().hint(), cap.count(), cap.hint()), ("mark.set", CaptureClass::AsciiLower, "<a-z>", None, "<a-z>"));
    assert_eq!(cap.trigger(), &KeySequence::new("m"));
    let state = capture.pending_state();
    assert_eq!(state.capture.unwrap().action(), "mark.set"); assert_eq!(state.to_string(), "m <a-z>");
    assert_eq!((state.label_on(LINUX).as_deref(), state.label_on(MAC).as_deref()), (Some("M <a-z>"), Some("M <a-z>")));
    assert_eq!(appended_label(&capture, LINUX), "pre:M <a-z>");
    let custom_km = Keymap::new().platform(LINUX).with_binding(
        KeyBinding::new(KeySequence::new("m"), "mark.set").capture(CaptureSpec::new(CaptureClass::AsciiLower).with_hint("<mark>")),
    );
    let mut custom = ChordMachine::new();
    assert_pending(feed_char(&mut custom, &custom_km, 'm', &scope, options));
    let cap = custom.pending_capture().unwrap();
    assert_eq!((cap.hint(), cap.spec().hint(), cap.spec().class()), ("<mark>", "<mark>", CaptureClass::AsciiLower));
    let state = custom.pending_state();
    assert_eq!(state.to_string(), "m <mark>"); assert_eq!((state.label_on(LINUX).as_deref(), state.label_on(MAC).as_deref()), (Some("M <mark>"), Some("M <mark>")));
    assert_eq!(appended_label(&custom, MAC), "pre:M <mark>");
    let multi_km = Keymap::new().platform(LINUX).with_binding(
        KeyBinding::new(KeySequence::new("g m"), "mark.set").capture(CaptureClass::AsciiLower),
    );
    let mut multi = ChordMachine::new().with_count_config(CountConfig::enabled());
    for ch in ['2', 'g', 'm'] { assert_pending(feed_char(&mut multi, &multi_km, ch, &scope, options)); }
    assert_eq!(multi.pending_count(), Some(2)); assert!(multi.pending_strokes().is_empty());
    let cap = multi.pending_capture().unwrap();
    assert_eq!((cap.action(), cap.spec().class(), cap.hint(), cap.count()), ("mark.set", CaptureClass::AsciiLower, "<a-z>", Some(2)));
    assert_eq!(cap.trigger(), &KeySequence::new("g m"));
    let state = multi.pending_state();
    assert_eq!((state.count, state.strokes.is_empty(), state.capture.is_some()), (Some(2), true, true)); assert_eq!(state.to_string(), "2 g m <a-z>");
    assert_eq!((state.label_on(LINUX).as_deref(), state.label_on(MAC).as_deref()), (Some("2 G M <a-z>"), Some("2 G M <a-z>")));
    assert_eq!(appended_label(&multi, LINUX), "pre:2 G M <a-z>"); assert_eq!(appended_label(&multi, MAC), "pre:2 G M <a-z>");
}
