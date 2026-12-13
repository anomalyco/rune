//! A streaming text's word reveal: `Idle` with every word shown, `Fading` the words that
//! arrived since, and the window's chain of them, which makes one chunk's words cross texts in
//! reading order.
//!
//! A commit says what a text's content is now (`commit/apply.rs`), a frame tick says how far its
//! clock has run (`motion/tracks.rs`), a clock change moves its word times
//! (`motion/loop_clock.rs`), and the node leaving keeps the state for a return, dropping the
//! oldest past `REVEALS_KEPT` (`commit/prune.rs`). A zero-duration reveal settles even a
//! retained fade on the commit that requests it.
use crate::machine::Effects;

/// How a text arrived at one commit.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::runtime) enum Arrival {
    /// It was here at the last commit.
    Kept,
    /// It is new and shows whole: the commit lands its changes (`Tx::instant`), no input caused
    /// it (`Tx::unprompted`), or it mounted inside a remounting row.
    Landed,
    /// It is new while its entrance still plays: its words fade in from none.
    Entering,
    /// Its content was replaced, cut, or explicitly landed (`Tx::instant`, `El::reveal(0.0)`).
    /// Drop pending fades and show the current text whole.
    Replaced,
}

/// What a commit, a frame tick or a clock change says about one streaming text.
pub(in crate::runtime) enum RevealEvent<'a> {
    /// A commit: its content now ends at `content.len()` bytes.
    Commit {
        content: &'a str,
        /// Seconds each unit fades in over (`TextSpec::reveal`, or the reduced-motion fade).
        fade: f32,
        /// Whether fade starts are scheduled per whitespace-delimited word or per Unicode
        /// extended grapheme cluster.
        unit: crate::el::RevealUnit,
        arrival: Arrival,
        /// The window's chain of streaming units, for a text on the window's clock; `None` for
        /// one on its own (`El::time_scale`), which queues behind nothing.
        chain: Option<&'a RevealChain>,
        now: f64,
        reduced_motion: bool,
    },
    /// A frame ticked `now` on the text's clock.
    Tick { now: f64 },
    /// The text's clock changed scale: its unit times move by `shift`.
    Shift { shift: f64 },
}

/// What a transition asks the caller to carry out.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(in crate::runtime) enum RevealEffect {
    /// A word starts fading at this time; the window's chain queues the next text behind it.
    Started(f64),
}

/// Deterministic 64-bit hash of a text prefix `bytes` for rewrite detection.
#[inline]
pub(in crate::runtime) fn prefix_hash(bytes: &[u8]) -> u64 {
    use std::hash::Hasher;
    let mut h = rune_motion::Fx::default();
    h.write(bytes);
    h.finish()
}

/// One scheduled streaming word or grapheme cluster still fading in.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(in crate::runtime) struct FadingUnit {
    pub(in crate::runtime) start: f64,
    pub(in crate::runtime) byte: u32,
    pub(in crate::runtime) fade: f32,
}

impl FadingUnit {
    #[inline]
    pub(in crate::runtime) const fn new(byte: u32, start: f64, fade: f32) -> Self {
        Self { start, byte, fade }
    }
}

#[cfg(target_pointer_width = "64")]
const _: () = assert!(std::mem::size_of::<FadingUnit>() == 16);

/// A streaming text's word reveal.
#[derive(Clone, Debug)]
pub(in crate::runtime) enum RevealPhase {
    /// Caught up: `shown` bytes of its content are visible and no word fades.
    Idle { shown: usize, prefix_hash: u64 },
    /// The units in `words` (oldest first) fade in over each entry's `fade` duration; the text
    /// shows the first `shown` bytes whole. Never empty: a commit with no new words leaves the
    /// phase `Idle`.
    Fading {
        shown: usize,
        prefix_hash: u64,
        words: Vec<FadingUnit>,
    },
}

impl Default for RevealPhase {
    fn default() -> Self { RevealPhase::Idle { shown: 0, prefix_hash: prefix_hash(b"") } }
}

