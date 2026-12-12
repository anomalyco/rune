//! One fence's drawing kept across the frames of a stream: the same complete lines cost a
//! comparison, the next ones build held to the last good layouts, and complete lines that draw
//! nothing at all leave the last good drawing in place until the fence closes or the stream ends.
//!
//! Kept apart from [`super::scenes`]'s content cache on purpose: that cache holds a scene for the
//! exact text asked for, and an error for text that draws nothing. A fence's last good drawing is
//! not the answer for its failing text, so it must not be reachable by source alone. It is kept
//! by fence identity (document, fence, offset) and dropped on a rewrite, a configuration change,
//! close, or eviction.

use std::cell::RefCell;
use std::rc::Rc;

use rune::Color;

use super::Scene;
use super::scenes::{
    Lookup, build, cache_built, growing_built, same_style, scene_bytes, settled_epoch,
};
use crate::steady_mem::SteadyMemory;
use crate::{DiagramStyle, FenceId, Hover, MermaidError};

static FENCES_GAUGE: procwatch::Gauge = procwatch::Gauge::heap("rune.mermaid.fences");

/// Fences kept at most: one per diagram still streaming in a view, plus a frame's slack.
const FENCE_LEN: usize = 8;
/// Commits an unused fence keeps its drawing before eviction (a streaming fence is drawn every
/// frame it changes; a quiet spell must not throw away what a later failure holds).
const FENCE_STALE: u64 = 4096;

struct Slot {
    id: FenceId,
    style: DiagramStyle,
    hover: Option<(Hover, Color)>,
    font_epoch: u64,
    web_gen: u64,
    /// The complete lines last asked for.
    src: Box<str>,
    /// What they drew, or the last good drawing held over them.
    result: Result<Rc<Scene>, MermaidError>,
    /// Whether `result` is the last good drawing held over `src`.
    held: bool,
    /// The layouts of `good_src`, for the next build to hold to. Kept from the last build that
    /// drew, so a failure never leaves half a layout for the next line to hold to.
    memory: Option<Rc<SteadyMemory>>,
    /// The source `last_good` drew.
    good_src: Option<Box<str>>,
    last_good: Option<Rc<Scene>>,
    bytes: usize,
    used: u64,
    commit: u64,
}

impl Slot {
    fn matches(
        &self,
        id: FenceId,
        style: &DiagramStyle,
        hover: Option<(Hover, Color)>,
        font_epoch: u64,
        web_gen: u64,
    ) -> bool {
        self.id == id
            && self.font_epoch == font_epoch
            && self.web_gen == web_gen
            && self.hover == hover
            && same_style(&self.style, style)
    }

    fn recount(&mut self) {
        self.bytes = std::mem::size_of::<Self>()
            + self.src.len()
            + self.good_src.as_ref().map_or(0, |s| s.len())
            + self.result.as_ref().map_or(0, |s| scene_bytes(s))
            + self.last_good.as_ref().map_or(0, |s| scene_bytes(s))
            + self.memory.as_ref().map_or(0, |m| m.heap_bytes());
    }
}

/// What the first look at a fence this frame asked for.
enum Step {
    /// The same complete lines, or ones whose only new bytes are an unfinished last line.
    Reuse(Result<Rc<Scene>, MermaidError>, bool),
    /// New complete lines: hold them to `prev`'s layouts when the source only appended, or lay
    /// them out afresh (already cached by [`growing_built`]) when this fence is new or rewritten.
    Build {
        prev: Option<Option<Rc<SteadyMemory>>>,
        cached: bool,
        good_src: Option<Box<str>>,
        last_good: Option<Rc<Scene>>,
    },
}

/// What a build leaves for its fence: the drawing (or the last good one held over it), the
/// layouts to hold the next line to, and the source those layouts come from.
struct Kept {
    result: Result<Rc<Scene>, MermaidError>,
    held: bool,
    memory: Option<Rc<SteadyMemory>>,
    good_src: Option<Box<str>>,
    last_good: Option<Rc<Scene>>,
}

