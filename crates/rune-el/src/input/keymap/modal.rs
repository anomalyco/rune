//! Modal keymap state: counts, captured characters, timeout policies, and the keymap/machine
//! driver ([`ChordMachine::feed_key`], [`ChordMachine::poll_timeout`]).
use std::fmt::{self, Write as _};
use std::time::Duration;
use rune_core::machine::{Attempt, Effects};
use crate::{Chord, ChordKey, Ime, Key, KeyEvent, KeyFallback, KeyPlatform};
use super::machine::ChordState;
use super::{
    BufferedKey, ChordEffect, ChordEvent, ChordMachine, KeyBinding, KeyBindings, KeyContext, Keymap,
    KeymapError, KeySequence, PendingScope, Precedence, StrokeMatch, StrokeRef,
    DEFAULT_CHORD_TIMEOUT_SECS, fold_ctrl_char_on, precedence_of,
};
pub const DEFAULT_MAX_COUNT: u32 = 999_999;
pub const DEFAULT_AMBIGUOUS_TIMEOUT_SECS: f64 = 0.4;
/// Configuration for leading numeric count prefixes.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct CountConfig { enabled: bool, max: u32, zero_starts_count: bool }
impl Default for CountConfig { fn default() -> Self { Self::disabled() } }
impl CountConfig {
    pub const fn disabled() -> Self { Self { enabled: false, max: DEFAULT_MAX_COUNT, zero_starts_count: false } }
    pub const fn enabled() -> Self { Self { enabled: true, max: DEFAULT_MAX_COUNT, zero_starts_count: false } }
    pub const fn with_enabled(mut self, enabled: bool) -> Self { self.enabled = enabled; self }
    pub const fn with_max(mut self, max: u32) -> Self { self.max = max; self }
    pub const fn with_zero_starts_count(mut self, allow: bool) -> Self { self.zero_starts_count = allow; self }
    pub const fn is_enabled(self) -> bool { self.enabled }
    pub const fn max(self) -> u32 { self.max }
    pub const fn zero_starts_count(self) -> bool { self.zero_starts_count }
    pub const fn accumulates(self) -> bool { self.enabled && self.max > 0 }
    pub fn push_digit(self, current: Option<u32>, digit: u8) -> Option<u32> {
        if !self.accumulates() || digit > 9 { return None; }
        let Some(cur) = current else {
            if digit == 0 && !self.zero_starts_count { return None; }
            return Some(u32::from(digit).min(self.max));
        };
        Some(cur.checked_mul(10).and_then(|v| v.checked_add(u32::from(digit)))
            .unwrap_or(u32::MAX).min(self.max))
    }
}
/// Character class accepted by a pending capture.
#[non_exhaustive]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum CaptureClass {
    None, AsciiLower, AsciiUpper, AsciiDigit, AsciiAlpha, AsciiAlnum, AsciiGraphic, Printable,
}
impl CaptureClass {
    pub const fn matches(self, ch: char) -> bool {
        match self {
            Self::None => false,
            Self::AsciiLower => ch.is_ascii_lowercase(),
            Self::AsciiUpper => ch.is_ascii_uppercase(),
            Self::AsciiDigit => ch.is_ascii_digit(),
            Self::AsciiAlpha => ch.is_ascii_alphabetic(),
            Self::AsciiAlnum => ch.is_ascii_alphanumeric(),
            Self::AsciiGraphic => ch.is_ascii_graphic(),
            Self::Printable => !matches!(ch, '\u{0}'..='\u{1f}' | '\u{7f}'..='\u{9f}'),
        }
    }
    pub const fn hint(self) -> &'static str {
        match self {
            Self::None => "<key>", Self::AsciiLower => "<a-z>", Self::AsciiUpper => "<A-Z>",
            Self::AsciiDigit => "<0-9>", Self::AsciiAlpha => "<a-zA-Z>",
            Self::AsciiAlnum => "<a-zA-Z0-9>", Self::AsciiGraphic => "<graph>",
            Self::Printable => "<char>",
        }
    }
}
/// Specification of the single character accepted after a capture trigger.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct CaptureSpec { class: CaptureClass, extra: Box<[char]>, hint: Option<Box<str>> }
impl CaptureSpec {
    pub fn new(class: CaptureClass) -> Self { Self { class, extra: Box::from([]), hint: None } }
    pub fn one_of(chars: &str) -> Self {
        let mut extra: Vec<char> = chars.chars().collect();
        extra.sort_unstable(); extra.dedup();
        Self { class: CaptureClass::None, extra: extra.into_boxed_slice(), hint: None }
    }
    pub fn with_extra(mut self, chars: &str) -> Self {
        let mut extra = self.extra.into_vec();
        extra.extend(chars.chars()); extra.sort_unstable(); extra.dedup();
        self.extra = extra.into_boxed_slice(); self
    }
    pub fn with_hint(self, hint: impl Into<String>) -> Self { self.with_hint_owned(hint.into()) }
    fn with_hint_owned(mut self, hint: String) -> Self {
        let trimmed_len = hint.trim().len();
        self.hint = if trimmed_len == 0 { None }
            else if trimmed_len == hint.len() { Some(hint.into_boxed_str()) }
            else { Some(hint.trim().to_owned().into_boxed_str()) };
        self
    }
    pub const fn class(&self) -> CaptureClass { self.class }
    pub fn extra(&self) -> &[char] { &self.extra }
    pub fn hint(&self) -> &str {
        match &self.hint { Some(h) => h, None => self.class.hint() }
    }
    pub fn matches(&self, ch: char) -> bool { self.class.matches(ch) || self.extra.binary_search(&ch).is_ok() }
    pub fn is_empty(&self) -> bool { matches!(self.class, CaptureClass::None) && self.extra.is_empty() }
}
impl From<CaptureClass> for CaptureSpec {
    fn from(class: CaptureClass) -> Self { Self::new(class) }
}
impl fmt::Display for CaptureSpec {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result { f.write_str(self.hint()) }
}
/// A capture currently awaiting one accepted character.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct PendingCapture {
    action: String, spec: CaptureSpec, trigger: KeySequence, count: Option<u32>,
}
impl PendingCapture {
    pub(super) fn new_inner(action: String, spec: CaptureSpec, trigger: KeySequence, count: Option<u32>) -> Self { Self { action, spec, trigger, count } }
    pub(super) fn set_count(&mut self, count: Option<u32>) { self.count = count; }
    pub fn action(&self) -> &str { &self.action }
    pub fn spec(&self) -> &CaptureSpec { &self.spec }
    pub fn trigger(&self) -> &KeySequence { &self.trigger }
    pub fn count(&self) -> Option<u32> { self.count }
    pub fn hint(&self) -> &str { self.spec.hint() }
}
#[derive(Clone, Debug, PartialEq)]
pub(super) struct CaptureFrame {
    pub(super) capture: PendingCapture,
    pub(super) prior_keys: Vec<BufferedKey>,
    pub(super) prior_exact_lens: Vec<usize>,
    pub(super) scope: PendingScope,
    pub(super) used_physical_fallback: bool,
}
#[derive(Clone, Debug, Default, PartialEq)]
pub(super) enum ModalPhase {
    #[default] None,
    CountOnly { count: u32, scope: PendingScope },
    CountWithChord { count: u32 },
    Capturing(Box<CaptureFrame>),
}
/// Timeout policy for prefix-only versus ambiguously-exact waits.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ChordTimeoutPolicy { prefix_secs: f64, ambiguous_secs: f64 }
impl Eq for ChordTimeoutPolicy {}
fn sanitize_timeout(secs: f64, default: f64) -> f64 {
    if secs.is_infinite() && secs.is_sign_positive() { f64::INFINITY }
    else if secs.is_finite() && secs > 0.0 { secs } else { default }
}
impl Default for ChordTimeoutPolicy { fn default() -> Self { Self::uniform(DEFAULT_CHORD_TIMEOUT_SECS) } }
impl ChordTimeoutPolicy {
    pub fn new(prefix_timeout_secs: f64, ambiguous_timeout_secs: f64) -> Self {
        Self {
            prefix_secs: sanitize_timeout(prefix_timeout_secs, DEFAULT_CHORD_TIMEOUT_SECS),
            ambiguous_secs: sanitize_timeout(ambiguous_timeout_secs, DEFAULT_AMBIGUOUS_TIMEOUT_SECS),
        }
    }
    pub fn uniform(timeout_secs: f64) -> Self {
        let secs = sanitize_timeout(timeout_secs, DEFAULT_CHORD_TIMEOUT_SECS);
        Self { prefix_secs: secs, ambiguous_secs: secs }
    }
    pub fn split(ambiguous_timeout_secs: f64) -> Self { Self {
        prefix_secs: f64::INFINITY,
        ambiguous_secs: sanitize_timeout(ambiguous_timeout_secs, DEFAULT_AMBIGUOUS_TIMEOUT_SECS),
    } }
    pub fn with_prefix_timeout(self, timeout: Duration) -> Self { self.with_prefix_timeout_secs(timeout.as_secs_f64()) }
    pub fn with_ambiguous_timeout(self, timeout: Duration) -> Self { self.with_ambiguous_timeout_secs(timeout.as_secs_f64()) }
    pub fn with_prefix_timeout_secs(self, secs: f64) -> Self { Self { prefix_secs: sanitize_timeout(secs, DEFAULT_CHORD_TIMEOUT_SECS), ..self } }
    pub fn with_ambiguous_timeout_secs(self, secs: f64) -> Self { Self { ambiguous_secs: sanitize_timeout(secs, DEFAULT_AMBIGUOUS_TIMEOUT_SECS), ..self } }
    pub const fn prefix_timeout_secs(self) -> f64 { self.prefix_secs }
    pub const fn ambiguous_timeout_secs(self) -> f64 { self.ambiguous_secs }
    pub const fn timeout_for(self, has_exact_match: bool) -> f64 { if has_exact_match { self.ambiguous_secs } else { self.prefix_secs } }
}
/// Options for layout-aware stroke matching.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct MatchOptions { non_ascii_physical_fallback: bool }
impl MatchOptions {
    pub const fn logical_only() -> Self { Self { non_ascii_physical_fallback: false } }
    pub const fn with_non_ascii_physical_fallback(self, enabled: bool) -> Self { Self { non_ascii_physical_fallback: enabled } }
    pub const fn non_ascii_physical_fallback(self) -> bool { self.non_ascii_physical_fallback }
}
/// One exact-length candidate with capture metadata.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MatchedCandidate {
    pub action: Option<String>, pub capture: Option<CaptureSpec>, pub sequence: KeySequence,
}
/// Result of [`Keymap::match_strokes_with_options`].
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ResolvedMatch {
    pub exact: Vec<MatchedCandidate>,
    pub has_longer_prefix: bool,
    pub last_chord: Option<Chord>,
    pub used_physical_fallback: bool,
}
impl ResolvedMatch {
    pub fn is_empty(&self) -> bool { self.exact.is_empty() && !self.has_longer_prefix }
    pub fn to_stroke_match(&self) -> StrokeMatch { StrokeMatch {
        exact: self.exact.iter().map(|c| c.action.clone()).collect(),
        has_longer_prefix: self.has_longer_prefix, last_chord: self.last_chord,
    } }
}
fn is_combining_mark(c: char) -> bool { matches!(c, '\u{0300}'..='\u{036F}' | '\u{1AB0}'..='\u{1AFF}'
    | '\u{1DC0}'..='\u{1DFF}' | '\u{20D0}'..='\u{20FF}' | '\u{FE20}'..='\u{FE2F}') }