impl RevealPhase {
    /// The state after `event`, and the effects the caller carries out.
    pub(in crate::runtime) fn step(&mut self, event: RevealEvent<'_>) -> Effects<RevealEffect> {
        match event {
            RevealEvent::Tick { now } => {
                // Drop the words that have finished: their alpha is 1 whatever their entry says,
                // so `Fade::alpha` reads 1 for every byte before the first still-fading word.
                // Only once every word has shown does the phase go back to `Idle`: the front of
                // the list leaving alone would move `shown` backwards.
                let caught_up = if let RevealPhase::Fading { shown, prefix_hash, words } = self {
                    prune_finished(words, now);
                    words.is_empty().then_some((*shown, *prefix_hash))
                } else {
                    None
                };
                if let Some((shown, prefix_hash)) = caught_up { *self = RevealPhase::Idle { shown, prefix_hash }; }
                Effects::none()
            }
            RevealEvent::Shift { shift } => {
                if let RevealPhase::Fading { words, .. } = self {
                    for w in words { w.start += shift; }
                }
                Effects::none()
            }
            RevealEvent::Commit { content, fade, unit, arrival, chain, now, reduced_motion } => {
                self.commit(content, fade, unit, arrival, chain, now, reduced_motion)
            }
        }
    }

    /// A commit's news about the text: its content ends at `content.len()` bytes, and `arrival`
    /// says how it got there.
    #[allow(clippy::too_many_arguments)]
    fn commit(
        &mut self,
        content: &str,
        fade: f32,
        unit: crate::el::RevealUnit,
        arrival: Arrival,
        chain: Option<&RevealChain>,
        now: f64,
        reduced_motion: bool,
    ) -> Effects<RevealEffect> {
        use crate::el::RevealUnit;
        // The units a commit keeps and the byte its fade had already consumed.
        let (mut words, from) = match arrival {
            Arrival::Kept => match std::mem::take(self) {
                RevealPhase::Idle { shown, .. } => (Vec::new(), shown),
                RevealPhase::Fading { shown, words, .. } => (words, shown),
            },
            Arrival::Entering => (Vec::new(), 0),
            Arrival::Landed | Arrival::Replaced => (Vec::new(), content.len()),
        };
        // Finished units are fully shown under their own scheduled duration, so dropping them
        // bounds the list to the units still fading and leaves every byte's alpha continuous.
        prune_finished(&mut words, now);
        let mut effects = Effects::none();
        if content.len() > from && fade > 0.0 {
            let mut starts = Vec::new();
            match unit {
                RevealUnit::Word => word_starts(content, from, &mut starts),
                RevealUnit::Grapheme => grapheme_starts(content, from, &mut starts),
            }
            // A unit continuing across the old end keeps its time. New units wait behind every
            // streaming text's newest unit, taken in reading order, so one edge moves down the
            // page: a chunk spanning several paragraphs or list items fades them one after
            // another, never all at once. Only while the newest unit is still fading: texts
            // mounting at once behind a long run (a remount, a restored turn) fade together as
            // before, never waiting through still frames.
            let own = words.last().map_or(now, |w| w.start.max(now));
            let chain_at = chain.map_or(now, |chain| chain.start(now, fade));
            let stagger = match unit {
                RevealUnit::Word => {
                    let queued = ((chain_at - now) / 0.0055) as usize;
                    let pending = words.iter().filter(|w| w.start > now).count() + starts.len() + queued;
                    if reduced_motion {
                        0.0
                    } else {
                        let k = (pending as f32 / 24.0).clamp(0.0, 1.0);
                        (0.020 + (0.0055 - 0.020) * k) as f64
                    }
                }
                RevealUnit::Grapheme => {
                    const GRAPHEME_STAGGER_MAX: f32 = 0.020;
                    const GRAPHEME_STAGGER_MID: f32 = 0.004;
                    const GRAPHEME_BURST_BUDGET: f64 = 0.45;
                    let queued = ((chain_at - now).max(0.0) / f64::from(GRAPHEME_STAGGER_MID)) as usize;
                    let pending = words.iter().filter(|w| w.start > now).count() + starts.len() + queued;
                    if reduced_motion {
                        0.0
                    } else {
                        let k = (pending as f32 / 48.0).clamp(0.0, 1.0);
                        let base = f64::from(GRAPHEME_STAGGER_MAX + (GRAPHEME_STAGGER_MID - GRAPHEME_STAGGER_MAX) * k);
                        if pending > 1 {
                            base.min(GRAPHEME_BURST_BUDGET / pending as f64)
                        } else {
                            base
                        }
                    }
                }
            };
            let mut tn = if chain_at > own {
                chain_at + stagger
            } else if unit == RevealUnit::Grapheme && words.last().is_some_and(|w| w.start >= now) {
                own + stagger
            } else {
                own
            };
            for b in starts {
                words.push(FadingUnit::new(b, tn, fade));
                tn += stagger;
            }
            if let (true, Some(last)) = (chain.is_some(), words.last()) {
                // A text on its own clock keeps its units to itself, and so does the chain.
                effects.push(RevealEffect::Started(last.start));
            }
        }
        let next_hash = prefix_hash(content.as_bytes());
        *self = if words.is_empty() {
            RevealPhase::Idle { shown: content.len(), prefix_hash: next_hash }
        } else {
            RevealPhase::Fading { shown: content.len(), prefix_hash: next_hash, words }
        };
        effects
    }