/// Every fence streaming in the view, by identity and configuration, kept a short while after
/// its last frame so a quiet spell never costs the drawing a later failure holds.
pub(crate) struct Fences {
    slots: Vec<Slot>,
    clock: u64,
    gauge: procwatch::Lease,
}

impl Default for Fences {
    fn default() -> Self {
        Self {
            slots: Vec::new(),
            clock: 0,
            gauge: procwatch::Lease::empty(&FENCES_GAUGE),
        }
    }
}

impl Fences {
    fn sync_gauge(&mut self) {
        self.gauge.set(self.slots.iter().map(|s| s.bytes).sum());
    }

    /// The slot for `id` under this configuration, made (and any drawing of another
    /// configuration dropped) when this is the first time the fence is drawn, or its style,
    /// fonts or source were replaced.
    fn touch(
        &mut self,
        id: FenceId,
        style: &DiagramStyle,
        hover: Option<(Hover, Color)>,
        font_epoch: u64,
        web_gen: u64,
    ) -> (usize, bool) {
        self.clock += 1;
        let (used, now) = (self.clock, rune::runtime_commit_generation());
        if let Some(i) = self
            .slots
            .iter()
            .position(|s| s.matches(id, style, hover, font_epoch, web_gen))
        {
            self.slots[i].used = used;
            self.slots[i].commit = now;
            return (i, false);
        }
        self.slots.retain(|s| s.id != id);
        self.slots.push(Slot {
            id,
            style: *style,
            hover,
            font_epoch,
            web_gen,
            src: Box::default(),
            result: Err(MermaidError::Empty),
            held: false,
            memory: None,
            good_src: None,
            last_good: None,
            bytes: std::mem::size_of::<Slot>(),
            used,
            commit: now,
        });
        (self.slots.len() - 1, true)
    }

    fn step(&mut self, i: usize, src: &str, created: bool) -> Step {
        let slot = &self.slots[i];
        if created {
            // Drawn for the first time this frame: nothing to compare against.
            return Step::Build {
                prev: None,
                cached: false,
                good_src: None,
                last_good: None,
            };
        }
        if *slot.src == *src
            || (src.starts_with(&*slot.src) && !src[slot.src.len()..].contains('\n'))
        {
            return Step::Reuse(slot.result.clone(), slot.held);
        }
        let append = src.starts_with(&*slot.src);
        Step::Build {
            prev: append.then(|| slot.memory.clone()),
            cached: !append,
            good_src: slot.good_src.clone(),
            last_good: slot.last_good.clone(),
        }
    }

    fn store(&mut self, i: usize, src: &str, kept: Kept, font_epoch: u64, web_gen: u64) {
        let slot = &mut self.slots[i];
        slot.font_epoch = font_epoch;
        slot.web_gen = web_gen;
        slot.src = src.into();
        slot.result = kept.result;
        slot.held = kept.held;
        slot.memory = kept.memory;
        slot.good_src = kept.good_src;
        slot.last_good = kept.last_good;
        slot.recount();
        self.sync_gauge();
    }

    /// Sweeps fences untouched for more than [`FENCE_STALE`] commits and keeps at most
    /// [`FENCE_LEN`] of the most recently used.
    fn trim_unused_at(&mut self, now: u64) {
        if now > 0 {
            self.slots
                .retain(|s| s.commit == 0 || now.saturating_sub(s.commit) <= FENCE_STALE);
        }
        while self.slots.len() > FENCE_LEN {
            let Some(oldest) = self
                .slots
                .iter()
                .enumerate()
                .min_by_key(|(_, s)| s.used)
                .map(|(i, _)| i)
            else {
                break;
            };
            self.slots.swap_remove(oldest);
        }
        if self.slots.capacity() > FENCE_LEN * 2 {
            self.slots.shrink_to(FENCE_LEN * 2);
        }
        self.sync_gauge();
    }

    fn forget(&mut self, id: FenceId) {
        let before = self.slots.len();
        self.slots.retain(|s| s.id != id);
        if self.slots.len() != before {
            self.sync_gauge();
        }
    }

    #[cfg(test)]
    fn count(&self) -> usize {
        self.slots.len()
    }
}

pub(crate) fn fences_slot() -> Rc<RefCell<Fences>> {
    rune::runtime_slot_with_trim(Fences::default, None, Some(Fences::trim_unused_at))
}

