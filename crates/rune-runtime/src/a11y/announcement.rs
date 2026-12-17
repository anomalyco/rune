//! Window-scoped live-region announcement queue (`Tx::announce`).

/// Maximum pending announcements retained per politeness lane behind the active slot.
/// Bounding each lane independently keeps memory `O(1)` under bursty handlers while ensuring
/// polite traffic can never evict assertive alerts.
#[doc(hidden)] pub const MAX_QUEUED_PER_LANE: usize = 8;

/// Soft ceiling on retained settled-region deduplication entries per window. Currently mounted
/// settled regions are never evicted; only unmounted historical entries are pruned down to this
/// bound at the end of a commit pass.
const MAX_SETTLED_REGIONS: usize = 256;

/// `Tx::announce`'s window-scoped live-region state, which draws nothing.
///
/// Within an undelivered frame/delivery cycle, `LiveRegion::Assertive` preempts an undelivered
/// `LiveRegion::Polite` slot (pushing the displaced message back to the front of its polite lane),
/// and additional announcements queue in bounded per-politeness FIFO lanes (`Assertive` strictly
/// ahead of `Polite`). Native `a11y_update` drains one announcement per update so asynchronous
/// assistive clients (UIA, AT-SPI, TalkBack) can read the active node before it advances. `said`
/// flips parity on each delivered transition so repeating the same words still changes the name.
#[derive(Clone, Debug, PartialEq)]
#[doc(hidden)] pub struct Announcement {
    text: String,
    how: crate::LiveRegion,
    said: u32,
    at: Option<crate::time::Instant>,
    delivered: bool,
    frame_sealed: bool,
    pending_assertive: std::collections::VecDeque<String>,
    pending_polite: std::collections::VecDeque<String>,
    /// `NodeId -> (settled_attempt, last_seen_commit_gen)`.
    settled_regions: rune_core::fx::FxHashMap<rune_motion::NodeId, (u64, u64)>,
    settled_commit_gen: u64,
}

impl Default for Announcement {
    fn default() -> Self {
        Self {
            text: String::new(),
            how: crate::LiveRegion::Off,
            said: 0,
            at: None,
            delivered: true,
            frame_sealed: false,
            pending_assertive: std::collections::VecDeque::new(),
            pending_polite: std::collections::VecDeque::new(),
            settled_regions: rune_core::fx::FxHashMap::default(),
            settled_commit_gen: 0,
        }
    }
}