    /// Every word caught up: nothing fades.
    pub(in crate::runtime) fn fading(&self) -> bool { matches!(self, RevealPhase::Fading { .. }) }

    /// The byte its words have been shown up to.
    pub(in crate::runtime) fn shown(&self) -> usize {
        match *self {
            RevealPhase::Idle { shown, .. } | RevealPhase::Fading { shown, .. } => shown,
        }
    }

    /// Hash of the `shown` content prefix from the last commit.
    pub(in crate::runtime) fn prefix_hash(&self) -> u64 {
        match *self {
            RevealPhase::Idle { prefix_hash, .. } | RevealPhase::Fading { prefix_hash, .. } => prefix_hash,
        }
    }

    /// Nothing fading, and `end` bytes of content are all shown: a memo or a cache holding this
    /// text holds what the text draws.
    #[cfg(test)]
    pub(in crate::runtime) fn caught_up(&self, end: usize) -> bool { !self.fading() && self.shown() == end }

    /// Nothing fading, and `content` matches both `shown` byte length and `prefix_hash` so an
    /// equal-length rewrite never skips `commit_reveal`.
    pub(in crate::runtime) fn caught_up_content(&self, content: &str) -> bool {
        matches!(
            *self,
            RevealPhase::Idle { shown, prefix_hash: h }
                if shown == content.len() && h == prefix_hash(content.as_bytes())
        )
    }

    /// The units still fading, oldest first; empty when the text has caught up.
    #[cfg(test)]
    pub(in crate::runtime) fn words(&self) -> &[FadingUnit] {
        match self {
            RevealPhase::Idle { .. } => &[],
            RevealPhase::Fading { words, .. } => words,
        }
    }

    /// The fade it is in, for paint to carry over a piece's glyphs: taken once per piece, so no
    /// glyph looks at the phase again.
    pub(in crate::runtime) fn fade(&self) -> Option<Fade<'_>> {
        match self {
            RevealPhase::Fading { words, .. } => Some(Fade { words }),
            RevealPhase::Idle { .. } => None,
        }
    }
}

/// The units still fading and how long each takes.
#[derive(Clone, Copy, Debug)]
pub(in crate::runtime) struct Fade<'a> {
    words: &'a [FadingUnit],
}

impl Fade<'_> {
    /// Start byte of the earliest scheduled unit still fading, or `None` when none remain.
    ///
    /// Scheduled units append in ascending source order and completed leading entries are pruned,
    /// so [`Self::alpha`] is `1.0` for every source byte strictly below this offset.
    #[inline]
    pub(in crate::runtime) fn first_fading_byte(self) -> Option<u32> {
        self.words.first().map(|w| w.byte)
    }

    /// The alpha of `byte`'s word, `now` on the text's clock: 1 anywhere no word fades.
    pub(in crate::runtime) fn alpha(self, byte: u32, now: f64) -> f32 {
        let i = self.words.partition_point(|w| w.byte <= byte);
        if i == 0 { return 1.0; }
        let w = self.words[i - 1];
        if w.fade <= 0.0 {
            return if now >= w.start { 1.0 } else { 0.0 };
        }
        ease_out(((now - w.start) / f64::from(w.fade)) as f32)
    }

    /// Largest remaining fade fraction (`1.0 - alpha`, in `0.0..=1.0`) across still-fading units.
    pub(in crate::runtime) fn remaining(self, now: f64) -> f32 {
        self.words
            .iter()
            .map(|w| {
                if w.fade <= 0.0 {
                    if now >= w.start { 0.0 } else { 1.0 }
                } else {
                    1.0 - ease_out(((now - w.start) / f64::from(w.fade)) as f32)
                }
            })
            .fold(0.0, f32::max)
    }

    /// Byte offset of the first scheduled unit that has not yet started appearing (`alpha <= 0.0`)
    /// at `now`, or `None` once every scheduled unit has started appearing.
    pub(in crate::runtime) fn visible_cutoff(self, now: f64) -> Option<usize> {
        self.words
            .iter()
            .find(|w| !unit_visible(w.start, now, w.fade))
            .map(|w| w.byte as usize)
    }
}