/// Draws `src` (a fence's complete lines) held to this fence's last build, reusing its last
/// result when the complete-line frontier has not moved, and holding its last good drawing over
/// lines that draw nothing. The bool says the scene is a drawing held over `src`.
pub(crate) fn growing_fence(
    id: FenceId,
    src: &str,
    style: &DiagramStyle,
    hover: Option<(Hover, Color)>,
) -> (Result<Rc<Scene>, MermaidError>, bool) {
    let font_epoch = rune::text::font_epoch();
    let web_gen = crate::web_ready_generation();
    let (prev, cached, good_src, last_good) = {
        let slot = fences_slot();
        let mut fences = slot.borrow_mut();
        let (i, created) = fences.touch(id, style, hover, font_epoch, web_gen);
        match fences.step(i, src, created) {
            Step::Reuse(result, held) => return (result, held),
            Step::Build {
                prev,
                cached,
                good_src,
                last_good,
            } => (prev, cached, good_src, last_good),
        }
    };
    // The layouts of the last build that drew, for the next line to hold to even when this one
    // does not draw (a failed build's own layouts are half a diagram).
    let good_memory = match &prev {
        Some(memory) => memory.clone(),
        None => None,
    };
    let built = match prev {
        Some(prev) => build(src, style, hover, Some(prev)),
        None => growing_built(src, style, hover),
    };
    if !cached {
        cache_built(&Lookup::new(src, style, hover, true), &built);
    }
    #[cfg(test)]
    let built = match super::scenes::take_injected_failure() {
        Some(err) => (Err(err), None),
        None => built,
    };
    let (result, memory) = built;
    let (result, held, memory, good_src, last_good) = match result {
        Ok(scene) => (
            Ok(scene.clone()),
            false,
            memory,
            Some(src.into()),
            Some(scene),
        ),
        Err(err) => match last_good {
            Some(good)
                if err.recoverable() && good_src.as_deref().is_some_and(|g| src.starts_with(g)) =>
            {
                (Ok(good.clone()), true, good_memory, good_src, Some(good))
            }
            _ => (Err(err), false, None, None, None),
        },
    };
    // A build reads the app's fonts and the browser module it was given: tag the slot with what
    // they are now, as the scene cache does, and drop a build they moved under mid-way.
    let post_epoch = rune::text::font_epoch();
    let post_web = crate::web_ready_generation();
    if settled_epoch(font_epoch, post_epoch).is_some() && post_web == web_gen {
        let slot = fences_slot();
        let mut fences = slot.borrow_mut();
        if let Some(i) = fences.slots.iter().position(|s| s.id == id) {
            fences.store(
                i,
                src,
                Kept {
                    result: result.clone(),
                    held,
                    memory,
                    good_src,
                    last_good,
                },
                post_epoch,
                post_web,
            );
        }
    }
    (result, held)
}