impl Announcement {
    #[doc(hidden)] pub fn say(&mut self, text: String, how: crate::LiveRegion, consumer_active: bool) {
        if how == crate::LiveRegion::Off || text.trim().is_empty() {
            return;
        }
        let now = crate::time::now();
        // When no accessibility consumer is active and a full frame has completed since the prior
        // batch, start a fresh batch so headless `accessibility_tree()` snapshots reflect later
        // frames instead of pinning an un-drained earlier announcement.
        if !consumer_active && self.frame_sealed {
            self.pending_assertive.clear();
            self.pending_polite.clear();
            self.install(text, how, now);
            return;
        }
        self.frame_sealed = false;
        if self.delivered {
            if self.has_queued() {
                self.enqueue(text, how);
                self.at = Some(now);
            } else {
                self.install(text, how, now);
            }
            return;
        }
        if how == crate::LiveRegion::Assertive && self.how == crate::LiveRegion::Polite {
            let displaced = std::mem::replace(&mut self.text, text);
            if self.pending_polite.len() < MAX_QUEUED_PER_LANE {
                self.pending_polite.push_front(displaced);
            }
            self.how = crate::LiveRegion::Assertive;
            self.at = Some(now);
            return;
        }
        self.enqueue(text, how);
        self.at = Some(now);
    }

    fn install(&mut self, text: String, how: crate::LiveRegion, now: crate::time::Instant) {
        self.text = text;
        self.how = how;
        self.said = self.said.wrapping_add(1);
        self.at = Some(now);
        self.delivered = false;
        self.frame_sealed = false;
    }

    fn enqueue(&mut self, text: String, how: crate::LiveRegion) {
        let lane = match how {
            crate::LiveRegion::Assertive => &mut self.pending_assertive,
            crate::LiveRegion::Polite => &mut self.pending_polite,
            crate::LiveRegion::Off => return,
        };
        while lane.len() >= MAX_QUEUED_PER_LANE {
            lane.pop_front();
        }
        lane.push_back(text);
    }

    #[doc(hidden)] pub fn said(&self) -> u32 { self.said }

    #[doc(hidden)] pub fn has_queued(&self) -> bool {
        !self.pending_assertive.is_empty() || !self.pending_polite.is_empty()
    }

    #[doc(hidden)] pub fn mark_delivered(&mut self) {
        self.delivered = true;
    }

    #[doc(hidden)] pub fn seal_frame(&mut self) {
        self.frame_sealed = true;
    }

    /// Advances the commit generation before walking mounted settled regions in a commit pass.
    #[doc(hidden)] pub fn begin_region_settle_pass(&mut self) {
        self.settled_commit_gen = self.settled_commit_gen.wrapping_add(1);
    }

    /// Records a settled async region keyed by `(id, attempt)` and emits a one-shot announcement
    /// when `!initial_commit`.
    ///
    /// Repeated commits for the same `(id, attempt)` refresh `last_seen_gen` without
    /// re-announcing.
    /// Refreshes `last_seen_gen` on an existing settled-region entry for a node that is still
    /// mounted (for example while temporarily hidden or obscured behind an open modal) without
    /// inserting or announcing, so eviction cannot drop it and trigger a duplicate announcement
    /// when revealed.
    #[doc(hidden)] pub fn touch_settled_region(&mut self, id: rune_motion::NodeId) {
        if let Some(entry) = self.settled_regions.get_mut(&id) {
            entry.1 = self.settled_commit_gen;
        }
    }

    #[doc(hidden)] pub fn note_region_settle(
        &mut self,
        id: rune_motion::NodeId,
        attempt: u64,
        text: &str,
        how: crate::LiveRegion,
        initial_commit: bool,
        consumer_active: bool,
    ) {
        if how == crate::LiveRegion::Off || text.trim().is_empty() {
            return;
        }
        let commit_gen = self.settled_commit_gen;
        if let Some(entry) = self.settled_regions.get_mut(&id) {
            entry.1 = commit_gen;
            if entry.0 == attempt {
                return;
            }
            entry.0 = attempt;
        } else {
            self.settled_regions.insert(id, (attempt, commit_gen));
        }
        if !initial_commit {
            self.say(text.to_owned(), how, consumer_active);
        }
    }

    /// Evicts only unmounted settled-region entries (`last_seen_gen != settled_commit_gen`,
    /// oldest `last_seen_gen` first) when total entries exceed [`MAX_SETTLED_REGIONS`].
    ///
    /// Currently mounted settled regions are never evicted, so mounting more than
    /// [`MAX_SETTLED_REGIONS`] settled regions never causes repeat announcements.
    #[doc(hidden)] pub fn prune_settled_regions(&mut self) {
        if self.settled_regions.len() <= MAX_SETTLED_REGIONS {
            return;
        }
        let commit_gen = self.settled_commit_gen;
        let excess = self.settled_regions.len() - MAX_SETTLED_REGIONS;
        let mut unmounted: Vec<(rune_motion::NodeId, u64)> = self
            .settled_regions
            .iter()
            .filter_map(|(&id, &(_, last_seen))| (last_seen != commit_gen).then_some((id, last_seen)))
            .collect();
        if unmounted.is_empty() {
            return;
        }
        if unmounted.len() > excess {
            rune_core::sort::small_sort_unstable_by(&mut unmounted, |&(_, a), &(_, b)| a < b);
            unmounted.truncate(excess);
        }
        for (id, _) in unmounted {
            self.settled_regions.remove(&id);
        }
    }

    /// Promotes the next queued announcement (`Assertive` before `Polite`, FIFO within each lane)
    /// once the active slot has been delivered. Returns `true` when promoted.
    #[doc(hidden)] pub fn advance_if_delivered(&mut self) -> bool {
        if !self.delivered {
            return false;
        }
        let next = self
            .pending_assertive
            .pop_front()
            .map(|text| (text, crate::LiveRegion::Assertive))
            .or_else(|| {
                self.pending_polite
                    .pop_front()
                    .map(|text| (text, crate::LiveRegion::Polite))
            });
        let Some((text, how)) = next else {
            return false;
        };
        self.install(text, how, crate::time::now());
        true
    }

    /// Drains unseen active and queued announcements in priority order (`Assertive` before
    /// `Polite`) for hosts with independent per-politeness live regions (web DOM mirror).
    #[cfg(any(target_arch = "wasm32", any(test, feature = "test-helpers")))]
    #[doc(hidden)] pub fn drain_pending_for_cursor(
        &mut self,
        cursor: &mut u32,
    ) -> Vec<(String, crate::LiveRegion)> {
        if self.said == *cursor && !self.has_queued() {
            return Vec::new();
        }
        let mut out = Vec::new();
        if self.said != *cursor {
            if let Some(item) = self.words() {
                out.push(item);
            }
            self.delivered = true;
        }
        while self.advance_if_delivered() {
            if let Some(item) = self.words() {
                out.push(item);
            }
            self.delivered = true;
        }
        *cursor = self.said;
        out
    }

    /// Drains any undelivered active announcement plus all queued announcements in priority-FIFO
    /// order (`Assertive` strictly ahead of `Polite`, FIFO within each lane), returning clean
    /// authored text without the `\u{200B}` diffing suffix used by [`Self::words`].
    #[doc(hidden)] pub fn take_all(&mut self) -> Vec<(String, crate::LiveRegion)> {
        let active = (!self.delivered
            && self.how != crate::LiveRegion::Off
            && !self.text.trim().is_empty())
        .then(|| (std::mem::take(&mut self.text), self.how));
        self.text.clear();
        self.how = crate::LiveRegion::Off;
        self.at = None;
        self.delivered = true;
        self.frame_sealed = false;

        let total = usize::from(active.is_some())
            + self.pending_assertive.len()
            + self.pending_polite.len();
        if total == 0 {
            return Vec::new();
        }
        let mut out = Vec::with_capacity(total);
        let mut active_polite = None;
        if let Some((text, how)) = active {
            match how {
                crate::LiveRegion::Assertive => out.push((text, how)),
                crate::LiveRegion::Polite => active_polite = Some((text, how)),
                crate::LiveRegion::Off => {}
            }
        }
        out.extend(
            self.pending_assertive
                .drain(..)
                .map(|text| (text, crate::LiveRegion::Assertive)),
        );
        if let Some(item) = active_polite {
            out.push(item);
        }
        out.extend(
            self.pending_polite
                .drain(..)
                .map(|text| (text, crate::LiveRegion::Polite)),
        );
        out
    }

    /// Said in the last moments: a reader that attached as it was said should still hear it.
    #[doc(hidden)] pub fn recent(&self) -> bool {
        self.at.is_some_and(|t| t.elapsed() < std::time::Duration::from_millis(1500))
    }

    /// The live region's name and politeness, if anything was said. Every other call ends in
    /// a zero-width space, which readers don't speak, so a repeat still changes the name.
    #[doc(hidden)] pub fn words(&self) -> Option<(String, crate::LiveRegion)> {
        if self.text.trim().is_empty() { return None; }
        let mark = if self.said.is_multiple_of(2) { "\u{200B}" } else { "" };
        Some(([self.text.as_str(), mark].concat(), self.how))
    }
}