#[inline]
fn unit_visible(t0: f64, now: f64, fade: f32) -> bool {
    if fade <= 0.0 {
        now >= t0
    } else {
        ease_out(((now - t0) / f64::from(fade)) as f32) > 0.0
    }
}

/// The window's chain of streaming words: the newest word's start, which the next text's words
/// queue behind.
///
/// It holds a start only while a run still fades: a start more than one fade ahead is a run
/// longer than a fade, and the texts behind it fade together rather than wait it out. A run
/// that ended is replaced by the next word's start, so the chain never drifts into the past.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(in crate::runtime) struct RevealChain {
    until: f64,
}

impl RevealChain {
    /// Where `now`'s first new word starts: behind the newest one while it still fades, else
    /// now.
    pub(in crate::runtime) fn start(self, now: f64, fade: f32) -> f64 {
        if self.until - now > f64::from(fade) { now } else { self.until.max(now) }
    }

    /// `at` is a word's start: the chain reaches no further back than it.
    pub(in crate::runtime) fn started(&mut self, at: f64) { self.until = self.until.max(at); }

    /// The newest streaming word's start.
    #[cfg(test)]
    pub(in crate::runtime) fn until(self) -> f64 { self.until }
}

/// Where each word of `s` after `from` starts, as byte offsets.
fn word_starts(s: &str, from: usize, out: &mut Vec<u32>) {
    // The byte just before `from` says whether a new word can start there: an SSE chunk that
    // splits a word (`"hel"` then `"lo"`) continues the word already fading rather than
    // restarting its fade mid-word.
    let mut prev_space = s.get(..from).and_then(|p| p.chars().next_back()).is_none_or(char::is_whitespace);
    for (i, c) in s[from..].char_indices() {
        let space = c.is_whitespace();
        if !space && prev_space {
            out.push((from + i) as u32);
        }
        prev_space = space;
    }
}

/// First extended grapheme cluster boundary in `s` at or after `from`: returns `from` when `from`
/// is already a boundary, or skips past a grapheme that began before `from` (combining marks,
/// ZWJ sequences, regional indicator pairs) so a continuing cluster never restarts mid-grapheme.
fn next_grapheme_start(s: &str, from: usize) -> usize {
    use unicode_segmentation::{GraphemeCursor, GraphemeIncomplete};
    if from == 0 || from >= s.len() {
        return from.min(s.len());
    }
    let mut cursor = GraphemeCursor::new(from, s.len(), true);
    let is_boundary = loop {
        match cursor.is_boundary(s, 0) {
            Ok(b) => break b,
            Err(GraphemeIncomplete::PreContext(n)) => cursor.provide_context(&s[..n], 0),
            Err(_) => break true,
        }
    };
    if is_boundary {
        return from;
    }
    loop {
        match cursor.next_boundary(s, 0) {
            Ok(Some(next)) => return next,
            Ok(None) => return s.len(),
            Err(GraphemeIncomplete::PreContext(n)) => cursor.provide_context(&s[..n], 0),
            Err(_) => return s.len(),
        }
    }
}

/// Where each non-whitespace extended grapheme cluster of `s` at or after `from` starts, as byte
/// offsets.
fn grapheme_starts(s: &str, from: usize, out: &mut Vec<u32>) {
    use unicode_segmentation::UnicodeSegmentation;
    let start = next_grapheme_start(s, from);
    if start >= s.len() {
        return;
    }
    for (rel, g) in s[start..].grapheme_indices(true) {
        if !g.chars().all(char::is_whitespace) {
            out.push((start + rel) as u32);
        }
    }
}

/// Drops the leading words that have finished fading at `now`. Their alpha is already 1, so
/// removing them changes no byte's alpha; it bounds the list to the words still fading.
fn prune_finished(words: &mut Vec<FadingUnit>, now: f64) {
    let done = words
        .iter()
        .take_while(|w| if w.fade <= 0.0 { now >= w.start } else { now - w.start >= f64::from(w.fade) })
        .count();
    if done > 0 {
        words.drain(..done);
    }
}

/// A word's fade curve: fast in, easing to full.
fn ease_out(x: f32) -> f32 {
    let x = x.clamp(0.0, 1.0);
    1.0 - (1.0 - x) * (1.0 - x) * (1.0 - x)
}

#[cfg(test)]
mod unit_tests {
    use super::*;