/// Drops what fence `id` held: its closing line arrived, its stream ended, or it unmounted.
pub(crate) fn forget_fence(id: FenceId) {
    fences_slot().borrow_mut().forget(id);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::canvas::scenes::{BUILDS, Cache, inject_failure, scenes_slot};

    fn reset() {
        *fences_slot().borrow_mut() = Fences::default();
        *scenes_slot().borrow_mut() = Cache::default();
        BUILDS.set(0);
    }

    fn id() -> FenceId {
        FenceId {
            document: 1,
            index: 0,
            offset: 0,
        }
    }

    #[test]
    fn a_repeated_frontier_costs_no_build_and_a_new_line_builds_once() {
        reset();
        let style = DiagramStyle::neutral(true);
        let head = "flowchart TD\n  A[Start] --> B[Next]\n";
        let (first, held) = growing_fence(id(), head, &style, None);
        assert!(first.is_ok());
        assert!(!held);
        let first_builds = BUILDS.get();
        assert!(first_builds > 0, "a new fence lays its first lines out");
        let (again, held) = growing_fence(id(), head, &style, None);
        assert!(again.is_ok() && !held);
        assert_eq!(
            BUILDS.get(),
            first_builds,
            "the same complete lines rebuild nothing"
        );
        let next = format!("{head}  B --> C[Done]\n");
        let (grown, held) = growing_fence(id(), &next, &style, None);
        assert!(grown.is_ok() && !held);
        assert_eq!(BUILDS.get(), first_builds + 1, "one new line builds once");
    }

    #[test]
    fn a_partial_trailing_line_reuses_the_last_frontier() {
        reset();
        let style = DiagramStyle::neutral(true);
        let head = "flowchart TD\n  A --> B\n";
        drop(growing_fence(id(), head, &style, None));
        let builds = BUILDS.get();
        for partial in ["  B", "  B -->", "  B --> C"] {
            let (_, held) = growing_fence(id(), &format!("{head}{partial}"), &style, None);
            assert!(!held);
        }
        assert_eq!(
            BUILDS.get(),
            builds,
            "an unfinished last line redraws the frontier"
        );
    }

    #[test]
    fn a_recoverable_failure_holds_the_last_good_drawing_and_the_next_line_recovers() {
        reset();
        let style = DiagramStyle::neutral(true);
        let head = "flowchart TD\n  A[Start] --> B[Next]\n";
        let first = growing_fence(id(), head, &style, None)
            .0
            .expect("first drawing");
        let failing = format!("{head}  B --> C[Done]\n");
        inject_failure();
        let (held_scene, held) = growing_fence(id(), &failing, &style, None);
        assert!(
            held,
            "a complete line that draws nothing holds the last drawing"
        );
        assert!(Rc::ptr_eq(
            &held_scene.expect("the last good drawing"),
            &first
        ));
        let (again, held) = growing_fence(id(), &failing, &style, None);
        assert!(held && Rc::ptr_eq(&again.expect("held again"), &first));
        let recovered = format!("{failing}  C --> D[Last]\n");
        let (next, held) = growing_fence(id(), &recovered, &style, None);
        let next = next.expect("recovered drawing");
        assert!(!held);
        assert!(!Rc::ptr_eq(&next, &first));
        assert!(
            next.pieces.len() > first.pieces.len(),
            "the recovered line drew"
        );
        assert_eq!(fences_slot().borrow().count(), 1);
    }

    #[test]
    fn a_rewrite_never_holds_the_old_drawing() {
        reset();
        let style = DiagramStyle::neutral(true);
        drop(growing_fence(id(), "flowchart TD\n  A --> B\n", &style, None));
        inject_failure();
        let (result, held) = growing_fence(id(), "sequenceDiagram\n  X->>Y: hi\n", &style, None);
        assert!(
            result.is_err() && !held,
            "a replaced source shows its own failure"
        );
        assert_eq!(fences_slot().borrow().count(), 1);
    }

    #[test]
    fn a_configuration_change_starts_a_new_slot() {
        reset();
        let style = DiagramStyle::neutral(true);
        drop(growing_fence(id(), "flowchart TD\n  A --> B\n", &style, None));
        let wide = DiagramStyle {
            max_width: 320.0,
            ..style
        };
        let (result, held) =
            growing_fence(id(), "flowchart TD\n  A --> B\n  B --> C\n", &wide, None);
        assert!(result.is_ok() && !held);
        assert_eq!(
            fences_slot().borrow().count(),
            1,
            "the old configuration does not serve the new one"
        );
    }

    #[test]
    fn forget_drops_the_fence_and_the_cache_is_bounded() {
        reset();
        let style = DiagramStyle::neutral(true);
        for i in 0..(FENCE_LEN + 4) {
            let id = FenceId {
                document: 1,
                index: i,
                offset: 0,
            };
            drop(growing_fence(id, "flowchart TD\n  A --> B\n", &style, None));
        }
        {
            let slot = fences_slot();
            let mut fences = slot.borrow_mut();
            assert_eq!(fences.count(), FENCE_LEN + 4, "bounding happens on trim");
            fences.trim_unused_at(rune::runtime_commit_generation());
            assert!(fences.count() <= FENCE_LEN);
        }
        forget_fence(id());
        assert!(fences_slot().borrow().slots.iter().all(|s| s.id != id()));
    }
}