impl StrokeRef<'_> {
    /// Numeric count digit typed without shortcut modifiers (Shift allowed).
    pub fn count_digit(&self) -> Option<u8> {
        let m = self.ev.mods;
        if m.ctrl || m.alt || m.cmd || m.logo || self.key_modifier_state.hyper()
            || self.key_modifier_state.xkb_meta() || self.key_modifier_state.alt_graph()
        { return None; }
        match &self.ev.key {
            Key::Text(s) => match s.as_bytes() { [b @ b'0'..=b'9'] => Some(b - b'0'), _ => None },
            _ => None,
        }
    }
    /// Logical matching without the ASCII physical-key fallback.
    pub fn matches_logical(&self, chord: &Chord, platform: KeyPlatform) -> bool {
        if chord.matches_with(self.ev, self.key_base, None,
            Some(self.key_modifier_state), platform) { return true; }
        let Some(letter) = fold_ctrl_char_on(self.ev, platform) else { return false };
        let folded = KeyEvent { key: Key::Command(letter), mods: self.ev.mods };
        chord.matches_with(&folded, self.key_base, None, Some(self.key_modifier_state), platform)
    }
    /// US physical character for a non-ASCII logical key, when layout metadata qualifies.
    pub fn non_ascii_physical_char(&self, platform: KeyPlatform) -> Option<char> {
        if self.key_modifier_state.xkb_meta() || self.key_modifier_state.alt_graph() {
            return None;
        }
        let m = self.ev.mods;
        if (platform == KeyPlatform::Windows && m.ctrl && m.alt)
            || (platform == KeyPlatform::Mac && m.alt && !m.cmd && !m.ctrl && !m.logo)
            || self.key_base.is_some_and(|b| b.is_ascii())
        { return None; }
        let qualified = match &self.ev.key {
            Key::Text(t) => !t.is_empty()
                && t.chars().all(|c| !c.is_ascii() && !c.is_control() && !c.is_whitespace())
                && t.chars().any(|c| !is_combining_mark(c)),
            Key::Command(c) => !c.is_ascii() && !c.is_control() && !c.is_whitespace()
                && !is_combining_mark(*c),
            _ => false,
        };
        if !qualified { return None; }
        self.physical_key.and_then(crate::shortcuts::us_char).filter(|c| c.is_ascii())
    }
    /// Matches `chord` through the non-ASCII physical-key fallback.
    pub fn matches_non_ascii_fallback(&self, chord: &Chord, platform: KeyPlatform) -> bool {
        let Some(us) = self.non_ascii_physical_char(platform) else { return false; };
        chord.key() == ChordKey::Char(us)
            && chord.matches_with(self.ev, self.key_base, self.physical_key,
                Some(self.key_modifier_state), platform)
    }
}
fn is_modifier_or_lock(key: &Key) -> bool {
    matches!(key, Key::Modifier { .. } | Key::CapsLock | Key::NumLock | Key::ScrollLock)
}
fn is_bare_escape(stroke: &StrokeRef<'_>) -> bool {
    stroke.ev.key == Key::Escape && stroke.ev.mods.is_empty()
        && !stroke.key_modifier_state.hyper() && !stroke.key_modifier_state.xkb_meta()
        && !stroke.key_modifier_state.alt_graph()
}
fn is_pop_backspace(stroke: &StrokeRef<'_>, allow_shift: bool) -> bool {
    if stroke.ev.key != Key::Backspace { return false; }
    let m = stroke.ev.mods;
    !(m.ctrl || m.alt || m.cmd || m.logo || (!allow_shift && m.shift)
        || stroke.key_modifier_state.hyper() || stroke.key_modifier_state.xkb_meta()
        || stroke.key_modifier_state.alt_graph())
}
fn capture_char(stroke: &StrokeRef<'_>, platform: KeyPlatform) -> Option<char> {
    if stroke.key_modifier_state.xkb_meta() || stroke.key_modifier_state.hyper()
        || stroke.ev.mods.logo { return None; }
    let m = stroke.ev.mods;
    let is_win_altgr = platform == KeyPlatform::Windows && m.ctrl && m.alt;
    let is_altgr = is_win_altgr || (stroke.key_modifier_state.alt_graph() && !m.ctrl && !m.cmd);
    let is_mac_option = platform == KeyPlatform::Mac && m.alt && !m.cmd && !m.ctrl;
    if !is_altgr && !is_mac_option && (m.ctrl || m.cmd || m.alt) { return None; }
    match &stroke.ev.key {
        Key::Text(s) => {
            let mut it = s.chars(); let ch = it.next()?;
            it.next().is_none().then_some(ch)
        }
        _ => None,
    }
}
/// Action dispatched with an optional count and captured character.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct MatchedAction {
    pub action: String, pub count: Option<u32>, pub captured: Option<char>,
    pub used_physical_fallback: bool,
}
/// Outcome of one keymap/machine input step.
#[non_exhaustive]
#[derive(Clone, Debug, PartialEq)]
pub enum KeymapOutcome {
    Ignored, Pending, Cancelled, Unmatched, Unbound,
    Matched(MatchedAction),
    Flushed {
        keys: Vec<BufferedKey>, exact_len: Option<usize>, exact_match: Option<String>,
        count: Option<u32>,
    },
}
/// Outcome with side effects; flushed keys live in `outcome`, so `effects` only holds `WakeAt`
/// and `PendingChanged`.
#[derive(Clone, Debug, PartialEq)]
pub struct KeymapStep { pub outcome: KeymapOutcome, pub effects: Effects<ChordEffect> }
/// Borrowed snapshot of the machine's pending state for UI labels.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct PendingState<'a> {
    pub count: Option<u32>, pub strokes: &'a [BufferedKey],
    pub capture: Option<&'a PendingCapture>,
}
impl PendingState<'_> {
    pub const fn is_idle(&self) -> bool {
        self.count.is_none() && self.strokes.is_empty() && self.capture.is_none()
    }
    pub fn label(&self) -> Option<String> { self.label_on(KeyPlatform::current()) }
    pub fn label_on(&self, platform: KeyPlatform) -> Option<String> {
        if self.is_idle() { return None; }
        let mut out = String::new(); self.write_label_on(platform, &mut out); Some(out)
    }
    pub fn write_label_on(&self, platform: KeyPlatform, out: &mut String) {
        let mut wrote = false;
        if let Some(n) = self.count { write!(out, "{n}").ok(); wrote = true; }
        if let Some(cap) = self.capture {
            for chord in cap.trigger().chords() {
                if wrote { out.push(' '); }
                chord.write_label_on(platform, out); wrote = true;
            }
            out.push(' '); out.push_str(cap.hint());
        } else {
            for key in self.strokes {
                if wrote { out.push(' '); }
                key.chord.write_label_on(platform, out); wrote = true;
            }
        }
    }
}
impl fmt::Display for PendingState<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let mut wrote = false;
        if let Some(n) = self.count { write!(f, "{n}")?; wrote = true; }
        if let Some(cap) = self.capture {
            for chord in cap.trigger().chords() {
                if wrote { f.write_str(" ")?; }
                write!(f, "{chord}")?; wrote = true;
            }
            f.write_str(" ")?; f.write_str(cap.hint())
        } else {
            for key in self.strokes {
                if wrote { f.write_str(" ")?; }
                write!(f, "{}", key.chord)?; wrote = true;
            }
            Ok(())
        }
    }
}
fn effects_contain(effects: &Effects<ChordEffect>, pred: impl Fn(&ChordEffect) -> bool) -> bool {
    match effects {
        Effects::None => false,
        Effects::One(a) => pred(a),
        Effects::Two(a, b) => pred(a) || pred(b),
        Effects::Many(v) => v.iter().any(pred),
    }
}
fn push_effect(effects: &mut Effects<ChordEffect>, effect: ChordEffect) {
    if matches!(effect, ChordEffect::PendingChanged)
        && effects_contain(effects, |e| matches!(e, ChordEffect::PendingChanged))
    { return; }
    effects.push(effect);
}
fn extend_effects(effects: &mut Effects<ChordEffect>, more: Effects<ChordEffect>) {
    for effect in more { push_effect(effects, effect); }
}
fn step_into(machine: &mut ChordMachine, effects: &mut Effects<ChordEffect>, event: ChordEvent) {
    let produced = machine.step(event);
    extend_effects(effects, produced);
}
fn exact_action_from(
    keymap: &Keymap, strokes: &[StrokeRef<'_>], resolved: &KeyContext,
    root_to_leaf: &[&KeyContext], options: MatchOptions,
) -> Option<String> {
    let matched = keymap.match_strokes_with_options(strokes, resolved, root_to_leaf, options);
    let first = matched.exact.into_iter().next()?;
    if first.capture.is_some() { None } else { first.action }
}
/// Whether an input-method event cancels a pending sequence.
pub fn ime_cancels_pending(ev: &Ime) -> bool {
    match ev {
        Ime::Enabled => true,
        Ime::Preedit(s, _, _) | Ime::Commit(s) => !s.is_empty(),
        _ => false,
    }
}
impl Keymap {
    pub fn with_leader(mut self, leader: KeySequence) -> Self { self.leader = Some(leader); self }
    pub fn try_with_leader(mut self, spec: &str) -> Result<Self, KeymapError> { self.leader = Some(KeySequence::parse(spec)?); Ok(self) }
    pub fn set_leader(&mut self, leader: Option<KeySequence>) -> &mut Self { self.leader = leader; self }
    #[inline]
    pub fn leader(&self) -> Option<&KeySequence> { self.leader.as_ref() }
    pub fn parse_sequence(&self, spec: &str) -> Result<KeySequence, KeymapError> { KeySequence::parse_opt_leader(spec, self.leader.as_ref()) }
    pub fn parse_alternatives(&self, spec: &str) -> Result<KeyBindings, KeymapError> { KeyBindings::parse_alternatives_opt_leader(spec, self.leader.as_ref()) }
    pub fn timeout_policy(mut self, policy: ChordTimeoutPolicy) -> Self { self.timeout_policy = Some(policy); self }
    pub fn set_timeout_policy(&mut self, policy: ChordTimeoutPolicy) -> &mut Self { self.timeout_policy = Some(policy); self }
    pub fn chord_timeout_policy(&self) -> ChordTimeoutPolicy { self.timeout_policy
        .unwrap_or_else(|| ChordTimeoutPolicy::uniform(self.chord_timeout.as_secs_f64())) }
    #[inline]
    pub fn timeout_secs_for(&self, has_exact_match: bool) -> f64 { self.chord_timeout_policy().timeout_for(has_exact_match) }
    #[cfg_attr(any(debug_assertions, not(target_arch = "wasm32")), track_caller)]
    pub fn bind_in_mode(
        self, sequence: &str, mode: impl Into<String>, action: impl Into<String>,
    ) -> Self {
        match self.try_bind_in_mode(sequence, mode, action) {
            Ok(km) => km,
            Err(e) => super::sequence::invalid_literal(&e),
        }
    }
    pub fn try_bind_in_mode(
        mut self, sequence: &str, mode: impl Into<String>, action: impl Into<String>,
    ) -> Result<Self, KeymapError> {
        let seq = self.parse_sequence(sequence)?;
        self.bindings.push(KeyBinding::new(seq, action).in_mode(mode));
        Ok(self)
    }
    #[cfg_attr(any(debug_assertions, not(target_arch = "wasm32")), track_caller)]
    pub fn unbind_in_mode(mut self, sequence: &str, mode: impl Into<String>) -> Self {
        let seq = match self.parse_sequence(sequence) {
            Ok(seq) => seq,
            Err(e) => super::sequence::invalid_literal(&e),
        };
        self.bindings.push(KeyBinding::unbind(seq).in_mode(mode)); self
    }
    pub fn match_strokes_with_options(
        &self, strokes: &[StrokeRef<'_>], resolved: &KeyContext,
        root_to_leaf: &[&KeyContext], options: MatchOptions,
    ) -> ResolvedMatch {
        self.match_strokes_with_options_filtered(strokes, resolved, root_to_leaf, options, |_| false)
    }
    pub fn match_strokes_with_options_filtered(
        &self, strokes: &[StrokeRef<'_>], resolved: &KeyContext,
        root_to_leaf: &[&KeyContext], options: MatchOptions,
        suppress_first: impl Fn(Chord) -> bool,
    ) -> ResolvedMatch {
        if strokes.is_empty() || self.bindings.is_empty() { return ResolvedMatch::default(); }
        let platform = self.platform
            .or_else(|| strokes.iter().rev().find_map(|s| s.key_platform))
            .unwrap_or_else(KeyPlatform::current);
        let logical = self.match_options_pass(
            strokes, resolved, root_to_leaf, platform, false, &suppress_first,
        );
        if !logical.is_empty() { return logical; }
        if options.non_ascii_physical_fallback()
            && strokes.iter().any(|s| s.non_ascii_physical_char(platform).is_some())
        {
            let mut fallback = self.match_options_pass(
                strokes, resolved, root_to_leaf, platform, true, &suppress_first,
            );
            fallback.used_physical_fallback = !fallback.is_empty();
            return fallback;
        }
        ResolvedMatch::default()
    }
    fn match_options_pass(
        &self, strokes: &[StrokeRef<'_>], resolved: &KeyContext,
        root_to_leaf: &[&KeyContext], platform: KeyPlatform, physical_fallback: bool,
        suppress_first: &dyn Fn(Chord) -> bool,
    ) -> ResolvedMatch {
        let n = strokes.len();
        let mut exact: Vec<(Precedence, MatchedCandidate)> = Vec::new();
        let mut longer: Vec<(Precedence, &KeyBinding)> = Vec::new();
        for (idx, binding) in self.bindings.iter().enumerate() {
            if !binding.active_on(platform) || binding.sequence.len() < n { continue; }
            let chords = binding.sequence.chords();
            if n == 1 && suppress_first(chords[0]) { continue; }
            if !binding.when.as_ref().is_none_or(|p| p.matches(resolved)) { continue; }
            let matches_all = strokes.iter().zip(chords.iter()).all(|(s, c)| {
                s.matches_logical(c, platform)
                    || (physical_fallback && s.matches_non_ascii_fallback(c, platform))
            });
            if !matches_all { continue; }
            let prec = precedence_of(binding, idx, root_to_leaf);
            if chords.len() == n {
                exact.push((prec, MatchedCandidate {
                    action: binding.action.clone(),
                    capture: binding.capture_spec().cloned(),
                    sequence: binding.sequence.clone(),
                }));
            } else {
                longer.push((prec, binding));
            }
        }
        rune_core::sort::small_sort_unstable_by(&mut exact, |a, b| b.0 < a.0);
        rune_core::sort::small_sort_unstable_by(&mut longer, |a, b| b.0 < a.0);
        let mut prefix_chord: Option<Chord> = None;
        for (prec, binding) in &longer {
            if binding.action.is_none() { continue; }
            let unbound = longer.iter().any(|(other_prec, other)| {
                other_prec > prec && other.action.is_none()
                    && other.sequence.same_keys(&binding.sequence, platform)
            });
            if !unbound { prefix_chord = Some(binding.sequence.chords()[n - 1]); break; }
        }
        let has_longer_prefix = prefix_chord.is_some();
        let last_chord =
            prefix_chord.or_else(|| exact.first().map(|(_, c)| c.sequence.chords()[n - 1]));
        ResolvedMatch {
            exact: exact.into_iter().map(|(_, c)| c).collect(),
            has_longer_prefix, last_chord, used_physical_fallback: false,
        }
    }
}
impl ChordMachine {
    pub fn cancel_for_ime(&mut self) -> Effects<ChordEffect> { self.step(ChordEvent::Cancel) }
    pub fn handle_ime(&mut self, ev: &Ime) -> Effects<ChordEffect> { if ime_cancels_pending(ev) { self.cancel_for_ime() } else { Effects::none() } }
    pub fn pending_state(&self) -> PendingState<'_> {
        PendingState {
            count: self.pending_count(), strokes: self.pending_keys(),
            capture: self.pending_capture(),
        }
    }
    pub fn pending_label(&self) -> Option<String> { self.pending_state().label() }
    pub fn pending_label_on(&self, platform: KeyPlatform) -> Option<String> { self.pending_state().label_on(platform) }
    pub fn write_pending_label_on(&self, platform: KeyPlatform, out: &mut String) { self.pending_state().write_label_on(platform, out); }
    pub fn feed_key(
        &mut self, keymap: &Keymap, stroke: StrokeRef<'_>, key_fallback: Option<KeyFallback>,
        repeat: bool, scope: &PendingScope, root_to_leaf: &[&KeyContext], now: f64,
        options: MatchOptions,
    ) -> KeymapStep {
        let mut effects = Effects::none();
        if self.is_pending() && self.pending_scope() != Some(scope) {
            step_into(self, &mut effects, ChordEvent::Cancel);
        }
        let platform = keymap.platform.or(stroke.key_platform)
            .unwrap_or_else(KeyPlatform::current);
        let policy = self.timeout_policy.unwrap_or_else(|| keymap.chord_timeout_policy());
        if self.pending_capture().is_some() {
            if is_modifier_or_lock(&stroke.ev.key) || matches!(stroke.ev.key, Key::Dead(_))
                || repeat
            { return KeymapStep { outcome: KeymapOutcome::Ignored, effects }; }
            if is_bare_escape(&stroke) {
                step_into(self, &mut effects, ChordEvent::Cancel);
                return KeymapStep { outcome: KeymapOutcome::Cancelled, effects };
            }
            if is_pop_backspace(&stroke, true) {
                let has_exact = match &self.modal {
                    ModalPhase::Capturing(frame) => {
                        frame.prior_exact_lens.last().copied() == Some(frame.prior_keys.len())
                    }
                    _ => false,
                };
                let timeout_secs = policy.timeout_for(has_exact);
                let popped = self.step(ChordEvent::Pop { now, timeout_secs });
                extend_effects(&mut effects, popped);
                let outcome = if self.is_pending() { KeymapOutcome::Pending }
                    else { KeymapOutcome::Cancelled };
                return KeymapStep { outcome, effects };
            }
            if let Some(ch) = capture_char(&stroke, platform) {
                let accepted = self.pending_capture().is_some_and(|cap| cap.spec().matches(ch));
                if accepted && let Some((cap, used_physical_fallback)) = self.take_capture() {
                    push_effect(&mut effects, ChordEffect::PendingChanged);
                    return KeymapStep {
                        outcome: KeymapOutcome::Matched(MatchedAction {
                            action: cap.action().to_owned(), count: cap.count(),
                            captured: Some(ch), used_physical_fallback,
                        }),
                        effects,
                    };
                }
            }
            step_into(self, &mut effects, ChordEvent::Cancel);
            return KeymapStep { outcome: KeymapOutcome::Cancelled, effects };
        }
        if self.is_pending() {
            if is_modifier_or_lock(&stroke.ev.key) {
                return KeymapStep { outcome: KeymapOutcome::Ignored, effects };
            }
            if is_bare_escape(&stroke) {
                if repeat { return KeymapStep { outcome: KeymapOutcome::Ignored, effects }; }
                step_into(self, &mut effects, ChordEvent::Cancel);
                return KeymapStep { outcome: KeymapOutcome::Cancelled, effects };
            }
            if is_pop_backspace(&stroke, false) {
                let remaining = self.pending_len().saturating_sub(1);
                let has_exact = match self.state() {
                    ChordState::Pending { exact_lens, .. } => {
                        exact_lens.binary_search(&remaining).is_ok()
                    }
                    _ => false,
                };
                let timeout_secs = policy.timeout_for(has_exact);
                let popped = self.step(ChordEvent::Pop { now, timeout_secs });
                extend_effects(&mut effects, popped);
                let outcome = if self.is_pending() { KeymapOutcome::Pending }
                    else { KeymapOutcome::Cancelled };
                return KeymapStep { outcome, effects };
            }
        }
        if self.pending_len() == 0
            && let Some(count_effects) = self.try_push_count(&stroke, scope)
        {
            extend_effects(&mut effects, count_effects);
            return KeymapStep { outcome: KeymapOutcome::Pending, effects };
        }
        let matched = if self.pending_len() == 0 {
            keymap.match_strokes_with_options(
                std::slice::from_ref(&stroke), &scope.context, root_to_leaf, options,
            )
        } else {
            let keys = self.pending_keys();
            let mut strokes = Vec::with_capacity(keys.len() + 1);
            strokes.extend(keys.iter().map(|k| StrokeRef { key_platform: Some(platform), ..k.as_stroke() }));
            strokes.push(stroke);
            keymap.match_strokes_with_options(&strokes, &scope.context, root_to_leaf, options)
        };
        let ResolvedMatch { exact, has_longer_prefix, last_chord, used_physical_fallback } =
            matched;
        if has_longer_prefix {
            if !repeat && let Some(chord) = last_chord {
                let has_exact = exact.first().is_some_and(|c| c.action.is_some());
                let timeout_secs = policy.timeout_for(has_exact);
                let buffered = BufferedKey {
                    ev: stroke.ev.clone(), physical_key: stroke.physical_key,
                    key_base: stroke.key_base, key_modifier_state: stroke.key_modifier_state,
                    key_fallback, chord,
                };
                let buffered_effects = self.step(ChordEvent::Buffer {
                    key: buffered, has_exact_match: has_exact, scope: scope.clone(),
                    now, timeout_secs,
                });
                if self.is_pending() {
                    self.pending_platform = stroke.key_platform.or(self.pending_platform);
                }
                extend_effects(&mut effects, buffered_effects);
                let outcome = if self.is_pending() { KeymapOutcome::Pending } else { KeymapOutcome::Cancelled };
                return KeymapStep { outcome, effects };
            } else if self.is_pending() {
                return KeymapStep { outcome: KeymapOutcome::Ignored, effects };
            }
        }
        if let Some(first) = exact.into_iter().next() {
            let count = self.pending_count();
            return match first.action {
                Some(action) => {
                    if let Some(spec) = first.capture {
                        let started = self.begin_capture_inner(
                            action, spec, first.sequence, scope.clone(), used_physical_fallback,
                        );
                        self.pending_platform = stroke.key_platform.or(self.pending_platform);
                        extend_effects(&mut effects, started);
                        KeymapStep { outcome: KeymapOutcome::Pending, effects }
                    } else {
                        let completed = self.step(ChordEvent::Completed);
                        extend_effects(&mut effects, completed);
                        KeymapStep { outcome: KeymapOutcome::Matched(MatchedAction {
                            action, count, captured: None, used_physical_fallback,
                        }), effects }
                    }
                }
                None => {
                    let completed = self.step(ChordEvent::Completed);
                    extend_effects(&mut effects, completed);
                    KeymapStep { outcome: KeymapOutcome::Unbound, effects }
                }
            };
        }
        if self.pending_len() > 0 {
            let count = self.pending_count();
            let mismatch = self.step(ChordEvent::Mismatch { scope_matches: true });
            let mut flushed_keys = Vec::new();
            let mut exact_len = None;
            let mut saw_flush = false;
            for effect in mismatch {
                match effect {
                    ChordEffect::Flush { keys, exact_len: len } => {
                        flushed_keys = keys; exact_len = len; saw_flush = true;
                    }
                    other => push_effect(&mut effects, other),
                }
            }
            if !saw_flush {
                return KeymapStep { outcome: KeymapOutcome::Unmatched, effects };
            }
            let exact_match = exact_len.and_then(|n| {
                let strokes: Vec<StrokeRef<'_>> = flushed_keys[..n].iter()
                    .map(|k| StrokeRef { key_platform: Some(platform), ..k.as_stroke() }).collect();
                exact_action_from(keymap, &strokes, &scope.context, root_to_leaf, options)
            });
            KeymapStep {
                outcome: KeymapOutcome::Flushed {
                    keys: flushed_keys, exact_len, exact_match, count,
                },
                effects,
            }
        } else if self.pending_count().is_some() {
            step_into(self, &mut effects, ChordEvent::Cancel);
            KeymapStep { outcome: KeymapOutcome::Cancelled, effects }
        } else {
            KeymapStep { outcome: KeymapOutcome::Unmatched, effects }
        }
    }
    pub fn poll_timeout(
        &mut self, keymap: &Keymap, attempt: Attempt, now: f64,
        scope: &PendingScope, root_to_leaf: &[&KeyContext], options: MatchOptions,
    ) -> KeymapStep {
        let scope_matches = self.pending_scope() == Some(scope);
        let count = self.pending_count();
        let flush_platform = keymap.platform.or(self.pending_platform);
        let due = scope_matches && self.pending_attempt() == Some(attempt)
            && self.pending_deadline().is_some_and(|d| now >= d);
        let prior_exact_lens = if due { match self.state() {
            ChordState::Pending { exact_lens, .. } => exact_lens.clone(), _ => Vec::new(),
        } } else { Vec::new() };
        let mut effects = Effects::none();
        let due_effects = self.step(ChordEvent::Due { attempt, now, scope_matches });
        let mut flushed: Option<(Vec<BufferedKey>, Option<usize>)> = None;
        for effect in due_effects {
            match effect {
                ChordEffect::Flush { keys, exact_len } => flushed = Some((keys, exact_len)),
                other => push_effect(&mut effects, other),
            }
        }
        let Some((mut keys, exact_len)) = flushed else {
            if effects_contain(&effects, |e| matches!(e, ChordEffect::PendingChanged)) {
                return KeymapStep { outcome: KeymapOutcome::Cancelled, effects };
            }
            return KeymapStep { outcome: KeymapOutcome::Ignored, effects };
        };
        let Some(n) = exact_len else { return KeymapStep {
            outcome: KeymapOutcome::Flushed { keys, exact_len: None, exact_match: None, count }, effects,
        }; };
        let matched = {
            let strokes: Vec<StrokeRef<'_>> = keys[..n].iter()
                .map(|k| StrokeRef { key_platform: flush_platform, ..k.as_stroke() }).collect();
            keymap.match_strokes_with_options(&strokes, &scope.context, root_to_leaf, options)
        };
        let used_physical_fallback = matched.used_physical_fallback;
        let mut candidates = matched.exact.into_iter();
        if n == keys.len() {
            if let Some(first) = candidates.next() {
                let Some(action) = first.action else {
                    return KeymapStep { outcome: KeymapOutcome::Unbound, effects };
                };
                let Some(spec) = first.capture else {
                    return KeymapStep {
                        outcome: KeymapOutcome::Matched(MatchedAction {
                            action, count, captured: None, used_physical_fallback,
                        }),
                        effects,
                    };
                };
                keys.pop();
                let mut prior_lens = prior_exact_lens;
                prior_lens.retain(|&len| len <= keys.len());
                let started = self.enter_capture_with_prior(
                    action, spec, first.sequence, count, keys, prior_lens, scope.clone(),
                    used_physical_fallback,
                );
                self.pending_platform = flush_platform;
                extend_effects(&mut effects, started);
                return KeymapStep { outcome: KeymapOutcome::Pending, effects };
            }
            return KeymapStep {
                outcome: KeymapOutcome::Flushed { keys, exact_len: Some(n), exact_match: None, count },
                effects,
            };
        }
        let exact_match = candidates.next().and_then(|first| {
            if first.capture.is_some() { None } else { first.action }
        });
        KeymapStep {
            outcome: KeymapOutcome::Flushed { keys, exact_len: Some(n), exact_match, count },
            effects,
        }
    }
}