    #[test]
    fn a_word_split_across_chunks_continues_instead_of_restarting() {
        let mut starts = Vec::new();
        word_starts("hello", 3, &mut starts);
        assert!(starts.is_empty(), "`hel` + `lo` is one word, so no fade restarts mid-word: {starts:?}");
        word_starts("hello world", 3, &mut starts);
        assert_eq!(starts, [6], "a space still starts the next word");
        let mut unicode = Vec::new();
        word_starts("héllo there", "hé".len(), &mut unicode);
        assert_eq!(unicode, ["héllo ".len() as u32], "a split after a multibyte character also continues");
    }

    #[test]
    fn a_tick_drops_the_words_that_have_finished() {
        let mut phase = RevealPhase::Fading {
            shown: 12,
            prefix_hash: 0,
            words: vec![FadingUnit::new(0, 0.0, 0.1), FadingUnit::new(5, 0.05, 0.1), FadingUnit::new(9, 0.3, 0.1)],
        };
        phase.step(RevealEvent::Tick { now: 0.2 });
        assert_eq!(phase.words(), [FadingUnit::new(9, 0.3, 0.1)], "only the still-fading word is kept");
        assert_eq!(phase.shown(), 12, "shown never moves backwards");
        let fade = phase.fade().expect("one word still fades");
        assert_eq!(fade.alpha(0, 0.2), 1.0, "a dropped word is simply full alpha");
        assert_eq!(fade.alpha(5, 0.2), 1.0);
        phase.step(RevealEvent::Tick { now: 0.5 });
        assert!(!phase.fading(), "every word finished, so the phase is idle");
        assert_eq!(phase.shown(), 12);
    }

    #[test]
    fn a_commit_drops_the_words_that_finished_before_appending() {
        let mut phase = RevealPhase::Fading {
            shown: 10,
            prefix_hash: prefix_hash(b"0123456789"),
            words: vec![FadingUnit::new(0, 0.0, 0.1), FadingUnit::new(5, 0.05, 0.1)],
        };
        phase.step(RevealEvent::Commit {
            content: "0123456789 next",
            fade: 0.1,
            unit: crate::el::RevealUnit::Word,
            arrival: Arrival::Kept,
            chain: None,
            now: 0.2,
            reduced_motion: false,
        });
        assert_eq!(phase.words(), [FadingUnit::new(11, 0.2, 0.1)], "the finished words left and the new word started");
        assert_eq!(phase.shown(), "0123456789 next".len());
        let fade = phase.fade().expect("the new word fades");
        assert_eq!(fade.alpha(0, 0.2), 1.0, "the dropped words keep their full alpha");
    }

    #[test]
    fn grapheme_starts_keep_combining_marks_and_zwj_clusters_intact() {
        let s = "e\u{0301}👨‍👩‍👧‍👦!";
        let mut starts = Vec::new();
        grapheme_starts(s, 0, &mut starts);
        assert_eq!(starts, [0, "e\u{0301}".len() as u32, "e\u{0301}👨‍👩‍👧‍👦".len() as u32]);

        // Appending a combining mark onto an already-started base continues that cluster.
        let mut cont = Vec::new();
        grapheme_starts("e\u{0301}!", 1, &mut cont);
        assert_eq!(cont, ["e\u{0301}".len() as u32]);

        // Appending a ZWJ continuation onto an emoji continues that cluster without splitting.
        let mut zwj = Vec::new();
        grapheme_starts("👩\u{200d}🚀!", "👩".len(), &mut zwj);
        assert_eq!(zwj, ["👩\u{200d}🚀".len() as u32]);
    }

    #[test]
    fn grapheme_mode_schedules_unspaced_cjk_append_and_accelerates_long_bursts() {
        let mut phase = RevealPhase::default();
        let burst = "山河日月".repeat(64);
        phase.step(RevealEvent::Commit {
            content: &burst,
            fade: 0.16,
            unit: crate::el::RevealUnit::Grapheme,
            arrival: Arrival::Kept,
            chain: None,
            now: 0.0,
            reduced_motion: false,
        });
        assert_eq!(phase.words().len(), 256, "each CJK grapheme gets its own fade start");
        let burst_step = phase.words()[1].start - phase.words()[0].start;
        let burst_span = phase.words().last().unwrap().start - phase.words()[0].start;
        assert!(burst_step > 0.0, "grapheme starts are strictly increasing");
        assert!(burst_span <= 0.46, "long burst accelerates to catch up gracefully: span={burst_span}");

        // After the burst finishes, appending unspaced CJK schedules 2 new starts at smoother pace.
        phase.step(RevealEvent::Tick { now: 2.0 });
        assert!(!phase.fading());
        let mut full = burst;
        full.push_str("星辰");
        phase.step(RevealEvent::Commit {
            content: &full,
            fade: 0.16,
            unit: crate::el::RevealUnit::Grapheme,
            arrival: Arrival::Kept,
            chain: None,
            now: 2.0,
            reduced_motion: false,
        });
        assert_eq!(phase.words().len(), 2, "appended unspaced CJK schedules 2 new fade starts");
        let short_step = phase.words()[1].start - phase.words()[0].start;
        assert!(short_step > burst_step * 5.0, "short append paces slower ({short_step}) than 256-char burst ({burst_step})");
    }

    #[test]
    fn visible_cutoff_tracks_first_unstarted_unit() {
        let phase = RevealPhase::Fading {
            shown: 11,
            prefix_hash: 0,
            words: vec![FadingUnit::new(0, 0.0, 0.1), FadingUnit::new(6, 0.05, 0.1)],
        };
        let fade = phase.fade().unwrap();
        assert_eq!(fade.visible_cutoff(0.0), Some(0));
        assert_eq!(fade.visible_cutoff(0.02), Some(6));
        assert_eq!(fade.visible_cutoff(0.05), Some(6));
        assert_eq!(fade.visible_cutoff(0.06), None);
    }

    #[test]
    fn first_fading_byte_advances_as_settled_prefix_prunes() {
        let mut phase = RevealPhase::Fading {
            shown: 18,
            prefix_hash: 0,
            words: vec![
                FadingUnit::new(0, 0.0, 0.1),
                FadingUnit::new(6, 0.05, 0.1),
                FadingUnit::new(12, 0.25, 0.1),
            ],
        };
        assert_eq!(phase.fade().unwrap().first_fading_byte(), Some(0));

        phase.step(RevealEvent::Tick { now: 0.2 });
        let fade = phase.fade().expect("trailing word still fading");
        assert_eq!(fade.first_fading_byte(), Some(12));
        for b in 0..12 {
            assert_eq!(fade.alpha(b, 0.2), 1.0, "byte {b} < 12 must have alpha 1.0");
        }
        assert!(fade.alpha(12, 0.2) < 1.0);

        phase.step(RevealEvent::Tick { now: 0.4 });
        assert!(phase.fade().is_none());
    }
    #[test]
    fn per_word_fade_keeps_in_flight_alpha_continuous_and_prefix_rewrite_replaces() {
        use crate::runtime::motion::tracks::MotionState;
        use rune_motion::NodeId;

        let mut phase = RevealPhase::default();
        phase.step(RevealEvent::Commit {
            content: "alpha beta",
            fade: 0.15,
            unit: crate::el::RevealUnit::Word,
            arrival: Arrival::Entering,
            chain: None,
            now: 0.0,
            reduced_motion: true,
        });
        let alpha_before = phase.fade().unwrap().alpha(0, 0.09);
        phase.step(RevealEvent::Commit {
            content: "alpha beta gamma",
            fade: 0.30,
            unit: crate::el::RevealUnit::Word,
            arrival: Arrival::Kept,
            chain: None,
            now: 0.09,
            reduced_motion: false,
        });
        let fade = phase.fade().unwrap();
        let alpha_after = fade.alpha(0, 0.09);
        assert!(
            (alpha_after - alpha_before).abs() < 1e-6,
            "existing word alpha jumped on fade duration change: {alpha_before} -> {alpha_after}"
        );
        assert_eq!(fade.alpha(0, 0.20), 1.0);
        let gamma_alpha = fade.alpha(11, 0.20);
        assert!(gamma_alpha > 0.1 && gamma_alpha < 0.9, "new word uses 0.30 s fade: {gamma_alpha}");

        let mut motion = MotionState::new();
        let id = NodeId(99);
        motion.commit_reveal(id, "aaaa", 0.25, crate::el::RevealUnit::Word, 0.0, false, false, true, false, false, false);
        motion.commit_reveal(id, "aaaa bbbb cccc", 0.25, crate::el::RevealUnit::Word, 0.1, false, true, false, false, false, false);
        assert!(motion.reveal_fading(id), "appended chunk fades");
        motion.commit_reveal(id, "xxxx yyyy zzzz", 0.25, crate::el::RevealUnit::Word, 0.12, false, true, false, false, false, false);
        assert!(
            !motion.reveal_fading(id) && motion.reveal_caught_up(id, 14),
            "equal-length prefix rewrite must replace stale fading word offsets"
        );
    }
}
